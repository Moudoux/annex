//! annexd: makes a 1366x768 virtual monitor in KWin, encodes it with NVENC and streams it
//! to one viewer over UDP. See docs/PLAN.md 4.3.
//!
//! Every connection is a Noise XX handshake; a new viewer key needs Accept on the PC
//! (notification with the pairing code). Keys live in `~/.local/state/annex/` (secrets).

mod beacon;
mod capture;
mod clock;
mod encode;
mod input;
mod notify;
mod pipeline;
mod screencast;
mod sender;
mod session;
mod testsrc;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use annex_proto::CONTROL_PORT;
use tokio::net::TcpListener;
use tracing::{debug, error, info, warn};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Where annexd listens: every interface (the LAN), now that everything is encrypted and
/// new keys need Accept. The beacon is broadcast to 255.255.255.255. The firewall
/// (arch-config nftables `lan` chain) admits TCP 47801 from the LAN only.
const BIND_ADDR: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

fn init_logging() {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_env("ANNEX_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    // Under systemd log to the journal, else to stderr.
    if stderr_is_journal()
        && let Ok(journald) = tracing_journald::layer()
    {
        registry.with(journald).init();
    } else {
        registry
            .with(tracing_subscriber::fmt::layer().with_target(false))
            .init();
    }
}

/// True when stderr is the journal stream systemd set up for us. `JOURNAL_STREAM` alone
/// is inherited by child processes of anything systemd started (a terminal, an editor).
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
    ffmpeg_next::init()?;
    pipewire::init();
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
    let shared = Arc::new(session::Shared::new(keys, store, input));

    let addr = SocketAddr::from((BIND_ADDR, CONTROL_PORT));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("listen on {addr}: {e}"))?;
    info!(%addr, "annexd listening");
    tokio::spawn(beacon::run(BIND_ADDR, CONTROL_PORT, public));

    loop {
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
                tokio::spawn(async move {
                    debug!(%peer, "connection");
                    match session::run(stream, peer, shared).await {
                        Ok(()) => info!(%peer, "viewer disconnected"),
                        Err(e) => warn!(%peer, "session ended: {e}"),
                    }
                });
            }
            _ = tokio::signal::ctrl_c() => {
                info!("stopping");
                return Ok(());
            }
        }
    }
}
