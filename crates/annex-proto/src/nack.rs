//! Which video datagrams to ask the PC for again (PLAN 4.2, viewer side).
//!
//! Every datagram of a session has the next counter, and a frame's datagrams have
//! consecutive counters, so a missing datagram is named by its counter alone:
//! - **Gap**: a datagram with counter `c` beyond the next one expected marks the counters
//!   in between missing ([`Tracker::received`]).
//! - **Tail**: the reassembler knows how many datagrams a frame has; when an incomplete
//!   frame goes quiet it reports the counters it still expects ([`Tracker::expect`]).
//!
//! A missing counter is requested at once, then every [`Tracker::retry_us`] until it
//! arrives or [`GIVE_UP_US`] have passed since it went missing; then it is *abandoned* and
//! the frame it belongs to is lost (the keyframe request is the fallback). A gap of more
//! than [`MAX_SPAN`] datagrams is an outage: abandoned at once, never requested.

use std::collections::VecDeque;

use crate::control::{CounterRange, MAX_NACK_RANGES};

/// Give up on a datagram this long after it went missing. Covers a Wi-Fi loss burst of up
/// to ~50 ms (M0.1) plus a round trip.
pub const GIVE_UP_US: u64 = 60_000;
/// An incomplete frame with no new datagram for this long has lost its tail. Pacing sends
/// a group of datagrams every ~0.26 ms.
pub const TAIL_US: u64 = 2_000;
/// A gap wider than this (~300 kB) isn't requested: a keyframe is cheaper.
pub const MAX_SPAN: u64 = 256;
/// Most counters tracked at once; the oldest are abandoned beyond it.
pub const MAX_OUTSTANDING: usize = 1024;
/// Retry interval bounds and the default before an RTT is known.
pub const MIN_RETRY_US: u64 = 4_000;
pub const MAX_RETRY_US: u64 = 20_000;
pub const DEFAULT_RETRY_US: u64 = 5_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Datagrams found missing and requested.
    pub missing: u64,
    /// Requests repeated for a datagram still missing.
    pub retries: u64,
    /// Missing datagrams that arrived after all (retransmitted or late).
    pub recovered: u64,
    /// Missing datagrams given up on (including outages).
    pub abandoned: u64,
    /// Gaps too wide to request.
    pub outages: u64,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    counter: u64,
    since_us: u64,
    next_us: u64,
}

#[derive(Debug)]
pub struct Tracker {
    /// Lowest counter neither received nor tracked as missing.
    next: u64,
    /// Ascending by counter, and so by `since_us`.
    missing: VecDeque<Entry>,
    /// Counters below this that are still missing will never come.
    abandoned_end: u64,
    retry_us: u64,
    pub stats: Stats,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            next: 0,
            missing: VecDeque::new(),
            abandoned_end: 0,
            retry_us: DEFAULT_RETRY_US,
            stats: Stats::default(),
        }
    }
}

impl Tracker {
    /// Retry interval from the control channel's round trip: `2 * rtt + 2 ms`, clamped.
    pub fn set_rtt(&mut self, rtt_us: u64) {
        self.retry_us = (2 * rtt_us + 2_000).clamp(MIN_RETRY_US, MAX_RETRY_US);
    }

    pub fn retry_us(&self) -> u64 {
        self.retry_us
    }

    /// An authentic, first-seen datagram (after the replay check). Returns whether it was
    /// missing (a retransmit or a late original).
    pub fn received(&mut self, counter: u64, now_us: u64) -> bool {
        if counter >= self.next {
            self.mark_missing(counter, now_us);
            self.next = counter + 1;
            false
        } else if let Ok(i) = self.missing.binary_search_by_key(&counter, |e| e.counter) {
            self.missing.remove(i);
            self.stats.recovered += 1;
            true
        } else {
            false
        }
    }

    /// The stream promised datagrams up to `end` (exclusive), e.g. the rest of a frame
    /// that went quiet: the ones not seen yet are missing.
    pub fn expect(&mut self, end: u64, now_us: u64) {
        if end > self.next {
            self.mark_missing(end, now_us);
            self.next = end;
        }
    }

