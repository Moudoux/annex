//! The menu bar item (PLAN 4.7): its icon shows the state, its menu says it in words and has the
//! entries of the Plasma tray icon (disconnect, quit). The same interface as the Linux module,
//! plus [`run_app`]: AppKit wants the process's main thread, so the daemon runs on another.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSColor, NSCompositingOperation, NSImage, NSMenu, NSMenuItem,
    NSRectFillUsingOperation, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{
    NSActivityOptions, NSObject, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSSize, NSString,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::debug;

use crate::Result;
use crate::status::{Command, Mode, Status, Viewer};

/// How often the menu's numbers change while a device is connected.
const MEASURE_EVERY: Duration = Duration::from_secs(1);

/// Run `daemon` on its own thread and AppKit on this one, the main thread. The process exits
/// when `daemon` returns.
pub fn run_app(daemon: fn() -> Result<()>) -> Result<()> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    // No Dock icon, also when started outside the app bundle.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    // An app without windows gets App Nap, which slows its timers down. The Mac may still sleep.
    let _awake = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        &NSString::from_str("Serving the Surface"),
    );
    std::thread::Builder::new()
        .name("daemon".into())
        .spawn(move || crate::exit(daemon()))?;
    app.run();
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Icon {
    Waiting,
    Pairing,
    Connected,
    Paused,
}

/// What the item shows; made on the daemon's thread, shown on the main thread.
struct Look {
    icon: Icon,
    title: String,
    detail: String,
    toggle: (&'static str, Command),
}

impl Look {
    fn new(s: &Status) -> Self {
        Self {
            icon: if s.paused() {
                Icon::Paused
            } else if s.pairing() {
                Icon::Pairing
            } else if s.connected() {
                Icon::Connected
            } else {
                Icon::Waiting
            },
            title: s.title(),
            detail: s.detail(Instant::now()),
            toggle: s.toggle(),
        }
    }
}

/// Show the item until annexd exits.
pub fn spawn(
    mut mode: watch::Receiver<Mode>,
    mut viewer: watch::Receiver<Viewer>,
    commands: UnboundedSender<Command>,
) {
    tokio::spawn(async move {
        let mut state = Status::new(
            *mode.borrow_and_update(),
            viewer.borrow_and_update().clone(),
        );
        let look = Look::new(&state);
        on_main(move |mtm| {
            let ui = Ui::new(commands, mtm);
            ui.show(&look);
            UI.set(Some(ui));
        });
        let mut tick = tokio::time::interval(MEASURE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                r = mode.changed() => {
                    if r.is_err() {
                        return; // annexd exits
                    }
                    state.set_mode(*mode.borrow_and_update());
                }
                r = viewer.changed() => {
                    if r.is_err() {
                        return;
                    }
                    state.set_viewer(viewer.borrow_and_update().clone());
                }
                _ = tick.tick(), if state.connected() => state.measure(Instant::now()),
            }
            let look = Look::new(&state);
            on_main(move |_| {
                UI.with_borrow(|ui| {
                    if let Some(ui) = ui {
                        ui.show(&look);
                    }
                });
            });
        }
    });
}

/// Also runs while the menu is open.
fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        f(MainThreadMarker::new().expect("the main queue runs on the main thread"));
    });
}

thread_local! {
    /// On the main thread only.
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

struct Ivars {
    commands: UnboundedSender<Command>,
    /// What the toggle entry does, as last shown.
    toggle: Cell<Command>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Target has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AnnexdMenuTarget"]
    #[ivars = Ivars]
    struct Target;

    // SAFETY: the methods have the signature of menu actions.
    impl Target {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            self.send(self.ivars().toggle.get());
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.send(Command::Quit);
        }
    }

    // SAFETY: NSObjectProtocol has no requirements.
    unsafe impl NSObjectProtocol for Target {}

    // SAFETY: the method has the protocol's signature.
    unsafe impl NSApplicationDelegate for Target {
        /// Log out and shut down: the sessions say Bye first, then the daemon ends the process.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            self.send(Command::Quit);
            NSApplicationTerminateReply::TerminateLater
        }
    }
);

impl Target {
    fn new(commands: UnboundedSender<Command>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            commands,
            toggle: Cell::new(Command::Pause),
        });
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, command: Command) {
        debug!(?command, "menu bar");
        let _ = self.ivars().commands.send(command);
    }
}

