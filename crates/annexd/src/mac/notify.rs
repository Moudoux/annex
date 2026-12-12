//! The pairing question on macOS (PLAN 4.1): a system alert with Accept/Reject.
//! CFUserNotification works from a process without an app bundle or a main run loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFDictionary, CFString, CFUserNotification, kCFUserNotificationAlertHeaderKey,
    kCFUserNotificationAlertMessageKey, kCFUserNotificationAlternateButtonTitleKey,
    kCFUserNotificationAlternateResponse, kCFUserNotificationDefaultButtonTitleKey,
    kCFUserNotificationNoteAlertLevel,
};
use tokio::sync::oneshot;
use tracing::debug;

use crate::Result;
use crate::session::Decision;

/// How often the alert's thread looks whether the question was abandoned.
const POLL: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct Notifier {}

/// Closes the alert if the question is abandoned (viewer gone).
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Notifier {
    /// Ask the user whether `device` (with pairing code `code`) may connect. Cancel-safe:
    /// dropping the future closes the alert.
    pub async fn ask(&self, device: &str, code: u16, timeout: Duration) -> Result<Decision> {
        let (tx, rx) = oneshot::channel();
        let cancel = CancelOnDrop(Arc::new(AtomicBool::new(false)));
        let flag = cancel.0.clone();
        let device = one_line(device);
        // A plain thread: the runtime would wait for a blocking task when annexd stops.
        std::thread::Builder::new()
            .name("pairing".into())
            .spawn(move || {
                let _ = tx.send(show(&device, code, timeout, &flag));
            })?;
        rx.await.map_err(|_| "the pairing alert's thread died")?
    }
}

fn show(device: &str, code: u16, timeout: Duration, cancel: &AtomicBool) -> Result<Decision> {
    let header = CFString::from_str(&format!("Pair with {device}? Code {code:04}"));
    let message = CFString::from_str(&format!(
        "{device} wants to be a monitor of this Mac. It will show everything on that \
         monitor.\n\nAccept only if it shows the code {code:04}."
    ));
    let (accept, reject) = (CFString::from_str("Accept"), CFString::from_str("Reject"));
    // SAFETY: constant strings of CoreFoundation.
    let keys = unsafe {
        [
            kCFUserNotificationAlertHeaderKey,
            kCFUserNotificationAlertMessageKey,
            // Reject is the default button: Return typed into another window must not accept.
            kCFUserNotificationDefaultButtonTitleKey,
            kCFUserNotificationAlternateButtonTitleKey,
        ]
    };
    let keys = keys.map(|k| k.expect("CoreFoundation constant"));
    let dict = CFDictionary::from_slices(&keys, &[&*header, &*message, &*reject, &*accept]);
    let mut error = 0;
    // SAFETY: the dictionary has the string keys and values the alert expects.
    let alert = unsafe {
        CFUserNotification::new(
            None,
            timeout.as_secs_f64(),
            kCFUserNotificationNoteAlertLevel,
            &mut error,
            Some(dict.as_opaque()),
        )
    }
    .ok_or_else(|| format!("pairing alert: error {error}"))?;
    debug!("pairing alert shown");
    let deadline = Instant::now() + timeout;
    loop {
        let mut flags = 0;
        // SAFETY: `flags` outlives the call. Returns 0 once answered, else after POLL.
        if unsafe { alert.receive_response(POLL.as_secs_f64(), &mut flags) } == 0 {
            return Ok(match flags & 3 {
                f if f == kCFUserNotificationAlternateResponse => Decision::Accept,
                _ if Instant::now() >= deadline => Decision::Timeout,
                _ => Decision::Reject,
            });
        }
        let late = Instant::now() >= deadline;
        if late || cancel.load(Ordering::Acquire) {
            alert.cancel();
            return Ok(Decision::Timeout);
        }
    }
}

/// The name comes from the other device: it must not add lines of its own to the question.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_names_stay_on_one_line() {
        assert_eq!(super::one_line("a\nCode 1234\r\u{2028}b"), "a Code 1234  b");
    }
}
