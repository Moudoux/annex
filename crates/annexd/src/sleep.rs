//! Hears from logind when the PC goes to sleep and when it is back (PLAN 4.8), and holds the
//! sleep up until annexd has told the viewer. Without logind annexd works the same, only the
//! Surface stays awake.

use futures_util::StreamExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, warn};

/// What the PC is doing.
pub enum Event {
    /// It sleeps as soon as the hold is released (or after logind's limit, 5 s).
    Sleep(Hold),
    /// It is back, or didn't go to sleep after all.
    Wake,
}

/// Keeps the PC from sleeping: logind's `delay` inhibitor lock, given back by closing it.
/// `None`: it couldn't be taken, the PC doesn't wait for us.
pub struct Hold(Option<zbus::OwnedFd>);

impl Hold {
    pub fn release(self) {
        drop(self.0);
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Logind {
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<zbus::OwnedFd>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

/// Events until annexd exits.
pub fn spawn() -> UnboundedReceiver<Event> {
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        if let Err(e) = run(tx).await {
            warn!("the Surface won't sleep with this PC: logind: {e}");
        }
    });
    rx
}

async fn run(tx: UnboundedSender<Event>) -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;
    let logind = LogindProxy::new(&conn).await?;
    // The signal first: a sleep right after taking the lock must not be missed.
    let mut signals = logind.receive_prepare_for_sleep().await?;
    let mut hold = hold(&logind).await;
    while let Some(s) = signals.next().await {
        let start = *s.args()?.start();
        debug!(start, "PrepareForSleep");
        let event = if start {
            Event::Sleep(Hold(hold.take()))
        } else {
            // A lock lasts for one sleep.
            hold = self::hold(&logind).await;
            Event::Wake
        };
        if tx.send(event).is_err() {
            return Ok(()); // annexd exits
        }
    }
    warn!("the system bus is gone: the Surface won't sleep with this PC");
    Ok(())
}

async fn hold(logind: &LogindProxy<'_>) -> Option<zbus::OwnedFd> {
    let why = "Put the Surface to sleep too";
    match logind.inhibit("sleep", "annexd", why, "delay").await {
        Ok(fd) => Some(fd),
        Err(e) => {
            warn!("can't hold up the PC's sleep, the Surface may miss it: {e}");
            None
        }
    }
}
