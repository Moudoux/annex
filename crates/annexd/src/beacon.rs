//! The discovery beacon (PLAN 4.1), once a second.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use annex_proto::BEACON_PORT;
use annex_proto::beacon::{Beacon, FLAG_INSECURE};
use tokio::net::UdpSocket;
use tracing::{debug, warn};

/// Announce the control port. With `bind` = loopback (M1) the beacon goes to 127.0.0.1
/// only; from M2 it is broadcast to the LAN.
pub async fn run(bind: Ipv4Addr, tcp_port: u16) {
    let name = nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "PC".to_owned());
    let beacon = Beacon {
        flags: FLAG_INSECURE,
        tcp_port,
        public_key: [0; 32],
        name,
    }
    .encode();
    let dest = if bind.is_loopback() {
        SocketAddr::from((Ipv4Addr::LOCALHOST, BEACON_PORT))
    } else {
        SocketAddr::from((Ipv4Addr::BROADCAST, BEACON_PORT))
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
        match socket.send_to(&beacon, dest).await {
            Ok(_) => failing = false,
            // Nobody listening on loopback answers with ECONNREFUSED: normal.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
            Err(e) if !failing => {
                failing = true;
                debug!("beacon: {e}");
            }
            Err(_) => {}
        }
    }
}
