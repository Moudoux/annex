//! A debug presentation (`--fifo`; briefly planned as the default on 2026-12-11): a short FIFO, one
//! frame per vblank, committed by a timer just after the previous vblank.
//!
//! Measured on 52/80: rtshell with a one-deep mailbox already behaves like this (a commit on
//! a pending flip waits for the next render, so two frames in one interval are both shown,
//! one vblank apart) and beat the adaptive playout delay: 0.02 vs 0.14 skips/repeats per
//! 10 s on full-screen motion, 52.9 vs 58.3 ms capture->shown. This makes that behaviour
//! explicit and independent of when frame callbacks come:
//!
//! - Frames queue in order, at most `depth` (2: what the mailbox plus rtshell's pending
//!   commit hold); one more drops the oldest (a skip). Older than one already seen: dropped.
//! - A tick commits the oldest frame for the next vblank it can still make with `late_lead`
//!   to spare, at most one per vblank. Ticks come `margin` before the vblank: a vblank minus
//!   1 ms, i.e. just after the previous one, where rtshell takes the commit whatever its state
//!   (shown at that vblank either way; shorter leads sometimes slip).
//! - A late frame is simply shown a vblank later (one repeat); the frames behind it then
//!   queue, latency rises a vblank (elastic). That backlog is trimmed with one counted skip
//!   once it hasn't been needed for `trim_after` (a frame was waiting behind every commit).
//!   In an idle gap (KWin sends nothing) the queue drains for free.
//! - Commits shown a vblank late ("slipped"): rtshell had a flip pending when the commit came,
//!   e.g. after one render of its own (`empty=1` in its frame stats), and from then on every
//!   commit lands on a pending flip. After `resync_after` slips in a row: skip one vblank to
//!   get back (resync, one frame dropped). If it slips again right after, retry after a
//!   back-off (1 s, doubling up to 8 s: rtshell animating). Measured: one entry in 10 min
//!   cost 120 s at +16.7 ms with a slow rule.
//! - Hidden (Home): rtshell shows nothing; the queue keeps the newest frames, so the return
//!   shows the newest.

use std::collections::VecDeque;

use crate::pacing::{FrameIn, Grid, Present, Tick};

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub depth: usize,
    pub margin_us: u64,
    pub late_lead_us: u64,
    pub trim_after_us: u64,
    pub resync_after: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            depth: 2,
            margin_us: 15_700,
            late_lead_us: 8_000,
            trim_after_us: 60_000_000,
            resync_after: 3,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Dropped: queue overflow, stale, trims.
    pub overflow: u64,
    pub stale: u64,
    pub trims: u64,
    pub slipped: u64,
    pub resyncs: u64,
    /// Commits with a frame left waiting behind them.
    pub backlogged: u64,
    pub commits: u64,
}

#[derive(Debug)]
pub struct Fifo {
    cfg: Config,
    grid: Option<Grid>,
    queue: VecDeque<(u64, u64)>,
    last_pc: Option<u64>,
    committed_slot: Option<i64>,
    dropped: Vec<u64>,
    /// Since when every commit had a frame waiting behind it.
    backlog_since: Option<u64>,
    /// Slips in a row; the last resync (when, aimed vblank) and the back-off.
    slips: u32,
    resynced: Option<(u64, i64)>,
    backoff_us: u64,
    no_resync_until: u64,
    resync: bool,
    pub stats: Stats,
    reported: Stats,
}

impl Fifo {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            grid: None,
            queue: VecDeque::new(),
            last_pc: None,
            committed_slot: None,
            dropped: Vec::new(),
            backlog_since: None,
            slips: 0,
            resynced: None,
            backoff_us: 1_000_000,
            no_resync_until: 0,
            resync: false,
            stats: Stats::default(),
            reported: Stats::default(),
        }
    }

    fn lead(&self) -> u64 {
        self.cfg.late_lead_us.min(self.cfg.margin_us)
    }
}

