//! Process measurements for the 5-second statistics: CPU per thread, RSS, the control
//! socket's TCP state, and percentiles.

use std::collections::HashMap;
use std::os::fd::AsRawFd;

use nix::libc;

/// `p`-th percentile (0-100) of `v`, sorting it; 0 if empty.
pub fn pct(v: &mut [u32], p: usize) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() - 1) * p / 100]
}

/// Format microseconds as milliseconds with two decimals.
pub fn ms(us: u32) -> String {
    format!("{:.2}", f64::from(us) / 1000.0)
}

fn clock_ticks() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 { t as u64 } else { 100 }
}

/// CPU time per thread of this process, from `/proc/self/task/*/stat`, as % of one core
/// between two calls.
pub struct ThreadCpu {
    last: HashMap<u32, (String, u64)>,
    last_t: std::time::Instant,
    tick: u64,
}

impl ThreadCpu {
    pub fn new() -> Self {
        let mut s = Self {
            last: HashMap::new(),
            last_t: std::time::Instant::now(),
            tick: clock_ticks(),
        };
        s.last = read_threads();
        s
    }

    /// `(name, % of one core)` per thread since the last call, busiest first, and the total.
    pub fn sample(&mut self) -> (Vec<(String, f64)>, f64) {
        let now = read_threads();
        let secs = self.last_t.elapsed().as_secs_f64().max(1e-3);
        self.last_t = std::time::Instant::now();
        let mut out: Vec<(String, f64)> = now
            .iter()
            .map(|(tid, (name, t))| {
                let before = self.last.get(tid).map_or(0, |(_, b)| *b);
                let pct = t.saturating_sub(before) as f64 / self.tick as f64 / secs * 100.0;
                (name.clone(), pct)
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        let total = out.iter().map(|(_, p)| p).sum();
        self.last = now;
        (out, total)
    }
}

fn read_threads() -> HashMap<u32, (String, u64)> {
    let mut m = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return m;
    };
    for e in dir.flatten() {
        let Some(tid) = e.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        // "tid (comm) state ppid ...": comm may contain spaces, so split at the last ')'.
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let name = stat[open + 1..close].to_owned();
        let f: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        // Fields 14 and 15 (utime, stime) are at 11 and 12 after the comm.
        let t = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        m.insert(tid, (name, t(11) + t(12)));
    }
    m
}

/// Whole-system CPU from `/proc/stat`, as % of one core between two calls: includes kernel
/// work not charged to our threads (Wi-Fi interrupts, decoder completion workers).
pub struct SystemCpu {
    last: (u64, u64, u64),
    last_t: std::time::Instant,
    tick: u64,
}

impl SystemCpu {
    pub fn new() -> Self {
        Self {
            last: read_system(),
            last_t: std::time::Instant::now(),
            tick: clock_ticks(),
        }
    }

    /// (busy, irq + softirq) in % of one core since the last call.
    pub fn sample(&mut self) -> (f64, f64) {
        let now = read_system();
        let secs = self.last_t.elapsed().as_secs_f64().max(1e-3);
        self.last_t = std::time::Instant::now();
        let f = |a: u64, b: u64| a.saturating_sub(b) as f64 / self.tick as f64 / secs * 100.0;
        let r = (f(now.0, self.last.0), f(now.1, self.last.1));
        self.last = now;
        r
    }
}

/// (busy, irq + softirq, total) jiffies over all CPUs.
fn read_system() -> (u64, u64, u64) {
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let v: Vec<u64> = s
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 8 {
        return (0, 0, 0);
    }
    let total: u64 = v[..8].iter().sum();
    (total - v[3] - v[4], v[5] + v[6], total)
}

/// CPU of another process found by name (rtshell: `rtshell-annex` or `rtshell`, not the
/// `rtshell-session` script), as % of one core between two calls; `None` while none runs.
pub struct ProcessCpu {
    names: &'static [&'static str],
    last: Option<(u32, u64)>,
    last_t: std::time::Instant,
    tick: u64,
}

impl ProcessCpu {
    pub fn new(names: &'static [&'static str]) -> Self {
        Self {
            names,
            last: find_process(names),
            last_t: std::time::Instant::now(),
            tick: clock_ticks(),
        }
    }

    pub fn sample(&mut self) -> Option<f64> {
        // The same process again if it still runs (scanning /proc is slow), else search.
        let now = self
            .last
            .and_then(|(pid, _)| read_process(pid, self.names))
            .or_else(|| find_process(self.names));
        let secs = self.last_t.elapsed().as_secs_f64().max(1e-3);
        self.last_t = std::time::Instant::now();
        let r = match (self.last, now) {
            (Some((p0, t0)), Some((p1, t1))) if p0 == p1 => {
                Some(t1.saturating_sub(t0) as f64 / self.tick as f64 / secs * 100.0)
            }
            _ => None,
        };
        self.last = now;
        r
    }
}

/// (pid, utime + stime) of the first process with one of these names.
fn find_process(names: &[&str]) -> Option<(u32, u64)> {
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .find_map(|pid| read_process(pid, names))
}

/// (pid, utime + stime) if process `pid` has one of these names.
fn read_process(pid: u32, names: &[&str]) -> Option<(u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (open, close) = (stat.find('(')?, stat.rfind(')')?);
    if !names.contains(&&stat[open + 1..close]) {
        return None;
    }
    let f: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    let t = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    Some((pid, t(11) + t(12)))
}

/// Resident set size in MB.
pub fn rss_mb() -> f64 {
    let pages: u64 = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0);
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    (pages * page) as f64 / 1e6
}

/// What `ss -ti` shows for a TCP socket, read in-process (`TCP_INFO`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Tcp {
    /// Segments retransmitted over the connection's life.
    pub total_retrans: u32,
    /// Smoothed RTT and the retransmission timeout, us.
    pub rtt_us: u32,
    pub rto_us: u32,
    /// Unacknowledged segments now.
    pub unacked: u32,
}

pub fn tcp_info(sock: &impl AsRawFd) -> Option<Tcp> {
    // SAFETY: tcp_info is plain data; getsockopt writes at most `len` bytes into it.
    let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    // SAFETY: as above.
    let r = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            (&raw mut info).cast(),
            &mut len,
        )
    };
    (r == 0).then_some(Tcp {
        total_retrans: info.tcpi_total_retrans,
        rtt_us: info.tcpi_rtt,
        rto_us: info.tcpi_rto,
        unacked: info.tcpi_unacked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let mut v = vec![5, 1, 4, 2, 3];
        assert_eq!(pct(&mut v, 50), 3);
        assert_eq!(pct(&mut v, 100), 5);
        assert_eq!(pct(&mut [], 99), 0);
    }

    #[test]
    fn reads_own_threads() {
        let mut t = ThreadCpu::new();
        let (threads, total) = t.sample();
        assert!(!threads.is_empty());
        assert!(total >= 0.0);
        assert!(rss_mb() > 0.0);
    }
}
