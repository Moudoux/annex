//! The connection thread (M3 step 4, PLAN 4.4): finds the PC, pairs, streams, and starts
//! over when the stream ends, telling the window which status screen to show.
//!
//! ```text
//! SEARCHING -beacon-> connect -> PAIRING (new PC) -> CONNECTED -first frame-> video
//!     ^                  |  Bye(Busy): BUSY, again after 2 s
//!     |                  |  Bye(Rejected): REJECTED until a tap (annexd ignores us until it restarts)
//!     |                  |  Bye(Version / Failed): FAILED, again after 5 s
//!     +-- lost (annexd closed, Bye, 3 s silence: PC asleep) <-- video
//! ```
//!
//! Each session gets its own control and receive threads and stop flag; the decode thread
//! and the window outlive sessions, so a reconnect costs no new buffers. A retry after
//! Busy/Failed keeps that screen while the PC is still in sight, so it doesn't flicker.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use annex_keys::Store;
use annex_proto::control::{ByeReason, Message};
use annex_proto::noise::Keypair;
use tracing::{info, warn};

use crate::clock::now_us;
use crate::decode::worker::DisplayTx;
use crate::display::ToDisplay;
use crate::net::receive::{Counters, Job};
use crate::net::{self, ClockSync, ConnectError, Session};
use crate::status::Screen;
use crate::summary;
use crate::{Error, Shared};

/// After Busy: annexd frees a dead session after 3 s of silence (ours, after a Wi-Fi drop or
/// the PC's sleep).
const BUSY_RETRY: Duration = Duration::from_secs(2);
const FAILED_RETRY: Duration = Duration::from_secs(5);
/// After a connection error that isn't a refusal (the PC went away mid-handshake).
const ERROR_RETRY: Duration = Duration::from_secs(1);
/// annexd's pairing question times out after 60 s; a Bye(Rejected) this long after
/// PairPending is that timeout (annexd sends the same Bye for both).
const PAIRING_TIMED_OUT: Duration = Duration::from_secs(59);
/// A retry keeps the Busy/Failed screen this long before showing "searching" again.
const KEEP_SCREEN: Duration = Duration::from_secs(3);

/// Where screens go: the window, and the log.
pub struct Ui {
    tx: Option<DisplayTx>,
    last: Option<Screen>,
}

impl Ui {
    pub fn new(tx: Option<DisplayTx>) -> Self {
        Self { tx, last: None }
    }

    fn show(&mut self, s: Screen) {
        if self.last.as_ref() == Some(&s) {
            return;
        }
        info!("screen: {}", s.summary());
        if let Some(tx) = &self.tx {
            let _ = tx.send(ToDisplay::Status(s.clone()));
        }
        self.last = Some(s);
    }

    /// Frames of session `generation` may be shown (after "Connected").
    fn video(&mut self, generation: u64) {
        self.last = None;
        if let Some(tx) = &self.tx {
            let _ = tx.send(ToDisplay::Video(generation));
        }
    }
}

/// The ended session's summary line. Frames of it the display still presents are left out
/// (the totals now belong to no session).
fn log_summary(shared: &Shared, generation: u64) {
    let totals = std::mem::take(&mut *shared.summary.lock().unwrap());
    // The receive thread has ended: its last published counters (at most 50 ms old) stay
    // until the next session starts. None published (a session shorter than that): zeros.
    let c = *shared.recv.lock().unwrap();
    let c = if c.session == generation {
        c
    } else {
        Counters::default()
    };
    info!("{}", summary::line(&totals, &c, now_us()));
}

/// Sleep `d` unless the app stops first (then `false`).
fn pause(shared: &Shared, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if shared.stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(
            Duration::from_millis(100).min(until.saturating_duration_since(Instant::now())),
        );
    }
    !shared.stop.load(Ordering::Acquire)
}

