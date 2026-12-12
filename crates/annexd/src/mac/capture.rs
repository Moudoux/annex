//! ScreenCaptureKit capture of the virtual display (PLAN 4.7). Pictures go to VideoToolbox as
//! the IOSurfaces they arrive in: no copies. macOS sends one only when something changed; a
//! thread encodes a coarse picture again while the screen stays still ([`crate::refine`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFNumber, CFRetained, CFString};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};
use tracing::{debug, info};

use crate::Result;
use crate::clock::now_us;
use crate::encode::{Encoder, attachment};
use crate::refine::Refine;
use crate::sender::Input;

/// Luma mean squared error up to which a picture isn't refined: 48 dB, as on Linux.
const GOOD_MSE: f32 = 1.0;
/// For a new display to appear in ScreenCaptureKit, and for each answer from it.
const TIMEOUT: Duration = Duration::from_secs(5);

type OnError = Box<dyn FnOnce(String) + Send>;
/// Runs once, for the first error.
#[derive(Clone)]
struct Failed(Arc<Mutex<Option<OnError>>>);

impl Failed {
    fn report(&self, e: String) {
        let f = self.0.lock().unwrap().take();
        if let Some(f) = f {
            f(e);
        }
    }
}

struct State {
    encoder: Encoder,
    width: usize,
    height: usize,
    force_key: Arc<AtomicBool>,
    out: SyncSender<Input>,
    /// The last picture and its number, to encode it again.
    last: Option<(u64, CFRetained<CVPixelBuffer>)>,
    /// To the refining thread, which ends when all senders are gone.
    encoded: mpsc::Sender<Encoded>,
}

// SAFETY: pixel buffers are thread-safe CoreFoundation objects, and nothing writes to `last`:
// ScreenCaptureKit doesn't reuse a buffer that is still retained.
unsafe impl Send for State {}

/// A picture came out of the encoder.
struct Encoded {
    picture: u64,
    repeat: bool,
    mse: Option<f32>,
}

struct Shared {
    /// `None` once stopped: frees the encoder and the channels even if macOS keeps the object.
    state: Mutex<Option<State>>,
    failed: Failed,
}

impl Shared {
    /// Encode `picture` and send it on. Called with the state locked.
    fn encode(&self, s: &mut State, n: u64, picture: &CVPixelBuffer, at_us: u64, repeat: bool) {
        let key = s.force_key.swap(false, Ordering::AcqRel);
        let (out, encoded) = (s.out.clone(), s.encoded.clone());
        let (failed, force_key) = (self.failed.clone(), s.force_key.clone());
        let sent = s.encoder.submit(picture, at_us, key, move |r| match r {
            Ok(Some((frame, mse))) => {
                // Errors mean the other end is gone: the session is over.
                let _ = out.send(Input::Frame(frame));
                let _ = encoded.send(Encoded {
                    picture: n,
                    repeat,
                    mse,
                });
            }
            Ok(None) if key => force_key.store(true, Ordering::Release),
            Ok(None) => {}
            Err(e) => failed.report(format!("encode: {e}")),
        });
        if let Err(e) = sent {
            self.failed.report(e.to_string());
        }
    }

    /// Encode picture `n` again, unless there is a newer one.
    fn repeat(&self, n: u64) {
        let mut state = self.state.lock().unwrap();
        let Some(s) = state.as_mut() else { return };
        if let Some((last, picture)) = s.last.clone()
            && last == n
        {
            self.encode(s, n, &picture, now_us(), true);
        }
    }
}

