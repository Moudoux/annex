//! The fullscreen window under rtshell (M3 step 2, PLAN 4.4): the decoder's capture buffers
//! go to the compositor as YU12 dmabufs, which rtshell can only show on the video plane
//! (its `video elements=N on_plane=M` log line). No pixel is touched on the CPU.
//!
//! - linux-dmabuf v4: the default feedback must offer YU12 LINEAR in a scanout tranche, or
//!   annex exits with a message (an rtshell without annex support).
//! - One `wl_buffer` per capture buffer, created once: 3 planes, pitch 1376/688/688, size
//!   1366x768 (the stride covers the 1376 coded width, so no viewport is needed).
//! - A buffer goes back to the decoder ([`Shared::release`]) only after `wl_buffer.release`,
//!   or when a frame is dropped before it was committed.
//! - Presentation (decided 2026-12-12, next-session "Display events"): [`crate::elastic`], a
//!   FIFO taken one frame per frame callback (at once if no callback is pending) with a rule to
//!   come back down a vblank. Committing on the callback follows rtshell's own render cadence,
//!   so its animations, Home and stalls can't knock it out of step. `--mailbox` (the default
//!   from 2026-12-11 to 2026-12-12): a new frame replaces any frame not committed yet; with
//!   rtshell's pipeline (a commit on a pending flip waits for the next render) commit->shown is
//!   two vblanks; with wide arrival jitter it gives skip+repeat pairs at its edge.
//!   Debug: `--fifo` ([`crate::fifo`]) / `--scheduler` ([`crate::pacing`]): a
//!   policy picks the frame for each vblank and a timer commits it (one vblank less latency
//!   when it works, but it guesses rtshell's state: under Control Center it got stuck a
//!   vblank late). Every frame's fate (shown at which vblank, replaced/dropped, discarded)
//!   goes into the statistics and, with `--trace FILE`, one CSV line per frame (`annex
//!   --replay` input).
//! - Status screens (M3 step 4, [`crate::status`]): while there's no video, the connection
//!   thread sends `ToDisplay::Status` and the window shows that screen in an XRGB8888 SHM
//!   buffer (drawn once per screen, two buffers at most; rtshell composites it). `Video(n)`
//!   then lets frames of session `n` through; the first one committed replaces the screen
//!   (the video is back in direct scanout) and the SHM pool is freed once it is presented.
//!   Frames of any other session are dropped. A tap on a screen that offers it sets
//!   [`Shared::retry`]. Touch goes to the PC only while video is shown.
//! - Idle inhibit while video or a screen someone is looking at (pairing, connected) shows;
//!   searching lets the screen blank. `wp_presentation` feedback for every commit; the first
//!   screen and frame after launch, and the first frame after a lost stream, are logged with
//!   their times.
//! - Touch (M3 step 3): `wl_touch` -> [`crate::touch::Touches`] -> `Message::Touch` on the
//!   control channel. sctk hands over a whole `wl_touch.frame` inside one dispatch but has no
//!   frame callback, so the frame is sent from a calloop idle callback queued by its first
//!   event (right after the dispatch). Touches before the session exists are dropped.
//! - Touch circles ([`crate::circles`]): taps and touch starts only, pinned at the down point
//!   (the rule is [`circles::Tracker`], fed by the wl_touch handlers). One small ARGB SHM
//!   subsurface per circle (sync mode, empty input region), reused; all images drawn once into
//!   one pool. They are brought in line with the tracker in the same idle callback. A
//!   subsurface's state (sync mode) and position only apply on a parent commit: a change gets a
//!   bare parent commit at once (no buffer: the video stays; it carries the current frame for
//!   the accounting). With circles only for taps, bare commits cost the video no more than
//!   folding them into the next video commit and show the circle a vblank sooner (next-session
//!   "Circles for taps only"; when circles followed a drag, folding measured 88 vs 14 replaced
//!   frames per 60 s in one run). A 16 ms timer steps the fade while one runs. Debug:
//!   `--no-circles` turns them off; `ANNEX_CIRCLE_COMMIT=fold` makes changes ride on the next
//!   video commit (a bare commit after 20 ms, or at once with no video for 40 ms).

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use annex_proto::control::Message;
use smithay_client_toolkit::compositor::{
    CompositorHandler, CompositorState, FrameCallbackData, Region,
};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::dmabuf::{DmabufFeedback, DmabufHandler, DmabufState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::presentation_time::{
    PresentTime, PresentationTimeHandler, PresentationTimeState,
};
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::backend::ObjectId;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_buffer, wl_output, wl_seat, wl_shm, wl_subsurface, wl_surface, wl_touch,
};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle, WEnum};
use smithay_client_toolkit::reexports::protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1,
};
use smithay_client_toolkit::reexports::protocols::wp::presentation_time::client::wp_presentation_feedback;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shell::xdg::{XdgShell, XdgSurface};
use smithay_client_toolkit::shm::raw::RawPool;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::subcompositor::SubcompositorState;
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use tracing::{debug, info, warn};

use crate::circles;
use crate::clock::now_us;
use crate::decode::Layout;
use crate::decode::worker::DisplayTx;
use crate::elastic::{self, Elastic};
use crate::pacing::{FrameIn, Present};
use crate::status::Screen;
use crate::status::font::Canvas;
use crate::touch::Touches;
use crate::{Result, Shared};

/// The video buffers' visible size, always (PLAN 4.6).
const VIDEO_SIZE: (i32, i32) = (1366, 768);
/// DRM_FORMAT_YUV420: three planes Y, U, V (tegra_vde's YM12).
const YU12: u32 = u32::from_le_bytes(*b"YU12");
const MOD_LINEAR: u64 = 0;
/// Commits without presentation feedback beyond which no more are made (rtshell stalled).
const MAX_UNANSWERED: usize = 3;
const VBLANK_US: u64 = 16_667;
/// `ANNEX_CIRCLE_COMMIT=fold`: circle changes wait for the next video commit if the last one
/// is this recent (us).
const VIDEO_RECENT_US: u64 = 40_000;
/// ...but at most this long (the video may have stopped).
const CIRCLE_WAIT: Duration = Duration::from_millis(20);
/// The PC's frame period (KWin's virtual output: 60.000 Hz).
const SOURCE_PERIOD_US: f64 = 1_000_000.0 / 60.0;

