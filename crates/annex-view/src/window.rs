//! The Wayland window (smithay-client-toolkit, SHM). Pacing follows the rule found with
//! rtshell (next-session.md): keep only the newest decoded picture (mailbox) and commit it
//! when the frame callback arrives; never drop the newest because a callback is pending,
//! and never make decoding wait for callbacks.
//!
//! The left mouse button acts as one finger: press, drag and release are sent as touch
//! contact 0, normalised to the 1366x768 surface (PLAN 4.3).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_proto::control::{Contact, Phase};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop::ping::{Ping, make_ping};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use tracing::info;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

use crate::Result;
use crate::clock::now_us;

/// A decoded picture, BGRx with rows of exactly `width * 4` bytes.
#[derive(Default)]
pub struct Picture {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Capture time converted to this machine's CLOCK_MONOTONIC.
    pub capture_local_us: u64,
}

type Mailbox = Arc<Mutex<Option<Picture>>>;

/// Receives touch frames made from the mouse.
pub type TouchFn = Box<dyn FnMut(Vec<Contact>)>;

/// Linux input code of the left mouse button.
const BTN_LEFT: u32 = 0x110;

/// Hands pictures to the window from another thread.
pub struct Sink {
    mailbox: Mailbox,
    ping: Ping,
}

impl Sink {
    /// Replace any picture not shown yet (it is counted as replaced) and wake the window.
    pub fn push(&self, p: Picture) {
        *self.mailbox.lock().unwrap() = Some(p);
        self.ping.ping();
    }
}

pub struct Display {
    event_loop: EventLoop<'static, App>,
    app: App,
    ping: Ping,
}

struct App {
    registry: RegistryState,
    seat: SeatState,
    pointer: Option<wl_pointer::WlPointer>,
    /// The left button is down: the finger touches.
    touching: bool,
    on_touch: TouchFn,
    output: OutputState,
    shm: Shm,
    pool: SlotPool,
    buffer: Option<Buffer>,
    window: Window,
    mailbox: Mailbox,
    configured: bool,
    frame_pending: bool,
    exit: bool,
    shown: u64,
    commit_latency_us: Vec<u32>,
    qh: QueueHandle<App>,
}

impl Display {
    pub fn new(on_touch: TouchFn) -> Result<Self> {
        let conn = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init(&conn)?;
        let qh = queue.handle();
        let event_loop: EventLoop<App> = EventLoop::try_new()?;
        WaylandSource::new(conn.clone(), queue)
            .insert(event_loop.handle())
            .map_err(|e| format!("wayland source: {e}"))?;

        let compositor = CompositorState::bind(&globals, &qh)?;
        let xdg = XdgShell::bind(&globals, &qh)?;
        let shm = Shm::bind(&globals, &qh)?;
        let surface = compositor.create_surface(&qh);
        let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
        window.set_title("annex-view");
        window.set_app_id("annex-view");
        let (w, h) = (
            u32::from(annex_proto::WIDTH),
            u32::from(annex_proto::HEIGHT),
        );
        window.set_min_size(Some((w, h)));
        window.set_max_size(Some((w, h)));
        window.commit();
        let pool = SlotPool::new((w * h * 4 * 2) as usize, &shm)?;

        let mailbox: Mailbox = Arc::default();
        let (ping, ping_source) = make_ping()?;
        event_loop
            .handle()
            .insert_source(ping_source, |(), (), app: &mut App| app.new_picture())
            .map_err(|e| format!("ping source: {e}"))?;

        let app = App {
            registry: RegistryState::new(&globals),
            seat: SeatState::new(&globals, &qh),
            pointer: None,
            touching: false,
            on_touch,
            output: OutputState::new(&globals, &qh),
            shm,
            pool,
            buffer: None,
            window,
            mailbox,
            configured: false,
            frame_pending: false,
            exit: false,
            shown: 0,
            commit_latency_us: Vec::new(),
            qh,
        };
        Ok(Self {
            event_loop,
            app,
            ping,
        })
    }

    pub fn sink(&self) -> Sink {
        Sink {
            mailbox: self.app.mailbox.clone(),
            ping: self.ping.clone(),
        }
    }

