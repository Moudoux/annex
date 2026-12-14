//! Discovery (PLAN 4.1): which PCs run annexd, and which one to connect to. One in sight is
//! taken without asking; with several the user chooses on the Surface ([`Event::Choose`]).
//!
//! PCs are seen by their beacons (1 Hz). Those streamed from before are also tried directly
//! at their last address, which is faster and doesn't depend on a broadcast getting through.
//! [`Found`] holds the rule (pure logic); [`discover`] does the I/O.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use annex_keys::{Peer, PublicKey, Store};
use annex_proto::beacon::Beacon;
use annex_proto::{BEACON_PORT, CONTROL_PORT};
use tracing::{debug, info};

use crate::Result;

/// A PC seen by discovery (or given by `ANNEX_PC`).
#[derive(Debug)]
pub struct Pc {
    pub addr: SocketAddr,
    /// The key from its beacon (or the paired PC tried directly); the handshake must prove it.
    pub key: Option<PublicKey>,
    pub name: String,
    /// Already connected (a direct try that got through), and since when: `connect` uses it.
    pub(super) stream: Option<(TcpStream, Instant)>,
}

/// A PC streamed from before: tried directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub addr: SocketAddr,
    pub key: PublicKey,
}

/// A PC offered to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub key: PublicKey,
    pub name: String,
    pub paired: bool,
}

/// What discovery tells its caller while it runs.
pub enum Event {
    /// Nothing in sight (for `slow_after`, or the PCs on offer have all gone).
    Searching,
    /// The user tapped: any PC will do now, not only `prefer`.
    AnyPc,
    /// Several PCs: the user must choose (again whenever the list changes).
    Choose(Vec<Choice>),
}

/// Direct tries: how often, how long each may take (a sleeping PC answers nothing; annexd
/// down on a PC that is up refuses at once), and for how long after discovery starts (it
/// costs the Wi-Fi radio wakeups; beacons alone find a PC that comes back later).
pub const DIRECT_EVERY: Duration = Duration::from_millis(250);
const DIRECT_TIMEOUT: Duration = Duration::from_millis(150);
const DIRECT_FOR: Duration = Duration::from_secs(30);

/// How often discovery looks at `stop` while no beacon comes, and at the user's choice while
/// it asks.
const POLL: Duration = Duration::from_millis(250);
const CHOOSING_POLL: Duration = Duration::from_millis(50);
/// After the first PC is seen, others get this long to show up: one beacon interval (1 s)
/// plus Wi-Fi's delay of broadcasts.
const LOOK_FOR: Duration = Duration::from_millis(1300);
/// A PC not heard for this long is gone (a few lost broadcasts are normal).
const GONE_AFTER: Duration = Duration::from_secs(5);
/// The only PC left is taken if heard this recently: when the Surface itself loses the
/// network, the PCs on offer go one after the other, and the last must not be taken.
const FRESH: Duration = Duration::from_secs(2);
/// annexd closes a connection without a handshake after 3 s: an older one is opened again.
pub(super) const STREAM_MAX_AGE: Duration = Duration::from_secs(2);

struct Sighting {
    key: PublicKey,
    pc: Pc,
    paired: bool,
    /// When it was last heard.
    last: Instant,
}

/// What to do about the PCs in sight.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    Take(PublicKey),
    Choose(Vec<Choice>),
}

/// The PCs in sight.
struct Found {
    /// Keys of the PCs streamed from, latest first: offered in this order.
    recent: Vec<PublicKey>,
    seen: Vec<Sighting>,
    /// When the first PC came into sight (with none in sight before).
    since: Option<Instant>,
}

impl Found {
    fn new(recent: Vec<PublicKey>) -> Self {
        Self {
            recent,
            seen: Vec::new(),
            since: None,
        }
    }

    fn contains(&self, key: &PublicKey) -> bool {
        self.seen.iter().any(|s| &s.key == key)
    }

