//! Networking (PLAN 4.1, 4.2): discovery, the Noise handshake and pairing, the control
//! channel, and the UDP receive thread ([`receive`]). Modelled on annex-view: plain threads
//! and blocking sockets, no async runtime.

pub mod bursts;
pub mod receive;

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_keys::{PublicKey, Store};
use annex_proto::beacon::Beacon;
use annex_proto::control::{self, ByeReason, Message};
use annex_proto::noise::{ControlOpener, ControlSealer, Initiator, Keypair, Link, handshake_frame};
use annex_proto::{BEACON_PORT, CONTROL_PORT, PROTOCOL_VERSION};
use nix::libc;
use tracing::{debug, info, warn};

use crate::Result;
use crate::clock::now_us;

/// Receive buffer asked for on the video socket (the kernel caps it at `rmem_max`): room for
/// a burst of retransmits on top of a keyframe.
const UDP_RCVBUF: i32 = 1 << 20;

/// A PC found by discovery (or `ANNEX_PC`).
pub struct Pc {
    pub addr: SocketAddr,
    /// The key from its beacon (or the paired PC tried directly); the handshake must prove it.
    key: Option<PublicKey>,
    pub name: String,
    /// Already connected (a direct try that got through): `connect` uses it.
    stream: Option<TcpStream>,
}

impl Pc {
    /// Reached by a direct try (not from a beacon or `ANNEX_PC`).
    pub fn is_direct(&self) -> bool {
        self.stream.is_some()
    }
}

/// The last PC streamed from: discovery also tries it directly ([`discover`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub addr: SocketAddr,
    pub key: PublicKey,
}

/// Direct tries: how often, how long each may take (a sleeping PC answers nothing; annexd
/// down on a PC that is up refuses at once), and for how long after discovery starts (it
/// costs the Wi-Fi radio wakeups; beacons alone find a PC that comes back later).
pub const DIRECT_EVERY: Duration = Duration::from_millis(250);
const DIRECT_TIMEOUT: Duration = Duration::from_millis(150);
const DIRECT_FOR: Duration = Duration::from_secs(30);

/// How often discovery looks at `stop` while no beacon comes.
const DISCOVER_POLL: Duration = Duration::from_millis(250);
/// With no paired PC in sight, a new PC is taken after seeing it this long (PLAN 4.1:
/// normally there is one).
const NEW_PC_AFTER: Duration = Duration::from_secs(2);

