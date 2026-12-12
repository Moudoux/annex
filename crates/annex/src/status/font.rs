//! The status screens' font: Noto Sans Light glyphs baked into 8-bit alpha bitmaps on the PC
//! (`fonts/bake.py` writes `font.bin`; format described there), drawn onto XRGB8888 pixels.
//! No font library; no kerning (the screens show a few short lines).

use std::sync::OnceLock;

static DATA: &[u8] = include_bytes!("font.bin");

/// The baked sizes (px), smallest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Body = 0,
    Heading = 1,
    /// Digits only.
    Code = 2,
}

#[derive(Debug, Clone, Copy)]
struct Glyph {
    ch: char,
    /// 1/64 px.
    advance: u32,
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    offset: usize,
}

#[derive(Debug)]
struct Face {
    px: u16,
    ascent: i32,
    descent: i32,
    /// Sorted by `ch`.
    glyphs: Vec<Glyph>,
}

#[derive(Debug)]
pub struct Font {
    faces: Vec<Face>,
    bitmaps: &'static [u8],
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}

fn i16_at(d: &[u8], at: usize) -> i32 {
    i32::from(i16::from_le_bytes([d[at], d[at + 1]]))
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

impl Font {
    /// The baked font (parsed once).
    pub fn get() -> &'static Font {
        static FONT: OnceLock<Font> = OnceLock::new();
        FONT.get_or_init(|| Font::parse(DATA).expect("font.bin is baked into the binary"))
    }

    fn parse(d: &'static [u8]) -> Result<Font, String> {
        if d.len() < 6 || &d[..4] != b"AFNT" || d[4] != 1 {
            return Err("not an AFNT v1 font".into());
        }
        let mut at = 6;
        let mut faces = Vec::new();
        for _ in 0..d[5] {
            let (px, ascent, descent, n) = (
                u16_at(d, at),
                i16_at(d, at + 2),
                i16_at(d, at + 4),
                u16_at(d, at + 6),
            );
            at += 8;
            let mut glyphs = Vec::with_capacity(n.into());
            for _ in 0..n {
                let ch = char::from_u32(u32_at(d, at)).ok_or("bad char")?;
                glyphs.push(Glyph {
                    ch,
                    advance: u16_at(d, at + 4).into(),
                    left: i16_at(d, at + 6),
                    top: i16_at(d, at + 8),
                    width: u16_at(d, at + 10).into(),
                    height: u16_at(d, at + 12).into(),
                    offset: u32_at(d, at + 14) as usize,
                });
                at += 18;
            }
            glyphs.sort_by_key(|g| g.ch);
            faces.push(Face {
                px,
                ascent,
                descent,
                glyphs,
            });
        }
        let bitmaps = &d[at..];
        for g in faces.iter().flat_map(|f| &f.glyphs) {
            if g.offset + g.width * g.height > bitmaps.len() {
                return Err(format!("glyph {:?} out of bounds", g.ch));
            }
        }
        Ok(Font { faces, bitmaps })
    }

    fn face(&self, size: Size) -> &Face {
        &self.faces[size as usize]
    }

    fn glyph(&self, size: Size, ch: char) -> Option<&Glyph> {
        let f = self.face(size);
        f.glyphs
            .binary_search_by_key(&ch, |g| g.ch)
            .ok()
            .map(|i| &f.glyphs[i])
    }

    /// The glyph drawn for `ch`: itself, else '?' (else nothing).
    fn glyph_or_fallback(&self, size: Size, ch: char) -> Option<&Glyph> {
        self.glyph(size, ch).or_else(|| self.glyph(size, '?'))
    }

    pub fn px(&self, size: Size) -> i32 {
        self.face(size).px.into()
    }

    /// Ascent and descent (both positive), px.
    pub fn metrics(&self, size: Size) -> (i32, i32) {
        let f = self.face(size);
        (f.ascent, f.descent)
    }

    /// Advance width of `text`, px.
    pub fn width(&self, size: Size, text: &str) -> i32 {
        let w: u32 = text
            .chars()
            .filter_map(|c| self.glyph_or_fallback(size, c))
            .map(|g| g.advance)
            .sum();
        (w as i32 + 32) / 64
    }

    /// `text`, or as much of it as fits in `max` px followed by "…".
    pub fn fit(&self, size: Size, text: &str, max: i32) -> String {
        if self.width(size, text) <= max {
            return text.to_owned();
        }
        let mut s: String = text.to_owned();
        while !s.is_empty() {
            s.pop();
            let t = format!("{}\u{2026}", s.trim_end());
            if self.width(size, &t) <= max {
                return t;
            }
        }
        "\u{2026}".to_owned()
    }

    /// Draw `text` with its origin (left end of the baseline) at `x`, `baseline`.
    pub fn draw(
        &self,
        canvas: &mut Canvas,
        size: Size,
        text: &str,
        x: i32,
        baseline: i32,
        rgb: u32,
    ) {
        let mut pen = x * 64;
        for c in text.chars() {
            let Some(g) = self.glyph_or_fallback(size, c) else {
                continue;
            };
            let gx = (pen + 32) / 64 + g.left;
            let gy = baseline + g.top;
            let bitmap = &self.bitmaps[g.offset..g.offset + g.width * g.height];
            canvas.blend_alpha(gx, gy, g.width, g.height, bitmap, rgb);
            pen += g.advance as i32;
        }
    }
}