/// What the decode thread sends.
pub enum ToDisplay {
    /// The capture buffers, once, before the first frame: per buffer the Y, U, V dmabufs.
    Buffers {
        layout: Layout,
        planes: Vec<[OwnedFd; 3]>,
    },
    /// A decoded picture in capture buffer `buffer`, held for the display.
    Frame(Frame),
    /// Show this status screen (no video until `Video`).
    Status(Screen),
    /// Frames of this session may be shown.
    Video(u64),
}

/// A decoded picture and its timeline (local CLOCK_MONOTONIC, us).
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    /// The session it belongs to.
    pub session: u64,
    pub buffer: usize,
    pub frame: u32,
    /// Capture time on the PC's clock.
    pub capture_pc_us: u64,
    /// The same on ours (needs the clock offset; `None` before the first pong).
    pub capture_us: Option<u64>,
    pub ready_us: u64,
    pub decoded_us: u64,
}

impl Frame {
    /// Order across sessions: frame numbers start again in each session.
    fn key(&self) -> (u64, u32) {
        (self.session, self.frame)
    }
}

/// Display statistics per period; the main thread takes them for its report.
#[derive(Debug, Default)]
pub struct DisplayStats {
    pub received: u64,
    pub shown: u64,
    /// Skips: dropped by the policy before a commit, or committed and discarded.
    pub replaced: u64,
    pub discarded: u64,
    /// Vblanks a frame stayed on screen beyond its share of the source timeline, while the
    /// source was moving (frames <= 3 source periods apart; idle gaps aren't counted).
    pub repeats: u64,
    /// PC capture -> presented (vblank timestamp), us.
    pub shown_us: Vec<u32>,
    /// Commit -> presented, us.
    pub commit_shown_us: Vec<u32>,
    /// Refresh period from the presentation feedback, ns (last seen).
    pub refresh_ns: u32,
    /// Commits shown at a later vblank than the one aimed at (rtshell had a flip pending).
    pub slipped: u64,
    /// Commits whose feedback never came (hidden window), given up after 1 s.
    pub lost_feedback: u64,
    /// Ticks without a commit because rtshell hadn't answered the last ones.
    pub held_back: u64,
    /// The policy's own report line.
    pub policy: String,
    /// Touch frames sent to annexd.
    pub touch_frames: u64,
    /// First touch event of a dispatch -> the circle change it caused presented, us.
    pub circle_shown_us: Vec<u32>,
    /// That circle commit -> presented, us.
    pub circle_commit_us: Vec<u32>,
}

pub struct Display {
    event_loop: EventLoop<'static, App>,
    app: App,
}

/// One touch circle's subsurface (kept and reused after its fade).
struct Slot {
    sub: wl_subsurface::WlSubsurface,
    surface: wl_surface::WlSurface,
    /// The circle it shows ([`circles::Circle::key`]; `None`: free).
    key: Option<u64>,
    /// Position set (buffer top-left, surface px).
    at: Option<(i32, i32)>,
    /// Image attached (`None`: unmapped).
    shown: Option<usize>,
}

/// The touch circles' Wayland objects.
struct CircleLayer {
    sub: SubcompositorState,
    /// Holds the images' memory for the buffers' lifetime.
    _pool: RawPool,
    images: Vec<wl_buffer::WlBuffer>,
    /// Empty: circles take no input.
    no_input: Region,
    slots: Vec<Slot>,
    fade_timer: bool,
    /// The rule: which circles show (fed by the wl_touch handlers).
    tracker: circles::Tracker,
}

/// The status screens' SHM buffers (full window size, XRGB8888).
struct StatusLayer {
    pool: SlotPool,
    /// At most two: one may still be on screen while the next is drawn.
    buffers: Vec<Buffer>,
}

/// User data for objects whose events (if any) we ignore.
struct Noop;

impl<I: Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

#[derive(Clone, Copy)]
struct Committed {
    frame: Frame,
    committed_us: u64,
    /// The vblank aimed at (scheduler).
    planned: Option<i64>,
}

struct App {
    registry: RegistryState,
    output: OutputState,
    dmabuf: DmabufState,
    presentation: PresentationTimeState,
    shm: Shm,
    circles: Option<CircleLayer>,
    seat: SeatState,
    touch: Option<wl_touch::WlTouch>,
    touches: Touches,
    /// The finger down on a PC of the Choose screen (chosen when it lifts there).
    pressed: Option<(i32, annex_keys::PublicKey)>,
    /// A touch flush is queued as an idle callback.
    touch_flush: bool,
    /// When the first touch event of the queued flush was handled.
    touch_event_us: Option<u64>,
    /// Circle commits waiting for presentation feedback: (touch event, commit) times.
    circle_flight: HashMap<ObjectId, (u64, u64)>,
    /// Circle changes waiting for the next parent commit: since when, the first touch event
    /// behind them, and whether the fallback timer is armed.
    circles_dirty_since: Option<u64>,
    circle_event_us: Option<u64>,
    circle_timer: bool,
    /// `ANNEX_CIRCLE_COMMIT=fold` (debug): circle changes wait for the next video commit.
    circle_fold: bool,
    window: Window,
    inhibit: Option<ZwpIdleInhibitManagerV1>,
    inhibitor: Option<ZwpIdleInhibitorV1>,
    /// The status screen wanted (`None`: video).
    screen: Option<Screen>,
    /// The screen's pixels; freed once video is presented.
    status: Option<StatusLayer>,
    /// The session whose frames may be shown.
    accept: Option<u64>,
    /// The first status commit, waiting for its frame callback (commit time, us). rtshell
    /// sends no presentation feedback for a new window's static content (it takes feedback
    /// only in a later render), so its render (the callback) stands in for "shown".
    first_screen_commit: Option<u64>,
    /// Launch and reconnect timing (logged once each).
    first_screen_logged: bool,
    first_frame_logged: bool,
    /// When video gave way to a status screen (the stream was lost), us, and the session
    /// lost: a frame of it still presented after that isn't the video coming back.
    lost_at: Option<(u64, u64)>,
    /// The default dmabuf feedback's verdict, once received.
    feedback: Option<Result<(), String>>,
    configured: bool,
    size: (i32, i32),
    /// The window geometry last set ([`App::set_geometry`]).
    geometry: (i32, i32),
    buffers: Vec<wl_buffer::WlBuffer>,
    /// The dmabufs behind `buffers`, kept for their lifetime.
    _planes: Vec<[OwnedFd; 3]>,
    /// A timer-driven policy (debug); `None`: frames are committed on frame callbacks, from
    /// `elastic` (default) or else `mailbox` (`--mailbox`).
    policy: Option<Box<dyn Present>>,
    elastic: Option<Elastic<Frame>>,
    mailbox: Option<Frame>,
    frame_pending: bool,
    /// Frames the scheduler holds, by capture buffer.
    waiting: HashMap<u64, Frame>,
    /// The armed wake-up (time, generation); timers of older generations fire into nothing
    /// (removing a timer that has already fired makes calloop warn).
    timer: Option<(u64, u64)>,
    timer_gen: u64,
    handle: LoopHandle<'static, App>,
    /// Commits waiting for their presentation feedback.
    in_flight: HashMap<ObjectId, Committed>,
    /// Feedback of bare commits (circles) carrying the video frame current then: such a
    /// commit is a new content update, so rtshell reports an earlier video commit not yet
    /// presented as discarded although its buffer is still the one shown. A frame counts as
    /// shown at the first presentation of any commit carrying it, and as a skip only when its
    /// last carrier is discarded unshown.
    carried: HashMap<ObjectId, Committed>,
    /// The video frame on the surface now (attached by the last video commit).
    current: Option<Committed>,
    /// The newest frame counted as shown.
    shown_frame: Option<(u64, u32)>,
    /// (vblank sequence, PC capture time) of the last frame shown.
    last_shown: Option<(u64, u64)>,
    stats: DisplayStats,
    trace: Option<BufWriter<File>>,
    shared: Arc<Shared>,
    closed: bool,
    qh: QueueHandle<App>,
}

