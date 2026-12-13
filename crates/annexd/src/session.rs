//! One viewer's control connection (TCP, PLAN 4.1/4.2):
//! Noise handshake -> busy check -> Hello -> pairing if the key is new -> Welcome, then
//! pings, keyframe requests, touch and Bye, all encrypted.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use annex_keys::{PublicKey, Store};
use annex_proto::control::{self, ByeReason, Message};
use annex_proto::noise::{ControlOpener, ControlSealer, Keypair, Link, Responder, handshake_frame};
use annex_proto::{HEIGHT, PROTOCOL_VERSION, WIDTH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::watch;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::Result;
use crate::clock::now_us;
use crate::input::Input;
use crate::notify::Notifier;
use crate::pipeline::Pipeline;
use crate::status::{Live, Mode, Viewer};
use crate::wake::Asleep;

const TIMEOUT: Duration = Duration::from_micros(control::TIMEOUT_US);
/// How long the pairing question waits for the user (PLAN 4.1).
const PAIRING_TIMEOUT: Duration = Duration::from_secs(60);
const SLEEP_ANSWER: Duration = Duration::from_micros(control::SLEEP_ANSWER_US);

/// The user's answer to a pairing question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    /// Reject pressed, or the question dismissed.
    Reject,
    Timeout,
}

/// State shared by all connections.
pub struct Shared {
    pub keys: Keypair,
    pub store: Store,
    pub input: Input,
    /// One viewer (or pairing) at a time.
    busy: AtomicBool,
    /// Keys rejected (or not answered) since annexd started.
    ignored: Mutex<HashSet<PublicKey>>,
    notifier: Notifier,
    /// Leaves `On` when annexd is asked to stop (SIGTERM, Ctrl+C), the user disconnects or the
    /// PC goes to sleep.
    mode: watch::Receiver<Mode>,
    /// The device being served, for the tray.
    viewer: watch::Sender<Viewer>,
    /// The viewer that was told to sleep, until one connects again.
    pub asleep: Mutex<Option<Asleep>>,
}

impl Shared {
    pub fn new(
        keys: Keypair,
        store: Store,
        input: Input,
        mode: watch::Receiver<Mode>,
        viewer: watch::Sender<Viewer>,
    ) -> Self {
        Self {
            keys,
            store,
            input,
            busy: AtomicBool::new(false),
            ignored: Mutex::new(HashSet::new()),
            notifier: Notifier::default(),
            mode,
            viewer,
            asleep: Mutex::new(None),
        }
    }
}

/// Resolves when sessions must end. A dropped sender (annexd exiting) counts too.
async fn ended(mode: &mut watch::Receiver<Mode>) {
    let _ = mode.wait_for(|m| *m != Mode::On).await;
}

/// Says that nobody is connected when the session ends, however it ends.
struct ViewerGuard<'a>(&'a watch::Sender<Viewer>);

impl Drop for ViewerGuard<'_> {
    fn drop(&mut self) {
        self.0.send_replace(Viewer::None);
    }
}

/// Clears the busy flag when the session ends, however it ends.
struct BusyGuard<'a>(&'a AtomicBool);

impl<'a> BusyGuard<'a> {
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        // `then`, not `then_some`: a guard built eagerly and dropped on refusal would clear
        // the flag the running session holds (two sessions at once crashed NVIDIA's driver).
        (!flag.swap(true, Ordering::AcqRel)).then(|| Self(flag))
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Read one length-prefixed body. `Ok(None)` on a clean EOF before the prefix.
async fn read_body(r: &mut OwnedReadHalf) -> Result<Option<Vec<u8>>> {
    let mut prefix = [0; 2];
    match r.read_exact(&mut prefix).await {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut body = vec![0; control::body_len(prefix)?];
    r.read_exact(&mut body).await?;
    Ok(Some(body))
}

async fn handshake(
    rd: &mut OwnedReadHalf,
    wr: &mut OwnedWriteHalf,
    keys: &Keypair,
) -> Result<Link> {
    let m1 = read_body(rd).await?.ok_or("closed during the handshake")?;
    let (resp, m2) = Responder::start(keys, &m1)?;
    wr.write_all(&handshake_frame(&m2)).await?;
    let m3 = read_body(rd).await?.ok_or("closed during the handshake")?;
    Ok(resp.finish(&m3)?)
}

/// Reads and decrypts messages on its own task, so waiting for them is cancel-safe.
/// The channel closes on EOF; an error is the last item.
fn spawn_reader(mut rd: OwnedReadHalf, link: Arc<Link>) -> UnboundedReceiver<Result<Message>> {
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        let mut opener = ControlOpener::default();
        loop {
            let item = match read_body(&mut rd).await {
                Ok(Some(body)) => opener.open(&link, &body).map_err(Into::into),
                Ok(None) => return,
                Err(e) => Err(e),
            };
            let failed = item.is_err();
            if tx.send(item).is_err() || failed {
                return;
            }
        }
    });
    rx
}

