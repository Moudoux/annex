//! The receive thread: UDP -> decrypt -> replay window -> reassembly -> NACK tracker; complete
//! frames go to the decode thread. Also sends pings, NACKs and keyframe requests, and logs
//! every loss burst ([`super::bursts`]).
//!
//! Decryption happens here, on another core than decoding (33.9 us per datagram on the
//! Surface, M3 step 0).

use std::net::{TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

use annex_proto::control::{Message, PING_INTERVAL_US};
use annex_proto::keyframe::Requester;
use annex_proto::nack::Stats as NackStats;
use annex_proto::noise::Link;
use annex_proto::reassembly::{Reassembler, Stats as ReasmStats};
use annex_proto::replay::ReplayWindow;
use annex_proto::video::MAX_DATAGRAM;
use tracing::{debug, info, warn};

use super::Control;
use super::bursts::{Bursts, Snapshot as BurstSnapshot};
use crate::clock::now_us;
use crate::{Result, Shared, stats};

/// A complete frame for the decode thread.
pub struct Job {
    /// The session it belongs to (annex's own count, [`crate::Shared::session`]).
    pub session: u64,
    pub frame: u32,
    pub keyframe: bool,
    pub repaired: bool,
    /// PC capture time (PC clock).
    pub capture_us: u64,
    /// When the reassembler handed it out (our clock).
    pub ready_us: u64,
    pub data: Vec<u8>,
}

/// Cumulative receive counters, published for the statistics.
#[derive(Debug, Default, Clone, Copy)]
pub struct Counters {
    /// The session these counters belong to (they start at zero in each).
    pub session: u64,
    pub reasm: ReasmStats,
    pub nack: NackStats,
    pub nacks_sent: u64,
    pub keyframe_requests: u64,
    /// Datagrams that failed authentication or parsing after decryption.
    pub unauthenticated: u64,
    /// Authentic datagrams seen before (replay window).
    pub replayed: u64,
    /// Frames dropped because the decode thread's queue was full.
    pub queue_full: u64,
    pub bursts: u64,
    /// Longest time between two datagrams since the last statistics (reset by the reader).
    pub max_gap_us: u64,
    /// Gaps between datagrams over [`STALL_US`].
    pub stalls: u64,
}

/// A gap between datagrams longer than this counts as a stall (while the picture changes,
/// frames come every 16.7 ms).
pub const STALL_US: u64 = 50_000;

/// Publish counters at most this often (a lock per datagram would be wasteful).
const PUBLISH_US: u64 = 50_000;

/// Runs until `stop` (the session's flag) or an error.
#[allow(clippy::too_many_arguments)]
pub fn run(
    udp: UdpSocket,
    session: u32,
    generation: u64,
    stop: &AtomicBool,
    link: Arc<Link>,
    control: Control,
    tcp: TcpStream,
    shared: &Shared,
    jobs: SyncSender<Job>,
) -> Result<()> {
    let mut reasm = Reassembler::new(session);
    let mut requester = Requester::starting_at(now_us());
    let mut buf = vec![0u8; MAX_DATAGRAM + 64];
    let mut plain = Vec::with_capacity(MAX_DATAGRAM);
    let mut replay = ReplayWindow::default();
    let mut c = Counters {
        session: generation,
        ..Default::default()
    };
    let mut bursts = Bursts::new(now_us());
    let mut next_ping = 0u64;
    let mut next_publish = 0u64;
    let mut ranges = Vec::new();
    let mut last_rx = 0u64;

    while !stop.load(Ordering::Acquire) && !shared.stop.load(Ordering::Acquire) {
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
            Ok(n) => match link.open_datagram(&buf[..n], &mut plain) {
                Ok(p) if !replay.accept(p.outer.counter) => c.replayed += 1,
                Ok(p) => {
                    let t = now_us();
                    if last_rx > 0 {
                        let gap = t - last_rx;
                        c.max_gap_us = c.max_gap_us.max(gap);
                        c.stalls += u64::from(gap > STALL_US);
                    }
                    last_rx = t;
                    if p.outer.session == session {
                        bursts.datagram(p.outer.counter, t);
                    }
                    reasm.push_packet(&p, t);
                }
                Err(e) => {
                    c.unauthenticated += 1;
                    debug!("dropped datagram: {e}");
                }
            },
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        // A signal, e.g. on resume from suspend.
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
        let now = now_us();
        reasm.poll(now);
        if let Some(rtt) = shared.clock.lock().unwrap().rtt() {
            reasm.set_rtt(rtt);
        }
        while let Some(f) = reasm.pop() {
            let job = Job {
                session: generation,
                frame: f.frame,
                keyframe: f.keyframe,
                repaired: f.repaired,
                capture_us: f.capture_us,
                ready_us: now_us(),
                data: f.data.to_vec(),
            };
            match jobs.try_send(job) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    // The decoder is behind: it skips to the next keyframe on its own.
                    c.queue_full += 1;
                }
                Err(TrySendError::Disconnected(_)) => return Ok(()),
            }
        }
        let snap = |c: &Counters, lost: u64| BurstSnapshot {
            frames_lost: lost,
            keyframe_requests: c.keyframe_requests,
            tcp_retrans: stats::tcp_info(&tcp).map_or(0, |t| t.total_retrans),
        };
        while reasm.nacks(now_us(), &mut ranges) {
            c.nacks_sent += 1;
            bursts.nack(&ranges, now_us(), || snap(&c, reasm.stats.lost));
            control.send(Message::Nack {
                ranges: std::mem::take(&mut ranges),
            });
        }
        let need_key = reasm.needs_keyframe() || shared.decoder_needs_key.load(Ordering::Acquire);
        if requester.poll(need_key, now_us()) {
            c.keyframe_requests += 1;
            control.send(Message::KeyframeRequest {
                last_good: reasm.last_good(),
            });
        }
        if let Some(r) = bursts.poll(now_us(), || snap(&c, reasm.stats.lost)) {
            c.bursts += 1;
            if r.abandoned > 0 || r.outage_datagrams > 0 {
                warn!("{r}");
            } else {
                info!("{r}");
            }
        }
        if now >= next_publish {
            c.reasm = reasm.stats;
            c.nack = reasm.nack_stats();
            let mut g = shared.recv.lock().unwrap();
            // The reader resets the longest gap after each statistics line.
            c.max_gap_us = c.max_gap_us.max(g.max_gap_us);
            *g = c;
            drop(g);
            c.max_gap_us = 0;
            next_publish = now + PUBLISH_US;
        }
    }
    Ok(())
}
