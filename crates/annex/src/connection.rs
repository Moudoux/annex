//! The connection thread (M3 step 4, PLAN 4.4): finds the PC, pairs, streams, and starts
//! over when the stream ends, telling the window which status screen to show.
//!
//! ```text
//! SEARCHING -several PCs-> CHOOSE -tap-> CONNECTING
//! SEARCHING -one PC-> connect -> PAIRING (new PC) -> CONNECTED -first frame-> video
//!     ^                  |  Bye(Busy): BUSY, again after 2 s
//!     |                  |  Bye(Rejected): REJECTED until a tap (annexd ignores us until it restarts)
//!     |                  |  Bye(Version / Failed): FAILED, again after 5 s
//!     +-- lost (annexd closed, Bye, 3 s silence: PC asleep) <-- video
//! ```
//!
//! A PC that goes to sleep says so first (`Message::Sleep`): we answer and suspend too
//! ([`crate::sleep`]); annexd ends the session and wakes us when the PC is back.
//!
//! Each session gets its own control and receive threads and stop flag; the decode thread
//! and the window outlive sessions, so a reconnect costs no new buffers. A retry after
//! Busy/Failed keeps that screen while the PC is still in sight, so it doesn't flicker.
//!
//! With several PCs running annexd the user chooses ([`net::discover`]). A lost stream, or a
//! PC that is busy or failed, sticks to that PC for [`STICK_FOR`] before any other is
//! considered, so restarting annexd never asks; a tap on Reconnecting/Busy/Failed ends that at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use annex_keys::{PublicKey, Store};
use annex_proto::control::{ByeReason, Message};
use annex_proto::noise::Keypair;
use tracing::{info, warn};

use crate::clock::now_us;
use crate::decode::worker::DisplayTx;
use crate::display::ToDisplay;
use crate::net::discover::{DIRECT_EVERY, Event, Search, Target, discover};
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
/// Only the PC just streamed from (or tried) is taken for this long; then any PC is.
const STICK_FOR: Duration = Duration::from_secs(10);
/// The same after going to sleep with the PC (this clock stands still while we sleep). If we
/// wake without it, because the Wi-Fi dropped us, rtshell waits up to 30 min for the Wi-Fi with
/// the screen off: another PC in sight must not take us then, the one that sleeps couldn't
/// wake us any more. A tap ends it.
const STICK_AFTER_SLEEP: Duration = Duration::from_secs(35 * 60);
/// PCs remembered for direct tries.
const MAX_RECENT: usize = 4;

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

/// Where the addresses and public keys of the last PCs are kept between runs (nothing
/// secret: a cache; a missing or stale one only costs the direct tries).
fn last_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".cache")))?;
    Some(base.join("annex").join("last-pc"))
}

fn load_recent() -> Vec<Target> {
    last_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| parse_recent(&t))
        .unwrap_or_default()
}

fn save_recent(recent: &[Target]) {
    let Some(path) = last_path() else { return };
    let r = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, format_recent(recent)));
    if let Err(e) = r {
        warn!("saving {}: {e}", path.display());
    }
}

/// One PC per line, latest first: `ADDR:PORT HEXKEY`.
fn format_recent(recent: &[Target]) -> String {
    let line = |t: &Target| {
        let hex: String = t.key.iter().map(|b| format!("{b:02x}")).collect();
        format!("{} {hex}\n", t.addr)
    };
    recent.iter().map(line).collect()
}

fn parse_recent(text: &str) -> Vec<Target> {
    let targets = text.lines().filter_map(parse_target);
    targets.take(MAX_RECENT).collect()
}

fn parse_target(line: &str) -> Option<Target> {
    let (addr, hex) = line.trim().split_once(' ')?;
    let addr = addr.parse().ok()?;
    let mut key = [0u8; annex_proto::noise::KEY_LEN];
    if hex.len() != key.len() * 2 {
        return None;
    }
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(Target { addr, key })
}

