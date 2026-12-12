//! PipeWire capture of KWin's virtual output node, SHM BGRx (PLAN 4.3), encoded on the
//! PipeWire thread: NVENC copies the picture to the GPU itself, so annexd makes one copy
//! into the encoder's frame and nothing else. The same thread encodes a coarse picture again
//! while the screen stays still ([`crate::refine`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::loop_::Timeout;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::Pod;
use tracing::{debug, info};

use crate::Result;
use crate::clock::now_us;
use crate::encode::Encoder;
use crate::refine::Refine;
use crate::sender::{EncodedFrame, Input};

/// Average QP up to which a picture isn't refined. Measured: 48.1 dB at this QP, and repeating
/// down to QP 5 adds only 0.7 dB.
const GOOD_QP: f32 = 12.0;

pub struct Capture {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// Start capturing `node`. Encoded frames go to `out`; `force_key` makes the next frame
    /// a keyframe. `on_error` runs once if the stream or encoder fails.
    pub fn start(
        node: u32,
        encoder: Encoder,
        width: u16,
        height: u16,
        force_key: Arc<AtomicBool>,
        out: SyncSender<Input>,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                if let Err(e) = run(node, encoder, width, height, force_key, out, quit_rx) {
                    on_error(e.to_string());
                }
            })?;
        Ok(Self {
            quit,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Data {
    encoder: Encoder,
    width: u32,
    height: u32,
    format_ok: bool,
    force_key: Arc<AtomicBool>,
    out: SyncSender<Input>,
    /// Set on failure; the main loop quits and `run` returns it.
    error: Rc<RefCell<Option<String>>>,
    counts: Counts,
    refine: Refine,
    /// When to encode the last picture again.
    repeat_at: Option<Instant>,
}

impl Data {
    /// Send what the encoder returned. False when the capture should stop: it failed, or the
    /// sender is gone (the session is over).
    fn send(&mut self, encoded: Result<Option<EncodedFrame>>) -> bool {
        match encoded {
            Ok(Some(f)) => self.out.send(Input::Frame(f)).is_ok(),
            Ok(None) => true,
            Err(e) => {
                *self.error.borrow_mut() = Some(format!("encode: {e}"));
                false
            }
        }
    }

    /// Encode the last picture again if it is time and nothing new came. False: stop.
    fn repeat_if_due(&mut self) -> bool {
        if self.repeat_at.is_none_or(|t| Instant::now() < t) {
            return true;
        }
        let key = self.force_key.swap(false, Ordering::AcqRel);
        let encoded = self.encoder.repeat(now_us(), key);
        self.repeat_at = self
            .refine
            .repeated(self.encoder.last_qp())
            .map(|d| Instant::now() + d);
        self.counts.repeated += 1;
        self.send(encoded)
    }
}

/// Process-callback outcomes, logged at debug level every 5 s.
#[derive(Default)]
struct Counts {
    since: Option<std::time::Instant>,
    calls: u32,
    no_buffer: u32,
    empty: u32,
    encoded: u32,
    repeated: u32,
}

impl Counts {
    fn tick(&mut self) {
        let since = *self.since.get_or_insert_with(std::time::Instant::now);
        if since.elapsed().as_secs() >= 5 {
            debug!(
                calls = self.calls,
                no_buffer = self.no_buffer,
                empty = self.empty,
                encoded = self.encoded,
                repeated = self.repeated,
                "pipewire process"
            );
            *self = Counts {
                since: Some(std::time::Instant::now()),
                ..Counts::default()
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    node: u32,
    encoder: Encoder,
    width: u16,
    height: u16,
    force_key: Arc<AtomicBool>,
    out: SyncSender<Input>,
    quit_rx: pw::channel::Receiver<()>,
) -> Result<()> {
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;

    let quit = Rc::new(Cell::new(false));
    let q = quit.clone();
    let _quit = quit_rx.attach(mainloop.loop_(), move |()| q.set(true));

    let stream = pw::stream::StreamBox::new(
        &core,
        "annexd",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let data = Rc::new(RefCell::new(Data {
        encoder,
        width: width.into(),
        height: height.into(),
        format_ok: false,
        force_key,
        out,
        error: Rc::new(RefCell::new(None)),
        counts: Counts::default(),
        refine: Refine::new(GOOD_QP),
        repeat_at: None,
    }));
    let error = data.borrow().error.clone();
    let (quit_state, quit_process) = (quit.clone(), quit.clone());
    let _listener = stream
        .add_local_listener_with_user_data(data.clone())
        .state_changed(move |_, d, old, new| {
            debug!("pipewire stream {old:?} -> {new:?}");
            if let pw::stream::StreamState::Error(e) = new {
                *d.borrow().error.borrow_mut() = Some(format!("pipewire stream: {e}"));
                quit_state.set(true);
            }
        })
        .param_changed(|_, d, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let size = info.size();
            let mut d = d.borrow_mut();
            d.format_ok = matches!(info.format(), VideoFormat::BGRx | VideoFormat::BGRA)
                && size.width == d.width
                && size.height == d.height;
            info!(
                "pipewire format {:?} {}x{} max {}/{} fps{}",
                info.format(),
                size.width,
                size.height,
                info.max_framerate().num,
                info.max_framerate().denom,
                if d.format_ok {
                    ""
                } else {
                    " (unexpected: frames ignored)"
                }
            );
        })
        .process(move |stream, d| {
            let mut d = d.borrow_mut();
            d.counts.calls += 1;
            d.counts.tick();
            let Some(mut buffer) = stream.dequeue_buffer() else {
                d.counts.no_buffer += 1;
                return;
            };
            if !d.format_ok || d.error.borrow().is_some() {
                return;
            }
            let capture_us = now_us();
            let datas = buffer.datas_mut();
            let Some(plane) = datas.first_mut() else {
                return;
            };
            let chunk = plane.chunk();
            let (offset, size, stride) = (
                chunk.offset() as usize,
                chunk.size() as usize,
                chunk.stride(),
            );
            if size == 0 {
                d.counts.empty += 1;
                return; // metadata-only buffer: no new picture
            }
            let Some(bytes) = plane.data() else {
                *d.error.borrow_mut() = Some("buffer not mapped (dmabuf offered?)".into());
                quit_process.set(true);
                return;
            };
            let Some(pixels) = bytes.get(offset..offset + size) else {
                return;
            };
            let stride = if stride > 0 {
                stride as usize
            } else {
                d.width as usize * 4
            };
            let key = d.force_key.swap(false, Ordering::AcqRel);
            let encoded = d.encoder.encode(pixels, stride, capture_us, key);
            if matches!(encoded, Ok(Some(_))) {
                d.counts.encoded += 1;
            }
            let qp = d.encoder.last_qp();
            d.repeat_at = d.refine.picture(qp).map(|t| Instant::now() + t);
            if !d.send(encoded) {
                quit_process.set(true);
            }
        })
        .register()?;

    let format = format_pod(width.into(), height.into())?;
    let mut params = [Pod::from_bytes(&format).ok_or("format pod")?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    debug!(node, "pipewire stream connecting");
    // Instead of `mainloop.run()`, to wake up for a repeat only when one is due.
    while !quit.get() {
        let due = data.borrow().repeat_at;
        let timeout = match due {
            // Whole milliseconds, rounded up: not early, so no busy loop.
            Some(t) => Timeout::Finite(
                t.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
            ),
            None => Timeout::Infinite,
        };
        let r = mainloop.loop_().iterate(timeout);
        if r < 0 && r != -nix::libc::EINTR {
            return Err(format!("pipewire loop: error {r}").into());
        }
        if !quit.get() && !data.borrow_mut().repeat_if_due() {
            break;
        }
    }
    let _ = stream.disconnect();
    match error.take() {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}

fn format_pod(width: u32, height: u32) -> Result<Vec<u8>> {
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            spa::utils::Rectangle { width, height }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Fraction,
            spa::utils::Fraction { num: 0, denom: 1 }
        ),
        spa::pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 1, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    );
    let (cursor, _) = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("serialize format: {e:?}"))?;
    Ok(cursor.into_inner())
}