impl Display {
    /// Connect to rtshell, check that it can show YU12 on a plane, and open the fullscreen
    /// window. Returns the sender for the decode thread.
    pub fn new(
        shared: Arc<Shared>,
        trace: Option<&Path>,
        policy: Option<Box<dyn Present>>,
        mailbox: bool,
        circles: bool,
    ) -> Result<(Self, DisplayTx)> {
        let conn = Connection::connect_to_env()
            .map_err(|e| format!("Wayland: {e} (is rtshell running? WAYLAND_DISPLAY?)"))?;
        let (globals, queue) = registry_queue_init(&conn)?;
        let qh = queue.handle();
        let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
        WaylandSource::new(conn.clone(), queue)
            .insert(event_loop.handle())
            .map_err(|e| format!("wayland source: {e}"))?;

        let compositor = CompositorState::bind(&globals, &qh)?;
        let xdg = XdgShell::bind(&globals, &qh)?;
        let dmabuf = DmabufState::new(&globals, &qh);
        match dmabuf.version() {
            Some(v) if v >= 4 => {}
            v => {
                return Err(
                    format!("the compositor offers linux-dmabuf {v:?}; annex needs v4").into(),
                );
            }
        }
        dmabuf.get_default_feedback(&qh)?;
        let presentation = PresentationTimeState::bind(&globals, &qh);
        let shm = Shm::bind(&globals, &qh)?;

        let surface = compositor.create_surface(&qh);
        let window = xdg.create_window(surface, WindowDecorations::None, &qh);
        window.set_title("annex");
        window.set_app_id("annex");
        window.set_fullscreen(None);
        window.commit();
        let circles = if circles {
            Some(CircleLayer::new(&compositor, &globals, &shm, &qh)?)
        } else {
            None
        };
        let inhibit = match globals.bind::<ZwpIdleInhibitManagerV1, _, _>(&qh, 1..=1, Noop) {
            Ok(m) => Some(m),
            Err(e) => {
                warn!("no idle inhibit ({e}): the screen may blank");
                None
            }
        };

        let (tx, rx): (DisplayTx, Channel<ToDisplay>) = channel::channel();
        event_loop
            .handle()
            .insert_source(rx, |ev, (), app: &mut App| match ev {
                channel::Event::Msg(m) => app.message(m),
                channel::Event::Closed => app.closed = true,
            })
            .map_err(|e| format!("channel source: {e}"))?;

        let trace = trace
            .map(|p| -> Result<_> {
                let mut w = BufWriter::new(File::create(p)?);
                writeln!(
                    w,
                    "frame,buffer,capture_pc_us,capture_us,ready_us,decoded_us,committed_us,presented_us,seq,planned,outcome"
                )?;
                Ok(w)
            })
            .transpose()?;

        let mut app = App {
            registry: RegistryState::new(&globals),
            output: OutputState::new(&globals, &qh),
            dmabuf,
            presentation,
            shm,
            circles,
            seat: SeatState::new(&globals, &qh),
            touch: None,
            touches: Touches::default(),
            pressed: None,
            touch_flush: false,
            touch_event_us: None,
            circle_flight: HashMap::new(),
            circles_dirty_since: None,
            circle_event_us: None,
            circle_timer: false,
            circle_fold: std::env::var("ANNEX_CIRCLE_COMMIT").is_ok_and(|v| v == "fold"),
            window,
            inhibit,
            inhibitor: None,
            screen: None,
            status: None,
            accept: None,
            first_screen_commit: None,
            first_screen_logged: false,
            first_frame_logged: false,
            lost_at: None,
            feedback: None,
            configured: false,
            size: (0, 0),
            geometry: (0, 0),
            buffers: Vec::new(),
            _planes: Vec::new(),
            elastic: (policy.is_none() && !mailbox)
                .then(|| Elastic::new(elastic::Config::from_env())),
            policy,
            mailbox: None,
            frame_pending: false,
            waiting: HashMap::new(),
            timer: None,
            timer_gen: 0,
            handle: event_loop.handle(),
            in_flight: HashMap::new(),
            carried: HashMap::new(),
            current: None,
            shown_frame: None,
            last_shown: None,
            stats: DisplayStats::default(),
            trace,
            shared,
            closed: false,
            qh,
        };
        let until = Instant::now() + Duration::from_secs(3);
        while app.feedback.is_none() && Instant::now() < until {
            event_loop.dispatch(Some(Duration::from_millis(100)), &mut app)?;
        }
        match app.feedback.take() {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(e.into()),
            None => return Err("no dmabuf feedback from the compositor within 3 s".into()),
        }
        app.feedback = Some(Ok(()));
        Ok((Self { event_loop, app }, tx))
    }

