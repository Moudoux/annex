//! Status screens shown while there is no video (PLAN 4.4, M3 step 4): what each one says
//! and how it is laid out, drawn on the CPU into an XRGB8888 SHM buffer (once per screen:
//! they are static). Colours are rtshell's dark theme; the font is [`font`] (Noto Sans
//! Light, what rtshell's UI font resolves to on the Surface). Pure: the display attaches the
//! pixels.

pub mod font;

use annex_keys::PublicKey;
use font::{Canvas, Font, Size};

use crate::net::discover::Choice;

/// rtshell's dark theme (`assets/themes/dark.toml` in surface-rt): background, surface
/// (cards), text, text_dim, accent.
const BACKGROUND: u32 = 0x14161b;
const CARD: u32 = 0x1f232b;
const TEXT: u32 = 0xeef0f4;
const TEXT_DIM: u32 = 0x9aa3b2;
const ACCENT: u32 = 0x5b8cff;
/// Left and right margin, px.
const MARGIN: i32 = 80;
/// Extra space between the pairing code's digits, px.
const CODE_SPACING: i32 = 28;

/// The Choose screen's cards, px: size, space between them, corner radius, inner margin, and
/// the space under the heading.
const CARD_W: i32 = 640;
const CARD_H: i32 = 96;
const CARD_GAP: i32 = 16;
const CARD_RADIUS: i32 = 16;
const CARD_PAD: i32 = 32;
const CARDS_TOP: i32 = 40;
/// More PCs than this aren't offered (the last in order are new ones).
const MAX_CARDS: usize = 5;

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
    /// Several PCs run annexd: a tap on one connects to it.
    Choose { pcs: Vec<Choice> },
    /// The PC the user chose, until it answers.
    Connecting { pc: String },
    /// Paired and streaming starts: shown until the first frame.
    Connected { pc: String },
    /// A new PC: the code, and waiting for Accept there.
    Pairing { pc: String, code: u16 },
    /// The PC said no (or nobody answered within its 60 s): annexd ignores this device until
    /// it restarts. A tap tries again.
    Rejected { pc: String, timed_out: bool },
    /// Another device is connected to the PC (or our previous session hasn't ended there). A
    /// tap looks for any PC.
    Busy { pc: String },
    /// The PC can't stream to us (`why`: one sentence). A tap looks for any PC.
    Failed { pc: String, why: String },
}

impl Screen {
    /// A tap anywhere asks the connection to try again.
    pub fn tap_retries(&self) -> bool {
        matches!(
            self,
            Screen::Searching { pc: Some(_) }
                | Screen::Rejected { .. }
                | Screen::Busy { .. }
                | Screen::Failed { .. }
        )
    }

    /// The PCs with a card.
    fn cards(&self) -> &[Choice] {
        match self {
            Screen::Choose { pcs } => &pcs[..pcs.len().min(MAX_CARDS)],
            _ => &[],
        }
    }

    /// Whether the user can choose this PC here.
    pub fn offers(&self, key: &PublicKey) -> bool {
        self.cards().iter().any(|c| &c.key == key)
    }

    /// The PC whose card is at `position` on a `width` x `height` screen.
    pub fn choice_at(&self, width: i32, height: i32, position: (f64, f64)) -> Option<PublicKey> {
        let cards = self.cards();
        let (x, top) = cards_origin(width, height, cards.len());
        let (px, py) = (position.0 - f64::from(x), position.1 - f64::from(top));
        if px < 0.0 || px >= f64::from(CARD_W) || py < 0.0 {
            return None;
        }
        let step = f64::from(CARD_H + CARD_GAP);
        if py % step >= f64::from(CARD_H) {
            return None; // between two
        }
        cards.get((py / step) as usize).map(|c| c.key)
    }

    /// Keep the screen on (someone is looking at it); searching may let it blank.
    pub fn keeps_screen_on(&self) -> bool {
        matches!(
            self,
            Screen::Pairing { .. } | Screen::Connecting { .. } | Screen::Connected { .. }
        )
    }

