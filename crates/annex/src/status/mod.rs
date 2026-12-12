//! Status screens shown while there is no video (PLAN 4.4, M3 step 4): what each one says
//! and how it is laid out, drawn on the CPU into an XRGB8888 SHM buffer (once per screen:
//! they are static). Colours are rtshell's dark theme; the font is [`font`] (Noto Sans
//! Light, what rtshell's UI font resolves to on the Surface). Pure: the display attaches the
//! pixels.

pub mod font;

use font::{Canvas, Font, Size};

/// rtshell's dark theme (`assets/themes/dark.toml` in surface-rt): background, text,
/// text_dim, accent.
const BACKGROUND: u32 = 0x14161b;
const TEXT: u32 = 0xeef0f4;
const TEXT_DIM: u32 = 0x9aa3b2;
const ACCENT: u32 = 0x5b8cff;
/// Left and right margin, px.
const MARGIN: i32 = 80;
/// Extra space between the pairing code's digits, px.
const CODE_SPACING: i32 = 28;

/// Longest PC name shown, px at heading size: a long name is shortened, not the sentence
/// around it.
const MAX_NAME_PX: i32 = 560;

fn name(pc: &str) -> String {
    Font::get().fit(Size::Heading, pc, MAX_NAME_PX)
}

/// What the screen says while not streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// Waiting for a beacon; `pc`: the PC whose stream was lost (reconnecting).
    Searching { pc: Option<String> },
    /// Paired and streaming starts: shown until the first frame.
    Connected { pc: String },
    /// A new PC: the code, and waiting for Accept there.
    Pairing { pc: String, code: u16 },
    /// The PC said no (or nobody answered within its 60 s): annexd ignores this device until
    /// it restarts. A tap tries again.
    Rejected { pc: String, timed_out: bool },
    /// Another device is connected to the PC (or our previous session hasn't ended there).
    Busy { pc: String },
    /// The PC can't stream to us (`why`: one sentence).
    Failed { pc: String, why: String },
}

impl Screen {
    /// A tap anywhere asks the connection to try again.
    pub fn tap_retries(&self) -> bool {
        matches!(self, Screen::Rejected { .. })
    }

    /// Keep the screen on (someone is looking at it); searching may let it blank.
    pub fn keeps_screen_on(&self) -> bool {
        matches!(self, Screen::Pairing { .. } | Screen::Connected { .. })
    }

    /// One line for the log.
    pub fn summary(&self) -> String {
        self.lines()
            .iter()
            .map(|l| l.text.clone())
            .collect::<Vec<_>>()
            .join(" / ")
    }

    fn lines(&self) -> Vec<Line> {
        let h = |t: String| Line::new(Size::Heading, TEXT, t, 0);
        let b = |t: &str| Line::new(Size::Body, TEXT_DIM, t.to_owned(), 28);
        match self {
            Screen::Searching { pc: None } => vec![
                h("Looking for your PC\u{2026}".into()),
                b("Start annexd on the PC. Both must be on the same network."),
            ],
            Screen::Searching { pc: Some(pc) } => vec![
                h(format!("Reconnecting to {}\u{2026}", name(pc))),
                b("Waiting for the PC: is it awake, and is annexd running?"),
            ],
            Screen::Connected { pc } => vec![h(format!("Connected to {}", name(pc)))],
            Screen::Pairing { pc, code } => vec![
                h(format!("Pair with {}", name(pc))),
                Line::new(Size::Code, ACCENT, format!("{code:04}"), 56),
                Line {
                    gap: 56,
                    ..b("Press Accept on the PC if it shows the same code.")
                },
            ],
            Screen::Rejected { pc, timed_out } => vec![
                h(if *timed_out {
                    format!("No answer from {}", name(pc))
                } else {
                    format!("{} didn't accept this device", name(pc))
                }),
                b("Restart annexd on the PC, then tap anywhere to try again."),
            ],
            Screen::Busy { pc } => vec![
                h(format!("{} is showing on another device", name(pc))),
                b("annex connects as soon as it is free."),
            ],
            Screen::Failed { pc, why } => vec![h(format!("Can't show {}", name(pc))), b(why)],
        }
    }

    /// Draw the screen onto `canvas` (its whole area).
    pub fn draw(&self, canvas: &mut Canvas) {
        canvas.fill(BACKGROUND);
        let font = Font::get();
        let max = canvas.width - 2 * MARGIN;
        let mut lines = self.lines();
        for l in &mut lines {
            if l.size != Size::Code {
                l.text = font.fit(l.size, &l.text, max);
            }
        }
        // Each line's extent above and below its baseline; the block is centred.
        let extents: Vec<(i32, i32)> = lines.iter().map(|l| l.extent(font)).collect();
        let total: i32 = lines
            .iter()
            .zip(&extents)
            .enumerate()
            .map(|(i, (l, e))| e.0 + e.1 + if i > 0 { l.gap } else { 0 })
            .sum();
        let mut y = (canvas.height - total) / 2;
        for (i, (l, e)) in lines.iter().zip(&extents).enumerate() {
            if i > 0 {
                y += l.gap;
            }
            let baseline = y + e.0;
            let x = (canvas.width - l.width(font)) / 2;
            if l.size == Size::Code {
                let mut x = x;
                for c in l.text.chars() {
                    let s = c.to_string();
                    font.draw(canvas, l.size, &s, x, baseline, l.rgb);
                    x += font.width(l.size, &s) + CODE_SPACING;
                }
            } else {
                font.draw(canvas, l.size, &l.text, x, baseline, l.rgb);
            }
            y = baseline + e.1;
        }
    }
}

