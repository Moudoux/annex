//! Touch injection (PLAN 4.3): one portal RemoteDesktop session (touchscreen only, persist
//! mode 2, restore token in the key store), connected to KWin through `ConnectToEIS` (libei).
//!
//! The portal is started when the first paired viewer starts streaming, so the one-time
//! permission prompt appears while the user is at the PC, and kept for the daemon's life.
//! KWin's "eis absolute device" has one region per output; touches go to the region whose
//! `mapping_id` is the virtual output's name. KWin rebuilds the device when outputs change,
//! so devices are followed as they come and go. If the portal is refused, streaming works
//! without touch.

use std::collections::HashSet;
use std::os::unix::net::UnixStream;

use annex_keys::Store;
use annex_proto::control::{Contact, Phase};
use ashpd::desktop::remote_desktop::{
    ConnectToEISOptions, DeviceType, RemoteDesktop, SelectDevicesOptions, StartOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode};
use futures_util::StreamExt;
use reis::ei;
use reis::event::{Device, DeviceCapability, EiEvent};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, info, warn};

use crate::Result;
use crate::clock::now_us;
use crate::screencast::OUTPUT_NAME;

/// File in the key store holding the portal's restore token (a secret).
const TOKEN: &str = "remote-desktop-token";

enum Cmd {
    SessionStart,
    /// Viewer clock `t_us`, our receive time, the contacts.
    Touch(u64, u64, Vec<Contact>),
    SessionEnd,
}

/// Handle to the input task.
#[derive(Clone)]
pub struct Input {
    tx: UnboundedSender<Cmd>,
}

impl Input {
    /// Runs on its own thread with a current-thread runtime: reis' and ashpd's futures
    /// aren't `Send`.
    pub fn spawn(store: Store) -> Result<Self> {
        let (tx, rx) = unbounded_channel();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("input".into())
            .spawn(move || rt.block_on(task(store, rx)))?;
        Ok(Self { tx })
    }

    /// A paired viewer is streaming: connect to the portal if not yet done.
    pub fn session_start(&self) {
        let _ = self.tx.send(Cmd::SessionStart);
    }

    /// A touch frame: `t_us` on the viewer's clock, `recv_us` (ours) when it arrived; the
    /// debug log line per injection carries both (M3 step 4: touch -> injection latency).
    pub fn touch(&self, t_us: u64, recv_us: u64, contacts: Vec<Contact>) {
        let _ = self.tx.send(Cmd::Touch(t_us, recv_us, contacts));
    }

    /// The viewer is gone: lift any finger still down.
    pub fn session_end(&self) {
        let _ = self.tx.send(Cmd::SessionEnd);
    }
}

/// The live libei connection and what it knows about the touch device.
struct Eis {
    // Kept alive: dropping the portal session ends the EIS connection.
    _portal: (RemoteDesktop, ashpd::desktop::Session<RemoteDesktop>),
    ctx: ei::Context,
    conn: reis::event::Connection,
    events: reis::tokio::EiConvertEventStream,
    /// Touch-capable devices with a region for our output, and whether they are resumed.
    devices: Vec<(Device, bool)>,
    /// The device we are emulating on, if any.
    emulating: Option<Device>,
    sequence: u32,
    /// Contacts currently down (ids as sent by the viewer).
    down: HashSet<u32>,
}

fn output_mapping_id() -> String {
    format!("Virtual-{OUTPUT_NAME}")
}

