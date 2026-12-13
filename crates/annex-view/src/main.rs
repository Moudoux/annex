//! annex-view: a test viewer for annexd on x86. Finds annexd through its beacon, pairs or
//! reconnects over Noise XX, decodes the encrypted stream with FFmpeg (software) and shows it
//! in a Wayland window; the left mouse button acts as a finger (touch on the PC).
//! Written like the Surface app will be: plain threads and blocking I/O, no async runtime.
//! Its key store is `~/.local/state/annex-view/` (`ANNEX_STATE_DIR` to act as a new device).
//!
//! Usage: `annex-view [--headless] [--seconds N] [--dump FILE.h264]`
//! - `--headless`: no window; decode and print statistics only.
//! - `--seconds N`: quit after N seconds.
//! - `--dump FILE`: also write every complete frame (Annex B) to FILE.
//! - `--drag X,Y,DX,DY[,HOLD_MS,STEP_MS]`: 1 s after the stream starts, send a scripted touch
//!   drag from (X, Y) by (DX, DY) in stream pixels: down, HOLD_MS (80), 30 moves STEP_MS (16)
//!   apart, up (tests touch without the mouse).
//! - `ANNEX_PC=host[:port]` (debugging): skip discovery.

mod clock;
mod receive;
mod window;

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_keys::{PublicKey, Store};
use annex_proto::beacon::Beacon;
use annex_proto::control::{self, ByeReason, Message};
use annex_proto::noise::{ControlOpener, ControlSealer, Initiator, Keypair, Link, handshake_frame};
use annex_proto::{BEACON_PORT, CONTROL_PORT, PROTOCOL_VERSION};
use tracing::{debug, error, info, warn};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

struct Args {
    headless: bool,
    seconds: Option<u64>,
    dump: Option<PathBuf>,
    drag: Option<[f64; 6]>,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        headless: false,
        seconds: None,
        dump: None,
        drag: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--headless" => args.headless = true,
            "--seconds" => {
                args.seconds = Some(it.next().ok_or("--seconds needs a value")?.parse()?)
            }
            "--dump" => args.dump = Some(it.next().ok_or("--dump needs a file")?.into()),
            "--drag" => {
                let mut v: Vec<f64> = it
                    .next()
                    .ok_or("--drag needs X,Y,DX,DY")?
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                if v.len() == 4 {
                    v.extend([80.0, 16.0]);
                }
                args.drag = Some(
                    v.try_into()
                        .map_err(|_| "--drag needs X,Y,DX,DY[,HOLD,STEP]")?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "usage: annex-view [--headless] [--seconds N] [--dump FILE.h264] [--drag X,Y,DX,DY[,HOLD_MS,STEP_MS]]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

fn main() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("ANNEX_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
    if let Err(e) = run() {
        error!("{e}");
        std::process::exit(1);
    }
}

/// A PC found by discovery (or `ANNEX_PC`).
struct Pc {
    addr: SocketAddr,
    /// The key from its beacon; the handshake must prove it.
    key: Option<PublicKey>,
    name: String,
}

/// Find annexd: `ANNEX_PC`, else beacons for up to 5 s. A PC we are paired with is taken at
/// once; otherwise the first one seen, after 2 s (PLAN 4.1: normally there is one).
fn discover(store: &Store) -> Result<Pc> {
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
        return Ok(Pc {
            addr,
            key: None,
            name: pc,
        });
    }
    let known = store.peers()?;
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, BEACON_PORT))
        .map_err(|e| format!("listen for beacons on UDP {BEACON_PORT}: {e}"))?;
    info!("looking for annexd (UDP {BEACON_PORT})");
    let mut buf = [0; 256];
    let t0 = Instant::now();
    let mut first: Option<Pc> = None;
    while t0.elapsed() < Duration::from_secs(5) {
        if first.is_some() && t0.elapsed() >= Duration::from_secs(2) {
            break;
        }
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.into()),
        };
        match Beacon::decode(&buf[..n]) {
            Ok(b) => {
                let pc = Pc {
                    addr: SocketAddr::new(from.ip(), b.tcp_port),
                    key: Some(b.public_key),
                    name: b.name,
                };
                if known.iter().any(|p| p.key == b.public_key) {
                    info!("found paired PC \"{}\" at {}", pc.name, pc.addr);
                    return Ok(pc);
                }
                if first.is_none() {
                    info!("found new PC \"{}\" at {}", pc.name, pc.addr);
                    first = Some(pc);
                }
            }
            Err(e) => debug!(%from, "ignoring datagram on the beacon port: {e}"),
        }
    }
    first.ok_or_else(|| {
        "no annexd beacon within 5 s (is annexd running? set ANNEX_PC to skip discovery)".into()
    })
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
struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    /// The next body, or `None` if the read timed out first. EOF is an error.
    fn next(&mut self, r: &mut impl Read) -> Result<Option<Vec<u8>>> {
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
    pub fn send(&self, m: Message) {
        let mut g = self.tx.lock().unwrap();
        let (tcp, sealer) = &mut *g;
        let r = sealer
            .frame(&self.link, &m)
            .map_err(Error::from)
            .and_then(|f| Ok(tcp.write_all(&f)?));
        if let Err(e) = r {
            warn!("control send: {e}");
        }
    }
}

