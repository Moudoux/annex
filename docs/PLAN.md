# annex: plan

The Surface RT as a wireless third monitor for the Arch PC. A daemon on the PC creates a
virtual 1366x768 monitor in KDE, encodes it with NVENC and streams it over the LAN. A
fullscreen app on the Surface (launched from rtshell) decodes it in hardware, shows it at
60 Hz, and sends multi-touch back, which the PC injects as a real touchscreen on that
monitor. Pairing is automatic over a LAN broadcast, with one confirmation the first time.

Status: plan agreed in outline 2026-12-10. M0 done 2026-12-10. M1 done 2026-12-11 (annexd streams to
annex-view on loopback; next-session.md has the numbers). M2 done 2026-12-11 (pairing, encryption, LAN, touch from annex-view). NACK + retransmit done
2026-12-11. Next: M3 (steps in section 7).

## 1. Hard invariants

1. **Native resolution, stable 60 Hz.** The virtual monitor is exactly 1366x768 at 60 Hz. No
   scaling on either side. While the picture changes, every frame KWin produces is shown on
   the Surface, in order, one vblank each: skipped or repeated vblanks are counted
   (`annex --stats`) and must stay under 1 per 10 s on a quiet network. (decided 2026-12-10;
   "stable" added by the user 2026-12-10)
2. **Follows the Surface's rotation.** Turning the Surface turns the PC monitor (1366x768 <->
   768x1366) automatically, using rtshell's auto-rotate. See 4.6. (decided 2026-12-10)
3. **No configuration.** No config file is needed; no IPs or ports typed. Defaults are in
   code. Env vars only for debugging. (decided 2026-12-10)
4. **Pair once, then automatic.** Nothing on the LAN can inject input or see the screen
   without having been accepted once on the PC. The first pairing shows a 4-digit code on
   both screens plus a KDE notification with Accept/Reject. Keys are remembered on both
   sides. (decided 2026-12-10)
5. **Encrypted link.** Video, touch and control are encrypted and authenticated (Noise,
   ChaCha20-Poly1305). Wi-Fi WPA2 alone doesn't stop other LAN devices. (decided 2026-12-10)
6. **No CPU pixel copies on the Surface.** Decoded frames go from the hardware decoder to
   the screen as dmabufs. A full-frame CPU copy costs ~8 ms there (surface-rt notes/04),
   half the frame budget.
7. **Touch feedback is local.** The touch circle is drawn on the Surface the moment the
   finger lands, never waiting for the PC.
8. **PC side: Wayland + KDE Plasma 6 only.** Daemon/CLI only, no GUI. (decided 2026-12-10)
9. **No root at run time** on either machine. Anything that needs a system change (a
   package, a udev rule) goes through system-config (PC) or the `[surface]` repo / user-run
   scripts (Surface).

## 2. Targets and budget

| | PC | Surface RT |
|---|---|---|
| Hardware | RTX 4070 SUPER (NVENC), wired Ethernet | Tegra 3 (4x Cortex-A9, 2 GB), Marvell 88W8797 Wi-Fi (2x2 11n), tegra_vde H.264 decoder |
| OS | Arch, KDE Plasma 6.8.4, KWin, PipeWire 1.6, xdg-desktop-portal-kde 6.8.4, libei 1.6 | Arch Linux ARM, own kernel, rtshell (Smithay) on grate (GLES 2.0) |
| Rust target | x86_64-unknown-linux-gnu | armv7-unknown-linux-gnueabihf (cross-built; `~/Desktop/surface-rt/build/shell/build.sh` pattern) |

Budget (targets; checked in milestone 0 and after each milestone):

- Glass-to-glass latency (PC frame rendered to Surface photons): < 50 ms median, < 80 ms p99.
  On the AP's 5 GHz ch 52 / 80 MHz the user accepts ~55-60 ms median for now (2026-12-11): its
  ~37 ms pauses need a playout delay of ~40-45 ms (4.4); ch 132 / 40 MHz would fit < 50 ms.
- Touch to PC injection: < 10 ms median over Wi-Fi.
- Bitrate: 8-15 Mbit/s for normal desktop use, capped at 20 Mbit/s. Near 0 when idle
  (KWin sends no frames when nothing changes).
- Surface CPU: < 25% of one core while streaming. Surface RSS < 30 MB.
- PC CPU: < 5% of one core. PC RSS < 50 MB idle, **< 300 MB while streaming** (changed
  2026-12-11: the NVIDIA CUDA context alone is ~120 MB; `nvEncodeAPI` directly would save maybe
  50 MB, not worth it).
- Frames: 60 Hz, < 1 dropped frame per 10 s on a quiet network.

## 3. Facts already known (2026-12-10)

PC (checked):
- Portal `ScreenCast.AvailableSourceTypes = 7` (monitor | window | **virtual**), version 5.
- Portal `RemoteDesktop.AvailableDeviceTypes = 7` (keyboard | pointer | **touchscreen**),
  version 2 (has `ConnectToEIS`, so input goes through libei).
- `h264_nvenc` / `hevc_nvenc` / `av1_nvenc` in FFmpeg 9.1. The NVIDIA VA-API driver is
  decode only, so VA-API encode is out.
- The portal's virtual source can't be 1366x768: xdg-desktop-portal-kde 6.8.4 offers a fixed
  list in its dialog (closest 1368x768, default 1920x1080) and the app can't pass a size
  (only via its own restore data). (M0.4, 2026-12-10)
- KWin's private `zkde_screencast_unstable_v1` v6 (`stream_virtual_output_with_description`,
  exact width/height) gives exactly 1366x768 @ 60.00 Hz. KWin 6.8.4 restricts it only for
  **sandboxed** clients (`wayland_server.cpp` `allowInterface`), so annexd needs no .desktop
  file. The old `X-KDE-Wayland-Interfaces` note doesn't apply to unsandboxed apps. (M0.4)
- KScreen remembers a virtual output's position and rotation by name (`Virtual-<name>`):
  same name = same place next time. (M0.4)
- The inbound firewall (system-config `files/etc/nftables.conf`) drops everything from the LAN
  except mDNS and Spotify; OpenSnitch asks about new outbound programs.
- PC is wired (192.168.1.159/24); the Surface joins over Wi-Fi on the same /24.

Surface (from surface-rt notes):
- Wi-Fi associated at MCS15, 144 Mbit/s on 2.4 GHz (notes/08). Real throughput not measured.
  mwifiex has had command timeouts with power saving (notes/04).
- `tegra_vde` loads; "works for a subset from userspace" (ROADMAP.md). Never used by us.
- Display controller: primary plane 67 (RGB), **overlay plane 76 (RGB + YUV)**, cursor 87
  (notes/12). rtshell scans out a single fullscreen dmabuf on the primary plane today.
- rtshell runs fullscreen apps with direct scanout; Chromium scrolls at 61 fps that way.
- rtshell grabs edge swipes (bottom = Home, left = previous app, top = close).

## 4. Architecture

