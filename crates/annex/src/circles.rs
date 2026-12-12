//! Touch circles (M3 step 3, PLAN 4.4): a soft translucent disc under each finger, like
//! Windows 8, that fades and shrinks out over [`FADE_US`] after the lift. Drawing and timing
//! only; `display.rs` puts them on screen as small ARGB SHM subsurfaces above the video, which
//! rtshell composites on the primary plane over the video underlay.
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

/// Bytes of one image (ARGB8888, stride `SIZE * 4`).
pub const IMAGE_BYTES: usize = (SIZE * SIZE * 4) as usize;

/// The image to show `since_lift_us` after the lift (`None`: down), or `None` once faded.
pub fn image(since_lift_us: Option<u64>) -> Option<usize> {
    let Some(t) = since_lift_us else {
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
