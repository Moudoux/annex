//! Presentation policies: which decoded frame to commit before which vblank. Pure logic
//! (times in, decisions out) behind [`Present`], unit-tested, and replayed offline on recorded
//! traces (`annex --replay`, [`simulate`]). The default is the FIFO ([`crate::fifo`]); this
//! module's [`Pacer`] is the adaptive playout delay of PLAN 4.4 as first agreed, kept as a
//! debug option (`--scheduler`): on the device it lost to the FIFO (next-session "M3 step 2").
//!
//! How rtshell latches commits (M3 step 2, measured): a commit that arrives while rtshell
//! has no flip pending is rendered at once and shown at the next vblank; one that arrives
//! while a flip is pending waits for that vblank's render and is shown a vblank later. So
//! annex commits on a timer `margin` before the vblank it aims at, at most once per vblank.
//! (Committing from the frame callback, which comes right after rtshell's render, costs two
//! vblanks: 31.9 ms measured.) The default margin is a vblank minus 1 ms: the commit arrives
//! just after the previous vblank, and is shown at the next one whatever rtshell's state: if
//! rtshell has handled that vblank it is idle and renders at once (~15 ms to spare), if not,
//! the render at that vblank takes it. Short margins (4-8 ms) save up to 12 ms but rtshell
//! sometimes needs longer to get the flip in (0.5-4 % of commits measured): the commit
//! shows a vblank late ("slipped"), and every later one then lands on a pending flip too
//! (that mode sustains itself). Two slips in a row -> skip one vblank (resync: rtshell goes
//! idle, one frame dropped); if it keeps slipping right after (rtshell animating), no resync
//! for `resync_backoff`.
//!
//! Each frame gets a commit deadline `capture (PC clock) + base + D`:
//! - `base`: sliding-window minimum of (decoded here - captured on the PC): the fastest
//!   recent path, PC/Surface clock offset included, so no clock sync is needed and slow drift
//!   is tracked.
//! - `D`: the playout delay. A frame decoded after its commit time is late (shown at the next
//!   vblank instead: a skip and a repeat). A second late frame within `attack_window` raises
//!   D by the larger lateness rounded up to whole vblanks (repeats, no skip); a lone late
//!   frame doesn't (raising costs as much now and latency for a minute). Lateness above
//!   `outage` is an outage: D stays, the newest frame is shown at once, and the frames of the
//!   burst that follows (late, but less so) don't count either, until one is on time.
//! - D falls by one vblank when that is safe in hindsight: over the last `decay_window` at
//!   most `decay_budget` frames had less slack (commit time - decoded) than a vblank +
//!   `decay_guard`. In the next idle gap (no frames for `gap_periods` source periods) that is
//!   free; without one, it is done `force_decay_after` later (one counted skip).
//!
//! Tuned on recorded traces (next-session "M3 step 2"): on 5 GHz ch 52/80 MHz the arrival
//! jitter's tail, not its median, sets D; the 60.000 Hz source sweeping across the 59.996 Hz
//! panel adds 0..1 vblank of rounding to every frame's latency.
//!
//! The deadline maps to the first vblank after it (the frame's slot). Consecutive frames keep
//! their phase (`slot = previous slot + source frames elapsed`) while the deadline stays
//! within `hysteresis` of a vblank of it; when it drifts out (panel 59.99 vs 60.00 Hz), the
//! frame is re-phased (one counted skip or repeat). After an idle gap a frame is mapped
//! afresh (free). At each tick, the newest frame due by the next vblank is committed and
//! older due frames are dropped.

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Commit this long before the vblank aimed at.
    pub margin_us: u64,
    /// A frame that arrives after its commit time but this long before its vblank is still
    /// committed for it at once (a short lead risks a slip: 0.5 % of commits at 8 ms); later
    /// than that it is late, and aimed at the vblank after.
    pub late_lead_us: u64,
    /// Fixed D (`ANNEX_PLAYOUT_MS`): no adaptation.
    pub fixed_delay_us: Option<u64>,
    pub initial_delay_us: u64,
    pub outage_us: u64,
    /// Late frames within `attack_window` that raise D: 1 = at once (one repeat, like
    /// rtshell's pipeline with a one-deep mailbox), 2 = a lone late frame doesn't.
    pub attack_after: u32,
    pub attack_window_us: u64,
    pub decay_window_us: u64,
    /// Frames in `decay_window` allowed to have less slack than a vblank + `decay_guard`.
    pub decay_budget: usize,
    pub decay_guard_us: u64,
    pub force_decay_after_us: u64,
    pub base_window_us: u64,
    /// How far (in vblanks) a frame's deadline may drift out of its slot's interval before it
    /// is re-phased.
    pub hysteresis: f64,
    /// A pause of more source periods than this is an idle gap.
    pub gap_periods: i64,
    /// The PC's frame period (60.000 Hz).
    pub source_period_us: f64,
    /// No resync for this long after one that didn't help.
    pub resync_backoff_us: u64,
    /// From the first frame: late frames don't raise D (the stream's start is a burst: the
    /// first keyframe and the datagrams NACKed at session start, ~200 ms).
    pub warmup_us: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            margin_us: 15_700,
            late_lead_us: 8_000,
            fixed_delay_us: None,
            initial_delay_us: 0,
            outage_us: 100_000,
            attack_after: 1,
            attack_window_us: 10_000_000,
            decay_window_us: 60_000_000,
            decay_budget: 0,
            decay_guard_us: 1_000,
            force_decay_after_us: 30_000_000,
            base_window_us: 10_000_000,
            hysteresis: 0.4,
            gap_periods: 3,
            source_period_us: 1e6 / 60.0,
            warmup_us: 2_000_000,
            resync_backoff_us: 2_000_000,
        }
    }
}