impl Eis {
    async fn connect(store: &Store) -> Result<Self> {
        let t0 = std::time::Instant::now();
        let rd = RemoteDesktop::new().await?;
        let session = rd.create_session(CreateSessionOptions::default()).await?;
        let token = store.secret(TOKEN).unwrap_or_else(|e| {
            warn!("reading the portal restore token: {e}");
            None
        });
        rd.select_devices(
            &session,
            SelectDevicesOptions::default()
                .set_devices(DeviceType::TOUCHSCREEN)
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token.as_deref()),
        )
        .await?;
        let started = rd
            .start(&session, None, StartOptions::default())
            .await?
            .response()?;
        if let Some(t) = started.restore_token()
            && token.as_deref() != Some(t)
            && let Err(e) = store.set_secret(TOKEN, t)
        {
            warn!("storing the portal restore token: {e}");
        }
        if !started.devices().contains(DeviceType::TOUCHSCREEN) {
            return Err("the portal granted no touchscreen".into());
        }
        let fd = rd
            .connect_to_eis(&session, ConnectToEISOptions::default())
            .await?;
        let ctx = ei::Context::new(UnixStream::from(fd))?;
        let (conn, events) = ctx
            .handshake_tokio("annexd", ei::handshake::ContextType::Sender)
            .await?;
        info!(
            restored = token.is_some(),
            "touch input ready in {:?}",
            t0.elapsed()
        );
        Ok(Self {
            _portal: (rd, session),
            ctx,
            conn,
            events,
            devices: Vec::new(),
            emulating: None,
            sequence: 1,
            down: HashSet::new(),
        })
    }

    fn handle(&mut self, ev: EiEvent) {
        match ev {
            EiEvent::SeatAdded(s) => {
                s.seat.bind_capabilities(DeviceCapability::Touch.into());
                self.flush();
            }
            EiEvent::DeviceAdded(d) => {
                let has_region = d
                    .device
                    .regions()
                    .iter()
                    .any(|r| r.mapping_id.as_deref() == Some(output_mapping_id().as_str()));
                debug!(
                    name = ?d.device.name(),
                    touch = d.device.has_capability(DeviceCapability::Touch),
                    has_region,
                    "eis device added"
                );
                if has_region && d.device.has_capability(DeviceCapability::Touch) {
                    self.devices.push((d.device, false));
                }
            }
            EiEvent::DeviceResumed(r) => {
                if let Some(e) = self.devices.iter_mut().find(|(d, _)| *d == r.device) {
                    e.1 = true;
                    debug!("touch device resumed");
                }
            }
            EiEvent::DevicePaused(p) => {
                if let Some(e) = self.devices.iter_mut().find(|(d, _)| *d == p.device) {
                    e.1 = false;
                }
                if self.emulating.as_ref() == Some(&p.device) {
                    self.emulating = None;
                    self.down.clear();
                }
            }
            EiEvent::DeviceRemoved(r) => {
                self.devices.retain(|(d, _)| *d != r.device);
                if self.emulating.as_ref() == Some(&r.device) {
                    self.emulating = None;
                    self.down.clear();
                }
            }
            _ => {}
        }
    }

    fn flush(&self) {
        if let Err(e) = self.ctx.flush() {
            debug!("eis flush: {e}");
        }
    }

    /// The resumed device with our region, and that region's rectangle.
    fn target(&self) -> Option<(Device, f32, f32, f32, f32)> {
        let id = output_mapping_id();
        self.devices
            .iter()
            .find(|(_, resumed)| *resumed)
            .and_then(|(d, _)| {
                d.regions()
                    .iter()
                    .find(|r| r.mapping_id.as_deref() == Some(id.as_str()))
                    .map(|r| {
                        (
                            d.clone(),
                            r.x as f32,
                            r.y as f32,
                            r.width as f32,
                            r.height as f32,
                        )
                    })
            })
    }

    fn touch(&mut self, t_us: u64, recv_us: u64, contacts: &[Contact]) {
        let Some((dev, x, y, w, h)) = self.target() else {
            debug!(
                "touch dropped: no resumed touch device on {}",
                output_mapping_id()
            );
            return;
        };
        let Some(ts) = dev.interface::<ei::Touchscreen>() else {
            return;
        };
        if self.emulating.as_ref() != Some(&dev) {
            dev.device()
                .start_emulating(self.conn.serial(), self.sequence);
            self.sequence = self.sequence.wrapping_add(1);
            self.emulating = Some(dev.clone());
            self.down.clear();
        }
        // Positions: 0..=65535 across the region (the viewer's current orientation).
        let map = |c: &Contact| {
            (
                x + f32::from(c.x) / 65535.0 * (w - 1.0),
                y + f32::from(c.y) / 65535.0 * (h - 1.0),
            )
        };
        for c in contacts {
            let id = u32::from(c.id);
            match c.phase {
                Phase::Down => {
                    if self.down.contains(&id) {
                        ts.up(id); // a lost Up: lift before landing again
                    }
                    let (px, py) = map(c);
                    ts.down(id, px, py);
                    self.down.insert(id);
                }
                Phase::Motion if self.down.contains(&id) => {
                    let (px, py) = map(c);
                    ts.motion(id, px, py);
                }
                Phase::Motion => {}
                Phase::Up | Phase::Cancel => {
                    if self.down.remove(&id) {
                        if c.phase == Phase::Cancel && ts.version() >= 2 {
                            ts.cancel(id);
                        } else {
                            ts.up(id);
                        }
                    }
                }
            }
        }
        dev.device().frame(self.conn.serial(), now_us());
        self.flush();
        debug!(
            t_us,
            recv_us,
            inject_us = now_us(),
            ?contacts,
            "touch injected"
        );
    }

    fn release_all(&mut self) {
        let Some(dev) = self.emulating.take() else {
            return;
        };
        if let Some(ts) = dev.interface::<ei::Touchscreen>() {
            for id in self.down.drain() {
                ts.up(id);
            }
            dev.device().frame(self.conn.serial(), now_us());
        }
        dev.device().stop_emulating(self.conn.serial());
        self.flush();
    }
}

enum Step {
    Cmd(Option<Cmd>),
    Event(Option<std::result::Result<EiEvent, reis::Error>>),
}

async fn task(store: Store, mut rx: UnboundedReceiver<Cmd>) {
    let mut eis: Option<Eis> = None;
    loop {
        let step = tokio::select! {
            c = rx.recv() => Step::Cmd(c),
            e = async {
                match eis.as_mut() {
                    Some(e) => e.events.next().await,
                    None => std::future::pending().await,
                }
            } => Step::Event(e),
        };
        match step {
            Step::Cmd(None) => return,
            Step::Cmd(Some(Cmd::SessionStart)) => {
                if eis.is_none() {
                    match Eis::connect(&store).await {
                        Ok(e) => eis = Some(e),
                        Err(e) => warn!("touch input unavailable: {e}"),
                    }
                }
            }
            Step::Cmd(Some(Cmd::Touch(t_us, recv_us, c))) => {
                if let Some(e) = eis.as_mut() {
                    e.touch(t_us, recv_us, &c);
                }
            }
            Step::Cmd(Some(Cmd::SessionEnd)) => {
                if let Some(e) = eis.as_mut() {
                    e.release_all();
                }
            }
            Step::Event(Some(Ok(ev))) => {
                if let EiEvent::Disconnected(_) = ev {
                    warn!("EIS disconnected; touch reconnects with the next session");
                    eis = None;
                } else if let Some(e) = eis.as_mut() {
                    e.handle(ev);
                }
            }
            Step::Event(Some(Err(err))) => {
                warn!("EIS error: {err}; touch reconnects with the next session");
                eis = None;
            }
            Step::Event(None) => {
                warn!("EIS connection closed; touch reconnects with the next session");
                eis = None;
            }
        }
    }
}
