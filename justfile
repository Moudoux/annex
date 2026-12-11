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
    target/release/annexd

# PC daemon streaming a raw bgr0 1366x768 clip at 60 Hz instead of KWin (no desktop needed)
daemon-clip clip="scratch/m0/clip.bgr0":
    cargo build --release -p annexd
    ANNEX_TEST_SOURCE={{clip}} target/release/annexd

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