/// A decoded frame as the scheduler sees it.
#[derive(Debug, Clone, Copy)]
pub struct FrameIn {
    /// Opaque to the scheduler (annex: the capture buffer).
    pub id: u64,
    pub capture_pc_us: u64,
    /// When it was decoded (our clock): now, when handed in.
    pub decoded_us: u64,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PacerStats {
    pub late: u64,
    pub outages: u64,
    pub delay_up: u64,
    pub delay_down: u64,
    /// Re-phased during continuous motion (counted as an event by the display).
    pub rephased: u64,
    pub dropped: u64,
    /// Commits shown a vblank later than aimed at, and resyncs (skipped vblanks).
    pub slipped: u64,
    pub resyncs: u64,
}

/// A presentation policy, driven by the display: frames in, vblanks in, ticks out.
pub trait Present {
    /// A decoded frame, handed in at `f.decoded_us`.
    fn frame(&mut self, f: FrameIn);
    /// Presentation feedback: vblank `seq` at `t_us`; `refresh_ns` nominal.
    fn vblank(&mut self, t_us: u64, seq: u64, refresh_ns: u32);
    /// A commit aimed at vblank `planned` was shown at `shown`.
    fn presented(&mut self, planned: i64, shown: i64, now: u64);
    /// When to call [`Present::tick`] next; `None` with nothing to do.
    fn next_wake(&self, now: u64) -> Option<u64>;
    /// `can_commit` false (rtshell isn't taking commits): only the dropped frames, nothing
    /// committed, no vblank used.
    fn tick(&mut self, now: u64, can_commit: bool) -> Tick;
    /// A line for the periodic report (counters since the last call).
    fn report(&mut self) -> String;
}

/// What to do at a tick.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// Commit this frame now, aimed at vblank `.1`.
    pub commit: Option<(u64, i64)>,
    /// Frames not to be shown (their buffers can go back).
    pub dropped: Vec<u64>,
}

/// The vblank grid from presentation feedback: vblank `seq` is at `time(seq)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Grid {
    t: u64,
    seq: i64,
    period: f64,
    /// The first feedback, for the period over a long span.
    first: (u64, i64),
}

