//! Rebuilding frames from video datagrams on the viewer, and asking for missing ones.
//!
//! The stream has an infinite GOP, so a P-frame decodes only if the frame before it did.
//! Rules:
//! - Each fragment is written at `index * MAX_PAYLOAD` of its frame's buffer.
//! - Missing datagrams are requested again by counter ([`crate::nack`]): get the requests
//!   with [`Reassembler::nacks`] and send them as `Nack`. A frame waits while its missing
//!   datagrams may still come.
//! - At most [`SLOTS`] frames are pending. A packet of one more frame declares the oldest
//!   pending frame lost; so does giving up on one of its datagrams
//!   ([`crate::nack::GIVE_UP_US`]), or [`LOSS_TIMEOUT_US`] without a packet for it.
//! - Frames are handed out in order. A complete frame is handed out if it is a keyframe, or
//!   if the frame before it was handed out and no keyframe is awaited. A complete P-frame
//!   after frames never seen waits while datagrams before it are still requested (they
//!   may be those frames). Otherwise it is skipped, and the reassembler waits for a
//!   keyframe ([`Reassembler::needs_keyframe`]).
//! - A complete keyframe supersedes older pending frames.
//! - A keep-alive names the last frame sent, so a frame lost entirely at the end of a burst
//!   is noticed while nothing else is sent (once its datagrams are given up on).
//!
//! Usage: after each [`Reassembler::push`] or [`Reassembler::poll`], call
//! [`Reassembler::pop`] until it returns `None`, then [`Reassembler::nacks`].

use crate::control::CounterRange;
use crate::nack::{self, TAIL_US, Tracker};
use crate::video::{self, Kind, MAX_PAYLOAD, Packet};
use crate::{Error, seq_after};

/// Frames pending at most: ~66 ms at 60 fps, room for a repair after a short burst.
pub const SLOTS: usize = 4;
/// A pending frame with no new packet for this long is lost. Only a safety net: the NACK
/// tracker gives up first.
pub const LOSS_TIMEOUT_US: u64 = 70_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Datagrams of this session accepted (video and keep-alive).
    pub packets: u64,
    pub duplicates: u64,
    /// Datagrams of another session.
    pub stale: u64,
    /// Datagrams of frames already handed out, lost or skipped.
    pub late: u64,
    /// Datagrams that failed to parse or contradict earlier ones of their frame.
    pub invalid: u64,
    pub delivered: u64,
    pub keyframes: u64,
    /// Frames that never completed (including ones never seen).
    pub lost: u64,
    /// Complete frames dropped because a keyframe was awaited.
    pub skipped: u64,
    /// Frames handed out that had to wait for a requested datagram.
    pub repaired: u64,
}

/// A complete, decodable frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub frame: u32,
    pub keyframe: bool,
    pub capture_us: u64,
    /// One of its datagrams (or of a frame before it) was requested again.
    pub repaired: bool,
    pub data: &'a [u8],
}

#[derive(Debug, Default)]
struct Slot {
    active: bool,
    frame: u32,
    /// Counter of fragment 0.
    base: u64,
    count: u16,
    received: u16,
    have: Vec<u64>,
    key: bool,
    capture_us: u64,
    last_us: u64,
    repaired: bool,
    len: usize,
    data: Vec<u8>,
}

impl Slot {
    fn complete(&self) -> bool {
        self.active && self.received == self.count
    }

    fn end(&self) -> u64 {
        self.base + u64::from(self.count)
    }

    fn first_missing(&self) -> Option<u64> {
        let (w, bits) = self
            .have
            .iter()
            .enumerate()
            .find(|(_, b)| **b != u64::MAX)?;
        let i = w as u64 * 64 + u64::from(bits.trailing_ones());
        (i < u64::from(self.count)).then_some(self.base + i)
    }
}

