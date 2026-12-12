# Development tasks for annex. `just` lists them. Design: docs/PLAN.md.

default:
    @just --list

# Formatting, lints, tests: what CI would run
check:
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings
    cargo test --locked --workspace

# Unit tests (annex-proto: wire format, packetiser, reassembly, pacing, keyframe policy)
test:
    cargo test --workspace

# PC daemon (LAN, Noise-encrypted; new viewers need Accept). ANNEX_LOG=debug for more.
daemon:
    cargo build --release -p annexd
    ANNEX_ICONS={{justfile_directory()}}/dist/icons target/release/annexd

# PC daemon streaming a raw bgr0 1366x768 clip at 60 Hz instead of KWin (no desktop needed)
daemon-clip clip="scratch/m0/clip.bgr0":
    cargo build --release -p annexd
    ANNEX_ICONS={{justfile_directory()}}/dist/icons ANNEX_TEST_SOURCE={{clip}} target/release/annexd

# Test viewer on this PC: `just view --headless --seconds 20`; ANNEX_DROP_PCT=1 simulates loss
view *args:
    cargo build --release -p annex-view
    target/release/annex-view {{args}}

surface_host := env("ANNEX_SURFACE", "alarm@192.168.1.77")
surface_target := "armv7-unknown-linux-gnueabihf"

# Surface app: cross-build (surface-rt's clang + lld wrapper and sysroot), copy to ~/annex/ there
surface:
    CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER={{home_directory()}}/Desktop/surface-rt/build/shell/armv7-cc \
    CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C target-cpu=cortex-a9" \
        cargo build --release -p annex --target {{surface_target}}
    ssh {{surface_host}} mkdir -p annex
    scp -q target/{{surface_target}}/release/annex {{surface_host}}:annex/annex

# Build, copy and run the Surface app over SSH with ARGS
surface-run *args: surface
    ssh {{surface_host}} annex/annex {{args}}

# macOS: build target/annexd.app, so macOS gives permissions to annexd and not to the terminal.
# ANNEX_SIGN names a signing identity; the default (ad hoc) makes macOS ask again after a rebuild.
[macos]
mac-app:
    cargo build --release -p annexd
    mkdir -p target/annexd.app/Contents/MacOS
    cp dist/macos/Info.plist target/annexd.app/Contents/Info.plist
    cp target/release/annexd target/annexd.app/Contents/MacOS/annexd
    codesign --force --sign "{{env("ANNEX_SIGN", "-")}}" target/annexd.app

mac_agent := "io.github.moudoux.annexd"

# macOS: install annexd.app in /Applications and (re)start it, now and at every login
[macos]
mac-install: mac-app
    -launchctl bootout gui/$(id -u)/{{mac_agent}} 2>/dev/null
    -pkill -TERM -f '^/Applications/annexd.app/Contents/MacOS/annexd'
    sleep 3
    rm -rf /Applications/annexd.app
    cp -R target/annexd.app /Applications/annexd.app
    mkdir -p ~/Library/LaunchAgents
    sed "s|@HOME@|$HOME|" dist/macos/{{mac_agent}}.plist > ~/Library/LaunchAgents/{{mac_agent}}.plist
    launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/{{mac_agent}}.plist

# macOS: stop annexd and remove it
[macos]
mac-uninstall:
    -launchctl bootout gui/$(id -u)/{{mac_agent}}
    rm -rf ~/Library/LaunchAgents/{{mac_agent}}.plist /Applications/annexd.app

# What `just check` does, for the crates that build on macOS
[macos]
check-mac:
    cargo fmt --all --check
    cargo clippy --locked -p annexd -p annex-proto -p annex-keys --all-targets -- -D warnings
    cargo test --locked -p annexd -p annex-proto -p annex-keys