struct Line {
    size: Size,
    rgb: u32,
    text: String,
    /// Space above it (after the previous line), px.
    gap: i32,
}

impl Line {
    fn new(size: Size, rgb: u32, text: String, gap: i32) -> Self {
        Self {
            size,
            rgb,
            text,
            gap,
        }
    }

    fn width(&self, font: &Font) -> i32 {
        if self.size == Size::Code {
            let n = self.text.chars().count() as i32;
            font.width(self.size, &self.text) + CODE_SPACING * (n - 1).max(0)
        } else {
            font.width(self.size, &self.text)
        }
    }

    /// (above, below) the baseline: the font's line for text, the digits' height for the
    /// code (the 160 px face's ascent leaves room for accents it doesn't have).
    fn extent(&self, font: &Font) -> (i32, i32) {
        if self.size == Size::Code {
            (font.px(self.size) * 72 / 100, 0)
        } else {
            font.metrics(self.size)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 1366;
    const H: usize = 768;

    fn render(s: &Screen) -> Vec<u8> {
        let mut data = vec![0u8; W * H * 4];
        s.draw(&mut Canvas {
            data: &mut data,
            width: W as i32,
            height: H as i32,
            stride: W * 4,
        });
        data
    }

    /// Rows that differ from the background, as (first, last).
    fn ink_rows(data: &[u8]) -> (usize, usize) {
        let bg = (BACKGROUND | 0xff00_0000).to_le_bytes();
        let rows: Vec<usize> = (0..H)
            .filter(|&y| {
                data[y * W * 4..(y + 1) * W * 4]
                    .chunks_exact(4)
                    .any(|p| p[..3] != bg[..3])
            })
            .collect();
        (rows[0], *rows.last().unwrap())
    }

    #[test]
    fn every_screen_draws_centred() {
        let pc = "archlinux".to_owned();
        let screens = [
            Screen::Searching { pc: None },
            Screen::Searching {
                pc: Some(pc.clone()),
            },
            Screen::Connected { pc: pc.clone() },
            Screen::Pairing {
                pc: pc.clone(),
                code: 42,
            },
            Screen::Rejected {
                pc: pc.clone(),
                timed_out: true,
            },
            Screen::Busy { pc: pc.clone() },
            Screen::Failed {
                pc,
                why: "Update annex and annexd to the same version.".into(),
            },
        ];
        for s in &screens {
            let d = render(s);
            let (top, bottom) = ink_rows(&d);
            let mid = (top + bottom) / 2;
            assert!(mid.abs_diff(H / 2) < 40, "{s:?}: ink {top}..{bottom}");
            assert!(!s.summary().is_empty());
        }
    }

    #[test]
    fn pairing_code_keeps_leading_zeros_and_is_big() {
        let s = Screen::Pairing {
            pc: "pc".into(),
            code: 7,
        };
        assert!(s.summary().contains("0007"));
        let (top, bottom) = ink_rows(&render(&s));
        assert!(bottom - top > 200, "{top}..{bottom}");
        assert!(s.keeps_screen_on());
        assert!(!s.tap_retries());
    }

    #[test]
    fn a_long_pc_name_is_shortened() {
        let name = "x".repeat(63);
        let s = Screen::Busy { pc: name };
        let d = render(&s);
        let bg = (BACKGROUND | 0xff00_0000).to_le_bytes();
        // Nothing drawn in the margins.
        for y in 0..H {
            for x in (0..MARGIN as usize - 2).chain(W - MARGIN as usize + 2..W) {
                let at = (y * W + x) * 4;
                assert_eq!(d[at..at + 3], bg[..3], "ink at {x},{y}");
            }
        }
        assert!(
            Screen::Rejected {
                pc: "a".into(),
                timed_out: false
            }
            .tap_retries()
        );
    }
}

/// `ANNEX_SCREENS_DIR=DIR cargo test -p annex dump_screens -- --ignored`: every screen as a
/// PPM, to look at them on the PC.
#[cfg(test)]
#[test]
#[ignore]
fn dump_screens() {
    let dir =
        std::path::PathBuf::from(std::env::var("ANNEX_SCREENS_DIR").expect("ANNEX_SCREENS_DIR"));
    let pc = "archlinux".to_owned();
    let screens = [
        ("searching", Screen::Searching { pc: None }),
        (
            "reconnecting",
            Screen::Searching {
                pc: Some(pc.clone()),
            },
        ),
        ("connected", Screen::Connected { pc: pc.clone() }),
        (
            "pairing",
            Screen::Pairing {
                pc: pc.clone(),
                code: 4821,
            },
        ),
        (
            "rejected",
            Screen::Rejected {
                pc: pc.clone(),
                timed_out: false,
            },
        ),
        (
            "timeout",
            Screen::Rejected {
                pc: pc.clone(),
                timed_out: true,
            },
        ),
        ("busy", Screen::Busy { pc: pc.clone() }),
        (
            "failed",
            Screen::Failed {
                pc,
                why: "annex and annexd are different versions: update both.".into(),
            },
        ),
    ];
    let (w, h) = (1366usize, 768usize);
    for (name, s) in screens {
        let mut data = vec![0u8; w * h * 4];
        s.draw(&mut Canvas {
            data: &mut data,
            width: w as i32,
            height: h as i32,
            stride: w * 4,
        });
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        for p in data.chunks_exact(4) {
            ppm.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
    }
}