#[derive(Debug)]
pub struct Reassembler {
    session: u32,
    slots: [Slot; SLOTS],
    /// Newest frame handed out, lost or skipped. Packets of frames up to it are late.
    /// Invariant: every pending frame is newer, so gaps can be counted by subtraction.
    finished: u32,
    last_delivered: Option<u32>,
    need_key: bool,
    /// Last frame a keep-alive named, and the keep-alive's counter, until resolved.
    announced: Option<(u32, u64)>,
    /// Slot handed out by the last `pop`, freed on the next call.
    handed: Option<usize>,
    nack: Tracker,
    pub stats: Stats,
}

impl Reassembler {
    pub fn new(session: u32) -> Self {
        Self {
            session,
            slots: Default::default(),
            // Frame numbers start at 0 each session: frames lost before the first one that
            // arrives count as a gap too.
            finished: u32::MAX,
            last_delivered: None,
            need_key: true,
            announced: None,
            handed: None,
            nack: Tracker::default(),
            stats: Stats::default(),
        }
    }

    pub fn session(&self) -> u32 {
        self.session
    }

    /// Nothing more can be decoded until a keyframe arrives.
    pub fn needs_keyframe(&self) -> bool {
        self.need_key
    }

    /// Last frame handed out: what a `KeyframeRequest` reports.
    pub fn last_good(&self) -> Option<u32> {
        self.last_delivered
    }

    pub fn nack_stats(&self) -> nack::Stats {
        self.nack.stats
    }

    /// The control channel's round trip, for the NACK retry interval.
    pub fn set_rtt(&mut self, rtt_us: u64) {
        self.nack.set_rtt(rtt_us);
    }

    /// Requests due now, appended to `out` (one `Nack`'s worth). Call after `poll`/`pop`;
    /// returns whether anything was added.
    pub fn nacks(&mut self, now_us: u64, out: &mut Vec<CounterRange>) -> bool {
        self.nack.due(now_us, out)
    }

    /// Feed one clear-text datagram (tests). Parse errors are counted and returned.
    pub fn push(&mut self, datagram: &[u8], now_us: u64) -> Result<(), Error> {
        match video::parse(datagram) {
            Ok(p) => {
                self.push_packet(&p, now_us);
                Ok(())
            }
            Err(e) => {
                self.stats.invalid += 1;
                Err(e)
            }
        }
    }

    /// Feed one decrypted packet that passed the replay check.
    pub fn push_packet(&mut self, p: &Packet<'_>, now_us: u64) {
        self.release_handed();
        if p.outer.session != self.session {
            self.stats.stale += 1;
            return;
        }
        self.stats.packets += 1;
        let recovered = self.nack.received(p.outer.counter, now_us);
        match p.outer.kind {
            Kind::KeepAlive => self.keep_alive(p.inner.last_sent(), p.outer.counter),
            Kind::Video => self.fragment(p, recovered, now_us),
        }
    }

    /// Time-driven work: tail detection, giving up on datagrams and frames.
    pub fn poll(&mut self, now_us: u64) {
        self.release_handed();
        self.nack.expire(now_us);
        // The newest frame gone quiet before its last datagram: its tail is missing. (An
        // older frame's missing tail shows as a gap before the newer frame's datagrams.)
        if let Some(i) = self.newest() {
            let s = &self.slots[i];
            if !s.complete() && now_us.saturating_sub(s.last_us) >= TAIL_US {
                self.nack.expect(s.end(), now_us);
            }
        }
        // Oldest first, so `finished` stays older than every pending frame. A complete
        // oldest frame is `pop`'s to resolve.
        while let Some(i) = self.oldest() {
            let s = &self.slots[i];
            if s.complete() {
                break;
            }
            let gave_up = s.first_missing().is_some_and(|c| self.nack.is_abandoned(c));
            if !gave_up && now_us.saturating_sub(s.last_us) < LOSS_TIMEOUT_US {
                break;
            }
            self.lose(i);
        }
        self.resolve_announced();
    }