    /// Run until `stop`, the deadline, or the window closes; `report` gets the statistics
    /// every `every`.
    pub fn run(
        mut self,
        deadline: Option<Instant>,
        every: Duration,
        mut report: impl FnMut(DisplayStats),
    ) -> Result<()> {
        let shared = self.app.shared.clone();
        let mut next = Instant::now() + every;
        while !self.app.closed
            && !shared.stop.load(Ordering::Acquire)
            && deadline.is_none_or(|d| Instant::now() < d)
        {
            // Status screens are static: wake less often (the stop flag is all there is to see).
            let wait = if self.app.screen.is_some() { 250 } else { 50 };
            self.event_loop
                .dispatch(Some(Duration::from_millis(wait)), &mut self.app)?;
            if Instant::now() >= next {
                next += every;
                self.app.expire_feedback();
                if let Some(p) = self.app.policy.as_mut() {
                    self.app.stats.policy = p.report();
                } else if let Some(e) = self.app.elastic.as_mut() {
                    self.app.stats.policy = e.report();
                }
                let refresh_ns = self.app.stats.refresh_ns;
                let s = std::mem::replace(
                    &mut self.app.stats,
                    DisplayStats {
                        refresh_ns,
                        ..Default::default()
                    },
                );
                report(s);
            }
        }
        if let Some(t) = self.app.trace.as_mut() {
            t.flush()?;
        }
        Ok(())
    }
}

impl App {
    /// A skipped frame, for the session summary.
    fn summary_skip(&self, f: &Frame) {
        self.shared
            .summary
            .lock()
            .unwrap()
            .skipped(f.session, now_us());
    }

    /// A frame that won't be shown: counted as a skip, its buffer back to the decoder.
    fn skip(&mut self, f: &Frame, outcome: &str) {
        self.stats.replaced += 1;
        self.summary_skip(f);
        self.shared.release(f.buffer);
        self.trace(f, None, None, None, outcome);
    }

    fn message(&mut self, m: ToDisplay) {
        match m {
            ToDisplay::Buffers { layout, planes } => self.create_buffers(layout, planes),
            ToDisplay::Status(screen) => self.show_status(screen),
            ToDisplay::Video(session) => {
                self.accept = Some(session);
                if let Some(e) = self.elastic.as_mut() {
                    e.restart();
                }
            }
            ToDisplay::Frame(f) if self.accept != Some(f.session) => {
                // Another session's (or one ended): never shown.
                self.shared.release(f.buffer);
            }
            ToDisplay::Frame(f) => {
                self.stats.received += 1;
                if let Some(p) = self.policy.as_mut() {
                    p.frame(FrameIn {
                        id: f.buffer as u64,
                        capture_pc_us: f.capture_pc_us,
                        decoded_us: now_us(),
                    });
                    self.waiting.insert(f.buffer as u64, f);
                    self.schedule();
                    return;
                }
                if let Some(e) = self.elastic.as_mut() {
                    if let Some(old) = e.push(f, f.decoded_us, f.capture_pc_us) {
                        self.skip(&old, "dropped");
                    }
                } else if let Some(old) = self.mailbox.replace(f) {
                    self.skip(&old, "replaced");
                }
                if !self.frame_pending {
                    self.commit_next();
                }
            }
        }
    }

    fn create_buffers(&mut self, layout: Layout, planes: Vec<[OwnedFd; 3]>) {
        let (w, h) = (layout.visible.0 as i32, layout.visible.1 as i32);
        for p in &planes {
            let params = match self.dmabuf.create_params(&self.qh) {
                Ok(p) => p,
                Err(e) => {
                    warn!("dmabuf params: {e}");
                    self.closed = true;
                    return;
                }
            };
            for (i, fd) in p.iter().enumerate() {
                params.add(fd.as_fd(), i as u32, 0, layout.pitches[i], MOD_LINEAR);
            }
            let (buffer, _) = params.create_immed(
                w,
                h,
                YU12,
                zwp_linux_buffer_params_v1::Flags::empty(),
                &self.qh,
            );
            self.buffers.push(buffer);
        }
        info!(
            "display: {} YU12 buffers {w}x{h}, pitches {:?}",
            self.buffers.len(),
            layout.pitches
        );
        self._planes = planes;
    }

    /// Arm the timer for the scheduler's next wake-up. A later wake-up than the armed one
    /// waits for it (the tick re-schedules).
    fn schedule(&mut self) {
        let now = now_us();
        let Some(at) = self.policy.as_ref().and_then(|p| p.next_wake(now)) else {
            return;
        };
        self.arm(at, now);
    }

    fn arm(&mut self, at: u64, now: u64) {
        if self.timer.is_some_and(|(t, _)| t <= at) {
            return;
        }
        self.timer_gen += 1;
        let generation = self.timer_gen;
        let deadline = Instant::now() + Duration::from_micros(at.saturating_sub(now));
        let r = self.handle.insert_source(
            Timer::from_deadline(deadline),
            move |_, _, app: &mut App| {
                if app.timer.is_some_and(|(_, g)| g == generation) {
                    app.timer = None;
                    app.on_timer();
                }
                TimeoutAction::Drop
            },
        );
        match r {
            Ok(_) => self.timer = Some((at, generation)),
            Err(e) => warn!("timer: {e}"),
        }
    }