struct Channel {
    wr: OwnedWriteHalf,
    link: Arc<Link>,
    sealer: ControlSealer,
    rx: UnboundedReceiver<Result<Message>>,
}

impl Channel {
    async fn send(&mut self, m: Message) -> Result<()> {
        let frame = self.sealer.frame(&self.link, &m)?;
        self.wr.write_all(&frame).await?;
        Ok(())
    }

    /// Next message; `Ok(None)` when the viewer closed. Errors after 3 s of silence.
    async fn recv(&mut self) -> Result<Option<Message>> {
        match timeout(TIMEOUT, self.rx.recv()).await {
            Err(_) => Err("viewer silent for 3 s".into()),
            Ok(None) => Ok(None),
            Ok(Some(r)) => r.map(Some),
        }
    }

    async fn bye(&mut self, reason: ByeReason) {
        let _ = self.send(Message::Bye { reason }).await;
    }
}

pub async fn run(stream: TcpStream, peer: SocketAddr, shared: Arc<Shared>) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut rd, mut wr) = stream.into_split();
    let link = timeout(TIMEOUT, handshake(&mut rd, &mut wr, &shared.keys))
        .await
        .map_err(|_| "handshake took over 3 s")?
        .map_err(|e| format!("handshake: {e}"))?;
    let link = Arc::new(link);
    let rx = spawn_reader(rd, link.clone());
    let mut ch = Channel {
        wr,
        link: link.clone(),
        sealer: ControlSealer::default(),
        rx,
    };

    let Some(_busy) = BusyGuard::take(&shared.busy) else {
        info!(%peer, "refused: another viewer is connected");
        ch.bye(ByeReason::Busy).await;
        return Ok(());
    };
    let _viewer = ViewerGuard(&shared.viewer);

    let hello = ch.recv().await?;
    let Some(Message::Hello {
        version,
        udp_port,
        name,
        wake_mac,
    }) = hello
    else {
        return Err(format!("expected Hello, got {hello:?}").into());
    };
    if version != PROTOCOL_VERSION {
        ch.bye(ByeReason::Version).await;
        return Err(format!("viewer speaks protocol {version}, annexd {PROTOCOL_VERSION}").into());
    }
    let name = if name.trim().is_empty() {
        peer.ip().to_string()
    } else {
        name
    };

    let key = *link.remote_key();
    match shared.store.find_peer(&key)? {
        Some(p) => info!(%peer, device = %p.name, "paired viewer"),
        None => {
            if shared.ignored.lock().unwrap().contains(&key) {
                ch.bye(ByeReason::Rejected).await;
                return Err(
                    format!("{name}: rejected earlier, ignored until annexd restarts").into(),
                );
            }
            match pair(&mut ch, &shared, &name, link.code()).await? {
                Decision::Accept => {
                    shared.store.add_peer(&key, &name)?;
                    info!(device = %name, "paired");
                }
                d => {
                    shared.ignored.lock().unwrap().insert(key);
                    ch.bye(ByeReason::Rejected).await;
                    return Err(format!(
                        "{name}: pairing {}; ignored until annexd restarts",
                        if d == Decision::Timeout {
                            "timed out"
                        } else {
                            "rejected"
                        }
                    )
                    .into());
                }
            }
        }
    }

    let viewer = Streamed {
        dest: SocketAddr::new(peer.ip(), udp_port),
        device: name,
        wake_mac,
    };
    stream_video(ch, viewer, link, &shared).await
}

/// The viewer a session streams to.
struct Streamed {
    /// Where its video goes.
    dest: SocketAddr,
    device: String,
    /// `None`: it can't be woken, so it isn't put to sleep either.
    wake_mac: Option<[u8; 6]>,
}

/// Ask the user about a new viewer; answer its pings meanwhile.
async fn pair(ch: &mut Channel, shared: &Shared, name: &str, code: u16) -> Result<Decision> {
    ch.send(Message::PairPending).await?;
    info!(device = %name, code = format_args!("{code:04}"), "new viewer: asking the user");
    shared.viewer.send_replace(Viewer::Pairing {
        device: name.to_owned(),
        code,
    });
    let mut mode = shared.mode.clone();
    let ask = shared.notifier.ask(name, code, PAIRING_TIMEOUT);
    tokio::pin!(ask);
    loop {
        tokio::select! {
            d = &mut ask => return d,
            _ = ended(&mut mode) => {
                ch.bye(ByeReason::Normal).await;
                return Err("connections turned off during pairing".into());
            }
            m = ch.recv() => match m? {
                None => return Err("viewer left during pairing".into()),
                Some(Message::Ping { t_us }) => {
                    ch.send(Message::Pong { t_us, pc_us: now_us() }).await?;
                }
                Some(Message::Bye { .. }) => return Err("viewer left during pairing".into()),
                Some(other) => warn!("unexpected message while pairing: {other:?}"),
            },
        }
    }
}

