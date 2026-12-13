<div align="center">

<img src="dist/icons/hicolor/scalable/apps/annex.svg" width="180" alt="annex: one picture across a monitor and a Surface">

# annex

**Your old Surface RT, now a wireless touch monitor.**

Native 1366x768 at 60 Hz, multi-touch, encrypted, no configuration.

![Linux](https://img.shields.io/badge/Linux-Wayland-5b3df5?style=for-the-badge&logo=linux&logoColor=white)
![KDE Plasma 6](https://img.shields.io/badge/KDE-Plasma_6-8a3df2?style=for-the-badge&logo=kde&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-2024-b03df0?style=for-the-badge&logo=rust&logoColor=white)
[![MIT licence](https://img.shields.io/badge/licence-MIT-ff5c9a?style=for-the-badge)](LICENSE)

[How it works](#how-it-works) •
[Status](#status) •
[Requirements](#requirements) •
[Building](#building) •
[Design](docs/PLAN.md)

</div>

---

annex turns a Microsoft Surface RT into a wireless third monitor for a Linux PC running KDE Plasma 6 on Wayland.

The PC daemon, `annexd`, asks KWin for a 1366x768 virtual monitor, encodes it with NVENC and streams it over
UDP. On the Surface, the `annex` app decodes the stream on the Tegra 3's hardware decoder and shows it at the
panel's native resolution at 60 Hz. Touches on the Surface go back to the PC as multi-touch input on that
monitor.

This is a personal project, built for one specific setup (see [Requirements](#requirements)). It is not a
general screen-sharing tool.

## How it works

- **Discovery and pairing.** annexd broadcasts a small beacon on the LAN (UDP 47800). The Surface connects
  to it over TCP (47801) with a Noise `XX` handshake. The first time, both screens show the same 4-digit
  code and Plasma shows an Accept/Reject notification. After that, the keys are remembered on both sides and
  the Surface connects without asking. If several PCs run annexd, the Surface asks which one to use. Nothing unpaired can see the screen or send input.
- **Encryption.** Video, touch and control are all encrypted and authenticated (Noise; ChaCha20-Poly1305).
- **Video.** H.264 from NVENC, split into datagrams that never fragment. Lost datagrams are fetched again
  with NACKs, so a keyframe is only needed after a real outage.
- **Display.** Decoded frames go from the decoder to the screen as dmabufs, with no CPU copies, straight onto
  a hardware plane. Presentation uses a small elastic queue, so every frame is shown for exactly one vblank.
  Skipped and repeated vblanks are counted.
- **Touch.** Each touch gets a circle drawn on the Surface at once, without waiting for the PC. The touch is
  then sent to the PC and injected through the RemoteDesktop portal (libei).
- **Tray icon.** On Plasma, annexd's tray icon shows whether a device is connected. Its menu shows the frame rate,
  bitrate and connection time, and disconnects: the PC then can't be found until you allow connections again.
- **Sleep and wake.** When the PC goes to sleep while the Surface is connected, the Surface goes to sleep too. When the
  PC wakes, it wakes the Surface over Wi-Fi with magic packets, and the picture comes back by itself. A lost connection
  never puts the Surface to sleep. With rtshell, annex stays visible over the Surface's lock screen; leaving it needs the password.
- **No configuration.** No config files, and no IP addresses or ports to type. Environment variables exist
  only for debugging.

The design and its decisions are in [docs/PLAN.md](docs/PLAN.md). Measurements and the current state are in
[docs/next-session.md](docs/next-session.md).

## Status

Working end to end over 5 GHz Wi-Fi. Numbers measured on the device:
- fewer than 1 skipped or repeated vblank per 10 s
- about 45-65 ms median from capture on the PC to the frame shown on the Surface, depending on the Wi-Fi
- touch reaches the PC in 0.3-2.5 ms median
- the Surface app uses about 13-20 % of one core

Status screens, reconnects after the daemon restarts, a systemd user unit and packages are done.

Sleeping and waking with the PC is new: in the first real test, with the PC asleep for 20 s, the picture was back about
12 s after the PC woke. Longer sleeps are untested.

Not done yet: following the Surface's rotation (portrait mode).

## Requirements

**PC**
- Linux with KDE Plasma 6 on Wayland. annexd uses KWin's `zkde_screencast` protocol to create the virtual
  monitor, and the KDE portal for touch input.
- An NVIDIA GPU with NVENC, used through FFmpeg.
- PipeWire.

**Or a Mac** (experimental, without touch)
- Apple silicon with a recent macOS (tested on macOS 27.2). `just mac-install` installs `annexd.app` and starts it at login; it needs the
  Screen Recording permission. The virtual monitor uses a private macOS API. The Surface doesn't sleep and wake with a Mac.

**Surface RT**
- Linux with a kernel that has the `tegra_vde` decoder driver.
- rtshell, a Smithay-based Wayland compositor that can show YU12 dmabufs on the overlay plane.

The Surface side comes from a separate project and isn't published here.

**Network**
- Both devices on the same LAN.
- The PC must accept TCP 47801 from the LAN and be allowed to send UDP broadcasts.
- To wake the Surface with the PC: wake on WLAN (magic packet) turned on for the Surface's Wi-Fi connection, with a kernel
  that supports it, and proxy ARP on the access point, so the PC can still reach the Surface while it sleeps.

## Building

The workspace builds with the Rust toolchain pinned in `rust-toolchain.toml`. It uses
[just](https://github.com/casey/just):

```sh
just check     # rustfmt, clippy -D warnings, tests
just daemon    # run annexd
just view      # annex-view: an x86 test viewer (FFmpeg software decode); the left mouse button acts as touch
```

`just surface` cross-builds the Surface app for `armv7-unknown-linux-gnueabihf`. It needs a clang + lld
linker wrapper and a sysroot from the Surface's own setup.

On Arch, [dist/arch/PKGBUILD](dist/arch/PKGBUILD) packages annexd with its systemd user unit,
`annexd.service`. The unit starts with the Plasma session.

## Layout

| Path | What |
|---|---|
| `crates/annex-proto` | Wire format: packetising, reassembly, NACK tracking, retransmit history, pacing, Noise handshake and pairing codes. No I/O; also builds for armv7. |
| `crates/annex-keys` | Key store (`~/.local/state/<app>/`). |
| `crates/annexd` | PC daemon: virtual output, PipeWire capture, NVENC, sender, sessions, notifications, tray icon, touch injection. |
| `crates/annex-view` | x86 test viewer. |
| `crates/annex` | Surface app: networking, tegra_vde decode, display, touch, status screens. |
| `dist/` | Icons, systemd user unit, macOS app files and the Arch PKGBUILD. |
| `docs/` | Design (`PLAN.md`) and working notes. |

## Licence

MIT, see [LICENSE](LICENSE).

The status-screen font bitmaps are baked from Noto Sans Light, which is under the SIL Open Font License 1.1.
See [crates/annex/fonts/OFL.txt](crates/annex/fonts/OFL.txt).
