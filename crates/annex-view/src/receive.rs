//! The receive thread: UDP -> decrypt + replay check -> reassembly -> FFmpeg software decode -> window mailbox.
//! Also sends pings, NACKs and keyframe requests, and logs statistics every 5 s.

use std::fs::File;
use std::io::Write;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_proto::control::{Message, PING_INTERVAL_US};
use annex_proto::keyframe::Requester;
use annex_proto::nack::Stats as NStats;
use annex_proto::noise::Link;
use annex_proto::reassembly::{Reassembler, Stats as RStats};
use annex_proto::replay::ReplayWindow;
use annex_proto::video::MAX_DATAGRAM;
use ffmpeg_next::software::scaling;
use ffmpeg_next::{Packet, codec, decoder, format, frame};
use tracing::{debug, info};

use crate::clock::now_us;
use crate::window::{Picture, Sink};
use crate::{Control, Result};

const STATS_EVERY: Duration = Duration::from_secs(5);

struct Decoder {
    dec: decoder::Video,
    yuv: frame::Video,
    scaler: Option<(scaling::Context, format::Pixel, u32, u32)>,
}

impl Decoder {
    fn new() -> Result<Self> {
        let codec = decoder::find(codec::Id::H264).ok_or("FFmpeg has no H.264 decoder")?;
        let mut ctx = codec::Context::new_with_codec(codec);
        ctx.set_flags(codec::Flags::LOW_DELAY);
        // Frame threading would add a frame of delay per thread.
        ctx.set_threading(codec::threading::Config {
            kind: codec::threading::Type::Slice,
            count: 1,
        });
        Ok(Self {
            dec: ctx.decoder().video()?,
            yuv: frame::Video::empty(),
            scaler: None,
        })
    }

    /// Decode one access unit into `out` (BGRx, tight rows). Returns false if no picture.
    fn decode(&mut self, data: &[u8], out: &mut Picture) -> Result<bool> {
        self.dec.send_packet(&Packet::copy(data))?;
        if self.dec.receive_frame(&mut self.yuv).is_err() {
            return Ok(false);
        }
        let (fmt, w, h) = (self.yuv.format(), self.yuv.width(), self.yuv.height());
        if self
            .scaler
            .as_ref()
            .is_none_or(|s| (s.1, s.2, s.3) != (fmt, w, h))
        {
            info!("decoded picture {w}x{h} {fmt:?}");
            let ctx =
                scaling::Context::get(fmt, w, h, format::Pixel::BGRZ, w, h, scaling::Flags::POINT)?;
            self.scaler = Some((ctx, fmt, w, h));
        }
        let mut bgr = frame::Video::empty();
        self.scaler.as_mut().unwrap().0.run(&self.yuv, &mut bgr)?;
        let (w, h) = (w as usize, h as usize);
        let stride = bgr.stride(0);
        out.width = w as u32;
        out.height = h as u32;
        out.data.resize(w * h * 4, 0);
        let src = bgr.data(0);
        for y in 0..h {
            out.data[y * w * 4..(y + 1) * w * 4]
                .copy_from_slice(&src[y * stride..y * stride + w * 4]);
        }
        Ok(true)
    }
}

#[derive(Default)]
struct Stats {
    keyframe_requests: u64,
    /// Datagrams that failed authentication or parsing after decryption.
    unauthenticated: u64,
    /// Authentic datagrams seen before (replay window).
    replayed: u64,
    decode_us: Vec<u32>,
    latency_us: Vec<u32>,
    /// capture -> decoded of frames that waited for a retransmit.
    repaired_latency_us: Vec<u32>,
    nacks: u64,
    last: RStats,
    last_nack: NStats,
}

impl Stats {
    fn log(&mut self, r: &RStats, n: &NStats, secs: f64, rtt_us: Option<u64>) {
        let d = |a: u64, b: u64| a - b;
        let ln = self.last_nack;
        info!(
            "nacks {}: datagrams missing {} retried {} recovered {} abandoned {} (outages {}); frames repaired {}, \
             capture->decoded p50 {} p99 {} max {} us",
            self.nacks,
            d(n.missing, ln.missing),
            d(n.retries, ln.retries),
            d(n.recovered, ln.recovered),
            d(n.abandoned, ln.abandoned),
            d(n.outages, ln.outages),
            d(r.repaired, self.last.repaired),
            pct(&mut self.repaired_latency_us, 50),
            pct(&mut self.repaired_latency_us, 99),
            pct(&mut self.repaired_latency_us, 100),
        );
        info!(
            "{:.1} fps; packets {} dup {} late {} stale {} invalid {} unauthenticated {} replayed {}; frames lost {} skipped {} \
             keyframes {} requested {}; decode p50 {} p99 {} us; capture->decoded p50 {} p99 {} max {} us; rtt {}",
            d(r.delivered, self.last.delivered) as f64 / secs,
            d(r.packets, self.last.packets),
            d(r.duplicates, self.last.duplicates),
            d(r.late, self.last.late),
            d(r.stale, self.last.stale),
            d(r.invalid, self.last.invalid),
            self.unauthenticated,
            self.replayed,
            d(r.lost, self.last.lost),
            d(r.skipped, self.last.skipped),
            d(r.keyframes, self.last.keyframes),
            self.keyframe_requests,
            pct(&mut self.decode_us, 50),
            pct(&mut self.decode_us, 99),
            pct(&mut self.latency_us, 50),
            pct(&mut self.latency_us, 99),
            pct(&mut self.latency_us, 100),
            rtt_us.map_or("?".to_owned(), |r| format!("{r} us")),
        );
        *self = Stats {
            last: *r,
            last_nack: *n,
            ..Stats::default()
        };
    }
}