    /// `[self.next, end)` went missing.
    fn mark_missing(&mut self, end: u64, now_us: u64) {
        let span = end - self.next;
        if span == 0 {
            return;
        }
        if span > MAX_SPAN {
            // Everything before `end` is given up, including what was still requested.
            self.stats.outages += 1;
            self.stats.abandoned += span + self.missing.len() as u64;
            self.missing.clear();
            self.abandoned_end = end;
            return;
        }
        self.stats.missing += span;
        for counter in self.next..end {
            self.missing.push_back(Entry {
                counter,
                since_us: now_us,
                next_us: now_us,
            });
        }
        while self.missing.len() > MAX_OUTSTANDING {
            let e = self.missing.pop_front().expect("not empty");
            self.abandon(e.counter);
        }
    }

    fn abandon(&mut self, counter: u64) {
        self.stats.abandoned += 1;
        self.abandoned_end = self.abandoned_end.max(counter + 1);
    }

    /// Give up on datagrams missing for [`GIVE_UP_US`].
    pub fn expire(&mut self, now_us: u64) {
        while let Some(e) = self.missing.front() {
            if now_us.saturating_sub(e.since_us) < GIVE_UP_US {
                break;
            }
            let c = e.counter;
            self.missing.pop_front();
            self.abandon(c);
        }
    }

    /// Requests due now, appended to `out` as ranges (at most [`MAX_NACK_RANGES`] per
    /// call; the rest stay due). Returns whether anything was added.
    pub fn due(&mut self, now_us: u64, out: &mut Vec<CounterRange>) -> bool {
        let start = out.len();
        for e in self.missing.iter_mut() {
            if e.next_us > now_us {
                continue;
            }
            let ranges = out.len() - start;
            match out[start..].last_mut() {
                Some(r) if r.first + u64::from(r.len) == e.counter && r.len < u16::MAX => {
                    r.len += 1;
                }
                _ if ranges == MAX_NACK_RANGES => break,
                _ => out.push(CounterRange {
                    first: e.counter,
                    len: 1,
                }),
            }
            if e.next_us > e.since_us {
                self.stats.retries += 1;
            }
            e.next_us = now_us + self.retry_us;
        }
        out.len() > start
    }

    /// When [`Tracker::due`] or [`Tracker::expire`] next has something to do.
    pub fn deadline_us(&self) -> Option<u64> {
        let give_up = self.missing.front().map(|e| e.since_us + GIVE_UP_US);
        let retry = self.missing.iter().map(|e| e.next_us).min();
        give_up.into_iter().chain(retry).min()
    }

    /// A datagram below `counter` may still arrive (is requested and not abandoned).
    pub fn outstanding_below(&self, counter: u64) -> bool {
        self.missing.front().is_some_and(|e| e.counter < counter)
    }

    /// Whether `counter` is still being requested.
    pub fn is_outstanding(&self, counter: u64) -> bool {
        self.missing
            .binary_search_by_key(&counter, |e| e.counter)
            .is_ok()
    }

    /// For a counter not received: it will never arrive (given up on).
    pub fn is_abandoned(&self, counter: u64) -> bool {
        counter < self.abandoned_end && counter < self.next && !self.is_outstanding(counter)
    }