impl Grid {
    pub(crate) fn time(&self, seq: i64) -> f64 {
        self.t as f64 + (seq - self.seq) as f64 * self.period
    }

    /// Fractional vblank index at time `t`.
    fn index(&self, t: f64) -> f64 {
        self.seq as f64 + (t - self.t as f64) / self.period
    }

    /// The first vblank strictly after `t`.
    pub(crate) fn next_after(&self, t: u64) -> i64 {
        (self.index(t as f64).floor() as i64) + 1
    }
}

/// Minimum over a sliding window, in 1 s buckets.
#[derive(Debug, Default)]
struct MinWindow {
    buckets: VecDeque<(u64, i64)>,
}

impl MinWindow {
    fn push(&mut self, t: u64, v: i64, window: u64) {
        let b = t / 1_000_000;
        match self.buckets.back_mut() {
            Some((tb, m)) if *tb == b => *m = (*m).min(v),
            _ => self.buckets.push_back((b, v)),
        }
        let keep = window.div_ceil(1_000_000);
        while self.buckets.front().is_some_and(|(tb, _)| tb + keep <= b) {
            self.buckets.pop_front();
        }
    }

    fn min(&self) -> Option<i64> {
        self.buckets.iter().map(|(_, m)| *m).min()
    }
}

#[derive(Debug, Clone, Copy)]
struct Queued {
    id: u64,
    slot: i64,
}

#[derive(Debug)]
pub struct Pacer {
    cfg: Config,
    grid: Option<Grid>,
    base: MinWindow,
    delay_us: u64,
    queue: VecDeque<Queued>,
    /// (PC capture time, slot) of the last frame handed in.
    last: Option<(u64, i64)>,
    last_decoded_us: u64,
    /// The last vblank a commit aimed at.
    committed_slot: Option<i64>,
    /// When D last changed.
    changed_us: u64,
    /// The last late frame: (when, lateness), for the attack rule.
    last_late: Option<(u64, f64)>,
    /// After an outage, until a frame is on time: late frames don't count.
    recovering: bool,
    /// (decoded, slack = commit time - decoded) of the frames in `decay_window`.
    slacks: VecDeque<(u64, f64)>,
    first_decoded_us: Option<u64>,
    /// Frames older than one already handed in: dropped at the next tick.
    stale: Vec<u64>,
    /// Consecutive slipped commits; skip the next vblank; when the last resync was.
    slips: u32,
    resync: bool,
    resynced: Option<(u64, i64)>,
    no_resync_until: u64,
    pub stats: PacerStats,
    reported: PacerStats,
}

impl Pacer {
    pub fn new(cfg: Config) -> Self {
        Self {
            delay_us: cfg.fixed_delay_us.unwrap_or(cfg.initial_delay_us),
            cfg,
            grid: None,
            base: MinWindow::default(),
            queue: VecDeque::new(),
            last: None,
            last_decoded_us: 0,
            committed_slot: None,
            changed_us: 0,
            last_late: None,
            recovering: false,
            slacks: VecDeque::new(),
            first_decoded_us: None,
            stale: Vec::new(),
            slips: 0,
            resync: false,
            resynced: None,
            no_resync_until: 0,
            stats: PacerStats::default(),
            reported: PacerStats::default(),
        }
    }

    #[cfg(test)]
    pub fn delay_us(&self) -> u64 {
        self.delay_us
    }

    /// Presentation feedback for a commit aimed at vblank `planned`, shown at `shown`.
    pub fn presented(&mut self, planned: i64, shown: i64, now: u64) {
        if shown <= planned {
            self.slips = 0;
            return;
        }
        self.stats.slipped += 1;
        self.slips += 1;
        // Still slipping right after a resync: rtshell keeps drawing; leave it a while.
        if let Some((t, slot)) = self.resynced
            && planned > slot
            && planned <= slot + 3
        {
            self.resynced = None;
            self.no_resync_until = t + self.cfg.resync_backoff_us;
        }
        if self.slips >= 2 && now >= self.no_resync_until && !self.resync {
            self.resync = true;
        }
    }

