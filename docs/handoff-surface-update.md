# Handoff: bring the Surface up to date so annex's M0 tests can run

Written 2026-12-10 by the annex session. The work happens in `~/Desktop/surface-rt`;
this file only records why and what annex needs at the end.

## Why

annex M0.1 (Wi-Fi) and M0.2 (tegra_vde decode) need `iperf3` and `gst-plugins-bad`
(GStreamer `v4l2codecs`: `v4l2slh264dec`) on the Surface. `sudo pacman -S iperf3
gst-plugins-bad` failed with 404s: the Surface's sync dbs are from 2026-11-10 and the
mirror only has newer files. A partial install isn't possible either:
gst-plugins-bad 1.28.9-3 pins `gstreamer=1.28.9-3` (Surface: 1.28.8) and ~70 libs, some
moved (zlib 1:1.4, zstd 1.6.0); iperf3 3.22.1 comes with openssl 4.x in the repo
(Surface: openssl 3.6.5) and needs `lksctp-tools` (not installed).

## State found (`build/repo/check-updates.sh`, 2026-12-10): VERDICT WAIT

- compat MOVED: qt6-base 6.12.0 -> 6.12.1-1, qt6-declarative 6.12.0 -> 6.12.1-1,
  kcoreaddons 6.31.0 -> 6.32.0-1, plasma-workspace 6.8.2 -> 6.8.4-1.
- `[surface]` packages flagged REBUILD: kwin 6.8.2-2.2 (Arch 6.8.4-1), kirigami 6.31.0-1.1
  (Arch 6.32.0-1), flatpak-kcm 6.8.2-1 (Arch 6.8.4-1). The other Plasma 6.8.2 packages in
  `[surface]` (plasma-desktop, plasma-nm, plasma-welcome, plasma-browser-integration,
  discover, spectacle, plasma-mobile) and purpose 6.31.0 have to follow the Plasma 6.8.4 /
  KF 6.32 release too. mesa-grate 26.2.3-34 vs upstream mesa 26.3.1-3: info only, rebuild only
  if the ldd hook complains. linux-surface-rt 7.0.1-7, rtshell 0.1.0-7, surface-rt-tools 1-3
  are ours only (rtshell is Rust/Smithay: check it with the ldd hook after the upgrade).
- 264 packages pending on `-Syu`.

## Plan (surface-rt `build/repo/REBUILD.md`, section "Arch moved")

1. Confirm with the user before you refresh the build image (REBUILD.md step 1: tag the
   old `srt-kde-build` as `:plasma-6.8.2`, rebuild with `--no-cache`).
2. Update `sources/arch-pkgbuilds/<pkg>` to Arch's PKGBUILDs for the new versions.
3. Check the fixups and patches (kirigami sha256 override, kwin patch anchor, the three
   patches, QTBUG-146992 item).
4. Build in dependency order: kirigami, kwin, plasma-desktop, plasma-nm, purpose, then the
   rest of `[surface]` for Plasma 6.8.4 (kwin ~55 min, plasma-desktop ~28 min).
5. `build/repo/make-repo.sh` with the new compat (Qt 6.12.1, KF 6.32.0, Plasma 6.8.4), copy
   to the Surface, the user runs `sudo surface-repo-add ...` and `sudo pacman -Syu`.
6. Watch for `surface-rt: WARNING ... not found` from the ldd hook (rebuild whatever it
   names, e.g. mesa-grate or rtshell). Then re-login or reboot; check that rtshell, Plasma and
   the touch keyboard still work.
7. Then the user runs: `sudo pacman -S iperf3 gst-plugins-bad`.

## Done when (annex checks these afterwards)

- `check-updates.sh` says SAFE and the Surface has no pending upgrades.
- On the Surface: `iperf3 --version` works, and `gst-inspect-1.0 v4l2slh264dec` finds the
  element (it needs `/dev/video0` = tegra-vde, which is there).
- rtshell is running again (annex M0.3 needs it).
