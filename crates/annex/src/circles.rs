//! Touch circles (M3 step 3, PLAN 4.4): a soft translucent disc where a finger lands, like
//! Windows 8, that fades and shrinks out over [`FADE_US`]. Drawing, timing and the rule
//! ([`Tracker`]) only; `display.rs` puts them on screen as small ARGB SHM subsurfaces above
//! the video, which rtshell composites on the primary plane over the video underlay.
//!
//! Circles are for taps and touch starts only: a circle appears at the down point and stays
//! there (pinned, it never follows the finger); it fades on the lift, or as soon as the finger
//! has moved more than [`MOVE_PX`] from the down point, and that contact shows nothing after.
//! Measured why: circles following a dragging finger cost the video 5-10x more skips+repeats
//! (next-session "Step 4 measurements").
//!
//! All [`FRAMES`] images (steady + fade steps) are drawn once at start into one buffer and
//! shared by every circle, so nothing is drawn while touching.

/// Buffer edge (px); the circle's centre is at `SIZE / 2`.
pub const SIZE: i32 = 80;
/// Images: 0 = steady (finger down), 1..FRAMES = fading after the lift.
pub const FRAMES: usize = 16;
/// Fade-out after the lift, us.
pub const FADE_US: u64 = 250_000;

/// Radius of the steady disc (px): about a fingertip on the Surface's ~148 dpi panel.
const RADIUS: f32 = 28.0;
/// The ring at the edge, so the disc shows on light and dark content.
const RING: f32 = 2.5;
const FILL_ALPHA: f32 = 0.30;
const FILL_GREY: f32 = 1.0;
const RING_ALPHA: f32 = 0.55;
const RING_GREY: f32 = 0.30;
/// Radius at the end of the fade, as a fraction of `RADIUS`.
const END_SCALE: f32 = 0.6;

/// A contact that moves this far from its down point (surface px) loses its circle.
pub const MOVE_PX: f64 = 10.0;

/// One circle to show. `key` is the same from the down until the circle has faded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Circle {
    pub key: u64,
    /// Centre (surface px): the down point.
    pub at: (f64, f64),
    pub image: usize,
}

#[derive(Debug)]
struct Track {
    key: u64,
    /// The wl_touch id while the finger is down.
    wl: Option<i32>,
    down: (f64, f64),
    fade_since: Option<u64>,
}

/// The circle rule, fed with `wl_touch` events (so a down and up within one `wl_touch.frame`,
/// rtshell's replayed edge tap, still gets its circle). Times in us, positions in surface px.
#[derive(Debug, Default)]
pub struct Tracker {
    next: u64,
    tracks: Vec<Track>,
}

impl Tracker {
    fn live(&mut self, wl: i32) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.wl == Some(wl))
    }

    pub fn down(&mut self, wl: i32, pos: (f64, f64), now: u64) {
        self.up(wl, now); // a lost up
        self.tracks.push(Track {
            key: self.next,
            wl: Some(wl),
            down: pos,
            fade_since: None,
        });
        self.next += 1;
    }

    pub fn motion(&mut self, wl: i32, (x, y): (f64, f64), now: u64) {
        if let Some(t) = self.live(wl)
            && t.fade_since.is_none()
            && (x - t.down.0).hypot(y - t.down.1) > MOVE_PX
        {
            t.fade_since = Some(now);
        }
    }

    pub fn up(&mut self, wl: i32, now: u64) {
        if let Some(t) = self.live(wl) {
            t.wl = None;
            t.fade_since.get_or_insert(now);
        }
    }

    /// The compositor took every touch away.
    pub fn cancel(&mut self, now: u64) {
        for t in &mut self.tracks {
            if t.wl.take().is_some() {
                t.fade_since.get_or_insert(now);
            }
        }
    }

    /// The circles to show now; faded ones are forgotten (a contact still down whose circle has
    /// faded is forgotten too: its later events find nothing, so it shows nothing).
    pub fn circles(&mut self, now: u64) -> Vec<Circle> {
        self.tracks
            .retain(|t| image(t.fade_since.map(|f| now.saturating_sub(f))).is_some());
        self.tracks
            .iter()
            .map(|t| Circle {
                key: t.key,
                at: t.down,
                image: image(t.fade_since.map(|f| now.saturating_sub(f))).expect("retained"),
            })
            .collect()
    }

    /// A fade is running (the images must be stepped).
    pub fn fading(&self) -> bool {
        self.tracks.iter().any(|t| t.fade_since.is_some())
    }
}

/// Bytes of one image (ARGB8888, stride `SIZE * 4`).
pub const IMAGE_BYTES: usize = (SIZE * SIZE * 4) as usize;

