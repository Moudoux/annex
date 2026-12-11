//! CLOCK_MONOTONIC in microseconds: the time base of capture timestamps. Shared by all
//! processes on a machine, so a viewer on the same PC can measure latency directly.

use nix::time::{ClockId, clock_gettime};

pub fn now_us() -> u64 {
    let t = clock_gettime(ClockId::CLOCK_MONOTONIC).expect("CLOCK_MONOTONIC");
    t.tv_sec() as u64 * 1_000_000 + t.tv_nsec() as u64 / 1_000
}