/// XRGB8888 pixels (little endian: B, G, R, X in memory).
pub struct Canvas<'a> {
    pub data: &'a mut [u8],
    pub width: i32,
    pub height: i32,
    /// Bytes per row.
    pub stride: usize,
}

impl Canvas<'_> {
    pub fn fill(&mut self, rgb: u32) {
        let px = (rgb | 0xff00_0000).to_le_bytes();
        for row in self.data.chunks_exact_mut(self.stride) {
            for p in row[..self.width as usize * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
        }
    }

    /// A filled rectangle with rounded, antialiased corners, inside the canvas.
    pub fn rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, rgb: u32) {
        let r = radius as f32;
        let mut alpha = vec![255u8; (w * h) as usize];
        for cy in 0..radius {
            for cx in 0..radius {
                let (dx, dy) = (r - cx as f32 - 0.5, r - cy as f32 - 0.5);
                let a = ((r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
                for (px, py) in [
                    (cx, cy),
                    (w - 1 - cx, cy),
                    (cx, h - 1 - cy),
                    (w - 1 - cx, h - 1 - cy),
                ] {
                    alpha[(py * w + px) as usize] = a;
                }
            }
        }
        self.blend_alpha(x, y, w as usize, h as usize, &alpha, rgb);
    }

    /// Blend `rgb` through an alpha bitmap at (x, y), clipped to the canvas.
    fn blend_alpha(&mut self, x: i32, y: i32, w: usize, h: usize, alpha: &[u8], rgb: u32) {
        let src = [
            (rgb & 0xff) as u16,
            ((rgb >> 8) & 0xff) as u16,
            ((rgb >> 16) & 0xff) as u16,
        ];
        for row in 0..h as i32 {
            let py = y + row;
            if py < 0 || py >= self.height {
                continue;
            }
            for col in 0..w as i32 {
                let px = x + col;
                if px < 0 || px >= self.width {
                    continue;
                }
                let a = u16::from(alpha[row as usize * w + col as usize]);
                if a == 0 {
                    continue;
                }
                let at = py as usize * self.stride + px as usize * 4;
                for (i, s) in src.iter().enumerate() {
                    let d = u16::from(self.data[at + i]);
                    // d + (s - d) * a / 255, rounded.
                    let v = (d * (255 - a) + s * a + 127) / 255;
                    self.data[at + i] = v as u8;
                }
            }
        }
    }

    /// The pixel at (x, y) as 0xRRGGBB (tests).
    #[cfg(test)]
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        let at = y as usize * self.stride + x as usize * 4;
        u32::from_le_bytes([self.data[at], self.data[at + 1], self.data[at + 2], 0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_baked_size() {
        let f = Font::get();
        assert_eq!(f.faces.len(), 3);
        for c in (32u8..127).map(char::from).chain(['\u{2026}', '\u{2019}']) {
            assert!(f.glyph(Size::Body, c).is_some(), "{c:?}");
            assert!(f.glyph(Size::Heading, c).is_some(), "{c:?}");
        }
        for c in '0'..='9' {
            assert!(f.glyph(Size::Code, c).is_some());
        }
        assert_eq!(f.px(Size::Code), 160);
    }

    #[test]
    fn widths_and_fallback() {
        let f = Font::get();
        assert_eq!(f.width(Size::Body, ""), 0);
        let a = f.width(Size::Heading, "Looking");
        assert!(a > 50 && a < 200, "{a}");
        assert!(f.width(Size::Heading, "Looking for your PC") > a);
        // Unknown characters draw as '?'.
        assert_eq!(f.width(Size::Body, "\u{e9}"), f.width(Size::Body, "?"));
    }

    #[test]
    fn fit_truncates_with_an_ellipsis() {
        let f = Font::get();
        assert_eq!(f.fit(Size::Body, "short", 500), "short");
        let long = "a very long PC name that cannot possibly fit in the space given";
        let t = f.fit(Size::Body, long, 200);
        assert!(t.ends_with('\u{2026}'), "{t}");
        assert!(f.width(Size::Body, &t) <= 200);
        assert!(t.len() < long.len());
    }

    #[test]
    fn draws_text_where_asked() {
        let f = Font::get();
        let (w, h) = (200, 60);
        let mut data = vec![0u8; w * h * 4];
        let mut c = Canvas {
            data: &mut data,
            width: w as i32,
            height: h as i32,
            stride: w * 4,
        };
        c.fill(0x000000);
        // A heading "I" at x 20: a solid vertical stem near x 20-25 above the baseline 50.
        f.draw(&mut c, Size::Heading, "I", 20, 50, 0xffffff);
        let lit = (0..w as i32).filter(|&x| c.pixel(x, 40) > 0x808080).count();
        assert!((1..=6).contains(&lit), "{lit}");
        assert!((15..35).any(|x| c.pixel(x, 40) == 0xffffff));
        assert_eq!(c.pixel(100, 40), 0);
        assert_eq!(c.pixel(20, 55), 0, "nothing below the baseline");
        // Clipped, not a panic.
        f.draw(&mut c, Size::Code, "8", 180, 30, 0xffffff);
        f.draw(&mut c, Size::Code, "8", -50, 200, 0xffffff);
    }
}
