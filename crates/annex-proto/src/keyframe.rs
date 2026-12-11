//! Keyframe requests (PLAN 4.2). The stream has an infinite GOP: after a lost frame the
//! viewer can't decode until the next keyframe, which it asks for on the control channel.
//! Both ends limit the rate (2 per second), and the PC skips a request a keyframe already
//! in flight will answer.

use crate::seq_after;

/// Minimum time between requests (viewer) and between forced keyframes (PC).
pub const MIN_INTERVAL_US: u64 = 500_000;

/// Viewer side: when to send a `KeyframeRequest`.
#[derive(Debug, Default)]
pub struct Requester {
    last_us: Option<u64>,
}

impl Requester {
    /// For a new session: the PC starts with a keyframe anyway, so don't ask for one during
    /// the first 500 ms.
    pub fn starting_at(now_us: u64) -> Self {
        Self {
            last_us: Some(now_us),
        }
    }

    /// Call on every loop turn with whether the reassembler needs a keyframe. Returns `true`
    /// when a request should be sent now: at once when the need starts, then every 500 ms
    /// while it lasts (the keyframe itself may be lost).
    pub fn poll(&mut self, needed: bool, now_us: u64) -> bool {
        if !needed {
            self.last_us = None;
            return false;
        }
        match self.last_us {
            Some(t) if now_us.saturating_sub(t) < MIN_INTERVAL_US => false,
            _ => {
                self.last_us = Some(now_us);
                true
            }
        }
    }
}

/// PC side: whether to force a keyframe for a request.
#[derive(Debug, Default)]
pub struct Gate {
    last_forced_us: Option<u64>,
    last_key: Option<(u32, u64)>,
}

impl Gate {
    /// Record every keyframe sent (forced or the first of a session).
    pub fn keyframe_sent(&mut self, frame: u32, now_us: u64) {
        self.last_key = Some((frame, now_us));
    }

    /// A viewer asked for a keyframe; `last_good` is the last frame it decoded. Returns
    /// `true` when the next frame should be a keyframe.
    pub fn request(&mut self, last_good: Option<u32>, now_us: u64) -> bool {
        let recent = |t: u64| now_us.saturating_sub(t) < MIN_INTERVAL_US;
        if let Some((frame, t)) = self.last_key {
            let newer = last_good.is_none_or(|g| seq_after(frame, g));
            if newer && recent(t) {
                return false; // a keyframe the viewer hasn't seen is on its way
            }
        }
        if self.last_forced_us.is_some_and(recent) {
            return false;
        }
        self.last_forced_us = Some(now_us);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requester_sends_at_once_then_every_500ms() {
        let mut r = Requester::default();
        assert!(!r.poll(false, 0));
        assert!(r.poll(true, 1_000));
        assert!(!r.poll(true, 2_000));
        assert!(!r.poll(true, 500_999));
        assert!(r.poll(true, 501_000));
        // Need gone and back: ask at once again.
        assert!(!r.poll(false, 502_000));
        assert!(r.poll(true, 503_000));
    }

    #[test]
    fn requester_waits_at_session_start() {
        let mut r = Requester::starting_at(1_000);
        assert!(!r.poll(true, 2_000));
        assert!(r.poll(true, 501_000));
    }

    #[test]
    fn gate_rate_limits_forced_keyframes() {
        let mut g = Gate::default();
        assert!(g.request(Some(10), 0));
        g.keyframe_sent(11, 1_000);
        // Another loss, viewer has decoded the keyframe already: still limited.
        assert!(!g.request(Some(20), 100_000));
        assert!(g.request(Some(20), 600_000));
    }

    #[test]
    fn gate_skips_request_answered_by_keyframe_in_flight() {
        let mut g = Gate::default();
        g.keyframe_sent(0, 0); // session start
        assert!(!g.request(None, 10_000), "first keyframe still on its way");
        assert!(!g.request(Some(u32::MAX), 10_000), "viewer saw nothing yet");
        // It was lost: the viewer asks again after 500 ms.
        assert!(g.request(None, 520_000));
    }

    #[test]
    fn gate_honours_request_after_keyframe_was_decoded() {
        let mut g = Gate::default();
        g.keyframe_sent(0, 0);
        // Viewer decoded frame 3 (after the keyframe), then lost frame 4.
        assert!(g.request(Some(3), 50_000));
    }
}