    fn on_timer(&mut self) {
        if !self.configured || self.buffers.is_empty() {
            // Not ready to show: retry in a vblank.
            let now = now_us();
            self.arm(now + 16_000, now);
            return;
        }
        // rtshell stalls now and then (1-3 s, it then takes no commits and releases nothing):
        // with this many commits still unanswered, only let the policy drop its overflow, so
        // the decoder keeps free buffers and the newest frames are shown when it's back.
        if self.in_flight.len() >= MAX_UNANSWERED {
            self.expire_feedback(); // hidden (Home): no answers come at all
        }
        let can_commit = self.in_flight.len() < MAX_UNANSWERED;
        if !can_commit {
            self.stats.held_back += 1;
        }
        let Some(p) = self.policy.as_mut() else {
            return;
        };
        let t = p.tick(now_us(), can_commit);
        for id in t.dropped {
            if let Some(f) = self.waiting.remove(&id) {
                self.stats.replaced += 1;
                self.summary_skip(&f);
                self.shared.release(f.buffer);
                self.trace(&f, None, None, None, "dropped");
            }
        }
        if let Some((id, slot)) = t.commit
            && let Some(f) = self.waiting.remove(&id)
        {
            self.attach_commit(f, Some(slot));
        }
        if can_commit {
            self.schedule();
        } else {
            let now = now_us();
            self.arm(now + VBLANK_US, now);
        }
    }

    /// Feedback that never came (the window was hidden): give up after 1 s.
    fn expire_feedback(&mut self) {
        let now = now_us();
        let before = self.in_flight.len();
        self.in_flight
            .retain(|_, c| now.saturating_sub(c.committed_us) < 1_000_000);
        self.stats.lost_feedback += (before - self.in_flight.len()) as u64;
        self.circle_flight
            .retain(|_, c| now.saturating_sub(c.1) < 1_000_000);
        self.carried
            .retain(|_, c| now.saturating_sub(c.committed_us) < 1_000_000);
    }

    /// Commit the next frame (from the FIFO or the mailbox), if any and if the window can take
    /// it.
    fn commit_next(&mut self) {
        if !self.configured || self.buffers.is_empty() {
            return;
        }
        let next = if let Some(e) = self.elastic.as_mut() {
            let t = e.take(now_us());
            for f in &t.dropped {
                self.skip(f, "dropped");
            }
            t.commit
        } else {
            self.mailbox.take()
        };
        let Some(f) = next else {
            return;
        };
        let surface = self.window.wl_surface().clone();
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        self.attach_commit(f, None);
    }

