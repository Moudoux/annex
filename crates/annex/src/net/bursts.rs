//! Loss-burst log (M3 step 1): what each Wi-Fi loss burst looked like and how NACK +
//! retransmit coped, to decide whether NACKs need to go over UDP (PLAN 4.2 plan B).
//!
//! Fed with every authentic first-seen datagram and every NACK actually sent. A burst opens
//! at the first requested counter and closes once all its counters are resolved (arrived,
//! or given up on: [`annex_proto::nack::GIVE_UP_US`]) and nothing new went missing for
//! [`QUIET_US`]. Per burst: datagrams missing, the time between the last datagram before it
//! and the first after it, and for each retry (1 = answered after the first request) how
//! many arrived and how long after their latest request; frames lost and TCP
//! retransmissions of the control socket are added by the caller from snapshots.

use std::collections::BTreeMap;
use std::fmt;

use annex_proto::control::CounterRange;
use annex_proto::nack::{GIVE_UP_US, MAX_SPAN};

/// A burst closes after this long without a new missing counter (once all are resolved).
pub const QUIET_US: u64 = 30_000;
/// Retry slots reported; later retries count in the last.
const RETRIES: usize = 6;

/// Counters the caller snapshots when a burst opens and closes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Snapshot {
    pub frames_lost: u64,
    pub keyframe_requests: u64,
    pub tcp_retrans: u32,
}

#[derive(Debug)]
struct Miss {
    nacks: Vec<u64>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Retry {
    pub n: u32,
    pub sum_us: u64,
    pub max_us: u64,
}

#[derive(Debug, Clone)]
pub struct Report {
    /// Time of the first request, relative to the logger's creation.
    pub at_us: u64,
    pub first: u64,
    pub last: u64,
    pub missing: u32,
    /// Last datagram before the burst -> first after it (includes idle time between frames).
    pub duration_us: u64,
    pub retries: [Retry; RETRIES],
    pub recovered: u32,
    pub abandoned: u32,
    /// Gaps wider than `MAX_SPAN`: never requested.
    pub outage_datagrams: u64,
    pub nacks_sent: u32,
    pub frames_lost: u64,
    pub keyframe_requests: u64,
    pub tcp_retrans: u32,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "loss burst at {:.3} s: {} datagrams missing (counters {}..={}), {:.1} ms; {} nacks; repaired {}/{}, abandoned {}",
            self.at_us as f64 / 1e6,
            self.missing,
            self.first,
            self.last,
            self.duration_us as f64 / 1e3,
            self.nacks_sent,
            self.recovered,
            self.missing,
            self.abandoned,
        )?;
        for (i, r) in self.retries.iter().enumerate().filter(|(_, r)| r.n > 0) {
            write!(
                f,
                "; try {}{}: {} arrived, request->arrival avg {:.1} max {:.1} ms",
                i + 1,
                if i + 1 == RETRIES { "+" } else { "" },
                r.n,
                r.sum_us as f64 / f64::from(r.n) / 1e3,
                r.max_us as f64 / 1e3
            )?;
        }
        if self.outage_datagrams > 0 {
            write!(f, "; outage {} datagrams", self.outage_datagrams)?;
        }
        write!(
            f,
            "; frames lost {}, keyframe requests {}, control TCP retransmits {}",
            self.frames_lost, self.keyframe_requests, self.tcp_retrans
        )
    }
}

#[derive(Debug)]
struct Open {
    report: Report,
    start_rx_us: u64,
    end_rx_us: u64,
    last_new_us: u64,
    snap: Snapshot,
}

#[derive(Debug, Default)]
pub struct Bursts {
    epoch_us: u64,
    missing: BTreeMap<u64, Miss>,
    open: Option<Open>,
    next: u64,
    /// Arrival of the newest datagram, and of the one before the latest gap.
    last_rx_us: u64,
    gap_rx_us: Option<u64>,
    pending_outage: u64,
}

impl Bursts {
    pub fn new(now_us: u64) -> Self {
        Self {
            epoch_us: now_us,
            ..Self::default()
        }
    }

