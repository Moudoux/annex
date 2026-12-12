//! The sender thread: packetises and encrypts encoded frames, paces them out over UDP
//! (PLAN 4.2), answers the viewer's NACKs from a copy of the last frames' sealed datagrams
//! (ahead of new frames), sends a keep-alive 10 ms after a frame that nothing follows and
//! then every 1 s, and logs stream statistics.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_proto::control::CounterRange;
use annex_proto::keyframe::Gate;
use annex_proto::noise::Link;
use annex_proto::pace::Pacer;
use annex_proto::retransmit::{self, History};
use annex_proto::video::Packetiser;
use tracing::{debug, info, warn};

use crate::clock::now_us;
use crate::status::Live;

/// One encoded picture (H.264 Annex B; a keyframe starts with its SPS and PPS).
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_us: u64,
    /// Time in the encoder, with copies, uploads and the colour conversion.
    pub encode_us: u32,
}

/// What the sender thread is given: frames from capture, NACKs from the control channel.
pub enum Input {
    Frame(EncodedFrame),
    Nack(Vec<CounterRange>),
}

/// A keep-alive this long after a frame nothing follows, so a lost last frame is noticed
/// (and requested) quickly; then every [`KEEP_ALIVE`].
const EARLY_KEEP_ALIVE: Duration = Duration::from_millis(10);
const KEEP_ALIVE: Duration = Duration::from_secs(1);
const STATS_EVERY: Duration = Duration::from_secs(10);

struct Out {
    socket: UdpSocket,
    pacer: Pacer,
    send_errors: u64,
}

impl Out {
    fn send(&mut self, d: &[u8]) {
        if let Err(e) = self.socket.send(d) {
            // ECONNREFUSED: the viewer's port is gone; the control channel will notice.
            if self.send_errors == 0 {
                warn!("udp send: {e}");
            }
            self.send_errors += 1;
        }
    }

    /// Wait until `due` after `t0`.
    fn wait(t0: Instant, due: u64) {
        let due = Duration::from_micros(due);
        let elapsed = t0.elapsed();
        if due > elapsed {
            std::thread::sleep(due - elapsed);
        }
    }
}

struct Sender {
    out: Out,
    link: Arc<Link>,
    history: History,
    /// Frames taken off the channel while looking for NACKs.
    queued: VecDeque<EncodedFrame>,
    resend: Vec<u64>,
    offsets: Vec<u64>,
    stats: Stats,
}

impl Sender {
    /// Take everything waiting on the channel: answer NACKs now, queue frames. Returns
    /// false when the channel is closed and nothing is queued.
    fn drain(&mut self, rx: &Receiver<Input>) -> bool {
        loop {
            match rx.try_recv() {
                Ok(Input::Frame(f)) => self.queued.push_back(f),
                Ok(Input::Nack(ranges)) => self.answer(&ranges),
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return !self.queued.is_empty(),
            }
        }
    }

    fn answer(&mut self, ranges: &[CounterRange]) {
        let t = Instant::now();
        self.resend.clear();
        self.history.answer(ranges, &mut self.resend);
        let h = &self.history;
        self.out.pacer.offsets(
            self.resend.iter().map(|&c| h.get(c).map_or(0, <[u8]>::len)),
            &mut self.offsets,
        );
        for (&c, &off) in self.resend.iter().zip(&self.offsets) {
            Out::wait(t, off);
            if let Some(d) = self.history.get(c) {
                self.out.send(d);
            }
        }
        debug!(?ranges, resent = self.resend.len(), "nack");
        self.stats.resend_us.push(t.elapsed().as_micros() as u32);
    }
}

