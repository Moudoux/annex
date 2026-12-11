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
