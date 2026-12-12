//! No menu bar item on macOS yet: the state only goes to the log. The same interface as the
//! Linux module.

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::debug;

use crate::status::{Command, Mode, Status, Viewer};

pub fn spawn(
    mut mode: watch::Receiver<Mode>,
    mut viewer: watch::Receiver<Viewer>,
    _commands: UnboundedSender<Command>,
) {
    tokio::spawn(async move {
        loop {
            let now = (
                *mode.borrow_and_update(),
                viewer.borrow_and_update().clone(),
            );
            debug!("{}", Status::new(now.0, now.1).title());
            let r = tokio::select! {
                r = mode.changed() => r,
                r = viewer.changed() => r,
            };
            if r.is_err() {
                return; // annexd exits
            }
        }
    });
}