    /// `pc` was heard at `now`. Returns whether it is new.
    fn add(&mut self, key: PublicKey, pc: Pc, paired: bool, now: Instant) -> bool {
        // An address answered a direct try for one PC but its beacon says it is another's now.
        self.seen.retain(|s| s.key == key || s.pc.addr != pc.addr);
        self.since.get_or_insert(now);
        if let Some(s) = self.seen.iter_mut().find(|s| s.key == key) {
            s.last = now;
            s.pc.name = pc.name;
            // A PC can announce itself on two interfaces: an open connection stays.
            if s.pc.stream.is_none() {
                s.pc.addr = pc.addr;
                s.pc.stream = pc.stream;
            }
            return false;
        }
        self.seen.push(Sighting {
            key,
            pc,
            paired,
            last: now,
        });
        true
    }

    /// `prefer`: only this PC will do (for now).
    fn next(&mut self, prefer: Option<PublicKey>, now: Instant) -> Next {
        self.seen
            .retain(|s| now.saturating_duration_since(s.last) < GONE_AFTER);
        if let Some(key) = prefer {
            return if self.contains(&key) {
                Next::Take(key)
            } else {
                Next::Wait
            };
        }
        match self.seen.as_slice() {
            [] => {
                self.since = None;
                Next::Wait
            }
            [s] => {
                let looked = self.since.is_some_and(|t| now >= t + LOOK_FOR);
                if looked && now.saturating_duration_since(s.last) <= FRESH {
                    Next::Take(s.key)
                } else {
                    Next::Wait
                }
            }
            _ => Next::Choose(self.choices()),
        }
    }

    /// The PCs in sight: streamed from before (latest first), paired, new; then by name. A
    /// fixed order, so the same PC is in the same place every time.
    fn choices(&self) -> Vec<Choice> {
        let rank = |s: &Sighting| {
            let recent = self.recent.iter().position(|k| k == &s.key);
            recent.unwrap_or(usize::MAX)
        };
        let mut v: Vec<&Sighting> = self.seen.iter().collect();
        v.sort_by(|a, b| {
            (!a.paired, rank(a), &a.pc.name, a.key).cmp(&(!b.paired, rank(b), &b.pc.name, b.key))
        });
        v.into_iter()
            .map(|s| Choice {
                key: s.key,
                name: s.pc.name.clone(),
                paired: s.paired,
            })
            .collect()
    }

    fn take(&mut self, key: &PublicKey) -> Option<Pc> {
        let i = self.seen.iter().position(|s| &s.key == key)?;
        Some(self.seen.swap_remove(i).pc)
    }
}

/// What to look for.
pub struct Search<'a> {
    pub store: &'a Store,
    pub stop: &'a AtomicBool,
    /// PCs streamed from before, latest first.
    pub recent: &'a [Target],
    /// Until then, take only this PC (the stream from it was lost, or it was chosen and is
    /// busy).
    pub prefer: Option<(PublicKey, Instant)>,
    /// Say [`Event::Searching`] if nothing is found within this long.
    pub slow_after: Duration,
    /// Set by a tap that asks to look for any PC: ends `prefer`.
    pub retry: &'a AtomicBool,
    /// The window can ask the user; otherwise the first of several PCs is taken.
    pub can_ask: bool,
}

/// Find the PC to connect to: `ANNEX_PC`, else look until `stop` (then `None`). `chosen`
/// returns the user's answer to [`Event::Choose`], once.
pub fn discover(
    s: &Search,
    event: &mut dyn FnMut(Event),
    chosen: &mut dyn FnMut() -> Option<PublicKey>,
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
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, BEACON_PORT))
        .map_err(|e| format!("listen for beacons on UDP {BEACON_PORT}: {e}"))?;
    discover_on(&sock, s, event, chosen)
}

