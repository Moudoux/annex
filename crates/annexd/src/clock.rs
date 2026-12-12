//! CLOCK_MONOTONIC in microseconds: the time base of capture timestamps. Shared by all
//! processes on a machine, so a viewer on the same PC can measure latency directly.

use nix::time::{ClockId, clock_gettime};

pub fn now_us() -> u64 {
    let t = clock_gettime(ClockId::CLOCK_MONOTONIC).expect("CLOCK_MONOTONIC");
    t.tv_sec() as u64 * 1_000_000 + t.tv_nsec() as u64 / 1_000
}

/// For the calling thread: sleeps end on time. macOS delays the wake-ups of ordinary threads to
/// save power, by more than the pacing between datagrams. Linux needs nothing.
pub fn precise_sleep() {
    #[cfg(target_os = "macos")]
    // SAFETY: only changes the calling thread's scheduling class.
    unsafe {
        nix::libc::pthread_set_qos_class_self_np(
            nix::libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            0,
        );
    }
}