async fn stream_video(
    mut ch: Channel,
    viewer: Streamed,
    link: Arc<Link>,
    shared: &Shared,
) -> Result<()> {
    let mut mode = shared.mode.clone();
    if *mode.borrow() != Mode::On {
        // Turned off during the handshake: don't make a monitor appear and disappear.
        ch.bye(ByeReason::Normal).await;
        return Ok(());
    }
    let session = getrandom::u32()?;
    let Streamed {
        dest,
        device,
        wake_mac,
    } = viewer;
    let (failed_tx, mut failed_rx) = unbounded_channel();
    let live = Arc::new(Live::default());
    let counts = live.clone();
    let start = move || Pipeline::start(session, dest, link, counts, failed_tx);
    let pipeline = match tokio::task::spawn_blocking(start).await? {
        Ok(p) => p,
        Err(e) => {
            ch.bye(ByeReason::Failed).await;
            return Err(e);
        }
    };
    info!(session = format_args!("{session:08x}"), %dest, "streaming");
    // Ends the magic packets.
    let woken = shared.asleep.lock().unwrap().take();
    if let Some(t) = woken.and_then(|a| a.resumed) {
        let secs = t.elapsed().as_secs_f64();
        info!("the viewer is back {secs:.1} s after the PC");
    }
    shared.input.session_start();
    shared.viewer.send_replace(Viewer::Connected {
        device,
        since: Instant::now(),
        live,
    });
    let result: Result<()> = async {
        ch.send(Message::Welcome {
            session,
            width: WIDTH,
            height: HEIGHT,
        })
        .await?;
        loop {
            tokio::select! {
                m = ch.recv() => match m? {
                    None => return Ok(()),
                    Some(Message::Ping { t_us }) => {
                        ch.send(Message::Pong { t_us, pc_us: now_us() }).await?;
                    }
                    Some(Message::KeyframeRequest { last_good }) => {
                        let sent = pipeline.request_keyframe(last_good);
                        debug!(?last_good, sent, "keyframe request");
                    }
                    Some(Message::Nack { ranges }) => {
                        if !pipeline.nack(ranges) {
                            debug!("nack dropped: sender busy");
                        }
                    }
                    Some(Message::Touch { t_us, contacts }) => {
                        shared.input.touch(t_us, now_us(), contacts)
                    }
                    Some(Message::Bye { reason }) => {
                        debug!(?reason, "viewer said bye");
                        return Ok(());
                    }
                    Some(other) => warn!("unexpected message from viewer: {other:?}"),
                },
                Some(e) = failed_rx.recv() => {
                    ch.bye(ByeReason::Failed).await;
                    return Err(e.into());
                }
                _ = ended(&mut mode) => {
                    let sleeping = *mode.borrow() == Mode::Sleeping;
                    if sleeping && let Some(mac) = wake_mac {
                        let ip = dest.ip();
                        *shared.asleep.lock().unwrap() = Some(Asleep { ip, mac, resumed: None });
                        send_to_sleep(&mut ch).await;
                        return Ok(());
                    }
                    ch.bye(ByeReason::Normal).await;
                    info!("ending the session: told the viewer");
                    return Ok(());
                }
            }
        }
    }
    .await;
    shared.input.session_end();
    tokio::task::spawn_blocking(move || pipeline.stop()).await?;
    result
}

/// The PC is going to sleep: the viewer should too. An answer that doesn't come may only be
/// lost (the network goes down at the same time), so the viewer is woken later in any case;
/// that does nothing to one that is awake.
async fn send_to_sleep(ch: &mut Channel) {
    let t = Instant::now();
    let asked = async {
        ch.send(Message::Sleep).await?;
        loop {
            match ch.recv().await? {
                Some(Message::Sleeping) => return Ok(()),
                Some(_) => {} // pings, touch and NACKs on their way
                None => return Err(crate::Error::from("the viewer closed the connection")),
            }
        }
    };
    match timeout(SLEEP_ANSWER, asked).await {
        Ok(Ok(())) => info!(
            "the viewer goes to sleep too: answered in {:.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        ),
        Ok(Err(e)) => warn!("telling the viewer to sleep: {e}"),
        Err(_) => warn!("told the viewer to sleep, no answer within {SLEEP_ANSWER:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_take_leaves_the_flag_set() {
        let flag = AtomicBool::new(false);
        let held = BusyGuard::take(&flag);
        assert!(held.is_some());
        assert!(BusyGuard::take(&flag).is_none());
        assert!(
            flag.load(Ordering::Acquire),
            "a refusal must not free the session"
        );
        drop(held);
        assert!(!flag.load(Ordering::Acquire));
        assert!(BusyGuard::take(&flag).is_some());
    }
}