    fn period(&self) -> f64 {
        self.grid.map_or(self.cfg.source_period_us, |g| g.period)
    }

    /// Presentation feedback: vblank `seq` happened at `t_us`; `refresh_ns` is the
    /// compositor's nominal period (used until a long span gives a measured one).
    pub fn vblank(&mut self, t_us: u64, seq: u64, refresh_ns: u32) {
        self.grid = Some(Grid::update(self.grid, t_us, seq, refresh_ns));
    }
}

impl Grid {
    /// The grid after presentation feedback (vblank `seq` at `t_us`): anchored there; the
    /// period measured over a long span, nominal (`refresh_ns`) before.
    pub(crate) fn update(grid: Option<Grid>, t_us: u64, seq: u64, refresh_ns: u32) -> Grid {
        let seq = seq as i64;
        let nominal = if refresh_ns > 0 {
            f64::from(refresh_ns) / 1000.0
        } else {
            1e6 / 60.0
        };
        match grid {
            None => Grid {
                t: t_us,
                seq,
                period: nominal,
                first: (t_us, seq),
            },
            Some(g) => {
                let span = seq - g.first.1;
                let period = if span >= 600 {
                    (t_us - g.first.0) as f64 / span as f64
                } else {
                    g.period
                };
                Grid {
                    t: t_us,
                    seq,
                    period,
                    first: g.first,
                }
            }
        }
    }
}

impl Pacer {
    /// D changes by `k` vblanks at `now`: queued frames move with it.
    fn change_delay(&mut self, k: i64, now: u64, shift_queue: bool) {
        let p = self.period();
        self.delay_us = (self.delay_us as i64 + (k as f64 * p).round() as i64).max(0) as u64;
        self.changed_us = now;
        for s in &mut self.slacks {
            s.1 += k as f64 * p;
        }
        if shift_queue {
            for q in &mut self.queue {
                q.slot += k;
            }
            if let Some((_, s)) = self.last.as_mut() {
                *s += k;
            }
        }
    }

    /// A decoded frame, handed in at `f.decoded_us`.
    pub fn frame(&mut self, f: FrameIn) {
        let now = f.decoded_us;
        if self.changed_us == 0 {
            self.changed_us = now;
        }
        let warming = now - *self.first_decoded_us.get_or_insert(now) < self.cfg.warmup_us;
        self.base.push(
            now,
            now as i64 - f.capture_pc_us as i64,
            self.cfg.base_window_us,
        );
        if self.last.is_some_and(|(pc, _)| f.capture_pc_us <= pc) {
            self.stale.push(f.id);
            return;
        }
        let gap = self
            .last
            .is_none_or(|(pc, _)| self.source_frames(f.capture_pc_us, pc) > self.cfg.gap_periods);
        self.last_decoded_us = now;
        let Some(grid) = self.grid else {
            // No vblank seen yet (start): show at once.
            self.queue.push_back(Queued {
                id: f.id,
                slot: i64::MIN,
            });
            return;
        };
        if gap {
            self.maybe_decay(now, true);
        }
        let period = grid.period;
        let base = self.base.min().unwrap_or(0);
        let margin = self.cfg.margin_us as f64;
        let deadline = f.capture_pc_us as f64 + base as f64 + self.delay_us as f64;
        // Fractional index of the vblank this deadline commits for.
        let exact = grid.index(deadline + margin);
        let ideal = exact.ceil() as i64;
        let mut slot = match self.last {
            Some((pc, s)) if !gap => {
                let s2 = s + self.source_frames(f.capture_pc_us, pc).max(0);
                let e = s2 as f64 - exact;
                if e < -self.cfg.hysteresis || e > 1.0 + self.cfg.hysteresis {
                    self.stats.rephased += 1;
                    ideal
                } else {
                    s2
                }
            }
            _ => ideal,
        };
        let lead = self.cfg.late_lead_us.min(self.cfg.margin_us) as f64;
        let slack = grid.time(slot) - lead - now as f64;
        if slack < 0.0 {
            let late = -slack;
            self.stats.late += 1;
            if late > self.cfg.outage_us as f64 {
                self.stats.outages += u64::from(!self.recovering);
                self.recovering = true;
            } else if !self.recovering && !warming && self.cfg.fixed_delay_us.is_none() {
                let prev = self
                    .last_late
                    .filter(|(t, _)| now - t < self.cfg.attack_window_us)
                    .map(|(_, l)| l)
                    .or((self.cfg.attack_after <= 1).then_some(0.0));
                if let Some(prev_late) = prev {
                    let k = (late.max(prev_late) / period).ceil() as i64;
                    self.change_delay(k, now, true);
                    self.stats.delay_up += 1;
                    slot += k;
                    self.last_late = None;
                } else {
                    self.last_late = Some((now, late));
                }
            }
        } else {
            self.recovering = false;
        }
        if !warming && !self.recovering {
            let slack = grid.time(slot) - lead - now as f64;
            self.slacks.push_back((now, slack));
            while self
                .slacks
                .front()
                .is_some_and(|(t, _)| now - t > self.cfg.decay_window_us)
            {
                self.slacks.pop_front();
            }
        }
        self.last = Some((f.capture_pc_us, slot));
        self.queue.push_back(Queued { id: f.id, slot });
    }

