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
// Linux only so far: VideoToolbox gives no QP, and repeats are not measured there.
#[cfg(target_os = "linux")]
mod refine;
mod sender;
mod session;
mod testsrc;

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

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use annex_proto::CONTROL_PORT;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Where annexd listens: every interface (the LAN), now that everything is encrypted and
/// new keys need Accept. The beacon is broadcast to 255.255.255.255. The firewall
/// (arch-config nftables `lan` chain) admits TCP 47801 from the LAN only.
/// `ANNEX_BIND` (debugging) replaces it: with 127.0.0.1 no other device sees annexd.
const BIND_ADDR: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

/// How long a stop waits for sessions to say Bye and tear down their pipeline.
const STOP_GRACE: Duration = Duration::from_secs(2);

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
    if let Err(e) = run() {
        error!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        ffmpeg_next::init()?;
        pipewire::init();
    }
    #[cfg(target_os = "macos")]
    screencast::init();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(serve())
}

async fn serve() -> Result<()> {
    let store = annex_keys::Store::open("annex").map_err(|e| format!("key store: {e}"))?;
    let keys = store
        .keypair()
        .map_err(|e| format!("static key in {}: {e}", store.dir().display()))?;
    let public = *keys.public();
    let input = input::Input::spawn(store.clone())?;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let shared = Arc::new(session::Shared::new(keys, store, input, stop_rx));
    // systemd stops a unit with SIGTERM; a terminal with SIGINT.
    let mut sigterm = signal(SignalKind::terminate())?;

    let bind = match std::env::var("ANNEX_BIND") {
        Ok(v) => v.parse().map_err(|e| format!("ANNEX_BIND={v}: {e}"))?,
        Err(_) => BIND_ADDR,
    };
    let addr = SocketAddr::from((bind, CONTROL_PORT));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("listen on {addr}: {e}"))?;
    info!(%addr, "annexd listening");
    let beacon = tokio::spawn(beacon::run(bind, CONTROL_PORT, public));

    let mut sessions = JoinSet::new();
    let signal = loop {
        tokio::select! {
            accepted = listener.accept() => {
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
            _ = tokio::signal::ctrl_c() => break "SIGINT",
            _ = sigterm.recv() => break "SIGTERM",
        }
    };
    info!("stopping ({signal})");
    // Refuse new connections at once: a viewer trying again while the sessions end would
    // otherwise be accepted by the kernel and then reset.
    drop(listener);
    // Nor announce a PC that is going away (a viewer found it and was refused).
    beacon.abort();
    let _ = stop_tx.send(true);
    let drained = async { while sessions.join_next().await.is_some() {} };
    if tokio::time::timeout(STOP_GRACE, drained).await.is_err() {
        // Pairing questions and handshakes don't watch the flag; they just end with the process.
        debug!("{} connection(s) still open at exit", sessions.len());
    }
    Ok(())
}