struct Ui {
    item: Retained<NSStatusItem>,
    title: Retained<NSMenuItem>,
    detail: Retained<NSMenuItem>,
    toggle: Retained<NSMenuItem>,
    /// Menu items and the application don't keep their target.
    target: Retained<Target>,
    icon: Cell<Option<Icon>>,
    mtm: MainThreadMarker,
}

impl Ui {
    fn new(commands: UnboundedSender<Command>, mtm: MainThreadMarker) -> Self {
        let target = Target::new(commands, mtm);
        NSApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*target)));
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let entry = |action: Option<Sel>| {
            let i = NSMenuItem::new(mtm);
            i.setEnabled(action.is_some());
            if action.is_some() {
                // SAFETY: Target implements both actions and lives as long as the menu.
                unsafe {
                    i.setTarget(Some(&target));
                    i.setAction(action);
                }
            }
            menu.addItem(&i);
            i
        };
        let title = entry(None);
        let detail = entry(None);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let toggle = entry(Some(sel!(toggle:)));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        entry(Some(sel!(quit:))).setTitle(&NSString::from_str("Quit"));
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&menu));
        Self {
            item,
            title,
            detail,
            toggle,
            target,
            icon: Cell::new(None),
            mtm,
        }
    }

    fn show(&self, look: &Look) {
        let title = NSString::from_str(&look.title);
        self.title.setTitle(&title);
        self.detail.setTitle(&NSString::from_str(&look.detail));
        self.toggle.setTitle(&NSString::from_str(look.toggle.0));
        self.target.ivars().toggle.set(look.toggle.1);
        let Some(button) = self.item.button(self.mtm) else {
            return;
        };
        if self.icon.replace(Some(look.icon)) != Some(look.icon) {
            button.setImage(Some(&image(look.icon)));
        }
        button.setToolTip(Some(&title));
        button.setAccessibilityLabel(Some(&NSString::from_str(&format!("annex: {}", look.title))));
    }
}

type Rect = (f64, f64, f64, f64);

/// The PC's monitor and its stand, as in `dist/icons/.../annex-*-symbolic.svg` (22x22, y down).
const MONITOR: [Rect; 5] = [
    (3., 4., 14., 1.),
    (3., 5., 1., 9.),
    (16., 5., 1., 4.),
    (3., 14., 6., 1.),
    (6., 17., 3., 1.),
];
const SURFACE: [Rect; 1] = [(11., 11., 9., 7.)];
const SURFACE_OUTLINE: [Rect; 4] = [
    (11., 11., 9., 1.),
    (11., 17., 9., 1.),
    (11., 12., 1., 5.),
    (19., 12., 1., 5.),
];
const PAUSE: [Rect; 2] = [(12., 11., 2., 7.), (16., 11., 2., 7.)];

/// A template image, which macOS colours for the menu bar; a pairing question is orange.
fn image(icon: Icon) -> Retained<NSImage> {
    const DIM: f64 = 0.6;
    let (monitor, rest, rest_alpha): (f64, &'static [Rect], f64) = match icon {
        Icon::Waiting => (DIM, &SURFACE_OUTLINE, DIM),
        Icon::Pairing | Icon::Connected => (1.0, &SURFACE, 1.0),
        Icon::Paused => (DIM, &PAUSE, 1.0),
    };
    let draw = RcBlock::new(move |_: NSRect| -> Bool {
        let text = NSColor::labelColor();
        fill(&MONITOR, &text.colorWithAlphaComponent(monitor));
        if icon == Icon::Pairing {
            fill(rest, &NSColor::systemOrangeColor());
        } else {
            fill(rest, &text.colorWithAlphaComponent(rest_alpha));
        }
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(22., 22.), true, &draw);
    image.setTemplate(icon != Icon::Pairing);
    image
}

fn fill(rects: &[Rect], color: &NSColor) {
    color.set();
    for &(x, y, w, h) in rects {
        let r = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        NSRectFillUsingOperation(r, NSCompositingOperation::SourceOver);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_has_its_icon() {
        let icon = |m, v| Look::new(&Status::new(m, v)).icon;
        let pairing = Viewer::Pairing {
            device: "rt".into(),
            code: 7,
        };
        let connected = Viewer::Connected {
            device: "rt".into(),
            since: Instant::now(),
            live: Default::default(),
        };
        assert_eq!(icon(Mode::On, Viewer::None), Icon::Waiting);
        assert_eq!(icon(Mode::On, pairing), Icon::Pairing);
        assert_eq!(icon(Mode::On, connected.clone()), Icon::Connected);
        assert_eq!(icon(Mode::Paused, connected), Icon::Paused);
    }
}
