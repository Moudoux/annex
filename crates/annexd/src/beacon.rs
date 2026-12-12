//! The discovery beacon (PLAN 4.1), once a second.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use annex_proto::BEACON_PORT;
use annex_proto::beacon::Beacon;
use tokio::net::UdpSocket;
use tracing::{debug, warn};

/// Announce the control port and the static public key. With `bind` = loopback the beacon
/// goes to 127.0.0.1 only; otherwise it is broadcast to the LAN and also sent to 127.0.0.1:
/// the PC's firewall drops its own looped-back broadcast (it arrives on the LAN interface),
/// and a local `annex-view` should still find annexd.
pub async fn run(bind: Ipv4Addr, tcp_port: u16, public_key: [u8; 32]) {
    let name = nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        // macOS names itself `Some-Mac.local`.
        .map(|h| h.strip_suffix(".local").unwrap_or(&h).to_owned())
        .unwrap_or_else(|| "PC".to_owned());
    let beacon = Beacon {
        flags: 0,
        tcp_port,
        public_key,
        name,
    }
    .encode();
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, BEACON_PORT));
    let dests: &[SocketAddr] = if bind.is_loopback() {
        &[local]
    } else {
        &[SocketAddr::from((Ipv4Addr::BROADCAST, BEACON_PORT)), local]
    };
    let socket = match UdpSocket::bind((bind, 0)).await {
        Ok(s) => s,
        Err(e) => {
            warn!("beacon socket: {e}; viewers must be pointed at this PC with ANNEX_PC");
            return;
        }
    };
    if !bind.is_loopback()
        && let Err(e) = socket.set_broadcast(true)
    {
        warn!("beacon broadcast: {e}");
    }
    let mut tick = tokio::time::interval(Duration::from_micros(annex_proto::beacon::INTERVAL_US));
    let mut failing = false;
    loop {
        tick.tick().await;
        for &dest in dests {
            match socket.send_to(&beacon, dest).await {
                Ok(_) => failing = false,
                // Nobody listening on loopback answers with ECONNREFUSED: normal.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                Err(e) if !failing => {
                    failing = true;
                    debug!(%dest, "beacon: {e}");
                }
                Err(_) => {}
            }
        }
    }
}
