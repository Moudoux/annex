//! annex-view: a test viewer for annexd on x86 (M1). Finds annexd through its beacon,
//! connects, decodes the stream with FFmpeg (software) and shows it in a Wayland window.
//! Written like the Surface app will be: plain threads and blocking I/O, no async runtime.
//!
//! Usage: `annex-view [--headless] [--seconds N] [--dump FILE.h264]`
//! - `--headless`: no window; decode and print statistics only.
//! - `--seconds N`: quit after N seconds.
//! - `--dump FILE`: also write every complete frame (Annex B) to FILE.
//! - `ANNEX_PC=host[:port]` (debugging): skip discovery.

mod clock;
mod receive;
mod window;

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_proto::beacon::{Beacon, FLAG_INSECURE};
use annex_proto::control::{self, ByeReason, Message};
use annex_proto::{BEACON_PORT, CONTROL_PORT, PROTOCOL_VERSION};
use tracing::{error, info, warn};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

struct Args {
    headless: bool,
    seconds: Option<u64>,
    dump: Option<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        headless: false,
        seconds: None,
        dump: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--headless" => args.headless = true,
            "--seconds" => {
                args.seconds = Some(it.next().ok_or("--seconds needs a value")?.parse()?)
            }
            "--dump" => args.dump = Some(it.next().ok_or("--dump needs a file")?.into()),
            "-h" | "--help" => {
                println!("usage: annex-view [--headless] [--seconds N] [--dump FILE.h264]");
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

/// Find annexd: `ANNEX_PC`, else the first beacon within 5 s.
fn discover() -> Result<SocketAddr> {
    if let Ok(pc) = std::env::var("ANNEX_PC") {
        let with_port = if pc.contains(':') {
            pc
        } else {
            format!("{pc}:{CONTROL_PORT}")
        };
        return with_port
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| "ANNEX_PC: no address".into());
    }
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, BEACON_PORT))
        .map_err(|e| format!("listen for beacons on UDP {BEACON_PORT}: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_secs(5)))?;
    info!("looking for annexd (UDP {BEACON_PORT})");
    let mut buf = [0; 256];
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(r) => r,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(e) => return Err(e.into()),
        };
        match Beacon::decode(&buf[..n]) {
            Ok(b) => {
                info!(
                    "found \"{}\" at {} port {}{}",
                    b.name,
                    from.ip(),
                    b.tcp_port,
                    if b.flags & FLAG_INSECURE != 0 {
                        " (unencrypted, M1)"
                    } else {
                        ""
                    }
                );
                return Ok(SocketAddr::new(from.ip(), b.tcp_port));
            }
            Err(e) => warn!(%from, "ignoring datagram on the beacon port: {e}"),
        }
    }
    Err("no annexd beacon within 5 s (is annexd running? set ANNEX_PC to skip discovery)".into())
}

fn read_msg(r: &mut impl Read) -> Result<Message> {
    let mut prefix = [0; 2];
    r.read_exact(&mut prefix)?;
    let mut body = vec![0; control::body_len(prefix)?];
    r.read_exact(&mut body)?;
    Ok(Message::decode_body(&body)?)
}

/// The control channel's write side, shared by the threads that send.
#[derive(Clone)]
pub struct Control(Arc<Mutex<TcpStream>>);

impl Control {
    pub fn send(&self, m: Message) {
        if let Err(e) = self.0.lock().unwrap().write_all(&m.to_frame()) {
            warn!("control send: {e}");
        }
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    ffmpeg_next::init()?;
    let pc = discover()?;

    let mut tcp = TcpStream::connect_timeout(&pc, Duration::from_secs(3))?;
    tcp.set_nodelay(true)?;
    let udp = UdpSocket::bind((tcp.local_addr()?.ip(), 0))?;
    let udp_port = udp.local_addr()?.port();
    tcp.write_all(
        &Message::Hello {
            version: PROTOCOL_VERSION,
            udp_port,
        }
        .to_frame(),
    )?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    let session = match read_msg(&mut tcp)? {
        Message::Welcome {
            session,
            width,
            height,
        } => {
            info!("streaming {width}x{height}, session {session:08x}, video on UDP {udp_port}");
            session
        }
        Message::Bye { reason } => return Err(format!("annexd refused: {reason:?}").into()),
        other => return Err(format!("expected Welcome, got {other:?}").into()),
    };
    tcp.set_read_timeout(Some(Duration::from_micros(control::TIMEOUT_US)))?;

    let stop = Arc::new(AtomicBool::new(false));
    let control = Control(Arc::new(Mutex::new(tcp.try_clone()?)));
    let clock_offset = Arc::new(Mutex::new(None::<(i64, u64)>));

    // Control reader: pongs (RTT, clock offset) and Bye.
    {
        let stop = stop.clone();
        let offset = clock_offset.clone();
        std::thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                let mut tcp = tcp;
                loop {
                    match read_msg(&mut tcp) {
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
        Some(window::Display::new()?)
    };
    let sink = display.as_ref().map(|d| d.sink());
    let rx = {
        let stop = stop.clone();
        let control = control.clone();
        let dump = args.dump.clone();
        std::thread::Builder::new()
            .name("receive".into())
            .spawn(move || {
                let r = receive::run(udp, session, control, sink, dump, clock_offset, &stop);
                if let Err(e) = &r {
                    error!("receive: {e}");
                }
                stop.store(true, Ordering::Release);
            })?
    };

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