```
PC (annexd)                                          Surface (annex)
 zkde_screencast virtual output 1366x768 (KWin)       wayland client, fullscreen in rtshell
   -> PipeWire stream (BGRx, SHM first)                 UDP rx -> reassemble -> decode queue
   -> CUDA upload (+ transpose if portrait)             tegra_vde (V4L2 stateless) -> YU12 dmabuf
   -> NVENC H.264 (low latency, no B-frames)
   -> packetise, encrypt -> UDP ------------------->    -> wl_surface (linux-dmabuf) at vblank
 libei (portal RemoteDesktop ConnectToEIS)  <---- TCP   touch -> local circle (subsurface)
   touch down/motion/up on the virtual monitor          -> encrypt -> TCP control
 UDP broadcast beacon every 1 s ------------------->    listen, pick the paired PC, connect
```

### 4.1 Discovery and pairing

- PC broadcasts a beacon on UDP port 47800 to 255.255.255.255 every 1 s while running:
  `"ANNX"`, protocol version, flags, TCP port (47801), the static public key (32 B, whole: it
  is public, so no hash is needed), PC name (<= 63 B). Unauthenticated; the handshake proves
  the key. (decided 2026-12-11)
- M1 ran on loopback only (no Noise yet). **From M2** (2026-12-11) annexd listens on
  0.0.0.0:47801 and broadcasts the beacon to 255.255.255.255, plus a copy to 127.0.0.1 (the
  PC's own firewall drops its looped-back broadcast, so a local annex-view would see nothing).
  No beacon flags are defined (M1's `INSECURE` is gone).
- The Surface listens on 47800, and also tries the PCs it streamed from before (up to 4, `~/.cache/annex/last-pc`)
  directly at their last address. **Choosing** (2026-12-12, `net/discover.rs`): after the first PC is in sight,
  others get 1.3 s to show up (a beacon interval plus Wi-Fi delay). One PC, paired or new: taken without asking.
  Several: the "Which PC?" screen, a card per PC (last used first, then paired, then new; at most 5), a tap
  connects. A PC not heard for 5 s leaves the list; if one is left, it is taken. After a lost stream, or while a PC is
  busy or failing, only that PC is considered for 10 s, so an annexd restart never asks; a tap on the
  Reconnecting/Busy/Failed screen ends that for good (the screen then says "Looking for your PC"), and a PC that was
  merely in sight and fails to connect isn't stuck to (2026-12-14). Beacons are unauthenticated: a fake one can make the question appear, nothing more.
  The cost is launch time: ~1.7 s to the first frame instead of ~0.6 s.
- Control channel: TCP, `TCP_NODELAY`, Noise `XX` handshake (x25519, ChaCha20-Poly1305,
  BLAKE2s) with static keys on both sides.
- First contact (unknown peer key): both sides show the same 4-digit code derived from the
  handshake hash. **Commitment** (decided 2026-12-11): in XX the initiator sends its static key last,
  after seeing the responder's, so a man in the middle could grind its static key (~10^4 tries,
  milliseconds) until both codes match. So message 1's payload is `BLAKE2s("annex commit" ‖ s_pub ‖ N)`
  (N = 16 random bytes), message 2's is empty, message 3's is N; the responder checks N and the
  received static key against the commitment. Payloads have fixed lengths. Each side's code then
  depends on a value the attacker fixed before seeing the other side's randomness: 1 in 10^4 per
  attempt. Code = `BLAKE2s("annex code" ‖ h)` (final handshake hash) as u64 mod 10000. Prologue
  `"annex" ‖ version`. The PC sends a KDE notification (org.freedesktop.Notifications with
  Accept/Reject actions). On Accept both store the peer's public key. Later connections
  with a known key are accepted silently.
- Keys: PC `~/.local/state/annex/` (key file 0600 + `peers`), Surface the same path.
  `annex-view` uses `~/.local/state/annex-view/` so it doesn't share annexd's key on the same PC.
  Directories 0700, files 0600, written by rename. Key material is never logged.
- PC session order (M2): handshake (3 s) -> busy? `Bye(Busy)` -> `Hello` -> known key: `Welcome`;
  ignored key: `Bye(Rejected)`; unknown: `PairPending` + notification, pings answered while
  waiting; Accept stores the key and sends `Welcome`. The viewer stores the PC's key on `Welcome`,
  prefers beacons with a known key, and checks the handshake's key against the beacon's.
- Reject or 60 s timeout: the peer is ignored until the daemon restarts.
- The Surface app (M3 step 4, 2026-12-12) never gives up: discovery waits for beacons as long as it runs;
  after a lost stream (annexd closed, `Bye`, 3 s silence) it searches again. `Busy`: again after 2 s
  (annexd frees a dead session after 3 s of silence); `Version`/`Failed`: after 5 s; `Rejected` (or the
  pairing timeout, told apart by >= 59 s after `PairPending`): no automatic retry (it would re-ask the PC's
  user on every annexd restart), a tap on the screen tries again (decided by the user). annexd allows one
  viewer at a time; its busy flag was cleared by any refusal until 2026-12-12 (fixed, see next-session).

### 4.2 Media transport

- Video over UDP, one socket. Each encoded frame is split into packets of at most
  1200 bytes payload. Header: session id, frame number, packet index/count, flags
  (keyframe), PC capture timestamp. Encrypted per packet with keys derived from the Noise
  handshake (nonce = 64-bit packet counter, so packets decrypt independently).
- Wire format (decided 2026-12-11, `annex-proto`, all little-endian, fixed layouts):
  - clear text 16 B: kind (1 video, 2 keep-alive), version, reserved u16, session u32,
    counter u64 (the nonce). Inner 20 B, **encrypted from M2** together with the payload, so
    it can't be tampered with: frame u32, index u16, count u16, flags u8, pad 3, capture time
    u64 (PC CLOCK_MONOTONIC, us). Then <= 1200 B payload, then the 16 B tag (M2). Max datagram
    1252 B (1280 with IP/UDP): never fragments. Max frame 2 MiB (the Surface's bitstream buffer).
  - Fragment `i` is bytes `[i * 1200, ...)` of the frame, so the receiver writes it straight
    into place (on the Surface: the bitstream GEM buffer).
  - Keep-alive 10 ms after a frame that nothing follows, then every 1 s: names the last frame
    sent, so a frame lost entirely before a pause is noticed (and requested) quickly.
  - Receiver (from the NACK work, 2026-12-11): at most four frames pending; a packet of a
    fifth, giving up on one of its datagrams (60 ms after it went missing), or 70 ms without
    a packet declares the oldest lost. Frames go out in order; a P-frame only if the one
    before it went out; a complete P-frame after never-seen frames waits while datagrams
    before it are still requested; a complete keyframe supersedes older pending frames.
    Frame numbers start at 0 each session.
  - M2 nonces: one Noise key per direction for both channels; snow's stateless transport with
    TCP nonces counting from 0 and UDP nonces `2^63 + counter`, so they never collide.
  - snow's transport can't authenticate associated data, so the outer `kind` is repeated in the
    first pad byte of the inner header and checked after decryption; the counter is the nonce
    (authenticated); a changed session only gets the packet dropped. The receiver keeps a
    sliding replay window over the counter (old datagrams of the same session would decrypt).
- Keyframe requests (decided 2026-12-11): the viewer asks at once when it needs one (not in
  the first 500 ms of a session: the stream starts with one), then every 500 ms while it
  still needs one (the keyframe may be lost too). The request carries the last decoded frame;
  annexd skips it if a newer keyframe went out < 500 ms ago, and forces at most one per 500 ms.
- Control channel (TCP): `u16` length + body (one Noise message from M2), body = type byte +
  fixed fields: Hello (version, UDP port), Welcome (session, 1366, 768), KeyframeRequest,
  Ping/Pong (viewer every 1 s; Pong carries the PC clock for the offset), Bye (reason),
  Nack (ranges of datagram counters; from PROTOCOL_VERSION 3), Sleep / Sleeping (4.8; from version 4). Either
  side drops the session after 3 s of silence. One viewer at a time; others get Bye(Busy).
- **Loss strategy (decided 2026-12-11, after M2; built the same day): NACK + retransmit** of
  missing datagrams, with the keyframe re-request as fallback; intra refresh only if bursts
  still break the budget. `annex-proto` `nack.rs` (viewer), `retransmit.rs` (PC):
  - Datagrams are named by counter: counters are consecutive, and a frame's datagrams
    have consecutive counters, so fragment `i` of a frame is `counter(j) + i - j`.
  - The viewer asks at once when a gap in the counters shows, and for an incomplete frame's
    tail after 2 ms without a datagram of it (pacing sends a group every ~0.26 ms). It asks
    again every `clamp(2 * rtt + 2 ms, 4, 20 ms)` and gives up 60 ms after the datagram went
    missing (the frame is lost; keyframe request). A gap of more than 256 datagrams is an
    outage: given up at once, never requested.
  - `Nack` on the control channel (TCP; reliable, already encrypted, no new port): 1-32
    ranges of `first counter u64, len u16`. Plan B if TCP's tail-loss probe hurts on Wi-Fi:
    a UDP NACK.
  - The PC keeps the last 16 frames' sealed datagrams (at most 2 MiB) and the last 4
    keep-alives, and resends the same bytes: the viewer's replay window accepts a counter it
    never saw, and drops the second copy if the original was only late. At most 256
    datagrams per `Nack`. Retransmits are paced and go out before the rest of the frame
    being sent.
- Loss (M1 behaviour): a frame with a missing packet is dropped. The Surface asks for a fresh keyframe on
  the control channel (rate-limited to 2/s). Plan B if keyframes are too big for Wi-Fi
  bursts: NVENC intra refresh (whole picture refreshed over ~0.5 s, no big I-frames). It
  depends on what tegra_vde supports, checked in milestone 0: intra refresh decodes fine.
  M0.1 (5 GHz, 2026-12-10): loss comes in bursts of 10-100 ms roughly every 30 s, nothing
  in between; how to hide those is open (section 8).
- The PC paces sending (no 100 kB bursts into the Wi-Fi queue): spread packets over ~4 ms.
  Implemented as a rate: groups of ~4 datagrams (4.8 kB) at 150 Mbit/s, so a 70 kB keyframe
  takes ~3.7 ms and a 25 kB frame ~1.3 ms (`ANNEX_PACE_MBPS` to change it while debugging).
- Touch and control over the TCP channel: small, must not be lost, and a retransmit on a
  LAN costs a few ms. `Touch` = one frame of up to 10 contacts (id, down/motion/up/cancel,
  x/y as u16 over the surface in its current orientation). annexd starts the portal at the
  first paired session and keeps it; a Down for a contact still down lifts it first; at
  session end all contacts are lifted. (M2)

### 4.3 PC daemon (`annexd`)

- Monitor: KWin `zkde_screencast_unstable_v1.stream_virtual_output_with_description`
  ("annex", "Surface RT", 1366x768, scale 1, cursor embedded). annexd is a plain Wayland
  client for this. (decided 2026-12-10 after M0.4; the portal's virtual source can't be 1366)
- Input: one portal `RemoteDesktop` session, device type touchscreen only, persist mode 2;
  the restore token is stored in `~/.local/state/annex/`, so the permission prompt appears
  only the first time (with the token: portal + EIS ready in 14 ms, no prompt).
- PipeWire stream from KWin's node (format BGRx, max 60 fps; SHM and dmabuf offered):
  start with SHM/memfd BGRx (upload measured below), dmabuf->CUDA import only if
  measurements say so.
- Encoder: FFmpeg `h264_nvenc` (input `bgr0`, colour conversion on the GPU), preset p1,
  tune `ull`, `zerolatency`, no B-frames, `delay 0`, CBR/VBR capped at 20 Mbit/s, one slice,
  **Main profile with CAVLC (`-coder cavlc`), Level 4.2** (M0.2, 2026-12-10: tegra_vde has
  no CABAC, the driver rejects it as "unsupported by hardware", and no High; Baseline and
  Main+CAVLC, with and without intra refresh, decode bit-exact). Infinite GOP + keyframe on
  request. As built (2026-12-11): VBR 12 Mbit/s average, 20 max, VBV 666 kbit (two frames at
  the cap), `g` = 2^31-1, `forced-idr`; time base 1 us with capture times as pts (frames come
  only on damage). Checked in the output: Main, level 4.2, `entropy_coding_mode_flag` 0, one
  slice, 3 ref frames, coded 1376 with right crop 10, one IDR per session unless requested.
- Threads (2026-12-11): tokio current-thread for TCP + beacon; per session a Wayland thread
  holding the zkde output, the PipeWire main loop encoding in its process callback (one copy
  into the AVFrame; NVENC uploads), and a sender thread (packetise, pace, keep-alive, stats).
- Debugging: `ANNEX_TEST_SOURCE=<raw bgr0 1366x768 clip>|pattern` replaces KWin with a 60 Hz
  source (a locked session paints nothing on the virtual output); `ANNEX_LOG=debug`.
- Frames only when KWin sends them (damage). On no new frame for 1 s send a small
  keep-alive so the Surface knows the link is up.
- A coarse picture is refined (`refine.rs`, built 2026-12-12; macOS: 4.7): a sudden large change hits the
  VBV, so its frame has QP ~29 (37 dB) and would stay until the next change. When nothing new came for 50 ms
  and NVENC's average QP of the last frame is above 12, the same picture is encoded again every ~17 ms until it is
  at 12 or below (at most 20 times; measured 11-12 times, ~250 KB, 48 dB). Drags and small changes (cursor, typing)
  run at QP ~5 and get no repeats. Not a forced keyframe: that makes the picture worse (the VBV again).
- Input: `ConnectToEIS` -> libei. KWin's "eis absolute device" (touch + absolute pointer)
  has one region per output, `mapping_id` = output name (`Virtual-annex`), in global logical
  pixels; KWin rebuilds the device when outputs change. Touch positions arrive normalised
  0..1 in the Surface's current orientation and are mapped into that region. Up to 10
  contacts. (M0.5: a libei drag landed pixel-exact on the virtual monitor.)
- The virtual monitor exists only while a Surface is connected (stream closed on
  disconnect, so KDE removes the monitor and moves windows back).
- Firewall: the Surface's TCP connection to annexd's port needs one LAN-only accept rule in
  system-config's nftables.conf (`lan` chain), and OpenSnitch an allow rule for annexd. Video
  is sent from the PC (outbound), so it needs no inbound rule. (M1)
- Runs as a systemd user service; logs to the journal.
- Tray icon (`tray.rs`, added 2026-12-13; texts in `status.rs`): a StatusNotifierItem written on `zbus` (its `service`
  feature, no new crate). One icon per state: connected, not connected, a device asks to pair, connections off. The
  menu has the state, fps / Mbit/s / time connected (once a second, only while connected), Disconnect and Quit.
  **Disconnect turns connections off**: the Surface reconnects by itself within a second of a `Bye`, so annexd also
  closes the control port and stops the beacon until "Allow connections". To the Surface that looks like a PC
  that is off (no wire change). Not remembered: annexd starts with connections on. Quit is a clean exit, so systemd
  doesn't restart it before the next login. macOS: 4.7.

### 4.4 Surface app (`annex`)

- Wayland client for rtshell: xdg-toplevel fullscreen, `.desktop` entry so it's on Home.
- While running: idle inhibit (no screen dimming). Wi-Fi power save: **off for good through the
  Surface's NetworkManager connection** (`802-11-wireless.powersave = disable` on "Annex", set by the
  user 2026-12-11; decided 2026-12-12 to keep it that way instead of annex toggling it over D-Bus: no
  zbus on the Surface, no polkit question; costs some battery while idle on that network).
- Decode: tegra_vde through the V4L2 stateless H.264 API (request API). **All V4L2 buffers
  (capture and bitstream) are tegra-drm GEM buffers** allocated on `/dev/dri/renderD128` (no
  root) and imported as DMABUF; the bitstream is written through a write-combined mmap. The
  capture dmabufs (YM12: 3-plane YU12, pitch 1376/688, coded 1376x768) are attached to the
  wl_surface with linux-dmabuf. Driver-allocated MMAP buffers are cached (`vb2_dma_sg` with the
  IOMMU) and cost ~9 ms CPU per frame in cache maintenance; DMABUF on both queues ~0.9 ms
  (M0.3, 2026-12-10). The bitstream buffer must be >= 2 MiB (driver minimum). Two options,
  decided by milestone 0:
  a. GStreamer `v4l2slh264dec` + appsink (dmabuf) — mature parser, but a big dependency.
  b. Own Rust code: an H.264 SPS/PPS/slice-header parser + V4L2 request ioctls. More work,
     no GStreamer, full control. **Decided 2026-12-11: (b)** (`scratch/m0/vdec` is bit-exact at
     ~0.9 ms/frame; GStreamer's element allocates MMAP buffers). Preferred if (a) proves tegra_vde works and the slice
     parameters stay simple (one slice, no B-frames, CAVLC only: tegra_vde has no CABAC).
- Presentation (**changed 2026-12-12 evening: an elastic FIFO with a come-down rule**, `elastic.rs`;
  10 s window, 1.5x margin kept as the default by the user over the lower-latency 5 s / 1x, next-session
  "Display events: the elastic FIFO"): decoded
  frames queue and one is committed per frame callback (at once if no callback is pending), so annex follows
  rtshell's own render cadence (its animations, Home and stalls can't knock it out of step; commit->shown two
  vblanks: rtshell shows a commit that arrives while it has a flip pending one vblank later). A late frame is
  shown a vblank late (one repeat) and latency rises a vblank; it comes back down by dropping one frame once
  every frame shown over the last 10 s could have made the vblank before with 1.5x the jitter margin to spare
  (margin: p90-p5 of arrival over 10 s, 2-12 ms). At most 3 queued; after a stall only the newest is kept.
  Why: the mailbox before it (a new frame replaces one not committed yet; decided 2026-12-12 morning after it
  beat the adaptive playout delay, 0.02/0.12 events per 10 s in M3) gives skip+repeat pairs at its edge when
  arrival jitter is wide: on 2026-12-12's channel (network p99 ~35 ms vs ~10 in M3) 7.08 per 10 s on the clip,
  where the elastic FIFO measured 0.25 (motion 0.64), at p50 64-66 ms instead of 44 (on M3's traces both sit at
  43-53 ms). `--mailbox` keeps it. The adaptive delay (`pacing.rs`, `--scheduler`, 0.14 events, 58.3 ms in M3)
  and a timer-driven FIFO (`fifo.rs`, `--fifo`: got stuck a vblank late after Control Center, it has to guess
  rtshell's state) stay as debug options; `annex --replay TRACE` simulates those two on recorded traces
  (`--trace`), `scratch/m4/sim/sim3.py` the callback-driven ones with rtshell's measured commit handling. A
  buffer the display holds is never decoded into: a capture buffer goes back to V4L2 use only after
  `wl_buffer.release` (11 capture buffers then; 12 since 2026-12-14, room for 4 reference frames whatever the first PC's encoder uses). Lower latency would need a quieter Wi-Fi channel, or rtshell to
  render late in the vblank interval (surface-rt).
- 1366 isn't a multiple of 16: the stream is coded at 1376x768 with SPS cropping to 1366;
  the Wayland buffer uses a viewport or the crop (checked in milestone 0).
- Touch: `wl_touch` down/motion/up/frame/cancel -> normalised positions -> control channel.
  Each contact gets a feedback circle like Windows 8: a soft translucent disc that appears
  at once where the finger lands and fades and shrinks out over 250 ms after lift.
  **Circles for taps and touch starts only (decided 2026-12-12 by the user, after measuring)**:
  the circle stays pinned at the down point; once the finger is more than 10 px from it the
  circle fades at once and that contact shows nothing more; each contact on its own; no hold
  limit (`circles::Tracker`). Why: circles that followed a dragging finger cost the video 5-10x
  more skips+repeats (16.5-28 vs 2-5.5 per 10 s) and rtshell ~20 % instead of ~12 % of a core,
  mechanism not found; with the rule drags measure like no circles (0-2 per 10 s, rtshell 14 %).
  Circles that do show (taps) cost rtshell +7-9 % of a core while shown, the video nothing
  measurable. Drawn in small wl_subsurfaces (one per circle, 80x80 px, ARGB SHM, images drawn
  once); a change gets a bare parent commit at once (default since 2026-12-12: folding it into
  the next video commit measured no better and shows the circle a vblank later: 24 vs 39 ms
  after a tap). rtshell composites only while a circle is shown; otherwise the video stays in
  direct scanout.
- Status screens when not streaming (**built 2026-12-12**, M3 step 4; layouts agreed with the user):
  "Looking for your PC…" / "Reconnecting to PC…", "Pair with PC" + the 4-digit code (waiting for Accept),
  "PC didn't accept this device" / "No answer from PC" (tap to try again), "PC is showing on another
  device", "Can't show PC" (version, capture failure, a chosen PC that doesn't answer), "Which PC?" (4.1),
  "Connecting to PC…" (after choosing), "Connected to PC" until the first frame. Static, in
  the fullscreen window: an XRGB8888 SHM buffer (at most two), drawn once per screen on the CPU with an
  own bitmap font (Noto Sans Light, what rtshell's UI font resolves to, baked on the PC by
  `crates/annex/fonts/bake.py`; no font library), rtshell's dark theme colours. rtshell composites it; the
  first video frame replaces it (direct scanout again) and the SHM pool is freed. The decoder and its
  buffers outlive sessions. Idle inhibit only while video, pairing or "Connected" shows (a Surface left
  searching may blank). Started from Home, logs go to the journal. Measured: first screen ~130-180 ms after
  the process starts, launch -> first frame 0.7-1.6 s (mostly the 1 Hz beacon), searching costs 0.55 % of a
  core (rtshell 0.35 %).

### 4.5 Changes needed in rtshell (surface-rt project)

1. **YU12 dmabufs on the overlay plane (76)** for a fullscreen client. rtshell today offers
   only formats grate's GL can import (AR24 AB24 XR24 XB24 AR15 AR12 RG16 AYUV XYUV: no YU12,
   M0.3) and rejects other buffers, so it needs YU12 LINEAR in the scanout tranche and import
   check, plus a scanout-only render element for such a surface. There is **no GPU fallback**
   (grate can't sample YU12): when the video can't be on a plane (animations, Overview) rtshell
   shows black or a placeholder. **Underlay** (decided 2026-12-10, M0.3): the video plane goes
   below the primary (overlay 76 zpos 0, primary 67 zpos 1) and rtshell keeps compositing its UI
   (touch circles, banners, OSK) on the primary, transparent (alpha 0) where the video shows.
   Tested from vdec's own KMS code: full-screen YU12 on 76 works, and Tegra30 blends the AR24
   primary's per-pixel alpha over it, including partial alpha (50 % band see-through).
   Fallbacks not needed: plane 87 also takes YU12, and planes have `colorkey.*` properties.
2. **Edge gestures while annex is in front.** **Decided 2026-12-11: (a) only the bottom edge**
   stays rtshell's (release = Home, hold = Overview); top, left and right edge touches go to annex
   (the PC). Why: the top 16 px hold maximized windows' title bars (rtshell's top pull would
   close annex), the right 16 px their scrollbars; Control Center stays reachable from Home or
   Super+A. Rejected (b) (all edges through, 3-finger exit): no plain touch route home without
   the Type Cover, and it clashes with the PC's own multi-finger gestures. Cost: swipes up that
   start in the bottom 16 px of the PC monitor don't reach the PC (taps do: rtshell replays edge
   taps). rtshell: an edge mask for app_id `annex` (surface-rt session); check there that a
   bottom-zone touch that locks sideways is replayed to the app, not swallowed. Needed by M3
   step 3 (touch). **Done 2026-12-12**: rtshell config `[input] edge_bottom_only = ["annex"]` (its default), checked
   on the device (next-session "M3 step 3").