    /// One line for the log.
    pub fn summary(&self) -> String {
        let lines = self.lines().into_iter().map(|l| l.text);
        let cards = self.cards().iter().map(|c| c.name.clone());
        lines.chain(cards).collect::<Vec<_>>().join(" / ")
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
                b("Tap to look for another PC."),
            ],
            Screen::Choose { .. } => vec![h("Which PC?".into())],
            Screen::Connecting { pc } => vec![h(format!("Connecting to {}\u{2026}", name(pc)))],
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
                b("annex connects as soon as it is free. Tap to look for another PC."),
            ],
            Screen::Failed { pc, why } => vec![
                h(format!("Can't show {}", name(pc))),
                b(why),
                b("Tap to look for another PC."),
            ],
        }
    }

    /// Draw the screen onto `canvas` (its whole area).
    pub fn draw(&self, canvas: &mut Canvas) {
        canvas.fill(BACKGROUND);
        let font = Font::get();
        if let Screen::Choose { .. } = self {
            self.draw_cards(canvas, font);
            return;
        }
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

    /// The Choose screen: the heading, and a card per PC.
    fn draw_cards(&self, canvas: &mut Canvas, font: &Font) {
        let cards = self.cards();
        let (x, mut y) = cards_origin(canvas.width, canvas.height, cards.len());
        for l in self.lines() {
            let baseline = y - CARDS_TOP - font.metrics(l.size).1;
            let x = (canvas.width - l.width(font)) / 2;
            font.draw(canvas, l.size, &l.text, x, baseline, l.rgb);
        }
        let baseline = |size| {
            let (above, below) = font.metrics(size);
            (CARD_H - above - below) / 2 + above
        };
        for c in cards {
            canvas.rounded_rect(x, y, CARD_W, CARD_H, CARD_RADIUS, CARD);
            let mut room = CARD_W - 2 * CARD_PAD;
            if !c.paired {
                let note = "Not paired yet";
                let w = font.width(Size::Body, note);
                let at = (x + CARD_W - CARD_PAD - w, y + baseline(Size::Heading));
                font.draw(canvas, Size::Body, note, at.0, at.1, TEXT_DIM);
                room -= w + CARD_PAD;
            }
            let name = font.fit(Size::Heading, &c.name, room);
            let at = (x + CARD_PAD, y + baseline(Size::Heading));
            font.draw(canvas, Size::Heading, &name, at.0, at.1, TEXT);
            y += CARD_H + CARD_GAP;
        }
    }
}

/// Top left corner of the first of `n` cards; they and the heading above are centred.
fn cards_origin(width: i32, height: i32, n: usize) -> (i32, i32) {
    let (above, below) = Font::get().metrics(Size::Heading);
    let heading = above + below + CARDS_TOP;
    let cards = n as i32 * (CARD_H + CARD_GAP) - CARD_GAP;
    (
        (width - CARD_W) / 2,
        (height - heading - cards) / 2 + heading,
    )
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

    fn choose(names: &[&str]) -> Screen {
        let pcs = names.iter().enumerate().map(|(i, n)| Choice {
            key: [i as u8; 32],
            name: (*n).to_owned(),
            paired: i < 2,
        });
        Screen::Choose { pcs: pcs.collect() }
    }

    #[test]
    fn a_tap_finds_the_card_drawn_there() {
        for n in 2..=7 {
            let s = choose(&["a"; 7][..n]);
            let d = render(&s);
            let (w, h) = (W as i32, H as i32);
            let mut hit = Vec::new();
            for y in 0..H {
                // Left of the names: card colour exactly where a tap counts.
                let at = (y * W + (W - CARD_W as usize) / 2 + 20) * 4;
                let drawn = d[at..at + 3] == CARD.to_le_bytes()[..3];
                let key = s.choice_at(w, h, (f64::from((w - CARD_W) / 2 + 20), y as f64 + 0.5));
                assert_eq!(drawn, key.is_some(), "{n} PCs, y {y}");
                hit.extend(key);
            }
            hit.dedup();
            let want: Vec<PublicKey> = (0..n.min(MAX_CARDS)).map(|i| [i as u8; 32]).collect();
            assert_eq!(hit, want);
            assert!(want.iter().all(|k| s.offers(k)) && !s.offers(&[9; 32]));
            assert_eq!(s.choice_at(w, h, (10.0, 384.0)), None);
            assert_eq!(s.choice_at(w, h, (f64::from(w) - 10.0, 384.0)), None);
        }
        let other = Screen::Searching { pc: None };
        assert_eq!(other.choice_at(W as i32, H as i32, (683.0, 384.0)), None);
    }

    #[test]
    fn every_screen_draws_centred() {
        let pc = "archlinux".to_owned();
        let screens = [
            Screen::Searching { pc: None },
            Screen::Searching {
                pc: Some(pc.clone()),
            },
            choose(&["archlinux", "MacBook-Pro"]),
            choose(&["a", "b", "c", "d", "e"]),
            Screen::Connecting { pc: pc.clone() },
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
        (
            "choose",
            Screen::Choose {
                pcs: [
                    ("archlinux", true),
                    ("MacBook-Pro", true),
                    ("new-pc", false),
                ]
                .iter()
                .enumerate()
                .map(|(i, (name, paired))| Choice {
                    key: [i as u8; 32],
                    name: (*name).into(),
                    paired: *paired,
                })
                .collect(),
            },
        ),
        ("connecting", Screen::Connecting { pc: pc.clone() }),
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