/// The image to show `since_fade_us` after the fade started (`None`: steady), or `None` once
/// faded.
pub fn image(since_fade_us: Option<u64>) -> Option<usize> {
    let Some(t) = since_fade_us else {
        return Some(0);
    };
    if t >= FADE_US {
        return None;
    }
    // Step 1 at once on lift, the last step just before the end.
    Some(1 + (t * (FRAMES as u64 - 1) / FADE_US) as usize)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Draw image `k` into `out` (premultiplied ARGB8888 little-endian: B, G, R, A bytes).
fn draw(k: usize, out: &mut [u8]) {
    // Fade progress 0..1 for images 1..FRAMES (ease-out), 0 for the steady image.
    let p = if k == 0 {
        0.0
    } else {
        k as f32 / (FRAMES - 1) as f32
    };
    let ease = 1.0 - (1.0 - p) * (1.0 - p);
    let r = RADIUS * (1.0 - (1.0 - END_SCALE) * ease);
    let fade = 1.0 - ease;
    let c = SIZE as f32 / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            // Coverage of the disc (1 px anti-aliased edge) and of the ring inside its edge.
            let disc = 1.0 - smoothstep(r - 0.5, r + 0.5, d);
            let ring = disc * smoothstep(r - RING - 0.5, r - RING + 0.5, d);
            let fill = disc - ring;
            let a = (fill * FILL_ALPHA + ring * RING_ALPHA) * fade;
            let grey = (fill * FILL_ALPHA * FILL_GREY + ring * RING_ALPHA * RING_GREY) * fade;
            let i = ((y * SIZE + x) * 4) as usize;
            let g = (grey * 255.0).round() as u8;
            out[i..i + 4].copy_from_slice(&[g, g, g, (a * 255.0).round() as u8]);
        }
    }
}

