# annex

The Surface RT as a wireless third monitor for this Arch PC (KDE Plasma 6, Wayland, NVIDIA).
`annexd` (PC daemon) creates a 1366x768 virtual monitor through KWin's zkde_screencast, encodes it
with NVENC and streams it over UDP; `annex` (Surface app, launched from rtshell) decodes on
tegra_vde, shows it at 60 Hz and sends multi-touch back, injected through libei. Pairing is
a LAN broadcast plus one confirmation. `docs/PLAN.md` is the design source of truth: read it
before changing architecture, and update it when a decision changes. `docs/next-session.md`
has the current state.

## Layout

Cargo workspace (PLAN.md section 5):
- `crates/annex-proto`: wire format (video datagrams, control messages, beacon), packetiser,
  reassembler, NACK tracker (`nack.rs`) and the PC's retransmit history (`retransmit.rs`),
  pacing, keyframe policy, Noise handshake + pairing code + sealing (`noise.rs`), replay
  window. No I/O, all unit tested (`tests/loss_sim.rs`: end-to-end loss simulation); must
  stay buildable for armv7.
- `crates/annex-keys`: key store (`~/.local/state/<app>/`: `key`, `peers`, secrets). std only,
  armv7 too.
- `crates/annexd`: PC daemon. `screencast.rs` (zkde virtual output), `capture.rs` (PipeWire,
  encodes in the process callback), `encode.rs` (NVENC settings), `refine.rs` (encodes a coarse picture
  again while the screen is still; pure logic), `sender.rs` (packetise, pace,
  answer NACKs, keep-alive, stats), `session.rs` (handshake, pairing, TCP control), `notify.rs` (Accept/Reject
  notification), `status.rs` (what the tray says; pure logic), `tray.rs` (StatusNotifierItem + dbusmenu by hand on zbus),
  `sleep.rs` (logind: the PC sleeps or is back; PLAN 4.8), `wake.rs` (magic packets to the Surface it put to sleep),
  `input.rs` (portal + libei touch), `beacon.rs`, `testsrc.rs` (debug source).
  macOS: `src/mac/` has `capture`, `encode`, `input` (touch ignored), `notify`, `screencast`, `sleep` (IOKit), `tray` (menu bar item; keeps the main thread, the daemon runs on another) with the same
  interfaces (PLAN 4.7); a change to one side's interface needs the other.
- `crates/annex-view`: x86 test viewer (FFmpeg software decode, sctk window), plain threads like
  the Surface app will be.
- `crates/annex`: the Surface app (M3): `net/` (`discover.rs`: which PC to take, or ask; PLAN 4.1), `decode/` (tegra_vde on GEM dmabufs), `display.rs` (sctk/calloop
  window, dmabuf wl_buffers, the mailbox, presentation feedback, `--trace`), `elastic.rs` (the default presentation policy: elastic FIFO + come-down rule, pure logic), `touch.rs` (wl_touch -> `Message::Touch` frames, pure logic), `circles.rs` (touch circle images, fade timing and the taps-only rule `Tracker`; display.rs shows them as SHM subsurfaces), `fifo.rs` / `pacing.rs` (timer-driven
  presentation policies, debug only, pure logic), `replay.rs` (`annex --replay TRACE`: a policy on a recorded
  trace, runs on the PC), `sleep.rs` (suspend when the PC says so, the Wi-Fi MAC), `stats.rs`, `summary.rs` (per-session summary line), `connection.rs` (the connection thread: search -> pair -> stream -> lost,
  retries, per-session threads), `status/` (status screens: `Screen` texts/layout, `font.rs` bitmap font from
  `font.bin`, baked by `crates/annex/fonts/bake.py`), `annex.desktop` (installed on the Surface in
  `~/.local/share/applications`).

- `dist/icons/`: the app icon (README, package) and the tray's state icons; the `ColorScheme-*` classes in them let
  Plasma recolour them. `ANNEX_ICONS=<dir>` finds them without the package (`just daemon` sets it).
- `dist/annexd.service`: systemd user unit (M4; enabled at login with the Plasma session, installed by the
  PC package through system-config).
