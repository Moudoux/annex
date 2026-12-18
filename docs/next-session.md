# Next session

Updated 2026-12-14 ~19:22 (on the PC): **switching from the Mac to the PC: annex quit, and taps did nothing. Both fixed, and switching both
ways works on the Surface.** Uncommitted; the package there (0.1.0-5) lacks them, the new build is `~/annex/annex` (starts and streams from the PC, 12 buffers).
- **The crash** (Surface journal 19:18:30, `decode frame 0: the stream needs more reference frames`): the decoder's buffers outlive a session and were
  sized by the first stream. The Mac's has 1 reference frame (9 buffers), the PC's 3 (11), and that was a fatal error. It hit every switch from the Mac to the PC (the limit followed the latest stream).
  Now there is always room for 4 (`MIN_REFS` in `decode/mod.rs`, 12 buffers). From the driver's source (7.0.1, `tegra-vde/h264.c`): it never reads
  `max_num_ref_frames` and takes the SPS anew with every frame.
- **The taps** (19:08:48-51, 3 taps logged): a tap ended the 10 s of sticking only inside that one search, the next one stuck again; after the 10 s it was ignored;
  and the screen kept saying "Reconnecting to ...". Now a tap forgets the lost PC (`Event::AnyPc`) and the screen says "Looking for your PC". A PC that was only
  in sight and fails to connect no longer keeps the others out for 10 s.