    /// When `poll` next has something to do, if anything (for the caller's poll timeout).
    pub fn deadline_us(&self) -> Option<u64> {
        let safety = self
            .oldest()
            .map(|i| &self.slots[i])
            .filter(|s| !s.complete())
            .map(|s| s.last_us + LOSS_TIMEOUT_US);
        let tail = self
            .newest()
            .map(|i| &self.slots[i])
            .filter(|s| !s.complete() && s.end() > self.nack.next_expected())
            .map(|s| s.last_us + TAIL_US);
        [safety, tail, self.nack.deadline_us()]
            .into_iter()
            .flatten()
            .min()
    }

    /// The next decodable frame, in order. The data stays valid until the next call.
    pub fn pop(&mut self) -> Option<Frame<'_>> {
        self.release_handed();
        loop {
            let oldest = self.oldest()?;
            let s = &self.slots[oldest];
            let gap = s.frame.wrapping_sub(self.finished).wrapping_sub(1);
            let waiting =
                !s.complete() || (gap > 0 && !s.key && self.nack.outstanding_below(s.base));
            if waiting {
                // A complete keyframe behind it makes waiting pointless.
                if self.slots.iter().any(|t| t.complete() && t.key) {
                    self.lose(oldest);
                    continue;
                }
                return None;
            }
            let frame = s.frame;
            let key = s.key;
            // Frames between the last finished one and this one were never seen.
            if gap > 0 {
                self.stats.lost += u64::from(gap);
                self.need_key = true;
            }
            self.finished = frame;
            let decodable =
                key || (!self.need_key && self.last_delivered == Some(frame.wrapping_sub(1)));
            if !decodable {
                self.stats.skipped += 1;
                self.need_key = true;
                self.slots[oldest].active = false;
                continue;
            }
            self.need_key = false;
            self.last_delivered = Some(frame);
            self.stats.delivered += 1;
            self.stats.keyframes += u64::from(key);
            let s = &self.slots[oldest];
            self.stats.repaired += u64::from(s.repaired);
            self.handed = Some(oldest);
            return Some(Frame {
                frame,
                keyframe: key,
                capture_us: s.capture_us,
                repaired: s.repaired,
                data: &s.data[..s.len],
            });
        }
    }

    fn release_handed(&mut self) {
        if let Some(i) = self.handed.take() {
            self.slots[i].active = false;
        }
    }

    fn is_finished(&self, frame: u32) -> bool {
        !seq_after(frame, self.finished)
    }

    fn oldest(&self) -> Option<usize> {
        self.extreme(|a, b| seq_after(b, a))
    }

    fn newest(&self) -> Option<usize> {
        self.extreme(seq_after)
    }

    /// The active slot `better` prefers over all others.
    fn extreme(&self, better: impl Fn(u32, u32) -> bool) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, s) in self.slots.iter().enumerate() {
            if s.active && best.is_none_or(|b| better(s.frame, self.slots[b].frame)) {
                best = Some(i);
            }
        }
        best
    }

    /// Declare the oldest pending frame lost, with any never-seen frames before it.
    fn lose(&mut self, i: usize) {
        debug_assert_eq!(self.oldest(), Some(i));
        let frame = self.slots[i].frame;
        self.slots[i].active = false;
        self.stats.lost += u64::from(frame.wrapping_sub(self.finished));
        self.need_key = true;
        self.finished = frame;
    }

    fn keep_alive(&mut self, last_sent: Option<u32>, counter: u64) {
        if let Some(last) = last_sent
            && !self.is_finished(last)
        {
            self.announced = Some((last, counter));
            self.resolve_announced();
        }
    }

    /// A keep-alive named a frame not finished yet: once nothing is pending and nothing
    /// before the keep-alive is still requested, that frame and those before it are lost.
    fn resolve_announced(&mut self) {
        let Some((last, counter)) = self.announced else {
            return;
        };
        if self.is_finished(last) {
            self.announced = None;
            return;
        }
        if self.slots.iter().any(|s| s.active) || self.nack.outstanding_below(counter) {
            return;
        }
        self.announced = None;
        self.stats.lost += u64::from(last.wrapping_sub(self.finished));
        self.need_key = true;
        self.finished = last;
    }

    fn fragment(&mut self, p: &Packet<'_>, recovered: bool, now_us: u64) {
        let inner = &p.inner;
        let Some(base) = p.outer.counter.checked_sub(u64::from(inner.index)) else {
            self.stats.invalid += 1;
            return;
        };
        if self.is_finished(inner.frame) {
            self.stats.late += 1;
            return;
        }
        let i = match self
            .slots
            .iter()
            .position(|s| s.active && s.frame == inner.frame)
        {
            Some(i) => {
                let s = &self.slots[i];
                if s.count != inner.count || s.key != inner.keyframe() || s.base != base {
                    self.stats.invalid += 1;
                    return;
                }
                i
            }
            None => {
                let i = match self.slots.iter().position(|s| !s.active) {
                    Some(i) => i,
                    None => {
                        let oldest = self.oldest().expect("all slots active");
                        if seq_after(self.slots[oldest].frame, inner.frame) {
                            self.stats.late += 1; // older than everything pending
                            return;
                        }
                        self.lose(oldest);
                        oldest
                    }
                };
                let s = &mut self.slots[i];
                s.active = true;
                s.frame = inner.frame;
                s.base = base;
                s.count = inner.count;
                s.received = 0;
                s.have.clear();
                s.have.resize(usize::from(inner.count).div_ceil(64), 0);
                // Bits past the last fragment count as present, for `first_missing`.
                let tail = usize::from(inner.count) % 64;
                if tail != 0 {
                    *s.have.last_mut().expect("count > 0") = !0 << tail;
                }
                s.key = inner.keyframe();
                s.capture_us = inner.capture_us;
                s.repaired = false;
                s.len = 0;
                let need = usize::from(inner.count) * MAX_PAYLOAD;
                if s.data.len() < need {
                    s.data.resize(need, 0);
                }
                i
            }
        };
        // A retransmit, or arriving while something before it is requested: the frame waits.
        let requested = recovered || self.nack.outstanding_below(p.outer.counter);
        let s = &mut self.slots[i];
        let idx = usize::from(inner.index);
        let bit = 1u64 << (idx % 64);
        if s.have[idx / 64] & bit != 0 {
            self.stats.duplicates += 1;
            return;
        }
        s.have[idx / 64] |= bit;
        let at = idx * MAX_PAYLOAD;
        s.data[at..at + p.payload.len()].copy_from_slice(p.payload);
        if idx + 1 == usize::from(s.count) {
            s.len = at + p.payload.len();
        }
        s.received += 1;
        s.last_us = now_us;
        s.repaired |= requested;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nack::GIVE_UP_US;
    use crate::video::Packetiser;

    const SESSION: u32 = 42;

    struct Sender {
        p: Packetiser,
    }

    impl Sender {
        fn new() -> Self {
            Self {
                p: Packetiser::new(SESSION),
            }
        }

        /// Datagrams of the next frame: `len` bytes whose content encodes the frame number.
        fn frame(&mut self, len: usize, key: bool) -> (u32, Vec<Vec<u8>>) {
            let n = self.p.next_frame();
            let data = expected(n, len);
            let mut out = Vec::new();
            let (_, count) = self
                .p
                .frame(&data, key, u64::from(n) * 16_667, &mut out)
                .unwrap();
            out.truncate(count);
            (n, out)
        }

        fn keep_alive(&mut self) -> Vec<u8> {
            let mut b = Vec::new();
            self.p.keep_alive(0, &mut b);
            b
        }
    }

    fn expected(n: u32, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u32 ^ n.wrapping_mul(2_654_435_761)) as u8)
            .collect()
    }

    fn counter(d: &[u8]) -> u64 {
        video::parse(d).unwrap().outer.counter
    }

    fn push_all(r: &mut Reassembler, dgs: &[Vec<u8>], now: u64) {
        for d in dgs {
            r.push(d, now).unwrap();
        }
    }

    /// Frame numbers handed out, checking their content.
    fn drain(r: &mut Reassembler, lens: &dyn Fn(u32) -> usize) -> Vec<u32> {
        let mut got = Vec::new();
        while let Some(f) = r.pop() {
            assert_eq!(
                f.data,
                &expected(f.frame, lens(f.frame))[..],
                "frame {}",
                f.frame
            );
            assert_eq!(f.capture_us, u64::from(f.frame) * 16_667);
            got.push(f.frame);
        }
        got
    }

    fn nacks(r: &mut Reassembler, now: u64) -> Vec<(u64, u16)> {
        let mut out = Vec::new();
        r.nacks(now, &mut out);
        out.iter().map(|c| (c.first, c.len)).collect()
    }

    #[test]
    fn in_order_stream() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let len = |n: u32| if n == 0 { 5000 } else { 100 + n as usize * 700 };
        let mut got = Vec::new();
        for n in 0..10 {
            let (f, d) = s.frame(len(n), n == 0);
            assert_eq!(f, n);
            push_all(&mut r, &d, 0);
            got.extend(drain(&mut r, &len));
        }
        assert_eq!(got, (0..10).collect::<Vec<_>>());
        assert!(!r.needs_keyframe());
        assert_eq!(r.last_good(), Some(9));
        assert_eq!(nacks(&mut r, 0), vec![]);
        assert_eq!(
            (r.stats.delivered, r.stats.keyframes, r.stats.lost),
            (10, 1, 0)
        );
    }

    #[test]
    fn waits_for_keyframe_at_start() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        assert!(r.needs_keyframe());
        let (_, d) = s.frame(3000, false);
        push_all(&mut r, &d, 0);
        assert_eq!(drain(&mut r, &|_| 3000), Vec::<u32>::new());
        assert_eq!(r.stats.skipped, 1);
        assert!(r.needs_keyframe());
        let (k, d) = s.frame(3000, true);
        push_all(&mut r, &d, 0);
        assert_eq!(drain(&mut r, &|_| 3000), vec![k]);
        assert!(!r.needs_keyframe());
    }

    #[test]
    fn reordered_and_duplicated_fragments() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, mut d) = s.frame(6000, true);
        d.reverse();
        let dup = d[2].clone();
        d.insert(3, dup);
        push_all(&mut r, &d, 0);
        assert_eq!(drain(&mut r, &|_| 6000), vec![0]);
        assert_eq!(r.stats.duplicates, 1);
        // A duplicate after delivery is late, not a second frame.
        r.push(&d[0], 0).unwrap();
        assert_eq!(r.pop(), None);
        assert_eq!(r.stats.late, 1);
    }

    #[test]
    fn one_frame_of_reordering_tolerated() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(3000, true);
        let (_, d1) = s.frame(3000, false);
        // Frame 1's packets overtake the last one of frame 0.
        push_all(&mut r, &d0[..2], 0);
        push_all(&mut r, &d1, 0);
        assert_eq!(r.pop(), None, "frame 1 waits for frame 0");
        r.push(&d0[2], 0).unwrap();
        assert_eq!(drain(&mut r, &|_| 3000), vec![0, 1]);
        assert_eq!(
            r.stats.repaired, 2,
            "both waited for the overtaken fragment"
        );
    }

    #[test]
    fn lost_fragment_is_requested_and_repaired() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let lens = |_| 4000;
        let (_, d) = s.frame(4000, true);
        push_all(&mut r, &d, 0);
        assert_eq!(drain(&mut r, &lens), vec![0]);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[1..], 1_000); // first fragment lost
        let (_, d2) = s.frame(4000, false);
        push_all(&mut r, &d2, 1_000);
        let (_, d3) = s.frame(4000, false);
        push_all(&mut r, &d3, 1_000);
        r.poll(1_000);
        assert_eq!(drain(&mut r, &lens), Vec::<u32>::new(), "all wait");
        assert_eq!(nacks(&mut r, 1_000), vec![(counter(&d1[0]), 1)]);
        assert!(!r.needs_keyframe());
        r.push(&d1[0], 2_000).unwrap(); // the retransmit
        r.poll(2_000);
        assert_eq!(drain(&mut r, &lens), vec![1, 2, 3]);
        assert_eq!(nacks(&mut r, 100_000), vec![]);
        assert_eq!((r.stats.lost, r.stats.skipped, r.stats.repaired), (0, 0, 3));
        assert_eq!(r.nack_stats().recovered, 1);
    }

    #[test]
    fn abandoned_fragment_needs_keyframe() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let lens = |_| 4000;
        let (_, d) = s.frame(4000, true);
        push_all(&mut r, &d, 0);
        drain(&mut r, &lens);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[1..], 1_000);
        let (_, d2) = s.frame(4000, false);
        push_all(&mut r, &d2, 1_000);
        r.poll(1_000 + GIVE_UP_US - 1);
        assert_eq!(drain(&mut r, &lens), Vec::<u32>::new());
        assert!(!r.needs_keyframe());
        r.poll(1_000 + GIVE_UP_US);
        assert_eq!(drain(&mut r, &lens), Vec::<u32>::new());
        assert!(r.needs_keyframe());
        assert_eq!(r.last_good(), Some(0));
        assert_eq!((r.stats.lost, r.stats.skipped), (1, 1));
        let (k, d) = s.frame(4000, true);
        push_all(&mut r, &d, 70_000);
        assert_eq!(drain(&mut r, &lens), vec![k]);
        let (n, d) = s.frame(4000, false);
        push_all(&mut r, &d, 70_000);
        assert_eq!(drain(&mut r, &lens), vec![n]);
    }

    #[test]
    fn one_frame_too_many_pushes_the_oldest_out() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let lens = |_| 2000;
        let (_, d) = s.frame(2000, true);
        push_all(&mut r, &d, 0);
        drain(&mut r, &lens);
        let (_, d1) = s.frame(2000, false);
        push_all(&mut r, &d1[1..], 0);
        for _ in 0..SLOTS - 1 {
            let (_, d) = s.frame(2000, false);
            push_all(&mut r, &d, 0);
        }
        assert_eq!(drain(&mut r, &lens), Vec::<u32>::new());
        assert!(!r.needs_keyframe());
        let (_, d) = s.frame(2000, false);
        push_all(&mut r, &d, 0);
        assert_eq!(drain(&mut r, &lens), Vec::<u32>::new());
        assert!(r.needs_keyframe());
        assert_eq!((r.stats.lost, r.stats.skipped), (1, SLOTS as u64));
    }

    #[test]
    fn complete_keyframe_supersedes_pending_frame() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(4000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 4000);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[..1], 0);
        let (k, d2) = s.frame(4000, true);
        push_all(&mut r, &d2, 0);
        assert_eq!(drain(&mut r, &|_| 4000), vec![k]);
        assert_eq!(r.stats.lost, 1);
        assert!(!r.needs_keyframe());
    }

    #[test]
    fn quiet_frame_has_its_tail_requested() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(4000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 4000);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[..2], 1_000); // last two lost, nothing follows
        assert_eq!(r.deadline_us(), Some(1_000 + TAIL_US));
        r.poll(1_000 + TAIL_US - 1);
        assert_eq!(nacks(&mut r, 1_000 + TAIL_US - 1), vec![]);
        r.poll(1_000 + TAIL_US);
        assert_eq!(nacks(&mut r, 1_000 + TAIL_US), vec![(counter(&d1[2]), 2)]);
        push_all(&mut r, &d1[2..], 4_000);
        assert_eq!(drain(&mut r, &|_| 4000), vec![1]);
    }

    #[test]
    fn quiet_frame_given_up_is_lost() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(4000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 4000);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[..3], 1_000);
        let t_tail = 1_000 + TAIL_US;
        r.poll(t_tail);
        r.poll(t_tail + GIVE_UP_US);
        assert!(r.needs_keyframe());
        assert_eq!(r.deadline_us(), None);
        assert_eq!(r.stats.lost, 1);
        // Its last fragment arriving now is late.
        r.push(&d1[3], t_tail + GIVE_UP_US + 1).unwrap();
        assert_eq!(r.pop(), None);
        assert_eq!(r.stats.late, 1);
    }

    #[test]
    fn safety_timeout_without_tracker() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(4000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 4000);
        let (_, d1) = s.frame(4000, false);
        push_all(&mut r, &d1[..3], 1_000);
        // Never polled during the tail window: the safety net still declares it lost.
        r.poll(1_000 + LOSS_TIMEOUT_US);
        assert!(r.needs_keyframe());
        assert_eq!(r.stats.lost, 1);
    }

    #[test]
    fn keep_alive_reveals_lost_last_frame() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(2000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 2000);
        let (_, lost) = s.frame(2000, false);
        let ka = s.keep_alive();
        r.push(&ka, 1_000).unwrap();
        r.poll(1_000);
        assert!(!r.needs_keyframe(), "frame 1 is being requested");
        assert_eq!(nacks(&mut r, 1_000), vec![(counter(&lost[0]), 2)]);
        r.poll(1_000 + GIVE_UP_US);
        assert!(r.needs_keyframe());
        assert_eq!(r.stats.lost, 1);

        // The same with the retransmit arriving.
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(2000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 2000);
        let (_, d1) = s.frame(2000, false);
        r.push(&s.keep_alive(), 1_000).unwrap();
        r.poll(1_000);
        push_all(&mut r, &d1, 2_000);
        r.poll(2_000);
        assert_eq!(drain(&mut r, &|_| 2000), vec![1]);
        r.poll(100_000);
        assert!(!r.needs_keyframe());
        assert_eq!(r.stats.lost, 0);

        // A keep-alive that names a frame we have changes nothing.
        let mut r2 = Reassembler::new(SESSION);
        let mut s2 = Sender::new();
        r2.push(&s2.keep_alive(), 0).unwrap(); // before any frame
        let (_, d) = s2.frame(2000, true);
        push_all(&mut r2, &d, 0);
        drain(&mut r2, &|_| 2000);
        r2.push(&s2.keep_alive(), 0).unwrap();
        r2.poll(100_000);
        assert!(!r2.needs_keyframe());
        assert_eq!(r2.stats.lost, 0);
    }

    #[test]
    fn frame_never_seen_waits_for_its_retransmit() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(2000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 2000);
        let (_, gone) = s.frame(2000, false);
        let (_, d2) = s.frame(2000, false);
        push_all(&mut r, &d2, 0);
        assert_eq!(drain(&mut r, &|_| 2000), Vec::<u32>::new());
        assert_eq!(nacks(&mut r, 0), vec![(counter(&gone[0]), 2)]);
        push_all(&mut r, &gone, 1_000);
        assert_eq!(drain(&mut r, &|_| 2000), vec![1, 2]);
        assert_eq!(r.stats.lost, 0);
    }

    #[test]
    fn frame_never_seen_given_up_is_a_gap() {
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let (_, d0) = s.frame(2000, true);
        push_all(&mut r, &d0, 0);
        drain(&mut r, &|_| 2000);
        let _gone = s.frame(2000, false);
        let (_, d2) = s.frame(2000, false);
        push_all(&mut r, &d2, 0);
        r.poll(GIVE_UP_US);
        assert_eq!(drain(&mut r, &|_| 2000), Vec::<u32>::new());
        assert!(r.needs_keyframe());
        assert_eq!((r.stats.lost, r.stats.skipped), (1, 1));
    }

    #[test]
    fn other_session_and_inconsistent_packets_ignored() {
        let mut other = Packetiser::new(SESSION + 1);
        let mut out = Vec::new();
        other.frame(&[1; 100], true, 0, &mut out).unwrap();
        let mut r = Reassembler::new(SESSION);
        r.push(&out[0], 0).unwrap();
        assert_eq!(r.pop(), None);
        assert_eq!(r.stats.stale, 1);

        let mut s = Sender::new();
        let (_, d) = s.frame(3000, true);
        r.push(&d[0], 0).unwrap();
        // Same frame number, different fragment count.
        let mut liar = Packetiser::new(SESSION);
        liar.frame(&[0; 100], true, 0, &mut out).unwrap();
        r.push(&out[0], 0).unwrap();
        assert_eq!(r.stats.invalid, 1);
        push_all(&mut r, &d[1..], 0);
        assert_eq!(drain(&mut r, &|_| 3000), vec![0]);
        assert!(r.push(&[0; 3], 0).is_err());
        assert_eq!(r.stats.invalid, 2);
    }

    #[test]
    fn frame_numbers_wrap() {
        let mut r = Reassembler::new(SESSION);
        // Fake the state as if frames up to u32::MAX - 2 had been delivered.
        r.finished = u32::MAX - 2;
        r.last_delivered = Some(u32::MAX - 2);
        r.need_key = false;
        let mut p = Packetiser::new(SESSION);
        let mut out = Vec::new();
        let mut got = Vec::new();
        for n in [u32::MAX - 1, u32::MAX, 0, 1] {
            // Build each datagram by hand with the wanted frame number.
            out.clear();
            p.frame(&expected(n, 1500), false, u64::from(n) * 16_667, &mut out)
                .unwrap();
            for d in &mut out {
                d[16..20].copy_from_slice(&n.to_le_bytes());
            }
            push_all(&mut r, &out, 0);
            got.extend(drain(&mut r, &|_| 1500));
        }
        assert_eq!(got, vec![u32::MAX - 1, u32::MAX, 0, 1]);
        assert_eq!(r.stats.lost, 0);
    }

    #[test]
    fn first_missing_fragment() {
        let mut s = Slot {
            active: true,
            base: 100,
            count: 70,
            ..Slot::default()
        };
        s.have = vec![u64::MAX, u64::MAX]; // all 70 received, padding set
        assert_eq!(s.first_missing(), None);
        s.have[1] &= !(1 << 3);
        assert_eq!(s.first_missing(), Some(100 + 64 + 3));
        s.have[0] &= !(1 << 63);
        assert_eq!(s.first_missing(), Some(100 + 63));
    }

    #[test]
    fn random_loss_without_retransmits_never_hands_out_undecodable_frames() {
        // Simple LCG so the test is deterministic without a rand dependency.
        let mut seed = 0x1234_5678u64;
        let mut rnd = move || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as u32
        };
        let mut s = Sender::new();
        let mut r = Reassembler::new(SESSION);
        let mut last: Option<u32> = None;
        let mut now = 0;
        for n in 0..2000u32 {
            let key = n == 0 || r.needs_keyframe() && rnd() % 4 == 0;
            let len = 500 + (rnd() % 20_000) as usize;
            let (_, d) = s.frame(len, key);
            for dg in &d {
                if rnd() % 100 >= 2 {
                    r.push(dg, now).unwrap();
                }
            }
            now += 16_667;
            r.poll(now);
            while let Some(f) = r.pop() {
                assert!(
                    f.keyframe || last == Some(f.frame.wrapping_sub(1)),
                    "frame {} after {last:?}",
                    f.frame
                );
                last = Some(f.frame);
            }
        }
        // A last frame lost entirely only shows through the keep-alive.
        r.push(&s.keep_alive(), now).unwrap();
        for _ in 0..3 {
            now += LOSS_TIMEOUT_US;
            r.poll(now);
            while r.pop().is_some() {}
        }
        let st = r.stats;
        assert!(st.delivered > 100 && st.lost > 10, "{st:?}");
        assert_eq!(st.delivered + st.lost + st.skipped, 2000, "{st:?}");
    }
}
