//! PipeWire capture of KWin's virtual output node, SHM BGRx (PLAN 4.3), encoded on the
//! PipeWire thread: NVENC copies the picture to the GPU itself, so annexd makes one copy
//! into the encoder's frame and nothing else.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::Pod;
use tracing::{debug, info};

use crate::Result;
use crate::clock::now_us;
use crate::encode::Encoder;
use crate::sender::Input;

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
}

/// Process-callback outcomes, logged at debug level every 5 s.
#[derive(Default)]
struct Counts {
    since: Option<std::time::Instant>,
    calls: u32,
    no_buffer: u32,
    empty: u32,
    encoded: u32,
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

    let ml = mainloop.clone();
    let _quit = quit_rx.attach(mainloop.loop_(), move |()| ml.quit());

    let stream = pw::stream::StreamBox::new(
        &core,
        "annexd",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let data = Data {
        encoder,
        width: width.into(),
        height: height.into(),
        format_ok: false,
        force_key,
        out,
        error: Rc::new(RefCell::new(None)),
        counts: Counts::default(),
    };
    let error = data.error.clone();
    let ml_err = mainloop.clone();
    let ml_err2 = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(move |_, d, old, new| {
            debug!("pipewire stream {old:?} -> {new:?}");
            if let pw::stream::StreamState::Error(e) = new {
                *d.error.borrow_mut() = Some(format!("pipewire stream: {e}"));
                ml_err.quit();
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
                ml_err2.quit();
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
            match d.encoder.encode(pixels, stride, capture_us, key) {
                Ok(Some(f)) => {
                    d.counts.encoded += 1;
                    if d.out.send(Input::Frame(f)).is_err() {
                        ml_err2.quit(); // sender gone: session over
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    *d.error.borrow_mut() = Some(format!("encode: {e}"));
                    ml_err2.quit();
                }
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
    mainloop.run();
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