    fn source_frames(&self, pc: u64, prev_pc: u64) -> i64 {
        ((pc as f64 - prev_pc as f64) / self.cfg.source_period_us).round() as i64
    }

    /// Lower D by one vblank when the last `decay_window` says it would have been safe: in an
    /// idle gap (free), or forced.
    fn maybe_decay(&mut self, now: u64, idle: bool) {
        if self.cfg.fixed_delay_us.is_some() || self.delay_us == 0 {
            return;
        }
        let since = now.saturating_sub(self.changed_us);
        if since < self.cfg.decay_window_us
            || (!idle && since < self.cfg.decay_window_us + self.cfg.force_decay_after_us)
        {
            return;
        }
        let need = self.period() + self.cfg.decay_guard_us as f64;
        let tight = self.slacks.iter().filter(|(_, s)| *s < need).count();
        if tight > self.cfg.decay_budget {
            return;
        }
        self.change_delay(-1, now, !idle);
        self.stats.delay_down += 1;
    }

    /// When to call [`Self::tick`] next: the commit time of the earliest queued frame, but not
    /// for a vblank already committed for. `None` with nothing queued.
    pub fn next_wake(&self, now: u64) -> Option<u64> {
        if !self.stale.is_empty() {
            return Some(now);
        }
        let first = self.queue.iter().map(|q| q.slot).min()?;
        let Some(g) = self.grid else {
            return Some(now);
        };
        let slot = self.committed_slot.map_or(first, |c| first.max(c + 1));
        let t = g.time(slot) - self.cfg.margin_us as f64;
        Some((t.max(0.0) as u64).max(now))
    }

