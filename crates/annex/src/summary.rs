//! The per-session summary (PLAN 7, M4 step 2): one log line when a session ends, with what
//! the 5-second statistics say over the whole session. Always logged (also to the journal);
//! `--stats` adds the 5-second lines there.
//!
//! The display thread adds frames as they are presented or skipped ([`Totals`] in
//! `Shared::summary`); the connection thread starts a session's totals and, when the session
//! ends, logs them with the receive thread's counters ([`line`]).

use std::fmt::Write as _;

use crate::net::receive::Counters;

/// Skips and repeats this soon after the session's first shown frame are the start-up burst
/// (decoder and mailbox settling, ~11-13 per start in M3): counted apart from the rest.
pub const WARMUP_US: u64 = 5_000_000;

/// Latency histogram: 100 us buckets up to 1 s, one overflow bucket; 40 KB however long
/// the session.
#[derive(Debug, Clone)]
pub struct Histogram {
    counts: Vec<u32>,
    over: u32,
    max: u32,
    n: u64,
}

const BUCKET_US: u32 = 100;
const BUCKETS: usize = 10_000;

impl Default for Histogram {
    fn default() -> Self {
        Self {
            counts: vec![0; BUCKETS],
            over: 0,
            max: 0,
            n: 0,
        }
    }
}

impl Histogram {
    pub fn add(&mut self, us: u32) {
        match self.counts.get_mut((us / BUCKET_US) as usize) {
            Some(c) => *c = c.saturating_add(1),
            None => self.over = self.over.saturating_add(1),
        }
        self.max = self.max.max(us);
        self.n += 1;
    }

    pub fn len(&self) -> u64 {
        self.n
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    /// The `p`-th percentile (0-100), to the bucket's upper edge (capped at the maximum);
    /// 0 if empty. Like [`crate::stats::pct`]: the value at rank `(n - 1) * p / 100`.
    pub fn pct(&self, p: u64) -> u32 {
        if self.n == 0 {
            return 0;
        }
        let rank = (self.n - 1) * p.min(100) / 100;
        let mut seen = 0u64;
        for (i, &c) in self.counts.iter().enumerate() {
            seen += u64::from(c);
            if seen > rank {
                return ((i as u32 + 1) * BUCKET_US).min(self.max);
            }
        }
        self.max
    }
}

/// One session's display totals.
#[derive(Debug, Clone, Default)]
pub struct Totals {
    /// annex's session number (0: none yet).
    pub session: u64,
    /// When the session started and its first frame was shown (CLOCK_MONOTONIC, us).
    pub started_us: u64,
    pub first_shown_us: Option<u64>,
    pub shown: u64,
    /// Skips (dropped before a commit, or committed and discarded) and repeated vblanks,
    /// within [`WARMUP_US`] of the first shown frame, and after it.
    pub warmup_skips: u64,
    pub warmup_repeats: u64,
    pub skips: u64,
    pub repeats: u64,
    /// PC capture -> presented after the warm-up (the start-up frames can sit at a high
    /// latency level until the mailbox drains: 226 ms for 12+ frames in a test run), and the
    /// longest within it.
    pub latency: Histogram,
    pub warmup_latency_max: u32,
}

impl Totals {
    pub fn new(session: u64, now_us: u64) -> Self {
        Self {
            session,
            started_us: now_us,
            ..Default::default()
        }
    }

    fn warm(&self, t_us: u64) -> bool {
        self.first_shown_us.is_some_and(|f| t_us >= f + WARMUP_US)
    }

    /// A frame of `session` presented at `t_us`, `repeats` vblanks late; `latency_us` if the
    /// clock offset was known.
    pub fn shown(&mut self, session: u64, t_us: u64, latency_us: Option<u32>, repeats: u64) {
        if session != self.session {
            return;
        }
        self.first_shown_us.get_or_insert(t_us);
        self.shown += 1;
        if self.warm(t_us) {
            self.repeats += repeats;
            if let Some(l) = latency_us {
                self.latency.add(l);
            }
        } else {
            self.warmup_repeats += repeats;
            self.warmup_latency_max = self.warmup_latency_max.max(latency_us.unwrap_or(0));
        }
    }

    /// A frame of `session` skipped at `t_us`.
    pub fn skipped(&mut self, session: u64, t_us: u64) {
        if session != self.session {
            return;
        }
        if self.warm(t_us) {
            self.skips += 1;
        } else {
            self.warmup_skips += 1;
        }
    }