fn discover_on(
    sock: &UdpSocket,
    s: &Search,
    event: &mut dyn FnMut(Event),
    chosen: &mut dyn FnMut() -> Option<PublicKey>,
) -> Result<Option<Pc>> {
    let known = s.store.peers()?;
    // Only PCs this device is paired with (a fresh key store is a new device).
    let direct: Vec<(Target, &Peer)> = s
        .recent
        .iter()
        .filter_map(|t| Some((*t, known.iter().find(|p| p.key == t.key)?)))
        .collect();
    debug!(direct = direct.len(), "looking for annexd");
    let mut found = Found::new(s.recent.iter().map(|t| t.key).collect());
    let mut prefer = s.prefer;
    let mut buf = [0; 256];
    let t0 = Instant::now();
    let mut next_direct = t0;
    let mut slow_called = false;
    let mut asked: Option<Vec<Choice>> = None;
    // An answer to an earlier question doesn't count.
    let _ = chosen();
    while !s.stop.load(Ordering::Acquire) {
        if s.retry.swap(false, Ordering::AcqRel) {
            info!("tapped: looking for any PC");
            prefer = None;
            slow_called = true;
            event(Event::AnyPc);
        }
        prefer = prefer.filter(|(_, until)| Instant::now() < *until);
        let only = prefer.map(|(key, _)| key);

        let trying = asked.is_none() && t0.elapsed() < DIRECT_FOR;
        if trying && Instant::now() >= next_direct {
            next_direct = Instant::now() + DIRECT_EVERY;
            for (t, peer) in &direct {
                if found.contains(&t.key) || only.is_some_and(|k| k != t.key) {
                    continue;
                }
                match TcpStream::connect_timeout(&t.addr, DIRECT_TIMEOUT) {
                    Ok(stream) => {
                        info!(
                            "reached paired PC \"{}\" at {} directly after {:.0} ms",
                            peer.name,
                            t.addr,
                            t0.elapsed().as_secs_f64() * 1e3
                        );
                        let now = Instant::now();
                        let pc = Pc {
                            addr: t.addr,
                            key: Some(t.key),
                            name: peer.name.clone(),
                            stream: Some((stream, now)),
                        };
                        found.add(t.key, pc, true, now);
                    }
                    Err(e) => debug!("direct try to {}: {e}", t.addr),
                }
            }
        }

        let mut take = match found.next(only, Instant::now()) {
            Next::Take(key) => Some(key),
            Next::Choose(list) if !s.can_ask => {
                info!("{} PCs in sight and no window to ask in", list.len());
                Some(list[0].key)
            }
            Next::Choose(list) => {
                if asked.as_ref() != Some(&list) {
                    event(Event::Choose(list.clone()));
                    asked = Some(list);
                }
                None
            }
            Next::Wait => {
                if found.seen.is_empty() && asked.take().is_some() {
                    event(Event::Searching);
                }
                None
            }
        };
        if asked.is_some()
            && let Some(key) = chosen()
        {
            take = Some(key);
        }
        if let Some(pc) = take.and_then(|key| found.take(&key)) {
            info!(
                "taking \"{}\" at {} after {:.0} ms",
                pc.name,
                pc.addr,
                t0.elapsed().as_secs_f64() * 1e3
            );
            return Ok(Some(pc));
        }
        if !slow_called && asked.is_none() && t0.elapsed() >= s.slow_after {
            slow_called = true;
            event(Event::Searching);
        }

        // Wake for the next direct try, and when the only PC in sight may be taken.
        let mut wait = if asked.is_some() { CHOOSING_POLL } else { POLL };
        if let Some(left) = found
            .since
            .and_then(|t| (t + LOOK_FOR).checked_duration_since(Instant::now()))
        {
            wait = wait.min(left);
        }
        if trying && !direct.is_empty() {
            wait = wait.min(next_direct.saturating_duration_since(Instant::now()));
        }
        sock.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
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
        let b = match Beacon::decode(&buf[..n]) {
            Ok(b) => b,
            Err(e) => {
                debug!(%from, "ignoring datagram on the beacon port: {e}");
                continue;
            }
        };
        let peer = known.iter().find(|p| p.key == b.public_key);
        let addr = SocketAddr::new(from.ip(), b.tcp_port);
        // The name the user saw when pairing, if the PC has none now.
        let name = match peer {
            _ if !b.name.trim().is_empty() => b.name,
            Some(p) if !p.name.is_empty() => p.name.clone(),
            _ => from.ip().to_string(),
        };
        let pc = Pc {
            addr,
            key: Some(b.public_key),
            name: name.clone(),
            stream: None,
        };
        if found.add(b.public_key, pc, peer.is_some(), Instant::now()) {
            info!(
                "found {} PC \"{name}\" at {addr} after {:.0} ms",
                if peer.is_some() { "paired" } else { "new" },
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const A: PublicKey = [1; 32];
    const B: PublicKey = [2; 32];
    const C: PublicKey = [3; 32];

    fn pc(name: &str, last_octet: u8) -> Pc {
        Pc {
            addr: SocketAddr::from(([192, 168, 1, last_octet], CONTROL_PORT)),
            key: None,
            name: name.into(),
            stream: None,
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn keys(n: Next) -> Vec<PublicKey> {
        match n {
            Next::Choose(v) => v.iter().map(|c| c.key).collect(),
            other => panic!("expected Choose, got {other:?}"),
        }
    }

    #[test]
    fn one_pc_is_taken_once_others_had_time_to_show_up() {
        let t = Instant::now();
        let mut f = Found::new(vec![]);
        assert_eq!(f.next(None, t), Next::Wait);
        // However late it comes: the time counts from its first sighting.
        let t = t + ms(60_000);
        f.add(A, pc("arch", 10), true, t);
        assert_eq!(f.next(None, t), Next::Wait);
        f.add(A, pc("arch", 10), true, t + ms(1000));
        assert_eq!(f.next(None, t + ms(1299)), Next::Wait);
        assert_eq!(f.next(None, t + ms(1300)), Next::Take(A));
    }

    #[test]
    fn several_pcs_are_offered_at_once_in_a_fixed_order() {
        let t = Instant::now();
        let mut f = Found::new(vec![B, A]);
        f.add(C, pc("aaa-new", 12), false, t);
        f.add(A, pc("arch", 10), true, t);
        f.add(B, pc("mac", 11), true, t);
        assert_eq!(keys(f.next(None, t)), [B, A, C]);
        // It doesn't matter for how long.
        for s in 1..20 {
            let t = t + ms(1000 * s);
            f.add(A, pc("arch", 10), true, t);
            f.add(B, pc("mac", 11), true, t);
            let want: &[PublicKey] = if s < 5 { &[B, A, C] } else { &[B, A] };
            assert_eq!(keys(f.next(None, t)), want, "after {s} s");
        }
    }

    #[test]
    fn the_last_one_left_is_taken_only_while_it_is_heard() {
        let t = Instant::now();
        let mut f = Found::new(vec![]);
        f.add(A, pc("arch", 10), true, t);
        f.add(B, pc("mac", 11), true, t + ms(500));
        // The network went away: both fall silent, A's time is up first.
        assert!(matches!(f.next(None, t + ms(4900)), Next::Choose(_)));
        assert_eq!(f.next(None, t + ms(5100)), Next::Wait);
        assert_eq!(f.next(None, t + ms(5600)), Next::Wait);
        assert!(f.seen.is_empty());
        // Back: again time for the other one.
        let t = t + ms(9000);
        f.add(A, pc("arch", 10), true, t);
        assert_eq!(f.next(None, t), Next::Wait);
        f.add(B, pc("mac", 11), true, t + ms(700));
        assert!(matches!(f.next(None, t + ms(700)), Next::Choose(_)));
        // Only A stops.
        for s in 1..=5 {
            f.add(B, pc("mac", 11), true, t + ms(700 + 1000 * s));
        }
        assert_eq!(f.next(None, t + ms(5700)), Next::Take(B));
    }

    #[test]
    fn a_preferred_pc_is_taken_at_once_and_no_other() {
        let t = Instant::now();
        let mut f = Found::new(vec![]);
        f.add(B, pc("mac", 11), true, t);
        assert_eq!(f.next(Some(A), t + ms(3000)), Next::Wait);
        f.add(A, pc("arch", 10), true, t + ms(3000));
        assert_eq!(f.next(Some(A), t + ms(3000)), Next::Take(A));
    }

    #[test]
    fn an_address_now_used_by_another_pc() {
        let t = Instant::now();
        let mut f = Found::new(vec![]);
        f.add(A, pc("arch", 10), true, t);
        f.add(B, pc("mac", 10), true, t);
        assert!(!f.contains(&A));
        assert_eq!(f.next(None, t + LOOK_FOR), Next::Take(B));
    }

    /// `discover_on` with real sockets on loopback.
    struct Net {
        dir: std::path::PathBuf,
        store: Store,
        sock: UdpSocket,
        tx: UdpSocket,
        stop: AtomicBool,
        retry: AtomicBool,
    }

    impl Net {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("annex-{test}-{}", std::process::id()));
            let store = Store::at(&dir).unwrap();
            store.add_peer(&A, "arch").unwrap();
            store.add_peer(&B, "mac").unwrap();
            Self {
                dir,
                store,
                sock: UdpSocket::bind("127.0.0.1:0").unwrap(),
                tx: UdpSocket::bind("127.0.0.1:0").unwrap(),
                stop: AtomicBool::new(false),
                retry: AtomicBool::new(false),
            }
        }

        fn search<'a>(&'a self, recent: &'a [Target]) -> Search<'a> {
            Search {
                store: &self.store,
                stop: &self.stop,
                recent,
                prefer: None,
                slow_after: Duration::ZERO,
                retry: &self.retry,
                can_ask: true,
            }
        }

        fn beacon(&self, key: PublicKey, name: &str, port: u16) {
            let b = Beacon {
                flags: 0,
                tcp_port: port,
                public_key: key,
                name: name.into(),
            };
            self.tx
                .send_to(&b.encode(), self.sock.local_addr().unwrap())
                .unwrap();
        }
    }

    impl Drop for Net {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn asks_and_takes_the_answer() {
        let n = Net::new("asks");
        n.beacon(A, "arch", 1001);
        n.beacon(B, "mac", 1002);
        let offered = std::cell::RefCell::new(Vec::new());
        let pc = discover_on(
            &n.sock,
            &n.search(&[]),
            &mut |e| {
                if let Event::Choose(list) = e {
                    *offered.borrow_mut() = list;
                }
            },
            &mut || {
                offered
                    .borrow()
                    .iter()
                    .find(|c| c.name == "mac")
                    .map(|c| c.key)
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!((pc.key, pc.name.as_str()), (Some(B), "mac"));
        assert_eq!(pc.addr.port(), 1002);
        assert_eq!(offered.borrow().len(), 2);
    }

    #[test]
    fn a_direct_try_still_gives_the_other_pc_time() {
        let n = Net::new("direct");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recent = [Target { addr, key: A }];
        // Alone: taken over the open connection, without asking.
        let t = Instant::now();
        let none = &mut || None;
        let pc = discover_on(
            &n.sock,
            &n.search(&recent),
            &mut |e| assert!(matches!(e, Event::Searching)),
            none,
        )
        .unwrap()
        .unwrap();
        assert!(t.elapsed() >= LOOK_FOR && t.elapsed() < STREAM_MAX_AGE);
        assert_eq!((pc.key, pc.name.as_str()), (Some(A), "arch"));
        assert!(pc.stream.is_some());
        // Its stream was lost: back to it at once, though the other one is in sight too.
        n.beacon(B, "mac", 1002);
        let s = Search {
            prefer: Some((A, Instant::now() + Duration::from_secs(5))),
            ..n.search(&recent)
        };
        let t = Instant::now();
        let pc = discover_on(&n.sock, &s, &mut |_| {}, none)
            .unwrap()
            .unwrap();
        assert_eq!(pc.key, Some(A));
        assert!(t.elapsed() < ms(500));
        // No window to ask in: the latest one.
        n.beacon(B, "mac", 1002);
        let s = Search {
            can_ask: false,
            ..n.search(&recent)
        };
        let pc = discover_on(&n.sock, &s, &mut |_| {}, none)
            .unwrap()
            .unwrap();
        assert_eq!(pc.key, Some(A));
    }

    #[test]
    fn a_tap_or_time_ends_the_preference() {
        let n = Net::new("prefer");
        for tap in [true, false] {
            n.beacon(B, "mac", 1002);
            n.retry.store(tap, Ordering::Release);
            let until = Instant::now() + if tap { ms(60_000) } else { ms(300) };
            let s = Search {
                prefer: Some((A, until)),
                ..n.search(&[])
            };
            let mut told = false;
            let mut event = |e| told |= matches!(e, Event::AnyPc);
            let pc = discover_on(&n.sock, &s, &mut event, &mut || None)
                .unwrap()
                .unwrap();
            assert_eq!(pc.key, Some(B));
            assert_eq!(told, tap);
        }
    }

    #[test]
    fn a_tap_is_told_without_a_preference_too() {
        let n = Net::new("tap");
        n.beacon(B, "mac", 1002);
        n.retry.store(true, Ordering::Release);
        let mut told = 0;
        let mut event = |e| told += u32::from(matches!(e, Event::AnyPc));
        discover_on(&n.sock, &n.search(&[]), &mut event, &mut || None)
            .unwrap()
            .unwrap();
        assert_eq!(told, 1);
    }
}