    /// Lowest counter not received or tracked yet.
    pub fn next_expected(&self) -> u64 {
        self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn due(t: &mut Tracker, now: u64) -> Vec<(u64, u16)> {
        let mut out = Vec::new();
        t.due(now, &mut out);
        out.iter().map(|r| (r.first, r.len)).collect()
    }

    #[test]
    fn in_order_stream_requests_nothing() {
        let mut t = Tracker::default();
        for c in 0..100 {
            t.received(c, c);
        }
        assert_eq!(due(&mut t, 1_000), vec![]);
        assert_eq!(t.deadline_us(), None);
        assert_eq!(t.stats, Stats::default());
    }

    #[test]
    fn gap_is_requested_at_once_as_ranges() {
        let mut t = Tracker::default();
        t.received(0, 0);
        t.received(3, 10); // 1, 2 missing
        t.received(4, 10);
        t.received(6, 20); // 5 missing
        assert_eq!(due(&mut t, 20), vec![(1, 2), (5, 1)]);
        assert_eq!(due(&mut t, 21), vec![], "not again before the retry");
        assert!(t.outstanding_below(2) && !t.outstanding_below(1));
        assert_eq!(t.stats.missing, 3);
    }

    #[test]
    fn missing_at_session_start() {
        let mut t = Tracker::default();
        t.received(2, 0);
        assert_eq!(due(&mut t, 0), vec![(0, 2)]);
    }

    #[test]
    fn retries_then_gives_up() {
        let mut t = Tracker::default();
        t.set_rtt(1_000); // 4 ms retry
        assert_eq!(t.retry_us(), 4_000);
        t.received(1, 0);
        assert_eq!(due(&mut t, 0), vec![(0, 1)]);
        assert_eq!(t.deadline_us(), Some(4_000));
        assert_eq!(due(&mut t, 3_999), vec![]);
        assert_eq!(due(&mut t, 4_000), vec![(0, 1)]);
        assert_eq!(t.stats.retries, 1);
        t.expire(GIVE_UP_US - 1);
        assert!(!t.is_abandoned(0));
        t.expire(GIVE_UP_US);
        assert!(t.is_abandoned(0) && !t.is_abandoned(1));
        assert_eq!(t.deadline_us(), None);
        assert_eq!(t.stats.abandoned, 1);
        // Arriving after all changes nothing.
        t.received(0, GIVE_UP_US + 1);
        assert_eq!(t.stats.recovered, 0);
    }

    #[test]
    fn retry_interval_follows_rtt() {
        let mut t = Tracker::default();
        assert_eq!(t.retry_us(), DEFAULT_RETRY_US);
        t.set_rtt(80);
        assert_eq!(t.retry_us(), MIN_RETRY_US);
        t.set_rtt(5_000);
        assert_eq!(t.retry_us(), 12_000);
        t.set_rtt(1_000_000);
        assert_eq!(t.retry_us(), MAX_RETRY_US);
    }

    #[test]
    fn recovery_clears_the_request() {
        let mut t = Tracker::default();
        t.received(0, 0);
        t.received(5, 0);
        due(&mut t, 0);
        assert!(t.received(3, 100));
        assert!(t.received(1, 100));
        assert!(!t.received(1, 100)); // duplicate: nothing
        assert_eq!(t.stats.recovered, 2);
        assert_eq!(due(&mut t, 10_000), vec![(2, 1), (4, 1)]);
        assert!(t.is_outstanding(2) && !t.is_outstanding(3));
    }

    #[test]
    fn tail_expectation() {
        let mut t = Tracker::default();
        t.received(0, 0);
        t.received(1, 0);
        t.expect(4, 2_000);
        assert_eq!(due(&mut t, 2_000), vec![(2, 2)]);
        t.expect(3, 2_000); // already known: nothing new
        assert_eq!(t.next_expected(), 4);
        t.received(4, 2_100);
        assert_eq!(t.stats.missing, 2);
    }

    #[test]
    fn wide_gap_is_an_outage() {
        let mut t = Tracker::default();
        t.received(0, 0);
        t.received(5, 0); // 1..5 requested
        t.received(5 + MAX_SPAN + 2, 0);
        assert_eq!(due(&mut t, 0), vec![]);
        assert!(t.is_abandoned(1) && t.is_abandoned(5 + MAX_SPAN + 1));
        assert!(!t.outstanding_below(u64::MAX));
        assert_eq!(t.stats.outages, 1);
    }

    #[test]
    fn too_many_outstanding_abandons_the_oldest() {
        let mut t = Tracker::default();
        let mut c = 0;
        for _ in 0..(MAX_OUTSTANDING / 100 + 2) {
            c += 101;
            t.received(c, 0); // 100 missing each time
        }
        assert!(t.is_abandoned(1));
        assert!(t.is_outstanding(c - 1));
        assert_eq!(t.stats.missing - t.stats.abandoned, MAX_OUTSTANDING as u64);
    }

    #[test]
    fn one_request_holds_at_most_max_ranges() {
        let mut t = Tracker::default();
        for i in 0..40u64 {
            t.received(i * 2 + 1, 0); // every even counter missing
        }
        let first = due(&mut t, 0);
        assert_eq!(first.len(), MAX_NACK_RANGES);
        let rest = due(&mut t, 0);
        assert_eq!(rest.len(), 40 - MAX_NACK_RANGES);
        assert_eq!(rest[0].0, 2 * MAX_NACK_RANGES as u64);
    }
}