/// The refining thread: repeats the last picture while it is coarse and nothing new comes.
fn refine(shared: &Shared, rx: &mpsc::Receiver<Encoded>) {
    let mut refine = Refine::new(GOOD_MSE);
    let mut due: Option<(Instant, u64)> = None;
    let mut first_mse = None;
    let mut repeats = 0u32;
    loop {
        let event = match due {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some((t, _)) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
        };
        match event {
            Ok(e) => {
                let wait = if e.repeat {
                    repeats += 1;
                    refine.repeated(e.mse)
                } else {
                    (first_mse, repeats) = (e.mse, 0);
                    refine.picture(e.mse)
                };
                due = wait.map(|d| (Instant::now() + d, e.picture));
                if due.is_none() && repeats > 0 {
                    debug!(repeats, from = ?first_mse, to = ?e.mse, "refined (mean squared error)");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some((_, n)) = due.take() {
                    shared.repeat(n);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop.
    #[unsafe(super(NSObject))]
    #[name = "AnnexdStreamOutput"]
    #[ivars = Arc<Shared>]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn frame(&self, _: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                self.picture(sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stopped(&self, _: &SCStream, error: &NSError) {
            self.ivars()
                .failed
                .report(format!("macOS stopped the capture: {}", describe(error)));
        }
    }
);

impl Output {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }

    fn picture(&self, sample: &CMSampleBuffer) {
        let capture_us = now_us();
        let mut state = self.ivars().state.lock().unwrap();
        let Some(s) = state.as_mut() else { return };
        if !is_complete(sample) {
            return; // nothing changed on the screen: no picture
        }
        // SAFETY: a valid sample buffer.
        let Some(picture) = (unsafe { sample.image_buffer() }) else {
            return;
        };
        let size = (
            CVPixelBufferGetWidth(&picture),
            CVPixelBufferGetHeight(&picture),
        );
        if size != (s.width, s.height) {
            debug!(?size, "unexpected picture size: ignored");
            return;
        }
        let n = s.last.as_ref().map_or(0, |(n, _)| n + 1);
        s.last = Some((n, picture.clone()));
        self.ivars().encode(s, n, &picture, capture_us, false);
    }
}

/// Whether the sample carries a new picture (`SCFrameStatusComplete`).
fn is_complete(sample: &CMSampleBuffer) -> bool {
    // SAFETY: a constant string of ScreenCaptureKit; NSString and CFString are the same.
    let key: &CFString = unsafe { &*std::ptr::from_ref(SCStreamFrameInfoStatus).cast() };
    attachment(sample, key)
        .and_then(|v| v.downcast::<CFNumber>().ok())
        .and_then(|n| n.as_i64())
        .is_some_and(|n| n == SCFrameStatus::Complete.0 as i64)
}

fn describe(e: &NSError) -> String {
    format!("{} ({} {})", e.localizedDescription(), e.domain(), e.code())
}

/// Moves an object from a completion handler's thread to ours.
struct Carry<T>(T);
// SAFETY: used for SCDisplay only, an immutable description with an atomic reference count.
unsafe impl Send for Carry<Retained<SCDisplay>> {}

/// The ScreenCaptureKit object of display `id`; `None` if it doesn't list it (yet).
fn find_display(id: u32) -> Result<Option<Retained<SCDisplay>>> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, e: *mut NSError| {
        // SAFETY: null or valid objects, for the duration of the call.
        let r = unsafe {
            match (content.as_ref(), e.as_ref()) {
                (Some(c), _) => Ok(c.displays().iter().find(|d| d.displayID() == id).map(Carry)),
                (None, Some(e)) => Err(describe(e)),
                (None, None) => Err("no answer".into()),
            }
        };
        let _ = tx.send(r);
    });
    // SAFETY: the handler has the documented signature; the block is copied.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    let found = rx
        .recv_timeout(TIMEOUT)
        .map_err(|_| "list displays: no answer from macOS")?
        .map_err(|e| format!("list displays: {e}"))?;
    Ok(found.map(|d| d.0))
}

pub struct Capture {
    stream: Retained<SCStream>,
    /// The stream doesn't keep it alive by itself as its delegate.
    _output: Retained<Output>,
    shared: Arc<Shared>,
    refine: Option<JoinHandle<()>>,
    _queue: DispatchRetained<DispatchQueue>,
    stopped: bool,
}

