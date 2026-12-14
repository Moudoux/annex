//! What annexd is doing, for the tray icon (PLAN 4.3): whether it takes connections, who is
//! connected, and the texts that say so. No I/O.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What this computer is called, and where the pairing question appears on it.
const HOST: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "PC"
};
const QUESTION: &str = if cfg!(target_os = "macos") {
    "alert"
} else {
    "notification"
};

/// Whether annexd takes connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    On,
    /// The user disconnected: no beacon and no listener until they allow connections again (the
    /// Surface reconnects by itself within a second, so ending the session alone does nothing).
    /// Not remembered: annexd starts with connections on.
    Paused,
    /// The PC is going to sleep or asleep: as `Paused`, until it is back.
    Sleeping,
    /// annexd is exiting.
    Stopping,
}

/// What the user asks for in the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Pause,
    Resume,
    Quit,
}

/// The device being served.
#[derive(Debug, Clone, Default)]
pub enum Viewer {
    #[default]
    None,
    Pairing {
        device: String,
        code: u16,
    },
    Connected {
        device: String,
        since: Instant,
        live: Arc<Live>,
    },
}

/// What a session has sent so far; the sender thread counts.
#[derive(Debug, Default)]
pub struct Live {
    frames: AtomicU64,
    bytes: AtomicU64,
}

impl Live {
    pub fn sent(&self, bytes: usize) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn totals(&self) -> (u64, u64) {
        (
            self.frames.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
        )
    }
}

/// Frames and bits per second between two looks at a session's [`Live`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub fps: f64,
    pub mbps: f64,
}

/// The state the tray shows.
#[derive(Debug, Clone)]
pub struct Status {
    mode: Mode,
    viewer: Viewer,
    /// The last look at the session's totals.
    sample: Option<(Instant, u64, u64)>,
    rate: Option<Rate>,
}

impl Status {
    pub fn new(mode: Mode, viewer: Viewer) -> Self {
        let mut s = Self {
            mode,
            viewer,
            sample: None,
            rate: None,
        };
        s.measure(Instant::now());
        s
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn set_viewer(&mut self, viewer: Viewer) {
        *self = Self::new(self.mode, viewer);
    }

    /// Look at the session's totals again (about once a second).
    pub fn measure(&mut self, now: Instant) {
        let Viewer::Connected { live, .. } = &self.viewer else {
            return;
        };
        let (frames, bytes) = live.totals();
        if let Some((t, f, b)) = self.sample {
            let secs = now.saturating_duration_since(t).as_secs_f64();
            if secs <= 0.0 {
                return;
            }
            self.rate = Some(Rate {
                fps: (frames - f) as f64 / secs,
                mbps: (bytes - b) as f64 * 8.0 / secs / 1e6,
            });
        }
        self.sample = Some((now, frames, bytes));
    }

    pub fn paused(&self) -> bool {
        self.mode != Mode::On
    }

    pub fn pairing(&self) -> bool {
        !self.paused() && matches!(self.viewer, Viewer::Pairing { .. })
    }

    pub fn connected(&self) -> bool {
        !self.paused() && matches!(self.viewer, Viewer::Connected { .. })
    }

    /// The theme icon's name (Plasma; mac/tray.rs draws its own).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn icon(&self) -> &'static str {
        match self.viewer {
            _ if self.paused() => "annex-paused-symbolic",
            Viewer::None => "annex-waiting-symbolic",
            Viewer::Pairing { .. } => "annex-pairing-symbolic",
            Viewer::Connected { .. } => "annex-connected-symbolic",
        }
    }

    pub fn title(&self) -> String {
        match &self.viewer {
            _ if self.paused() => "Connections are off".into(),
            Viewer::None => "Not connected".into(),
            Viewer::Pairing { device, .. } => format!("{} wants to pair", one_line(device)),
            Viewer::Connected { device, .. } => format!("Connected to {}", one_line(device)),
        }
    }

