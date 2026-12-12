//! Touch (M3 step 3, PLAN 4.4): `wl_touch` events -> `Message::Touch` frames for annexd.
//! Pure logic; `display.rs` feeds it and sends what [`Touches::take_frames`] returns.
//!
//! - wl_touch ids map to the protocol's `u8` ids (the smallest free one).
//! - Positions are normalised to the window's surface (1366x768 in panel orientation).
//! - Motions of a contact within one frame are merged (the newest position wins; a Down
//!   keeps its phase and takes the position).
//! - A frame never carries the same id twice: rtshell replays an edge tap as down + up in
//!   one `wl_touch.frame` (its edge recognizer holds the down until the lift), and annexd
//!   injects one libei frame per message, so a contact that lands and lifts (or is
//!   cancelled) within one frame goes out as two messages, down first.
//! - `wl_touch.cancel` (rtshell took the touches, e.g. a bottom-edge swipe after a
//!   second finger) ends every active contact with `Phase::Cancel`.

use annex_proto::control::{Contact, Phase};

#[derive(Debug, Clone, Copy)]
struct Active {
    wl: i32,
    id: u8,
    pos: (f64, f64),
}

#[derive(Debug, Default)]
pub struct Touches {
    /// Surface size in surface-local units (from the window's configure).
    size: (f64, f64),
    active: Vec<Active>,
    /// Changes since the last [`Touches::take_frames`], in order.
    pending: Vec<Contact>,
}

impl Touches {
    pub fn set_size(&mut self, w: f64, h: f64) {
        self.size = (w, h);
    }

    fn contact(&self, id: u8, phase: Phase, (x, y): (f64, f64)) -> Contact {
        Contact {
            id,
            phase,
            x: Contact::normalise(x, self.size.0),
            y: Contact::normalise(y, self.size.1),
        }
    }

    pub fn down(&mut self, wl: i32, pos: (f64, f64)) {
        if self.active.iter().any(|a| a.wl == wl) {
            // A lost up (shouldn't happen): lift the old contact first.
            self.up(wl);
        }
        let Some(id) = (0..=u8::MAX).find(|i| self.active.iter().all(|a| a.id != *i)) else {
            return; // 256 fingers
        };
        self.active.push(Active { wl, id, pos });
        self.pending.push(self.contact(id, Phase::Down, pos));
    }

    pub fn motion(&mut self, wl: i32, pos: (f64, f64)) {
        let Some(i) = self.active.iter().position(|a| a.wl == wl) else {
            return;
        };
        self.active[i].pos = pos;
        let id = self.active[i].id;
        let c = self.contact(id, Phase::Motion, pos);
        match self.pending.iter_mut().rev().find(|p| p.id == id) {
            Some(p) if matches!(p.phase, Phase::Down | Phase::Motion) => {
                p.x = c.x;
                p.y = c.y;
            }
            _ => self.pending.push(c),
        }
    }

    pub fn up(&mut self, wl: i32) {
        let Some(i) = self.active.iter().position(|a| a.wl == wl) else {
            return;
        };
        let a = self.active.remove(i);
        self.pending.push(self.contact(a.id, Phase::Up, a.pos));
    }

    /// The compositor took every touch away.
    pub fn cancel(&mut self) {
        for a in std::mem::take(&mut self.active) {
            self.pending.push(self.contact(a.id, Phase::Cancel, a.pos));
        }
    }