3. Optional: `wp_presentation` feedback for latency measurement, if rtshell lacks it.
4. Direct scanout of a fullscreen buffer whose `wl_surface.set_buffer_transform` matches
   the output's rotation (see 4.6), so a portrait annex stays in direct scanout. **Required**:
   the planes rotate only 0/180 (+ reflections) and the YU12 buffer can't be composited.
   Smithay already computes plane transform = buffer transform x inverse output transform =
   Normal in that case (M0.3, from code; untested).
5. **A 60.00 Hz mode on the panel** (decided 2026-12-10, M0.3). The LVDS panel's preferred mode
   (71.98 MHz, 1542 x 778) really runs at **61.83 Hz**: the display clock comes from pll_p
   (408 MHz) divided in half steps, so it gets 408 / 5.5 = 74.18 MHz. KWin's virtual output is
   fixed at 60 Hz (zkde_screencast has no refresh argument), and a 60 Hz source on a 61.8 Hz
   panel repeats ~1.8 frames/s. So rtshell sets a custom mode with more blanking at the same
   clock: **htotal 1567, vtotal 789, clock 74181 kHz** (syncs unchanged; nominal 60.00003 Hz,
   measured 59.9905 Hz against the monotonic clock). The clock must be requested just below
   74.1818 MHz, or the divider rounds to 5.0 (81.6 MHz). The whole session then runs at 60 Hz.
   Tested with vdec: no visible difference from the native mode. Alternatives rejected: a KWin
   patch for a 61.8 Hz virtual output (a maintained distro patch); a kernel change to use
   pll_d (surface-rt kernel, could still be done there later).

