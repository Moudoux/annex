//! The virtual monitor: KWin's `zkde_screencast_unstable_v1.stream_virtual_output_with_description`
//! (PLAN 4.3; the portal can't make 1366x768). KWin removes the output when the stream is
//! closed or this connection ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use tracing::{debug, info, warn};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use crate::Result;

#[allow(dead_code, non_camel_case_types, non_upper_case_globals, clippy::all)]
mod proto {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/zkde-screencast-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/zkde-screencast-unstable-v1.xml");
}
use proto::zkde_screencast_stream_unstable_v1::{self as zstream, ZkdeScreencastStreamUnstableV1};
use proto::zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1;

/// KWin names the output `Virtual-<name>`; KScreen remembers its place by that name.
pub const OUTPUT_NAME: &str = "annex";
const DESCRIPTION: &str = "Surface RT (annex)";
/// `pointer` argument: 2 = cursor embedded in the picture.
const POINTER_EMBEDDED: u32 = 2;

#[derive(Default)]
struct State {
    screencast: Option<ZkdeScreencastUnstableV1>,
    node: Option<u32>,
    failed: Option<String>,
    closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "zkde_screencast_unstable_v1"
            && version >= 6
        {
            s.screencast = Some(reg.bind(name, 6, qh, ()));
        }
    }
}

impl Dispatch<ZkdeScreencastUnstableV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastUnstableV1,
        _: <ZkdeScreencastUnstableV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        ev: zstream::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zstream::Event::Created { node } => s.node = Some(node),
            zstream::Event::Failed { error } => s.failed = Some(error),
            zstream::Event::Closed => s.closed = true,
            _ => {}
        }
    }
}

/// A virtual output held open by a thread until [`VirtualOutput::close`].
pub struct VirtualOutput {
    pub node: u32,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VirtualOutput {
    /// Create the output and return once KWin has its PipeWire node. `on_closed` runs if
    /// KWin closes the stream by itself.
    pub fn create(
        width: u16,
        height: u16,
        on_closed: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Result<u32, String>>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("screencast".into())
            .spawn(move || {
                if let Err(e) = hold(width, height, &stop2, &tx, on_closed) {
                    let _ = tx.send(Err(e.to_string()));
                }
            })?;
        let mut out = Self {
            node: 0,
            stop,
            thread: Some(thread),
        };
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(node)) => {
                out.node = node;
                Ok(out)
            }
            Ok(Err(e)) => Err(format!("virtual output: {e}").into()),
            Err(_) => Err("virtual output: no answer from KWin within 5 s".into()),
        }
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for VirtualOutput {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn hold(
    width: u16,
    height: u16,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<u32, String>>,
    on_closed: impl FnOnce(),
) -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut st = State::default();
    queue.roundtrip(&mut st)?;
    let sc = st
        .screencast
        .clone()
        .ok_or("KWin does not offer zkde_screencast_unstable_v1 v6 (KDE Plasma 6 needed)")?;
    let t0 = std::time::Instant::now();
    let stream = sc.stream_virtual_output_with_description(
        OUTPUT_NAME.into(),
        DESCRIPTION.into(),
        width.into(),
        height.into(),
        1.0,
        POINTER_EMBEDDED,
        &qh,
        (),
    );
    while st.node.is_none() && st.failed.is_none() && !st.closed {
        queue.blocking_dispatch(&mut st)?;
    }
    if let Some(e) = st.failed.take() {
        return Err(e.into());
    }
    let Some(node) = st.node else {
        return Err("stream closed before it started".into());
    };
    info!(node, output = %format!("Virtual-{OUTPUT_NAME}"), "virtual output {width}x{height} created in {:?}", t0.elapsed());
    let _ = ready.send(Ok(node));

    // Keep the connection serviced until told to stop or KWin closes the stream.
    while !stop.load(Ordering::Acquire) && !st.closed {
        conn.flush()?;
        queue.dispatch_pending(&mut st)?;
        if let Some(guard) = conn.prepare_read() {
            let ready = {
                let mut fds = [PollFd::new(guard.connection_fd(), PollFlags::POLLIN)];
                poll(&mut fds, PollTimeout::from(100u16))?
            };
            if ready > 0 {
                guard.read()?;
            }
        }
        queue.dispatch_pending(&mut st)?;
    }
    if st.closed {
        warn!("KWin closed the virtual output");
        on_closed();
    } else {
        stream.close();
        conn.flush()?;
        // Let KWin see the close before the connection goes.
        let _ = queue.roundtrip(&mut st);
        debug!("virtual output closed");
    }
    Ok(())
}
