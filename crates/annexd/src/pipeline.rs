//! One streaming session's threads: virtual output (KWin; macOS: CGVirtualDisplay) -> capture +
//! encode (PipeWire + NVENC; ScreenCaptureKit + VideoToolbox) -> sender (UDP). Started when a viewer says Hello, stopped when it goes, so the monitor
//! exists only while a viewer is connected (PLAN 4.3).

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use annex_proto::control::CounterRange;
use annex_proto::keyframe::Gate;
use annex_proto::noise::Link;
use annex_proto::{HEIGHT, WIDTH};
use tokio::sync::mpsc::UnboundedSender;

use crate::Result;
use crate::capture::Capture;
use crate::clock::now_us;
use crate::encode::Encoder;
use crate::screencast::VirtualOutput;
use crate::sender::{self, Input};
use crate::status::Live;
use crate::testsrc::TestSource;

pub struct Pipeline {
    output: Option<VirtualOutput>,
    capture: Option<Capture>,
    test: Option<TestSource>,
    sender: Option<JoinHandle<()>>,
    /// For NACKs; dropped before joining the sender, which ends when all senders are gone.
    input: Option<SyncSender<Input>>,
    force_key: Arc<AtomicBool>,
    gate: Arc<Mutex<Gate>>,
}

impl Pipeline {
    /// Blocking: creates the output and waits for it (KWin: ~11 ms). `failed` receives a message
    /// if anything stops working later.
    pub fn start(
        session: u32,
        dest: SocketAddr,
        link: Arc<Link>,
        live: Arc<Live>,
        failed: UnboundedSender<String>,
    ) -> Result<Self> {
        // Open the encoder first: if it fails, no monitor appears and disappears.
        let encoder = Encoder::new(WIDTH, HEIGHT)?;
        let test_source = std::env::var("ANNEX_TEST_SOURCE").ok();
        let output = match test_source {
            Some(_) => None,
            None => {
                let f = failed.clone();
                Some(VirtualOutput::create(WIDTH, HEIGHT, move || {
                    let _ = f.send("the virtual output was closed".into());
                })?)
            }
        };

        let socket = UdpSocket::bind(if dest.ip().is_loopback() {
            "127.0.0.1:0"
        } else {
            "0.0.0.0:0"
        })?;
        socket.connect(dest)?;
        let gate = Arc::new(Mutex::new(Gate::default()));
        // A few frames of slack (the sender needs at most ~4 ms per frame), plus NACKs.
        let (tx, rx) = sync_channel(8);
        let input = tx.clone();
        let g = gate.clone();
        let sender = std::thread::Builder::new()
            .name("sender".into())
            .spawn(move || {
                crate::clock::precise_sleep();
                sender::run(session, socket, link, rx, g, live)
            })?;

        let force_key = Arc::new(AtomicBool::new(false));
        let on_error = move |e| {
            let _ = failed.send(e);
        };
        let (capture, test) = match (&output, test_source) {
            (Some(o), _) => (
                Some(Capture::start(
                    o.node,
                    encoder,
                    WIDTH,
                    HEIGHT,
                    force_key.clone(),
                    tx,
                    on_error,
                )?),
                None,
            ),
            (None, Some(spec)) => (
                None,
                Some(TestSource::start(
                    &spec,
                    encoder,
                    WIDTH,
                    HEIGHT,
                    force_key.clone(),
                    tx,
                    on_error,
                )?),
            ),
            (None, None) => unreachable!("no output without a test source"),
        };
        Ok(Self {
            output,
            capture,
            test,
            sender: Some(sender),
            input: Some(input),
            force_key,
            gate,
        })
    }

    /// A viewer asked for a keyframe. Returns whether one will be sent.
    pub fn request_keyframe(&self, last_good: Option<u32>) -> bool {
        let yes = self.gate.lock().unwrap().request(last_good, now_us());
        if yes {
            self.force_key.store(true, Ordering::Release);
        }
        yes
    }

    /// The viewer is missing these datagrams. Returns false if the sender is too far
    /// behind to take it (the viewer asks again).
    pub fn nack(&self, ranges: Vec<CounterRange>) -> bool {
        self.input
            .as_ref()
            .is_some_and(|i| i.try_send(Input::Nack(ranges)).is_ok())
    }

    /// Blocking: stops capture (which ends the sender), then removes the monitor.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(c) = self.capture.take() {
            c.stop();
        }
        if let Some(t) = self.test.take() {
            t.stop();
        }
        self.input = None;
        if let Some(s) = self.sender.take() {
            let _ = s.join();
        }
        if let Some(o) = self.output.take() {
            o.close();
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.shutdown();
    }
}
