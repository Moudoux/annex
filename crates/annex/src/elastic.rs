//! The default presentation (decided 2026-12-12, next-session "Display events"): an elastic FIFO
//! driven by rtshell's frame callbacks, with a rule to come back down a vblank.
//!
//! The mailbox (a new frame replaces one not committed yet) met the < 1 skip/repeat per 10 s
//! gate in M3, but with wider Wi-Fi arrival jitter it gives skip+repeat pairs at its edge: a
//! frame decoded just after its slot is shown a vblank late (repeat), the next one arrives in
//! time, the two meet in the mailbox and the older is replaced (skip), which puts the phase
//! straight back on the edge. Simulated with rtshell's measured commit handling
//! (`scratch/m4/sim/sim3.py`, policy `fifo/d10/a1.5`) on four device traces.
//!
//! - Frames queue in order and are taken one per frame callback (or at once when no callback
//!   is pending), as the mailbox was. A late frame is shown a vblank late (one repeat) and the
//!   frames behind it queue: latency goes up a vblank instead of skipping.
//! - At most `depth` (3) queued: one more drops the oldest. After a stall (rtshell hidden or
//!   busy: the oldest frame waited > `stale_us`) only the newest is kept.
//! - Coming back down: each shown frame's slack is how early it was for the vblank *before*
//!   the one it was shown at (`presented - refresh - render_us - decoded`). Once every frame
//!   shown during the last `window_us` (10 s, and that long since the last level change) had
//!   slack >= `margin_scale` (1.5) x the jitter margin, the next frame due for commit is
//!   dropped (one skip): the one after it is shown where the dropped one would have been, a
//!   vblank earlier. Covers both phases: frames waiting for a callback, and frames committed at
//!   once that wait in rtshell for a pending flip.
//! - Jitter margin: p90 - p5 of arrival (decoded - PC capture) over the last 10 s, 2-12 ms
//!   (12 until 60 frames are in).

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub depth: usize,
    pub stale_us: u64,
    pub window_us: u64,
    pub margin_scale: f64,
    pub margin_lo_us: i64,
    pub margin_hi_us: i64,
    /// rtshell's render must start this long before a vblank to make it.
    pub render_us: i64,
    pub jitter_window_us: u64,
    pub min_samples: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            depth: 3,
            stale_us: 100_000,
            window_us: 10_000_000,
            margin_scale: 1.5,
            margin_lo_us: 2_000,
            margin_hi_us: 12_000,
            render_us: 2_000,
            jitter_window_us: 10_000_000,
            min_samples: 60,
        }
    }
}

impl Config {
    /// The defaults, or (debug) `ANNEX_ELASTIC=W,S`: window W s, margin scale S.
    pub fn from_env() -> Self {
        let d = Self::default();
        let Ok(v) = std::env::var("ANNEX_ELASTIC") else {
            return d;
        };
        let parsed = v
            .split_once(',')
            .and_then(|(w, m)| Some((w.parse::<f64>().ok()?, m.parse::<f64>().ok()?)));
        match parsed {
            Some((w, m)) if w > 0.0 && m >= 0.0 => {
                tracing::info!("elastic: ANNEX_ELASTIC window {w} s, margin scale {m}");
                Self {
                    window_us: (w * 1e6) as u64,
                    margin_scale: m,
                    ..d
                }
            }
            _ => {
                tracing::warn!(
                    "ANNEX_ELASTIC={v}: expected W,S (seconds, margin scale); defaults used"
                );
                d
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Frames dropped to come down a vblank.
    pub downs: u64,
    /// Dropped because the queue was full.
    pub overflow: u64,
    /// Dropped after a stall.
    pub stale: u64,
}

/// What to do now that a commit may be made.
#[derive(Debug, PartialEq, Eq)]
pub struct Take<T> {
    pub dropped: Vec<T>,
    pub commit: Option<T>,
}

pub struct Elastic<T> {
    cfg: Config,
    /// (frame, handed in at us)
    queue: VecDeque<(T, u64)>,
    /// (time, arrival us): arrival = decoded - PC capture (any constant offset).
    arrivals: VecDeque<(u64, i64)>,
    scratch: Vec<i64>,
    margin_us: i64,
    /// Monotonic (presented us, slack us): its front is the minimum since `reset_at`.
    slack: VecDeque<(u64, i64)>,
    /// The last level change (or start).
    reset_at: Option<u64>,
    drop_next: bool,
    pub stats: Stats,
    reported: Stats,
}

impl<T> Elastic<T> {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            queue: VecDeque::new(),
            arrivals: VecDeque::new(),
            scratch: Vec::new(),
            margin_us: cfg.margin_hi_us,
            slack: VecDeque::new(),
            reset_at: None,
            drop_next: false,
            stats: Stats::default(),
            reported: Stats::default(),
        }
    }

    /// Forget the timing history (a new session: another stream, another clock offset).
    /// Queued frames stay; see [`Elastic::drain`].
    pub fn restart(&mut self) {
        self.arrivals.clear();
        self.margin_us = self.cfg.margin_hi_us;
        self.slack.clear();
        self.reset_at = None;
        self.drop_next = false;
    }

    /// All queued frames (not to be shown).
    pub fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
        self.queue.drain(..).map(|(f, _)| f)
    }