/// `t` first, its older entry gone. Returns whether anything changed.
fn remember(recent: &mut Vec<Target>, t: Target) -> bool {
    if recent.first() == Some(&t) {
        return false;
    }
    recent.retain(|r| r.key != t.key);
    recent.insert(0, t);
    recent.truncate(MAX_RECENT);
    true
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

/// Sleep `d`, less if the user taps to try again; `false` if the app stops.
fn pause(shared: &Shared, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if shared.stop.load(Ordering::Acquire) {
            return false;
        }
        if shared.retry.load(Ordering::Acquire) {
            return true; // discovery takes the tap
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
    // The PCs streamed from, latest first (from earlier runs too): tried directly.
    let mut recent = load_recent();
    // The PC to stick to, and until when.
    let mut prefer: Option<(PublicKey, Instant)> = None;
    // The PC the user chose, until it streams.
    let mut chosen: Option<PublicKey> = None;
    // Retrying after Busy/Failed: keep that screen a while.
    let mut retrying = false;
    // The last refusal was a pairing timeout (a retry is refused at once, without asking).
    let mut timed_out = false;
    while !shared.stop.load(Ordering::Acquire) {
        let slow_after = if retrying {
            KEEP_SCREEN
        } else {
            Duration::ZERO
        };
        let search = Search {
            store,
            stop: &shared.stop,
            recent: &recent,
            prefer,
            slow_after,
            retry: &shared.retry,
            can_ask: ui.tx.is_some(),
        };
        let mut asked = false;
        let found = discover(
            &search,
            &mut |e| match e {
                Event::Searching => {
                    asked = false;
                    ui.show(Screen::Searching { pc: lost.clone() });
                }
                Event::AnyPc => {
                    // Forget the lost PC here too, or the next search would stick to it again.
                    lost = None;
                    prefer = None;
                    chosen = None;
                    ui.show(Screen::Searching { pc: None });
                }
                Event::Choose(pcs) => {
                    asked = true;
                    ui.show(Screen::Choose { pcs });
                }
            },
            &mut || shared.chosen.lock().unwrap().take(),
        );
        let mut pc = match found {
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
        if asked {
            chosen = pc.key;
            ui.show(Screen::Connecting { pc: name.clone() });
        }
        // Stick only to a PC the user chose or whose stream was lost: one merely in sight may
        // always fail, and must not keep the others out. Errors don't extend the time.
        if (asked || lost.is_some())
            && let Some(key) = pc.key
            && prefer.is_none_or(|(k, until)| k != key || Instant::now() >= until)
        {
            prefer = Some((key, Instant::now() + STICK_FOR));
        }
        let r = net::connect(&mut pc, store, keys, &shared.stop, &mut |code| {
            ui.show(Screen::Pairing {
                pc: name.clone(),
                code,
            })
        });
        match r {
            Ok(s) => {
                ui.show(Screen::Connected { pc: name.clone() });
                let target = Target {
                    addr: pc.addr,
                    key: *s.link.remote_key(),
                };
                if remember(&mut recent, target) {
                    save_recent(&recent);
                }
                // A tap that came too late for discovery must not count after this session.
                shared.retry.store(false, Ordering::Release);
                let generation = shared.session.fetch_add(1, Ordering::AcqRel) + 1;
                *shared.summary.lock().unwrap() = summary::Totals::new(generation, now_us());
                ui.video(generation);
                let t = Instant::now();
                let (end, slept) = run_session(s, generation, shared, &jobs);
                info!(
                    "session {generation} ended after {:.1} s: {end}",
                    t.elapsed().as_secs_f64()
                );
                log_summary(shared, generation);
                lost = Some(name);
                chosen = None;
                let stick = if slept { STICK_AFTER_SLEEP } else { STICK_FOR };
                prefer = Some((target.key, Instant::now() + stick));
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
                        prefer = None;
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
                shared.retry.store(false, Ordering::Release);
                ui.show(screen);
                retrying = true;
                if !pause(shared, wait) {
                    break;
                }
                prefer = pc.key.map(|k| (k, Instant::now() + STICK_FOR));
            }
            Err(ConnectError::Other(e)) => {
                warn!("connecting to {}: {e}", pc.addr);
                // Most likely annexd restarting (the old one closing). A PC that is tried
                // directly is tried every 250 ms anyway: no point waiting longer.
                let wait = if recent.iter().any(|t| Some(t.key) == pc.key) {
                    DIRECT_EVERY
                } else {
                    ERROR_RETRY
                };
                if chosen.is_some() && chosen == pc.key {
                    ui.show(Screen::Failed {
                        pc: name,
                        why: "It didn't answer. Trying again\u{2026}".into(),
                    });
                    retrying = true;
                } else {
                    ui.show(Screen::Searching { pc: lost.clone() });
                }
                if !pause(shared, wait) {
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

/// Stream one session until it ends; returns why, and whether the PC told us to sleep.
fn run_session(
    s: Session,
    generation: u64,
    shared: &Arc<Shared>,
    jobs: &SyncSender<Job>,
) -> (String, bool) {
    *shared.clock.lock().unwrap() = ClockSync::default();
    shared.decoder_needs_key.store(false, Ordering::Release);
    let stop = Arc::new(AtomicBool::new(false));
    let slept = Arc::new(AtomicBool::new(false));
    let control = s.control.clone();
    *shared.control.lock().unwrap() = Some(control.clone());

    let threads = (|| -> Result<_, Error> {
        let (mut tcp, mut frames, mut opener) = s.reader;
        let tcp_probe = tcp.try_clone()?;
        let control_thread: JoinHandle<String> = {
            let (shared, stop, link) = (shared.clone(), stop.clone(), s.link.clone());
            let (slept, control) = (slept.clone(), control.clone());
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
                            Ok(Message::Sleep) => {
                                // The answer first: the network goes down with us. Once per
                                // session, whatever the PC sends.
                                control.send(Message::Sleeping);
                                if !slept.swap(true, Ordering::AcqRel) {
                                    crate::sleep::suspend();
                                }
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
            return (format!("starting the session: {e}"), false);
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
    (why, slept.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(n: u8) -> Target {
        Target {
            addr: format!("192.168.1.{n}:47801").parse().unwrap(),
            key: std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(n)),
        }
    }

    #[test]
    fn recent_pcs_round_trip() {
        let v = vec![target(10), target(11)];
        let text = format_recent(&v);
        assert_eq!(parse_recent(&text), v);
        // One line is what older versions wrote; bad lines are skipped.
        assert_eq!(parse_recent(text.lines().next().unwrap()), v[..1]);
        assert_eq!(parse_recent(&format!("192.168.1.9:1 abcd\n{text}")), v);
        assert_eq!(parse_recent("garbage"), []);
        assert_eq!(parse_recent(""), []);
    }

    #[test]
    fn the_latest_pc_comes_first() {
        let mut v = Vec::new();
        assert!(remember(&mut v, target(1)));
        assert!(!remember(&mut v, target(1)));
        assert!(remember(&mut v, target(2)));
        assert!(remember(&mut v, target(1)));
        assert_eq!(v, [target(1), target(2)]);
        // A new address replaces the old one.
        let moved = Target {
            addr: target(9).addr,
            ..target(1)
        };
        assert!(remember(&mut v, moved));
        assert_eq!(v, [moved, target(2)]);
        for n in 3..9 {
            remember(&mut v, target(n));
        }
        assert_eq!(v.len(), MAX_RECENT);
    }
}
