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
//! - Presentation (decided 2026-12-11, next-session "M3 step 2"): the mailbox. A new frame
//!   replaces any frame not committed yet; it is committed at once if no frame callback is
//!   pending, else on the callback. With rtshell's pipeline (a commit on a pending flip waits
//!   for the next render) that is an elastic two-frame FIFO that follows rtshell's own render
//!   cadence, so its animations, Home and stalls can't knock it out of step: commit->shown is
//!   two vblanks. Debug: `--fifo` ([`crate::fifo`]) / `--scheduler` ([`crate::pacing`]): a
//!   policy picks the frame for each vblank and a timer commits it (one vblank less latency
//!   when it works, but it guesses rtshell's state: under Control Center it got stuck a
//!   vblank late). Every frame's fate (shown at which vblank, replaced/dropped, discarded)
//!   goes into the statistics and, with `--trace FILE`, one CSV line per frame (`annex
//!   --replay` input).
//! - Idle inhibit while the window exists; `wp_presentation` feedback for every commit.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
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
use smithay_client_toolkit::reexports::client::protocol::{wl_buffer, wl_output, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle, WEnum};
use smithay_client_toolkit::reexports::protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1,
};
use smithay_client_toolkit::reexports::protocols::wp::presentation_time::client::wp_presentation_feedback;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use tracing::{info, warn};

use crate::clock::now_us;
use crate::decode::Layout;
use crate::decode::worker::DisplayTx;
use crate::pacing::{FrameIn, Present};
use crate::{Result, Shared};

/// DRM_FORMAT_YUV420: three planes Y, U, V (tegra_vde's YM12).
const YU12: u32 = u32::from_le_bytes(*b"YU12");
const MOD_LINEAR: u64 = 0;
/// Commits without presentation feedback beyond which no more are made (rtshell stalled).
const MAX_UNANSWERED: usize = 3;
const VBLANK_US: u64 = 16_667;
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
}

/// A decoded picture and its timeline (local CLOCK_MONOTONIC, us).
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub buffer: usize,
    pub frame: u32,
    /// Capture time on the PC's clock.
    pub capture_pc_us: u64,
    /// The same on ours (needs the clock offset; `None` before the first pong).
    pub capture_us: Option<u64>,
    pub ready_us: u64,
    pub decoded_us: u64,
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
}

pub struct Display {
    event_loop: EventLoop<'static, App>,
    app: App,
}

/// User data for objects whose events (if any) we ignore.
struct Noop;

impl<I: Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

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
    window: Window,
    _inhibitor: Option<ZwpIdleInhibitorV1>,
    /// The default dmabuf feedback's verdict, once received.
    feedback: Option<Result<(), String>>,
    configured: bool,
    size: (i32, i32),
    buffers: Vec<wl_buffer::WlBuffer>,
    /// The dmabufs behind `buffers`, kept for their lifetime.
    _planes: Vec<[OwnedFd; 3]>,
    /// `None`: the mailbox (default).
    policy: Option<Box<dyn Present>>,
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

        let surface = compositor.create_surface(&qh);
        let window = xdg.create_window(surface, WindowDecorations::None, &qh);
        window.set_title("annex");
        window.set_app_id("annex");
        window.set_fullscreen(None);
        window.commit();
        let inhibitor = match globals.bind::<ZwpIdleInhibitManagerV1, _, _>(&qh, 1..=1, Noop) {
            Ok(m) => Some(m.create_inhibitor(window.wl_surface(), &qh, Noop)),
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
            window,
            _inhibitor: inhibitor,
            feedback: None,
            configured: false,
            size: (0, 0),
            buffers: Vec::new(),
            _planes: Vec::new(),
            policy,
            mailbox: None,
            frame_pending: false,
            waiting: HashMap::new(),
            timer: None,
            timer_gen: 0,
            handle: event_loop.handle(),
            in_flight: HashMap::new(),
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
            self.event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut self.app)?;
            if Instant::now() >= next {
                next += every;
                self.app.expire_feedback();
                if let Some(p) = self.app.policy.as_mut() {
                    self.app.stats.policy = p.report();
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
    fn message(&mut self, m: ToDisplay) {
        match m {
            ToDisplay::Buffers { layout, planes } => self.create_buffers(layout, planes),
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
                if let Some(old) = self.mailbox.replace(f) {
                    self.stats.replaced += 1;
                    self.shared.release(old.buffer);
                    self.trace(&old, None, None, None, "replaced");
                }
                if !self.frame_pending {
                    self.commit_mailbox();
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
    }

    /// Commit the mailbox's frame, if any and if the window can take it.
    fn commit_mailbox(&mut self) {
        if !self.configured || self.buffers.is_empty() {
            return;
        }
        let Some(f) = self.mailbox.take() else {
            return;
        };
        let surface = self.window.wl_surface().clone();
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        self.attach_commit(f, None);
    }

    fn attach_commit(&mut self, f: Frame, planned: Option<i64>) {
        let surface = self.window.wl_surface().clone();
        surface.attach(Some(&self.buffers[f.buffer]), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        let committed_us = now_us();
        match self.presentation.feedback(&surface, &self.qh) {
            Ok(fb) => {
                self.in_flight.insert(
                    fb.id(),
                    Committed {
                        frame: f,
                        committed_us,
                        planned,
                    },
                );
            }
            Err(e) => warn!("presentation feedback: {e}"),
        }
        surface.commit();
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
        let Some(c) = self.in_flight.remove(&feedback.id()) else {
            return;
        };
        let t = time.tv_sec * 1_000_000 + u64::from(time.tv_nsec) / 1000;
        let s = &mut self.stats;
        s.shown += 1;
        s.refresh_ns = refresh;
        if let Some(cap) = c.frame.capture_us {
            s.shown_us.push(t.saturating_sub(cap) as u32);
        }
        s.commit_shown_us
            .push(t.saturating_sub(c.committed_us) as u32);
        if let Some((pseq, pcap)) = self.last_shown {
            let dc = (c.frame.capture_pc_us.saturating_sub(pcap) as f64 / SOURCE_PERIOD_US).round()
                as u64;
            let ds = seq.saturating_sub(pseq);
            if (1..=3).contains(&dc) && ds > dc {
                s.repeats += ds - dc;
            }
        }
        if c.planned.is_some_and(|p| (seq as i64) > p) {
            s.slipped += 1;
        }
        self.last_shown = Some((seq, c.frame.capture_pc_us));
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
        if let Some(c) = self.in_flight.remove(&feedback.id()) {
            self.stats.discarded += 1;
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
        self.frame_pending = false;
        self.commit_mailbox();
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
        }
        if !self.configured {
            self.configured = true;
            self.commit_mailbox();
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
    registry_handlers![OutputState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
