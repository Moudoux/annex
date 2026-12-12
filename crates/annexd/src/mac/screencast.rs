//! The virtual monitor on macOS (PLAN 4.7): `CGVirtualDisplay`, a private CoreGraphics class
//! (the one display apps and virtual machines use). It exists as long as the object does.
//! Looked up at run time, so a macOS without it gives an error, not a crash at launch.

use std::ffi::CStr;

use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_core_graphics::{
    CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSArray, NSString};
use tracing::{info, warn};

use crate::Result;

/// Reported panel size: 108 ppi. With the Surface's real size (235 mm, 148 ppi) macOS takes it
/// for a dense panel and puts it in a scaled 1024x576 mode; up to at least 133 ppi it uses the
/// native mode (macOS 27.2). `capture.rs` checks the result.
const SIZE_MM: CGSize = CGSize {
    width: 320.0,
    height: 180.0,
};
/// What macOS recognises the monitor by, so it keeps its place between sessions. It remembers the
/// resolution too: change SERIAL along with SIZE_MM (1 was remembered as 1024x576).
const VENDOR: u32 = 0x616e; // "an"
const PRODUCT: u32 = 0x6e78; // "nx"
const SERIAL: u32 = 2;

const NO_PERMISSION: &str = "macOS does not allow annexd to record the screen: allow it (or the \
     terminal app it runs in) in System Settings > Privacy & Security > Screen & System Audio \
     Recording, then restart annexd";

/// Once, at start: connects to the window server (ScreenCaptureKit needs that in a process
/// that isn't an app) and asks for the screen recording permission if it is missing.
pub fn init() {
    CGMainDisplayID();
    if std::env::var_os("ANNEX_TEST_SOURCE").is_none() && !CGRequestScreenCaptureAccess() {
        warn!("{NO_PERMISSION}");
    }
}

pub struct VirtualOutput {
    /// The `CGDirectDisplayID`.
    pub node: u32,
    display: Option<Retained<AnyObject>>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: the display is only created, kept and released; its reference count is atomic and
// nothing ties CGVirtualDisplay to a thread (its callbacks go to the queue given to it).
unsafe impl Send for VirtualOutput {}
// SAFETY: a shared reference gives access to the display id only.
unsafe impl Sync for VirtualOutput {}

fn class(name: &CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name)
        .ok_or_else(|| format!("this macOS has no {} (private API)", name.to_string_lossy()).into())
}

impl VirtualOutput {
    /// Create the monitor. If it goes away by itself, the capture stream reports it, so
    /// `_on_closed` isn't needed here.
    pub fn create(
        width: u16,
        height: u16,
        _on_closed: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        if !CGPreflightScreenCaptureAccess() {
            return Err(NO_PERMISSION.into());
        }
        let (w, h) = (u32::from(width), u32::from(height));
        let descriptor = class(c"CGVirtualDisplayDescriptor")?;
        let mode = class(c"CGVirtualDisplayMode")?;
        let settings = class(c"CGVirtualDisplaySettings")?;
        let display = class(c"CGVirtualDisplay")?;
        let queue = DispatchQueue::new("annexd.display", None);
        // sRGB, so macOS doesn't convert colours for some other panel.
        let p = |x, y| CGPoint { x, y };

        // SAFETY: selectors and argument types as macOS 27.2 reports them in the Objective-C
        // runtime (method_getTypeEncoding); debug builds check them on every call.
        let (display, id) = unsafe {
            let d: Retained<AnyObject> = msg_send![descriptor, new];
            let _: () = msg_send![&d, setName: &*NSString::from_str("Surface RT")];
            let _: () = msg_send![&d, setMaxPixelsWide: w];
            let _: () = msg_send![&d, setMaxPixelsHigh: h];
            let _: () = msg_send![&d, setSizeInMillimeters: SIZE_MM];
            let _: () = msg_send![&d, setVendorID: VENDOR];
            let _: () = msg_send![&d, setProductID: PRODUCT];
            let _: () = msg_send![&d, setSerialNum: SERIAL];
            let _: () = msg_send![&d, setRedPrimary: p(0.640, 0.330)];
            let _: () = msg_send![&d, setGreenPrimary: p(0.300, 0.600)];
            let _: () = msg_send![&d, setBluePrimary: p(0.150, 0.060)];
            let _: () = msg_send![&d, setWhitePoint: p(0.3127, 0.3290)];
            let _: () = msg_send![&d, setDispatchQueue: &*queue];

            let alloc: Allocated<AnyObject> = msg_send![mode, alloc];
            let m: Option<Retained<AnyObject>> =
                msg_send![alloc, initWithWidth: w, height: h, refreshRate: 60.0f64];
            let m = m.ok_or("virtual display: mode refused")?;
            let s: Retained<AnyObject> = msg_send![settings, new];
            let _: () = msg_send![&s, setHiDPI: 0u32];
            let _: () = msg_send![&s, setModes: &*NSArray::from_retained_slice(&[m])];

            let alloc: Allocated<AnyObject> = msg_send![display, alloc];
            let v: Option<Retained<AnyObject>> = msg_send![alloc, initWithDescriptor: &*d];
            let v = v.ok_or("virtual display: macOS refused to create it")?;
            let ok: Bool = msg_send![&v, applySettings: &*s];
            if !ok.as_bool() {
                return Err(format!("virtual display: macOS refused {w}x{h} at 60 Hz").into());
            }
            let id: u32 = msg_send![&v, displayID];
            (v, id)
        };
        info!(id, "virtual display {w}x{h} created");
        Ok(Self {
            node: id,
            display: Some(display),
            _queue: queue,
        })
    }

    /// Releasing the object removes the monitor; macOS moves its windows back.
    pub fn close(mut self) {
        self.display = None;
    }
}