    fn attach_commit(&mut self, f: Frame, planned: Option<i64>) {
        if self.screen.take().is_some() {
            info!("display: video replaces the status screen");
            self.update_inhibit();
        }
        self.set_geometry(VIDEO_SIZE);
        let surface = self.window.wl_surface().clone();
        surface.attach(Some(&self.buffers[f.buffer]), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        let c = Committed {
            frame: f,
            committed_us: now_us(),
            planned,
        };
        self.current = Some(c);
        let circles = self.circles_dirty_since.take().is_some();
        let circle_event = self.circle_event_us.take();
        match self.presentation.feedback(&surface, &self.qh) {
            Ok(fb) => {
                self.in_flight.insert(fb.id(), c);
                if let (true, Some(ev)) = (circles, circle_event) {
                    self.circle_flight.insert(fb.id(), (ev, c.committed_us));
                }
            }
            Err(e) => warn!("presentation feedback: {e}"),
        }
        surface.commit();
    }

    /// Go to (or stay on) a status screen: no video until the next `Video`.
    fn show_status(&mut self, screen: Screen) {
        self.accept = None;
        if self.screen.is_none() {
            // From video: drop what hasn't been shown. The buffer on screen comes back with
            // its wl_buffer.release once the screen replaces it.
            if self.current.is_some() {
                let session = self.shown_frame.map_or(0, |(s, _)| s);
                self.lost_at = Some((now_us(), session));
            }
            let queued: Vec<Frame> = self
                .elastic
                .as_mut()
                .map(|e| e.drain().collect())
                .unwrap_or_default();
            for f in queued.into_iter().chain(self.mailbox.take()) {
                self.shared.release(f.buffer);
                self.trace(&f, None, None, None, "replaced");
            }
            for (_, f) in std::mem::take(&mut self.waiting) {
                self.shared.release(f.buffer);
            }
        } else if self.screen.as_ref() == Some(&screen) {
            return;
        }
        self.screen = Some(screen);
        self.update_inhibit();
        self.draw_status();
    }

    /// The window's size (the panel's until it is known).
    fn status_size(&self) -> (i32, i32) {
        if self.size.0 > 0 && self.size.1 > 0 {
            self.size
        } else {
            VIDEO_SIZE
        }
    }

    /// Make the main surface's buffer (`size`) the window geometry; applies on the next commit.
    /// Without one it is the bounds of the surface and its subsurfaces, so a circle that sticks
    /// out at the top or left moves its origin and the compositor shifts the whole picture.
    fn set_geometry(&mut self, size: (i32, i32)) {
        if self.geometry != size {
            self.window
                .xdg_surface()
                .set_window_geometry(0, 0, size.0, size.1);
            self.geometry = size;
        }
    }

    /// The PC offered at `position` (the Choose screen).
    fn choice_at(&self, position: (f64, f64)) -> Option<annex_keys::PublicKey> {
        let (w, h) = self.status_size();
        self.screen.as_ref()?.choice_at(w, h, position)
    }

    /// Draw the wanted screen into a free SHM buffer and commit it.
    fn draw_status(&mut self) {
        let Some(screen) = self.screen.clone() else {
            return;
        };
        if !self.configured {
            return; // drawn on configure
        }
        let (w, h) = self.status_size();
        let stride = w * 4;
        if self.status.is_none() {
            match SlotPool::new((stride * h) as usize, &self.shm) {
                Ok(pool) => {
                    self.status = Some(StatusLayer {
                        pool,
                        buffers: Vec::new(),
                    })
                }
                Err(e) => {
                    warn!("status screen: {e}");
                    return;
                }
            }
        }
        let layer = self.status.as_mut().expect("created above");
        // A free buffer of the right size, else a new one (at most two).
        layer
            .buffers
            .retain(|b| b.height() == h && b.stride() == stride);
        let idx = match layer
            .buffers
            .iter()
            .position(|b| b.canvas(&mut layer.pool).is_some())
        {
            Some(i) => i,
            None if layer.buffers.len() < 2 => {
                match layer
                    .pool
                    .create_buffer(w, h, stride, wl_shm::Format::Xrgb8888)
                {
                    Ok((b, _)) => {
                        layer.buffers.push(b);
                        layer.buffers.len() - 1
                    }
                    Err(e) => {
                        warn!("status screen buffer: {e}");
                        return;
                    }
                }
            }
            None => {
                // Both still held by rtshell: try again shortly.
                let r = self.handle.insert_source(
                    Timer::from_duration(Duration::from_millis(16)),
                    |_, _, app: &mut App| {
                        app.draw_status();
                        TimeoutAction::Drop
                    },
                );
                if let Err(e) = r {
                    warn!("status timer: {e}");
                }
                return;
            }
        };
        let t0 = now_us();
        let buffer = &layer.buffers[idx];
        let Some(data) = buffer.canvas(&mut layer.pool) else {
            return;
        };
        screen.draw(&mut Canvas {
            data,
            width: w,
            height: h,
            stride: stride as usize,
        });
        let drawn_us = now_us() - t0;
        let surface = self.window.wl_surface().clone();
        if let Err(e) = buffer.attach_to(&surface) {
            warn!("status screen attach: {e}");
            return;
        }
        self.set_geometry((w, h));
        surface.damage_buffer(0, 0, w, h);
        self.current = None;
        if !self.first_screen_logged {
            // Every commit until the first callback (a configure can supersede the first).
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.first_screen_commit = Some(now_us());
        }
        surface.commit();
        debug!("status screen drawn in {:.1} ms", drawn_us as f64 / 1000.0);
    }

    /// Hold the screen on while video or a screen someone is looking at shows.
    fn update_inhibit(&mut self) {
        let want = self.screen.as_ref().is_none_or(Screen::keeps_screen_on);
        match (want, self.inhibitor.is_some()) {
            (true, false) => {
                if let Some(m) = &self.inhibit {
                    self.inhibitor =
                        Some(m.create_inhibitor(self.window.wl_surface(), &self.qh, Noop));
                }
            }
            (false, true) => {
                if let Some(i) = self.inhibitor.take() {
                    i.destroy();
                }
            }
            _ => {}
        }
    }

    /// Bring the circles in line with the tracker (and the fades with the clock); the change
    /// gets a bare parent commit (or, with `ANNEX_CIRCLE_COMMIT=fold`, rides on the next video commit).
    fn update_circles(&mut self, event_us: Option<u64>) {
        if !self.configured {
            return;
        }
        let Some(layer) = self.circles.as_mut() else {
            return;
        };
        let now = now_us();
        let shown = layer.tracker.circles(now);
        if layer.update(&shown, self.window.wl_surface(), &self.qh) {
            if self.circles_dirty_since.is_none() {
                self.circles_dirty_since = Some(now);
                self.circle_event_us = event_us;
            }
            let video_recent = self.circle_fold
                && self
                    .current
                    .is_some_and(|c| now.saturating_sub(c.committed_us) < VIDEO_RECENT_US);
            if !video_recent {
                self.commit_circles();
            } else if !self.circle_timer {
                self.arm_circle_timer(CIRCLE_WAIT);
            }
        }
        let layer = self.circles.as_mut().expect("checked above");
        if layer.tracker.fading() && !layer.fade_timer {
            layer.fade_timer = true;
            let r = self.handle.insert_source(
                Timer::from_duration(Duration::from_millis(16)),
                |_, _, app: &mut App| {
                    app.update_circles(None);
                    let layer = app.circles.as_mut().expect("timer only with circles");
                    if layer.tracker.fading() {
                        TimeoutAction::ToDuration(Duration::from_millis(16))
                    } else {
                        layer.fade_timer = false;
                        TimeoutAction::Drop
                    }
                },
            );
            if let Err(e) = r {
                warn!("circle timer: {e}");
                layer.fade_timer = false;
            }
        }
    }

    /// Fallback for circle changes waiting on a video commit that doesn't come.
    fn arm_circle_timer(&mut self, after: Duration) {
        self.circle_timer = true;
        let r = self
            .handle
            .insert_source(Timer::from_duration(after), |_, _, app: &mut App| {
                app.circle_timer = false;
                if let Some(since) = app.circles_dirty_since {
                    let waited = Duration::from_micros(now_us().saturating_sub(since));
                    if waited + Duration::from_millis(1) >= CIRCLE_WAIT {
                        app.commit_circles();
                    } else {
                        app.arm_circle_timer(CIRCLE_WAIT - waited);
                    }
                }
                TimeoutAction::Drop
            });
        if let Err(e) = r {
            warn!("circle timer: {e}");
            self.circle_timer = false;
            self.commit_circles();
        }
    }

    /// A bare parent commit for waiting circle changes (no buffer: the video stays). It is a
    /// new content update, so it carries the current video frame's accounting (`carried`).
    fn commit_circles(&mut self) {
        if self.circles_dirty_since.take().is_none() {
            return;
        }
        let event_us = self.circle_event_us.take();
        let surface = self.window.wl_surface().clone();
        let carry = self
            .current
            .filter(|c| self.shown_frame.is_none_or(|s| s < c.frame.key()));
        if event_us.is_some() || carry.is_some() {
            match self.presentation.feedback(&surface, &self.qh) {
                Ok(fb) => {
                    if let Some(ev) = event_us {
                        self.circle_flight.insert(fb.id(), (ev, now_us()));
                    }
                    if let Some(c) = carry {
                        self.carried.insert(fb.id(), c);
                    }
                }
                Err(e) => warn!("presentation feedback: {e}"),
            }
        }
        surface.commit();
    }

    /// Send the touch frame(s) collected in this dispatch, from an idle callback.
    fn queue_touch_flush(&mut self) {
        if self.touch_flush || !self.touches.has_pending() {
            return;
        }
        self.touch_flush = true;
        self.touch_event_us = Some(now_us());
        self.handle.insert_idle(|app: &mut App| {
            app.touch_flush = false;
            let event_us = app.touch_event_us.take();
            let frames = app.touches.take_frames();
            let control = app.shared.control.lock().unwrap().clone();
            if let Some(control) = control.filter(|_| app.screen.is_none()) {
                for contacts in frames {
                    app.stats.touch_frames += 1;
                    debug!(?contacts, "touch");
                    control.send(Message::Touch {
                        t_us: now_us(),
                        contacts,
                    });
                }
            }
            app.update_circles(event_us);
        });
    }

    fn trace(
        &mut self,
        f: &Frame,
        committed: Option<u64>,
        shown: Option<(u64, u64)>,
        planned: Option<i64>,
        what: &str,
    ) {
        let Some(t) = self.trace.as_mut() else {
            return;
        };
        let opt = |v: Option<u64>| v.map_or(String::new(), |v| v.to_string());
        let _ = writeln!(
            t,
            "{},{},{},{},{},{},{},{},{},{},{what}",
            f.frame,
            f.buffer,
            f.capture_pc_us,
            opt(f.capture_us),
            f.ready_us,
            f.decoded_us,
            opt(committed),
            opt(shown.map(|s| s.0)),
            opt(shown.map(|s| s.1)),
            planned.map_or(String::new(), |p| p.to_string()),
        );
    }
}

impl CircleLayer {
    fn new(
        compositor: &CompositorState,
        globals: &smithay_client_toolkit::reexports::client::globals::GlobalList,
        shm: &Shm,
        qh: &QueueHandle<App>,
    ) -> Result<Self> {
        let sub = SubcompositorState::bind(compositor.wl_compositor().clone(), globals, qh)?;
        let bytes = circles::images();
        let mut pool = RawPool::new(bytes.len(), shm)?;
        pool.mmap().copy_from_slice(&bytes);
        let images = (0..circles::FRAMES)
            .map(|k| {
                pool.create_buffer(
                    (k * circles::IMAGE_BYTES) as i32,
                    circles::SIZE,
                    circles::SIZE,
                    circles::SIZE * 4,
                    wl_shm::Format::Argb8888,
                    Noop,
                    qh,
                )
            })
            .collect();
        Ok(Self {
            sub,
            _pool: pool,
            images,
            no_input: Region::new(compositor)?,
            slots: Vec::new(),
            fade_timer: false,
            tracker: circles::Tracker::default(),
        })
    }

