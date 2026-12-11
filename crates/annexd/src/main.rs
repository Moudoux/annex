//! annexd: makes a 1366x768 virtual monitor in KWin, encodes it with NVENC and streams it
//! to one viewer over UDP. See docs/PLAN.md 4.3.
//!
//! M1: no pairing and no encryption yet, so annexd listens and announces itself **on
//! loopback only** (a viewer on this PC, `annex-view`). M2 moves both to the LAN together
//! with Noise.

mod beacon;
mod capture;
mod clock;
mod encode;
mod pipeline;
mod screencast;
mod sender;
mod session;
mod testsrc;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use annex_proto::CONTROL_PORT;
use tokio::net::TcpListener;
use tracing::{error, info, warn};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Where annexd listens and announces itself. Loopback until M2 adds encryption.
const BIND_ADDR: Ipv4Addr = Ipv4Addr::LOCALHOST;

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
    let addr = SocketAddr::from((BIND_ADDR, CONTROL_PORT));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("listen on {addr}: {e}"))?;
    info!(%addr, "annexd listening (M1: loopback only, unencrypted)");
    tokio::spawn(beacon::run(BIND_ADDR, CONTROL_PORT));

    let busy = Arc::new(AtomicBool::new(false));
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
                if busy.swap(true, Ordering::AcqRel) {
                    info!(%peer, "refused: another viewer is connected");
                    tokio::spawn(session::refuse_busy(stream));
                    continue;
                }
                let busy = busy.clone();
                tokio::spawn(async move {
                    info!(%peer, "viewer connected");
                    match session::run(stream, peer).await {
                        Ok(()) => info!(%peer, "viewer disconnected"),
                        Err(e) => warn!(%peer, "session ended: {e}"),
                    }
                    busy.store(false, Ordering::Release);
                });
            }
            _ = tokio::signal::ctrl_c() => {
                info!("stopping");
                return Ok(());
            }
        }
    }
}
