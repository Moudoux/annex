//! Going to sleep with the PC (PLAN 4.8). Called for `Message::Sleep` only: a lost
//! connection, a `Bye` or a PC that vanished never ends here.

use std::path::Path;
use std::process::{Command, Stdio};

use tracing::{info, warn};

/// The Wi-Fi address, which the PC's magic packets name. `None` without Wi-Fi.
pub fn wifi_mac() -> Option<[u8; 6]> {
    wifi_mac_in(Path::new("/sys/class/net"))
}

fn wifi_mac_in(net: &Path) -> Option<[u8; 6]> {
    std::fs::read_dir(net)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("phy80211").exists())
        .find_map(|p| parse_mac(&std::fs::read_to_string(p.join("address")).ok()?))
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut parts = s.trim().split(':');
    let mut mac = [0; 6];
    for b in &mut mac {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    (parts.next().is_none() && mac != [0; 6]).then_some(mac)
}

/// Suspend, on a thread of its own. logind allows it to the active local session (annex
/// started from Home), not over SSH. Refused: the Surface stays awake.
pub fn suspend() {
    let run = || {
        // Nobody could answer a password prompt.
        let out = Command::new("systemctl")
            .args(["--no-ask-password", "suspend"])
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => info!("the PC goes to sleep: suspending"),
            Ok(o) => warn!(
                "staying awake, suspend refused ({}): {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => warn!("staying awake, systemctl: {e}"),
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name("suspend".into())
        .spawn(run)
    {
        warn!("staying awake: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs() {
        assert_eq!(
            parse_mac("28:18:78:0a:ff:01\n"),
            Some([0x28, 0x18, 0x78, 0x0a, 0xff, 1])
        );
        assert_eq!(parse_mac("00:00:00:00:00:00"), None);
        assert_eq!(parse_mac("28:18:78:0a:ff"), None);
        assert_eq!(parse_mac("28:18:78:0a:ff:01:02"), None);
        assert_eq!(parse_mac(""), None);
    }

    #[test]
    fn no_wifi_no_mac() {
        assert_eq!(wifi_mac_in(Path::new("/nonexistent")), None);
    }
}