/// Run until the app stops.
pub fn run(
    store: &Store,
    keys: &Keypair,
    shared: &Arc<Shared>,
    jobs: SyncSender<Job>,
    ui: &mut Ui,
) {
    // The PC whose stream was lost (the searching screen says "Reconnecting to ...").
    let mut lost: Option<String> = None;
    // Retrying after Busy/Failed: keep that screen a while.
    let mut retrying = false;
    // The last refusal was a pairing timeout (a retry is refused at once, without asking).
    let mut timed_out = false;
    while !shared.stop.load(Ordering::Acquire) {
        let searching = Screen::Searching { pc: lost.clone() };
        let slow_after = if retrying {
            KEEP_SCREEN
        } else {
            Duration::ZERO
        };
        let found = net::discover(store, &shared.stop, slow_after, &mut || {
            ui.show(searching.clone())
        });
        let pc = match found {
            Ok(Some(pc)) => pc,
            Ok(None) => break,
            Err(e) => {
                warn!("discovery: {e}");
                ui.show(Screen::Searching { pc: lost.clone() });
                if !pause(shared, ERROR_RETRY) {
                    break;
                }
                continue;
            }
        };
        retrying = false;
        let name = pc.name.clone();
        let r = net::connect(&pc, store, keys, &shared.stop, &mut |code| {
            ui.show(Screen::Pairing {
                pc: name.clone(),
                code,
            })
        });
        match r {
            Ok(s) => {
                ui.show(Screen::Connected { pc: name.clone() });
                let generation = shared.session.fetch_add(1, Ordering::AcqRel) + 1;
                *shared.summary.lock().unwrap() = summary::Totals::new(generation, now_us());
                ui.video(generation);
                let t = Instant::now();
                let end = run_session(s, generation, shared, &jobs);
                info!(
                    "session {generation} ended after {:.1} s: {end}",
                    t.elapsed().as_secs_f64()
                );
                log_summary(shared, generation);
                lost = Some(name);
            }
            Err(ConnectError::Stopped) => break,
            Err(ConnectError::Refused { reason, pairing }) => {
                info!("annexd refused: {reason:?}");
                let (screen, wait) = match reason {
                    ByeReason::Busy => (Screen::Busy { pc: name }, BUSY_RETRY),
                    ByeReason::Rejected => {
                        if let Some(p) = pairing {
                            timed_out = p >= PAIRING_TIMED_OUT;
                        }
                        ui.show(Screen::Rejected {
                            pc: name,
                            timed_out,
                        });
                        if !wait_for_tap(shared) {
                            break;
                        }
                        info!("tapped: trying again");
                        lost = None;
                        continue;
                    }
                    ByeReason::Version => (
                        Screen::Failed {
                            pc: name,
                            why: "annex and annexd are different versions: update both.".into(),
                        },
                        FAILED_RETRY,
                    ),
                    ByeReason::Failed => (
                        Screen::Failed {
                            pc: name,
                            why: "The PC couldn't start the stream. Trying again\u{2026}".into(),
                        },
                        FAILED_RETRY,
                    ),
                    ByeReason::Normal => (Screen::Searching { pc: lost.clone() }, ERROR_RETRY),
                };
                ui.show(screen);
                retrying = true;
                if !pause(shared, wait) {
                    break;
                }
            }
            Err(ConnectError::Other(e)) => {
                warn!("connecting to {}: {e}", pc.addr);
                ui.show(Screen::Searching { pc: lost.clone() });
                if !pause(shared, ERROR_RETRY) {
                    break;
                }
            }
        }
    }
}

/// Wait for a tap on the Rejected screen (`false`: the app stops).
fn wait_for_tap(shared: &Shared) -> bool {
    shared.retry.store(false, Ordering::Release);
    while !shared.stop.load(Ordering::Acquire) {
        if shared.retry.swap(false, Ordering::AcqRel) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Stream one session until it ends; returns why.
fn run_session(
    s: Session,
    generation: u64,
    shared: &Arc<Shared>,
    jobs: &SyncSender<Job>,
) -> String {
    *shared.clock.lock().unwrap() = ClockSync::default();
    shared.decoder_needs_key.store(false, Ordering::Release);
    let stop = Arc::new(AtomicBool::new(false));
    let control = s.control.clone();
    *shared.control.lock().unwrap() = Some(control.clone());

    let threads = (|| -> Result<_, Error> {
        let (mut tcp, mut frames, mut opener) = s.reader;
        let tcp_probe = tcp.try_clone()?;
        let control_thread: JoinHandle<String> = {
            let (shared, stop, link) = (shared.clone(), stop.clone(), s.link.clone());
            std::thread::Builder::new()
                .name("control".into())
                .spawn(move || {
                    let why = loop {
                        let msg = match frames.next(&mut tcp) {
                            Ok(Some(b)) => opener.open(&link, &b).map_err(Error::from),
                            Ok(None) => Err("annexd silent for 3 s".into()),
                            Err(e) => Err(e),
                        };
                        match msg {
                            Ok(Message::Pong { t_us, pc_us }) => {
                                shared.clock.lock().unwrap().pong(t_us, pc_us, now_us());
                            }
                            Ok(Message::Bye { reason }) => {
                                break format!("annexd said bye: {reason:?}");
                            }
                            Ok(other) => warn!("unexpected message: {other:?}"),
                            Err(e) => break format!("control channel: {e}"),
                        }
                    };
                    stop.store(true, Ordering::Release);
                    why
                })?
        };
        let receive_thread: JoinHandle<String> = {
            let (shared, stop, jobs) = (shared.clone(), stop.clone(), jobs.clone());
            let (udp, session, link, control) = (s.udp, s.session, s.link, s.control);
            std::thread::Builder::new()
                .name("receive".into())
                .spawn(move || {
                    let r = net::receive::run(
                        udp, session, generation, &stop, link, control, tcp_probe, &shared, jobs,
                    );
                    stop.store(true, Ordering::Release);
                    match r {
                        Ok(()) => String::new(),
                        Err(e) => format!("receive: {e}"),
                    }
                })?
        };
        Ok((control_thread, receive_thread))
    })();
    let (control_thread, receive_thread) = match threads {
        Ok(t) => t,
        Err(e) => {
            *shared.control.lock().unwrap() = None;
            control.shutdown();
            return format!("starting the session: {e}");
        }
    };

    while !stop.load(Ordering::Acquire) && !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, Ordering::Release);
    let quitting = shared.stop.load(Ordering::Acquire);
    *shared.control.lock().unwrap() = None;
    if quitting {
        control.send(Message::Bye {
            reason: ByeReason::Normal,
        });
    }
    control.shutdown();
    let mut why = control_thread
        .join()
        .unwrap_or_else(|_| "control thread panicked".into());
    let r = receive_thread
        .join()
        .unwrap_or_else(|_| "receive thread panicked".into());
    if quitting {
        why = "annex quits".into();
    } else if !r.is_empty() {
        why = format!("{r} ({why})");
    }
    why
}
