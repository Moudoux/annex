//! annex: the Surface RT app (M3, PLAN 4.4). Finds annexd, pairs, decodes the stream on
//! tegra_vde and shows it under rtshell; touch goes back to the PC.
//!
//! Built step by step (PLAN 7, M3 and M4):
//! - `annex [--stats] [--seconds N] [--trace FILE] [--headless] [--verify DIR]`: discover annexd (or
//!   `ANNEX_PC=host[:port]`), pair (the code is logged; accept on the PC), receive, decode on
//!   tegra_vde, show fullscreen under rtshell ([`display`]), and log statistics every 5 s and
//!   every loss burst, and a summary line per session ([`summary`]). `--stats`: the 5-second
//!   statistics also in the journal (started from Home). `--trace FILE`: one CSV line per frame (timeline and fate).
//!   `--headless`: no window (step 1). Debug: `--mailbox` (the default presentation before
//!   2026-12-12, instead of [`elastic`]); `--fifo` / `--scheduler`: a timer-driven policy
//!   ([`fifo`], or the adaptive playout delay [`pacing`]); env
//!   `ANNEX_MARGIN_MS` (how long before its vblank they commit), `ANNEX_PLAYOUT_MS` (with
//!   `--scheduler`: a fixed playout delay D). `--no-circles`: no touch circles. `--verify DIR`:
//!   see [`verify`].
//! - `annex --bench-crypto [DATAGRAMS]`: cost of the Noise transport on this CPU (step 0).
//! - `annex --replay TRACE [--playout-ms D] [--margin-ms M]`: the playout scheduler on a
//!   recorded trace, offline ([`replay`]).
//!
//! Threads: main (Wayland window and status screens; headless: statistics), `connection`
//! (discovery, pairing, reconnects: [`connection`]), per session `control` (Pong, Bye) and
//! `receive` (UDP, decrypt, reassembly, NACK, keyframe requests), `decode` (tegra_vde, for
//! the whole run), `stats`. Plain threads and calloop, no async runtime.
//!
//! Logs go to stderr; started from rtshell's Home (stderr is rtshell's log file, not a
//! terminal, and not over SSH) to the journal, without the 5-second statistics unless
//! `--stats` or `ANNEX_LOG` asks for them (target `annex::stats`); session summaries always.
//! Key store: `~/.local/state/annex/` (`ANNEX_STATE_DIR` to act as a new device).

mod bench;
mod circles;
mod clock;
mod connection;
mod decode;
mod display;
mod elastic;
mod fifo;
mod net;
mod pacing;
mod replay;
mod sleep;
mod stats;
mod status;
mod summary;
mod touch;
mod verify;

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use annex_keys::Store;
use tracing::{error, info};

use decode::worker::DecodeStats;
use display::{Display, DisplayStats};
use net::ClockSync;
use net::receive::Counters;
use stats::{ms, pct};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T, E = Error> = std::result::Result<T, E>;

const STATS_EVERY: Duration = Duration::from_secs(5);
/// Frames queued for the decode thread at most (~530 ms at 60 fps). Wi-Fi can hold back
/// datagrams for hundreds of ms and then deliver them at once; decoding (~8 ms a frame)
/// catches up, where dropping a frame would cost a keyframe.
const DECODE_QUEUE: usize = 32;

/// State the threads share.
#[derive(Default)]
pub struct Shared {
    pub stop: AtomicBool,
    pub clock: Mutex<ClockSync>,
    pub recv: Mutex<Counters>,
    pub dec: Mutex<DecodeStats>,
    /// The decode thread can't go on without a keyframe.
    pub decoder_needs_key: AtomicBool,
    /// Capture buffers the display holds (bit `i` = buffer `i`): not decoded into.
    pub held: Mutex<u32>,
    /// Signalled when the display lets go of a buffer.
    pub released: Condvar,
    /// The control channel while a session runs (the window sends touch frames on it).
    pub control: Mutex<Option<net::Control>>,
    /// The current session's number (annex's own count from 1; frames carry it).
    pub session: AtomicU64,
    /// A tap on a status screen that offers to try again (Rejected, Busy, Failed).
    pub retry: AtomicBool,
    /// The PC tapped on the Choose screen.
    pub chosen: Mutex<Option<annex_keys::PublicKey>>,
    /// The current session's display totals for its summary line ([`summary`]).
    pub summary: Mutex<summary::Totals>,
}

