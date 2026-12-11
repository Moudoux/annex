//! Replay protection for UDP datagrams (PLAN 4.2).
//!
//! Each datagram's counter is its nonce, so an old datagram of the same session still
//! decrypts. The receiver accepts each counter once, within a window of the newest
//! [`WINDOW`] counters (as WireGuard does). Call [`ReplayWindow::accept`] only after the
//! datagram authenticated, so forged counters can't move the window.

/// Counters this far behind the newest one are still accepted once (a keyframe is ~60
/// datagrams; this tolerates heavy reordering).
pub const WINDOW: u64 = 2048;
const WORDS: usize = (WINDOW / 64) as usize;

#[derive(Debug, Clone)]
pub struct ReplayWindow {
    /// Newest counter accepted + 1 (0 = nothing accepted yet).
    next: u64,
    /// Bit `c % WINDOW` set = counter `c` seen, for `c` in `[next - WINDOW, next)`.
    bits: [u64; WORDS],
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self {
            next: 0,
            bits: [0; WORDS],
        }
    }
}

impl ReplayWindow {
    fn bit(c: u64) -> (usize, u64) {
        let i = c % WINDOW;
        ((i / 64) as usize, 1 << (i % 64))
    }

    /// `true` the first time `counter` is seen within the window; `false` for a replay or a
    /// counter too old to tell.
    pub fn accept(&mut self, counter: u64) -> bool {
        if counter >= self.next {
            // Clear the bits of the counters skipped over, then mark this one.
            let skipped = counter - self.next;
            if skipped >= WINDOW {
                self.bits = [0; WORDS];
            } else {
                for c in self.next..counter {
                    let (w, b) = Self::bit(c);
                    self.bits[w] &= !b;
                }
            }
            let (w, b) = Self::bit(counter);
            self.bits[w] |= b;
            self.next = counter + 1;
            return true;
        }
        if self.next - counter > WINDOW {
            return false;
        }
        let (w, b) = Self::bit(counter);
        if self.bits[w] & b != 0 {
            return false;
        }
        self.bits[w] |= b;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_and_duplicates() {
        let mut r = ReplayWindow::default();
        for c in 0..5000 {
            assert!(r.accept(c));
            assert!(!r.accept(c));
        }
    }

    #[test]
    fn reordering_within_the_window() {
        let mut r = ReplayWindow::default();
        assert!(r.accept(10));
        assert!(r.accept(3));
        assert!(!r.accept(3));
        assert!(r.accept(0));
        assert!(r.accept(11));
        assert!(!r.accept(10));
    }

    #[test]
    fn too_old_is_refused() {
        let mut r = ReplayWindow::default();
        assert!(r.accept(5000));
        assert!(r.accept(5001 - WINDOW)); // oldest still in the window
        assert!(!r.accept(5001 - WINDOW));
        assert!(!r.accept(5000 - WINDOW));
        // Its bit is reused by the next counter, which pushes it out of the window.
        assert!(r.accept(5001));
        assert!(!r.accept(5001));
    }

    #[test]
    fn jumps_clear_stale_bits() {
        let mut r = ReplayWindow::default();
        assert!(r.accept(1));
        // Same bit position one window later is a new counter.
        assert!(r.accept(1 + WINDOW));
        assert!(!r.accept(1 + WINDOW));
        // Skipped counters in between are accepted once.
        assert!(r.accept(WINDOW));
        assert!(!r.accept(WINDOW));
        // A jump of more than a window resets everything.
        assert!(r.accept(10 * WINDOW));
        assert!(r.accept(10 * WINDOW - 1));
        assert!(!r.accept(1 + WINDOW));
    }
}
