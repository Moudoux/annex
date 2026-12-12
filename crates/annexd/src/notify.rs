//! The pairing question as a desktop notification with Accept/Reject (PLAN 4.1), through
//! `org.freedesktop.Notifications` (KDE's notification server).

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::OnceCell;
use tracing::debug;
use zbus::Variant;

use crate::Result;
use crate::session::Decision;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Variant<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

const ACCEPT: &str = "accept";
const REJECT: &str = "reject";

/// Closes the notification if the question is abandoned (viewer gone, timeout).
struct CloseOnDrop {
    proxy: NotificationsProxy<'static>,
    id: u32,
    done: bool,
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if !self.done {
            let proxy = self.proxy.clone();
            let id = self.id;
            tokio::spawn(async move {
                let _ = proxy.close_notification(id).await;
            });
        }
    }
}

/// Markup-escape text from the other device (the body may be rendered as rich text).
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Asks pairing questions; connects to the session bus at the first one.
#[derive(Default)]
pub struct Notifier {
    dbus: OnceCell<zbus::Connection>,
}

impl Notifier {
    /// See [`ask`].
    pub async fn ask(&self, device: &str, code: u16, timeout: Duration) -> Result<Decision> {
        let conn = self.dbus.get_or_try_init(zbus::Connection::session).await?;
        ask(conn, device, code, timeout).await
    }
}

/// Ask the user whether `device` (with pairing code `code`) may connect. Cancel-safe: dropping
/// the future closes the notification.
async fn ask(
    conn: &zbus::Connection,
    device: &str,
    code: u16,
    timeout: Duration,
) -> Result<Decision> {
    let proxy = NotificationsProxy::new(conn).await?;
    // Subscribe before Notify, so a quick click isn't missed.
    let mut actions = proxy.receive_action_invoked().await?;
    let mut closed = proxy.receive_notification_closed().await?;
    let mut hints = HashMap::new();
    hints.insert("urgency", Variant::U8(2)); // critical: stays until answered
    hints.insert("desktop-entry", Variant::from("annexd"));
    let body = format!(
        "<b>{}</b> wants to use this PC as a monitor with touch.<br/>\
         Accept only if it shows the code <b>{code:04}</b>.",
        escape(device)
    );
    let id = proxy
        .notify(
            "annex",
            0,
            "video-display",
            &format!("Pair with {} — code {code:04}", escape(device)),
            &body,
            &[ACCEPT, "Accept", REJECT, "Reject"],
            hints,
            0,
        )
        .await?;
    let mut guard = CloseOnDrop {
        proxy: proxy.clone(),
        id,
        done: false,
    };
    debug!(id, "pairing notification shown");
    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);
    let decision = loop {
        tokio::select! {
            Some(sig) = actions.next() => {
                let a = sig.args()?;
                if a.id == id {
                    break if a.action_key == ACCEPT { Decision::Accept } else { Decision::Reject };
                }
            }
            Some(sig) = closed.next() => {
                let a = sig.args()?;
                if a.id == id {
                    // KDE sends ActionInvoked before NotificationClosed; a close alone is a
                    // dismissal.
                    guard.done = true;
                    break Decision::Reject;
                }
            }
            _ = &mut sleep => break Decision::Timeout,
        }
    };
    if decision == Decision::Accept || decision == Decision::Reject {
        // Clicking an action normally closes it; make sure.
        let _ = proxy.close_notification(id).await;
        guard.done = true;
    }
    Ok(decision)
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_markup() {
        assert_eq!(super::escape("<b>&x</b>"), "&lt;b&gt;&amp;x&lt;/b&gt;");
    }
}
