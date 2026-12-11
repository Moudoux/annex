//! The PC's copy of recently sent datagrams, for answering a `Nack` (PLAN 4.2).
//!
//! Datagrams are kept sealed: a retransmit is the same bytes with the same counter, which
//! the viewer's replay window accepts once because the original never arrived (and drops
//! if both do). The last [`FRAMES`] frames are kept, at most [`MAX_BYTES`], and the last
//! [`KEEP_ALIVES`] keep-alives (a lost keep-alive is a gap in the counters like any other).

use std::collections::VecDeque;

use crate::Error;
use crate::control::CounterRange;
use crate::video;

/// Frames kept: ~270 ms at 60 fps, well past the viewer's give-up time.
pub const FRAMES: usize = 16;
/// Bytes kept at most (a keyframe is ~70 kB; the newest frame is always kept).
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const KEEP_ALIVES: usize = 4;
/// Most datagrams resent for one `Nack`.
pub const MAX_PER_NACK: usize = 256;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub nacks: u64,
    /// Datagrams found and handed out for resending.
    pub resent: u64,
    /// Requested counters no longer (or never) kept.
    pub unknown: u64,
    /// Requested counters beyond [`MAX_PER_NACK`] in one `Nack`.
    pub over_limit: u64,
}

#[derive(Debug, Default)]
struct Stored {
    first: u64,
    count: usize,
    bytes: usize,
    datagrams: Vec<Vec<u8>>,
}

impl Stored {
    fn get(&self, counter: u64) -> Option<&[u8]> {
        let i = counter.checked_sub(self.first)?;
        (i < self.count as u64).then(|| &self.datagrams[i as usize][..])
    }
}

#[derive(Debug, Default)]
pub struct History {
    frames: VecDeque<Stored>,
    keep_alives: VecDeque<Stored>,
    /// Evicted entries, reused so steady state doesn't allocate.
    spare: Vec<Stored>,
    bytes: usize,
    pub stats: Stats,
}

impl History {
    /// Keep a copy of one frame's sealed datagrams (consecutive counters, in order).
    pub fn store_frame(&mut self, datagrams: &[Vec<u8>]) -> Result<(), Error> {
        let s = self.fill(datagrams)?;
        self.bytes += s.bytes;
        self.frames.push_back(s);
        while self.frames.len() > FRAMES || (self.bytes > MAX_BYTES && self.frames.len() > 1) {
            let old = self.frames.pop_front().expect("not empty");
            self.bytes -= old.bytes;
            self.spare.push(old);
        }
        Ok(())
    }

    /// Keep a copy of a sealed keep-alive.
    pub fn store_keep_alive(&mut self, datagram: &[u8]) -> Result<(), Error> {
        let s = self.fill(&[datagram])?;
        self.keep_alives.push_back(s);
        if self.keep_alives.len() > KEEP_ALIVES {
            let old = self.keep_alives.pop_front().expect("not empty");
            self.spare.push(old);
        }
        Ok(())
    }

    fn fill<D: AsRef<[u8]>>(&mut self, datagrams: &[D]) -> Result<Stored, Error> {
        let first = datagrams.first().ok_or(Error::Invalid("no datagrams"))?;
        let (outer, _) = video::parse_outer(first.as_ref())?;
        let mut s = self.spare.pop().unwrap_or_default();
        s.first = outer.counter;
        s.count = datagrams.len();
        s.bytes = 0;
        if s.datagrams.len() < datagrams.len() {
            s.datagrams.resize_with(datagrams.len(), Vec::new);
        }
        for (dst, src) in s.datagrams.iter_mut().zip(datagrams) {
            dst.clear();
            dst.extend_from_slice(src.as_ref());
            s.bytes += dst.len();
        }
        Ok(s)
    }

    /// The sealed datagram with this counter, if kept.
    pub fn get(&self, counter: u64) -> Option<&[u8]> {
        // Newest first: requests are nearly always for the last few frames.
        self.frames
            .iter()
            .rev()
            .chain(self.keep_alives.iter().rev())
            .find_map(|s| s.get(counter))
    }

    /// Counters of a `Nack` that can be resent, in request order, appended to `out` (at
    /// most [`MAX_PER_NACK`]). Fetch each with [`History::get`].
    pub fn answer(&mut self, ranges: &[CounterRange], out: &mut Vec<u64>) {
        self.stats.nacks += 1;
        let mut taken = 0;
        for r in ranges {
            for c in r.first..r.first.saturating_add(u64::from(r.len)) {
                if taken == MAX_PER_NACK {
                    self.stats.over_limit += 1;
                } else if self.get(c).is_some() {
                    out.push(c);
                    taken += 1;
                    self.stats.resent += 1;
                } else {
                    self.stats.unknown += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Packetiser;

    fn frame(p: &mut Packetiser, len: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let (_, n) = p.frame(&vec![7; len], false, 0, &mut out).unwrap();
        out.truncate(n);
        out
    }

    fn range(first: u64, len: u16) -> CounterRange {
        CounterRange { first, len }
    }

    #[test]
    fn finds_datagrams_by_counter() {
        let mut p = Packetiser::new(1);
        let mut h = History::default();
        let f0 = frame(&mut p, 3000); // counters 0..3
        h.store_frame(&f0).unwrap();
        let mut ka = Vec::new();
        p.keep_alive(0, &mut ka); // 3
        h.store_keep_alive(&ka).unwrap();
        let f1 = frame(&mut p, 1300); // 4..6
        h.store_frame(&f1).unwrap();
        assert_eq!(h.get(1), Some(&f0[1][..]));
        assert_eq!(h.get(3), Some(&ka[..]));
        assert_eq!(h.get(5), Some(&f1[1][..]));
        assert_eq!(h.get(6), None);
        let mut out = Vec::new();
        h.answer(&[range(2, 3), range(9, 1)], &mut out);
        assert_eq!(out, vec![2, 3, 4]);
        assert_eq!((h.stats.resent, h.stats.unknown), (3, 1));
    }

    #[test]
    fn keeps_the_last_frames() {
        let mut p = Packetiser::new(1);
        let mut h = History::default();
        for _ in 0..FRAMES + 2 {
            let f = frame(&mut p, 2400); // 2 datagrams each
            h.store_frame(&f).unwrap();
        }
        assert_eq!(h.get(3), None, "frame 1 evicted");
        assert!(h.get(4).is_some(), "frame 2 kept");
        assert!(h.get((FRAMES as u64 + 2) * 2 - 1).is_some());
    }

    #[test]
    fn byte_cap_keeps_at_least_the_newest_frame() {
        let mut p = Packetiser::new(1);
        let mut h = History::default();
        let big = frame(&mut p, MAX_BYTES - 1000);
        h.store_frame(&big).unwrap();
        let next = frame(&mut p, 5000);
        h.store_frame(&next).unwrap();
        assert_eq!(h.get(0), None, "evicted for the byte cap");
        assert!(h.get(big.len() as u64).is_some());
        let huge = frame(&mut p, MAX_BYTES);
        h.store_frame(&huge).unwrap();
        assert!(h.get(big.len() as u64 + next.len() as u64).is_some());
    }

    #[test]
    fn one_nack_resends_at_most_the_limit() {
        let mut p = Packetiser::new(1);
        let mut h = History::default();
        h.store_frame(&frame(&mut p, 400 * 1200)).unwrap();
        let mut out = Vec::new();
        h.answer(&[range(0, 300)], &mut out);
        assert_eq!(out.len(), MAX_PER_NACK);
        assert_eq!(h.stats.over_limit, 300 - MAX_PER_NACK as u64);
    }
}