/// All images, one after the other (`FRAMES * IMAGE_BYTES` bytes).
pub fn images() -> Vec<u8> {
    let mut out = vec![0; FRAMES * IMAGE_BYTES];
    for (k, img) in out.chunks_exact_mut(IMAGE_BYTES).enumerate() {
        draw(k, img);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(img: &[u8], x: i32, y: i32) -> [u8; 4] {
        let i = ((y * SIZE + x) * 4) as usize;
        img[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn fade_timing() {
        assert_eq!(image(None), Some(0));
        assert_eq!(image(Some(0)), Some(1));
        assert_eq!(image(Some(FADE_US / 2)), Some(8));
        assert_eq!(image(Some(FADE_US - 1)), Some(FRAMES - 1));
        assert_eq!(image(Some(FADE_US)), None);
    }

    fn shown(t: &mut Tracker, now: u64) -> Vec<(u64, (f64, f64), usize)> {
        t.circles(now)
            .into_iter()
            .map(|c| (c.key, c.at, c.image))
            .collect()
    }

    #[test]
    fn tap_shows_a_pinned_circle_that_fades_after_the_lift() {
        let mut t = Tracker::default();
        assert!(shown(&mut t, 0).is_empty());
        t.down(5, (100.0, 200.0), 1_000);
        assert_eq!(shown(&mut t, 1_000), vec![(0, (100.0, 200.0), 0)]);
        // A wobble within MOVE_PX: the circle stays where the finger landed.
        t.motion(5, (106.0, 207.9), 20_000);
        assert_eq!(shown(&mut t, 20_000), vec![(0, (100.0, 200.0), 0)]);
        assert!(!t.fading());
        t.up(5, 100_000);
        assert!(t.fading());
        assert_eq!(shown(&mut t, 100_000), vec![(0, (100.0, 200.0), 1)]);
        assert_eq!(
            shown(&mut t, 100_000 + FADE_US / 2),
            vec![(0, (100.0, 200.0), 8)]
        );
        assert!(shown(&mut t, 100_000 + FADE_US).is_empty());
        assert!(!t.fading());
    }

    #[test]
    fn moving_beyond_the_threshold_fades_for_good() {
        let mut t = Tracker::default();
        t.down(1, (100.0, 100.0), 0);
        t.motion(1, (108.0, 106.0), 10_000); // exactly 10 px: still a tap
        assert_eq!(shown(&mut t, 10_000), vec![(0, (100.0, 100.0), 0)]);
        t.motion(1, (108.0, 106.1), 30_000);
        // Fades from that moment, at the down point.
        assert_eq!(shown(&mut t, 30_000), vec![(0, (100.0, 100.0), 1)]);
        // Back near the start: no new circle, the fade goes on.
        t.motion(1, (100.0, 100.0), 40_000);
        assert_eq!(
            shown(&mut t, 30_000 + FADE_US / 2),
            vec![(0, (100.0, 100.0), 8)]
        );
        assert!(shown(&mut t, 30_000 + FADE_US).is_empty());
        // Still dragging, then lifted: nothing.
        t.motion(1, (500.0, 300.0), 400_000);
        t.motion(1, (100.0, 100.0), 410_000);
        assert!(shown(&mut t, 410_000).is_empty());
        t.up(1, 500_000);
        assert!(shown(&mut t, 500_000).is_empty());
        assert!(!t.fading());
        // The same wl id again: a new contact with its own circle.
        t.down(1, (300.0, 300.0), 600_000);
        assert_eq!(shown(&mut t, 600_000), vec![(1, (300.0, 300.0), 0)]);
    }

    #[test]
    fn up_during_a_fade_changes_nothing() {
        let mut t = Tracker::default();
        t.down(1, (0.0, 0.0), 0);
        t.motion(1, (20.0, 0.0), 10_000);
        t.up(1, 50_000);
        assert_eq!(
            shown(&mut t, 10_000 + FADE_US / 2),
            vec![(0, (0.0, 0.0), 8)]
        );
        assert!(shown(&mut t, 10_000 + FADE_US).is_empty());
    }

    #[test]
    fn contacts_are_independent() {
        let mut t = Tracker::default();
        t.down(1, (100.0, 100.0), 0);
        t.down(2, (500.0, 500.0), 0);
        t.motion(1, (300.0, 100.0), 10_000); // finger 1 drags
        t.motion(2, (503.0, 504.0), 10_000); // finger 2 holds
        assert_eq!(
            shown(&mut t, 10_000),
            vec![(0, (100.0, 100.0), 1), (1, (500.0, 500.0), 0)]
        );
        // Finger 1's circle gone; finger 2 still steady, then lifted.
        assert_eq!(
            shown(&mut t, 10_000 + FADE_US),
            vec![(1, (500.0, 500.0), 0)]
        );
        t.up(2, 400_000);
        assert_eq!(shown(&mut t, 400_000), vec![(1, (500.0, 500.0), 1)]);
    }

    #[test]
    fn down_and_up_in_one_frame_and_cancel() {
        let mut t = Tracker::default();
        // rtshell's replayed edge tap: both events before the circles are looked at.
        t.down(3, (683.0, 764.0), 0);
        t.up(3, 0);
        assert_eq!(shown(&mut t, 0), vec![(0, (683.0, 764.0), 1)]);
        t.down(4, (10.0, 10.0), 0);
        t.down(4, (20.0, 20.0), 5_000); // a lost up: the old one fades, a new one shows
        assert_eq!(
            shown(&mut t, 5_000),
            vec![
                (0, (683.0, 764.0), 1),
                (1, (10.0, 10.0), 1),
                (2, (20.0, 20.0), 0)
            ]
        );
        t.cancel(6_000);
        assert!(shown(&mut t, 6_000).iter().all(|c| c.2 == 1));
        assert!(shown(&mut t, 6_000 + FADE_US).is_empty());
        // Events for contacts it doesn't know are ignored.
        t.motion(9, (0.0, 0.0), 0);
        t.up(9, 0);
        assert!(shown(&mut t, 7_000 + FADE_US).is_empty());
    }

    #[test]
    fn images_are_premultiplied_discs_that_fade() {
        let all = images();
        assert_eq!(all.len(), FRAMES * IMAGE_BYTES);
        let steady = &all[..IMAGE_BYTES];
        let c = SIZE / 2;
        // Centre: translucent white fill; corner: nothing; the ring is darker than the fill.
        let centre = px(steady, c, c);
        assert_eq!(centre[3], (FILL_ALPHA * 255.0).round() as u8);
        assert!(centre[0] <= centre[3]);
        assert_eq!(px(steady, 0, 0), [0; 4]);
        let ring = px(steady, c + RADIUS as i32 - 2, c);
        assert!(
            ring[3] > centre[3] && ring[0] < centre[0],
            "{ring:?} {centre:?}"
        );
        // Premultiplied everywhere; alpha falls and the disc shrinks over the fade.
        for img in all.chunks_exact(IMAGE_BYTES) {
            assert!(img.chunks_exact(4).all(|p| p[0] <= p[3]));
        }
        let alpha_sum = |img: &[u8]| img.chunks_exact(4).map(|p| u32::from(p[3])).sum::<u32>();
        let sums: Vec<u32> = all.chunks_exact(IMAGE_BYTES).map(alpha_sum).collect();
        assert!(sums.windows(2).skip(1).all(|w| w[1] < w[0]), "{sums:?}");
        let last = &all[(FRAMES - 1) * IMAGE_BYTES..];
        assert_eq!(px(last, c + RADIUS as i32 - 2, c)[3], 0);
    }
}