### 4.6 Rotation

- rtshell already auto-rotates (iio-sensor-proxy, surface-rt notes/20). annex learns the
  orientation from rtshell (output transform / fullscreen configure size) and sends it to
  the PC on the control channel.
- annexd rotates the virtual output to match (KWin output management, as `kscreen-doctor
  output.Virtual-annex.rotation.left` does, 22 ms) and sets it explicitly at every start,
  because KScreen remembers the last rotation by name. Windows stay on the monitor.
- KWin then streams the monitor upright (768x1366). annexd turns it back to the panel's
  orientation on the GPU (`transpose_cuda`, no measurable cost at ~800 fps) before NVENC,
  so the stream is always 1366x768 (coded 1376x768) and the Surface decoder never changes
  size. annex attaches it with a buffer transform, so rtshell can scan it out unrotated
  (4.5.4).
- Touch: annex sends positions normalised in its own (rotated) surface coordinates, which
  match the rotated region on the PC directly.
- During the switch: one keyframe after the change; the Surface keeps the old picture
  until the first rotated frame arrives.

### 4.7 macOS daemon

`annexd` also runs on a Mac (Apple silicon; added 2026-12-12; written for macOS 14.4+, tested only on
27.2, M1 Pro). Protocol, session, sender and the Surface app are the same; the platform modules
(`capture`, `encode`, `input`, `notify`, `screencast`, `sleep`, `tray`) have macOS versions with the same interfaces
in `crates/annexd/src/mac/`, chosen in `main.rs`.