impl Shared {
    pub fn hold(&self, buffer: usize) {
        *self.held.lock().unwrap() |= 1 << buffer;
    }

    pub fn release(&self, buffer: usize) {
        *self.held.lock().unwrap() &= !(1 << buffer);
        self.released.notify_one();
    }
}

struct Args {
    seconds: Option<u64>,
    verify: Option<PathBuf>,
    trace: Option<PathBuf>,
    headless: bool,
    no_circles: bool,
    scheduler: bool,
    fifo: bool,
    mailbox: bool,
}

const USAGE: &str = "usage: annex [--stats] [--seconds N] [--trace FILE] [--headless | --mailbox | --fifo | --scheduler] [--no-circles] [--verify DIR] | \
                     annex --bench-crypto [DATAGRAMS] | \
                     annex --replay TRACE [--margin-ms M] [--depth N] [--trim-s S] | \
                     annex --replay TRACE --scheduler [--margin-ms M] [--playout-ms D] [--budget N] \
                     [--attack-after N] [--attack-s S] [--decay-s S] [--guard-ms G]";

fn parse_args() -> Result<Args> {
    let mut args = Args {
        seconds: None,
        verify: None,
        trace: None,
        headless: false,
        no_circles: false,
        scheduler: false,
        fifo: false,
        mailbox: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--seconds" => {
                args.seconds = Some(it.next().ok_or("--seconds needs a value")?.parse()?)
            }
            "--verify" => args.verify = Some(it.next().ok_or("--verify needs a directory")?.into()),
            "--trace" => args.trace = Some(it.next().ok_or("--trace needs a file")?.into()),
            "--headless" => args.headless = true,
            // Read by `init_logging` (before the arguments are parsed).
            "--stats" => {}
            "--no-circles" => args.no_circles = true,
            "--scheduler" => args.scheduler = true,
            "--fifo" => args.fifo = true,
            "--mailbox" => args.mailbox = true,
            "--replay" => {
                let path = it.next().ok_or("--replay needs a trace")?;
                let mut sched = pacing::Config::default();
                let mut fifo = fifo::Config::default();
                let mut scheduler = false;
                while let Some(o) = it.next() {
                    if o == "--scheduler" {
                        scheduler = true;
                        continue;
                    }
                    let v: f64 = it.next().ok_or("option needs a value")?.parse()?;
                    match o.as_str() {
                        "--margin-ms" => {
                            sched.margin_us = (v * 1000.0) as u64;
                            fifo.margin_us = sched.margin_us;
                        }
                        "--depth" => fifo.depth = v as usize,
                        "--trim-s" => fifo.trim_after_us = (v * 1e6) as u64,
                        "--playout-ms" => sched.fixed_delay_us = Some((v * 1000.0) as u64),
                        "--budget" => sched.decay_budget = v as usize,
                        "--attack-after" => sched.attack_after = v as u32,
                        "--attack-s" => sched.attack_window_us = (v * 1e6) as u64,
                        "--decay-s" => sched.decay_window_us = (v * 1e6) as u64,
                        "--guard-ms" => sched.decay_guard_us = (v * 1000.0) as u64,
                        _ => return Err(format!("unknown replay option {o}").into()),
                    }
                }
                if scheduler {
                    replay::run(
                        &path,
                        pacing::Pacer::new(sched),
                        &format!("scheduler {sched:?}"),
                    )?;
                } else {
                    replay::run(&path, fifo::Fifo::new(fifo), &format!("fifo {fifo:?}"))?;
                }
                std::process::exit(0);
            }
            "--bench-crypto" => {
                let n = it.next().map(|s| s.parse()).transpose()?.unwrap_or(10_000);
                bench::run(n);
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}").into()),
        }
    }
    Ok(args)
}

/// `--stats`: the 5-second statistics also when logging to the journal.
fn stats_flag() -> bool {
    std::env::args().skip(1).any(|a| a == "--stats")
}

/// Started from rtshell's Home rather than a terminal or SSH: log to the journal.
fn log_to_journal() -> bool {
    use std::io::IsTerminal;
    !std::io::stderr().is_terminal() && std::env::var_os("SSH_CONNECTION").is_none()
}