    /// The contacts down now: (protocol id, surface position), for the touch circles.
    #[allow(dead_code)] // step 3: touch circles
    pub fn active(&self) -> impl Iterator<Item = (u8, (f64, f64))> + '_ {
        self.active.iter().map(|a| (a.id, a.pos))
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The touch frames to send, oldest first (usually one; empty if nothing changed).
    pub fn take_frames(&mut self) -> Vec<Vec<Contact>> {
        let mut frames: Vec<Vec<Contact>> = Vec::new();
        let mut cur: Vec<Contact> = Vec::new();
        for c in self.pending.drain(..) {
            if cur.iter().any(|p| p.id == c.id) {
                frames.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            frames.push(cur);
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Touches {
        let mut t = Touches::default();
        t.set_size(1366.0, 768.0);
        t
    }

    fn c(id: u8, phase: Phase, x: u16, y: u16) -> Contact {
        Contact { id, phase, x, y }
    }

    #[test]
    fn drag_one_finger() {
        let mut t = t();
        assert!(t.take_frames().is_empty());
        t.down(7, (683.0, 384.0));
        assert_eq!(t.take_frames(), vec![vec![c(0, Phase::Down, 32768, 32768)]]);
        t.motion(7, (0.0, 0.0));
        t.motion(7, (1366.0, 768.0)); // merged: the newest wins
        assert_eq!(
            t.take_frames(),
            vec![vec![c(0, Phase::Motion, 65535, 65535)]]
        );
        t.up(7);
        assert_eq!(t.take_frames(), vec![vec![c(0, Phase::Up, 65535, 65535)]]);
        assert_eq!(t.active().count(), 0);
        // Unknown ids are ignored.
        t.motion(7, (1.0, 1.0));
        t.up(7);
        assert!(t.take_frames().is_empty());
    }

    #[test]
    fn down_then_motion_in_one_frame_stays_a_down() {
        let mut t = t();
        t.down(1, (0.0, 0.0));
        t.motion(1, (683.0, 384.0));
        assert_eq!(t.take_frames(), vec![vec![c(0, Phase::Down, 32768, 32768)]]);
    }

    #[test]
    fn edge_tap_in_one_frame_is_split() {
        // rtshell's replayed edge tap: down and up in the same wl_touch.frame.
        let mut t = t();
        t.down(3, (683.0, 764.0));
        t.up(3);
        let y = Contact::normalise(764.0, 768.0);
        assert_eq!(
            t.take_frames(),
            vec![
                vec![c(0, Phase::Down, 32768, y)],
                vec![c(0, Phase::Up, 32768, y)]
            ]
        );
    }

    #[test]
    fn two_fingers_and_ids() {
        let mut t = t();
        t.down(10, (0.0, 0.0));
        t.down(11, (1366.0, 0.0));
        assert_eq!(
            t.take_frames(),
            vec![vec![c(0, Phase::Down, 0, 0), c(1, Phase::Down, 65535, 0)]]
        );
        t.up(10);
        t.motion(11, (1366.0, 768.0));
        t.down(12, (0.0, 768.0)); // reuses id 0 after its up: a new frame
        assert_eq!(
            t.take_frames(),
            vec![
                vec![c(0, Phase::Up, 0, 0), c(1, Phase::Motion, 65535, 65535)],
                vec![c(0, Phase::Down, 0, 65535)]
            ]
        );
        let mut a: Vec<_> = t.active().collect();
        a.sort_by_key(|x| x.0);
        assert_eq!(a, vec![(0, (0.0, 768.0)), (1, (1366.0, 768.0))]);
    }

    #[test]
    fn cancel_ends_every_contact() {
        let mut t = t();
        t.down(1, (0.0, 0.0));
        t.down(2, (1366.0, 768.0));
        t.take_frames();
        t.motion(2, (683.0, 384.0));
        t.cancel();
        assert_eq!(
            t.take_frames(),
            vec![
                vec![c(1, Phase::Motion, 32768, 32768), c(0, Phase::Cancel, 0, 0)],
                vec![c(1, Phase::Cancel, 32768, 32768)]
            ]
        );
        assert_eq!(t.active().count(), 0);
        assert!(!t.has_pending());
    }

    #[test]
    fn repeated_down_lifts_first() {
        let mut t = t();
        t.down(5, (0.0, 0.0));
        t.down(5, (1366.0, 768.0));
        assert_eq!(
            t.take_frames(),
            vec![
                vec![c(0, Phase::Down, 0, 0)],
                vec![c(0, Phase::Up, 0, 0)],
                vec![c(0, Phase::Down, 65535, 65535)]
            ]
        );
    }
}