- `dist/arch/PKGBUILD`: the PC package `annexd` (built by system-config's `annex` task at a pinned, pushed commit). The
  Surface package `annex` is `~/Desktop/surface-rt/build/repo/annex/PKGBUILD` (cross-built from a pinned commit).

## Commands

- `just check`: fmt, clippy `-D warnings`, tests (what CI would run). `just test` for tests only.
- `just daemon` (annexd, LAN), `just view [--headless] [--seconds N] [--dump F.h264]
  [--drag X,Y,DX,DY[,HOLD,STEP]]` (viewer; left mouse button = touch; `--drag` = scripted touch). `just daemon-clip` streams `scratch/m0/clip.bgr0` at 60 Hz instead of
  KWin (works while the session is locked).
- On a Mac: `just mac-app` builds `target/annexd.app` (`ANNEX_SIGN=<identity>` keeps the Screen Recording
  permission across rebuilds), start it with `open`, `just mac-install` puts it in /Applications and starts it at login (LaunchAgent, log in ~/Library/Logs/annexd.log); `just check-mac` instead of `just check`.
- Debug env vars: `ANNEX_BIND` (annexd's address; 127.0.0.1 hides it from the LAN), `ANNEX_LOG` (tracing filter), `ANNEX_TEST_SOURCE` (clip path or `pattern`),
  `ANNEX_PACE_MBPS`, `ANNEX_PC=host[:port]` (viewer skips discovery), `ANNEX_DROP_PCT` (viewer
  drops datagrams), `ANNEX_STATE_DIR` (key store directory: a viewer with a fresh dir is a new
  device; never point two programs at the same dir).
- `scratch/m1/motion.sh SECONDS [view args]`: viewer + an ffplay pattern moved onto
  `Virtual-annex` by a KWin script.
- `just surface` cross-builds `crates/annex` for `armv7-unknown-linux-gnueabihf` with
  `~/Desktop/surface-rt/build/shell/armv7-cc` (its clang + lld wrapper and `sysroot/`) and copies
  it to `~/annex/annex` on the Surface; `just surface-run ARGS` also runs it over SSH
  (`ANNEX_SURFACE` overrides `alarm@192.168.1.77`). Don't change the surface-rt setup from here.
  Over SSH the window needs `XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1`;
  `scratch/m3/display/run.sh clip|motion SECS NAME [args]` runs it with a trace and fetches rtshell's log
  (`analyze.py` summarises a trace; `ui.sh NAME` adds Control Center and Home and back through rtshell's input
  scripts). annex: `--stats` (5-s statistics also in the journal; a `session N summary` line is always
  logged). annex debug: `--headless`, `--mailbox`, `--fifo`, `--scheduler`, `--no-circles`, `ANNEX_ELASTIC=W,S`,
  `ANNEX_PLAYOUT_MS`, `ANNEX_MARGIN_MS`, `ANNEX_CIRCLE_COMMIT=fold`; the default presentation is the elastic FIFO
  (PLAN 4.4; `scratch/m4/sim/sim3.py` simulates the callback-driven policies on a trace).
  `UI_MODE=clip scratch/m3/display/ui.sh NAME` with `just daemon-clip`: on KWin capture the scripted
  gestures are injected on the PC and move the test window.

## Invariants (never break these)

- **Native 1366x768 at a stable 60 Hz, no scaling.** The point of the project: every frame
  shown, one vblank each; skips/repeats counted.
- **Follows the Surface's rotation** (PLAN.md 4.6): the stream stays 1366x768 in panel
  orientation; the PC rotates the monitor and transposes on the GPU.
- **No CPU pixel copies on the Surface.** A full-frame copy costs ~8 ms there; decoded
  frames go decoder -> dmabuf -> screen.
- **Touch feedback is local** on the Surface, never waits for the PC.
- **Nothing unpaired can inject input or see the screen.** Unknown keys need Accept on the
  PC (code shown on both). All traffic is Noise-encrypted.
- **No configuration needed**; env vars only for debugging.
- **No root at run time.** System changes go to system-config (PC) or a user-run script on the
  Surface.

## Working rules

- Public repo: github.com/Moudoux/annex (`origin`, HTTPS). Commits use the noreply author set in this repo's
  git config; nothing private (keys, personal email addresses, logs from `scratch/`) goes into tracked files.
- Global rules apply: no sudo, never read secrets (everything in `~/.local/state/annex/` and
  `~/.local/state/annex-view/` (keys, peers, the portal restore token) is secret: never print
  or copy it; test stores under `scratch/` are throwaway), no commits unless asked in that
  request, system changes through system-config.
- The Surface: the user powers it on and runs boot/exploit and root scripts. Claude may run
  non-root commands over SSH, including starting/stopping rtshell. Details and facts live in
  `~/Desktop/surface-rt` (STATUS.md, DESKTOP-SHELL.md, notes/); its CLAUDE.md applies when
  working there (never read `sources/smithay/anvil/src/udev.rs` whole).
- Changes to rtshell (PLAN.md 4.5) are made in `~/Desktop/surface-rt/shell` following that
  project's tracker DESKTOP-SHELL.md.
- Ask before adding dependencies outside PLAN.md section 6. No tokio on the Surface.
- Measure, and write numbers into next-session.md; the budget is PLAN.md section 2.

## Gotchas

- 1366 isn't a multiple of 16: H.264 codes 1376x768 and crops.
- The NVIDIA VA-API driver can't encode; use NVENC.
- The portal's virtual source can't be 1366x768 (fixed list); use KWin's `zkde_screencast`,
  which KWin 6.8 only hides from sandboxed clients (no .desktop file needed).
- KScreen remembers a virtual output's position and rotation by name: set rotation
  explicitly at start.
- The PC's nftables drops inbound LAN traffic except a few ports (system-config
  `files/etc/nftables.conf`); OpenSnitch prompts for new outbound programs.
- Throwaway spikes live in `scratch/` (gitignored): `m0` (`vout`, `touch`, `vdec`,
  `nvenc_bench`, `clip.bgr0`), `m1` (test scripts, logs).
- A locked session paints nothing on the virtual output: no frames reach annexd. Test with
  the session unlocked, or with `ANNEX_TEST_SOURCE`.
- `annexd` under a terminal inherits `JOURNAL_STREAM`; it logs to the journal only when stderr
  really is that stream (device and inode compared).
- The PC's nftables input chain drops the PC's own looped-back broadcast (it arrives on enp6s0),
  hence annexd's extra beacon to 127.0.0.1.
- rtshell shows a commit made while it has a flip pending one vblank later; the frame callback comes right after
  its render. Committing on the callback costs two vblanks; committing 4-8 ms before a vblank sometimes misses
  and then stays a vblank late. Timer-driven commits also go wrong around rtshell's animations; the default
  mailbox (commit on the callback) follows rtshell's cadence (PLAN 4.4, next-session "M3 step 2").
- KWin won't start a touch window-move while a physical mouse button is held: in annex-view,
  mouse drags don't move windows (taps work); use `--drag` to test drags.
- ashpd 0.14: `remote_desktop` needs the `screencast` feature to build; it uses zbus 6.
- New pairing on the PC: a notification with Accept/Reject (60 s); Reject or timeout ignores
  that key until annexd restarts.
- rtshell sends no `wp_presentation` feedback for a new window's static SHM content (no later render takes
  it): annex times its first status screen by the frame callback. Screenshot: `pkill -USR1 -x rtshell-annex`
  on the Surface -> `/tmp/rtshell-shot-N.png` (YU12 video shows black).
- annex must keep its xdg window geometry equal to the main buffer (`set_geometry`): unset, it includes the
  circle subsurfaces, and one past the top/left edge shifts the whole picture.
- annex started from rtshell's Home logs to the journal (`journalctl --user -t annex`, no 5 s statistics);
  over SSH it logs to stderr. Pairing tests: a fresh `ANNEX_STATE_DIR` under `~/annex/scratch/` on the
  Surface; each Accept adds that throwaway key to annexd's peers.
- Claude Code holds a `block` sleep inhibitor while it works: `systemctl suspend` from a Claude command does
  nothing. PC sleep tests: the user suspends after Claude's turn; run annex detached on the Surface.
- annex on the Surface keeps the last PCs' addresses and public keys in `~/.cache/annex/last-pc` (not secret, one
  per line, latest first) and tries them directly for 30 s while searching; delete it to measure beacon-only discovery.
- The U7 Lite's nightly "Channel AI Optimization" (03:00) can move 5 GHz to another channel: check the channel
  (`iw dev mlan0 link` on the Surface) when Wi-Fi numbers change.
- `gst-launch pipewiresrc` needs `target-object=<object.serial>` (from `pw-cli info <id>`) in
  PipeWire 1.6; zkde's `serial` event is not that serial.