fn init_logging() {
    use tracing_subscriber::prelude::*;
    let env = tracing_subscriber::EnvFilter::try_from_env("ANNEX_LOG").ok();
    if log_to_journal()
        && let Ok(journald) = tracing_journald::layer()
    {
        let default = if stats_flag() {
            "info"
        } else {
            "info,annex::stats=off"
        };
        let filter = env.unwrap_or_else(|| tracing_subscriber::EnvFilter::new(default));
        tracing_subscriber::registry()
            .with(filter)
            .with(journald.with_syslog_identifier("annex".into()))
            .init();
    } else {
        let filter = env.unwrap_or_else(|| tracing_subscriber::EnvFilter::new("info"));
        tracing_subscriber::registry()
            .with(filter)
            .with(tracing_subscriber::fmt::layer().with_target(false))
            .init();
    }
}

fn main() {
    clock::mark_launch();
    init_logging();
    if let Err(e) = run() {
        error!("{e}");
        std::process::exit(1);
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<std::thread::JoinHandle<()>> {
    Ok(std::thread::Builder::new().name(name.into()).spawn(f)?)
}

/// SIGTERM (session end, `kill`) and SIGINT (Ctrl+C over SSH) quit like closing the window:
/// Bye to annexd, the session summary. Blocked in every thread (set before any is spawned)
/// and taken by one that waits for them, so no blocking call sees EINTR.
fn quit_on_signals(shared: &Arc<Shared>) -> Result<()> {
    use nix::sys::signal::{SigSet, Signal};
    let mut set = SigSet::empty();
    set.add(Signal::SIGTERM);
    set.add(Signal::SIGINT);
    set.thread_block()?;
    let shared = shared.clone();
    // Never joined: it waits until a signal comes, or the process ends.
    spawn("signals", move || {
        if let Ok(sig) = set.wait() {
            info!("{sig}: quitting");
            shared.stop.store(true, Ordering::Release);
        }
    })?;
    Ok(())
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let shared = Arc::new(Shared::default());
    quit_on_signals(&shared)?;
    // The window first: without a compositor that can show the video there's no point.
    let display = if args.headless {
        None
    } else {
        let env_ms = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse::<f64>().ok())
                .map(|ms| (ms * 1000.0) as u64)
        };
        let policy: Option<Box<dyn pacing::Present>> = if args.scheduler {
            let d = pacing::Config::default();
            Some(Box::new(pacing::Pacer::new(pacing::Config {
                fixed_delay_us: env_ms("ANNEX_PLAYOUT_MS"),
                margin_us: env_ms("ANNEX_MARGIN_MS").unwrap_or(d.margin_us),
                ..d
            })))
        } else if args.fifo {
            let d = fifo::Config::default();
            Some(Box::new(fifo::Fifo::new(fifo::Config {
                margin_us: env_ms("ANNEX_MARGIN_MS").unwrap_or(d.margin_us),
                ..d
            })))
        } else {
            None
        };
        Some(Display::new(
            shared.clone(),
            args.trace.as_deref(),
            policy,
            args.mailbox,
            !args.no_circles,
        )?)
    };
    let store = Store::open("annex").map_err(|e| format!("key store: {e}"))?;
    let keys = store
        .keypair()
        .map_err(|e| format!("static key in {}: {e}", store.dir().display()))?;

    let (display, display_tx) = display.unzip();
    let (tx, rx) = std::sync::mpsc::sync_channel(DECODE_QUEUE);
    let decode_thread = {
        let shared = shared.clone();
        let verify = args.verify.clone();
        let display_tx = display_tx.clone();
        spawn("decode", move || {
            if let Err(e) = decode::worker::run(rx, &shared, verify, display_tx) {
                error!("decode: {e}");
            }
            shared.stop.store(true, Ordering::Release);
        })?
    };
    let connection_thread = {
        let shared = shared.clone();
        spawn("connection", move || {
            let mut ui = connection::Ui::new(display_tx);
            connection::run(&store, &keys, &shared, tx, &mut ui);
        })?
    };

    let deadline = args
        .seconds
        .map(|s| Instant::now() + Duration::from_secs(s));
    let mut reporter = Reporter::new();
    if let Some(display) = display {
        // The report reads /proc (ms on the A9): its own thread, off the display's timers.
        let (stats_tx, stats_rx) = std::sync::mpsc::channel::<DisplayStats>();
        let stats_thread = {
            let shared = shared.clone();
            spawn("stats", move || {
                for d in stats_rx {
                    reporter.log(&shared, Some(d));
                }
            })?
        };
        let r = display.run(deadline, STATS_EVERY, |d| {
            let _ = stats_tx.send(d);
        });
        drop(stats_tx);
        let _ = stats_thread.join();
        if let Err(e) = r {
            error!("display: {e}");
        }
    } else {
        let mut next_stats = Instant::now() + STATS_EVERY;
        while !shared.stop.load(Ordering::Acquire) && deadline.is_none_or(|d| Instant::now() < d) {
            std::thread::sleep(Duration::from_millis(50));
            if Instant::now() >= next_stats {
                reporter.log(&shared, None);
                next_stats += STATS_EVERY;
            }
        }
    }
    shared.stop.store(true, Ordering::Release);
    shared.released.notify_all();
    // The connection thread says Bye to annexd and ends the session's threads.
    let _ = connection_thread.join();
    let _ = decode_thread.join();
    Ok(())
}

