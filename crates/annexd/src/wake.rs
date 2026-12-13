//! Wakes the Surface that annexd put to sleep (PLAN 4.8): magic packets to its last address
//! until it connects.

use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::Result;

/// The viewer that was told to sleep. Only in memory: an annexd restarted meanwhile wakes nobody.
pub struct Asleep {
    /// Unicast: the Surface's Wi-Fi chip doesn't wake on a broadcast. It answers no ARP while
    /// it sleeps, so the access point has to (proxy ARP).
    pub ip: IpAddr,
    pub mac: [u8; 6],
    /// When the PC came back.
    pub resumed: Option<Instant>,
}

/// The discard port, as usual for magic packets; the Wi-Fi chip looks at the contents only.
const PORT: u16 = 9;
const EVERY: Duration = Duration::from_secs(1);
/// The PC's Ethernet takes ~3 s to come back and the Surface's Wi-Fi 5-13 s, more if it drops
/// again at once. A Surface that isn't back by then is out of reach or was taken elsewhere.
const GIVE_UP: Duration = Duration::from_secs(60);

/// Six ff, then the address 16 times.
fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    std::array::from_fn(|i| if i < 6 { 0xff } else { mac[i % 6] })
}

/// Send until `asleep` is emptied (the viewer connected), for at most [`GIVE_UP`]. It stays set
/// after that, so the next wake of the PC tries again.
pub async fn run(asleep: &Mutex<Option<Asleep>>) -> Result<()> {
    let start = Instant::now();
    let (dest, packet) = {
        let mut a = asleep.lock().unwrap();
        let Some(a) = a.as_mut() else { return Ok(()) };
        a.resumed = Some(start);
        (SocketAddr::new(a.ip, PORT), magic_packet(a.mac))
    };
    let any: IpAddr = match dest {
        SocketAddr::V4(_) => std::net::Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).await?;
    info!(ip = %dest.ip(), "waking the viewer");
    let mut tick = tokio::time::interval(EVERY);
    let mut sent = 0;
    while start.elapsed() < GIVE_UP {
        tick.tick().await;
        if asleep.lock().unwrap().is_none() {
            debug!(sent, "the viewer is back: no more magic packets");
            return Ok(());
        }
        match socket.send_to(&packet, dest).await {
            Ok(_) => sent += 1,
            // Normal at first: the network isn't back yet.
            Err(e) => debug!("magic packet: {e}"),
        }
    }
    warn!(
        sent,
        "the viewer didn't come back within {} s",
        GIVE_UP.as_secs()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet_layout() {
        let mac = [0x28, 1, 2, 3, 4, 5];
        let p = magic_packet(mac);
        assert_eq!(p[..6], [0xff; 6]);
        assert!(p[6..].chunks(6).all(|c| c == mac));
        assert_eq!(p[6..].len() / 6, 16);
    }
}