    /// An authentic, first-seen datagram.
    pub fn datagram(&mut self, counter: u64, now_us: u64) {
        // A requested counter, possibly beyond everything seen (a frame's lost tail).
        if let Some(m) = self.missing.remove(&counter)
            && let Some(o) = self.open.as_mut()
        {
            o.report.recovered += 1;
            let tries = m.nacks.iter().filter(|&&t| t <= now_us).count().max(1);
            let last = m.nacks.iter().rev().find(|&&t| t <= now_us).copied();
            let r = &mut o.report.retries[(tries - 1).min(RETRIES - 1)];
            let d = last.map_or(0, |t| now_us - t);
            r.n += 1;
            r.sum_us += d;
            r.max_us = r.max_us.max(d);
        } else if counter >= self.next {
            if counter > self.next && self.last_rx_us > 0 {
                // A gap: remember when the stream went quiet.
                self.gap_rx_us.get_or_insert(self.last_rx_us);
                if counter - self.next > MAX_SPAN {
                    self.pending_outage += counter - self.next;
                }
            }
            if let Some(o) = self.open.as_mut() {
                o.end_rx_us = o.end_rx_us.max(now_us);
            }
        }
        self.next = self.next.max(counter + 1);
        self.last_rx_us = now_us;
    }

    /// A `Nack` that was sent.
    pub fn nack(&mut self, ranges: &[CounterRange], now_us: u64, snap: impl FnOnce() -> Snapshot) {
        let open = self.open.get_or_insert_with(|| Open {
            report: Report {
                at_us: now_us - self.epoch_us,
                first: u64::MAX,
                last: 0,
                missing: 0,
                duration_us: 0,
                retries: [Retry::default(); RETRIES],
                recovered: 0,
                abandoned: 0,
                outage_datagrams: 0,
                nacks_sent: 0,
                frames_lost: 0,
                keyframe_requests: 0,
                tcp_retrans: 0,
            },
            start_rx_us: self.gap_rx_us.unwrap_or(self.last_rx_us),
            end_rx_us: self.last_rx_us,
            last_new_us: now_us,
            snap: snap(),
        });
        open.report.nacks_sent += 1;
        for r in ranges {
            for c in r.first..r.first + u64::from(r.len) {
                let m = self.missing.entry(c).or_insert_with(|| {
                    open.report.missing += 1;
                    open.report.first = open.report.first.min(c);
                    open.report.last = open.report.last.max(c);
                    open.last_new_us = now_us;
                    Miss { nacks: Vec::new() }
                });
                m.nacks.push(now_us);
            }
        }
    }

