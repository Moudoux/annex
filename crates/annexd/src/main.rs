//! annexd: makes a 1366x768 virtual monitor in KWin, encodes it with NVENC and streams it
//! to one viewer over UDP. See docs/PLAN.md 4.3. On macOS (4.7) the monitor is a
//! CGVirtualDisplay, encoded with VideoToolbox, without touch.
//!
//! Every connection is a Noise XX handshake; a new viewer key needs Accept on the PC
//! (notification with the pairing code). Keys live in `~/.local/state/annex/` (secrets).

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("annexd runs on Linux (KDE Plasma) and macOS");

mod beacon;
mod clock;
mod pipeline;
mod refine;
mod sender;
mod session;
mod status;
mod testsrc;
mod wake;

// The platform parts: the same names and interfaces on both systems.
#[cfg_attr(target_os = "macos", path = "mac/capture.rs")]
mod capture;
#[cfg_attr(target_os = "macos", path = "mac/encode.rs")]
mod encode;
#[cfg_attr(target_os = "macos", path = "mac/input.rs")]
mod input;
#[cfg_attr(target_os = "macos", path = "mac/notify.rs")]
mod notify;
#[cfg_attr(target_os = "macos", path = "mac/screencast.rs")]
mod screencast;
#[cfg_attr(target_os = "macos", path = "mac/sleep.rs")]
mod sleep;
#[cfg_attr(target_os = "macos", path = "mac/tray.rs")]
mod tray;

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};

use annex_proto::CONTROL_PORT;
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use status::{Command, Mode, Viewer};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Where annexd listens: every interface (the LAN), now that everything is encrypted and
/// new keys need Accept. The beacon is broadcast to 255.255.255.255. The firewall
/// (system-config nftables `lan` chain) admits TCP 47801 from the LAN only.
/// `ANNEX_BIND` (debugging) replaces it: with 127.0.0.1 no other device sees annexd.
const BIND_ADDR: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

/// How long a stop waits for sessions to say Bye and tear down their pipeline.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long the PC's sleep waits for the same (the viewer's answer alone gets 1 s). logind
/// allows 5 s.
const SLEEP_GRACE: Duration = Duration::from_secs(2);

fn init_logging() {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_env("ANNEX_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    // Under systemd log to the journal, else to stderr.
    #[cfg(target_os = "linux")]
    if stderr_is_journal()
        && let Ok(journald) = tracing_journald::layer()
    {
        registry.with(journald).init();
        return;
    }
    registry
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_writer(std::io::stderr),
        )
        .init();
}

/// True when stderr is the journal stream systemd set up for us. `JOURNAL_STREAM` alone
/// is inherited by child processes of anything systemd started (a terminal, an editor).
#[cfg(target_os = "linux")]
fn stderr_is_journal() -> bool {
    let Some(v) = std::env::var_os("JOURNAL_STREAM") else {
        return false;
    };
    let Some((dev, ino)) = v.to_str().and_then(|v| v.split_once(':')) else {
        return false;
    };
    let Ok(st) = nix::sys::stat::fstat(std::io::stderr()) else {
        return false;
    };
    dev.parse() == Ok(st.st_dev) && ino.parse() == Ok(st.st_ino)
}

fn main() {
    init_logging();
    exit(run());
}

/// End the process; a failure makes systemd or launchd start annexd again.
fn exit(r: Result<()>) -> ! {
    if let Err(e) = r {
        error!("{e}");
        std::process::exit(1);
    }
    std::process::exit(0)
}

fn run() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        ffmpeg_next::init()?;
        pipewire::init();
        daemon()
    }
    #[cfg(target_os = "macos")]
    {
        screencast::init();
        tray::run_app(daemon)
    }
}

fn daemon() -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve())
}

/// What makes annexd reachable: the control port and the beacon that announces it.
struct Open {
    listener: TcpListener,
    beacon: tokio::task::JoinHandle<()>,
}

impl Open {
    async fn new(addr: SocketAddrV4, public: annex_keys::PublicKey) -> Result<Self> {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("listen on {addr}: {e}"))?;
        info!(%addr, "annexd listening");
        let beacon = tokio::spawn(beacon::run(*addr.ip(), addr.port(), public));
        Ok(Self { listener, beacon })
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.beacon.abort();
    }
}