    /// Called at (or after) a wake time: the frame to commit now, and the ones dropped.
    pub fn tick(&mut self, now: u64) -> Tick {
        let mut out = Tick {
            commit: None,
            dropped: std::mem::take(&mut self.stale),
        };
        self.stats.dropped += out.dropped.len() as u64;
        let target = match self.grid {
            None => i64::MAX,
            Some(g) => {
                self.maybe_decay(now, false);
                // The next vblank a commit now can still make safely: a frame (or wake-up)
                // after its commit time still hits its vblank up to `late_lead` before it.
                let n = g.next_after(now + self.cfg.late_lead_us.min(self.cfg.margin_us));
                if self.committed_slot.is_some_and(|c| n <= c) {
                    return out; // one commit per vblank
                }
                if self.resync && !self.queue.is_empty() {
                    // Leave this vblank empty: rtshell goes idle and the next commit is shown
                    // at its own vblank again.
                    self.resync = false;
                    self.slips = 0;
                    self.resynced = Some((now, n));
                    self.committed_slot = Some(n);
                    self.stats.resyncs += 1;
                    return out;
                }
                n
            }
        };
        let newest = self
            .queue
            .iter()
            .enumerate()
            .filter(|(_, q)| q.slot <= target)
            .map(|(i, _)| i)
            .next_back();
        let Some(i) = newest else {
            return out;
        };
        let mut keep = VecDeque::with_capacity(self.queue.len());
        for (j, q) in self.queue.drain(..).enumerate() {
            if j == i {
                out.commit = Some((q.id, target));
            } else if q.slot <= target && j < i {
                out.dropped.push(q.id);
                self.stats.dropped += 1;
            } else {
                keep.push_back(q);
            }
        }
        self.queue = keep;
        if self.grid.is_some() {
            self.committed_slot = Some(target);
        }
        out
    }
}

impl Present for Pacer {
    fn frame(&mut self, f: FrameIn) {
        Pacer::frame(self, f)
    }
    fn vblank(&mut self, t_us: u64, seq: u64, refresh_ns: u32) {
        Pacer::vblank(self, t_us, seq, refresh_ns)
    }
    fn presented(&mut self, planned: i64, shown: i64, now: u64) {
        Pacer::presented(self, planned, shown, now)
    }
    fn next_wake(&self, now: u64) -> Option<u64> {
        Pacer::next_wake(self, now)
    }
    fn tick(&mut self, now: u64, can_commit: bool) -> Tick {
        if !can_commit {
            let dropped = std::mem::take(&mut self.stale);
            self.stats.dropped += dropped.len() as u64;
            return Tick {
                commit: None,
                dropped,
            };
        }
        Pacer::tick(self, now)
    }
    fn report(&mut self) -> String {
        let (p, l) = (self.stats, self.reported);
        self.reported = p;
        format!(
            "scheduler: D {:.2} ms, base {} us; late {} outages {} D up {} down {} rephased {} slipped {} resyncs {}",
            self.delay_us as f64 / 1000.0,
            self.base.min().map_or("?".into(), |b| b.to_string()),
            p.late - l.late,
            p.outages - l.outages,
            p.delay_up - l.delay_up,
            p.delay_down - l.delay_down,
            p.rephased - l.rephased,
            p.slipped - l.slipped,
            p.resyncs - l.resyncs,
        )
    }
}

/// Offline replay: frames (in decode order) through a [`Pacer`] against a vblank grid of
/// `period_us` starting at `phase_us`, assuming rtshell shows a commit at the vblank it aims
/// at. Returns per frame the vblank it was shown at (`None`: dropped), and the pacer.
pub fn simulate<P: Present>(
    mut p: P,
    frames: &[FrameIn],
    period_us: f64,
    phase_us: f64,
) -> (Vec<Option<i64>>, P) {
    let mut shown = vec![None; frames.len()];
    let vb = |seq: i64| (phase_us + seq as f64 * period_us) as u64;
    let start = frames.first().map_or(0, |f| f.decoded_us);
    let seq0 = ((start as f64 - phase_us) / period_us).floor() as i64;
    p.vblank(vb(seq0), seq0 as u64, (period_us * 1000.0) as u32);
    let mut i = 0;
    let mut now = start;
    loop {
        let wake = p.next_wake(now);
        let next_frame = frames.get(i).map(|f| f.decoded_us);
        match (wake, next_frame) {
            (None, None) => break,
            (Some(w), nf) if nf.is_none_or(|t| w < t) => {
                now = w;
                let t = p.tick(now, true);
                if let Some((id, seq)) = t.commit {
                    shown[id as usize] = Some(seq);
                    p.vblank(vb(seq), seq as u64, (period_us * 1000.0) as u32);
                    p.presented(seq, seq, now);
                }
                if t.commit.is_none() && t.dropped.is_empty() {
                    // Nothing due at this vblank after all (one commit per vblank): next one.
                    now = now.max(w + 1);
                    if let Some(w2) = p.next_wake(now)
                        && w2 <= w
                    {
                        now = w + period_us as u64 / 2;
                    }
                }
            }
            (_, Some(t)) => {
                now = t;
                let mut f = frames[i];
                f.id = i as u64;
                p.frame(f);
                i += 1;
            }
            _ => unreachable!(),
        }
    }
    (shown, p)
}