- **Tested:** `just check`; on the Surface by the user, one annex process (19:22): PC -> Mac, video back 2.0 s after the stream ended, Mac -> PC 4.8 s
  (3.4 s of it until the PC's beacon was heard), a tap each time. **Not tested:** a start with the Mac first, and "Which PC?" with both real computers.
- **Open:** a PC with another protocol version (the old Mac app, 19:08-19:17) fails in the handshake ~4 times a second and the screen only says "Looking for your PC".
Before that:

Updated 2026-12-14 ~19:20 (on the Mac): **macOS has the menu bar item and sleeps and wakes the Surface** (PLAN 4.7; `mac/tray.rs`, `mac/sleep.rs`,
new crates `objc2-app-kit` and `objc2-io-kit`). Touch stays off there (user's decision).
- **Why the Mac no longer connected:** the installed /Applications/annexd.app was from 2026-12-12 and spoke protocol 3, the Surface 4; the version is in
  the Noise prologue, so the Surface closes during the handshake, ~4 times a second. `just mac-install` fixes it.
- **Tested:** `just check-mac`; a scripted viewer on loopback streams from the test source; `mac/tray.rs` in a harness: texts and icons of the four
  states, and the toggle, Quit and log-out path send the right command.
- **Installed on the Mac** (`just mac-install`, same certificate, permission kept): the Surface connected within 0.1 s of the start and streams, 0 send errors.
- **Not tested:** the item in the real menu bar with the mouse, a real sleep and wake of the Mac, the Linux build of the
  changed `main.rs` and `status.rs` (run `just check` on the PC).
Before that:

Updated 2026-12-14 ~07:35 (on the PC): **first overnight sleep: the Surface didn't wake, because the access point changed channel at 03:02.** Fixed the same evening, the next night is the test.
- **Measured** (both journals, UniFi's client history): asleep 23:05:53 on channel 104. UniFi: disconnected 03:02. The Surface woke from that by itself at 03:03:02 (`SDIO wake interrupt`,
  although only the magic-packet trigger is set), NetworkManager was ready at 03:03:07 but never started a join. rtshell's idle suspend put it back to sleep at 03:13:02 without Wi-Fi:
  `Can not configure WOWLAN in disconnected state`, so nothing could wake it. PC back 07:26:43, 60 s of magic packets, no ARP answer (the access point answers only for connected clients).
  Power button 07:30:23 -> joined at 07:30:27, now on channel 120 (5600 MHz) -> video 07:30:29. Sleeps since then: 2 OK, 0 failed. The sleep itself is fine.
- **Guess, fits the times:** the nightly "Channel AI Optimization" (03:00) moved the radio to channel 120, a weather-radar channel, where EU rules make an access point listen for
  10 minutes before it sends. The Surface gave up just about when that ended. Not checked in the access point's own log.
- **The group key renewal is not the cause:** the connection held for almost 4 h asleep.
- **Fix (~19:05): the dark wait** (PLAN 4.8; rtshell `wait.rs`, surface-rt `DESKTOP-SHELL.md` "The dark wait"). The channel optimisation stays on (user's decision). In annex only the
  sticking changed: 35 minutes of awake time after a sleep, a tap on "Reconnecting" ends it.
- **Tested on the Surface** by script: a tap and the PC coming back turn the screen on; without a PC it suspended after 61 s, woke from a magic packet, screen on 5.8 s later.
  Not tested: from a real PC sleep, and a wait without Wi-Fi (unit tests only).
- **Installed by hand, not packaged:** `~/rtshell/rtshell`, `~/annex/annex`, and `~/.local/share/applications/annex.desktop` that starts it. After a good night: build both packages
  (annex's needs this commit pushed), then delete those three.
- **After the night, look at** `grep wait: ~/.local/state/rtshell/rtshell.log` on the Surface (UTC): when the Wi-Fi went and came back, and whether scans saw networks meanwhile.
  That also settles the 10-minute guess above.
Before that:

Updated 2026-12-13 ~21:49 (on the PC): **two causes of lost connections found, both in the Surface's Wi-Fi, not in annex.** Nothing changed in this repo's code.
- **Every 303 s while streaming: NetworkManager's background scan. Fixed by the user.** The radio is away for ~2.9 s, right at the 3 s silence limit (`control::TIMEOUT_US`), so some
  scans end the session and others only freeze the picture. Sessions ended 20:37:43, 20:42:45, 20:47:48, 20:52:51; a ping caught the gap at 20:57:51-54, and `iw dev mlan0 scan dump`
  showed a scan ending at that moment. Source: NetworkManager 1.58.1 `nm_supplicant_config_add_bgscan` sets `simple:30:-65:300` once a connection has seen more than one BSSID
  (else `simple:30:-70:86400`); `Annex` has two. wpa_supplicant `bgscan_simple.c` starts the timer at the association.
  Fix on the Surface: `802-11-wireless.bssid` set to the 5 GHz radio in use, on the connection `Annex` (NetworkManager then sets no bgscan). Checked for 11 minutes: 3289 of 3289 pings, max 63 ms, no scan.
  **The price:** the Surface joins only that radio; with a new access point, clear or change it. A manual scan (rtshell's Control Center) may still freeze the picture: not tested.
- **~3 s after joining the Wi-Fi (also after a wake): reason 15, a race in the `mwifiex` driver.** The key is given to the chip before message 4 of the handshake. 19 of 157 joins; costs
  ~6 s for a second join, ~10 s until the video is back. Traced: key first in 7 of 7 failed joins, message 4 first in 40 of 40 good ones. **Fixed by patch 0041 in kernel 13,
  installed on the Surface: 0 of 40 rejoins failed** (kernel 12: 7 of 40); video back 1.8 s (median) after annex noticed the loss. Details: surface-rt `notes/26-wake-on-wlan.md`, last
  section. Not tried yet: a real sleep and wake on kernel 13.
Before that:

Updated 2026-12-13 ~20:20 (on the PC): **M5 steps 2 and 3 are built: the Surface sleeps and wakes with the PC, and rtshell shows
annex over the lock screen** (PLAN 4.8). Committed here; the rtshell part is in surface-rt (not a git repo). Packages not built yet.
- **First real PC sleep, 2026-12-13 20:16: works** (dev builds on both sides; from both machines' journals, clocks by NTP). PC asked to suspend 20:16:01.29, the Surface's logind
  suspends at 01.31, its kernel enters suspend at 01.46 (the PC's at 01.60). PC back at 21.76, its Ethernet link at 24.78. The Surface resumed by 27.05, woken by the magic packet
  (`SDIO wake interrupt`, `the wake filter matched`), LP2, 11 sleeps OK and 0 failed in this boot. Wi-Fi associated 33.31, **video 33.88: 12.1 s after the PC was back, 6.8 s after the
  Surface was**. annex was shown over the lock, no unlock. Nearly all the time is network: ~3 s PC Ethernet, ~6.3 s Surface Wi-Fi (NetworkManager disconnects and joins again).
  **One run, the PC asleep for only 20 s**: minutes, hours and overnight are still open. annexd's own log was in the user's terminal, not read.
- **Protocol 4:** `Sleep`, `Sleeping`, `wake_mac` in `Hello`. Installed packages (annexd 0.1.0-4, annex 0.1.0-3) speak 3: a dev build on one side
  needs a dev build on the other.
- **annexd** (`sleep.rs`, `wake.rs`, `session.rs`, `main.rs`), tested in a network namespace with a fake logind and a scripted viewer
  (`scratch/m5/one.sh`, `cases.sh`): told at once, viewer answers in 0.1 ms (loopback), inhibitor released 66-69 ms after the signal, nearly all of
  it stopping the pipeline (test source, not KWin). No answer: released after 1068 ms, still woken later. Sleep cancelled after 20 ms: handled, the viewer is woken and
  reconnects. No viewer: 0.2 ms. Magic packets once a second (102 B, checked), stopped by the reconnect.
- **annex** (`sleep.rs`, `connection.rs`): unit tests, and the real sleep above.
- **Settled:** `systemctl suspend` is allowed from a Home-started annex (polkit, `pkcheck` on rtshell's process: suspend yes; over SSH: needs a
  password). annexd keeps sending for 60 s.
- **rtshell** (surface-rt `DESKTOP-SHELL.md` "annex over the lock screen"): runs on the Surface as `~/rtshell/rtshell-annex` (before: `rtshell-annex.before-lock-guest`),
  not packaged. By script: annex stays on screen after a lock, touches reach it at the edges too, no blanking in 40 s (the lock screen alone blanks at 20), bottom swipe / Super / a key ->
  password screen, Escape or a blank -> annex again, unlock after a swipe -> Home. Another app started while locked, or annex killed: the lock screen. With the PC's video: still on its plane.
- **To repeat the test:** PC: `systemctl --user stop annexd`, then `ANNEX_LOG=info,annexd::sleep=debug,annexd::wake=debug just daemon`. Surface: "annex (dev)" in Home's All apps
  (`~/annex/annex`). When it streams, suspend the PC (not while Claude works: its inhibitor blocks it), wait a minute, wake it. Numbers: annexd logs `answered in`, `ready in` and
  `the viewer is back N s after the PC`; the Surface's side is in `journalctl --user -t annex` and `journalctl -k`.
- **Watch for:** the PC's answer lost because NetworkManager was faster; a first wake after the PC itself slept (empty neighbour table); Wi-Fi dropping right after the wake (reason 15);
  a locked PC paints nothing, so annex stays on "Connected to ..." until the PC is unlocked.
- **Then:** packages (annexd and annex together, rtshell), which need commits and pushes first; remove `~/.local/share/applications/annex-dev.desktop` on the Surface;
  `just check-mac` on the Mac (`mac/sleep.rs` is new, `main.rs` and `session.rs` changed; not compiled there).
Before that:

Updated 2026-12-13 ~00:15 (on the PC): **app icon, README header and a Plasma tray icon for annexd** (PLAN 4.3,
`dist/icons/`, `status.rs`, `tray.rs`), committed; annexd 0.1.0-4 builds with `makepkg`. Tested beside the installed annexd, in a network namespace
(`unshare -c -n --keep-caps`) with throwaway keys, `ANNEX_TEST_SOURCE=pattern` and the session bus filtered by
`xdg-dbus-proxy` (no portal prompt): Plasma draws all four icons in the panel's colours; the menu calls (over D-Bus, not
the mouse) disconnect annex-view, keep it out, let it back in, cancel a pairing question and quit. annexd 0.1.0-4 is installed on the PC; the user confirms the icon and Disconnect / Allow connections
with the Surface. Right after the first install the icon was blank in the running plasmashell (files fine, `kiconfinder6`
found them); gone after KDE's `iconChanged` signal and a restart of annexd or plasmashell.
The user also suspended and woke the Surface: it
reconnects by itself.
**Not tried: the macOS build** (`session.rs`, `pipeline.rs`, `sender.rs` and `main.rs` changed, `mac/tray.rs` is
new: run `just check-mac`). Before that:

Updated 2026-12-12 ~23:05 (on the PC): **the picture no longer jumps on touches near the top or left edge** (0.1.0-3
of the Surface package). annex never set its xdg window geometry, so it defaulted to the bounds including the circle
subsurfaces: a circle sticking out at the top/left moved the origin by up to 40 px and rtshell shifted the whole
picture. Now `App::set_geometry` sets it to the attached buffer's size. Checked on the Surface with scripted touches at
(700,8) and (8,400) on the "Looking for your PC" screen: 0.1.0-2 shifts 32 px, the new build doesn't move. 0.1.0-3 is
installed on the Surface and the user confirms it works. `just check` passes. Before that:

Updated 2026-12-12 ~23:00 (on the Mac): **macOS refines coarse pictures too** (PLAN 4.7) and annexd.app is
installed in /Applications (`just mac-install`). VideoToolbox measured on synthetic scenes, decoded against the source:
drags 54-55 dB during and after (repeats change nothing, as on Linux); a sudden change 41-44 dB on a smooth picture
(49 dB after 2-3 repeats), 31 dB on a very grainy one (48.5 dB after 12, ~1.3 MB). On the virtual monitor: error 4.1 -> 0.8
in 6 repeats; one picture stayed at 2.5 for all 20. `Refine::new` now takes the limit (Linux: QP 12, unchanged).
It starts at login (LaunchAgent `dist/macos/`). The Surface has not streamed from this version yet. Before that:

Updated 2026-12-12 ~22:50 (on the PC): **choosing between PCs when several run annexd: built and committed**
(PLAN 4.1, `crates/annex/src/net/discover.rs`, the `Choose`/`Connecting` screens). Only `annex` changes: no wire
change, annexd stays as it is on the PC and the Mac. On the Surface (dev build, `~/annex/annex`), with the real PC and a
fake second one (beacons on the Surface's loopback, nothing listening): question on screen ~150 ms after the search starts;
tapping the fake one -> "didn't answer", a tap there -> asked again -> archlinux tapped -> first frame 320 ms later.
One PC: taken after 1303-1351 ms, launch -> first frame 1697-1773 ms (was ~610 ms: the price of looking for others).
`just check` passes. **Not tried: the real Mac; a lost stream with both in sight** (unit tested).
Packages pinned to this commit: annexd 0.1.0-3 (system-config; annexd itself is unchanged since -2) and annex 0.1.0-2
(surface-rt `build/repo/annex/PKGBUILD`). Until the user installs the latter, Home starts 0.1.0-1 without this.
The Surface now runs kernel 7.0.1-8 (8 bits per colour). Before that:

Updated 2026-12-12 late evening (on the PC): **image quality: cause found, two fixes built, not tried by
the user yet**; annexd 0.1.0-2 has the second one (scripts in `scratch/quality/`; its clips are deleted, `gen.py` and `cut.py` make them again). The user saw
purple/green patches in flat translucent areas after dragging a window, with the Mac and the Linux daemon.
- **Likely cause: the Surface sent its panel 6 bits per colour.** `DC_DISP_DISP_COLOR_CONTROL` read on the device:
  0x100 = `BASE_COLOR_SIZE_666`; the panel (ltl106al01) is declared 8 bpc. Switched live to 8 bits
  (`dc_color.py 8bit`, root, /dev/mem) the user says "I think it looks better": one look, not a blind comparison.
  **Fix: kernel 7.0.1-8** (surface-rt `build/kernel/0036-drm-grate-rgb-8-bits-per-color.patch`; the compiled driver is
  `drm/grate`, not `drm/tegra`), built and staged in `/tmp/pkgs/srt/surface`, not installed or booted.
- **Drags are not an encoder problem on Linux**: annexd's `encode.rs` on a scripted drag: Y PSNR at the stop 57.1 dB
  (gradient) / 50.8 (grainy photo), chroma 55.7-57 dB, QP 5; the same picture 1-19 more times changes nothing
  (7-10 KB each); preset p4 or spatial AQ < 1 dB. tegra_vde = FFmpeg bit-exact on all 1540 frames of three NVENC streams.
  VideoToolbox not tested.
- **Separate: sudden large changes stayed rough** (VBV: first frame ~100 KB, 37.1 dB, QP ~29). **Fix: `refine.rs`**
  (PLAN 4.3). Real `capture.rs` on a fake PipeWire source (`captest.sh`): full change 37.1 -> 48.0 dB with 11 repeats
  in 235 ms, 248 KB; six cursor-sized changes and a 1-s drag: no repeats. `just check` passes. Not run with KWin or the
  Surface. A forced keyframe makes a clean photo picture worse (50 -> 37 dB).
- Open: (macOS refinement: done, see above) a keyframe requested while the
  screen is still and the picture is good still waits for the next change.
Before that:

Updated 2026-12-12 ~22:00 (on the Mac): **annexd runs on macOS** (PLAN 4.7).
Paired with the Surface (its annex unchanged) and streaming over Wi-Fi on both ends: moving window 59-60 fps,
6.5-7.2 Mbit/s, encode p50 11.4-12.3 ms, capture->sent p50 12.4-13.2 / p99 16.5-17.2 ms, a few NACKs per 10 s, no
keyframe requests, 6 % of a core, 34 MB RSS. Surface-side latency, skips and repeats not measured (no SSH from the
Mac). Linux annexd: clippy and tests pass in an Arch container after the split; not run on the PC yet.
Open: start at login on the
Mac; keyframes of 200-500 KB on busy pictures; Surface circles with a host that ignores touch; `annexd` on the PC
was stopped by the user for this test (start it again). Before that:

Updated 2026-12-12 ~18:20 (both packages installed): **the user applied `taskpod main.task -r annex` at 18:16:50**:
annexd 0.1.0-1 installed, `annexd.service` enabled and active. Its first starts failed with `Address already in use`
(Claude's dev `just daemon-clip` held 47801); `Restart=on-failure` brought it up after the dev daemon stopped (restart
counter 4). **Packaged annex from Home -> packaged annexd (KWin capture)**: first screen 325 ms, first frame 469 ms
after start; annexd: virtual output in 14 ms, "touch input ready in 3.28 s" with `restored=true` (no dialog; the
dev build took 14 ms: the portal was slow on the service's first session, not checked further); idle desktop, so
13 frames in 11.9 s (1.3 fps, as expected); viewer disconnected on annex's SIGTERM, annexd stays active.
Before that:

Updated 2026-12-12 ~18:20: **annex 0.1.0-1 installed on the Surface by the user and checked**: pacman.log shows
`pacman -Syu --needed annex` (annex + the 15 ALARM upgrades), surface-rt-ldd hook quiet, `pacman -Qk annex` 10 files 0
missing, hand-installed .desktop gone; Home's "All apps" lists one annex (monitor icon); tapping it started
`/usr/bin/annex` (journal), against `just daemon-clip`: handshake 7.6 ms, **first frame 716 ms after start**,
13.6 % of a core, SIGTERM -> clean exit. Session summary (57.7 s, a screenshot taken ~8 s in): after the first 5 s
skips 5 + repeats 4 = 1.71 per 10 s, capture->shown p50 75.6 / p99 91.8 ms; first 5 s 8 skips; 0 frames lost
(7 datagrams NACK-repaired). Too short to judge the < 1 per 10 s gate (the come-down rule needs 10-s windows,
plus the screenshot stall); a 10-minute run would tell. Running rtshell is the dev build
`~/rtshell/rtshell-annex` (pid 8110, started before the upgrade), not the package's `/usr/bin/rtshell`. PC: annexd
package still not installed (`taskpod main.task -r annex`, user). Before that:

Updated 2026-12-12 ~18:10 (Surface side prepared): `make-repo.sh` built annex 0.1.0-1 from GitHub `5c0a7c1`
(31 s; [surface] now annex 0.1.0-1, linux-surface-rt 7.0.1-7, mesa-grate 26.2.3-34, rtshell 0.1.0-7,
surface-rt-tools 1-4); `check-updates.sh`: **SAFE** (-Syu also upgrades 15 ALARM packages: dolphin/konsole/kio-extras
26.12.0, qt6-base 6.12.1-2, libglvnd 1.7.1, libxkbcommon 1.13.3, wireplumber 0.5.21, llvm-libs 23.1.7, ...).
`surface/` and `install-annex.sh` copied to `/tmp/pkgs/srt/` on the Surface (sha256 match). **Waiting for the user**:
`sudo sh /tmp/pkgs/srt/install-annex.sh`, then `rm ~/.local/share/applications/annex.desktop`; then check: annex from
Home starts `/usr/bin/annex` (`journalctl --user -t annex`), rtshell still fine after the qt/xkbcommon/libglvnd
upgrades. PC: `taskpod main.task -r annex` (user). Since then, `8d10459` added a README (pushed). Before that:

Updated 2026-12-12 ~18:30: **M4 step 4 committed (the commit "M4 step 4: PKGBUILDs ..."), pushed to the new
public repo github.com/Moudoux/annex** (remote `origin`, HTTPS; history rewritten to the noreply author first, see the
"M4 step 4" block). Both package pins (system-config `arch/versions.yaml` `github.annex.commit`, surface-rt
`build/repo/annex/PKGBUILD` `_commit`) = that commit; both packages build from GitHub. Next: the user applies
`taskpod main.task -r annex` (PC) and runs install-annex.sh (Surface) after make-repo.sh; system-config changes are
uncommitted. Before that:

Updated 2026-12-12 ~18:05: **the elastic FIFO is committed as the default, with 10 s / 1.5x (decided by the
user over d5/a1)**. Next: M4 step 4 (PKGBUILDs). Before that:

Updated 2026-12-12 ~17:55: **display events fixed, uncommitted: the elastic FIFO with a come-down rule is the
default presentation** (`crates/annex/src/elastic.rs`; `--mailbox` keeps the old one; block "Display events: the
elastic FIFO" under "Start here"). Device, today's Wi-Fi (ch 104): clip 10 min **0.25** skips+repeats per 10 s
(mailbox right after: 7.08), motion 10 min 0.64, both under the gate; but capture->shown p50 64-66 ms (mailbox
44), over the 55-60 ms the user accepted: **user's call** between this default (d10/a1.5) and the lower-latency
setting d5/a1 (0.91 per 10 s at 53.5 ms on the device). Then PLAN 4.4 and M4 step 4. Before that:

Updated 2026-12-12 ~17:15: **M4 step 3 committed as `79ea1fd`. Display investigation: cause found, simulator
built and validated, fix not designed yet** (block "Display events: investigation" under "Start here").
Nothing uncommitted in code; this file has the findings. Next: design the presentation policy's "come back
down" rule in the simulator, then build it in `display.rs` and measure on the device. Before that:

Updated 2026-12-12 ~16:40: **M4 step 2 committed as `2535c74`; step 3 (loss and reconnect tuning) built and
measured, uncommitted** (block "M4 step 3" under "Start here"): launch -> first frame ~0.61 s (was 0.6-1.4 s),
annexd restart -> video 0.49-0.53 s (was 1.46 s), clean quit on SIGTERM; 10-minute Wi-Fi run: 0 frames lost,
NACK give-up never reached (no tuning needed). **Found**: the display misses the < 1 event per 10 s gate on
the clip (2.94 over 10 min) with a clean network: the open "latency level" item, now the most important one.
Next: step 4 (PKGBUILDs), or that display issue first (the user's call). Before that:

Updated 2026-12-12 ~16:15: **M4 step 1 committed as `b97fc71`; step 2 (`annex --stats`) built and tested,
uncommitted** (block "M4 step 2" under "Start here"). Next: step 3 (loss and reconnect tuning). Before that:

Updated 2026-12-12 ~16:05: **M4 step 1 built and tested, uncommitted** (block "M4 step 1" under "Start here"):
`dist/annexd.service`, annexd stops cleanly on SIGTERM (Bye to the viewer). Not installed: the unit is
installed and enabled with the step 4 package (system-config `user-service annexd.service`). Next: step 2
(`annex --stats`). Before that:

Updated 2026-12-12 ~12:45: **the user chose M4 polish; rotation is postponed until the user brings it up**
(PLAN 4.5.4/4.6 unchanged; when it comes back, start with a Surface check that a buffer with
`set_buffer_transform` stays on plane 76 under a rotated rtshell). **M4 plan agreed** (PLAN 7, M4 steps 1-4:
unit enabled at every login, `--stats` = log lines + per-session summary, no overlay; order unit -> stats ->
loss/reconnect tuning -> PKGBUILDs). Not started. Before that:

Updated 2026-12-12 ~12:30: **M3 done; step 4 committed as `8145852`** (not pushed, no remote). Next: the user
picks between rotation (PLAN 4.5.4/4.6, left out of M3) and M4 polish (PLAN 7); open issues listed in the
"M3 step 4" block and under "Other open items". Before that:

Updated 2026-12-12 ~12:20: **M3 step 4 done**: status screens, reconnects, `.desktop` on the
Surface; all measured, including pairing Accept/Reject and PC suspend/resume (resume -> video ~4.8 s, 3 s
of it the PC's Ethernet link). Found and
fixed an annexd busy-flag bug (two viewers could stream at once; NVIDIA's driver then crashed annexd). Block
"M3 step 4" below. Before that:

Updated 2026-12-12 ~12:00: **circles only for taps and touch starts** (pinned at the down point, fade once the
finger moves > 10 px; committed as `6a6c1db`): drags now 0-2 events per 10 s (old circles 16.5-28), rtshell 14 % (old 20 %);
bare circle commits are the default (circle 24 ms after a tap). Next: M3 step 4 (handoff below). Before that:

Updated 2026-12-12 ~10:15: **M3 step 3 built and step 4 measured, committed as `c27878a`** (not pushed): rtshell edge
mask, touch to the PC (p50 0.3-2.5 ms touch -> injection), touch circles; but circles cost the video 5-10x more
skips+repeats while dragging. **Next: circles only for taps and touch starts** (handoff below). Before that:

Updated 2026-12-12 ~00:30: **M3 step 2 (display) done**: on plane 76, 60 fps, < 1 event/10 s, the callback mailbox
as the default (decided by the user after it beat the adaptive scheduler on the device; "M3 step 2: display").
Before that:

Updated 2026-12-11 night: **M3 step 1 done** (motion run with real KWin capture -> Surface; gates under "M3 step 1
gates"). **Step 2 (display) plan agreed** (adaptive playout delay; 52/80 kept with ~55-60 ms median accepted for now;
under "M3 step 2 proposal", now in PLAN 4.4/7). Step 2 not started. Before that:

Updated 2026-12-11 late evening: **NACK + retransmit built and measured (committed as `a98676e`)**: at 0.5 % random loss
60.0 fps, 0 frames lost, 0 keyframe requests (M1: 12-31 fps); see "NACK" below. Next: M3.

Before that, 2026-12-11 evening: **M2 done** (committed as `1d393ef`). Noise XX with a pairing commitment, 4-digit code +
KDE notification Accept/Reject, keys in `~/.local/state/annex{,-view}/`, both channels encrypted, annexd on the LAN
with a broadcast beacon, touch from `annex-view` injected through the portal + libei. Tested with the user at the
desk (see "M2" below). M1 done the same day.

## Start here (next session)

**M4 step 4: PKGBUILDs (2026-12-12 ~18:15; written and test-built; committed and pushed ~18:30, not installed).**
- **GitHub (~18:30)**: the user made github.com/Moudoux/annex (public). Before the push all 14 earlier commits were
  rewritten (git filter-repo mailmap) from the global gmail address to `Alex <14980525+Moudoux@users.noreply.github.com>`
  (also set as this repo's `user.email`) and re-signed with Claude's signing key (they were signed with the user's key;
  rewriting drops signatures); committer dates = author dates. A bundle of the old history is in
  `scratch/pre-rewrite.bundle`. History scanned first: no keys, tokens or personal addresses in files or messages.
  Since the repo is on GitHub, both packages fetch from it: system-config's `github` template is unchanged (the `url=`
  parameter below was reverted), the Surface PKGBUILD's source is `git+https://github.com/Moudoux/annex.git`.
- **Licence**: `LICENSE` (MIT, "Copyright (c) 2026 Alex"; Cargo already said MIT) and `crates/annex/fonts/OFL.txt`
  (see below). `annex.desktop` now has `Exec=/usr/bin/annex` (the package's path; dev runs over SSH don't use it).
- **PC: `dist/arch/PKGBUILD`** (pkgname `annexd` 0.1.0-1; taskpod's layout, `_root=$startdir/../..`, the repo's
  rust-toolchain.toml): `/usr/bin/annexd`, `/usr/lib/systemd/user/annexd.service`, the licence. depends glibc gcc-libs
  ffmpeg pipewire nvidia-utils kwin xdg-desktop-portal-kde; makedepends cargo clang; `!lto`. `makepkg -f` here:
  57 s, tests pass, NEEDED libavutil/libavcodec/libpipewire/libgcc_s/libc. makepkg output is gitignored.
- **system-config** (uncommitted, next to its earlier uncommitted annex firewall + OpenSnitch changes, which `-D`
  shows as already applied): `kde.task` task `annex` (github annex ... `path=dist/arch pkg=annexd` +
  `user-service annexd.service`); `versions.yaml` `github.annex` 0.1.0-1 + the step 4 commit. `taskpod main.task --check` valid; `-D -r annex` shows the build
  and `systemctl --user enable --now annexd.service`. Note: `enable --now` starts annexd at once: stop any
  `just daemon` first.
- **Surface: surface-rt `build/repo/annex/PKGBUILD`** (pkgname `annex` 0.1.0-1, armv7h; source
  `git+https://github.com/Moudoux/annex.git#commit=$_commit`; cross-build in `build()` with armv7-cc, `RUSTFLAGS=-C target-cpu=cortex-a9`,
  makepkg's x86 CFLAGS/LDFLAGS unset; `llvm-strip` like rtshell): `/usr/bin/annex`,
  `/usr/share/applications/annex.desktop`, `/usr/share/licenses/annex/{LICENSE,OFL.txt}`; license MIT +
  OFL-1.1-no-RFN; depends glibc gcc-libs rtshell linux-surface-rt. `make-repo.sh` builds it. New `build/repo/install-annex.sh` (shellcheck/shfmt clean):
  surface-repo-add, `pacman -Syu --needed annex`, `pacman -Qk`. REBUILD.md has an annex paragraph.
  **Test build** (throwaway clone of this working tree in the scratchpad, `CARCH=armv7h makepkg -f -d`): 24 s,
  2.43 MB binary (same size as a stripped `just surface` build), NEEDED libgcc_s/libm/libc; on the Surface its
  `--bench-crypto`: open 33.8 us/datagram, 4.8 % of a core at 13.6 Mbit/s (as M3). Surface has rtshell 0.1.0-7,
  linux-surface-rt 7.0.1-7; the hand-installed `~/.local/share/applications/annex.desktop` is still there.
- **Left**: PC: `taskpod main.task -D` then `taskpod main.task -r
  annex` (user, sudo) -> check `systemctl --user status annexd`, `pacman -Ql annexd`, a session from the Surface.
  Surface: `build/repo/check-updates.sh` (SAFE), `make-repo.sh`, copy `surface/` + `install-annex.sh` to
  `/tmp/pkgs/srt/` (REBUILD.md), user runs `sudo sh /tmp/pkgs/srt/install-annex.sh`, removes the hand-installed
  .desktop, launches annex from Home. Commit system-config and surface-rt changes is the user's call.

**M4 step 4 handoff (2026-12-12 ~18:10).** PLAN 7 M4.4: PKGBUILDs. State: master at `ffa6549`
(elastic FIFO default), clean apart from this block; no remote. What step 4 covers, from PLAN and earlier notes:
- **Font licence: done 2026-12-12 (uncommitted)**: `crates/annex/fonts/OFL.txt` = the font's copyright line (from
  NotoSans-Light's name table) + the standard OFL 1.1 text (identical to `/usr/share/doc/systemd/LICENSES/OFL-1.1.txt`;
  noto-fonts' own `/usr/share/licenses/noto-fonts/LICENSE` turned out to be Apache 2.0, not the OFL). README updated.
  Was: `crates/annex/fonts/README.md` says the full SIL OFL 1.1 text must ship with the
  baked bitmaps and isn't added yet (`bake.py` already refers to `fonts/OFL.txt`). A local copy is on this PC in
  `/usr/share/licenses/noto-fonts/LICENSE` (check it is the OFL 1.1 text for Noto Sans). The annex package
  installs it under `/usr/share/licenses/annex/`.
- **PC package (annexd + `dist/annexd.service`)** through system-config (`~/Documents/Code/system-config`, its
  CLAUDE.md applies; taskpod tasks under `arch/`): build annexd, install `/usr/bin/annexd` and the user unit,
  enabled at login (step 1 noted "system-config `user-service annexd.service`"). `systemd-analyze --user verify` on
  the unit only complained that `/usr/bin/annexd` didn't exist yet.
- **Surface package (annex + `annex.desktop`)** in the `[surface]` repo (`~/Desktop/surface-rt`; its CLAUDE.md
  applies; repo notes `notes/06-package-repo-and-login.md`; the rtshell PKGBUILD there is the pattern; cross-built
  with `~/Desktop/surface-rt/build/shell/armv7-cc`). `annex.desktop` is now installed by hand in the user's
  `~/.local/share/applications` on the Surface: the package puts it in `/usr/share/applications`, and the user
  removes the manual copy. Installing on the Surface is root: a script the user runs.
- **Source**: github.com/Moudoux/annex (public, decided 2026-12-12 ~18:30).
- Ask before adding packaging dependencies; no sudo (give the user the commands).

**Display events: the elastic FIFO (2026-12-12 ~17:55; built, measured; committed ~18:05 with 10 s / 1.5x).** Fixes invariant 1 on
today's network; costs latency (open decision below).
- **Policy** (`elastic.rs`, pure logic, 6 tests; `display.rs` takes frames from it on each frame callback, or at
  once with no callback pending, as the mailbox did): a FIFO of decoded frames, one commit per callback. A late
  frame is shown a vblank late (one repeat) and the frames behind it queue (the level goes up a vblank, no skip).
  At most 3 queued (one more drops the oldest); after a stall (oldest waited > 100 ms: Home, rtshell stalls) only
  the newest is kept. **Come-down rule**: each shown frame's slack = presented - refresh - 2 ms (rtshell's render
  deadline) - handed-in time = how early it was for the vblank before the one it got. Once every frame shown in
  the last 10 s (and 10 s since the last level change) had slack >= 1.5 x the jitter margin, the next frame due
  for commit is dropped (one skip): the one after it takes its vblank, a vblank earlier. Jitter margin = p90 - p5
  of arrival (decoded - PC capture) over 10 s, 2-12 ms. Debug: `ANNEX_ELASTIC=W,S` (window s, margin scale);
  `--mailbox`; the 5-s stats have an `elastic:` line (margin, downs, overflow, stale).
- **Simulator** (`scratch/m4/sim/sim3.py TRACE policy...`, policies `BASE/dW/M`: e.g. `fifo/d10/a1.5`;
  sweeps in `sweep{1,2,3}-*.txt`). Skips+repeats per 10 s, capture->shown p50:

  | trace | mailbox | **fifo/d10/a1.5 (default)** | fifo/d5/a1 | FIFO, no come-down |
  |---|---|---|---|---|
  | m4-clip-5min (today) | 3.91, 51.5 | 0.41, 61.9 | 0.54, 59.6 | 0.31, 63.8 |
  | m4-elastic-clip-10min (today, device run below) | 1.18, 49.4 | **0.24, 65.5** (device 0.25, 65.5) | 0.56, 51.9 | |
  | m4-mailbox-clip-10min-b (today) | 3.21, 58.1 (device 7.08, 44.0) | 0.42, 60.4 | 0.76, 59.5 | |
  | mailbox-clip-10min (M3) | 0.03, 46.2 | 0.15, 44.5 | 0.49, 31.0 | 0.00, 62.9 |
  | base-clip-10min (M3) | 0.08, 44.2 | 0.12, 42.8 | 0.39, 41.4 | 0.00, 59.2 |
  | base-motion-10min (M3) | 0.00, 53.0 | 0.02, 52.6 | 0.24, 37.6 | 0.00, 53.0 |

  Robust to the render-deadline guess: with rtshell needing 3 or 4 ms instead of 2, results change by <= 0.03
  per 10 s. The simulator matches the elastic FIFO on the device (0.24 vs 0.25, p50 65.5 both); for the mailbox
  it reproduces the mechanism but not which of its two levels it settles on (device 44 ms, sim 58: the mailbox
  is chaotic between levels). Medians move in whole vblanks (the policy sits on a level).
- **Device** (Surface on 5520 MHz / ch 104, 40 MHz; logs and traces `scratch/m3/display/m4-*`):

  | run | events per 10 s (skips/repeats) | capture->shown p50 / p99 | notes |
  |---|---|---|---|
  | elastic, clip, 600 s | **0.25** (8/7) | 65.5 / 86.5 | 8 downs; gaps > 50 ms 5 |
  | mailbox, clip, 600 s, right after | 7.08 (211/210) | 44.0 / 60.6 | gaps > 50 ms 18 |
  | elastic `ANNEX_ELASTIC=5,1`, clip | 0.91 (22/20) | 53.5 / 71.5 | 468 s: the PC went to sleep |
  | elastic, KWin motion, 600 s | **0.64** (13/25) | 64.0 / 92.2 | 24 loss bursts, 273 datagrams, all recovered; annex 19.6 %, rtshell 11.4 % of a core |
  | elastic, clip + ui.script | Control Center x3: 0 | | Home x3: as M3's mailbox (147 skips + ~120 repeats per 5 s: hidden ~2 s per cycle); back on plane 76 each time; after Home a vblank higher (64 -> 82 ms) until the next come-down ~10 s later |

  First 60-s run: 0.18 per 10 s; the trace shows why it stays up: median slack 31 ms, but slack < 10 ms (the
  rule's 1.5 x margin) ~4 times per 10 s, and frames that would be late a level lower (slack < 0) 0.65 times per
  10 s (~1.3 events per 10 s if it went down): the network tail (p99 ~35 ms) sets the level.
- **Decided by the user (~18:05): keep 10 s / 1.5x** (fewest events). Was: the default meets the gate everywhere measured (0.02-0.64 per 10 s) but sits at
  64-66 ms median on today's Wi-Fi (M3's quieter traces: 43-53 ms, as the mailbox). `d5/a1` is ~10-15 ms lower
  (53.5 on the device today) at 2-4x the events (0.91 on the device, at the gate). Latency on this channel is set
  by the Wi-Fi tail; pinning a quieter channel would lower it under either setting.
- **ui.sh**: since touch reaches the PC (M3 step 3), rtshell's scripted gestures in `ui.script` are injected on
  `Virtual-annex`: on KWin capture they moved the ffplay window away and the stream froze (first try, run
  `m4-elastic-ui`, invalid). `UI_MODE=clip scratch/m3/display/ui.sh NAME` with `just daemon-clip` (annexd drops
  touch with no virtual output).
- Not done: a mailbox KWin motion run today for comparison (M3: 0.02); `annex --replay` doesn't know the
  callback-driven policies (use sim3.py).

**Display events: investigation (2026-12-12 ~17:15; findings, no code change).** Invariant 1 (< 1 skip/repeat per
10 s) fails on today's network: clip runs 0.0-10 events per 10 s after the warm-up (10-min run 2.94), with 0
frames lost. Trace of a new 5-min clip run: `scratch/m3/display/m4-clip-5min.{csv,log}` (summary 4.86 per 10 s,
p50 51.2 ms). Scripts (Python, run with `python3 -I`): `scratch/m4/sim/`.
- **Mechanism.** Events are skip+repeat pairs (90/88 in the 10-min run): a frame decoded just after its
  callback/render slot is shown a vblank late (repeat); the next frame arrives in time, two frames meet in the
  mailbox and the older is replaced (skip), which puts the phase straight back on the edge. Each jittery stretch
  near the edge gives a series of pairs.
- **Why now and not in M3: arrival jitter.** capture->ready (network) p99 **34.7 ms** now vs 9.9 ms in M3 (p50
  4.2 vs 3.4-3.6); capture->decoded p90-p10 7.9 vs 4.1-4.6 ms (`jitter.py`). Decode unchanged (p50 8.5 ms). The
  AP is now on 100-112 (moved by its nightly optimisation; the Surface links at 40 MHz). In the M3 traces the
  mailbox gave 0.03-0.08 events per 10 s at every latency level (40-57 ms) (`phase.py`).
- **Phase drift.** The arrival phase against rtshell's callbacks drifts by minutes: 0.75 ms/min in M3's traces,
  2.75 ms/min today (`drift.py`, `phase.py`). The Surface's CLOCK_MONOTONIC is being slewed (vblank times
  against a linear fit wander 0 -> -8.8 -> 0 ms over 5 min while vblank intervals stay 16.667 ms +-0.1), so part
  of the drift is time sync, not crystals. A run can sit near the edge for minutes: why runs differ so much.
- **rtshell's commit handling, measured** (`rtshell.py`, matches **17816 of 17886** frames to the exact vblank):
  a commit with no page flip pending is rendered at once and shown at the next vblank (353 frames, commits up to
  14.7 ms into the interval: the elasticity after a repeat); with a flip pending it is rendered ~1.38 ms after
  that flip's vblank (callback then; p99 6.5 ms) and shown at the vblank after.
- **Simulator** (`sim2.py TRACE.csv mailbox adaptive fifoM`): replays all decoded frames at their recorded decode
  times against the trace's vblanks, rtshell as above. Mailbox on m4-clip-5min: **3.91 per 10 s, p50 51.5, p99
  61.5** (measured 4.86, 51.2, 61.7: ~80 % of the events, latency exact). On M3 traces 0.00-0.08 (as measured).
- **Candidates simulated** (FIFO: commit the oldest frame on each callback; skip only when the next frame arrived
  >= M before the callback, or 3 are queued):

  | trace | mailbox | fixed M = 6 ms | fixed 8 ms | adaptive M (p90-p5 of capture->decoded over 10 s, 2-12 ms) |
  |---|---|---|---|---|
  | m4-clip-5min (today) | 3.91, p50 51.5 | 0.98, 57.3 | 0.44, 60.6 | **0.37, p50 61.8, p99 70.4** (M p50 8.0) |
  | mailbox-clip-10min (M3) | 0.03, 46.2 | 0.02, 49.2 | 0.00, 62.9 | 0.03, 49.2 (M 4.6) |
  | base-clip-10min (M3) | 0.08, 44.2 | 0.00, 59.2 | 0.00, 59.2 | 0.00, **59.2** (M 4.1) |
  | base-motion-10min (M3) | 0.00, 53.0 | same | same | same |

  The adaptive margin meets the gate on today's network at +10 ms median (within the 55-60 ms the user accepted
  for now; PLAN 2's < 50 ms target is already not met). **Open problem**: once a late frame raises the level, the
  FIFO only comes back down when two frames wait at a callback; when frames arrive just *after* the callback
  (the "commit at once" phase, M3's base-clip at 40-45 ms) that never happens, so it stays a vblank higher for no
  benefit (+15 ms there). Next: a "come back down" rule, e.g. drop one frame after W s in which every frame could
  have been shown a vblank earlier with margin M (covering both the queued and the commit-at-once phase); check
  it on all four traces (events and latency), then build it as the default policy in `display.rs` (the mailbox
  stays as an option), and measure on the device (10-min clip runs, a KWin motion run, Control Center / Home).
  Rejected so far: a fixed margin (too costly when the network is quiet).
- Measurement notes: annex's `capture->shown` depends on the clock offset from pongs (which also moves with the
  slewing); the simulator uses the trace's own `capture_us`. The user was asked to consider pinning the 5 GHz
  channel (nightly optimisation off); not answered yet.

**M4 step 3 (2026-12-12 ~16:40; done, uncommitted).** PLAN 7 M4.3. Wi-Fi power save: nothing to do (off for
good through the "Annex" connection, PLAN 4.4, decided by the user).
- **Code, annex.** `net::discover(..., direct: Option<Target>)`: besides waiting for beacons, tries a TCP
  connect to the last PC streamed from every 250 ms (`DIRECT_EVERY`, 150 ms timeout) for the first 30 s
  (`DIRECT_FOR`; after that only beacons: a sleeping PC makes every try an ARP broadcast), only if its key is
  among this store's peers; a connected try is handed to `connect` (`Pc.stream`), and the handshake must
  prove the key. `connection.rs`: the last PC (`Target`: address + public key) is kept in memory and in
  `~/.cache/annex/last-pc` on the Surface (`ADDR:PORT HEXKEY`, not secret, written when it changes; for the
  next launch); after a failed connect the retry waits 250 ms instead of 1 s when there is a PC to try
  directly. `main.rs`: SIGTERM/SIGINT are blocked in all threads and taken by a `signals` thread that sets
  the stop flag: the app quits like closing the window (Bye, session summary). `display.rs`: the reconnect
  timer only stops on a frame of a newer session (a late frame of the lost one logged "video back 4 ms").
- **Code, annexd.** On stop it closes the listening socket and stops beaconing at once: before that, a viewer
  retrying while the old annexd drained was accepted by the kernel and then reset, or found it by a last
  beacon and was refused, and waited 1 s.
- **Measured** (clip source; the AP is now on **100-112, 80 MHz**, not 52/80: see "Wi-Fi channel" below;
  logs `scratch/m4/s3-*`):
  - launch -> first frame, 5 each: beacon only 1098 / 1438 / 601 / 985 / 1355 ms (beacon after 12-836 ms);
    **direct 598 / 638 / 639 / 605 / 581 ms** (connected 2-3 ms after start);
  - annexd restart (SIGTERM, then start at once), 3x: **video back 528 / 525 / 490 ms** after the loss (step 4:
    1464 ms); found by the new annexd's first beacon after 72-116 ms (its direct try at t0 was refused: not up
    yet). The rest is annexd starting its pipeline (~340 ms Hello -> Welcome);
  - SIGTERM to annex: "SIGTERM: quitting", session ended ("annex quits") and summary 39 ms later, annexd saw
    the viewer go at once;
  - PC suspend/resume not re-measured (Claude blocks sleep): expected ~unchanged for sleeps over 30 s (beacons
    only by then), better for short ones (direct tries).
  - **10-minute Wi-Fi run** (610 s, clip, 60 fps motion): **0 frames lost, 0 keyframe requests**; 27 datagrams
    missing in 3 bursts, all recovered (0 abandoned); 6 gaps > 50 ms (longest 72 ms); control TCP retransmits 0.
    The 60 ms NACK give-up was never reached: **no loss tuning needed** on this channel.
  - Same run, display: **2.94 skips+repeats per 10 s** after the first 5 s (90 skips, 88 repeats in 605 s),
    capture->shown p50 50.2 p99 62.0 max 79.4 ms. Misses the < 1 per 10 s gate with no loss behind it: see
    "Display events without loss" below.
- **Display events without loss (open, most important now).** Clip runs today, all with 0 frames lost: 0.00,
  0.72, 2.10, 2.79, 2.94, 10.05 events per 10 s after warm-up; M3 step 2 measured 0.12 on the clip (10 min).
  Same as the open "latency level" and "no-touch baseline worse than step 2" items; now visible in every
  session summary. Not investigated. Start from `--trace` + `analyze.py` on a run with many events.
- **Wi-Fi channel (2026-12-12).** The U7 Lite moved itself from 52 (80 MHz, set 2026-12-11) to **100-112
  (80 MHz)**: "Channel AI Optimization" runs nightly at 03:00 on both bands (user's screenshot). Airtime scan
  (user): low use on 36-112; strongest neighbours on 36-48 (~-68 dBm, where the M3 stalls were), weak ones on
  100-112 (-82 to -95). The Surface (802.11n) links at 40 MHz, MCS 15, 300 Mbit/s, -42 dBm. Suggested to the
  user: turn the nightly optimisation off for 5 GHz and pin a measured-good channel (100-112 ran clean above;
  52-64 did in M3), since it can move to an unmeasured or busy channel any night. Both are DFS channels: a
  radar event forces a move (about a minute of silence on a move to another DFS channel).

**M4 step 2 (2026-12-12 ~16:15; done, uncommitted).** PLAN 7 M4.2, as agreed: log lines + a per-session summary,
no overlay.
- **Code.** `summary.rs` (new, pure, 5 tests): `Histogram` (100 us buckets to 1 s + overflow, 40 KB, percentiles
  to the bucket edge) and `Totals` (one session's display totals: frames shown; skips and repeats split into the
  first 5 s after the first shown frame (`WARMUP_US`) and after; capture->shown histogram after the warm-up and
  the warm-up's maximum), `line()` formats the summary with the receive counters. `Shared.summary` (Mutex):
  the connection thread starts it with each session and, when the session ends (lost or quitting), logs
  `session N summary: ...` (`connection::log_summary`: the receive thread's last counters, <= 50 ms old, if
  they belong to that session). `display.rs` adds every presented frame (latency, repeats) and every skip
  (mailbox replaced, policy dropped, discarded) of the current session. `--stats`: the 5-second lines also in
  the journal (`main::stats_flag`, read before argument parsing); summaries are logged always (info).
- **Why the warm-up split**: the first run's summary said p99 226 ms over 1110 frames; 12+ start-up frames
  sat at exactly 226.29 ms (the mailbox at a high latency level until its 12 start-up skips drain it), so
  whole-session percentiles mostly measured the start. Each start in these runs: 11-12 skips, max 237-249 ms
  in the first 5 s.
- **Tested** on 52/80 with the clip source (`ANNEX_TEST_SOURCE=scratch/m0/clip.bgr0`; logs `scratch/m4/`):
  - over SSH, 60 s with an annexd SIGTERM + restart at ~20 s: session 1 summary (lost) and session 2 summary
    (at exit) both match the sum of their 5-second lines (skips 70 = 12+52+5+1, repeats 13). Session 1 had a
    real bad window (52 skips, Wi-Fi gaps 61 ms); session 2: 10 events per 10 s at p50 46 ms (the open
    "latency level" issue below, not this step);
  - journal mode (stderr not a terminal, no `SSH_CONNECTION`, as from Home): without `--stats` only the
    summary (`journalctl --user -t annex` on the Surface): 0.00 events per 10 s after the warm-up, p50 55.3
    p99 55.4 ms; with `--stats` the 5-second lines too, summary 2.10 per 10 s (1 skip + 1 repeat), p50 50.7
    p99 50.8 ms.
- Headless sessions log "no frame shown" (no display totals).

**M4 step 1 (2026-12-12 ~16:05; done, uncommitted).** PLAN 7 M4.1.
- **Idle cost** (annexd running, no viewer, 60 s, `/proc` sampling): **CPU < 1 tick in 60 s (< 0.02 % of a
  core), 2.3 context switches/s, RSS 25 MB, 2 threads** (`annexd`, `input`). Fine for always-on.
- **Code.** `main.rs`: SIGTERM (systemd) and SIGINT stop the same way: a `watch` stop flag in
  `session::Shared`, sessions in a `JoinSet`, up to 2 s (`STOP_GRACE`) for them to end. `session.rs`: a
  streaming session sees the flag, sends `Bye(Normal)`, then the usual teardown (pipeline stop, KWin removes
  `Virtual-annex`). Pairing/handshake connections don't watch the flag (they end with the process).
- **`dist/annexd.service`**: `WantedBy=`/`PartOf=`/`After=graphical-session.target`, `Requisite=` it, after
  `xdg-desktop-portal.service pipewire.service`, `Type=exec`, `ExecStart=/usr/bin/annexd`,
  `Restart=on-failure`, `RestartSec=2s`, `TimeoutStopSec=5s`, `Slice=app.slice`. `systemd-analyze --user verify`:
  only "/usr/bin/annexd not executable" (not packaged yet). The user manager has `WAYLAND_DISPLAY`,
  `XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP` (Plasma imports them).
- **Tested** as a transient unit with the same properties (`systemd-run --user --unit=annexd-test ...
  target/release/annexd`; nothing installed), KWin capture, Surface over SSH (logs `scratch/m4/`):
  - logs go to the journal (`journalctl --user -u <unit>`); the portal restored silently ("touch input ready
    in 3.38 s" on the first start after login-time idle, 10 ms on the next);
  - Surface: launch -> first frame 1316 ms;
  - `systemctl --user stop` while streaming: SIGTERM -> Bye -> unit stopped in **160 ms**, `Virtual-annex`
    gone; annex "annexd said bye: Normal" -> Reconnecting screen at once;
  - SIGKILL -> `Restart=on-failure` restarted it **2.1 s** later; annex reconnected, video 0.25 s after the
    new annexd listened.
- **Install (step 4)**: the package puts the unit in `/usr/lib/systemd/user/`; system-config enables it with its
  `user-service` template. OpenSnitch will likely prompt once for `/usr/bin/annexd` (rules are per path).

**M3 step 4 (2026-12-12 ~12:20; done, committed as `8145852`, not pushed).** Per PLAN 7.4; the state machine
and screens were agreed with the user before coding (no auto retry after Rejected: tap; idle inhibit only
while pairing/connected/video; Noto Sans Light baked as bitmaps).
- **Code.** `connection.rs` (new): the connection thread's loop SEARCHING -> connect -> PAIRING -> CONNECTED
  -> video -> lost -> SEARCHING; Busy retries after 2 s, Version/Failed after 5 s (those screens stay while
  the PC is still in sight: no flicker), Rejected waits for a tap (`Shared::retry`), a pairing that ended
  >= 59 s after `PairPending` reads "No answer" (annexd sends the same `Bye(Rejected)`; the wording sticks
  across retries refused without asking). Per session: own control + receive threads and stop flag,
  `ClockSync` reset, `Shared.control: Mutex<Option<Control>>`; on quit a Bye. The decode thread, decoder,
  GEM buffers and wl_buffers live for the whole run (jobs and frames carry `session`; the decoder restarts
  at a keyframe; the display shows only frames of the session it was told, `ToDisplay::Video(n)`).
  `net/`: discovery waits forever (stop-aware, `slow` callback), `connect` returns `ConnectError::Refused
  {reason, pairing}`, the control socket has a 500 ms write timeout and a failed send shuts it (a half
  frame). `status/` (new): `Screen` (texts, layout, centred, rtshell's dark theme colours, long PC names
  shortened) and `font.rs` (reads `font.bin`, alpha blit into XRGB8888; no font library). `fonts/bake.py`
  (Pillow via `uv`, dev-time only) bakes Noto Sans Light 22/36 px ASCII + 160 px digits (171 KB);
  `fonts/README.md` (OFL; full licence text still to add before any redistribution). `display.rs`: status
  mode (SHM XRGB8888 buffers, at most two, drawn once per screen, freed once video is presented), idle
  inhibit by state, touch to the PC only while video shows, a tap on Rejected retries; frames ordered by
  (session, frame) (frame numbers restart per session: before that fix a reconnect counted 0 fps shown for
  as long as the previous session had lasted); logs `launch: first screen rendered`, `launch: first frame
  shown`, `reconnect: video back N ms after the stream was lost`. `main.rs`: started from Home (stderr not
  a terminal, no `SSH_CONNECTION`) logs go to the journal (`journalctl --user -t annex`), 5-s statistics off
  there unless `ANNEX_LOG` (target `annex::stats`); statistics only the CPU line while not streaming.
  `crates/annex/annex.desktop` = the entry installed (by Claude, user-approved) as
  `~/.local/share/applications/annex.desktop` on the Surface (`Exec=/home/alarm/annex/annex`,
  `Icon=video-display`, `StartupWMClass=annex`); shows in Home's Apps with the monitor icon. 7 new tests
  (status, font), `just check` green.
- **annexd bug fixed** (`session.rs` `BusyGuard::take`, from M2): `bool::then_some(Self(flag))` built the
  guard eagerly, so a *refused* viewer's guard was dropped at once and cleared the running session's busy
  flag: the next viewer streamed alongside the first. With two NVENC sessions, stopping one made annexd
  segfault ~2 s later in a `libnvcuvid` thread (coredump 11:57:56). Now `then(|| ...)`, regression test
  (fails on the old code). The driver crash itself is not investigated (unreachable now).
- **Measurements** (52/80, `just daemon-clip`-style annexd, logs and screenshots `scratch/m3/step4/`; scripts
  `run.sh`, `restart.sh`, `busy.sh` there):
  - **Launch -> first frame: 666 / 1152 / 1575 / 767 / 794 ms** (process start, from `/proc/self/stat`, to
    the first frame's presentation; from Home 831 ms). Parts: first screen rendered 129-177 ms after start;
    waiting for a beacon 77-983 ms (1 Hz: the spread); handshake ~7-23 ms; Hello -> Welcome ~340 ms (annexd
    starts its pipeline); Welcome -> first frame ~210-250 ms. The first 5 s after a start show 11-13 dropped
    frames (start-up burst, capture->shown p99 ~250 ms; as before step 4).
  - **annexd restart**: immediate restart (kill + start, like `systemctl restart`): **video back 1464 ms**
    after annex saw the connection close (detected at once). 983 ms of it waited for a beacon: the new
    annexd's first beacon went out ~55 ms before annex listened again (a race; idea: also try the last
    address directly after a loss). annexd down 10 s, then started: video back 0.48 s after its first beacon
    (10449 ms after the loss). Every session after a reconnect: 60.0 fps, 0-1 skips per 5 s, rtshell
    `video elements=1 on_plane=1` and `primary_renders="0"` (direct scanout).
  - **Busy** (annex-view holding annexd): Busy screen, refused every ~3 s (2 s pause + next beacon), annex
    connected 1.6 s after annex-view left, video 0.6 s later.
  - **Pairing timeout** (fresh `ANNEX_STATE_DIR=~/annex/scratch/state-timeout` on the Surface, nobody
    answering): Pairing screen with the code, `No answer from archlinux` 60.0 s later, tap (rtshell input
    script) -> searching ~2 s (new PC: 2 s of beacons) -> refused at once -> same screen.
  - **CPU while searching** (65 s, annexd stopped): **annex 0.55 % of a core, rtshell 0.35 %**, system 9.4 %
    busy; RSS 8.4 MB with a screen shown (one 4.2 MB SHM buffer), 4.6 MB while streaming (pool freed).
  - **Pairing with the user** (fresh test stores `~/annex/scratch/state-{reject,accept}`): **Reject**: code
    matched (7142), "archlinux didn't accept this device" 48 ms after annexd's refusal (user answered 3.4 s
    after the prompt). **Accept**: code matched (9624), video on the plane 0.23 s after Accept (key stored on
    both sides; that throwaway key is now in annexd's peers on the PC).
  - **PC suspend/resume** (user suspended from KDE, ~30 s asleep; annex detached on the Surface, clip
    source): suspend entry 11:14:07.5 UTC -> annex "annexd silent for 3 s" 11:14:11.2 -> Reconnecting screen;
    suspend exit 11:14:37.8 -> annexd ended the old session at once (its 3 s timer fires right after resume,
    so no Busy) -> Ethernet link up 11:14:40.9 (igb autonegotiation, **3.0 s after resume**) -> annexd
    accepted annex 11:14:41.8 (first beacon after link up) -> **video back 11:14:42.6: resume -> video
    ~4.8 s** (+-0.4 s, two clocks), 60 fps afterwards. Only the beacon wait (~0.7-1 s) is annex's to
    shorten. Not checked: a KWin-capture run after resume (the session locks on suspend).
  - Trap found: **Claude Code holds a `block` sleep inhibitor while it works** (`systemd-inhibit --list`:
    "Claude is working on a task"): `systemctl suspend` from a Claude command does nothing; the user
    suspends after Claude's turn. Start annex on the Surface detached for such tests (`setsid nohup ...
    --seconds N > /tmp/annex-suspend.log 2>&1 < /dev/null &`; the ssh client then hangs: use `ssh -n`
    plus a timeout, or stop the client, annex keeps running).
- **rtshell facts found** (surface-rt, not changed): a new window's static SHM content gets no
  `wp_presentation` feedback (rtshell takes feedback only in a later render, and a static screen causes
  none): annex times the first screen by its frame callback instead (rtshell sends it right after the render).
  Screenshots: `pkill -USR1 -x rtshell-annex` -> `/tmp/rtshell-shot-N.png` (YU12 video shows black).
- **Ideas, not done**: reconnect straight to the last address after a loss (saves up to a beacon interval);
  a beacon probe so launch doesn't wait up to 1 s; SIGTERM handling (a kill sends no Bye; annexd notices
  the EOF anyway).

**Handoff 2026-12-12 ~12:00: circles for taps only done (committed as `6a6c1db`), next M3 step 4.**
State: `c27878a` (step 3) and `6a6c1db` (taps-only circles) committed, not pushed; tree clean. `6a6c1db` has the circle rule (`circles.rs` `Tracker`, 5 new tests;
`display.rs` slots keyed by circle, tracker fed by the wl_touch handlers; `touch.rs` `active()` now test-only),
bare circle commits as the default (`ANNEX_CIRCLE_COMMIT=fold` = the old folding, debug),
CLAUDE.md, PLAN 4.4/7, this file. In `scratch/` (gitignored, not in git): `tap.script`, `drag-run.sh` `SCRIPT=`,
`series.sh` (fold run now explicit).
- Next: **M3 step 4** per PLAN 7 (status screens, reconnect after annexd restart / PC sleep, `.desktop`).
- Open, lower priority: the mailbox's latency state decides most of the video events (below: runs sitting at
  ~40-43 ms capture->shown get 10-24 events per 10 s, runs at a steady 46-58 ms 0-4, circles or not); today's
  no-touch baseline vs step 2's 10-min 0.02; stale first frame after Home; rtshell stalls 1-3 s about every
  10 min (surface-rt); shown circles cost rtshell +7-9 % of a core (taps; ideas: fewer fade steps, e.g. 8 at
  32 ms, or a shorter fade); one drag run lost KWin capture at 43 s (`s2-fold-1`: annexd went 60 -> 0.1 fps,
  PC side; the ffplay window's state wasn't checked).
- **Circles for taps only (done 2026-12-12, user's choice "option 2", pinned at the down point)**. Rule
  (`circles::Tracker`, pure, fed by `wl_touch` down/motion/up/cancel so rtshell's down+up-in-one-frame edge tap
  still gets one): a circle appears at the down point and stays there (it never follows the finger); it fades
  (250 ms, as before) on up/cancel, or from the moment the finger is more than `MOVE_PX` = 10 px from the down
  point; that contact then shows nothing until its up, even back near the start. Each contact on its own; a
  reused wl id after an up is a new contact. No hold limit (a long press keeps its circle). Driven by events
  rather than `Touches::active()` because a snapshot in the idle callback never sees a contact that lands and
  lifts within one frame. Not checked by screenshot (unit tests + the device runs below).
- **Measurements** (52/80, real KWin capture + ffplay testsrc2 on `Virtual-annex`, 60 s motion runs, touch from
  10 s; events = skips + repeats per 10 s, mean of the 10-40 s windows (`analyze.py`), pre-touch = the 0 s
  window; CPU = % of one core, mean of annex's reports in the touch window; circle = touch event -> circle shown
  p50, median of the reports (p99 max). Every run: 60 fps, rtshell's log `video elements=1 on_plane=1`. Traces
  `scratch/m3/display/s{2,3,4,5}-*`, annexd logs `scratch/m3/touch/s*-annexd.log`.)
  - **Drags** (`series.sh 2`, `drag.script`: 44 s of one-finger drags; `s2-fold-1` invalid (capture stopped),
    rerun as `s2-fold-3`):

    | run | pre-touch | dragging | capture->shown p50/p99 | rtshell | circle |
    |---|---|---|---|---|---|
    | no circles 1 / 2 | 2 / 10 | **0.00 / 10.25** | 55.1/55.7, 40.0/57.0 | 13.3 / 11.9 | - |
    | bare 1 / 2 | 1 / 3 | **0.25 / 0.00** | 55.8/56.6, 57.2/57.9 | 14.3 / 14.2 | 29.4 / 29.6 (30.6) |
    | fold 2 / 3 | 1 / 3 | **0.25 / 2.00** | 55.9/57.4, 44.8/61.1 | 14.2 / 13.7 | 46.2 / 43.5 (47.7) |
    | old circles (s1, same script) bare / fold | 12, 5 / 20, 5 | 22.5, 24.0 / 28.3, 16.5 | 48-51 | 16.8-19.7 | 30 / 46 |

    (s1 recomputed with the same windows: no circles 5.5 / 1.0, rtshell 11.4 / 11.5; the earlier table's 33.0 and
    2.0 used other windows.) **Drags now cost the video nothing measurable and rtshell 14 % (no circles 12-13 %)**:
    a drag shows its circle for 250 ms at the start only.
  - **Taps** (`tap.script`, new: 133 taps over 40 s, one every 300 ms, 60 ms down, each far from the last, every
    4th wobbling 5 px; a circle is on screen nearly all the time; `series.sh 3` and `4` with `SCRIPT=tap.script`):

    | run | events s3 1 / 2, s4 1 / 2 | rtshell | annex total | circle p50 (p99 max) |
    |---|---|---|---|---|
    | no circles | 4.0 / 3.5, 0.5 / 0.5 | 9.1-9.7 | 13.9-14.6 | - |
    | bare | 4.0 / **24.25**, 1.0 / 1.0 | 16.5-18.7 | 15.5-17.0 | **23.3-24.1 (31.4)** |
    | fold | 4.5 / 10.25, 0.75 / 3.0 | 15.8-17.8 | 16.1-16.8 | **37.0-39.8 (47.1)** |
    | default (bare) `s5-default-1` | 3.0 | 17.1 | 16.0 | 24.3 (30.6) |

    The two high runs are latency-state runs, not circle runs: `s3-bare-2` hopped between 43 and 59 ms
    capture->shown with 14-17 events in each window (4 and 1 in the steady ones), `s3-fold-2` sat at 43.6 ms;
    `s2-nocircles-2` (no circles, 40 ms) had 10.25. Without those, circles and no circles both give 0.5-4.5.
    **Shown circles cost rtshell +7-9 % of a core** (it composites the primary every frame while one shows) and
    annex ~+2 %.
  - **Commit mode: bare is now the default.** Folding didn't measure better for the video (pooled: bare 0.25 /
    0 drags, 4.0 / 24.25 / 1.0 / 1.0 taps; fold 0.25 / 2.0, 4.5 / 10.25 / 0.75 / 3.0; the difference is
    `s3-bare-2`'s state hopping) and shows the circle ~15 ms later (taps 24 vs 39 ms, drags 29.5 vs 45 ms). Taps
    show circles sooner than drag starts (24 vs 29.5 ms; a few in the next vblank, 4-8 of ~200), not looked into.

**Handoff 2026-12-12: M3 step 3 (touch + circles, edge mask)** (done, see the block above and the "done" bullets). State: steps 0-2 committed (`82b487b`, not
pushed, tree clean). The Surface app decodes and shows the stream with the callback mailbox (numbers under
"M3 step 2: display"). Step 3 per PLAN 7.3 and 4.5.2:
- **Edge mask first, in a surface-rt session** (`~/Desktop/surface-rt/shell`, tracker DESKTOP-SHELL.md; not
  coded yet, checked 2026-12-12): while app_id `annex` is in front, only the bottom edge stays rtshell's
  (release = Home, hold = Overview); top/left/right edge touches go to the client. Check there that a
  bottom-zone touch that locks sideways is replayed to the app, not swallowed, and that edge taps are replayed.
  The rtshell build runs as `~/rtshell/rtshell-annex` behind the one-shot wrapper `~/rtshell/rtshell`.
- **Edge mask: done 2026-12-12** (surface-rt DESKTOP-SHELL.md "annex support" item 4; deployed as
  `~/rtshell/rtshell-annex`, old build `rtshell-annex.prev`). rtshell `[input] edge_bottom_only = ["annex"]` (its
  default). Checked by input script with `foot --app-id=annex` + `WAYLAND_DEBUG=1` (`scratch/m3/touch/*.script`):
  top/left/right taps and swipes reach the app; bottom tap = down + up together at lift (**annex must handle a
  contact that goes down and up within one `wl_touch.frame`**); bottom touch turning sideways = down at its start,
  then motion from the release point (a jump < 10 px); bottom hold = down after 250 ms; bottom swipe up = Home.
  Trap: foot raises rtshell's on-screen keyboard (bottom 310 px takes the touches); the script command `osk` hides it.
- **annex touch: done 2026-12-12** (uncommitted). `touch.rs` (pure, 6 tests): wl ids -> smallest free `u8` id,
  motions merged per frame (a down keeps its phase and takes the newer position), positions normalised to the
  configured surface, a frame never carries one id twice (down+up or down+cancel in one `wl_touch.frame` -> two
  messages, down first), `wl_touch.cancel` -> `Phase::Cancel` for every active contact. `display.rs`: sctk seat +
  wl_touch (only downs on the video surface count); sctk delivers a frame inside one dispatch without a frame
  callback, so a calloop idle callback sends it right after; `Shared.control` (`OnceLock<Control>`, set after
  connect) carries it, touches before the session are dropped. annexd: `debug!(?contacts, "touch injected")` per
  libei frame (`ANNEX_LOG=info,annexd::input=debug`). Device run (`just daemon`, KWin; rtshell input script
  `scratch/m3/touch/annex.script`, logs `annex-step2.log`, `annexd.log` there): **125 frames sent, 125 injected**:
  centre tap, drag (one motion per 16 ms step), two fingers (ids 0/1), edge taps top/left/right, bottom tap as
  two messages, right/top/left swipes to the PC, bottom sideways (down lands at the release point 612,758: the
  replayed down and the motion share a frame, so no 10 px jump), bottom hold (250 ms late), bottom swipe up = Home
  (nothing sent). Wall clocks (not synced closely: ~122 ms apart) give send->inject spread p50 +0.4, p90 +1.5,
  max +4.9 ms over the minimum; the absolute number needs step 4 (Pong offset). Not checked visually on the PC.
- **Touch circles: done 2026-12-12** (uncommitted). `circles.rs` (pure, 2 tests): 16 premultiplied ARGB 80x80
  images drawn once (0 = steady disc r 28 px, white fill 30 %, grey ring 55 %; 1-15 = fade + shrink to 60 % over
  250 ms, ease-out), 400 KB in one `RawPool`, buffers shared by all circles. `display.rs`: one subsurface per
  contact from a reused pool (sync mode, empty input region), reconciled with `Touches` in the touch idle
  callback, then a **bare parent commit** (subsurface positions apply only on a parent commit; no buffer
  attached, so the video is untouched; the mailbox's commit->shown stayed 30.6 ms p50). A 16 ms calloop timer
  steps fades. `--no-circles` (debug) turns them off. Device (`scratch/m3/touch/circles.script`, logs
  `annex-circles.log`, `circles-rtshell.log`, crops `circles-crops.png`): rtshell's log stayed `video elements=1
  on_plane=1` through drags and two fingers (screenshots: elements=2/3 = video + circles; the screenshot can't
  read YU12, so circles show over black: centre 77 = 30 % white, ring 42, centred on the touch points; the fading
  one smaller and darker). Not yet measured: circle latency, video stats while dragging, CPU (step 4).
- **Step 4 measurements (2026-12-12 ~10:00, 52/80, real KWin capture + ffplay testsrc2 on `Virtual-annex`)**.
  Runs: `scratch/m3/touch/series.sh 1` = interleaved 60 s motion runs (no circles / bare circle commits / circles
  folded into video commits, x2), each with 44 s of one-finger drags (rtshell input script `drag.script`, 2 s per
  drag, from 10 s); traces/logs `scratch/m3/display/s1-*`, annexd logs `scratch/m3/touch/s1-*-annexd.log`;
  `latency.py ANNEXD_LOG ANNEX_LOG` (annexd logs `t_us`/`recv_us`/`inject_us` per frame, annex logs `clock offset`).
  - **Touch -> injection: p50 0.3-2.5 ms, p99 2.8-5.4 ms, max 8.4-16.3 ms** (4 runs, 2794 frames each; gate
    < 10 ms: **passes**). annexd's part (received -> injected) 0.02 ms p50; the rest is Wi-Fi + TCP. Error: the
    offset (fastest Ping/Pong, median over the run; per-report spread up to 3.8 ms, so about +-2 ms). Measured from
    annex's handling of the wl_touch event, so rtshell's own input path is not included.
  - **Circle: touch event -> circle on screen p50 30.5 ms (bare commit) / 46 ms (folded)**, flat (p99 +1 ms).
    "Next vblank" fails as defined: with video running rtshell always has a flip pending, so any commit shows two
    vblanks later (the video's commit->shown is the same 30.6 ms); folding waits for the next callback (+1 vblank).
    Still well before the PC's own reaction (injection ~2 ms + KWin + capture->shown ~48 ms).
  - **Video while dragging (events = skips + repeats per 10 s; drag windows 10-50 s; pre-touch window 0-10 s)**:

    | run | pre-touch | dragging | capture->shown p50 / p99 |
    |---|---|---|---|
    | no circles 1 / 2 | 1 / 5 | **5.5 / 2.0** | 48.3/64.7, 49.2/49.8 |
    | bare circles 1 / 2 | 12 / 5 | **33.0 / 24.0** | 48.4/144 (an outage), 49.9/66.8 |
    | folded circles 1 / 2 | 20 / 5 | **28.2 / 16.5** | 49.4/79.8, 50.9/67.6 |
    | no touch (`touch-base-nodrag`) | 3 | 4.5 | 42.7/60.5 |

    **Touch itself doesn't hurt the video; the circles do (5-10x more events while dragging).** Today's
    no-touch baseline (4.5) is also worse than step 2's 10-min 0.02 (other conditions; not investigated).
    What is known: capture on the PC stays perfectly regular (no gaps); rtshell renders 60.0 fps (avg 2.1 ms,
    max ~11 ms, 0 empty) but gets only 112-119 new video commits per 2 s while circles show; annex's events are
    "replaced" frames (two decoded frames between two callbacks) after late, bunched arrivals: decoded gaps < 8 ms
    47 per 38 s while dragging vs 2 per 9 s before; capture->ready p99 26 -> 32-36 ms, ready->decoded p99 17 ->
    23 ms with circles; buffer waits 0. **CPU while dragging: rtshell 11-12 % -> 19.5-20 % of a core with
    circles; annex main 4.2 -> 5.8 %; annex total ~18.5 -> ~20 %; system busy 40-55 %.** Mechanism not found
    (CPU/memory contention on the Tegra while rtshell composites the primary each frame is the lead).
  - Accounting fix found on the way: a bare parent commit is a new content update, so rtshell reports the
    previous video commit as **discarded** although its buffer stays on screen (first circle runs showed ~50 %
    "skips" with rtshell at 120/120 video commits). Now every bare commit carries the current frame (`carried`);
    a frame counts as shown at its first presentation, as a skip only when its last carrier is discarded.
  - Default now: circle changes ride on the next video commit (fallback bare commit after 20 ms, or at once when no
    video for 40 ms); `ANNEX_CIRCLE_COMMIT=bare` (debug) commits at once. The data don't clearly favour either. (Superseded
    2026-12-12 ~12:00: circles only for taps, bare commits the default; "Circles for taps only" above.)
- **annex side** (`crates/annex/src/display.rs`): wl_seat + wl_touch through sctk (seat works without the
  xkbcommon feature; no keyboard needed), collect a `wl_touch.frame` into `Vec<Contact>` normalised to the
  1366x768 surface, send `Message::Touch { t_us, contacts }` on the control channel from `net/` (as
  annex-view does, `crates/annex-view/src/main.rs` ~383/434); handle `wl_touch.cancel` as `Phase::Cancel`.
- **Circles**: ARGB SHM subsurfaces (one small buffer per contact, drawn once and reused, 250 ms fade by
  alpha), placed above the video; rtshell composites them on the primary over the underlay. Small buffers, so
  no conflict with "no CPU pixel copies" (that rule is about video frames). Commit circle changes with the
  next mailbox commit or on their own (synced/desync subsurface: decide by measuring); check the rtshell log
  still says `video elements=1 on_plane=1` while touching.
- **Measure** (PLAN 7.3 gates): touch -> injection p50 < 10 ms (annexd logs `t_us` mapped through the Pong clock
  offset against its injection time; `input.rs` ~322), circle in the next vblank (presentation feedback), video
  unaffected while touching (skips/repeats and capture->shown as in step 2, run with `scratch/m3/display/run.sh`
  plus a scripted touch; rtshell's input scripts as in `ui.sh`), annex/rtshell CPU while dragging.
- Not fixed from step 2, lower priority: stale first frame (up to ~2 s) on return from Home; rtshell stalls
  1-3 s about every 10 min in every presentation mode (a surface-rt issue, unexplained).

1. ~~Finish M1 at the desk~~ done 2026-12-11 (numbers under "M1").
2. ~~M2~~ done 2026-12-11 (under "M2"), committed (`1d393ef`). Needs the system-config changes
   applied by the user before a device on the LAN can connect (nftables TCP 47801; OpenSnitch is inactive on the
   PC today, so its rule only matters if it is turned on).
3. ~~Loss: NACK + retransmit~~ done 2026-12-11 (under "NACK", design in PLAN 4.2); committed as `a98676e`.
   Real Wi-Fi bursts get measured with the Surface in M3.
4. M3 (Surface app; decoder option (b) decided): **plan agreed in outline 2026-12-11, steps 0-4 in PLAN 7**.
   Step 0 done 2026-12-11 (decrypt 4.8 % of a core at 13.6 Mbit/s; under "M3"). **Step 1 done 2026-12-11 night**
   ("M3 step 1 gates"). **Step 2 (display) done 2026-12-12** ("M3 step 2: display"): video on plane 76, the
   **callback mailbox is the default** (user's decision after it beat the agreed adaptive scheduler on the
   device); gates: motion 0.02 events/10 s at p50 52.9 ms, clip (see there), Control Center fine, Home and back
   fine except a stale first frame on return. Next: step 3 (touch + circles, edge mask in rtshell).
   **Committed**: M3 steps 0-2 (`crates/annex`, `justfile`, `Cargo.toml`/`Cargo.lock`, `CLAUDE.md`, the docs) in
   "M3 steps 0-2: Surface app decodes on tegra_vde and shows the stream under rtshell" (2026-12-12). Not pushed.
   Step 1 plan (PLAN 7): `net/` modelled on annex-view (`main.rs` discovery/pairing/control,
   `receive.rs` replay -> decrypt -> Reassembler -> NACK), pairing code in the log; `decode/` ported from
   `scratch/m0/vdec` (`h264.rs`, `sys.rs`, decode loop in `main.rs`; GEM dmabufs on both queues, 2 MiB
   bitstream, YM12 1376x768 capture), `--verify` md5 vs FFmpeg; stats per 5 s (fps, lost/skipped, keyframe
   requests, NACK missing/retried/abandoned, capture->decoded p50/p99 via the Pong clock offset, CPU per
   thread from `/proc/self/task/*/stat`, RSS); then `just daemon-clip`, `scratch/m1/motion.sh`, and a
   10-minute Wi-Fi run logging every burst (size, duration, NACK -> retransmit per retry, repaired or not,
   `ss -ti` retransmits on the control socket) to decide UDP NACK plan B. Needs SSH to the Surface from the
   session: it needs the user's SSH agent (`SSH_AUTH_SOCK`); check `ssh alarm@192.168.1.77 true` first.
   The Surface's key store will be `~/.local/state/annex/` there (secret, like the PC's). Rotation (set explicitly at start)
   with the rotation work, not M3.

Decided 2026-12-11 (user: "do what you recommend"): loss = NACK + retransmit; PC RSS budget < 300 MB while
streaming; decoder (b) own Rust. Decided 2026-12-11: PLAN 4.5.2 edge gestures = (a) bottom edge only (rtshell edge mask for app_id `annex`, to be
coded in a surface-rt session before M3 step 3). system-config nftables (TCP 47801) applied by the user 2026-12-11.
Still open (the user's call):
- Public GitHub repo (`Moudoux/annex`, MIT) or private, and CI: not decided. No remote, no CI yet. If public,
  set `git config user.email` to the noreply address before the first commit.

Other open items:
- Rotation (PLAN 4.5.4/4.6): untested on the Surface (buffer transform = output transform must keep the video
  on plane 76; rtshell log `video elements=N on_plane=M`). Postponed by the user 2026-12-10 and again 2026-12-12 (after M3: "I'll tell you
  when I want to add it"); needed for portrait.
  annexd does not yet set the output's rotation explicitly at start (CLAUDE.md gotcha); do it with rotation.
- rtshell with annex support is not packaged: it runs from `~/rtshell/rtshell-annex` behind a one-shot
  wrapper `~/rtshell/rtshell`. Packaging is a surface-rt task (user installs).
- M0.1 Wi-Fi leftovers (10-minute run, power save, 2.4 vs 5 GHz): tune the loss strategy, not blocking. Stalls
  fixed 2026-12-11 (AP on channel 52, 80 MHz; see M3).

## State

- Plan in `docs/PLAN.md` (source of truth); 2026-12-11 added the concrete wire format, keyframe policy, pacing,
  M1 loopback rule, encoder settings as built, two open questions (PLAN 4.1, 4.2, 4.3, 6, 8).
- Code committed on `master` (from the first commit; no remote, author is the global git identity: if the repo goes public, reset the author to the noreply address before pushing): Cargo workspace (edition 2024, toolchain 1.96.1), `just check`
  green (fmt, clippy -D warnings, 33 tests). `crates/annex-proto` (no I/O, also checks for armv7),
  `crates/annexd`, `crates/annex-view`. Dependencies as PLAN 6 (2026-12-11 added `tracing-subscriber` and
  `smithay-client-toolkit` for annex-view, as the user allowed "do what you think is good").
- `scratch/m1/` (gitignored): `motion.sh` (viewer + ffplay pattern moved onto `Virtual-annex` by a KWin
  script), `gst-check.sh` (KWin's stream without annexd, through `pipewiresrc`), logs, dumped `.h264`.
- `scratch/m0/`: spikes as before; `clip.bgr0` (755 MB) is now `just daemon-clip`'s source, keep it.
- system-config (uncommitted there, the user applies with taskpod): `arch/files/etc/nftables.conf` `lan` chain
  accepts TCP 47801 (annexd control) from the LAN; `arch/files/etc/opensnitchd/rules/allow-annex.json` allows
  annexd (`/usr/bin` and dev builds) and annex-view (dev builds) to 127.0.0.1, 192.168.1.x and
  255.255.255.255; `arch/security.task` comment updated. `nft -c` needs root: the user checks it.

## M3 (2026-12-11, night)

**Step 0 done**: `crates/annex` (deps: annex-proto, nix), `just surface` (cross-build with
`~/Desktop/surface-rt/build/shell/armv7-cc`, plain env vars: cargo no longer runs in muzzle, so the
`scratch/m0/vdec/xbuild` copy is not needed; copies to `~/annex/annex`), `just surface-run ARGS`.

`annex --bench-crypto` (10,000 sealed 1252-byte datagrams opened with `Link::open_datagram`, thread CPU
time; `-C target-cpu=cortex-a9`, portable RustCrypto ChaCha20-Poly1305, no NEON), run by the user:

| | Surface (A9) | PC (x86, AVX2) |
|---|---|---|
| open | **33.9 us/datagram** (p99 per 64-batch 34.7), 37.0 MB/s | 2.2 us, 570 MB/s |
| seal | 37.3 us/datagram | 2.7 us |
| Noise XX handshake (both sides) | 10.1 ms | 0.34 ms |
| % of one core at 13.6 Mbit/s (1417 datagrams/s) | **4.8 %** | 0.3 % |
| % of one core at 20 Mbit/s (cap) | **7.1 %** | 0.5 % |

Gate (< ~5 % at 13.6 Mbit/s): passed, with no margin. With decode (~5 %, M0.3) about 10-12 % of a core
against the 25 % budget. Decryption runs on the receive thread, on another core than decode. If it ever
matters: a hand-written NEON ChaCha20 (4 blocks at once) would be the lever; not needed now.
SSH note: this session had no SSH agent (`SSH_AUTH_SOCK` unset), so it couldn't log in to the Surface;
the user ran the bench.

**Step 1 built and run on the Surface** (2026-12-11, ~20:00, `just daemon-clip`, logs `scratch/m3/`). `crates/annex`:
`net/` (`mod.rs` discovery/handshake/pairing/`ClockSync` = offset from the min-RTT of the last 16 pongs; `receive.rs`
UDP -> decrypt -> replay -> Reassembler -> NACK, pings, keyframe requests, longest datagram gap per window;
`bursts.rs` loss-burst log), `decode/` (`h264.rs`, `sys.rs`, `mod.rs` = `Decoder` on GEM dmabufs, set up from the
first keyframe's SPS; `worker.rs` decode thread, queue 32 frames), `stats.rs` (CPU per thread, system busy + irq,
RSS, control socket `TCP_INFO` = what `ss -ti` shows), `verify.rs`. Usage `annex [--seconds N] [--verify DIR]`.
Crate deps added (all PLAN 6 / workspace): annex-keys, getrandom, tracing, tracing-subscriber, nix ioctl +
hostname. `just check` green (annex 10 tests). SSH: key `~/.ssh/annex_surface` (user-made, `from=` LAN,
no forwarding) + `~/.ssh/config` Host 192.168.1.77, so plain `ssh`/`just surface` work. Surface paired (code 5325).

- **Bit-exact**: `--verify` 323 frames (with 7+ keyframe restarts) md5 = FFmpeg framemd5 on the Surface.
  `--verify` itself costs ~70 % of a core (uncached readback + md5): 16 fps then; don't measure with it.
- **Cost (gate < 15 %)**: receive 6.7-8.8 % + decode 2.8-5.0 % + rest < 0.5 = **10.3-13.3 % of one core**;
  system busy 15-30 % (all CPUs incl. idle baseline ~11 %, irq+softirq 0.2-2 %). **RSS 3.1-3.4 MB** (gate < 30).
  hw decode (queue -> DQBUF) p50 7.5-7.7 ms, p99 9.6-16 ms. Handshake 18-23 ms over Wi-Fi.
- **Frame rate: blocked by Wi-Fi stalls**, not by annex. Windows without a stall: 60.0 fps, capture->decoded p50
  12.1-12.8 ms (capture->ready p50 3.8-4.8 ms). Windows with one: 51-59 fps, frames lost, keyframe requests,
  capture->decoded p99 80-650 ms. Longest gap between datagrams 85-808 ms, 4-25 gaps > 50 ms per 5 s.
- **Cause found: the Wi-Fi link freezes both ways for 100-900 ms every ~0.5-4 s, also with no stream.**
  `ping -i 0.01` PC -> Surface idle: avg 22.7 ms, max 636, 123/1479 > 50 ms; during a stream: avg 57, max 916.
  Pings from the Surface to the PC stall at the same moments (59.5/59.6 s, 64.86/64.87 s). Replies then come in
  one burst (late originals: "late 90 replayed 104" in a window). Not periodic (no 30 s scan pattern).
- Power save was **on** again (reassociation at uptime 2547 s); user turned it off (`iw ... power_save off`),
  which reduced but didn't remove the stalls (still 85-636 ms). NM connection Annex: powersave "disable" now set? (user
  was given `nmcli connection modify Annex 802-11-wireless.powersave 2`; `nmcli -g` showed `disable`).
- NACK path when the link works: request -> retransmit 0.3-6.5 ms (try 1), try 2 0.3-4.6 ms; control TCP retransmits
  0-2 per run. So NACK over TCP is fine; **UDP NACK plan B wouldn't help**: failures are the stalls (> 60 ms give-up).
- Startup: counters 1..=5/7 missing at every session start (~30-50 ms after counter 0), repaired at once. Not explained.
- dmesg: mwifiex `CMD_RESP: cmd 0x10c / 0x23f error, result=0x2` (17x around reassociation); tegra_vde's known
  one-time DEBUG_LOCKS warning. Bluetooth (hci_uart/btbcm) active, rfkill unblocked. SDIO runtime PM `auto`, active.
- Fixed on the way: burst log counted tail retransmits as new datagrams (test added).

- **Stall located: the access point / channel** (2026-12-11 ~20:25, `scratch/m3/ping-*.log`). Pinging (10 ms) the
  Surface and the user's phone (192.168.1.216, also on "Annex") at once: both stall at the same moments
  (59.04/59.05, 61.88, 65.55, 65.78 s), up to 230-260 ms. The wired gateway 192.168.1.1 pinged alongside: max 9.7
  ms, no stall. Surface with Bluetooth off (UI; rfkill still unblocked): same stalls (max 261 ms). mwifiex `info`
  (user): fw 14.62.17.p215, rx dropped 48 of 108,848, tx errors 0: the Surface's driver isn't the cause.
  Suspects on the U7 Lite: off-channel scanning (Wireless Meshing, RF/spectrum scan, nightly channel
  optimisation), channel 48 busy/interference. Each change is checked with the same two-device ping.

- **Stalls fixed: channel 48 was busy; the AP now runs 5 GHz on channel 52 (DFS), 80 MHz** (2026-12-11 evening,
  logs and scripts `scratch/m3/wifi/`: `run.sh NAME SECS` pings Surface + phone every 10 ms, `stalls.sh` counts
  replies > 50 ms). One UniFi change at a time, 15 s runs, Surface / phone (max ms, stalls > 50, > 100):

  | U7 Lite setting | Surface | phone |
  |---|---|---|
  | baseline: ch 48 (Auto), 80 MHz, Wireless Meshing on | 455, 21, 7 | (asleep) |
  | Wireless Meshing off | 372/207, 9/9, 6/4 | 524/197, 9/9, 5/4 |
  | + 5 GHz width 40 MHz (ch 48) | 166/195, 4/5, 3/1; then 76, 6, 0 | 164/194, 3/6, 2/2; then 74, 7, 0 |
  | + DFS allowed, **ch 132 fixed, 40 MHz** | **26/11, 0/0, 0/0** | 40/10, 0/0, 0/0 |

  60 s on 132: Surface 6001/6001, avg 2.9, p50 2.45, p99 7.25, max 11.9 ms; phone max 32 ms; no stall.
  Every stall on 48 started on both clients within 10-20 ms; the U7 Lite's own wired IP (192.168.1.227) pinged
  alongside stayed at max 2.8 ms: the radio side, not the AP's CPU or uplink. UniFi's scan explains it: a
  neighbour at -66 dBm on 80 MHz covering 36-48 (~15 dB above the rest), more at -88..-90 dBm, and a Wi-Fi
  Direct device (hidden, 20 MHz) on 48. UniFi averages looked fine (interference 2.7 %, airtime 6 %): bursts of
  100-500 ms don't show in averages, and Channel AI (nightly 03:00) could only pick among 36-48 with DFS off.
  Not separated: fixed channel vs Auto (fixing 48 by hand wasn't tried); the stall rate also varies with the
  neighbours' load (12-10: one burst per ~30 s, 12-11: every 0.5-4 s).
- **Stream on 132/40** (`just daemon-clip` + `annex --seconds 21`, `scratch/m3/wifi/clip-ch132.log`): 4 windows
  of 5 s: **60.0-60.1 fps, frames lost 0, keyframe requests 0, longest datagram gap 12.5-14.7 ms, gaps > 50 ms 0**;
  capture->decoded p50 11.5-11.7 ms, p99 26-29 ms (99.9 in the first window: the startup burst); CPU 10.8-13.1 %
  of a core, RSS 3.1 MB; control TCP retransmits 0. Startup counters 1..=6 missing again, repaired in 3 ms.
- **80 MHz tried: ch 52 (52-64, one neighbour at -89 dBm)**: pings 2x15 s max 36/32 ms, 60 s p50 2.42 p99 12.4
  max 37.7 ms, no stall > 50, but short 25-38 ms pauses on both clients at once a few times per 15 s. Stream
  (`clip-ch52.log`): 59.9-60.2 fps, frames lost 0, keyframe requests 0, but longest datagram gap 66.7 ms in the
  first window (then 33.6, 13.9, 12.6): fails the < 50 ms gap gate that 132/40 passes (12.5-14.7 ms).
  **10-minute stream on 52/80** (`scratch/m3/wifi/clip-ch52-10min.log`, 120 windows): 59.7-60.3 fps, frames lost
  0, skipped 0, keyframe requests 0, NACKs 1 (the startup counters 1..=6, repaired in 2.6 ms), no other loss,
  control TCP retransmits 0. Pauses, not loss: longest datagram gap per window p50 36.7 ms, p90 43.5 ms (132/40:
  12.5-14.7); gaps > 50 ms: 4 in 2 windows (first window, max 77.4 ms; one at ~5 min, 76.6 ms). capture->decoded
  p50 11.0-11.7 ms; per-window max p50 39.8, p90 50.2, worst 111 (startup), 84.7, 71.9 ms; per-window p99 median
  29.2 ms. CPU 10.1-12.6 % of a core, RSS 3.0-3.1 MB. So 52/80 meets "< 1 dropped frame per 10 s" with ~1 visible
  hitch (~80 ms) per 10 min, and frames arrive ~25 ms later than on 132/40 at worst in a typical window
  (the display's jitter allowance must cover ~40 ms there vs ~30 ms). 132/40 has no 10-minute run yet.
  Not used: 124 at 80 MHz (116-128: weather-radar band, 10 min CAC, a -86 dBm neighbour on 116).
- **U7 Lite settings chosen by the user (2026-12-11): Wireless Meshing off, DFS on, 5 GHz ch 52 fixed, 80 MHz**:
  full speed for the user's other devices, at ~1 hitch per 10 min for annex (above). Fallback if annex needs it:
  ch 132 fixed, 40 MHz (cleanest measured; 80 MHz isn't possible on 132 in the EU: needs 144). The Surface is
  802.11n: 40 MHz max either way. 2.4 GHz unchanged (ch 1, 40 % interference). Risk: a radar detection moves the
  AP off its DFS channel for 30 min (60 s CAC on 52 and 132; 120-128 need 10 min).

### M3 step 1 gates (2026-12-11 night, 52/80, real KWin capture)

`scratch/m3/motion.sh SECONDS [NAME]` (new): `ssh` runs `annex/annex --seconds N` on the Surface (`ANNEX_BIN`
overrides), waits for `Virtual-annex`, plays ffplay `testsrc2` 1366x768@60 fullscreen on it through the KWin script;
annexd from `target/release/annexd` in the background. Logs `scratch/m3/motion-*.log` (Surface), `annexd-motion.log`.
testsrc2 is the hard case: full-screen motion, **13.6-14.1 Mbit/s, ~1530 datagrams/s** (the clip: 6 Mbit/s, ~720/s).
Two 2-minute runs (`motion-2min`, `motion-final`, 24 windows of 5 s each) + a 20 s smoke run:

| gate (PLAN 7 step 1) | result | |
|---|---|---|
| 60.0 fps | 59.6-60.2 per window (first window ~44: ffplay starts 1.5 s in) | pass |
| < ~15 % of a core (receive + decrypt + decode) | **testsrc2: 15.2-16.7 % (p50 16.0-16.1)**: receive 11.8-12.8, decode 3.2-4.4; clip: 10.1-13.3 % | **marginal fail on full motion**, pass on desktop-like content |
| no keyframe requests outside outages | 0, except 1 during a 466 ms Wi-Fi outage (17 frames lost, `motion-final` at 110 s) | pass |
| RSS < 30 MB | 3.0-3.1 MB | pass |

Also: capture->decoded p50 12.97-14.25 ms (clip: 11.0-11.7), per-window p99 median 30.2 ms, per-window max median 39 ms;
hw decode p50 7.7-8.2 ms; longest datagram gap per window p50 32.6-35.8 ms, p90 38.5-72 ms; gaps > 50 ms 3 and 10
per 2 min; loss bursts: 1 (4 datagrams) and 4 (27), all repaired by NACK; control TCP retransmits 0-1; handshake
6.9-16 ms. PC: encode p50 1.31-1.37 ms, capture->sent p50 2.8-3.1 ms, 0 send errors.

**Why receive costs ~12 %**: per datagram ~55 us, of which decrypt 34 us; plus ~3.8 % fixed (fit of clip vs
testsrc2). The Surface's clocksource is `timer_us` (no arch timer -> **no vDSO: `clock_gettime` is a syscall, ~1.6
us**, measured); the loop reads the clock ~7 times and calls `setsockopt(SO_RCVTIMEO)` once per datagram (~2-3 % of
a core at 1530/s). Levers, not done: one clock read per iteration, no per-datagram setsockopt, `recvmmsg`.
- **Tried and reverted**: non-blocking socket + `poll()` + one clock read. A/B (60 s each, alternating): old loop 0
  datagrams missing twice; new loop 2055 and 2298 "missing" (105 bursts/min of ~23 consecutive datagrams, ~30 ms)
  with replayed 3531 = **the originals arrived ~30 ms late, after the NACK**: not loss. Cause: `CONFIG_HZ=100`, so
  the old `SO_RCVTIMEO` waits are rounded up to 10 ms jiffies and the tail rule (`TAIL_US` 2 ms) / NACK deadlines
  fire 10-20 ms late; the precise `poll()` exposes that **on 52/80 a whole frame can pause ~30 ms mid-stream**.
  The working behaviour leans on that accident (PLAN 8). Any receive-loop optimisation must first make the NACK
  timing explicit (e.g. a tail/gap grace of ~1 frame on Wi-Fi), then A/B again.
- Kept: `EINTR` from `recv` is ignored (the old loop died with "Interrupted system call" on resume from suspend).
- **The Surface suspends during headless runs**: rtshell `[idle.battery]` dims at 270 s, blanks at 300 s, then
  sleeps; annex has no idle inhibit until step 2. Tap the Surface during long headless runs.
- Not checked here: the 10-minute run with motion (the clip's 10 minutes is above).

### M3 step 2: display (2026-12-11, late night; 52/80; logs, traces and scripts in `scratch/m3/display/`)

Built (`crates/annex`, uncommitted): `display.rs` (sctk 0.21 without xkbcommon, calloop main thread: xdg-toplevel
fullscreen, app_id `annex`, linux-dmabuf v4 default-feedback check for YU12 LINEAR in a scanout tranche, one
`wl_buffer` per capture buffer, idle inhibitor, `wp_presentation` feedback per commit, `--trace FILE` CSV per frame),
`pacing.rs` (playout scheduler, pure logic, 8 tests, `simulate`), `replay.rs` (`annex --replay TRACE [...]`, runs
on the PC), decoder: 11 capture buffers (3 refs + 8), a held mask (`Shared::held`) so a buffer the display holds is
never decoded into, back only on `wl_buffer.release`; report on its own `stats` thread; rtshell CPU in the report.
`--headless` = step 1, `--mailbox` (debug) = newest frame on each frame callback (the baseline). Debug env:
`ANNEX_PLAYOUT_MS` (fixed D), `ANNEX_MARGIN_MS`. Run: `scratch/m3/display/run.sh clip|motion SECS NAME [args]`
(annexd must run: `just daemon-clip` / `just daemon`; fetches the trace and rtshell's log lines), analysis
`scratch/m3/display/analyze.py TRACE [WINDOW_S]`. Over SSH the app needs `XDG_RUNTIME_DIR=/run/user/1000
WAYLAND_DISPLAY=wayland-1`.

- Works first time apart from one thing: rtshell sends the "activated" configure after the first buffer and only
  shows the window after a commit that follows its ack (annex now commits after every configure).
- **`video elements=1 on_plane=1`** in rtshell's log in every run; wl_buffer 1366x768 with pitch 1376/688/688
  (rtshell's import check accepts stride > width), so no viewport was needed. Buffer waits 0 in steady runs.
- **How rtshell latches commits** (measured with presentation feedback; rtshell `backend/udev.rs` render/vblank):
  a commit while rtshell has no flip pending renders at once and shows at the next vblank; a commit while a flip is
  pending waits for that vblank's render and shows one later. The frame callback comes right after a render, so
  "commit on callback" always lands on a pending flip: **commit->shown 31.9 ms (two vblanks)**. Committing 4 ms
  before a vblank: commit->shown 3.9 ms, but rtshell misses the flip for 4 % of commits at 4 ms lead, ~1 % at
  6 ms, ~0.5 % at 8 ms (timer lead measured 3.85-3.89 ms, so not annex's timer; rtshell renders only annex then,
  0.9 ms avg, 3.5 ms max) and then every later commit lands on a pending flip (self-sustaining "slipped" mode);
  resyncing (skip one vblank) costs a skip + repeat each time: 2-3 per 5 s, fails the gate. **Committing 1 ms
  after the previous vblank (margin 15.7 ms) never slipped** (0 in 2+10 min): commit->shown 15.62 ms flat. That is
  the same deadline as the mailbox's (the render at the previous vblank). An rtshell change could buy ~12 ms
  (render late in the interval, or find what delays the flip by > 4-8 ms): not done, surface-rt's call.
- **Clock drift is ~10x smaller than PLAN assumed**: in the Surface's own clock the panel runs 59.9971-59.9997 Hz and
  the source arrives at 59.9975-60.0003 Hz (traces; the Surface's clock is off by about as much as the panel), so
  one slot of drift per 30-60 min, not per ~100-250 s.
- rtshell's 2 s "frame stats" lines had 3-5 s holes in 2 runs (one pacer, one mailbox): in the pacer run rtshell
  presented nothing for 2.8 s (9 commits discarded, all buffers held, decoder waited 880 ms, keyframe request).
  Nothing in dmesg. Not explained; rare (2 in ~25 min of runs).

**Baseline: mailbox (newest frame on the frame callback), 10 min each** (events = skips + repeats; per 10 s window,
first window (start) and last (partial) excluded):

| | clip (`base-clip-10min`) | motion, real KWin (`base-motion-10min`) |
|---|---|---|
| events per 10 s | **0.12** (3 skips, 4 repeats; 52/58 windows 0, max 2) | **0.02** (1 repeat; max 1) |
| capture->shown p50 / p99 / max | 43.6 / 57.0 / 60.2 ms | 52.9 / 55.8 / 56.2 ms (per window 33-55: phase) |
| capture->decoded p50 / p99 / max | 12.1 / 21.5 / 44.9 | 14.9 / 28.0 / 43.4 |
| commit->shown p50 / p99 | 30.7 / 32.2 | 31.8 / 32.2 |
| annex CPU (% of a core, median of 5 s windows) | 13.0 (12.4-16.7) | 19.6 (16.6-21.0) |
| rtshell CPU | 11.0 (10.2-11.8) | 11.6 (7.4-12.6) |
| frames lost / keyframe requests | 0 / 0 | 0 / 0 |
| RSS | 3.7 MB | 3.7 MB |

**The plan's prediction was wrong: the mailbox passes the gate.** rtshell's two-vblank pipeline plus the one-deep
mailbox is an elastic FIFO: when two frames arrive in one interval the first is committed at once and the second
waits for the callback, so both are shown (one vblank later), no skip; latency rises one vblank and only comes down
in a source gap or with a skip. The cost is latency: commit->shown 31.9 ms.

**Scheduler (`pacing.rs`), tuned offline** (`annex --replay` on the two baseline traces; the replay assumes each
commit shows at the vblank aimed at, i.e. no slips/stalls): commit at `margin` 15.7 ms before the vblank; deadline
`capture_pc + base + D` mapped to the first vblank after it, sticky phase (hysteresis 0.4 vblank); a frame is late
only if it arrives later than 8 ms (`late_lead`) before its vblank. D only works in whole vblanks in steady state
(slots are sticky), so the choice is 0 or 1-2 vblanks. On these traces:

| policy | clip events / p50 | motion events / p50 |
|---|---|---|
| fixed D 0 | 2.00 / 42.2 ms | 15.4 / 40.8 |
| fixed D 16.7 ms | 0.36 / 42.5 | 0.19 / 53.4 |
| adaptive, attack on 2nd late in 10 s, hindsight decay 60 s | 0.24 / 43.5 | 0.26 / 50.5 |
| **adaptive, attack on 1st late** (default now) | 0.14 / 56.7 | 0.16 / 54.7 |
| attack on 1st, never decay | 0.05 / 57.2 | 0.10 / 70.1 |

**Device run, scheduler (attack on 1st late, hindsight decay, margin 15.7 ms), motion 10 min** (`pacer-motion-10min`):
**0.14 events per 10 s** (3 skips, 5 repeats; 52/58 windows 0, max 2), **capture->shown p50 58.3, p99 77.3 ms**;
commit->shown 15.6 flat, slipped 3 / 1 resync in 10 min, buffer waits 0, keyframe requests 0, no rtshell hole; D
0 ms in 44 windows, 16.7 in 57, 33.3 in 18 (a 64 ms late frame at 370 s held D at 33 for ~90 s); annex 19.8 % CPU
(16.1-22.0), rtshell 11.2 % (6.8-12.2). The clip was not run with the scheduler.

**So on the device the scheduler lost to the mailbox on motion: more events (0.14 vs 0.02) and higher latency
(58.3 vs 52.9 ms p50).** Both pass the gate. Why: both have the same deadline (the render at the previous vblank),
but the scheduler drops on a late frame or adds whole vblanks of D for the jitter's tail, where the FIFO just
shows every frame a vblank later.

**Decided by the user (2026-12-12, ~00:05): the mailbox is the default.** First tried as a timer-driven FIFO
(`fifo.rs`: queue of 2, oldest first, one commit per vblank 1 ms after the previous vblank, trim an unneeded
backlog after 60 s, resync after 3 slips with back-off): 10 min motion (`fifo-motion-10min-b`) **0.14 events/10 s,
p50 56.1 p99 61.7 ms**, 0 slips; an earlier version with a 60 s slip rule got stuck a vblank late for 120 s after a
single extra rtshell render (`empty=1` in its frame stats). **Under Control Center it failed** (`fifo-ui`): every
commit slips while the panel animates (expected), but afterwards the resyncs kept failing and latency stayed at
~75 ms; commits came 17.2-17.6 ms before their vblank instead of 15.7 (the vblank grid, anchored on each
presentation timestamp, is off by ~1.6 ms around rtshell's animations; not explained). The timer approach has to
guess rtshell's state; the callback mailbox follows its render cadence. **So the default is the callback mailbox
as measured in the baselines**; `--fifo` and `--scheduler` stay as debug options (`annex --replay` simulates either).
Also from the FIFO work, kept for both timer modes: no commit while 3 commits are unanswered (rtshell stalls
1-3 s now and then, in every mode: with timer commits it held all buffers, the decoder waited 0.9-1.5 s and asked for
a keyframe; the callback mailbox doesn't commit without callbacks anyway).

**UI test with the mailbox** (`scratch/m3/display/ui.sh NAME`: 60 s motion; 15 s in, `ui.script` through rtshell's
input scripts (`$XDG_RUNTIME_DIR/rtshell-script` + SIGUSR2): Control Center x3 (right-edge swipe, 1.5 s, tap outside),
Home and back x3 (`home`); `mailbox-ui`):
- Control Center over the video: **0 skips, 1-2 repeats** in the 10 s around three open/close cycles; the video stays
  on plane 76 (`on_plane=1` throughout; rtshell composites the panel on the primary).
- Home and back: the video leaves the screen (`elements=0`) and is back on plane 76 each time (`on_plane=1` ~20 ms
  after "switch done to=app"). While hidden, rtshell sends a frame callback once a second, so frames are replaced in
  the mailbox (counted as skips, and the counter sees the gap as repeats: those windows' numbers aren't hitches).
  **On return the first frame shown can be up to ~2 s old** (capture->shown max 2046 ms: the frame committed at the
  last once-a-second callback while hidden), for about two vblanks, then the newest. Not fixed yet (step 4 or
  later; a fix: drop the stale frame when the window becomes visible again, e.g. on the first callback after a
  long gap, or commit the newest at once on `wl_surface.enter`).
- The Overview isn't covered: closing it goes to Home; back to the app needs a tap on its tile (coordinates).

**Final build, mailbox default, clip 10 min** (`mailbox-clip-10min`): 1.05 events/10 s on average, but 58 of the 61
are one rtshell stall (its stats log jumps 23:09:06.8 -> 09.8; ~1 s without callbacks, every new frame replaced the
waiting one; no buffer waits, no frames lost, no keyframe request); the other 57 windows: 3 events (~0.05/10 s).
capture->shown p50 45.4, p99 49.5 ms; annex 12.8 % (12.0-15.5), rtshell 10.2 % (8.0-11.8) of a core; RSS 3.7 MB;
`on_plane=1`. Motion with the mailbox is the baseline above (same code path). **The rtshell stalls (1-3 s, ~1 per
10 min, in every mode) are now the largest source of skips**: a surface-rt question.

Lessons: a blind decay after 30 s calm oscillated (D 8x up, 8x down in 10 min); decay is now by hindsight (over the
last 60 s no frame would have been late with a vblank less). The replay can't reproduce the measured mailbox
(simulating it with "newest wins" gives thousands of skips; the real one is a FIFO), so device runs decide.

### M3 step 2 proposal (2026-12-11 night; **agreed by the user**: adaptive delay, stay on 52/80, ~55-60 ms median accepted for now; no code yet)

rtshell already has what step 2 needs (source, `~/Desktop/surface-rt/shell`): linux-dmabuf v4 with YU12 LINEAR in
a scanout tranche of every feedback (`udev.rs` 309/592), `wp_presentation` with hardware vblank timestamps
(Vsync|HwClock|HwCompletion), `zwp_idle_inhibit_manager_v1`, viewporter. Frame callbacks are sent after each
rtshell render (or its estimated-vblank timer). So no rtshell change is expected for step 2.

**Why plain mailbox fails on 52/80**: with "commit the newest frame on each callback", every frame that arrives
more than one vblank after its usual time shows as a repeat followed by a skip. Each 5 s window has a ~37 ms pause
(above), so that's >= 2 events per 10 s against the gate of < 1.

**Proposal: adaptive playout delay** (a jitter buffer of a few decoded frames, on the vblank grid):
- Each frame gets a target time = capture time (PC) + `base` + `D`. `base` = sliding-window minimum (~10 s) of
  (ready on the Surface - capture on the PC): the minimum one-way time incl. clock offset. It doesn't depend on
  RTT symmetry and tracks PC/Surface clock drift. `D` = playout delay.
- The vblank grid comes from `wp_presentation` feedback (last vblank time + refresh 16.668 ms). Each frame maps to a
  vblank slot; its phase is kept mid-interval (hysteresis), so small jitter never flips a frame between slots.
  On each frame callback: commit the newest frame whose slot is the next vblank. Two frames due in one slot ->
  skip the older (counted); none, while the capture times show one was due -> repeat (counted). Idle desktop
  (KWin sends nothing) is never counted.
- `D` adapts: **fast attack** (a late frame raises D by its lateness, rounded to vblanks: one repeat, no skip),
  **slow decay** (after ~30 s without late frames, lower D by one vblank). Changes of D, and the drift re-phase
  (panel 59.996 vs 60.000 Hz: one slot shift per ~100 s), are done **during an idle gap** when KWin sends nothing.
  That way they're invisible and not counted; under continuous motion they cost one counted skip/repeat.
- Outage rule: lateness above a cap (~100 ms) is an outage: no D increase; show the newest frame at once.
- Hidden (Home/Overview: no frame callbacks): decoding continues, frames go back to the decoder; on return, the
  newest frame (rtshell notes' rule).
- **Buffer lifecycle**: a capture buffer goes back to V4L2 only after `wl_buffer.release`. Count: decoder refs 3
  + 1 decoding + queue (D/T ~3) + 2 held by rtshell (on screen, pending) -> ~10-12 capture buffers (1.58 MB GEM
  each, not RSS).
- Expected on 52/80: D ~40-45 ms capture->shown (frame p99 ~30 ms, window max ~39 ms) vs ~28-30 ms on 132/40.
  **Conflict with the budget**: glass-to-glass < 50 ms median = capture->shown + KWin render->capture + panel
  scanout (avg ~8 ms). So 52/80 gives smoothness at ~55-60 ms median; 132/40 gives both. User's call (below).

Order (each step measured before the next):
1. `display.rs` (sctk/calloop main thread; deps already in PLAN 6): xdg-toplevel fullscreen, app_id `annex`,
   dmabuf v4 feedback check (YU12 LINEAR in a scanout tranche, else exit with a message), one wl_buffer per capture
   buffer (3 planes, pitch 1376/688/688, 1366x768 via viewport crop), release-before-requeue, idle inhibit,
   presentation feedback.
2. Plain mailbox first, with counters (shown fps, repeats/skips per 10 s, capture->shown p50/p99 from presentation
   feedback) and a **per-frame trace** (capture, ready, decoded, presented): `on_plane=1` in rtshell's log;
   baseline on 52/80.
3. `pacing.rs`: the playout scheduler as pure logic (events in, decisions out), unit-tested, **tuned offline on
   the real arrival traces from step 2**; `ANNEX_PLAYOUT_MS` (debug env) to fix D for experiments.
4. Gates: clip + motion, 10 min each on 52/80: skips/repeats per 10 s (< 1), capture->shown p50/p99, annex + rtshell
   CPU, `on_plane=1`, under Control Center animation and app switches (Home and back).

## NACK (2026-12-11, late evening)

Design: PLAN 4.2 "Loss strategy" (proposed to and approved by the user, incl. the early keep-alive). Code:
`annex-proto` `nack.rs` (viewer `Tracker`), `retransmit.rs` (PC `History`), `control.rs` `Nack` (type 9,
PROTOCOL_VERSION 3), `reassembly.rs` (4 slots, waits for requested datagrams, give-up, tail rule, keep-alive
verdict deferred while its gap is requested, `Frame::repaired`), `tests/loss_sim.rs` (event simulation: PC +
lossy link with 2 ms one-way delay + viewer, one minute at 60 fps). annexd `sender.rs`: one input channel
(`Input::Frame` from capture, `Input::Nack` via `Pipeline::nack` try_send from the session); NACKs are drained and
answered before each frame and between its datagrams; keep-alive 10 ms after a frame nothing follows. annex-view
sends `Nack` from `receive.rs`, RTT from Pong feeds the retry interval. `just check` green: 80 tests (annex-proto
68 + 6 simulation, annex-keys 5, annexd 1); annex-proto/annex-keys check for armv7.

**Simulation** (one minute, 3600 frames, OWD 2 ms): 0.5 % random: 3600 delivered, 0 keyframe requests, ~270
datagrams resent, worst repaired frame 17 ms capture->hand-out; 2 %: 3600 delivered, 0 requests, worst 19 ms;
bursts every 2 s of 10 / 20 / 40 ms: all delivered, 0 requests, worst 24 / 41 / 57 ms; 150 ms (~140
datagrams, < 256): all delivered late (157 ms), 0 requests; 400 ms (outage): falls back to keyframes (29
requests, 80 % delivered).

**Loopback** (`just daemon-clip`, `ANNEX_PC=127.0.0.1 ANNEX_DROP_PCT=x annex-view --headless`, 5 s windows; logs
`scratch/nack/`):

| ANNEX_DROP_PCT | runs x windows | fps | lost / skipped | keyframe req. | missing / retried / abandoned per 5 s | capture->decoded p50 / p99 (all) | repaired frames p50 / p99 / max |
|---|---|---|---|---|---|---|---|
| 0 (same build) | 1 x 4 | 60.0 | 0 / 0 | 0 | 0 | 3.32-3.41 / 4.1-4.5 ms | - |
| 0.5 | 3 x 4-6 | 60.0 every window | 0 / 0 | 0 | 14-26 / 0-1 / 0 | 3.22-3.52 / 4.1-7.2 ms | 3.2-3.6 / 3.5-7.3 / 3.7-15.5 ms |
| 2 | 1 x 4 | 60.0 | 0 / 0 | 0 | 78-81 / 1-2 / 0 | 3.31-3.41 / 6.4-8.0 ms | 3.4 / 6.8-8.2 / 8.4 ms |

M1 at 0.5 %: 12-31 fps, 17-20 frames lost per 5 s, 11-12 keyframe requests. annexd: answering a NACK p50 4 us,
p99 9-14 us; 0 requests for datagrams no longer kept. The repaired-frame cost is ~RTT for a mid-frame gap and
2 ms + RTT for a lost tail (loopback RTT 65-90 us). Baseline capture->decoded is ~0.4 ms above M1's clip runs
(3.3 vs 2.8-3.0 ms; decode p50 1.25 vs 0.9-1.1 ms): not from NACK (same with 0 % loss), not investigated.

Seen on the way: a viewer started right after the previous one exits gets `Bye(Busy)`: annexd notices the old
session's end ~100 ms after the viewer exits. Old behaviour, not changed.

Not done / next: real Wi-Fi bursts (M3, the Surface). TCP NACKs lost in a burst wait for TCP's tail-loss probe
(~10 ms+); a UDP NACK is plan B if that shows. History memory: <= 2 MiB (16 frames).

## M2 (2026-12-11, evening, user at the desk)

Design: PLAN 4.1/4.2 (commitment against code grinding, session order, AD-authenticated datagram header, replay
window). Code: `annex-proto` `noise.rs` (handshake state machines, code, control sealer/opener, datagram
seal/open), `replay.rs`; new crate `annex-keys` (std only, armv7 ok); annexd `session.rs` (reader task so
waits are cancel-safe), `notify.rs` (zbus), `input.rs` (ashpd + reis on its own thread: their futures aren't
Send); annex-view pairing, `Frames` (buffered reader keeping partial input across timeouts), mouse as touch,
`--drag`. `just check` green: 54 tests (annex-proto 48, annex-keys 5, annexd 1). PROTOCOL_VERSION 2.

- **Pairing**: first contact showed the same code on both sides (5941), KDE notification with Accept/Reject;
  Accept -> stored on both sides (`key`, `peers` 0600; the PC also `remote-desktop-token`), streaming 12 s after
  the notification appeared (the user's reaction). Next connections: silent ("paired viewer"). **Reject** (code
  6670): the viewer got `Bye(Rejected)` 6 s later; a retry with the same key is refused at once without a
  notification. **Timeout** (code 1703, the user clicked after 60 s): "pairing timed out", key ignored. Not
  confirmed: that the notification disappears by itself at the timeout (annexd calls CloseNotification).
- **Touch**: portal prompt allowed once (token stored), then "touch input ready in 2.4 s" (prompt included),
  KWin's "annexd eis absolute device" with the `Virtual-annex` region, resumed. Taps from the viewer window work.
  **Mouse drags in the viewer don't move windows on the PC**, while the viewer sends Down, 51 Motion, Up
  correctly (trace log): KWin doesn't start a touch move while the physical mouse button is held (on annex-view
  on DP-3). **Scripted drags** (`--drag`, no mouse) move a Konsole title bar exactly: (-150, +80) -> moved by
  (-149.9, +79.9); with no hold and 7 ms steps (like a fast finger) also exact. So touch is fine; the held-mouse
  case only limits annex-view as a test tool (the Surface sends real touch).
- **Encrypted stream** (`scratch/m1/motion.sh 20 --headless`, testsrc2, loopback): **60.0 fps** x3, 0 lost, 0
  unauthenticated/replayed; capture->decoded p50 4.66-4.85 ms, p99 5.35-5.65 ms (unencrypted 4.85-4.87 /
  5.44-5.58: no measurable cost); encrypt (all datagrams of a frame, ChaCha20-Poly1305) p50 64 us, p99 76-90 us
  at 13.6 Mbit/s; capture->sent p50 2.92 ms. Surface decrypt cost: measure in M3 (A9 without a NEON chacha
  backend; ~1.7 MB/s to decrypt).
- **LAN**: annexd listens on 0.0.0.0:47801 and broadcasts the beacon (real public key, no flags) to
  255.255.255.255 **and** 127.0.0.1: the PC's nftables input chain (policy drop, `iif lo` accepted) drops its
  own looped-back broadcast, which arrives on enp6s0, so a local annex-view saw nothing until the loopback copy.
  Local discovery and silent reconnect checked; a LAN device needs the system-config nftables rule applied.
- Gotchas found: ashpd 0.14's `remote_desktop` feature doesn't build without `screencast`; ashpd 0.14 uses
  zbus 6 (`zbus::Variant`, no `gen_blocking`).
- Logs: `scratch/m2/` (annexd*.log, view*.log).

## M1 (2026-12-11)

**Real desktop, user at the desk (2026-12-11 17:38, session unlocked).** `annexd` + windowed `annex-view`: user
confirmed the picture is correct and the **cursor is embedded**. Virtual output created in 11.6 ms. Dragging
windows by hand: 2-30 fps (KWin sends frames only on damage), 0 lost; capture->decoded p50 3.2-4.9 ms, p99
5.7-9.3 ms; capture->commit (window) p50 3.4-5.1 ms, p99 5.9-9.6 ms; rtt 60-90 us; largest P-frame 77 kB.
`scratch/m1/motion.sh 20 --headless` (ffplay `testsrc2` 60 fps fullscreen on `Virtual-annex`), 3 full 5 s windows:

| | p50 | p99 | max |
|---|---|---|---|
| encode | 1.48 ms | 1.91-1.94 ms | |
| pace + send | 1.39 ms | 1.66 ms | |
| capture -> last datagram sent | 2.93 ms | 3.47 ms | 3.8 ms |
| capture -> decoded | 4.85-4.87 ms | 5.44-5.58 ms | 5.86 ms |

**60.0 fps** (60.0 / 60.2 / 60.0), 0 lost/late/skipped, 13.7 Mbit/s (testsrc2 is busier than the clip), P-frames
<= 31 kB. capture->decoded is ~2 ms above the clip's 2.9 ms: KWin's capture time is taken earlier than the test
source's, and frames are bigger (send 1.4 vs 0.6 ms). Logs: `scratch/m1/annexd-desk.log`, `view-desk.log`,
`view.log`.

Everything on this PC over loopback (`annex-view` on the same machine; capture times are CLOCK_MONOTONIC, so
latency is measured directly).

**KWin source, idle locked session:** virtual output created in 6-59 ms; PipeWire negotiates BGRx 1366x768,
max 60/1. annexd 25 MB RSS idle; CPU ~0 while nothing changes.
- **A locked session paints nothing on the virtual output**: with the lock screen up (`org.freedesktop.ScreenSaver
  GetActive` = true), windows moved there (ffplay pattern, fullscreen or not, GL or SHM client) give no PipeWire
  frames, through annexd and through `gst-launch pipewiresrc` alike, although the client still gets frame
  callbacks at 60 Hz. The first ~40 frames after the output appears do come (lock screen / output setup). Not a
  bug in annexd or KWin's SHM path. (`pipewiresrc path=<node id>` no longer works in PipeWire 1.6: use
  `target-object=<object.serial>` from `pw-cli info <id>`; zkde's "serial" is not the PipeWire serial.)

**Test clip at 60 Hz** (`ANNEX_TEST_SOURCE=scratch/m0/clip.bgr0`, text scroll + moving window), 20 s, headless:

| | p50 | p99 | max |
|---|---|---|---|
| encode (copy + upload + NVENC) | 1.18-1.20 ms | 1.39-1.47 ms | |
| pace + send | 0.60 ms | 0.87-1.12 ms | |
| capture -> last datagram sent | 1.80 ms | 2.29-2.42 ms | 7.6 ms (first second) |
| capture -> decoded (FFmpeg sw, 1 thread) | 2.8-3.0 ms | 3.3-4.1 ms | 13 ms (first second) |

60.0 fps delivered, 0 lost/skipped/late; 6.0-6.2 Mbit/s; 1 keyframe (65.5 kB); largest P 68-70 kB; software
decode p50 0.9-1.1 ms. Bitstream checked (`trace_headers`): Main, level 42, CAVLC, one slice, 3 refs, coded
1376 with crop to 1366. Windowed `annex-view` while locked: decoding stays at 60 fps while the window gets no
frame callbacks (pacing rule holds: decode never waits for the window).

**Loss** (`ANNEX_DROP_PCT=0.5`, random datagrams dropped in the viewer): 12-31 fps shown; per 5 s 17-20 frames
lost, 129-220 skipped while waiting, 11-12 keyframe requests, 4-7 keyframes (73 kB max); annexd sent 13 keyframes
per 10 s (the 500 ms gate). Never an undecodable frame shown. Random loss is harsher than M0.1's Wi-Fi (bursts
every ~30 s, nothing in between), but each loss event costs a visible freeze: PLAN 8.

**Memory**: annexd RSS 200-275 MB while streaming (smaps: `/dev/nvidiactl` 78 MB, libcuda 19 MB, `/dev/zero`
25 MB, anon 35 MB, KWin's memfd 12 MB), 62 MB after the session, 25 MB before. PLAN 8.

## Checked on the PC (2026-12-10)

KDE 6.8.4; portal ScreenCast source types 7, RemoteDesktop device types 7, v2
(ConnectToEIS); libei 1.6.0; PipeWire 1.6.12; FFmpeg 9.1 (libavcodec 63.24.100) with
`h264_nvenc`, `transpose_cuda`; RTX 4070 SUPER, driver 620.85.02; NVIDIA VA-API decode only.
PC on Ethernet 192.168.1.159/24. Monitors: HDMI-A-1 at 0,0 and DP-3 at 2560,0 (both 2560x1440).

## M0 results (PC side)

**M0.4 virtual monitor.**
- Portal virtual source: size only from a fixed list in xdg-desktop-portal-kde's dialog
  (`PipeWireDelegate.qml`: ... 1600x900, **1368x768**, 1280x720; default 1920x1080). Not 1366.
- `zkde_screencast_unstable_v1` v6 is offered to unsandboxed clients (KWin
  `allowInterface` only filters sandboxed ones). `stream_virtual_output_with_description`
  1366x768 scale 1: output `Virtual-annex-spike`, mode **1366x768@60.00**, created in
  **11 ms**, placed at 5120,0. PipeWire node: BGRA/BGRx, maxFramerate 60/1, SHM + dmabuf
  (NVIDIA modifiers).
- Frame pacing with a fullscreen 60 fps test pattern on it: 659 intervals, mean
  **16.667 ms**, min 16.600, max 16.700, none > 20 ms (pipewiresrc timestamps, so KWin's
  pacing, not delivery jitter).
- Rotation: `kscreen-doctor output.X.rotation.left` takes 22 ms; the stream becomes
  768x1366, picture upright. KScreen remembered the rotation and position for the same
  output name on the next run.

**NVENC** (`scratch/m0/tools/nvenc_bench.c`, 1366x768 bgr0 from system memory, fed at 60 Hz,
preset p1, tune ull, zerolatency, delay 0, no B, CBR 12 Mbit/s, VBV 2 frames; clip = fast
text scroll 240 px/s + moving 420x300 test window; 690 frames each; time = send_frame ->
packet, including upload and BGR->YUV):

| profile | p50 | p90 | p99 | max | max frame | keyframe |
|---|---|---|---|---|---|---|
| baseline | 1.24 ms | 1.46 | 2.45 | 3.90 | 70.2 kB | 68.3 kB |
| main | 1.27 | 1.36 | 1.84 | 2.48 | 68.3 kB | 68.3 kB |
| high | 1.26 | 1.30 | 1.38 | 1.58 | 68.0 kB | 68.0 kB |
| main + intra refresh | 1.18 | 1.26 | 1.34 | 1.52 | 66.9 kB (first) | none |

A keyframe is ~57 packets of 1200 B. GPU rotation: upload + `transpose_cuda` + NVENC runs at
~810 fps, the same as without the transpose (13.5x vs 12.8x realtime on the 180-frame
clip).

**M0.5 touch.** Portal RemoteDesktop (TOUCHSCREEN, persist 2): the first run showed the
prompt (user allowed); with the restore token, portal + EIS handshake were ready in **14 ms**
with no prompt. KWin's "eis absolute device" (touch + absolute pointer) lists one region per
output: `HDMI-A-1` 0,0 2560x1440, `DP-3` 2560,0 2560x1440, `Virtual-annex-spike` 5120,0
1366x768 (mapping_id = output name). A libei touch drag of (-150, +80) on a Konsole titlebar
on the virtual monitor moved the window by exactly (-150, +80).

## Surface checks (2026-12-10, late evening)

- Kernel 7.0.1-surface-rt-7; rtshell running. Wi-Fi: `mlan0` on "IoT - Trusted",
  **2.4 GHz channel 1, 20 MHz**, signal -41 dBm, power save **off**; idle link rates rx
  19.5 Mbit/s (MCS 2), tx 72.2 (MCS 7). 2.4 GHz/20 MHz is tight for 12 Mbit/s at stable
  60 Hz: iperf3 decides.
- Wi-Fi chip (mwifiex, phy0): **dual band, 802.11n only (no ac), 2x2** (antennas 0x3),
  HT40 + SGI on both bands -> max 300 Mbit/s PHY. Ciphers: CCMP-128 only, no SAE, hence it
  can't join the WPA3 network. Regdomain FR: ch 36-48 23 dBm, 52-140 DFS/no-IR, 149-165 13 dBm.
  User plans a dedicated 5 GHz 40 MHz WPA2 network (ch 36-48, same LAN for the broadcast).
- **Now on SSID "Annex"** (2026-12-10, U7 Lite, WPA2, 5 GHz only; "IoT - Trusted" stays saved
  for the 2.4 GHz comparison). Link: 5240 MHz (ch 48 primary), signal -47 dBm, **rx 300 Mbit/s
  / tx 270 Mbit/s, MCS 15, 40 MHz** (`iw info` still prints "width 20 MHz": driver
  reporting). IP unchanged 192.168.1.77, power save off. Idle ping PC -> Surface (20 x 0.2 s):
  min 2.4, **avg 8.5, max 28.6 ms**, mdev 5.2: high for a LAN; check under steady 60 Hz load
  (M0.1) before blaming the link (mwifiex/idle wake-ups are suspects).
- `/dev/video0` = **tegra-vde, stateless** (`S264` parsed slices, frame-based, Annex B start
  codes; SPS/PPS/decode-params controls). Profiles: **Baseline, Constrained Baseline, Main
  only (no High)**; level menu goes to 5.1, so 4.2 can be signalled. Capture formats
  **YM12 / YM21 (3-plane YUV 4:2:0)**, not NV12: M0.3 has to test a planar YUV420 overlay.
- FFmpeg 9.0.2 (Arch ARM) has no V4L2 request hwaccel (`-hwaccel drm` fails: "No device
  available"). `h264_v4l2m2m` is stateful only. So M0.2 goes through GStreamer
  `v4l2codecs` (gst-plugins-bad, not installed yet); annex will use the stateless API itself.
- Software decode reference (FFmpeg, 4 threads, to null): 720 frames in 6.3 s = **113 fps**,
  ~27 ms CPU per frame (main and high alike). A fallback at 60 Hz would cost ~1.6 cores
  plus a CPU copy to the screen, so not acceptable.
- Package install: the Surface's dbs were a month old and Qt/KF/Plasma had moved, so the
  install needed a surface-rt rebuild + `-Syu` first (`docs/handoff-surface-update.md`).
  Done by the user 2026-12-10: Surface on Qt 6.12.1, gstreamer/gst-plugins-bad 1.28.9-3,
  iperf3 3.22.1.

## M0.1 Wi-Fi (2026-12-10, SSID "Annex", 5 GHz ch 48, 40 MHz)

`iperf3 -s` on the Surface, client on the PC, UDP 20 Mbit/s, 1200-byte datagrams:

| run | direction | loss | jitter |
|---|---|---|---|
| 30 s | Surface -> PC (`-R`) | 0 / 62,503 | 0.18 ms |
| 30 s | PC -> Surface | 259 / 62,502 (0.41 %) | 0.45 ms |
| 60 s | PC -> Surface | 0.24 %: bursts at 14 s (82), 29 s (20), 37 s (156), 52 s (39) | |
| 40 s | PC -> Surface | 0.26 %: one burst at 21 s (215) | |
| 60 s | PC -> Surface | **0** | |

- Loss comes only in **bursts of 20-215 packets (10-100 ms)**, about one per 30 s
  (6 in 190 s), nothing in between. 215 packets ~ 6 frames in a row.
- Not the Surface: UDP `RcvbufErrors`/`InErrors` stay 0; the cfg80211 scan cache shows no scan
  since associating (only "Annex", last seen 527 s ago). Suspects: the U7 Lite (off-channel
  scans, other clients), RF. Not yet: power save on, 2.4 GHz comparison, a 10-minute run,
  UniFi settings.
- Against the invariant (< 1 dropped frame / 10 s): ~6 frames per 30 s would break it, so the
  cause matters (PLAN 8).
- **Cause found 2026-12-11 (M3 section): channel 48 was shared with a -66 dBm neighbour on 80 MHz
  (36-48).** The AP stalled all its 5 GHz clients together for 100-900 ms. Fix: a clear DFS channel.
  132/40: no ping over 26 ms in 60 s, stream gaps < 15 ms; chosen 52/80: 10-minute stream with no loss,
  gaps ~37 ms typical, 2 over 50 ms (max 77). Power save on the
  Surface (now off) made it worse but wasn't the cause.

## M0.2 tegra_vde (2026-12-10)

`gst-launch-1.0 filesrc ! h264parse ! v4l2slh264dec ! fakevideosink sync=false`, clips
1366x768, 12 Mbit/s CBR, NVENC p1/ull:

| clip | result | speed |
|---|---|---|
| baseline (CAVLC) | OK, 720 frames | 72 fps |
| main, main + IR, high (CABAC) | **fail at the first P-frame** | |
| main + `-coder cavlc` | OK | 72.7 fps, 13.75 ms/frame |
| main + cavlc + intra refresh | OK, **bit-exact** vs FFmpeg software decode (180 frames, crop to 1366 included) | 72.3 fps |
| constrained baseline + intra refresh | OK | 73.2 fps |

- **No CABAC**: `tegra-vde/h264.c` returns -EOPNOTSUPP for `ENTROPY_CODING_MODE` ("CABAC
  unsupported by hardware, requires software preprocessing"). No High either. annexd: Main +
  CAVLC, Level 4.2 (accepted). Filler NALs (type 12, CBR padding) are harmless.
- **CPU**: the decode thread never waits on the hardware; it is on-CPU all the time, ~94 %
  kernel (667 sys vs 39 user ticks): ~9 ms kernel per frame, so throughput caps at ~73 fps and
  60 fps would cost ~55-80 % of a core (budget: 25 %). Suspect: with the IOMMU the driver uses
  `vb2_dma_sg` (cached pages), so every QBUF/DQBUF does cache maintenance over the 1.6 MB
  capture buffer (slow on A9 + PL310). The driver caches dmabuf *imports* (`dmabuf-cache.c`),
  so capture buffers imported from the display side should avoid it. Not proven: needs a
  kernel profile (`perf`, not installed; perf_event_paranoid 2) or an import test.
- With plain `fakesink`, GStreamer copies frames to system memory: 43 fps. Irrelevant for annex.
- Kernel 7.0.1-surface-rt-7 has `CONFIG_DEBUG_MUTEXES=y`; tegra_vde triggers a one-time
  `DEBUG_LOCKS_WARN_ON` (mutex unlocked in `tegra_decode_complete` worker, taken in another
  task). Driver bug, harmless here; worth reporting to surface-rt.
- Capture format YM12 is 3-plane I420; GStreamer's I420 has 4-byte-aligned strides
  (1368/684).

## M0.3 display path: findings so far (2026-12-10, code reading + one device run)

- **rtshell does not accept YU12 dmabufs today.** Its linux-dmabuf global and both feedback
  tranches use the GLES renderer's import formats (`backend/udev.rs` `DmabufFeedbackBuilder::new(
  render_node, renderer.dmabuf_formats())`; the scanout tranche is plane formats **intersected**
  with render formats), and `DmabufHandler::dmabuf_imported` (`state.rs`) rejects any buffer GL
  can't import. Advertised on the device (waylandsink `wldisplay` log): **AR24 AB24 XR24 XB24
  AR15 AR12 RG16 AYUV XYUV**: no YU12, YUYV, UYVY or R8. So grate can't sample YU12 either: **no GPU
  composition fallback exists** for the decoder's output.
- `v4l2slh264dec ! waylandsink` under rtshell therefore fails to negotiate ("Unsupported pixel
  format", "No support for 1366x768 format UNKNOWN").
- Smithay DrmCompositor (`compositor/mod.rs` `element_config`) only scans out an element that has
  `underlying_storage`; a surface whose buffer the renderer couldn't import gets no render element.
  So rtshell needs a scanout-only element for such a buffer (PLAN 4.5.1).
- Planes (modetest): primary 67 **zpos 0**, overlay 76 **zpos 1**, cursor 87 zpos 2, all mutable
  0-255; rotation only rotate-0/180 + reflect-x/y (**no 90°** in hardware). Overlay 76 is above the
  primary, so anything rtshell composites (touch circles, banners, OSK, Control Center) would be
  hidden under the video. Options: video as an **underlay** (overlay zpos below primary; Smithay
  supports underlays with a hole punch; Tegra30 blending of an ARGB primary over it untested), or
  UI on plane 87 above it.
- Rotation (1d), from code: plane transform = element buffer transform combined with the inverse
  output transform, so a buffer with `set_buffer_transform` = output rotation gets a Normal plane
  transform and can be scanned out. Without it the plane would need 90°, which tegra can't do, and
  composition can't sample YU12: so PLAN 4.5.4 is **required**, not optional. Untested.
- Decoder CPU (1c), from code (grate-driver_linux 6.4 tree; running kernel 7.0.1): with the IOMMU
  tegra_vde uses `vb2_dma_sg_memops` (driver comment: "SG mappings are wasting CPU cache"); for
  MMAP buffers vb2 calls `dma_sync_sgtable_for_device` on every QBUF and `_for_cpu` on every DQBUF
  over the whole buffer. For **DMABUF** queues vb2 sets `skip_cache_sync_on_prepare/finish`
  (`init_buffer_cache_hints`), maps each dmabuf once while the same fd stays on the same index
  (`dbuf_mapped`), and tegra_vde caches its own IOMMU mapping (`dmabuf-cache.c`). So DMABUF import
  should remove the per-frame cache maintenance. No `/dev/dma_heap` on the Surface; allocate with
  tegra GEM on `renderD128` (crw-rw-rw-) and PRIME-export. No gcc or perf on the Surface.

### Plane test (modetest, rtshell stopped, 2026-12-10 21:03)

`scratch/m0/plane/rtshell-wrap.sh`: rtshell killed (SIGKILL; rtshell-session restarts it after
1 s through `~/rtshell/rtshell`, which the wrapper is for one start, then deletes itself), modetest
`-a` as alarm in the seat session (no root needed). All atomic commits accepted, no kernel errors:
YU12 1366x768 fullscreen on plane 76; YU12 683x384 at +341+192; the same with **zpos swapped**
(76 -> 0, 67 -> 1: video as underlay); YUYV 683x384. zpos restored to 0/1/2 afterwards. The user
watched: **a gray screen with a small colour-bar rectangle in the middle** (= the 683x384+341+192
YU12/YUYV cases on plane 76: the overlay shows correctly). Which of the 5 cases they saw is
unclear: the fullscreen YU12 case (T1) and whether the zpos swap (T3) hid the rectangle were not
told apart, and the gray primary is unexplained (modetest fills the primary with a pattern, not
gray). Odd
pitch 1366/683 accepted. rtshell came back by itself (crash.log has one SIGKILL entry).

**Run 2 (2026-12-10 21:26, user watching, HOLD=10, 10 s gaps, timetable given first)**, own
fill pattern per case (`-F primary,overlay`). Log `/tmp/plane-test.log` on the Surface.
- **modetest `-a -s` without `-P` does nothing** (no "setting mode" line): cases A/B (primary
  only, smpte / plain) and the "zpos restore" step changed nothing on screen; that is why the
  user saw long stretches with no change. **In atomic mode modetest never sets the primary
  plane**, so with `-P 76` the rest of the screen is the CRTC with no primary: the **gray
  background is not a primary-plane fill**. Hence the zpos-swap case (E/T3) had no primary to
  hide the video and says nothing about underlay blending.
- User saw only three distinct screens for C-F (YU12 full, YU12 part, YU12 part with zpos swap,
  YUYV part): "green with vertical gray bars", "a corrupted rectangle in the middle (not full
  size)", "a gray rectangle of the same size". Which case each was is unclear; run 1's default
  secondary pattern looked clean (colour bars), so the tiles pattern on odd widths (683 / 341.5
  chroma) may be modetest's own rendering, not the display. Not worth more modetest runs.
- zpos after the run: 0/1/2 again (rtshell or a fresh master state resets it).
- New from `modetest -p`: **plane 87 (cursor, zpos 2) also takes YU12/YU16/YUYV/UYVY**, and planes
  76 and 87 have a `YUV to RGB CSC` property. Primary 67 is RGB only. So the video could also go
  on 87 with the UI on 67/76, or 76 below 87.
- Conclusion: (a) can't settle T1 and the underlay question; move both into vdec's own KMS test
  (b), where the primary (ARGB, chosen colour and alpha) and real decoded frames are under our
  control.

### vdec + KMS (`vdec --kms over|under`, rtshell stopped, 2026-12-10 21:33, user watching)

`scratch/m0/vdec/src/kms.rs` (nix only): DRM master on card0 (no root while nobody else holds
it), PRIME-import the three capture GEM dmabufs of each V4L2 buffer into one YU12 framebuffer
(pitches 1376/688/688, fb width 1366 = crop, no copy), ARGB dumb buffer on primary 67, atomic
modeset, then per decoded frame one NONBLOCK + PAGE_FLIP_EVENT commit of plane 76, waiting for the
previous flip first (ncap = refs + 4: on screen + pending). Run by `scratch/m0/plane/kms-wrap.sh`
(one-shot rtshell wrapper). Clip `x4-main-cavlc-ir`, 720 frames, 2 MiB DMABUF bitstream.

| case | flips / vblanks | repeated vblanks | process CPU | decode latency p50/p99/max | decode done -> on screen p50/p99/max |
|---|---|---|---|---|---|
| over: video zpos 1 full screen over opaque primary | 720 / 720 | **0** | 0.20 user + 1.01 sys = **1.2 ms/frame** | 9.4 / 16.2 / 33.8 ms | 22.0 / 26.4 / 27.5 ms |
| under: video zpos 0 under ARGB primary zpos 1 | 720 / 721 | 1 | 1.21 ms/frame | 9.2 / 16.0 / 30.0 ms | 22.0 / 26.5 / 27.7 ms |

- **T1 answered: full-screen YU12 on plane 76 works** (user: only the video, no blue/magenta
  from the primary below).
- **Underlay works: Tegra30 blends per-pixel alpha of an AR24 primary above the YUV overlay.**
  User saw the video through the primary with the opaque orange frame, white box and red band on
  top, no green (= alpha 0 pixels are transparent, not ignored). So rtshell can keep compositing
  its UI on the primary above the video (hole punch with alpha 0). Not yet confirmed: whether the
  alpha 128 band was see-through.
- Display adds ~0.3 ms/frame CPU over decode alone (0.91 paced): **whole path ~1.2 ms/frame,
  ~7 % of one core**. System busy 1.7-2.0 ms/frame, not comparable to the earlier idle baseline
  (rtshell was not running here).
- On-screen latency 22 ms p50 is this test's structure (decode, then wait for the previous flip,
  then commit = shown one vblank later); annex should commit as soon as a frame is decoded if no
  flip is pending.
- Tegra planes have **`colorkey.*` properties** (plane_mask, mode disabled/transparent, mask,
  min, max): a hardware fallback for underlay, not needed now.
- **The panel runs at 61.83 Hz, not 60.** `vdec --vblanks 600` (WAIT_VBLANK, no master needed,
  rtshell running, pipe 1 = CRTC 98): 599 vblanks in 9.688 s, period 16173 us = **61.831 Hz**;
  the KMS runs agree (720 flips in 11.68 s = 61.6 fps). The mode says clock 71980 kHz, htotal 1542,
  vtotal 778 = 60.000 Hz, so the real pixel clock is ~74.18 MHz (= 74.25/1.001 MHz, an HDMI rate):
  probably the Tegra30 PLL_D/disp clock rounding (not checked: needs debugfs as root). **This
  breaks invariant 1**: a 60 Hz PC monitor on a 61.83 Hz panel repeats ~1.8 vblanks/s (18 per
  10 s vs the < 1 per 10 s budget).
- Partial alpha works too: the user saw the video through the alpha-128 red band.

### Panel clock and a 60 Hz mode (2026-12-10 21:38)

- **Cause** (`clk_summary`, run by the user as root): `disp1` (54200000.dc) is fed by **pll_p =
  408 MHz**; pll_d (925 MHz) and pll_d2 are unused/off. The DC divides in half steps
  (`div = 2 * 408 / pclk - 2`, rounded down), so 71.98 MHz is impossible: 408 / 5.5 = 74.1818 MHz
  -> 74.1818 M / (1542 x 778) = 61.835 Hz; the next step, 408 / 6 = 68 MHz, would be 56.7 Hz.
- **Fix without kernel changes: a custom mode** with more blanking at the same clock.
  `vdec --kms over --mode 1567,789,74181` (htotal 1567 = +25 px back porch, vtotal 789 = +11
  lines, syncs unchanged; nominal 60.00003 Hz). The clock must be requested **just below**
  74.1818 MHz (74181 kHz): at 74182 the divider rounds to 5.0 = 81.6 MHz.
  Other exact fits: 1495 x 827, 1577 x 784; at 68 MHz 1453 x 780 (59.9997 Hz, less hblank).
- Measured from the page-flip timestamps (CLOCK_MONOTONIC):

  | run | refresh | repeated vblanks | process CPU |
  |---|---|---|---|
  | native mode | **61.819 Hz** | 1 / 721 | 1.02 ms/frame |
  | 1567 x 789 @ 74181 kHz | **59.9905 Hz** | 1 / 1441 | 1.20 ms/frame |

  Both are ~160-250 ppm below the calculated rate: the Surface's 12 MHz crystal runs slow against
  the NTP-disciplined monotonic clock. Against an exact 60 Hz source: one dropped frame per
  ~105 s, within budget; trimmable (aim the nominal rate ~+160 ppm high) but crystal drift with
  temperature remains, so annex needs a rule for occasional skip/repeat anyway (PLAN 8).
- rtshell must set this mode itself (PLAN 4.5): it uses the connector's preferred mode today,
  so the whole session would run at 60 Hz. Also good for rtshell's own animations.

### rtshell with annex support (2026-12-10 ~22:00, surface-rt session)

Coded in `~/Desktop/surface-rt/shell` (DESKTOP-SHELL.md "annex support", state block); running on the Surface as
`~/rtshell/rtshell-annex` behind a one-shot wrapper. Test client `filesrc ! h264parse ! v4l2slh264dec !
waylandsink fullscreen=true`, clip `x4-main-cavlc-ir`:
- **60 Hz**: panel 59.996 Hz under rtshell (`vdec-kms --vblanks 600`: 599 in 9.984 s), was 61.83.
- **YU12 on plane 76 as an underlay works** (rtshell log `video elements=1 on_plane=1`; modetest: 67 zpos 1,
  76 zpos 0). rtshell 0.9 ms CPU per video frame. The Control Center draws above the video after a Smithay fix
  (d09642c drew underlay hole punches in front of every primary element).
- waylandsink binds linux-dmabuf **v3**: it only sees formats from main-device sampling tranches, so rtshell
  also lists YU12 there for v3. annex's client can use v4 feedback (YU12 in a scanout tranche).
- GStreamer through waylandsink: 37-48 fps average (vs 55.7 into a fake sink): `v4l2slh264dec`'s MMAP path, as
  in M0.2. Touching the screen: no effect on fps.
- **Rule for annex's client**: while another app or Home is in front, rtshell sends **no frame callbacks**. A
  client that blocks on them falls behind its clock; waylandsink then drops nearly every frame for QoS (1-3 fps
  until restarted). annex must not block on frame callbacks for decoding, and on return show the newest frame
  (drop the backlog), never play it.
- **Control Center over the video (2026-12-10 ~22:30-23:00)**: the panel itself is smooth (user: "super smooth";
  37-51 UI-changing frames per open/close, 0-1 late, every flip within 17 ms; the old "33 late" were
  commit-only frames from the ~30-45 fps video). The **video** lags while the panel animates. Measured:
  rtshell answers every commit with `wl_callback.done` in 2-4 ms (WAYLAND_DEBUG trace) and drops no video
  frame (`video=58/58`), CPU 1.4 GHz / EMC 750 MHz throughout, gst CPU unchanged, pinning gst to cores 2-3
  made it worse. Cause: while the panel animates rtshell always waits for a vblank, so a video commit is
  latched at the next vblank and its callback comes after that render (up to ~20 ms); waylandsink drops any
  buffer that arrives while its callback is pending, so every second frame is lost. With `sync=true` QoS
  amplifies that to 6-20 fps bursts (8 s of open/close loop: ~10 fps vs 44-45 without). With
  `waylandsink sync=false`: 59 fps without the panel, 32-33 fps during the loop, no collapse (user: "looked
  very good"). Pure decode (`fakesink sync=false`, 720 frames) 16.7 s idle vs 17.9 s with the panel animating.
- **Rule for annex's client (pacing)**: keep the newest decoded frame and commit it when the frame callback
  arrives (mailbox); never drop the newest frame because a callback is pending, and don't let decoding wait on
  callbacks. Then a commit made right after a callback is latched at the next vblank: 60 fps even while
  rtshell animates.
- User check 2026-12-10 ~23:10: Chromium fullscreen and the desktop look fine with the underlay build.
- Open: rotation (`rotate-method`) not tested yet (postponed by the user).

### vdec spike: own stateless decoder (`scratch/m0/vdec`, Rust + nix, 2026-12-10)

Minimal Annex B parser (SPS/PPS, slice header up to POC) + V4L2 request API, one request per
frame, sequential (no pipelining). tegra_vde needs only SPS/PPS fields, `frame_num`, `nal_ref_idc`,
I/P flag and DPB entries (reference timestamps); the hardware parses slices itself. NVENC clips:
poc_type 2, max_num_ref_frames 3, one slice per frame, max AU 44.8 kB. Capture format from the
driver: 1376x768 YM12, bytesperline **1376/688/688**, sizeimage 1056768/264192/264192. The driver
forces the bitstream buffer to **>= 2 MiB** (`max(..., SZ_2M)`), and vb2 rejects a smaller DMABUF.

**Bit-exact**: the first 30 decoded frames (cropped 1366x768 I420) md5 = FFmpeg's
(`3d7695ac...`), with MMAP buffers and with DMABUF buffers.

Clip `x4-main-cavlc-ir` (720 frames), as fast as possible, two runs each (consistent within ~5 %):

| capture | bitstream | fps | process sys ms/frame | system busy ms/frame | decode latency p50 / p99 / max |
|---|---|---|---|---|---|
| MMAP | MMAP | 59.4 | 5.9 | **9.3** | 16.6 / 24 / 31 ms |
| DMABUF (tegra GEM) | MMAP | 85 | 3.9 | 4.6 | 11.8 / 17.4 / 26 ms |
| MMAP | DMABUF (tegra GEM, 2 MiB, WC) | 72 | 3.0 | 6.5 | 13.5 / 21.8 / 28 ms |
| **DMABUF** | **DMABUF** | **116** | **0.47** | **0.8** | **8.1 / 13.5 / 29 ms** |

- Paced at 60 Hz (1440 frames, both DMABUF): process 0.91 ms/frame (user 0.06 + sys 0.85); system
  busy 2.53 ms/frame vs an idle baseline of 1.80, so **decode adds ~0.7-0.9 ms/frame (~5 % of one
  core)**, against the 25 % budget. MMAP/MMAP paced: 9.25 ms/frame (55 %). **Theory confirmed:
  the 9 ms was cache maintenance on both queues** (capture ~4.5 ms, 2 MiB bitstream ~3 ms).
- So annex allocates **all** V4L2 buffers as tegra GEM dmabufs (render node, no root), writes the
  bitstream through a write-combined mmap, and gives the same capture dmabufs to Wayland.
- Decode latency (queue -> DQBUF) p50 ~8 ms with nothing pipelined; occasional ~28 ms maxima in
  every mode (not looked into).
- Idle Surface baseline 10.8 % of one core: mostly `irq/120-hid-over-i2c` + `irq/73-7000c000.i2c`
  (~70 interrupts/s each with nobody touching the screen). A surface-rt matter; costs battery.

### Tooling notes

- muzzle hides `~/Desktop` from cargo and drops `CARGO_TARGET_*_LINKER`/`CC_*` env vars, so
  `build/shell/build.sh` can't cross-build from the annex repo. `scratch/m0/vdec/xbuild/` holds a
  copy of `armv7-cc` + a 4 MB minimal sysroot (crt, glibc, libgcc), and `.cargo/config.toml` names
  it. Build: `cd scratch/m0/vdec && cargo build --release --target armv7-unknown-linux-gnueabihf`;
  binary deployed to `~/annex-m0/vdec` on the Surface.
- M0.1 suspect: NetworkManager sets `bgscan simple:30:-70:86400` (scan every 30 s below -70 dBm,
  daily above). The bursts come ~every 30 s, while the signal is -47 dBm, so it shouldn't fire, but
  it is cheap to rule out (disable bgscan for the "Annex" connection and repeat the 60 s run).

## Not checked yet / plan for the next session

1. **M0.3 rest: the display path.**
   a. Done 2026-12-10 21:26 (plane test run 2): modetest can't settle it (atomic mode never sets
      the primary); folded into b.
   b. Done 2026-12-10 21:33-21:38 (see "vdec + KMS" and "Panel clock"): full-screen YU12 on 76,
      underlay with per-pixel alpha (0/128/255), 0-1 repeated vblanks per 720, 1.2 ms/frame;
      panel at 61.83 Hz fixed by the custom mode 1567x789 @ 74181 kHz (59.9905 Hz measured).
      Decided (PLAN 4.5.1, 4.5.5): underlay, and rtshell sets the 60 Hz mode.
   c. The rtshell change: **designed and agreed 2026-12-10** (PLAN 4.5.1 + 4.5.5; full design in
      `~/Desktop/surface-rt/DESKTOP-SHELL.md` section "annex support", 3 Decisions rows, Log line).
      Not coded: rtshell can't be built from an annex session (muzzle hides `~/Desktop`; its
      Cargo.toml uses `sources/smithay` by path). **Code it in a session started in
      `~/Desktop/surface-rt`** (build `build/shell/build.sh shell --release`, deploy
      `build/shell/deploy.sh` to `~/rtshell/rtshell`, no root; `rm ~/rtshell/rtshell` goes back to
      the /usr/bin package). Smithay d09642c facts it relies on: underlay = plane zpos below the
      primary's, read once at `DrmDevice::planes()`; needs an opaque element and an alpha primary
      (rtshell's swapchain ARGB8888 first); `WaylandSurfaceRenderElement::from_state` returns None
      without a GL texture; `import_surface` is retried in `from_surface` every frame.
      Then 1d: rotation with `set_buffer_transform` = output transform (waylandsink `rotate-method`).
      **Coded 2026-12-10 ~22:00** (see "rtshell with annex support"): 60 Hz, underlay, YU12 import work;
      open: Control Center lag over the video, rotation.
      **2026-12-10 ~23:00**: the lag is the video's, not the panel's: waylandsink's pacing (see the
      pacing rule under "rtshell with annex support"); nothing to change in rtshell. Open: rotation.
2. **M0.1 rest**: a 10-minute PC -> Surface run to get the burst rate; power save on vs off;
   2.4 GHz ("IoT - Trusted") comparison (the user switches networks; SSH drops meanwhile). The
   user checks the U7 Lite's UniFi settings for background/off-channel scanning.
3. Then decide PLAN 4.4 option (a) GStreamer vs (b) own Rust decoder, and the loss strategy
   (PLAN 8). Evidence for (b) from M0.3: `vdec` (~600 lines, nix only) is bit-exact and, with tegra
   GEM dmabufs on both queues, costs ~0.9 ms CPU/frame; GStreamer's `v4l2slh264dec` allocates its
   own MMAP buffers (consistent with the ~9 ms/frame in M0.2), so (a) would need a patched element.

On the Surface: test clips in `/tmp` (tmpfs, gone after reboot): `clip-*.h264`, `x4-*.h264`.

## Open

- ~~Edge gestures while annex is in front (PLAN 4.5.2)~~ decided 2026-12-11: bottom edge only.
- ~~M1 needs: one LAN-only nftables rule for annexd's TCP port and an OpenSnitch rule
  (system-config)~~ applied by the user 2026-12-11.
- Wi-Fi power save without root.
