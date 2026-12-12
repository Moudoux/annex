//! When to encode an unchanged picture again (PLAN 4.3). Frames come only on changes, and a
//! sudden large one (a window opens, the desktop switches) hits the encoder's rate control: its
//! frame is coarse (NVENC: QP ~29, 37 dB) and would stay on screen until something moves. Once
//! nothing new has come for [`IDLE`], the same picture is encoded again until it is good enough
//! (NVENC: 10-12 times, ~250 KB). Ordinary changes are good at once and cost nothing extra.
//! Pure logic, no clock. "Coarseness" is what the encoder reports, lower is better: the average
//! QP from NVENC, the luma mean squared error from VideoToolbox.

use std::time::Duration;

/// Longer than a frame of 24 fps video, so a playing video isn't given extra frames.
const IDLE: Duration = Duration::from_millis(50);
/// One vblank: the Surface shows each of them.
const INTERVAL: Duration = Duration::from_micros(16_667);
/// The end if the QP doesn't get there.
const MAX_REPEATS: u32 = 20;

#[derive(Debug)]
pub struct Refine {
    /// Up to this coarseness a picture is good enough.
    good: f32,
    repeats: u32,
}

impl Refine {
    pub fn new(good: f32) -> Self {
        Self { good, repeats: 0 }
    }

    /// A new picture was encoded with this coarseness. Returns how long to wait for the next one before
    /// repeating it; `None`: it is good enough.
    pub fn picture(&mut self, coarseness: Option<f32>) -> Option<Duration> {
        self.repeats = 0;
        self.coarse(coarseness).then_some(IDLE)
    }

    /// The picture was encoded again. Returns when to do it once more.
    pub fn repeated(&mut self, coarseness: Option<f32>) -> Option<Duration> {
        self.repeats += 1;
        (self.coarse(coarseness) && self.repeats < MAX_REPEATS).then_some(INTERVAL)
    }

    /// Unknown counts as good: no extra traffic without a reason.
    fn coarse(&self, coarseness: Option<f32>) -> bool {
        coarseness.is_some_and(|c| c > self.good)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: f32 = 12.0;

    #[test]
    fn good_pictures_are_not_repeated() {
        let mut r = Refine::new(GOOD);
        assert_eq!(r.picture(Some(5.0)), None);
        assert_eq!(r.picture(Some(GOOD)), None);
        assert_eq!(r.picture(None), None);
    }

    #[test]
    fn a_coarse_picture_is_repeated_until_good() {
        let mut r = Refine::new(GOOD);
        assert_eq!(r.picture(Some(28.7)), Some(IDLE));
        assert_eq!(r.repeated(Some(23.7)), Some(INTERVAL));
        assert_eq!(r.repeated(Some(14.0)), Some(INTERVAL));
        assert_eq!(r.repeated(Some(11.0)), None);
    }

    #[test]
    fn repeats_are_limited_and_start_over_with_a_new_picture() {
        let mut r = Refine::new(GOOD);
        for _ in 0..3 {
            assert_eq!(r.picture(Some(30.0)), Some(IDLE));
            let n = (1..).find(|_| r.repeated(Some(30.0)).is_none());
            assert_eq!(n, Some(MAX_REPEATS));
        }
    }
}