pub fn run(
    session: u32,
    socket: UdpSocket,
    link: Arc<Link>,
    rx: Receiver<Input>,
    gate: Arc<Mutex<Gate>>,
    live: Arc<Live>,
) {
    let mut pk = Packetiser::new(session);
    let mut s = Sender {
        out: Out {
            socket,
            pacer: pacer_from_env(),
            send_errors: 0,
        },
        link,
        history: History::default(),
        queued: VecDeque::new(),
        resend: Vec::new(),
        offsets: Vec::new(),
        stats: Stats::new(),
    };
    let mut datagrams = Vec::new();
    let mut offsets = Vec::new();
    let mut ka = Vec::new();
    let mut scratch = Vec::new();
    let mut next_keep_alive = Instant::now() + KEEP_ALIVE;

    loop {
        if !s.drain(&rx) {
            break;
        }
        let f = match s.queued.pop_front() {
            Some(f) => f,
            None => {
                let wait = next_keep_alive.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Input::Frame(f)) => f,
                    Ok(Input::Nack(ranges)) => {
                        s.answer(&ranges);
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        pk.keep_alive(now_us(), &mut ka);
                        match s.link.seal_datagram(&mut ka, &mut scratch) {
                            Ok(()) => {
                                s.out.send(&ka);
                                if let Err(e) = s.history.store_keep_alive(&ka) {
                                    warn!("keeping keep-alive: {e}");
                                }
                            }
                            Err(e) => warn!("sealing keep-alive: {e}"),
                        }
                        next_keep_alive = Instant::now() + KEEP_ALIVE;
                        s.stats.maybe_log(&s.history, s.out.send_errors);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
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
            .find_map(|d| s.link.seal_datagram(d, &mut scratch).err())
        {
            warn!("dropping frame: sealing failed: {e}");
            continue;
        }
        s.stats.seal_us.push(t_seal.elapsed().as_micros() as u32);
        if let Err(e) = s.history.store_frame(&datagrams[..count]) {
            warn!("keeping frame for retransmits: {e}");
        }
        if f.keyframe {
            gate.lock().unwrap().keyframe_sent(frame, now_us());
        }
        s.out
            .pacer
            .offsets(datagrams[..count].iter().map(Vec::len), &mut offsets);
        let mut t0 = Instant::now();
        let t_start = t0;
        for (d, &off) in datagrams[..count].iter().zip(&offsets) {
            Out::wait(t0, off);
            // Retransmits first: this frame can't decode without the frames they belong to.
            let t_nack = Instant::now();
            s.drain(&rx);
            t0 += t_nack.elapsed();
            s.out.send(d);
        }
        live.sent(f.data.len());
        s.stats.frame(
            &f,
            count,
            t_start.elapsed(),
            now_us().saturating_sub(f.capture_us),
        );
        next_keep_alive = Instant::now() + EARLY_KEEP_ALIVE;
        s.stats.maybe_log(&s.history, s.out.send_errors);
    }
    s.stats.log(&s.history, s.out.send_errors);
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
    /// Answering one NACK.
    resend_us: Vec<u32>,
    last_rt: retransmit::Stats,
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
            resend_us: Vec::new(),
            last_rt: retransmit::Stats::default(),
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

    fn maybe_log(&mut self, history: &History, send_errors: u64) {
        if self.since.elapsed() >= STATS_EVERY {
            self.log(history, send_errors);
        }
    }

    fn log(&mut self, history: &History, send_errors: u64) {
        let secs = self.since.elapsed().as_secs_f64();
        let rt = history.stats;
        let last = self.last_rt;
        if rt != last {
            info!(
                "nacks {}, resent {} datagrams (answer p50 {} p99 {} us), {} no longer kept, {} over the limit",
                rt.nacks - last.nacks,
                rt.resent - last.resent,
                pct(&mut self.resend_us, 50),
                pct(&mut self.resend_us, 99),
                rt.unknown - last.unknown,
                rt.over_limit - last.over_limit,
            );
        }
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
        *self = Self {
            last_rt: rt,
            ..Self::new()
        };
    }
}

fn pct(v: &mut [u32], p: usize) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) * p / 100).min(v.len() - 1)]
}