    pub fn run(mut self, stop: &AtomicBool, deadline: Option<Instant>) -> Result<()> {
        let mut since = Instant::now();
        while !self.app.exit
            && !stop.load(Ordering::Acquire)
            && deadline.is_none_or(|d| Instant::now() < d)
        {
            self.event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut self.app)?;
            if since.elapsed() >= Duration::from_secs(5) {
                let secs = since.elapsed().as_secs_f64();
                let v = &mut self.app.commit_latency_us;
                v.sort_unstable();
                let p = |q: usize| v.get((v.len().max(1) - 1) * q / 100).copied().unwrap_or(0);
                info!(
                    "window: {:.1} fps shown; capture->commit p50 {} p99 {} us",
                    self.app.shown as f64 / secs,
                    p(50),
                    p(99)
                );
                v.clear();
                self.app.shown = 0;
                since = Instant::now();
            }
        }
        Ok(())
    }
}

impl App {
    fn new_picture(&mut self) {
        if self.configured && !self.frame_pending {
            self.draw();
        }
    }

    fn draw(&mut self) {
        let Some(pic) = self.mailbox.lock().unwrap().take() else {
            return;
        };
        let (w, h) = (pic.width as i32, pic.height as i32);
        let stride = w * 4;
        let fits = self
            .buffer
            .as_ref()
            .is_some_and(|b| b.height() == h && b.stride() == stride);
        if !fits {
            self.buffer = None;
        }
        let buffer = match self.buffer.take() {
            Some(b) if self.pool.canvas(&b).is_some() => b,
            // Busy (the compositor still reads it) or none yet: a new one.
            _ => match self
                .pool
                .create_buffer(w, h, stride, wl_shm::Format::Xrgb8888)
            {
                Ok((b, _)) => b,
                Err(e) => {
                    tracing::warn!("shm buffer: {e}");
                    return;
                }
            },
        };
        if let Some(canvas) = self.pool.canvas(&buffer) {
            canvas[..pic.data.len()].copy_from_slice(&pic.data);
        }
        let surface = self.window.wl_surface();
        surface.damage_buffer(0, 0, w, h);
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        if buffer.attach_to(surface).is_err() {
            return;
        }
        self.window.commit();
        self.frame_pending = true;
        self.shown += 1;
        self.commit_latency_us
            .push(now_us().saturating_sub(pic.capture_local_us) as u32);
        self.buffer = Some(buffer);
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        self.draw();
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        _: WindowConfigure,
        _: u32,
    ) {
        if !self.configured {
            self.configured = true;
            // Show something at once: black until the first picture.
            let (w, h) = (
                u32::from(annex_proto::WIDTH),
                u32::from(annex_proto::HEIGHT),
            );
            let mut mb = self.mailbox.lock().unwrap();
            if mb.is_none() {
                *mb = Some(Picture {
                    data: vec![0; (w * h * 4) as usize],
                    width: w,
                    height: h,
                    capture_local_us: now_us(),
                });
            }
            drop(mb);
            self.draw();
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat.get_pointer(qh, &seat) {
                Ok(p) => self.pointer = Some(p),
                Err(e) => tracing::warn!("pointer: {e}"),
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some(p) = self.pointer.take()
        {
            p.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl App {
    fn touch(&mut self, phase: Phase, (x, y): (f64, f64)) {
        tracing::debug!(?phase, x, y, "mouse as touch");
        (self.on_touch)(vec![Contact {
            id: 0,
            phase,
            x: Contact::normalise(x, f64::from(annex_proto::WIDTH)),
            y: Contact::normalise(y, f64::from(annex_proto::HEIGHT)),
        }]);
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for e in events {
            tracing::trace!(kind = ?e.kind, pos = ?e.position, "pointer");
            if &e.surface != self.window.wl_surface() {
                continue;
            }
            match e.kind {
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    self.touching = true;
                    self.touch(Phase::Down, e.position);
                }
                PointerEventKind::Motion { .. } if self.touching => {
                    self.touch(Phase::Motion, e.position);
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT && self.touching => {
                    self.touching = false;
                    self.touch(Phase::Up, e.position);
                }
                PointerEventKind::Leave { .. } if self.touching => {
                    // The button may come up outside the window: lift the finger here.
                    self.touching = false;
                    self.touch(Phase::Up, e.position);
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