impl Present for Fifo {
    fn frame(&mut self, f: FrameIn) {
        if self.last_pc.is_some_and(|pc| f.capture_pc_us <= pc) {
            self.stats.stale += 1;
            self.dropped.push(f.id);
            return;
        }
        self.last_pc = Some(f.capture_pc_us);
        self.queue.push_back((f.id, f.capture_pc_us));
        while self.queue.len() > self.cfg.depth {
            let (id, _) = self.queue.pop_front().unwrap();
            self.stats.overflow += 1;
            self.dropped.push(id);
        }
    }

    fn vblank(&mut self, t_us: u64, seq: u64, refresh_ns: u32) {
        self.grid = Some(Grid::update(self.grid, t_us, seq, refresh_ns));
    }

    fn presented(&mut self, planned: i64, shown: i64, now: u64) {
        if shown <= planned {
            self.slips = 0;
            if self.resynced.is_some_and(|(_, slot)| planned > slot + 10) {
                // The last resync held: back to the short back-off.
                self.resynced = None;
                self.backoff_us = 1_000_000;
            }
            return;
        }
        self.stats.slipped += 1;
        self.slips += 1;
        if let Some((t, slot)) = self.resynced
            && planned <= slot + 10
        {
            // Slipping again right after a resync: wait, longer each time.
            self.resynced = None;
            self.no_resync_until = t + self.backoff_us;
            self.backoff_us = (self.backoff_us * 2).min(8_000_000);
        }
        if self.slips >= self.cfg.resync_after && now >= self.no_resync_until {
            self.resync = true;
        }
    }

    fn next_wake(&self, now: u64) -> Option<u64> {
        if !self.dropped.is_empty() {
            return Some(now);
        }
        if self.queue.is_empty() {
            return None;
        }
        let Some(g) = self.grid else {
            return Some(now);
        };
        let mut n = g.next_after(now + self.lead());
        if let Some(c) = self.committed_slot {
            n = n.max(c + 1);
        }
        let t = g.time(n) - self.cfg.margin_us as f64;
        Some((t.max(0.0) as u64).max(now))
    }

    fn tick(&mut self, now: u64, can_commit: bool) -> Tick {
        let mut out = Tick {
            commit: None,
            dropped: std::mem::take(&mut self.dropped),
        };
        if !can_commit {
            return out;
        }
        let target = match self.grid {
            None => i64::MAX,
            Some(g) => {
                let n = g.next_after(now + self.lead());
                if self.committed_slot.is_some_and(|c| n <= c) {
                    return out;
                }
                n
            }
        };
        if self.queue.is_empty() {
            return out;
        }
        if self.resync {
            // Leave this vblank empty (rtshell goes idle), and drop a frame so the queue
            // doesn't grow by it.
            self.resync = false;
            self.slips = 0;
            self.resynced = Some((now, target));
            self.stats.resyncs += 1;
            if self.grid.is_some() {
                self.committed_slot = Some(target);
            }
            if self.queue.len() > 1 {
                out.dropped.push(self.queue.pop_front().unwrap().0);
            }
            return out;
        }
        // The backlog wasn't needed for `trim_after`: drop the oldest, show the next.
        if self.queue.len() > 1
            && self
                .backlog_since
                .is_some_and(|t| now - t >= self.cfg.trim_after_us)
        {
            out.dropped.push(self.queue.pop_front().unwrap().0);
            self.stats.trims += 1;
            self.backlog_since = None;
        }
        let (id, _) = self.queue.pop_front().unwrap();
        out.commit = Some((id, target));
        self.stats.commits += 1;
        if self.queue.is_empty() {
            self.backlog_since = None;
        } else {
            self.stats.backlogged += 1;
            self.backlog_since.get_or_insert(now);
        }
        if self.grid.is_some() {
            self.committed_slot = Some(target);
        }
        out
    }