    #[cfg(test)]
    fn margin_us(&self) -> i64 {
        self.margin_us
    }

    /// A decoded frame handed in at `now`, captured at `capture_pc_us` on the PC's clock.
    /// Returns a frame dropped to make room, if any.
    pub fn push(&mut self, f: T, now: u64, capture_pc_us: u64) -> Option<T> {
        self.reset_at.get_or_insert(now);
        self.arrival(now, now as i64 - capture_pc_us as i64);
        self.check_down(now);
        self.queue.push_back((f, now));
        if self.queue.len() > self.cfg.depth {
            self.stats.overflow += 1;
            self.level_changed(now);
            return self.queue.pop_front().map(|(f, _)| f);
        }
        None
    }

    /// No frame callback is pending (or one just came): what to commit now.
    pub fn take(&mut self, now: u64) -> Take<T> {
        let mut dropped = Vec::new();
        while self.queue.len() > 1
            && self
                .queue
                .front()
                .is_some_and(|(_, t)| now.saturating_sub(*t) > self.cfg.stale_us)
        {
            self.stats.stale += 1;
            dropped.extend(self.queue.pop_front().map(|(f, _)| f));
        }
        if !dropped.is_empty() {
            self.level_changed(now);
        }
        if self.drop_next
            && let Some((f, _)) = self.queue.pop_front()
        {
            self.drop_next = false;
            self.stats.downs += 1;
            dropped.push(f);
        }
        Take {
            dropped,
            commit: self.queue.pop_front().map(|(f, _)| f),
        }
    }

    /// A frame handed in at `decoded_us` was shown at `presented_us`; `refresh_us` the period.
    pub fn presented(&mut self, decoded_us: u64, presented_us: u64, refresh_us: u64) {
        let slack =
            presented_us as i64 - refresh_us as i64 - self.cfg.render_us - decoded_us as i64;
        while self.slack.back().is_some_and(|(_, s)| *s >= slack) {
            self.slack.pop_back();
        }
        self.slack.push_back((presented_us, slack));
    }

    fn level_changed(&mut self, now: u64) {
        self.reset_at = Some(now);
        self.slack.clear();
    }

    fn check_down(&mut self, now: u64) {
        let Some(reset) = self.reset_at else {
            return;
        };
        if self.drop_next || now.saturating_sub(reset) < self.cfg.window_us {
            return;
        }
        let from = now.saturating_sub(self.cfg.window_us);
        while self.slack.front().is_some_and(|(t, _)| *t < from) {
            self.slack.pop_front();
        }
        let need = (self.margin_us as f64 * self.cfg.margin_scale) as i64;
        if self.slack.front().is_some_and(|(_, s)| *s >= need) {
            self.drop_next = true;
            self.level_changed(now);
        }
    }

    fn arrival(&mut self, now: u64, a: i64) {
        self.arrivals.push_back((now, a));
        let from = now.saturating_sub(self.cfg.jitter_window_us);
        while self.arrivals.front().is_some_and(|(t, _)| *t < from) {
            self.arrivals.pop_front();
        }
        let n = self.arrivals.len();
        if n < self.cfg.min_samples {
            self.margin_us = self.cfg.margin_hi_us;
            return;
        }
        self.scratch.clear();
        self.scratch.extend(self.arrivals.iter().map(|(_, a)| *a));
        let (hi_i, lo_i) = (n * 90 / 100, n * 5 / 100);
        let hi = *self.scratch.select_nth_unstable(hi_i).1;
        let lo = *self.scratch[..hi_i].select_nth_unstable(lo_i).1;
        self.margin_us = (hi - lo).clamp(self.cfg.margin_lo_us, self.cfg.margin_hi_us);
    }