    /// Show `shown` (the tracker's circles); returns whether anything changed (the parent
    /// needs a commit). Circles are pinned, so a slot's position is set once per circle.
    fn update(
        &mut self,
        shown: &[circles::Circle],
        parent: &wl_surface::WlSurface,
        qh: &QueueHandle<App>,
    ) -> bool {
        let half = circles::SIZE / 2;
        let mut changed = false;
        // Circles gone (faded): unmap and free their slots.
        for s in &mut self.slots {
            if let Some(key) = s.key
                && !shown.iter().any(|c| c.key == key)
            {
                s.surface.attach(None, 0, 0);
                s.surface.commit();
                s.key = None;
                s.shown = None;
                changed = true;
            }
        }
        for c in shown {
            let i = match self.slots.iter().position(|s| s.key == Some(c.key)) {
                Some(i) => i,
                None => {
                    let i = match self.slots.iter().position(|s| s.key.is_none()) {
                        Some(i) => i,
                        None => {
                            let (sub, surface) = self.sub.create_subsurface(parent.clone(), qh);
                            sub.set_sync();
                            surface.set_input_region(Some(self.no_input.wl_region()));
                            self.slots.push(Slot {
                                sub,
                                surface,
                                key: None,
                                at: None,
                                shown: None,
                            });
                            self.slots.len() - 1
                        }
                    };
                    self.slots[i].key = Some(c.key);
                    i
                }
            };
            let s = &mut self.slots[i];
            let at = (c.at.0.round() as i32 - half, c.at.1.round() as i32 - half);
            if s.at != Some(at) {
                s.sub.set_position(at.0, at.1);
                s.at = Some(at);
                changed = true;
            }
            if s.shown != Some(c.image) {
                s.surface.attach(Some(&self.images[c.image]), 0, 0);
                s.surface.damage_buffer(0, 0, circles::SIZE, circles::SIZE);
                s.surface.commit();
                s.shown = Some(c.image);
                changed = true;
            }
        }
        changed
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl DmabufHandler for App {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_feedback(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        feedback: DmabufFeedback,
    ) {
        if self.feedback.is_some() {
            return;
        }
        let table = feedback.format_table();
        let scanout = zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout;
        let ok = feedback.tranches().iter().any(|t| {
            matches!(t.flags, WEnum::Value(f) if f.contains(scanout))
                && t.formats.iter().any(|&i| {
                    table
                        .get(usize::from(i))
                        .is_some_and(|f| f.format == YU12 && f.modifier == MOD_LINEAR)
                })
        });
        self.feedback = Some(if ok {
            info!(
                "compositor: YU12 LINEAR in a scanout tranche ({} tranches)",
                feedback.tranches().len()
            );
            Ok(())
        } else {
            Err(
                "the compositor offers no YU12 LINEAR scanout tranche: rtshell without annex \
                 support? (PLAN 4.5.1)"
                    .into(),
            )
        });
    }

    fn created(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _: wl_buffer::WlBuffer,
    ) {
    }

    fn failed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    ) {
        warn!("the compositor refused a YU12 buffer");
        self.closed = true;
    }

    fn released(&mut self, _: &Connection, _: &QueueHandle<Self>, buffer: &wl_buffer::WlBuffer) {
        if let Some(i) = self.buffers.iter().position(|b| b == buffer) {
            self.shared.release(i);
        }
    }
}

impl PresentationTimeHandler for App {
    fn presentation_time_state(&mut self) -> &mut PresentationTimeState {
        &mut self.presentation
    }