/// Find annexd: `ANNEX_PC`, else wait for beacons until `stop` (then `None`). A PC we are
/// paired with is taken at its first beacon; a new one after [`NEW_PC_AFTER`] if no paired one
/// shows up. `slow` is called once if nothing is found within `slow_after`.
pub fn discover(
    store: &Store,
    stop: &AtomicBool,
    slow_after: Duration,
    slow: &mut dyn FnMut(),
    direct: Option<Target>,
) -> Result<Option<Pc>> {
    if let Ok(pc) = std::env::var("ANNEX_PC") {
        let with_port = if pc.contains(':') {
            pc.clone()
        } else {
            format!("{pc}:{CONTROL_PORT}")
        };
        let addr = with_port
            .to_socket_addrs()?
            .next()
            .ok_or("ANNEX_PC: no address")?;
        return Ok(Some(Pc {
            addr,
            key: None,
            name: pc,
            stream: None,
        }));
    }
    let known = store.peers()?;
    // Only a PC this device is paired with (a fresh key store is a new device).
    let direct = direct.and_then(|t| {
        let peer = known.iter().find(|p| p.key == t.key)?;
        Some((t, peer.name.clone()))
    });
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, BEACON_PORT))
        .map_err(|e| format!("listen for beacons on UDP {BEACON_PORT}: {e}"))?;
    sock.set_read_timeout(Some(DISCOVER_POLL))?;
    debug!(
        direct = ?direct.as_ref().map(|(t, _)| t.addr),
        "looking for annexd (UDP {BEACON_PORT})"
    );
    let mut buf = [0; 256];
    let t0 = Instant::now();
    let mut slow_called = false;
    let mut first: Option<(Pc, Instant)> = None;
    let mut next_direct = t0;
    while !stop.load(Ordering::Acquire) {
        if let Some((t, name)) = direct.as_ref().filter(|_| t0.elapsed() < DIRECT_FOR) {
            let now = Instant::now();
            if now >= next_direct {
                next_direct = now + DIRECT_EVERY;
                match TcpStream::connect_timeout(&t.addr, DIRECT_TIMEOUT) {
                    Ok(stream) => {
                        info!(
                            "reached paired PC \"{name}\" at {} directly after {:.0} ms",
                            t.addr,
                            t0.elapsed().as_secs_f64() * 1e3
                        );
                        return Ok(Some(Pc {
                            addr: t.addr,
                            key: Some(t.key),
                            name: name.clone(),
                            stream: Some(stream),
                        }));
                    }
                    Err(e) => debug!("direct try to {}: {e}", t.addr),
                }
            }
            // Wake for the next try.
            let wait = next_direct
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_millis(1), DISCOVER_POLL);
            sock.set_read_timeout(Some(wait))?;
        } else if direct.is_some() {
            sock.set_read_timeout(Some(DISCOVER_POLL))?;
        }
        if first
            .as_ref()
            .is_some_and(|(_, seen)| seen.elapsed() >= NEW_PC_AFTER)
        {
            break;
        }
        if !slow_called && t0.elapsed() >= slow_after {
            slow_called = true;
            slow();
        }
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        match Beacon::decode(&buf[..n]) {
            Ok(b) => {
                let pc = Pc {
                    addr: SocketAddr::new(from.ip(), b.tcp_port),
                    key: Some(b.public_key),
                    name: b.name,
                    stream: None,
                };
                if let Some(p) = known.iter().find(|p| p.key == b.public_key) {
                    info!(
                        "found paired PC \"{}\" at {} after {:.0} ms",
                        pc.name,
                        pc.addr,
                        t0.elapsed().as_secs_f64() * 1e3
                    );
                    // The name the user saw when pairing, if the PC has none now.
                    let name = if pc.name.is_empty() {
                        p.name.clone()
                    } else {
                        pc.name
                    };
                    return Ok(Some(Pc { name, ..pc }));
                }
                if first.is_none() {
                    info!("found new PC \"{}\" at {}", pc.name, pc.addr);
                    first = Some((pc, Instant::now()));
                }
            }
            Err(e) => debug!(%from, "ignoring datagram on the beacon port: {e}"),
        }
    }
    Ok(first
        .map(|(pc, _)| pc)
        .filter(|_| !stop.load(Ordering::Acquire)))
}

fn read_body(r: &mut impl Read) -> Result<Vec<u8>> {
    let mut prefix = [0; 2];
    r.read_exact(&mut prefix)?;
    let mut body = vec![0; control::body_len(prefix)?];
    r.read_exact(&mut body)?;
    Ok(body)
}