    /// A line for the periodic report (counters since the last call).
    pub fn report(&mut self) -> String {
        let (s, r) = (self.stats, self.reported);
        self.reported = s;
        format!(
            "elastic: margin {:.1} ms, downs {}, overflow {}, stale {}",
            self.margin_us as f64 / 1000.0,
            s.downs - r.downs,
            s.overflow - r.overflow,
            s.stale - r.stale
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 16_667;

    fn cfg() -> Config {
        Config {
            min_samples: 10,
            ..Config::default()
        }
    }

    #[test]
    fn fifo_order_and_overflow() {
        let mut e = Elastic::new(cfg());
        for i in 0..3 {
            assert_eq!(e.push(i, 1000 + i, 0), None);
        }
        assert_eq!(e.push(3, 1003, 0), Some(0));
        assert_eq!(e.stats.overflow, 1);
        let t = e.take(1004);
        assert_eq!((t.dropped, t.commit), (vec![], Some(1)));
        assert_eq!(e.take(1005).commit, Some(2));
        assert_eq!(e.take(1006).commit, Some(3));
        assert_eq!(e.take(1007).commit, None);
    }

    #[test]
    fn stall_keeps_the_newest() {
        let mut e = Elastic::new(cfg());
        e.push(0, 0, 0);
        e.push(1, P, 0);
        e.push(2, 2 * P, 0);
        let t = e.take(2 * P + 100_000);
        assert_eq!((t.dropped, t.commit), (vec![0, 1], Some(2)));
        assert_eq!(e.stats.stale, 2);
    }

    #[test]
    fn margin_is_the_spread() {
        let mut e = Elastic::new(cfg());
        assert_eq!(e.margin_us(), 12_000);
        for i in 0..100u64 {
            e.push((), i * P, i * P - (i % 100) * 100);
            e.take(i * P);
        }
        // Delays 0.0-9.9 ms: p90 - p5 = 9.0 - 0.5 = 8.5 ms.
        assert_eq!(e.margin_us(), 8_500);
    }

    /// Frames arriving with steady timing, shown `level` vblanks after the vblank they could
    /// have made: comes down once per window while the slack allows it.
    #[test]
    fn comes_down_after_a_window_with_slack() {
        let mut e = Elastic::new(cfg());
        let mut downs_at = Vec::new();
        // Arrive 3 ms after each vblank (constant delay: margin 2 ms, need 3 ms), shown two
        // vblanks later: the vblank before had 16.667 - 3 - 2 = 11.7 ms of slack.
        let mut level = 2;
        for k in 1..2000u64 {
            let now = k * P + 3000;
            e.push(k, now, now - 2_000);
            let t = e.take(now);
            if !t.dropped.is_empty() {
                downs_at.push(k);
                level -= 1;
            }
            // At level 1 (shown at the next vblank) the slack is 16.667 - 3 - 2 - 16.667 < 0.
            if t.commit.is_some() {
                e.presented(now, (k + level) * P, P);
            }
        }
        assert_eq!(e.margin_us(), 2_000);
        assert_eq!(downs_at.len(), 1, "{downs_at:?}");
        // The first window starts with the first frame: ~10 s = 600 frames later.
        assert!((600..=602).contains(&downs_at[0]), "{downs_at:?}");
    }

    #[test]
    fn no_down_without_slack() {
        let mut e = Elastic::new(cfg());
        // Arrive 12 ms after a vblank, shown at the next but one: 16.667 - 12 - 2 = 2.7 ms of
        // slack, under 1.5 x the 2 ms margin.
        for k in 1..2000u64 {
            let now = k * P + 12_000;
            e.push(k, now, now - 2_000);
            let t = e.take(now);
            assert!(t.dropped.is_empty(), "dropped at {k}");
            e.presented(now, (k + 2) * P, P);
        }
    }

    #[test]
    fn one_late_frame_blocks_a_window() {
        let mut e = Elastic::new(cfg());
        let mut downs = Vec::new();
        for k in 1..1500u64 {
            let now = k * P + 3000;
            e.push(k, now, now - 2_000);
            let t = e.take(now);
            if !t.dropped.is_empty() {
                downs.push(k);
            }
            // Frame 500 had no slack at all.
            let shown = if k == 500 { now + 2000 } else { (k + 2) * P };
            e.presented(now, shown, P);
        }
        // Not before 500 + 600 frames: the late one must leave the window first.
        assert_eq!(downs.len(), 1, "{downs:?}");
        assert!(downs[0] >= 1100, "{downs:?}");
    }
}