- **No touch** (decided 2026-12-12, confirmed 2026-12-14: no mouse emulation either): macOS has no public multi-touch injection. Touches are ignored;
  the Surface still draws its circles.
- Monitor: `CGVirtualDisplay`, a private CoreGraphics class, looked up at run time. The reported size
  is 320x180 mm (108 ppi): with the real 235 mm macOS picks a scaled 1024x576 mode. macOS remembers
  the mode by vendor/product/serial, so a new size needs a new `SERIAL`. Setting the mode from
  annexd doesn't work reliably (the process's display list goes stale). `capture.rs` refuses to
  stream a monitor that isn't native.
- Capture: ScreenCaptureKit, BGRA IOSurfaces straight to the encoder, frames only on changes.
- Encoder: VideoToolbox, Main + CAVLC, one slice, 1 ref frame, 12 Mbit/s average. BT.601 has to be set
  twice: `YCbCrMatrix` only labels the stream, `PixelTransferProperties` does the conversion.
  `DataRateLimits` together with the latter breaks the rate control (30-37 Mbit/s). The VBV properties
  would cap frames at ~85 KB but cost 7 ms per frame (18 ms, over the 60 Hz budget).
- Refining coarse pictures (4.3): same `refine.rs`, on its own thread. VideoToolbox reports no QP but the luma mean
  squared error of each frame (`CalculateMeanSquaredError`, macOS 14.4); limit 1.0 = 48 dB. The repeat interval counts
  from the encoder's answer, so ~28 ms. Drags come out at 54-55 dB and aren't repeated.