    fn presented(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        feedback: &wp_presentation_feedback::WpPresentationFeedback,
        _: &wl_surface::WlSurface,
        _: Vec<wl_output::WlOutput>,
        time: PresentTime,
        refresh: u32,
        seq: u64,
        _: WEnum<wp_presentation_feedback::Kind>,
    ) {
        let t = time.tv_sec * 1_000_000 + u64::from(time.tv_nsec) / 1000;
        if let Some((ev, commit)) = self.circle_flight.remove(&feedback.id()) {
            self.stats.circle_shown_us.push(t.saturating_sub(ev) as u32);
            self.stats
                .circle_commit_us
                .push(t.saturating_sub(commit) as u32);
        }
        let Some(c) = self
            .in_flight
            .remove(&feedback.id())
            .or_else(|| self.carried.remove(&feedback.id()))
        else {
            return;
        };
        if self.shown_frame.is_some_and(|s| s >= c.frame.key()) {
            return; // counted with an earlier carrier
        }
        self.shown_frame = Some(c.frame.key());
        if self.screen.is_none() && self.status.take().is_some() {
            debug!("display: status screen buffers freed");
        }
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            info!(
                "launch: first frame shown {:.0} ms after the process started",
                crate::clock::since_launch_ms(t)
            );
        } else if let Some((lost, _)) = self
            .lost_at
            .take_if(|(_, lost_session)| c.frame.session > *lost_session)
        {
            info!(
                "reconnect: video back {:.0} ms after the stream was lost",
                t.saturating_sub(lost) as f64 / 1000.0
            );
        }
        let latency = c.frame.capture_us.map(|cap| t.saturating_sub(cap) as u32);
        let s = &mut self.stats;
        s.shown += 1;
        s.refresh_ns = refresh;
        if let Some(l) = latency {
            s.shown_us.push(l);
        }
        s.commit_shown_us
            .push(t.saturating_sub(c.committed_us) as u32);
        let mut repeats = 0;
        if let Some((pseq, pcap)) = self.last_shown {
            let dc = (c.frame.capture_pc_us.saturating_sub(pcap) as f64 / SOURCE_PERIOD_US).round()
                as u64;
            let ds = seq.saturating_sub(pseq);
            if (1..=3).contains(&dc) && ds > dc {
                repeats = ds - dc;
                s.repeats += repeats;
            }
        }
        self.shared
            .summary
            .lock()
            .unwrap()
            .shown(c.frame.session, t, latency, repeats);
        if c.planned.is_some_and(|p| (seq as i64) > p) {
            s.slipped += 1;
        }
        self.last_shown = Some((seq, c.frame.capture_pc_us));
        if let Some(e) = self.elastic.as_mut() {
            e.presented(c.frame.decoded_us, t, u64::from(refresh) / 1000);
        }
        if let Some(p) = self.policy.as_mut() {
            p.vblank(t, seq, refresh);
            if let Some(planned) = c.planned {
                p.presented(planned, seq as i64, now_us());
            }
        }
        self.trace(
            &c.frame,
            Some(c.committed_us),
            Some((t, seq)),
            c.planned,
            "shown",
        );
    }

    fn discarded(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        feedback: &wp_presentation_feedback::WpPresentationFeedback,
        _: &wl_surface::WlSurface,
    ) {
        self.circle_flight.remove(&feedback.id());
        let Some(c) = self
            .in_flight
            .remove(&feedback.id())
            .or_else(|| self.carried.remove(&feedback.id()))
        else {
            return;
        };
        let f = c.frame.key();
        let carried_on = self
            .in_flight
            .values()
            .chain(self.carried.values())
            .any(|o| o.frame.key() == f);
        if !carried_on && self.shown_frame.is_none_or(|s| s < f) {
            self.stats.discarded += 1;
            self.summary_skip(&c.frame);
            self.trace(&c.frame, Some(c.committed_us), None, c.planned, "discarded");
        }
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
        if let Some(commit) = self.first_screen_commit.take() {
            self.first_screen_logged = true;
            let now = now_us();
            info!(
                "launch: first screen rendered {:.0} ms after the process started (commit->callback {:.1} ms)",
                crate::clock::since_launch_ms(now),
                now.saturating_sub(commit) as f64 / 1000.0
            );
        }
        self.frame_pending = false;
        self.commit_next();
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
        self.closed = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let size = configure
            .new_size
            .0
            .zip(configure.new_size.1)
            .map_or((0, 0), |(w, h)| (w.get() as i32, h.get() as i32));
        if size != self.size || !self.configured {
            info!(
                "window: configured {}x{}, fullscreen {}",
                size.0,
                size.1,
                configure.is_fullscreen()
            );
            self.size = size;
            self.touches.set_size(f64::from(size.0), f64::from(size.1));
        }
        if !self.configured {
            self.configured = true;
            self.update_inhibit();
            if self.screen.is_some() {
                self.draw_status();
            } else {
                self.commit_next();
            }
        } else if self.screen.is_some() {
            self.draw_status();
        } else {
            // rtshell shows the window (and sends frame callbacks) only once a commit follows
            // the ack of its configure (the "activated" one after the first buffer).
            self.window.wl_surface().commit();
        }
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
        if capability == Capability::Touch && self.touch.is_none() {
            match self.seat.get_touch(qh, &seat) {
                Ok(t) => {
                    info!("touch: bound wl_touch");
                    self.touch = Some(t);
                }
                Err(e) => warn!("touch: {e}"),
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
        if capability == Capability::Touch
            && let Some(t) = self.touch.take()
        {
            self.pressed = None;
            self.touches.cancel();
            if let Some(c) = self.circles.as_mut() {
                c.tracker.cancel(now_us());
            }
            self.queue_touch_flush();
            t.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl TouchHandler for App {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        // Positions are local to the surface touched: only the video surface counts (the
        // touch circles take no input).
        if &surface != self.window.wl_surface() {
            return;
        }
        if self.screen.as_ref().is_some_and(Screen::tap_retries) {
            self.shared.retry.store(true, Ordering::Release);
        }
        if self.pressed.is_none() {
            self.pressed = self.choice_at(position).map(|key| (id, key));
        }
        self.touches.down(id, position);
        if let Some(c) = self.circles.as_mut() {
            c.tracker.down(id, position, now_us());
        }
        self.queue_touch_flush();
    }

    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        id: i32,
    ) {
        if let Some((_, key)) = self.pressed.take_if(|p| p.0 == id)
            && self.screen.as_ref().is_some_and(|s| s.offers(&key))
        {
            *self.shared.chosen.lock().unwrap() = Some(key);
        }
        self.touches.up(id);
        if let Some(c) = self.circles.as_mut() {
            c.tracker.up(id, now_us());
        }
        self.queue_touch_flush();
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        id: i32,
        position: (f64, f64),
    ) {
        if let Some((finger, key)) = self.pressed
            && finger == id
            && self.choice_at(position) != Some(key)
        {
            self.pressed = None; // slid off it
        }
        self.touches.motion(id, position);
        if let Some(c) = self.circles.as_mut() {
            c.tracker.motion(id, position, now_us());
        }
        self.queue_touch_flush();
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }

    fn orientation(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
    ) {
    }

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.pressed = None;
        self.touches.cancel();
        if let Some(c) = self.circles.as_mut() {
            c.tracker.cancel(now_us());
        }
        self.queue_touch_flush();
    }
}