/// Length-prefixed bodies from a socket with a read timeout, keeping partial input across
/// timeouts (`read_exact` would lose it).
#[derive(Default)]
pub struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    /// The next body, or `None` if the read timed out first. EOF is an error.
    pub fn next(&mut self, r: &mut impl Read) -> Result<Option<Vec<u8>>> {
        loop {
            if self.buf.len() >= 2 {
                let len = control::body_len([self.buf[0], self.buf[1]])?;
                if self.buf.len() >= 2 + len {
                    let body = self.buf[2..2 + len].to_vec();
                    self.buf.drain(..2 + len);
                    return Ok(Some(body));
                }
            }
            let mut chunk = [0; 2048];
            match r.read(&mut chunk) {
                Ok(0) => return Err("annexd closed the connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

fn handshake(tcp: &mut TcpStream, keys: &Keypair) -> Result<Link> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)?;
    let (init, m1) = Initiator::start(keys, nonce)?;
    tcp.write_all(&handshake_frame(&m1))?;
    let m2 = read_body(tcp)?;
    let (link, m3) = init.finish(&m2)?;
    tcp.write_all(&handshake_frame(&m3))?;
    Ok(link)
}

/// The control channel's write side, shared by the threads that send.
#[derive(Clone)]
pub struct Control {
    link: Arc<Link>,
    tx: Arc<Mutex<(TcpStream, ControlSealer)>>,
}

impl Control {
    /// The control socket's TCP statistics.
    pub fn tcp_info(&self) -> Option<crate::stats::Tcp> {
        crate::stats::tcp_info(&self.tx.lock().unwrap().0)
    }

    /// Close the connection both ways (wakes a reader blocked on it).
    pub fn shutdown(&self) {
        let _ = self.tx.lock().unwrap().0.shutdown(std::net::Shutdown::Both);
    }

    pub fn send(&self, m: Message) {
        let mut g = self.tx.lock().unwrap();
        let (tcp, sealer) = &mut *g;
        let r = sealer
            .frame(&self.link, &m)
            .map_err(crate::Error::from)
            .and_then(|f| Ok(tcp.write_all(&f)?));
        if let Err(e) = r {
            // A frame may be half written: the channel is unusable, end the session.
            warn!("control send: {e}");
            let _ = tcp.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// The PC's clock relative to ours, from Ping/Pong (PLAN 4.2). Wi-Fi round trips vary by
/// several ms, mostly from queueing in one direction, so the offset comes from the sample
/// with the smallest round trip among the recent ones.
#[derive(Debug, Default)]
pub struct ClockSync {
    /// (PC clock minus ours, round trip), newest last.
    samples: VecDeque<(i64, u64)>,
}

const CLOCK_SAMPLES: usize = 16;

impl ClockSync {
    pub fn pong(&mut self, t_us: u64, pc_us: u64, now_us: u64) {
        let rtt = now_us.saturating_sub(t_us);
        let off = pc_us as i64 - (t_us + rtt / 2) as i64;
        if self.samples.len() == CLOCK_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((off, rtt));
    }

    /// PC clock minus ours, if known.
    pub fn offset(&self) -> Option<i64> {
        self.samples.iter().min_by_key(|s| s.1).map(|s| s.0)
    }

    /// Median recent round trip, for the NACK retry interval.
    pub fn rtt(&self) -> Option<u64> {
        let mut r: Vec<u64> = self.samples.iter().map(|s| s.1).collect();
        r.sort_unstable();
        r.get(r.len() / 2).copied()
    }

    /// Latest round trip.
    pub fn last_rtt(&self) -> Option<u64> {
        self.samples.back().map(|s| s.1)
    }

    /// A PC capture time on our clock.
    pub fn to_local(&self, pc_us: u64) -> Option<u64> {
        self.offset().map(|o| (pc_us as i64 - o).max(0) as u64)
    }
}

/// A session with annexd after `Welcome`.
pub struct Session {
    pub session: u32,
    pub link: Arc<Link>,
    pub control: Control,
    /// Read side of the control channel, for the control thread.
    pub reader: (TcpStream, Frames, ControlOpener),
    pub udp: UdpSocket,
}

fn hostname() -> String {
    nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "annex".to_owned())
}

/// Why [`connect`] failed.
#[derive(Debug)]
pub enum ConnectError {
    /// annexd said `Bye(reason)`; `pairing`: how long after `PairPending` (if it came).
    Refused {
        reason: ByeReason,
        pairing: Option<Duration>,
    },
    /// The app is stopping.
    Stopped,
    Other(crate::Error),
}

impl<E: Into<crate::Error>> From<E> for ConnectError {
    fn from(e: E) -> Self {
        ConnectError::Other(e.into())
    }
}

/// Connect to `pc`, handshake, pair if needed (`pairing(code)` is called when the PC asks the
/// user; the user accepts there), and wait for `Welcome`.
pub fn connect(
    pc: &mut Pc,
    store: &Store,
    keys: &Keypair,
    stop: &AtomicBool,
    pairing: &mut dyn FnMut(u16),
) -> Result<Session, ConnectError> {
    let mut tcp = match pc.stream.take() {
        Some(s) => s,
        None => TcpStream::connect_timeout(&pc.addr, Duration::from_secs(3))?,
    };
    tcp.set_nodelay(true)?;
    // A send must never block for long: the window thread sends touch on this socket, and a
    // PC that went to sleep acknowledges nothing.
    tcp.set_write_timeout(Some(Duration::from_millis(500)))?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
    let t = Instant::now();
    let link = Arc::new(handshake(&mut tcp, keys).map_err(|e| format!("handshake: {e}"))?);
    info!(
        "handshake with {} in {:.1} ms",
        pc.addr,
        t.elapsed().as_secs_f64() * 1e3
    );
    if pc.key.is_some_and(|k| &k != link.remote_key()) {
        return Err("the PC's key doesn't match its beacon".into());
    }
    let pc_known = store.find_peer(link.remote_key())?.is_some();

    let udp = UdpSocket::bind((tcp.local_addr()?.ip(), 0))?;
    set_rcvbuf(&udp);
    let control = Control {
        link: link.clone(),
        tx: Arc::new(Mutex::new((tcp.try_clone()?, ControlSealer::default()))),
    };
    control.send(Message::Hello {
        version: PROTOCOL_VERSION,
        udp_port: udp.local_addr()?.port(),
        name: hostname(),
    });
    let mut opener = ControlOpener::default();
    let mut frames = Frames::default();
    let session = wait_welcome(
        &mut tcp,
        &mut frames,
        &control,
        &mut opener,
        &link,
        stop,
        pairing,
    )?;
    if !pc_known {
        store.add_peer(link.remote_key(), &pc.name)?;
        info!("paired with \"{}\"", pc.name);
    }
    tcp.set_read_timeout(Some(Duration::from_micros(control::TIMEOUT_US)))?;
    Ok(Session {
        session,
        link,
        control,
        reader: (tcp, frames, opener),
        udp,
    })
}

fn set_rcvbuf(udp: &UdpSocket) {
    let v: libc::c_int = UDP_RCVBUF;
    let mut got: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: setsockopt/getsockopt with an int option and its size.
    unsafe {
        libc::setsockopt(
            udp.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const v).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::getsockopt(
            udp.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw mut got).cast(),
            &mut len,
        );
    }
    debug!("video socket receive buffer {got} B (asked {UDP_RCVBUF})");
}

/// After Hello: wait for Welcome, through pairing if the PC asks the user (up to ~60 s).
/// Pings every second meanwhile, as annexd expects.
fn wait_welcome(
    tcp: &mut TcpStream,
    frames: &mut Frames,
    control: &Control,
    opener: &mut ControlOpener,
    link: &Link,
    stop: &AtomicBool,
    pairing: &mut dyn FnMut(u16),
) -> Result<u32, ConnectError> {
    tcp.set_read_timeout(Some(Duration::from_secs(1)))?;
    let deadline = Instant::now() + Duration::from_secs(70);
    let mut pending: Option<Instant> = None;
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) {
            control.send(Message::Bye {
                reason: ByeReason::Normal,
            });
            return Err(ConnectError::Stopped);
        }
        let Some(body) = frames.next(tcp)? else {
            control.send(Message::Ping { t_us: now_us() });
            continue;
        };
        match opener.open(link, &body)? {
            Message::Welcome {
                session,
                width,
                height,
            } => {
                info!("streaming {width}x{height}, session {session:08x}");
                return Ok(session);
            }
            Message::PairPending => {
                info!(
                    "PAIRING CODE {:04}: press Accept on the PC if it shows the same code",
                    link.code()
                );
                pending = Some(Instant::now());
                pairing(link.code());
            }
            Message::Pong { .. } => {}
            Message::Bye { reason } => {
                return Err(ConnectError::Refused {
                    reason,
                    pairing: pending.map(|p| p.elapsed()),
                });
            }
            other => return Err(format!("expected Welcome, got {other:?}").into()),
        }
    }
    Err("no Welcome within 70 s".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_offset_from_the_fastest_round_trip() {
        let mut c = ClockSync::default();
        assert_eq!(c.offset(), None);
        // PC is 1 s ahead. A symmetric 2 ms round trip, then a 12 ms one queued on the way
        // back (its offset estimate is 5 ms off).
        c.pong(10_000, 1_011_000, 12_000);
        c.pong(20_000, 1_021_000, 32_000);
        assert_eq!(c.offset(), Some(1_000_000));
        assert_eq!(c.to_local(1_050_000), Some(50_000));
        assert_eq!(c.last_rtt(), Some(12_000));
        assert_eq!(c.rtt(), Some(12_000));
    }
}