    /// Skips + repeats per 10 s after the warm-up (`None` if there was no time after it).
    pub fn events_per_10s(&self, end_us: u64) -> Option<f64> {
        let from = self.first_shown_us? + WARMUP_US;
        let secs = end_us.checked_sub(from)? as f64 / 1e6;
        (secs > 0.0).then(|| (self.skips + self.repeats) as f64 * 10.0 / secs)
    }
}

/// The summary line of a session that ended at `end_us`: display totals `t` (`None`:
/// headless) and the receive thread's last counters `c` (of the same session).
pub fn line(t: &Totals, c: &Counters, end_us: u64) -> String {
    let ms = |us: u32| f64::from(us) / 1000.0;
    let secs = end_us.saturating_sub(t.started_us) as f64 / 1e6;
    let mut s = format!("session {} summary: {secs:.1} s", t.session);
    if t.first_shown_us.is_some() {
        let rate = t
            .events_per_10s(end_us)
            .map_or("- (under 5 s)".into(), |r| format!("{r:.2}"));
        let _ = write!(
            s,
            "; shown {} frames; after the first 5 s: skips {} repeats {} = {rate} per 10 s, \
             capture->shown p50 {:.1} p99 {:.1} max {:.1} ms; first 5 s: skips {} repeats {}, \
             capture->shown max {:.1} ms",
            t.shown,
            t.skips,
            t.repeats,
            ms(t.latency.pct(50)),
            ms(t.latency.pct(99)),
            ms(t.latency.max()),
            t.warmup_skips,
            t.warmup_repeats,
            ms(t.warmup_latency_max),
        );
    } else {
        s.push_str("; no frame shown");
    }
    let _ = write!(
        s,
        "; frames lost {} keyframe requests {}; datagrams missing {} recovered {} abandoned {}; \
         bursts {}; gaps > 50 ms {}",
        c.reasm.lost,
        c.keyframe_requests,
        c.nack.missing,
        c.nack.recovered,
        c.nack.abandoned,
        c.bursts,
        c.stalls,
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_percentiles_to_the_bucket() {
        let mut h = Histogram::default();
        assert_eq!(h.pct(50), 0);
        for us in [40_050, 40_150, 40_250, 52_000] {
            h.add(us);
        }
        // Ranks: p50 -> index 1 (40_150, bucket 40_100..40_200), p100 -> the maximum.
        assert_eq!(h.pct(50), 40_200);
        assert_eq!(h.pct(100), 52_000);
        assert_eq!(h.len(), 4);
    }

    #[test]
    fn histogram_overflow_keeps_the_maximum() {
        let mut h = Histogram::default();
        h.add(10);
        h.add(2_500_000);
        assert_eq!(h.pct(99), 100); // rank 0: bucket 0, whose upper edge is 100 us
        assert_eq!(h.pct(100), 2_500_000);
        assert_eq!(h.max(), 2_500_000);
    }

    #[test]
    fn p99_ignores_a_rare_outlier() {
        let mut h = Histogram::default();
        for i in 0..1100u32 {
            h.add(45_000 + (i % 30) * 1000);
        }
        for _ in 0..3 {
            h.add(226_300);
        }
        assert!(h.pct(99) < 80_000, "p99 {}", h.pct(99));
        assert_eq!(h.max(), 226_300);
    }

    #[test]
    fn warmup_events_are_counted_apart() {
        let mut t = Totals::new(3, 1_000_000);
        t.skipped(3, 1_100_000); // before the first frame: warm-up
        t.shown(3, 2_000_000, Some(45_000), 0);
        t.shown(3, 2_016_667, Some(45_000), 2);
        t.skipped(3, 6_999_999);
        t.shown(3, 7_000_000, Some(50_000), 1);
        t.skipped(3, 8_000_000);
        t.shown(4, 8_000_000, Some(1), 9); // another session's: ignored
        t.skipped(2, 8_000_000);
        assert_eq!((t.warmup_skips, t.warmup_repeats), (2, 2));
        assert_eq!((t.skips, t.repeats), (1, 1));
        assert_eq!(t.shown, 3);
        assert_eq!(t.latency.len(), 1, "only the frame after the warm-up");
        assert_eq!(t.warmup_latency_max, 45_000);
        // 2 events in the 10 s after the warm-up.
        assert_eq!(t.events_per_10s(17_000_000), Some(2.0));
        assert_eq!(t.events_per_10s(6_000_000), None);
    }

    #[test]
    fn summary_line_reads() {
        let mut t = Totals::new(1, 0);
        t.shown(1, 1_000_000, Some(230_000), 0);
        t.shown(1, 6_000_000, Some(43_600), 0);
        let c = Counters::default();
        let l = line(&t, &c, 26_000_000);
        let head = "session 1 summary: 26.0 s; shown 2 frames; after the first 5 s: skips 0 repeats 0 \
                    = 0.00 per 10 s";
        assert!(l.starts_with(head), "{l}");
        assert!(l.contains("capture->shown max 230.0 ms"), "{l}");
        assert!(l.contains("capture->shown p50 43.6"), "{l}");
        let l = line(&Totals::new(2, 0), &c, 3_000_000);
        assert!(l.contains("no frame shown"), "{l}");
    }
}