fn pct(v: &mut [u32], p: usize) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

/// `ANNEX_DROP_PCT` (debugging): drop this share of received datagrams at random, to
/// exercise loss recovery.
struct LossSim {
    per_million: u64,
    seed: u64,
    pub dropped: u64,
}

impl LossSim {
    fn from_env() -> Self {
        let pct: f64 = std::env::var("ANNEX_DROP_PCT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        if pct > 0.0 {
            info!("dropping {pct} % of datagrams (ANNEX_DROP_PCT)");
        }
        Self {
            per_million: (pct * 10_000.0) as u64,
            seed: now_us() | 1,
            dropped: 0,
        }
    }

    fn now(&mut self) -> bool {
        if self.per_million == 0 {
            return false;
        }
        // xorshift64
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        let hit = self.seed % 1_000_000 < self.per_million;
        self.dropped += u64::from(hit);
        hit
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    udp: UdpSocket,
    session: u32,
    link: Arc<Link>,
    control: Control,
    sink: Option<Sink>,
    dump: Option<PathBuf>,
    clock: Arc<Mutex<Option<(i64, u64)>>>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut reasm = Reassembler::new(session);
    let mut requester = Requester::starting_at(now_us());
    let mut decoder = Decoder::new()?;
    let mut dump = dump.map(File::create).transpose()?;
    let mut buf = vec![0u8; MAX_DATAGRAM + 64];
    let mut plain = Vec::with_capacity(MAX_DATAGRAM);
    let mut replay = ReplayWindow::default();
    let mut picture = Picture::default();
    let mut stats = Stats::default();
    let mut stats_since = Instant::now();
    let mut next_ping = 0u64;
    let mut loss = LossSim::from_env();
    let mut ranges = Vec::new();

    while !stop.load(Ordering::Acquire) {
        let now = now_us();
        if now >= next_ping {
            control.send(Message::Ping { t_us: now });
            next_ping = now + PING_INTERVAL_US;
        }
        let wake = next_ping
            .min(reasm.deadline_us().unwrap_or(u64::MAX))
            .min(now + 100_000);
        udp.set_read_timeout(Some(Duration::from_micros(
            wake.saturating_sub(now).max(500),
        )))?;
        match udp.recv(&mut buf) {
            Ok(_) if loss.now() => {}
            Ok(n) => match link.open_datagram(&buf[..n], &mut plain) {
                Ok(p) if !replay.accept(p.outer.counter) => stats.replayed += 1,
                Ok(p) => reasm.push_packet(&p, now_us()),
                Err(e) => {
                    stats.unauthenticated += 1;
                    debug!("dropped datagram: {e}");
                }
            },
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.into()),
        }
        reasm.poll(now_us());
        let (offset, rtt) = clock.lock().unwrap().unwrap_or((0, 0));
        if rtt > 0 {
            reasm.set_rtt(rtt);
        }
        while let Some(f) = reasm.pop() {
            if let Some(d) = dump.as_mut() {
                d.write_all(f.data)?;
            }
            let t0 = Instant::now();
            let got = decoder.decode(f.data, &mut picture)?;
            stats.decode_us.push(t0.elapsed().as_micros() as u32);
            // Capture time on our clock (the offset is ~0 on the same machine).
            let capture_local = (f.capture_us as i64 - offset).max(0) as u64;
            let latency = now_us().saturating_sub(capture_local) as u32;
            stats.latency_us.push(latency);
            if f.repaired {
                stats.repaired_latency_us.push(latency);
            }
            if got && let Some(s) = &sink {
                picture.capture_local_us = capture_local;
                s.push(std::mem::take(&mut picture));
            }
        }
        while reasm.nacks(now_us(), &mut ranges) {
            stats.nacks += 1;
            control.send(Message::Nack {
                ranges: std::mem::take(&mut ranges),
            });
        }
        if requester.poll(reasm.needs_keyframe(), now_us()) {
            stats.keyframe_requests += 1;
            control.send(Message::KeyframeRequest {
                last_good: reasm.last_good(),
            });
        }
        if stats_since.elapsed() >= STATS_EVERY {
            let rtt = clock.lock().unwrap().map(|(_, rtt)| rtt);
            stats.log(
                &reasm.stats,
                &reasm.nack_stats(),
                stats_since.elapsed().as_secs_f64(),
                rtt,
            );
            stats_since = Instant::now();
        }
    }
    Ok(())
}