// SAFETY: SCStream may be used from any thread (its callbacks come on our queue); `Output`'s
// state is behind a mutex.
unsafe impl Send for Capture {}
// SAFETY: there are no methods on a shared reference.
unsafe impl Sync for Capture {}

impl Capture {
    /// Start capturing display `node`. Encoded frames go to `out`; `force_key` makes the next
    /// frame a keyframe. `on_error` runs once if the stream or encoder fails.
    pub fn start(
        node: u32,
        encoder: Encoder,
        width: u16,
        height: u16,
        force_key: Arc<AtomicBool>,
        out: SyncSender<Input>,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let t0 = Instant::now();
        let display = loop {
            if let Some(d) = find_display(node)? {
                break d;
            }
            if t0.elapsed() > TIMEOUT {
                return Err(format!("display {node} did not appear in ScreenCaptureKit").into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // SAFETY: plain getters. In points, so a scaled mode shows here.
        let mode = unsafe { (display.width(), display.height()) };
        if mode != (width as isize, height as isize) {
            return Err(format!(
                "macOS runs the virtual display at {}x{} instead of {width}x{height}: choose \
                 {width}x{height} for \"Surface RT\" in System Settings > Displays",
                mode.0, mode.1
            )
            .into());
        }
        let failed = Failed(Arc::new(Mutex::new(Some(Box::new(on_error)))));
        let (encoded, encoded_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(Some(State {
                encoder,
                width: width.into(),
                height: height.into(),
                force_key,
                out,
                last: None,
                encoded,
            })),
            failed,
        });
        let output = Output::new(shared.clone());
        let queue = DispatchQueue::new(
            "annexd.capture",
            Some(&DispatchQueueAttr::with_qos_class(
                DispatchQueueAttr::SERIAL,
                DispatchQoS::UserInteractive,
                0,
            )),
        );
        // SAFETY: documented use; the stream keeps `output` and the queue alive.
        let stream = unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(width.into());
            config.setHeight(height.into());
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            config.setShowsCursor(true);
            // The display itself limits it to 60 Hz; asking for exactly 1/60 s drops frames
            // that come a little early.
            config.setMinimumFrameInterval(CMTime::new(1, 120));
            // One of them is kept for refining.
            config.setQueueDepth(6);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| format!("capture: {}", describe(&e)))?;
            stream
        };
        // From here on, dropping it stops the stream.
        let mut this = Self {
            stream,
            _output: output,
            shared: shared.clone(),
            refine: None,
            _queue: queue,
            stopped: false,
        };
        this.refine = Some(
            std::thread::Builder::new()
                .name("refine".into())
                .spawn(move || refine(&shared, &encoded_rx))?,
        );
        let (handler, rx) = completion();
        // SAFETY: the block is copied.
        unsafe {
            this.stream
                .startCaptureWithCompletionHandler(Some(&handler))
        };
        rx.recv_timeout(TIMEOUT)
            .map_err(|_| "start capture: no answer from macOS")?
            .map_err(|e| format!("start capture: {e}"))?;
        info!("capture started in {} ms", t0.elapsed().as_millis());
        Ok(this)
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        let (handler, rx) = completion();
        // SAFETY: the block is copied.
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&handler)) };
        if let Ok(Err(e)) = rx.recv_timeout(Duration::from_secs(2)) {
            debug!("stop capture: {e}"); // such as: already stopped
        }
        // Finishes the last frames and lets go of the channels, which ends the refining thread.
        let state = self.shared.state.lock().unwrap().take();
        drop(state);
        if let Some(t) = self.refine.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

type Completion = (
    RcBlock<dyn Fn(*mut NSError)>,
    mpsc::Receiver<Result<(), String>>,
);

/// A completion handler and where its result arrives.
fn completion() -> Completion {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |e: *mut NSError| {
        // SAFETY: null or a valid error, for the duration of the call.
        let r = unsafe { e.as_ref() }.map_or(Ok(()), |e| Err(describe(e)));
        let _ = tx.send(r);
    });
    (handler, rx)
}
