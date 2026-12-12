//! ScreenCaptureKit capture of the virtual display (PLAN 4.7). Pictures go to VideoToolbox as
//! the IOSurfaces they arrive in: no copies. macOS sends one only when something changed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{CVPixelBufferGetHeight, CVPixelBufferGetWidth, kCVPixelFormatType_32BGRA};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};
use tracing::{debug, info};

use crate::Result;
use crate::clock::now_us;
use crate::encode::Encoder;
use crate::sender::Input;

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
}

struct Ivars {
    /// `None` once stopped: frees the encoder and the channel even if macOS keeps the object.
    state: Mutex<Option<State>>,
    failed: Failed,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop.
    #[unsafe(super(NSObject))]
    #[name = "AnnexdStreamOutput"]
    #[ivars = Ivars]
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
    fn new(state: State, failed: Failed) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars {
            state: Mutex::new(Some(state)),
            failed,
        });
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
        let key = s.force_key.swap(false, Ordering::AcqRel);
        let (out, failed, force_key) = (
            s.out.clone(),
            self.ivars().failed.clone(),
            s.force_key.clone(),
        );
        let sent = s
            .encoder
            .submit(&picture, capture_us, key, move |r| match r {
                // An error here means the sender is gone: the session is over.
                Ok(Some(f)) => drop(out.send(Input::Frame(f))),
                Ok(None) if key => force_key.store(true, Ordering::Release),
                Ok(None) => {}
                Err(e) => failed.report(format!("encode: {e}")),
            });
        if let Err(e) = sent {
            self.ivars().failed.report(e.to_string());
        }
    }
}

/// Whether the sample carries a new picture (`SCFrameStatusComplete`).
fn is_complete(sample: &CMSampleBuffer) -> bool {
    // SAFETY: ScreenCaptureKit documents an array of dictionaries with string keys; the key
    // is an NSString, which is a CFString.
    unsafe {
        let Some(all) = sample.sample_attachments_array(false) else {
            return false;
        };
        let all = CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(all);
        let key: &CFString = &*std::ptr::from_ref(SCStreamFrameInfoStatus).cast();
        all.get(0)
            .and_then(|d| d.get(key))
            .and_then(|v| v.downcast::<CFNumber>().ok())
            .and_then(|n| n.as_i64())
            .is_some_and(|n| n == SCFrameStatus::Complete.0 as i64)
    }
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
    output: Retained<Output>,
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
        let output = Output::new(
            State {
                encoder,
                width: width.into(),
                height: height.into(),
                force_key,
                out,
            },
            failed,
        );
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
            config.setQueueDepth(5);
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
        let this = Self {
            stream,
            output,
            _queue: queue,
            stopped: false,
        };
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
        // Finishes the last frames and lets go of the sender's channel.
        let state = self.output.ivars().state.lock().unwrap().take();
        drop(state);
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