    fn report(&mut self) -> String {
        let (s, l) = (self.stats, self.reported);
        self.reported = s;
        format!(
            "fifo: queued {}; commits {} with backlog {}; dropped: overflow {} stale {} trims {}; slipped {} resyncs {}",
            self.queue.len(),
            s.commits - l.commits,
            s.backlogged - l.backlogged,
            s.overflow - l.overflow,
            s.stale - l.stale,
            s.trims - l.trims,
            s.slipped - l.slipped,
            s.resyncs - l.resyncs,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing::{events, simulate};

    const P: f64 = 1e6 / 60.0;
    /// Vblanks 0-2.4 ms before the frames arrive (as measured: arrivals soon after a vblank).
    const PHASE: f64 = 12_000.0;

    /// 60 Hz frames decoded `lat(i)` us after capture, in order.
    fn frames(n: usize, lat: impl Fn(usize) -> f64) -> Vec<FrameIn> {
        let mut prev = 0u64;
        (0..n)
            .map(|i| {
                let cap = 1e6 + i as f64 * P;
                prev = ((cap + 3e6 + lat(i)) as u64).max(prev + 1_000);
                FrameIn {
                    id: i as u64,
                    capture_pc_us: cap as u64,
                    decoded_us: prev,
                }
            })
            .collect()
    }

    #[test]
    fn steady_stream_shows_every_frame() {
        let f = frames(600, |i| 12_000.0 + (i % 5) as f64 * 600.0);
        let (shown, _) = simulate(Fifo::new(Config::default()), &f, P, PHASE);
        assert_eq!(events(&f, &shown, P), (0, 0));
    }

    #[test]
    fn late_frame_costs_one_repeat_and_no_skip() {
        let f = frames(600, |i| {
            if i == 300 {
                12_000.0 + 10_000.0
            } else {
                12_000.0
            }
        });
        let (shown, q) = simulate(Fifo::new(Config::default()), &f, P, PHASE);
        let (skips, repeats) = events(&f, &shown, P);
        assert_eq!(skips, 0);
        assert_eq!(repeats, 1);
        // The frames behind it queue: a backlog from there on.
        assert!(q.stats.backlogged > 200, "{:?}", q.stats);
    }

    #[test]
    fn unneeded_backlog_is_trimmed_once() {
        // A late frame at 2 s, then 70 s of steady frames: one trim (a skip) brings latency back.
        let f = frames(60 * 72, |i| if i == 120 { 22_000.0 } else { 12_000.0 });
        let (shown, q) = simulate(Fifo::new(Config::default()), &f, P, PHASE);
        assert_eq!(q.stats.trims, 1, "{:?}", q.stats);
        let (skips, repeats) = events(&f, &shown, P);
        assert_eq!((skips, repeats), (1, 1));
    }

    #[test]
    fn burst_keeps_the_newest() {
        // 200 ms outage, then 12 frames at once.
        let f = frames(300, |i| {
            if (150..162).contains(&i) {
                12_000.0 + (162 - i) as f64 * P
            } else {
                12_000.0
            }
        });
        let (shown, q) = simulate(Fifo::new(Config::default()), &f, P, PHASE);
        assert!(q.stats.overflow >= 9, "{:?}", q.stats);
        let missing: Vec<usize> = (163..300).filter(|&i| shown[i].is_none()).collect();
        assert!(missing.is_empty(), "not shown {missing:?} {:?}", q.stats);
    }

    #[test]
    fn slipping_resyncs() {
        let mut q = Fifo::new(Config::default());
        q.vblank(1_000_000, 100, 16_667_000);
        for k in 0..3 {
            q.frame(FrameIn {
                id: k,
                capture_pc_us: 9_000_000 + k * 16_667,
                decoded_us: 1_001_000 + k * 1_000,
            });
        }
        q.presented(101, 102, 1_000_000);
        q.presented(102, 103, 1_017_000);
        q.presented(103, 104, 1_034_000);
        let t = q.tick(1_002_000, true);
        assert_eq!(t.commit, None);
        assert_eq!(q.stats.resyncs, 1);
    }
}