- Pairing: a CFUserNotification alert; Reject is the default button.
- Permission: Screen Recording, given to `target/annexd.app` (`just mac-app`), not to the terminal.
  Signed with a certificate (`ANNEX_SIGN`) it survives rebuilds; ad hoc it doesn't.

- Start: a LaunchAgent in the login session, restarted after failures only (like the systemd unit).
- Menu bar item (`mac/tray.rs`, added 2026-12-14): the states, texts and entries of the Plasma tray icon (4.3, `status.rs`). Template
  images drawn in code with the shapes of `dist/icons`; only a pairing question is coloured (orange). AppKit needs the main
  thread, so `tray::run_app` keeps it and the daemon (tokio) runs on its own thread, whose end ends the process. An activity
  (`UserInitiatedAllowingIdleSystemSleep`) keeps App Nap away and lets the Mac sleep. Logging out ends the sessions first.
- Sleep and wake (4.8, `mac/sleep.rs`, added 2026-12-14): `IORegisterForSystemPower`. macOS waits for annexd's answer to "will sleep"
  (up to 30 s), which takes the place of logind's inhibitor; idle sleep is always allowed.

### 4.8 Sleeping and waking with the PC

Agreed with the user 2026-12-13, built the same day; real PC sleeps of up to 9 minutes worked. The first night (2026-12-13) didn't: see "dark wait". If the Surface is connected when the
PC goes to sleep, it sleeps too, and it wakes when the PC wakes, without an unlock.

- **Sleep, PC side** (`sleep.rs`, `session.rs`): annexd listens to logind's `PrepareForSleep` on the system bus and holds a `delay`
  inhibitor (the PC allows 5 s). On `true` it closes the control port and the beacon (as "Disconnect" does: the Surface would reconnect
  within 250 ms), sends `Sleep`, waits up to 1 s for `Sleeping`, ends the session and releases the inhibitor (after 2 s at most). Sent
  at once: NetworkManager reacts to the same signal and may take the network down.
- **Sleep, Surface side** (`crates/annex/src/sleep.rs`): annex answers, then runs `systemctl --no-ask-password suspend` on its own
  thread (no zbus). polkit allows it in rtshell's login session, which an annex started from Home is part of, and refuses it
  over SSH (both checked with `pkcheck`). Refused: it stays awake and logs it.
- **Only `Sleep` does that**, and it is only sent while streaming. A disconnect, a `Bye`, annexd restarting or the PC vanishing never
  puts the Surface to sleep. A viewer without a wake address in `Hello` (annex-view) gets `Bye` instead.
- **Wake** (`wake.rs`): annexd remembers, in memory, the address and Wi-Fi MAC of the viewer it sent `Sleep` to, also if no answer came (it
  may only be lost). On `PrepareForSleep(false)` it opens the port again and sends a magic packet (UDP, port 9) every second until a
  viewer streams, for at most **60 s**: the PC's Ethernet takes ~3 s, the Surface's Wi-Fi 5-13 s, more if it drops again (reason
  15). After that it stays remembered: the PC's next wake tries again. No root needed.
  **Unicast, not broadcast** (measured 2026-12-13): the Wi-Fi chip ignores broadcasts while the Surface sleeps. A sleeping Surface answers
  no ARP, so the access point needs proxy ARP (UniFi: a setting of the Wi-Fi network); without it the PC can't reach the Surface.
- **Dark wait** (rtshell `wait.rs`, 2026-12-14): the Surface also wakes when the access point drops it (a nightly channel change), and asleep without Wi-Fi nothing
  can wake it. So after a sleep the PC asked for it comes back with the screen off until annex has the PC (its idle inhibitor tells rtshell). With Wi-Fi but no PC it
  sleeps again after 60 s; without Wi-Fi after 30 minutes. Any input ends the wait. Chosen over a fixed channel and over a 2.4 GHz fallback profile: the access
  point may keep choosing its channel.
- After a sleep annex sticks to this PC for 35 minutes of awake time instead of 10 s (longer than the dark wait): another PC must not take the Surface while this one
  sleeps. A tap on "Reconnecting" ends it.
- **Depends on wake on WLAN**: works since the Surface's kernel 7.0.1-12 (2026-12-13, 7 of 7 logged wakes after 1-2 min asleep; back on
  Wi-Fi after ~5 s, once 12.6 s). Asleep, it held the connection for almost 4 h (2026-12-13): surface-rt `notes/26-wake-on-wlan.md`.