    pub fn detail(&self, now: Instant) -> String {
        match &self.viewer {
            _ if self.paused() => format!("Devices can't find this {HOST}"),
            Viewer::None => "Open annex on the Surface to connect".into(),
            Viewer::Pairing { code, .. } => {
                format!("Code {code:04}: answer the {QUESTION}")
            }
            Viewer::Connected { since, .. } => {
                let up = duration(now.saturating_duration_since(*since));
                match self.rate {
                    None => up,
                    // Frames are only sent when the picture changes.
                    Some(r) if r.fps < 0.5 => format!("Picture still \u{b7} {up}"),
                    Some(r) => {
                        format!("{:.0} fps \u{b7} {:.1} Mbit/s \u{b7} {up}", r.fps, r.mbps)
                    }
                }
            }
        }
    }

    /// The menu entry that turns connections off and on, and what it does.
    pub fn toggle(&self) -> (&'static str, Command) {
        match self.viewer {
            _ if self.paused() => ("Allow connections", Command::Resume),
            Viewer::Connected { .. } => ("Disconnect", Command::Pause),
            _ => ("Turn off connections", Command::Pause),
        }
    }
}

/// `45 s`, `12 min`, `3 h 5 min`.
fn duration(d: Duration) -> String {
    match d.as_secs() {
        s @ ..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min", s / 60),
        s => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

/// The name comes from the other device.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(since: Instant) -> (Viewer, Arc<Live>) {
        let live = Arc::new(Live::default());
        let v = Viewer::Connected {
            device: "surface\nrt".into(),
            since,
            live: live.clone(),
        };
        (v, live)
    }

    #[test]
    fn rates_come_from_two_looks() {
        let t = Instant::now();
        let (v, live) = connected(t);
        let mut s = Status::new(Mode::On, v);
        assert_eq!(s.title(), "Connected to surface rt");
        assert_eq!(s.detail(t), "0 s");
        let (t0, ..) = s.sample.unwrap();
        for _ in 0..120 {
            live.sent(12_500);
        }
        let t2 = t0 + Duration::from_secs(2);
        s.measure(t2);
        assert_eq!(
            s.detail(t + Duration::from_secs(65)),
            "60 fps \u{b7} 6.0 Mbit/s \u{b7} 1 min"
        );
        s.measure(t2 + Duration::from_secs(1));
        assert_eq!(s.detail(t), "Picture still \u{b7} 0 s");
    }

    #[test]
    fn a_new_session_starts_from_its_own_totals() {
        let t = Instant::now();
        let (v, live) = connected(t);
        live.sent(1000);
        let mut s = Status::new(Mode::On, v);
        s.measure(t + Duration::from_secs(1));
        let (v, _) = connected(t);
        s.set_viewer(v);
        // Lower totals than the last session's must not underflow.
        s.measure(Instant::now() + Duration::from_secs(1));
        assert_eq!(s.rate.unwrap().fps, 0.0);
    }

    #[test]
    fn the_toggle_undoes_itself() {
        let mut s = Status::new(Mode::On, Viewer::None);
        assert_eq!(s.toggle().1, Command::Pause);
        assert_eq!(s.icon(), "annex-waiting-symbolic");
        s.set_viewer(connected(Instant::now()).0);
        assert_eq!(s.toggle(), ("Disconnect", Command::Pause));
        assert!(s.connected());
        // Paused wins while the session is still being torn down.
        s.set_mode(Mode::Paused);
        assert_eq!(s.toggle().1, Command::Resume);
        assert!(!s.connected());
        assert_eq!(s.icon(), "annex-paused-symbolic");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(Duration::from_secs(59)), "59 s");
        assert_eq!(duration(Duration::from_secs(60)), "1 min");
        assert_eq!(duration(Duration::from_secs(3 * 3600 + 301)), "3 h 5 min");
    }
}