/// The next connection; waits forever while connections are off.
async fn accept(open: &Option<Open>) -> std::io::Result<(TcpStream, SocketAddr)> {
    match open {
        Some(o) => o.listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Wait until every session has ended, at most `grace`. Handshakes don't watch the mode and may
/// take longer.
async fn drain(sessions: &mut JoinSet<()>, grace: Duration) {
    let drained = async { while sessions.join_next().await.is_some() {} };
    if tokio::time::timeout(grace, drained).await.is_err() {
        debug!("{} connection(s) still open", sessions.len());
    }
}

async fn serve() -> Result<()> {
    let store = annex_keys::Store::open("annex").map_err(|e| format!("key store: {e}"))?;
    let keys = store
        .keypair()
        .map_err(|e| format!("static key in {}: {e}", store.dir().display()))?;
    let public = *keys.public();
    let input = input::Input::spawn(store.clone())?;
    let (mode, mode_rx) = tokio::sync::watch::channel(Mode::On);
    let (viewer, viewer_rx) = tokio::sync::watch::channel(Viewer::None);
    let shared = Arc::new(session::Shared::new(
        keys,
        store,
        input,
        mode_rx.clone(),
        viewer,
    ));
    // systemd stops a unit with SIGTERM; a terminal with SIGINT.
    let mut sigterm = signal(SignalKind::terminate())?;

    let bind = match std::env::var("ANNEX_BIND") {
        Ok(v) => v.parse().map_err(|e| format!("ANNEX_BIND={v}: {e}"))?,
        Err(_) => BIND_ADDR,
    };
    let addr = SocketAddrV4::new(bind, CONTROL_PORT);
    // `None` while the user has turned connections off, or the PC sleeps.
    let mut open = Some(Open::new(addr, public).await?);
    // After the listener: an annexd that can't run shows no icon.
    let (commands, mut commands_rx) = tokio::sync::mpsc::unbounded_channel();
    tray::spawn(mode_rx, viewer_rx, commands);

    let mut power = sleep::spawn();
    // Sends the magic packets after the PC is back.
    let mut waking: Option<tokio::task::JoinHandle<()>> = None;

    let mut sessions = JoinSet::new();
    let signal = loop {
        tokio::select! {
            accepted = accept(&open) => {
                let (stream, peer) = match accepted {
                    Ok(a) => a,
                    Err(e) => {
                        warn!("accept: {e}");
                        continue;
                    }
                };
                let shared = shared.clone();
                sessions.spawn(async move {
                    debug!(%peer, "connection");
                    match session::run(stream, peer, shared).await {
                        Ok(()) => info!(%peer, "viewer disconnected"),
                        Err(e) => warn!(%peer, "session ended: {e}"),
                    }
                });
            }
            Some(_) = sessions.join_next() => {}
            Some(command) = commands_rx.recv() => match command {
                Command::Pause => {
                    // Before the session ends: the viewer tries again at once.
                    open = None;
                    mode.send_replace(Mode::Paused);
                    info!("connections turned off");
                }
                Command::Resume if *mode.borrow() == Mode::Paused => match Open::new(addr, public).await {
                    Ok(o) => {
                        open = Some(o);
                        mode.send_replace(Mode::On);
                        info!("connections allowed again");
                    }
                    // Still off: the menu offers it again.
                    Err(e) => warn!("{e}"),
                },
                Command::Resume => {}
                Command::Quit => break "tray menu",
            },
            Some(event) = power.recv() => match event {
                sleep::Event::Sleep(hold) => {
                    let t = Instant::now();
                    if let Some(w) = waking.take() {
                        w.abort();
                    }
                    if *mode.borrow() == Mode::On {
                        // Before the sessions end: the viewer tries again at once.
                        open = None;
                        mode.send_replace(Mode::Sleeping);
                        drain(&mut sessions, SLEEP_GRACE).await;
                    }
                    info!("the PC goes to sleep: ready in {} ms", t.elapsed().as_millis());
                    hold.release();
                }
                sleep::Event::Wake if *mode.borrow() == Mode::Sleeping => {
                    info!("the PC is back");
                    match Open::new(addr, public).await {
                        Ok(o) => {
                            open = Some(o);
                            mode.send_replace(Mode::On);
                        }
                        // The menu offers to try again.
                        Err(e) => {
                            warn!("{e}");
                            mode.send_replace(Mode::Paused);
                        }
                    }
                    let shared = shared.clone();
                    waking = Some(tokio::spawn(async move {
                        if let Err(e) = wake::run(&shared.asleep).await {
                            warn!("waking the viewer: {e}");
                        }
                    }));
                }
                sleep::Event::Wake => {}
            },
            _ = tokio::signal::ctrl_c() => break "SIGINT",
            _ = sigterm.recv() => break "SIGTERM",
        }
    };
    info!("stopping ({signal})");
    // Refuse new connections at once: a viewer trying again while the sessions end would
    // otherwise be accepted by the kernel and then reset.
    // Nor announce a PC that is going away (a viewer found it and was refused).
    drop(open);
    mode.send_replace(Mode::Stopping);
    drain(&mut sessions, STOP_GRACE).await;
    Ok(())
}