/// The 5-second statistics (PLAN 7, M3 step 1).
struct Reporter {
    last: Counters,
    since: Instant,
    threads: stats::ThreadCpu,
    system: stats::SystemCpu,
    rtshell: stats::ProcessCpu,
    /// (session, total TCP retransmits at the last report).
    tcp_retrans: Option<(u64, u32)>,
}

impl Reporter {
    fn new() -> Self {
        Self {
            last: Counters::default(),
            since: Instant::now(),
            threads: stats::ThreadCpu::new(),
            system: stats::SystemCpu::new(),
            rtshell: stats::ProcessCpu::new(&["rtshell-annex", "rtshell"]),
            tcp_retrans: None,
        }
    }

    fn log(&mut self, shared: &Shared, display: Option<DisplayStats>) {
        let secs = self.since.elapsed().as_secs_f64();
        self.since = Instant::now();
        let c = {
            let mut g = shared.recv.lock().unwrap();
            let c = *g;
            g.max_gap_us = 0;
            c
        };
        // Counters start at zero in each session.
        if c.session != self.last.session {
            self.last = Counters {
                session: c.session,
                ..Default::default()
            };
        }
        let control = shared.control.lock().unwrap().clone();
        let streaming = control.is_some();
        let mut d = std::mem::take(&mut *shared.dec.lock().unwrap());
        let (r, lr, n, ln) = (c.reasm, self.last.reasm, c.nack, self.last.nack);
        let (rtt, last_rtt, offset) = {
            let k = shared.clock.lock().unwrap();
            (k.rtt(), k.last_rtt(), k.offset())
        };
        if streaming {
            info!(
                target: "annex::stats",
                "{:.1} fps decoded ({} delivered); frames lost {} skipped {} (decoder {}, queue full {}) keyframes {} \
                 requested {}; decode errors {}; datagrams {} dup {} late {} unauthenticated {} replayed {}",
                d.decoded as f64 / secs,
                r.delivered - lr.delivered,
                r.lost - lr.lost,
                r.skipped - lr.skipped,
                d.skipped,
                c.queue_full - self.last.queue_full,
                r.keyframes - lr.keyframes,
                c.keyframe_requests - self.last.keyframe_requests,
                d.errors,
                r.packets - lr.packets,
                r.duplicates - lr.duplicates,
                r.late - lr.late,
                c.unauthenticated - self.last.unauthenticated,
                c.replayed - self.last.replayed,
            );
            info!(
                target: "annex::stats",
                "nacks {}: datagrams missing {} retried {} recovered {} abandoned {} (outages {}); bursts {}; frames repaired {}; \
                 rtt median {} last {} ms; clock offset {} us; longest datagram gap {} ms, gaps > 50 ms {}",
                c.nacks_sent - self.last.nacks_sent,
                n.missing - ln.missing,
                n.retries - ln.retries,
                n.recovered - ln.recovered,
                n.abandoned - ln.abandoned,
                n.outages - ln.outages,
                c.bursts - self.last.bursts,
                r.repaired - lr.repaired,
                rtt.map_or("?".into(), |v| ms(v as u32)),
                last_rtt.map_or("?".into(), |v| ms(v as u32)),
                offset.map_or("?".into(), |v| v.to_string()),
                ms(c.max_gap_us as u32),
                c.stalls - self.last.stalls,
            );
            info!(
                target: "annex::stats",
                "latency ms: capture->ready p50 {} p99 {}; capture->decoded p50 {} p99 {} max {}; repaired p50 {} p99 {}; \
                 hw decode p50 {} p99 {} max {}",
                ms(pct(&mut d.ready_us, 50)),
                ms(pct(&mut d.ready_us, 99)),
                ms(pct(&mut d.decoded_us, 50)),
                ms(pct(&mut d.decoded_us, 99)),
                ms(pct(&mut d.decoded_us, 100)),
                ms(pct(&mut d.repaired_us, 50)),
                ms(pct(&mut d.repaired_us, 99)),
                ms(pct(&mut d.hw_us, 50)),
                ms(pct(&mut d.hw_us, 99)),
                ms(pct(&mut d.hw_us, 100)),
            );
        }
        if let Some(mut v) = display.filter(|_| streaming) {
            info!(
                target: "annex::stats",
                "display: {:.1} fps shown ({} decoded); skips {} (dropped {} discarded {}) repeats {}; \
                 capture->shown p50 {} p99 {} max {}; commit->shown p50 {} p99 {}; slipped {}; \
                 refresh {} ms; buffer waits {} ({} ms); lost feedback {}; held back {}",
                v.shown as f64 / secs,
                v.received,
                v.replaced + v.discarded,
                v.replaced,
                v.discarded,
                v.repeats,
                ms(pct(&mut v.shown_us, 50)),
                ms(pct(&mut v.shown_us, 99)),
                ms(pct(&mut v.shown_us, 100)),
                ms(pct(&mut v.commit_shown_us, 50)),
                ms(pct(&mut v.commit_shown_us, 99)),
                v.slipped,
                ms(v.refresh_ns / 1000),
                d.buffer_waits,
                ms(d.buffer_wait_us as u32),
                v.lost_feedback,
                v.held_back,
            );
            if v.touch_frames > 0 || !v.circle_commit_us.is_empty() {
                let next = v
                    .circle_commit_us
                    .iter()
                    .filter(|&&t| t <= v.refresh_ns / 1000 + 500)
                    .count();
                info!(
                    "touch: frames sent {}; circle event->shown p50 {} p99 {} max {}; commit->shown p50 {} \
                     p99 {} max {}; in the next vblank {next}/{}",
                    v.touch_frames,
                    ms(pct(&mut v.circle_shown_us, 50)),
                    ms(pct(&mut v.circle_shown_us, 99)),
                    ms(pct(&mut v.circle_shown_us, 100)),
                    ms(pct(&mut v.circle_commit_us, 50)),
                    ms(pct(&mut v.circle_commit_us, 99)),
                    ms(pct(&mut v.circle_commit_us, 100)),
                    v.circle_commit_us.len(),
                );
            }
            if !v.policy.is_empty() {
                info!(target: "annex::stats", "{}", v.policy);
            }
        }
        let (threads, total) = self.threads.sample();
        let per: Vec<String> = threads
            .iter()
            .map(|(name, p)| format!("{name} {p:.1}"))
            .collect();
        let (sys_busy, irq) = self.system.sample();
        let rtshell = self
            .rtshell
            .sample()
            .map_or("?".into(), |p| format!("{p:.1}"));
        info!(
            target: "annex::stats",
            "cpu % of one core: {} = {total:.1}; rtshell {rtshell}; system busy {sys_busy:.1} \
             (irq+softirq {irq:.1}); RSS {:.1} MB",
            per.join(", "),
            stats::rss_mb(),
        );
        if let Some(t) = control.and_then(|c| c.tcp_info()) {
            let before = match self.tcp_retrans {
                Some((s, r)) if s == c.session => r,
                _ => 0,
            };
            info!(
                target: "annex::stats",
                "control TCP: retransmits {} (total {}), srtt {} ms, rto {} ms, unacked {}",
                t.total_retrans.wrapping_sub(before),
                t.total_retrans,
                ms(t.rtt_us),
                ms(t.rto_us),
                t.unacked
            );
            self.tcp_retrans = Some((c.session, t.total_retrans));
        }
        self.last = c;
    }
}