    /// Give up on old counters; returns a burst once it is over.
    pub fn poll(&mut self, now_us: u64, snap: impl FnOnce() -> Snapshot) -> Option<Report> {
        // Counters requested longer ago than the tracker's give-up time never come.
        let gone: Vec<u64> = self
            .missing
            .iter()
            .filter(|(_, m)| {
                m.nacks
                    .first()
                    .is_some_and(|&t| now_us > t + GIVE_UP_US + 5_000)
            })
            .map(|(&c, _)| c)
            .collect();
        for c in gone {
            self.missing.remove(&c);
            if let Some(o) = self.open.as_mut() {
                o.report.abandoned += 1;
            }
        }
        if self.open.is_none() {
            // Nothing requested: an outage alone, or a gap that filled itself.
            if self.pending_outage > 0 && now_us.saturating_sub(self.last_rx_us) < 1_000 {
                let r = Report {
                    at_us: now_us - self.epoch_us,
                    first: self.next,
                    last: self.next,
                    missing: 0,
                    duration_us: now_us - self.gap_rx_us.unwrap_or(now_us),
                    retries: [Retry::default(); RETRIES],
                    recovered: 0,
                    abandoned: 0,
                    outage_datagrams: std::mem::take(&mut self.pending_outage),
                    nacks_sent: 0,
                    frames_lost: 0,
                    keyframe_requests: 0,
                    tcp_retrans: 0,
                };
                self.gap_rx_us = None;
                return Some(r);
            }
            if self.missing.is_empty() {
                self.gap_rx_us = None;
            }
            return None;
        }
        let o = self.open.as_ref()?;
        if !self.missing.is_empty() || now_us.saturating_sub(o.last_new_us) < QUIET_US {
            return None;
        }
        let o = self.open.take()?;
        let snap = snap();
        let mut r = o.report;
        r.duration_us = o.end_rx_us.saturating_sub(o.start_rx_us);
        r.outage_datagrams = std::mem::take(&mut self.pending_outage);
        r.frames_lost = snap.frames_lost - o.snap.frames_lost;
        r.keyframe_requests = snap.keyframe_requests - o.snap.keyframe_requests;
        r.tcp_retrans = snap.tcp_retrans.wrapping_sub(o.snap.tcp_retrans);
        self.gap_rx_us = None;
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(first: u64, len: u16) -> CounterRange {
        CounterRange { first, len }
    }

    #[test]
    fn repaired_burst() {
        let snap = Snapshot::default;
        let mut b = Bursts::new(0);
        for c in 0..10 {
            b.datagram(c, 1_000 + c * 100);
        }
        // 10..15 lost; 15 arrives at 20 ms and reveals the gap.
        b.datagram(15, 20_000);
        b.nack(&[range(10, 5)], 20_010, snap);
        // Retransmits of 10..13 after 3 ms; 14 needs a second request.
        for c in 10..14 {
            b.datagram(c, 23_000);
        }
        b.nack(&[range(14, 1)], 25_010, snap);
        b.datagram(14, 27_010);
        assert!(b.poll(30_000, snap).is_none(), "still quiet-waiting");
        let r = b
            .poll(60_000, || Snapshot {
                frames_lost: 0,
                keyframe_requests: 0,
                tcp_retrans: 1,
            })
            .unwrap();
        assert_eq!((r.first, r.last, r.missing), (10, 14, 5));
        assert_eq!((r.recovered, r.abandoned), (5, 0));
        assert_eq!(r.nacks_sent, 2);
        assert_eq!(r.retries[0].n, 4);
        assert_eq!(r.retries[0].max_us, 2_990);
        assert_eq!(r.retries[1].n, 1);
        assert_eq!(r.retries[1].max_us, 2_000);
        // From the last datagram before the gap (1.9 ms) to the first after it.
        assert_eq!(r.duration_us, 20_000 - 1_900);
        assert_eq!(r.tcp_retrans, 1);
        assert!(r.to_string().contains("repaired 5/5"));
    }

    #[test]
    fn tail_requested_before_anything_later() {
        let snap = Snapshot::default;
        let mut b = Bursts::new(0);
        b.datagram(0, 1_000);
        // Counters 1..=3 (the frame's tail) requested before anything after them arrived.
        b.nack(&[range(1, 3)], 3_000, snap);
        for c in 1..=3 {
            b.datagram(c, 6_000);
        }
        let r = b.poll(3_000 + QUIET_US, snap).unwrap();
        assert_eq!((r.missing, r.recovered, r.abandoned), (3, 3, 0));
        assert_eq!(r.retries[0].max_us, 3_000);
    }

    #[test]
    fn abandoned_and_outage() {
        let snap = Snapshot::default;
        let mut b = Bursts::new(0);
        b.datagram(0, 1_000);
        b.datagram(3, 2_000);
        b.nack(&[range(1, 2)], 2_000, snap);
        assert!(b.poll(50_000, snap).is_none());
        let r = b
            .poll(2_000 + GIVE_UP_US + 6_000 + QUIET_US, || Snapshot {
                frames_lost: 2,
                keyframe_requests: 1,
                tcp_retrans: 0,
            })
            .unwrap();
        assert_eq!((r.missing, r.abandoned, r.recovered), (2, 2, 0));
        assert_eq!((r.frames_lost, r.keyframe_requests), (2, 1));

        // An outage: a jump past MAX_SPAN, never requested.
        b.datagram(4, 200_000);
        b.datagram(4 + MAX_SPAN + 10, 400_000);
        let r = b.poll(400_100, snap).unwrap();
        assert_eq!(r.outage_datagrams, MAX_SPAN + 9);
        assert_eq!(r.duration_us, 200_100);
    }
}