- **Lock screen:** rtshell locks before every sleep, and shows annex over the lock screen (surface-rt `DESKTOP-SHELL.md` "annex over
  the lock screen"): touch works, leaving annex needs the unlock, every time and not only after a sleep the PC asked for. An
  explicit lock (Super+L) shows the lock screen.
- **Wire** (`PROTOCOL_VERSION` 4): `Sleep`, `Sleeping`, and `wake_mac` in `Hello`. annexd refuses other versions, so both packages
  are updated together.
- **Security:** the sleep message travels in the Noise session, so only a paired PC can send it. Magic packets aren't
  authenticated: any device on the LAN can wake the Surface, which shows nothing but its lock screen or annex.
- Not covered: a Surface that went to sleep by itself (power button, idle) isn't woken. macOS does the same (4.7).

## 5. Layout

```
annex/
  Cargo.toml                 workspace
  crates/annex-proto/        wire format, Noise setup, packetiser (no I/O; unit tested)
  crates/annex-keys/         key store in ~/.local/state (std only; PC, viewer and Surface; M2)
  crates/annexd/             PC daemon (x86_64)
  crates/annex/              Surface app (armv7; from M3)
  crates/annex-view/         x86 test viewer: FFmpeg software decode, sctk window (M1)
  dist/                      systemd user unit, .desktop file, PKGBUILDs
  docs/PLAN.md, docs/next-session.md
  justfile                   check, build-pc, build-surface, deploy-surface, bench
```

## 6. Dependencies (proposed; ask before adding others)

Shared: `snow` (Noise; chacha20poly1305 + blake2 + curve25519 resolvers only), `rand_core`/`getrandom`, `thiserror`, `tracing` + `tracing-journald`,
`tracing-subscriber` (stderr logs; added 2026-12-11).
PC: `ashpd` (portals; tokio), `reis` (libei client, via ashpd), `pipewire` (pipewire-rs),
`ffmpeg-next` (NVENC via system FFmpeg; features codec + format), `zbus` (notifications, tray icon; comes
with ashpd), `tokio`, `wayland-client`/`wayland-scanner` (zkde_screencast), `nix`.
annex-view (PC test tool): `ffmpeg-next` (+ software-scaling), `smithay-client-toolkit`
(added 2026-12-11). annexd also `futures-util` (StreamExt for reis/zbus streams; already
pulled in by ashpd; added 2026-12-11).
macOS annexd: `objc2`, `block2`, `dispatch2` and the `objc2-*` framework crates (added 2026-12-12).
Surface: `smithay-client-toolkit` / `wayland-client`, `nix` (V4L2 ioctls, dmabuf),
maybe `gstreamer` (option a), no async runtime (a `calloop` or plain poll loop).
No tokio on the Surface (memory and wakeups).

## 7. Milestones

**M0: spikes.** Each answers one risk; numbers go in next-session.md. 4, 5 and the NVENC part
done 2026-12-10 (PC only); 1-3 need the Surface.
1. Wi-Fi: `iperf3` Surface <-> PC, UDP at 20 Mbit/s for 60 s: loss and jitter; 2.4 vs 5 GHz;
   power save on vs off.
2. tegra_vde: decode a 1366x768 60 fps NVENC low-latency H.264 test clip of desktop use with
   `gst-launch-1.0 ... v4l2slh264dec ! fakesink sync=false`: sustained fps, CPU, which
   profiles/levels/entropy modes work, cropping.
3. Display path: a YU12 dmabuf from the decoder shown fullscreen under rtshell. Is it on the
   overlay plane, or composited, and at what cost? Partly done 2026-12-10: rtshell can't take
   YU12 today (needs 4.5.1); plane 76 accepts YU12 1366x768 (modetest); decoder CPU solved
   with DMABUF buffers (0.9 ms/frame). Then from vdec's own KMS code: full-screen YU12 on
   plane 76, underlay with alpha works, 0-1 repeated vblanks per 720, 1.2 ms/frame for decode
   and display; the panel runs at 61.83 Hz, fixed by a custom mode (4.5.5). Left: the rtshell
   change, rotation.
4. PC: portal virtual source — can we get exactly 1366x768@60? **No** (fixed list, 1368x768
   closest). `zkde_screencast` gives exactly 1366x768@60, no .desktop file needed. NVENC
   p50 1.2 ms/frame. Done 2026-12-10.
5. PC: libei touchscreen via the portal lands on the virtual monitor. **Yes**, pixel-exact.
   Done 2026-12-10.
6. Rotation (added 2026-12-10): rotated virtual output streams upright 768x1366; GPU
   transpose back is free. Done on the PC; the Surface side (rtshell orientation to annex,
   scanout with buffer transform) is checked with M0.3.

**M1: PC daemon streams to a PC test viewer.** Portal session, PipeWire, NVENC, UDP,
beacon. A tiny `annex-view` for x86 (FFmpeg software decode) to test without the Surface.
**M2: pairing and encryption.** Noise XX, codes, KDE notification, stored keys; touch from
`annex-view` injected via libei.
**M3: Surface app.** Discovery, decode on tegra_vde, dmabuf display, touch + circles.
Needs the rtshell changes from 4.5.
Steps (agreed outline 2026-12-11; crate `crates/annex`: `net/` (discovery, pairing, control
thread, UDP thread: replay -> decrypt -> reassembly -> NACK), `decode/` (ported from
`scratch/m0/vdec`), `display.rs` (sctk/calloop main thread), `touch.rs`, `status.rs`,
`stats.rs`; plain threads, no new dependencies, own bitmap font):
0. Cross-build bring-up (`just surface`: build + copy to `~/annex/` on the Surface) and
   `annex --bench-crypto`: decrypt us/datagram and % core at 13.6 Mbit/s; Noise handshake
   time. Gate: decrypt < ~5 % of a core.
1. Headless: discovery, pairing (code in the log), control (Ping/offset, keyframe, NACK),
   decode on GEM dmabufs, `--verify` (md5 vs FFmpeg). Stats per 5 s: fps, lost/skipped,
   keyframe requests, NACK counts, capture->decoded p50/p99, CPU per thread, RSS. A 10-minute
   Wi-Fi run logging every burst (size, duration, NACK -> retransmit delay per retry, repaired
   or not, control socket TCP retransmits from `ss -ti`): decides UDP NACK plan B (> ~10 ms
   TCP delay in bursts). Gates: 60.0 fps, decrypt + decode + receive < ~15 % of a core, no
   keyframe requests outside outages, RSS < 30 MB.
2. Display: fullscreen, linux-dmabuf v4 (YU12 in a scanout tranche), one wl_buffer per capture
   buffer (1366 wide, pitch 1376), idle inhibit, wp_presentation; presentation: the mailbox (4.4,
   decided 2026-12-12 after the adaptive playout delay lost on the device). **Done 2026-12-12**:
   `on_plane=1`, motion 0.02 / clip 0.12 skips+repeats per 10 s, capture->shown p50 52.9 / 43.6 ms,
   annex 19.6 / 13.0 % and rtshell ~11 % of a core, Control Center and Home and back checked
   (next-session "M3 step 2: display"). Gate: < 1 skip/repeat per 10 s.
3. Touch + circles (ARGB SHM subsurfaces, 250 ms fade), edge mask (4.5.2). Measure touch ->
   injection p50 (< 10 ms), circle in the next vblank, video unaffected while touching.
   **Done 2026-12-12** (next-session "Step 4 measurements", "Circles for taps only"): touch ->
   injection p50 0.3-2.5 ms, p99 < 5.5 ms; circles for taps and touch starts only (4.4), shown
   24 ms after a tap (p99 31 ms; "next vblank" can't hold: rtshell always has a flip pending
   while video runs, so any commit shows two vblanks later); video while dragging 0-2 skips+repeats
   per 10 s (no circles 0-10), rtshell 14 % of a core (no circles 12-13 %); taps with circles
   0.75-4.5 except one run that hopped between latency states (24), rtshell 16.5-18.7 %;
   `on_plane=1` throughout.
4. Status screens ("Looking for your PC...", code, waiting for Accept, Rejected/Busy/timeout),
   reconnect after annexd restart / PC sleep, `.desktop` in `~/.local/share`. Measure launch ->
   first frame, reconnect time, CPU while searching. **Done 2026-12-12** (next-session "M3 step 4"):
   launch -> first frame 0.67-1.58 s (from Home 0.83 s), annexd restart -> video back 1.46 s, PC
   resume -> video ~4.8 s (3 s of it the PC's Ethernet link), Accept -> video 0.23 s, Reject / timeout /
   Busy screens checked, searching 0.55 % of a core, `.desktop` installed and launching from Home.
   **M3 done.**
Not in M3: rotation, Wi-Fi power save via NetworkManager, `--stats` polish.
**M4: polish.** Latency/frame-drop stats (`annex --stats`), loss recovery tuning, systemd
user unit, `.desktop`, PKGBUILDs (PC: system-config; Surface: `[surface]` repo).
Steps (agreed with the user 2026-12-12, after M3; rotation postponed until the user brings it up):
1. systemd user unit `dist/annexd.service`, **enabled at every login** (tied to
   `graphical-session.target`, restart on failure; beacon always on, the virtual monitor only while a
   Surface is connected), installed through system-config. Measure annexd's idle cost first.
   **Built and tested 2026-12-12** (next-session "M4 step 1"): idle < 0.02 % of a core, 2.3 wakeups/s;
   SIGTERM -> Bye -> stopped in 160 ms; restart on failure 2.1 s. Installed with the step 4 package.
2. `annex --stats`: **the 5-s statistics lines (also when started from Home) plus a per-session summary**
   on exit and on each lost session (frames shown, skips + repeats per 10 s, capture->shown p50/p99,
   loss/NACK totals). No on-screen overlay (it would take the video out of direct scanout).
   **Built 2026-12-12** (next-session "M4 step 2"): skips, repeats and latency are reported apart for
   the first 5 s of video (the start-up burst: ~12 skips, ~240 ms) and after it.
3. Loss and reconnect tuning: after a loss and at launch, try the last PC's address directly besides
   waiting for a beacon; a Bye on SIGTERM; a 10-minute Wi-Fi run (the 60 ms NACK give-up). Wi-Fi power
   save needs nothing (already off by the connection setting, 4.4; decided 2026-12-12).
   **Built 2026-12-12** (next-session "M4 step 3"): launch -> first frame ~0.61 s, annexd restart -> video
   ~0.5 s; 10-minute Wi-Fi run: 0 frames lost, the NACK give-up never reached, so no loss tuning.
   Found in that run: the display misses invariant 1 on that day's channel with no loss (mailbox edge pairs);
   **fixed 2026-12-12** with the elastic FIFO as the default presentation (4.4).
4. PKGBUILDs (annexd + unit: system-config; annex + `.desktop`: `[surface]`), after the font's full OFL
   text is added; source github.com/Moudoux/annex (public, 2026-12-12).
   **Written and test-built 2026-12-12** (next-session "M4 step 4"): `dist/arch/PKGBUILD` (annexd; system-config task
   `annex` in kde.task via the `github` template), surface-rt `build/repo/annex/PKGBUILD` (cross-built
   from a pinned commit) + `install-annex.sh`; `LICENSE` (MIT) and `fonts/OFL.txt` added; both build from GitHub at the
   step 4 commit. Installing is the user's (taskpod on the PC, install-annex.sh on the Surface).

**M5: sleep and wake with the PC** (4.8; agreed 2026-12-13). Steps:
1. Wake on WLAN on the Surface (surface-rt `notes/26-wake-on-wlan.md`). **Done 2026-12-13**: it wakes, so real sleep and
   not the fallback. The overnight gate was dropped by the user.
2. annexd + annex: the sleep message, suspend, magic packet. **Built 2026-12-13**; first real sleep: PC suspend request ->
   Surface suspending 0.2 s, PC resume -> video 12.1 s.
3. rtshell: annex over the lock screen. **Built 2026-12-13**, tested by script on the Surface, not packaged.

## 8. Open questions

- ~~Edge gestures while annex is in front (4.5.2)~~ decided 2026-12-11: bottom edge only.
- H.264 vs HEVC: tegra_vde is H.264 only, so H.264. (decided 2026-12-10)
- ~~Does the KDE portal let us set the virtual monitor's size?~~ No; zkde_screencast instead.
  (M0.4, 2026-12-10)
- Wi-Fi power save: can the app turn it off without root?
- Wi-Fi loss bursts (10-100 ms, ~every 30 s on 5 GHz, M0.1): cause (AP scanning? RF?) and
  how to stay within "< 1 dropped frame per 10 s" (fix the cause, retransmit on NACK, or
  accept them as the exception). NACK built 2026-12-11: in simulation, bursts up to ~150 ms
  (< 256 datagrams) are repaired without a keyframe, the frames shown that much later;
  measure on the real Wi-Fi in M3. Cause found 2026-12-11: a busy channel (a -66 dBm neighbour on
  80 MHz over 36-48) made the AP stall all clients for 100-900 ms. On a clear channel no stall:
  132/40 gaps < 15 ms; 52/80 (chosen, for the user's other devices) 10 min with 0 frames lost,
  0 keyframe requests, typical gaps ~37 ms, 2 over 50 ms (max 77). So: fix the cause (a clear
  channel); NACK covers the rest; display pacing must allow ~40 ms of jitter on 52/80.
- NACK timing on the Surface (found 2026-12-11, next-session "M3 step 1 gates"): the receive loop
  waits with `SO_RCVTIMEO`, which `CONFIG_HZ=100` rounds up to 10 ms jiffies, so the 2 ms tail rule
  and NACK deadlines really fire 10-20 ms late. That slack hides 52/80's ~30 ms mid-frame pauses;
  a precise wait (`poll`) NACKed ~23 datagrams per pause (all arrived late, none lost). Make the
  grace explicit (about one frame on Wi-Fi?) before changing the receive loop.
- ~~Decoder CPU: ~9 ms of kernel time per frame in tegra_vde (M0.2)~~ Cache maintenance on
  the MMAP capture and bitstream buffers. Tegra GEM dmabufs on both queues: ~0.9 ms/frame,
  116 fps max, bit-exact (M0.3, 2026-12-10).
- ~~Does the virtual monitor keep its position between sessions?~~ Yes: KScreen remembers
  it (and its rotation) by name, and with zkde_screencast annexd picks the name. (M0.4)
- Clock drift: the Surface and PC clocks differ by ~0.016 % even with the 60 Hz mode (4.5.5),
  so one frame is skipped or repeated every ~1-2 min. Within budget; annex needs a rule for it
  (skip the oldest when two frames wait, repeat when none) and counts it in `--stats`.
  Measured 2026-12-12 (display traces): against the Surface's own clock the panel runs
  59.9971-59.9997 Hz and the source arrives at 59.9975-60.0003 Hz (the Surface's clock is off
  about as much as the panel), so one slot of drift per 30-60 min; the mailbox absorbs it.
- rtshell stops presenting for 1-3 s now and then (seen in ~1 of 10 min, every presentation mode,
  nothing in dmesg; 2026-12-12). Cause unknown (surface-rt).
- Should the Type Cover's keyboard and touchpad also be forwarded? (Not in scope now.)
- ~~**Cost of a lost frame**~~ decided 2026-12-11: NACK + retransmit (4.2); built the same
  day: at 0.5 % random loss on loopback, 60.0 fps, 0 frames lost, 0 keyframe requests
  (next-session.md "NACK"). Was (M1, 2026-12-11): with an infinite GOP every loss freezes the
  picture until a keyframe; a lost keyframe (57-73 packets) waits out the 500 ms limit. With
  0.5 % random datagram loss on loopback the viewer showed 12-31 fps. Candidates: NACK +
  retransmit of missing fragments (RTT is ~0.1 ms on loopback, a few ms on Wi-Fi), a shorter
  re-request interval, intra refresh (plan B). Decide with M0.1's burst pattern in mind.
- ~~**PC RSS budget**~~ decided 2026-12-11: < 300 MB while streaming (section 2). Was (M1, 2026-12-11): annexd is 200-275 MB RSS while streaming, ~120 MB of it
  the NVIDIA driver's CUDA context (`/dev/nvidiactl` 78 MB, libcuda 19 MB, zero-page maps),
  ~35 MB its own heap, 12 MB KWin's shared PipeWire buffers; 25 MB idle, 62 MB after a
  session. The < 50 MB budget can't hold with NVENC through FFmpeg: change the budget, or
  measure NVENC through `nvEncodeAPI` directly.

## 9. Threat model

Protects against: other devices on the LAN watching the stream, injecting touch, or posing
as the PC or the Surface after pairing. Doesn't protect against: someone who accepts a
rogue device at the first-pairing prompt without checking the code; malware running as the
user on either machine (it can read the key files); denial of service on the LAN.