fn hostname() -> String {
    nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "annex-view".to_owned())
}

/// After Hello: wait for Welcome, through pairing if the PC asks the user (up to ~60 s).
/// Pings every second meanwhile, as annexd expects.
fn wait_welcome(
    tcp: &mut TcpStream,
    frames: &mut Frames,
    control: &Control,
    opener: &mut ControlOpener,
    link: &Link,
    pc_known: bool,
) -> Result<u32> {
    if !pc_known {
        info!("new PC: pairing code {:04}", link.code());
    }
    tcp.set_read_timeout(Some(Duration::from_secs(1)))?;
    let deadline = Instant::now() + Duration::from_secs(70);
    while Instant::now() < deadline {
        let Some(body) = frames.next(tcp)? else {
            control.send(Message::Ping {
                t_us: clock::now_us(),
            });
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
            Message::PairPending => info!(
                "PAIRING CODE {:04}: press Accept on the PC if it shows the same code",
                link.code()
            ),
            Message::Pong { .. } => {}
            Message::Bye { reason } => return Err(format!("annexd refused: {reason:?}").into()),
            other => return Err(format!("expected Welcome, got {other:?}").into()),
        }
    }
    Err("no Welcome within 70 s".into())
}

fn run() -> Result<()> {
    let args = parse_args()?;
    ffmpeg_next::init()?;
    let store = Store::open("annex-view").map_err(|e| format!("key store: {e}"))?;
    let keys = store
        .keypair()
        .map_err(|e| format!("static key in {}: {e}", store.dir().display()))?;
    let pc = discover(&store)?;

    let mut tcp = TcpStream::connect_timeout(&pc.addr, Duration::from_secs(3))?;
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
    let link = Arc::new(handshake(&mut tcp, &keys).map_err(|e| format!("handshake: {e}"))?);
    if pc.key.is_some_and(|k| &k != link.remote_key()) {
        return Err("the PC's key doesn't match its beacon".into());
    }
    let pc_known = store.find_peer(link.remote_key())?.is_some();

    let udp = UdpSocket::bind((tcp.local_addr()?.ip(), 0))?;
    let udp_port = udp.local_addr()?.port();
    let control = Control {
        link: link.clone(),
        tx: Arc::new(Mutex::new((tcp.try_clone()?, ControlSealer::default()))),
    };
    control.send(Message::Hello {
        version: PROTOCOL_VERSION,
        udp_port,
        name: hostname(),
        wake_mac: None, // must not put this PC to sleep
    });
    let mut opener = ControlOpener::default();
    let mut frames = Frames::default();
    let session = wait_welcome(
        &mut tcp,
        &mut frames,
        &control,
        &mut opener,
        &link,
        pc_known,
    )?;
    if !pc_known {
        store.add_peer(link.remote_key(), &pc.name)?;
        info!("paired with \"{}\"", pc.name);
    }
    tcp.set_read_timeout(Some(Duration::from_micros(control::TIMEOUT_US)))?;

    let stop = Arc::new(AtomicBool::new(false));
    let clock_offset = Arc::new(Mutex::new(None::<(i64, u64)>));

    // Control reader: pongs (RTT, clock offset) and Bye.
    {
        let stop = stop.clone();
        let offset = clock_offset.clone();
        let link = link.clone();
        std::thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                let mut tcp = tcp;
                loop {
                    let msg = match frames.next(&mut tcp) {
                        Ok(Some(b)) => opener.open(&link, &b).map_err(Error::from),
                        Ok(None) => Err("annexd silent for 3 s".into()),
                        Err(e) => Err(e),
                    };
                    match msg {
                        Ok(Message::Pong { t_us, pc_us }) => {
                            let now = clock::now_us();
                            let rtt = now.saturating_sub(t_us);
                            // PC clock minus ours, assuming a symmetric path.
                            let off = pc_us as i64 - (t_us + rtt / 2) as i64;
                            *offset.lock().unwrap() = Some((off, rtt));
                        }
                        Ok(Message::Bye { reason }) => {
                            info!("annexd said bye: {reason:?}");
                            break;
                        }
                        Ok(other) => warn!("unexpected message: {other:?}"),
                        Err(e) => {
                            if !stop.load(Ordering::Acquire) {
                                warn!("control channel: {e}");
                            }
                            break;
                        }
                    }
                }
                stop.store(true, Ordering::Release);
            })?;
    }

    let display = if args.headless {
        None
    } else {
        let c = control.clone();
        Some(window::Display::new(Box::new(move |contacts| {
            c.send(Message::Touch {
                t_us: clock::now_us(),
                contacts,
            })
        }))?)
    };
    let sink = display.as_ref().map(|d| d.sink());
    let rx = {
        let stop = stop.clone();
        let control = control.clone();
        let dump = args.dump.clone();
        let link = link.clone();
        std::thread::Builder::new()
            .name("receive".into())
            .spawn(move || {
                let r = receive::run(udp, session, link, control, sink, dump, clock_offset, &stop);
                if let Err(e) = &r {
                    error!("receive: {e}");
                }
                stop.store(true, Ordering::Release);
            })?
    };

    if let Some(d) = args.drag {
        let c = control.clone();
        std::thread::spawn(move || scripted_drag(&c, d));
    }

    let deadline = args
        .seconds
        .map(|s| Instant::now() + Duration::from_secs(s));
    match display {
        Some(d) => d.run(&stop, deadline)?,
        None => {
            while !stop.load(Ordering::Acquire) && deadline.is_none_or(|d| Instant::now() < d) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    stop.store(true, Ordering::Release);
    control.send(Message::Bye {
        reason: ByeReason::Normal,
    });
    let _ = rx.join();
    Ok(())
}

/// `--drag`: down, hold, 30 moves `step` ms apart, up (defaults as the M0.5 spike).
fn scripted_drag(control: &Control, [x, y, dx, dy, hold, step]: [f64; 6]) {
    use annex_proto::control::{Contact, Phase};
    let send = |phase, fx: f64, fy: f64| {
        control.send(Message::Touch {
            t_us: clock::now_us(),
            contacts: vec![Contact {
                id: 0,
                phase,
                x: Contact::normalise(fx, f64::from(annex_proto::WIDTH)),
                y: Contact::normalise(fy, f64::from(annex_proto::HEIGHT)),
            }],
        })
    };
    std::thread::sleep(Duration::from_secs(1));
    info!("scripted drag from {x},{y} by {dx},{dy}");
    send(Phase::Down, x, y);
    std::thread::sleep(Duration::from_secs_f64(hold / 1e3));
    for i in 1..=30 {
        let f = f64::from(i) / 30.0;
        send(Phase::Motion, x + dx * f, y + dy * f);
        std::thread::sleep(Duration::from_secs_f64(step / 1e3));
    }
    send(Phase::Up, x + dx, y + dy);
}
