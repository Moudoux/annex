//! Hears from macOS when the Mac goes to sleep and when it is back (PLAN 4.8), and holds the
//! sleep up until annexd has told the viewer. The same interface as the Linux module. If macOS
//! refuses the registration annexd works the same, only the Surface stays awake.

use std::ffi::{c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;

use dispatch2::DispatchQueue;
use objc2_io_kit::{
    IOAllowPowerChange, IONotificationPort, IONotificationPortRef, IORegisterForSystemPower,
    io_connect_t, io_object_t, io_service_t, kIOMessageCanSystemSleep,
    kIOMessageSystemHasPoweredOn, kIOMessageSystemWillSleep,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, warn};

/// What the Mac is doing.
pub enum Event {
    /// It sleeps as soon as the hold is released (or after macOS's limit, 30 s).
    Sleep(Hold),
    /// It is back, or didn't go to sleep after all.
    Wake,
}

/// Keeps the Mac from sleeping until it is dropped: macOS waits for our answer.
pub struct Hold {
    root: io_connect_t,
    id: isize,
}

impl Hold {
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let r = IOAllowPowerChange(self.root, self.id);
        if r != 0 {
            warn!("answering the Mac's sleep: error {r:#x}");
        }
    }
}

struct Context {
    events: UnboundedSender<Event>,
    /// The connection the answers go to; set before the first message can come.
    root: OnceLock<io_connect_t>,
}

/// Events until annexd exits.
pub fn spawn() -> UnboundedReceiver<Event> {
    let (events, rx) = unbounded_channel();
    // Registered for the daemon's life, so neither is ever freed.
    let context: &'static Context = Box::leak(Box::new(Context {
        events,
        root: OnceLock::new(),
    }));
    let mut port: IONotificationPortRef = ptr::null_mut();
    let mut notifier: io_object_t = 0;
    // SAFETY: the out pointers are valid for the call, `context` lives forever and `on_power`
    // has the callback's signature.
    let root = unsafe {
        IORegisterForSystemPower(
            ptr::from_ref(context).cast_mut().cast(),
            &mut port,
            Some(on_power),
            &mut notifier,
        )
    };
    if root == 0 {
        warn!("the Surface won't sleep with this Mac: macOS refused the power notifications");
        return rx;
    }
    let _ = context.root.set(root);
    let queue = DispatchQueue::new("annexd.power", None);
    // SAFETY: `port` was filled in by the successful registration; it keeps the queue.
    unsafe { IONotificationPort::set_dispatch_queue(port, Some(&queue)) };
    rx
}

unsafe extern "C-unwind" fn on_power(
    context: *mut c_void,
    _service: io_service_t,
    message: c_uint,
    argument: *mut c_void,
) {
    // SAFETY: the leaked `Context` given at registration.
    let context = unsafe { &*context.cast::<Context>() };
    let Some(&root) = context.root.get() else {
        return;
    };
    // The argument of the two messages that want an answer is the answer's id.
    let hold = || Hold {
        root,
        id: argument as isize,
    };
    #[allow(non_upper_case_globals)]
    let event = match message {
        // May the Mac sleep for being idle? Yes: without an answer it waits 30 s.
        kIOMessageCanSystemSleep => return hold().release(),
        kIOMessageSystemWillSleep => Event::Sleep(hold()),
        kIOMessageSystemHasPoweredOn => Event::Wake,
        _ => return,
    };
    debug!(sleep = matches!(event, Event::Sleep(_)), "power message");
    // Refused only when annexd exits: the hold is dropped, which lets the Mac sleep.
    let _ = context.events.send(event);
}
