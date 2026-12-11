//! The sender thread: packetises and encrypts encoded frames, paces them out over UDP
//! (PLAN 4.2), sends
//! a keep-alive after 1 s without a frame, and logs stream statistics.

use std::net::UdpSocket;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_proto::keyframe::Gate;
use annex_proto::noise::Link;
use annex_proto::pace::Pacer;
use annex_proto::video::Packetiser;
use tracing::{info, warn};

use crate::clock::now_us;
use crate::encode::EncodedFrame;

const KEEP_ALIVE: Duration = Duration::from_secs(1);
const STATS_EVERY: Duration = Duration::from_secs(10);

pub fn run(
    session: u32,
    socket: UdpSocket,
    link: Arc<Link>,
    frames: Receiver<EncodedFrame>,
    gate: Arc<Mutex<Gate>>,
) {
    let mut pk = Packetiser::new(session);
    let pacer = pacer_from_env();
    let mut datagrams = Vec::new();
    let mut offsets = Vec::new();
    let mut ka = Vec::new();
    let mut scratch = Vec::new();
    let mut stats = Stats::new();
    let mut send_errors = 0u64;

    let send = |d: &[u8], errors: &mut u64| {
        if let Err(e) = socket.send(d) {
            // ECONNREFUSED: the viewer's port is gone; the control channel will notice.
            if *errors == 0 {
                warn!("udp send: {e}");
            }
            *errors += 1;
        }
    };

    loop {
        let f = match frames.recv_timeout(KEEP_ALIVE) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) => {
                pk.keep_alive(now_us(), &mut ka);
                match link.seal_datagram(&mut ka, &mut scratch) {
                    Ok(()) => send(&ka, &mut send_errors),
                    Err(e) => warn!("sealing keep-alive: {e}"),
                }
                stats.maybe_log(send_errors);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let (frame, count) = match pk.frame(&f.data, f.keyframe, f.capture_us, &mut datagrams) {
            Ok(r) => r,
            Err(e) => {
                warn!("dropping frame: {e}");
                continue;
            }
        };
        let t_seal = Instant::now();
        if let Some(e) = datagrams[..count]
            .iter_mut()
            .find_map(|d| link.seal_datagram(d, &mut scratch).err())
        {
            warn!("dropping frame: sealing failed: {e}");
            continue;
        }
        stats.seal_us.push(t_seal.elapsed().as_micros() as u32);
        if f.keyframe {
            gate.lock().unwrap().keyframe_sent(frame, now_us());
        }
        pacer.offsets(datagrams.iter().map(Vec::len), &mut offsets);
        let t0 = Instant::now();
        for (d, &off) in datagrams[..count].iter().zip(&offsets) {
            let due = Duration::from_micros(off);
            let elapsed = t0.elapsed();
            if due > elapsed {
                std::thread::sleep(due - elapsed);
            }
            send(d, &mut send_errors);
        }
        stats.frame(
            &f,
            count,
            t0.elapsed(),
            now_us().saturating_sub(f.capture_us),
        );
        stats.maybe_log(send_errors);
    }
    stats.log(send_errors);
}

/// `ANNEX_PACE_MBPS` (debugging): pacing rate in Mbit/s.
fn pacer_from_env() -> Pacer {
    match std::env::var("ANNEX_PACE_MBPS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        Some(mbps) => Pacer::new(mbps * 1_000_000, Pacer::DEFAULT_GROUP_BYTES),
        None => Pacer::default(),
    }
}

struct Stats {
    since: Instant,
    frames: u64,
    keyframes: u64,
    bytes: u64,
    packets: u64,
    max_frame: usize,
    max_key: usize,
    encode_us: Vec<u32>,
    /// Encrypting all datagrams of a frame.
    seal_us: Vec<u32>,
    send_us: Vec<u32>,
    /// Capture to last datagram sent.
    pc_latency_us: Vec<u32>,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            keyframes: 0,
            bytes: 0,
            packets: 0,
            max_frame: 0,
            max_key: 0,
            encode_us: Vec::new(),
            seal_us: Vec::new(),
            send_us: Vec::new(),
            pc_latency_us: Vec::new(),
        }
    }

    fn frame(&mut self, f: &EncodedFrame, packets: usize, send: Duration, latency_us: u64) {
        self.frames += 1;
        self.bytes += f.data.len() as u64;
        self.packets += packets as u64;
        if f.keyframe {
            self.keyframes += 1;
            self.max_key = self.max_key.max(f.data.len());
        } else {
            self.max_frame = self.max_frame.max(f.data.len());
        }
        self.encode_us.push(f.encode_us);
        self.send_us.push(send.as_micros() as u32);
        self.pc_latency_us.push(latency_us as u32);
    }

    fn maybe_log(&mut self, send_errors: u64) {
        if self.since.elapsed() >= STATS_EVERY {
            self.log(send_errors);
        }
    }

    fn log(&mut self, send_errors: u64) {
        let secs = self.since.elapsed().as_secs_f64();
        if self.frames > 0 {
            info!(
                "{:.1} fps, {:.2} Mbit/s, {} keyframes (max {} B), max P {} B, {} packets; \
                 encode p50 {} p99 {} us; encrypt p50 {} p99 {} us; send p50 {} p99 {} us; capture->sent p50 {} p99 {} max {} us; \
                 {} send errors",
                self.frames as f64 / secs,
                self.bytes as f64 * 8.0 / secs / 1e6,
                self.keyframes,
                self.max_key,
                self.max_frame,
                self.packets,
                pct(&mut self.encode_us, 50),
                pct(&mut self.encode_us, 99),
                pct(&mut self.seal_us, 50),
                pct(&mut self.seal_us, 99),
                pct(&mut self.send_us, 50),
                pct(&mut self.send_us, 99),
                pct(&mut self.pc_latency_us, 50),
                pct(&mut self.pc_latency_us, 99),
                pct(&mut self.pc_latency_us, 100),
                send_errors,
            );
        }
        *self = Self::new();
    }
}

fn pct(v: &mut [u32], p: usize) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) * p / 100).min(v.len() - 1)]
}
