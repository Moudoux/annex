//! CLOCK_MONOTONIC in microseconds: the time base of capture timestamps. Shared by all
//! processes on a machine, so a viewer on the same PC can measure latency directly.

use nix::time::{ClockId, clock_gettime};

pub fn now_us() -> u64 {
    let t = clock_gettime(ClockId::CLOCK_MONOTONIC).expect("CLOCK_MONOTONIC");
    t.tv_sec() as u64 * 1_000_000 + t.tv_nsec() as u64 / 1_000
}

/// The process's start on CLOCK_MONOTONIC, us (set by [`mark_launch`]).
static LAUNCH_US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// Note when the process started (first thing in `main`): from `/proc/self/stat`'s start time
/// (clock ticks since boot, i.e. CLOCK_BOOTTIME), so exec -> main is counted; falls back to now.
pub fn mark_launch() {
    let now = now_us();
    let since_start = process_age_us().unwrap_or(0);
    let _ = LAUNCH_US.set(now.saturating_sub(since_start));
}

/// How long the process has been running, us (10 ms resolution).
fn process_age_us() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Fields after the command name (which may contain spaces): state is field 3, the start
    // time field 22.
    let rest = &stat[stat.rfind(')')? + 1..];
    let start_ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let hz = unsafe { nix::libc::sysconf(nix::libc::_SC_CLK_TCK) };
    let hz = u64::try_from(hz).ok().filter(|&h| h > 0)?;
    let boot = clock_gettime(ClockId::CLOCK_BOOTTIME).ok()?;
    let boot_us = boot.tv_sec() as u64 * 1_000_000 + boot.tv_nsec() as u64 / 1_000;
    Some(boot_us.saturating_sub(start_ticks * 1_000_000 / hz))
}

/// Milliseconds from the process start to `t_us` (CLOCK_MONOTONIC).
pub fn since_launch_ms(t_us: u64) -> f64 {
    LAUNCH_US
        .get()
        .map_or(0.0, |l| t_us.saturating_sub(*l) as f64 / 1000.0)
}