/// Skips and repeats of a replay, counted as the display counts them.
pub fn events(frames: &[FrameIn], shown: &[Option<i64>], source_period_us: f64) -> (u64, u64) {
    let skips = shown.iter().filter(|s| s.is_none()).count() as u64;
    let mut order: Vec<(i64, u64)> = frames
        .iter()
        .zip(shown)
        .filter_map(|(f, s)| s.map(|s| (s, f.capture_pc_us)))
        .collect();
    order.sort_unstable();
    let mut repeats = 0;
    for w in order.windows(2) {
        let dc = ((w[1].1 as f64 - w[0].1 as f64) / source_period_us).round() as i64;
        let ds = w[1].0 - w[0].0;
        if (1..=3).contains(&dc) && ds > dc {
            repeats += (ds - dc) as u64;
        }
    }
    (skips, repeats)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: f64 = 1e6 / 60.0;
    /// rtshell's panel: 59.996 Hz.
    const PANEL: f64 = 1e6 / 59.996;

    /// Frames captured at 60 Hz from t=1 s, decoded `lat(i)` us later (+ a clock offset).
    fn frames(n: usize, lat: impl Fn(usize) -> f64) -> Vec<FrameIn> {
        let offset = 5_000_000.0; // the Surface's clock is 5 s ahead
        // Decoded in order (P-frames), at least 1 ms apart.
        let mut prev = 0u64;
        (0..n)
            .map(|i| {
                let cap = 1e6 + i as f64 * P;
                prev = ((cap + offset + lat(i)) as u64).max(prev + 1_000);
                FrameIn {
                    id: i as u64,
                    capture_pc_us: cap as u64,
                    decoded_us: prev,
                }
            })
            .collect()
    }

    #[test]
    fn steady_stream_has_no_events() {
        let f = frames(600, |i| 12_000.0 + (i % 7) as f64 * 500.0);
        let (shown, p) = simulate(Pacer::new(Config::default()), &f, P, 3_000.0);
        assert_eq!(events(&f, &shown, P), (0, 0));
        assert_eq!(p.stats.outages, 0);
        // D settles at a vblank or two over the 3 ms of jitter.
        assert!(p.delay_us() <= 2 * P as u64, "D {}", p.delay_us());
    }

    #[test]
    fn late_frame_raises_delay_with_one_repeat() {
        let f = frames(900, |i| {
            if i == 600 {
                12_000.0 + 40_000.0
            } else {
                12_000.0
            }
        });
        let (shown, p) = simulate(Pacer::new(Config::default()), &f, P, 3_000.0);
        let d_before = {
            let (_, p0) = simulate(Pacer::new(Config::default()), &f[..590], P, 3_000.0);
            p0.delay_us()
        };
        let (skips, repeats) = events(&f, &shown, P);
        assert_eq!(skips, 0);
        assert!((1..=3).contains(&repeats), "repeats {repeats}");
        assert!(
            p.delay_us() >= d_before + 40_000 - P as u64,
            "D {}",
            p.delay_us()
        );
        assert_eq!(p.stats.outages, 0);
    }

    #[test]
    fn outage_shows_newest_and_keeps_delay() {
        // 300 ms outage: frames 300..318 arrive together at the end.
        let f = frames(600, |i| {
            if (300..318).contains(&i) {
                12_000.0 + (318 - i) as f64 * P
            } else {
                12_000.0
            }
        });
        let (shown, p) = simulate(Pacer::new(Config::default()), &f, P, 3_000.0);
        assert!(p.stats.outages >= 1);
        assert!(p.delay_us() < 30_000, "D {}", p.delay_us());
        // The burst collapses into the newest; a frame later every frame is shown again.
        let missing: Vec<usize> = (320..600).filter(|&i| shown[i].is_none()).collect();
        assert!(
            missing.is_empty(),
            "not shown {missing:?}, D {}, stats {:?}",
            p.delay_us(),
            p.stats
        );
        let (skips, _) = events(&f, &shown, P);
        assert!(skips <= 18, "skips {skips}");
    }

    #[test]
    fn delay_decays_in_idle_gap() {
        // Motion with a late spell at 3.3 s, 80 s calm, a 1 s gap, more motion.
        let mut f = frames(6000, |i| {
            if (200..202).contains(&i) {
                60_000.0
            } else {
                12_000.0
            }
        });
        f.retain(|x| !(4800..4860).contains(&(x.id as usize)));
        let (shown, p) = simulate(Pacer::new(Config::default()), &f, P, 3_000.0);
        assert!(p.stats.delay_down >= 1);
        let (skips, _) = events(&f, &shown, P);
        assert_eq!(skips, 0);
    }

    #[test]
    fn fixed_delay_never_changes() {
        let cfg = Config {
            fixed_delay_us: Some(30_000),
            ..Config::default()
        };
        let f = frames(600, |i| if i == 300 { 90_000.0 } else { 12_000.0 });
        let (_, p) = simulate(Pacer::new(cfg), &f, P, 3_000.0);
        assert_eq!(p.delay_us(), 30_000);
        assert!(p.stats.late >= 1); // the frame after it, decoded in order, may be late too
    }

    #[test]
    fn drift_rephases_rarely() {
        // 60.000 Hz source on a 59.996 Hz panel: one slot of drift per ~250 s.
        let f = frames(60 * 300, |i| 12_000.0 + (i % 5) as f64 * 400.0);
        let (shown, p) = simulate(Pacer::new(Config::default()), &f, PANEL, 3_000.0);
        let (skips, repeats) = events(&f, &shown, P);
        assert!(skips + repeats <= 4, "skips {skips} repeats {repeats}");
        assert!(p.stats.rephased <= 2, "rephased {}", p.stats.rephased);
    }

    #[test]
    fn one_commit_per_vblank() {
        let f = frames(300, |i| 12_000.0 + if i % 2 == 0 { 0.0 } else { 9_000.0 });
        let (shown, _) = simulate(Pacer::new(Config::default()), &f, P, 3_000.0);
        let mut seqs: Vec<i64> = shown.iter().flatten().copied().collect();
        let n = seqs.len();
        seqs.dedup();
        assert_eq!(seqs.len(), n);
    }

    #[test]
    fn slips_resync_once_then_back_off() {
        let mut p = Pacer::new(Config::default());
        p.vblank(1_000_000, 100, 16_667_000);
        let f = |id, k: u64| FrameIn {
            id,
            capture_pc_us: 10_000_000 + k * 16_667,
            decoded_us: 1_000_000 + k * 16_667,
        };
        p.frame(f(0, 0));
        p.frame(f(1, 1));
        // Two slipped commits -> the next tick leaves its vblank empty.
        p.presented(101, 102, 1_030_000);
        p.presented(102, 103, 1_047_000);
        assert_eq!(p.tick(1_060_000), Tick::default());
        assert_eq!(p.stats.resyncs, 1);
        // Slipping right after the resync: no new resync during the back-off.
        p.presented(105, 106, 1_110_000);
        p.presented(106, 107, 1_127_000);
        assert!(!p.resync);
    }
}
