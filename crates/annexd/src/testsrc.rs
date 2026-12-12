//! Debug picture source (`ANNEX_TEST_SOURCE`), used instead of the virtual monitor to measure the stream
//! path without a desktop (a locked session paints nothing on the virtual output):
//! - a path: a raw bgr0 1366x768 clip (such as M0's `clip.bgr0`), looped at 60 Hz;
//! - `pattern`: a synthetic moving pattern at 60 Hz.

use std::fs::File;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::info;

use crate::Result;
use crate::clock::now_us;
use crate::encode::Encoder;
use crate::sender::Input;

pub struct TestSource {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

enum Source {
    Clip { frames: Vec<u8>, count: usize },
    Pattern,
}

impl TestSource {
    pub fn start(
        spec: &str,
        mut encoder: Encoder,
        width: u16,
        height: u16,
        force_key: Arc<AtomicBool>,
        out: SyncSender<Input>,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let (w, h) = (usize::from(width), usize::from(height));
        let size = w * h * 4;
        let source = if spec == "pattern" {
            Source::Pattern
        } else {
            let mut frames = Vec::new();
            File::open(spec)
                .map_err(|e| format!("{spec}: {e}"))?
                .read_to_end(&mut frames)?;
            let count = frames.len() / size;
            if count == 0 {
                return Err(format!("{spec}: shorter than one {w}x{h} bgr0 frame").into());
            }
            Source::Clip { frames, count }
        };
        info!(
            spec,
            "test source instead of the virtual monitor (debugging)"
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("testsrc".into())
            .spawn(move || {
                let period = Duration::from_micros(16_667);
                let mut next = Instant::now();
                let mut scratch = vec![0u8; size];
                let mut n = 0usize;
                while !stop2.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    }
                    next += period;
                    let picture: &[u8] = match &source {
                        Source::Clip { frames, count } => {
                            let i = n % count;
                            &frames[i * size..(i + 1) * size]
                        }
                        Source::Pattern => {
                            draw_pattern(&mut scratch, w, h, n);
                            &scratch
                        }
                    };
                    n += 1;
                    let key = force_key.swap(false, Ordering::AcqRel);
                    match encoder.encode(picture, w * 4, now_us(), key) {
                        Ok(Some(f)) => {
                            if out.send(Input::Frame(f)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            on_error(format!("encode: {e}"));
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for TestSource {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Diagonal stripes scrolling 4 px per frame plus a moving block: some motion everywhere.
fn draw_pattern(buf: &mut [u8], w: usize, h: usize, n: usize) {
    let bx = (n * 7) % (w - 200);
    let by = (n * 3) % (h - 150);
    for y in 0..h {
        let row = &mut buf[y * w * 4..(y + 1) * w * 4];
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let v = ((x + y + n * 4) / 16 % 2 * 160 + 40) as u8;
            let in_box = (bx..bx + 200).contains(&x) && (by..by + 150).contains(&y);
            px.copy_from_slice(&if in_box {
                [40, 200, 240, 0]
            } else {
                [v, v / 2, 255 - v, 0]
            });
        }
    }
}
