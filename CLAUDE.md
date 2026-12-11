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
  encodes in the process callback), `encode.rs` (NVENC settings), `sender.rs` (packetise, pace,
  answer NACKs, keep-alive, stats), `session.rs` (handshake, pairing, TCP control), `notify.rs` (Accept/Reject
  notification), `input.rs` (portal + libei touch), `beacon.rs`, `testsrc.rs` (debug source).
- `crates/annex-view`: x86 test viewer (FFmpeg software decode, sctk window), plain threads like
  the Surface app will be.
- `crates/annex`: the Surface app, from M3.

## Commands

- `just check`: fmt, clippy `-D warnings`, tests (what CI would run). `just test` for tests only.
- `just daemon` (annexd, LAN), `just view [--headless] [--seconds N] [--dump F.h264]
  [--drag X,Y,DX,DY[,HOLD,STEP]]` (viewer; left mouse button = touch; `--drag` = scripted touch). `just daemon-clip` streams `scratch/m0/clip.bgr0` at 60 Hz instead of
  KWin (works while the session is locked).
- Debug env vars: `ANNEX_LOG` (tracing filter), `ANNEX_TEST_SOURCE` (clip path or `pattern`),
  `ANNEX_PACE_MBPS`, `ANNEX_PC=host[:port]` (viewer skips discovery), `ANNEX_DROP_PCT` (viewer
  drops datagrams), `ANNEX_STATE_DIR` (key store directory: a viewer with a fresh dir is a new
  device; never point two programs at the same dir).
- `scratch/m1/motion.sh SECONDS [view args]`: viewer + an ffplay pattern moved onto
  `Virtual-annex` by a KWin script.
- Surface builds cross-compile for `armv7-unknown-linux-gnueabihf` the way
  `~/Desktop/surface-rt/build/shell/build.sh` does (its `armv7-cc` linker wrapper and
  `sysroot/`); `scratch/m0/vdec/xbuild` has a copy that works from this repo. Don't change the
  surface-rt setup from here.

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
- **No root at run time.** System changes go to arch-config (PC) or a user-run script on the
  Surface.

## Working rules

- Global rules apply: no sudo, never read secrets (everything in `~/.local/state/annex/` and
  `~/.local/state/annex-view/` (keys, peers, the portal restore token) is secret: never print
  or copy it; test stores under `scratch/` are throwaway), no commits unless asked in that
  request, system changes through arch-config.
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
- The PC's nftables drops inbound LAN traffic except a few ports (arch-config
  `files/etc/nftables.conf`); OpenSnitch prompts for new outbound programs.
- Throwaway spikes live in `scratch/` (gitignored): `m0` (`vout`, `touch`, `vdec`,
  `nvenc_bench`, `clip.bgr0`), `m1` (test scripts, logs).
- A locked session paints nothing on the virtual output: no frames reach annexd. Test with
  the session unlocked, or with `ANNEX_TEST_SOURCE`.
- `annexd` under a terminal inherits `JOURNAL_STREAM`; it logs to the journal only when stderr
  really is that stream (device and inode compared).
- The PC's nftables input chain drops the PC's own looped-back broadcast (it arrives on enp6s0),
  hence annexd's extra beacon to 127.0.0.1.
- KWin won't start a touch window-move while a physical mouse button is held: in annex-view,
  mouse drags don't move windows (taps work); use `--drag` to test drags.
- ashpd 0.14: `remote_desktop` needs the `screencast` feature to build; it uses zbus 6.
- New pairing on the PC: a notification with Accept/Reject (60 s); Reject or timeout ignores
  that key until annexd restarts.
- `gst-launch pipewiresrc` needs `target-object=<object.serial>` (from `pw-cli info <id>`) in
  PipeWire 1.6; zkde's `serial` event is not that serial.
