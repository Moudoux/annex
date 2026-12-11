//! `annex --bench-crypto` (M3 step 0): what the Noise transport costs on this CPU.
//!
//! The Surface's Cortex-A9 has no NEON ChaCha20 backend in RustCrypto, so decrypting the video
//! stream runs the portable code. This measures opening sealed 1252-byte datagrams exactly as
//! the receive thread will (`Link::open_datagram`), and the full Noise XX handshake, and
//! prints the cost against the stream's datagram rate.

use std::time::Instant;

use annex_proto::noise::{Initiator, Keypair, Link, Responder};
use annex_proto::video::{MAX_DATAGRAM, MAX_PAYLOAD, Packetiser};
use nix::time::{ClockId, clock_gettime};

/// Bitrate the cost is quoted at (M2's measured desktop stream, testsrc2).
const MBIT_PER_S: f64 = 13.6;
const HANDSHAKES: usize = 20;
/// Datagrams per measured batch; per-datagram times are batch averages.
const BATCH: usize = 64;

fn thread_cpu_us() -> f64 {
    let t = clock_gettime(ClockId::CLOCK_THREAD_CPUTIME_ID).expect("thread cpu clock");
    t.tv_sec() as f64 * 1e6 + t.tv_nsec() as f64 / 1e3
}

/// One handshake between two fixed key pairs; returns (viewer link, PC link).
fn handshake(viewer: &Keypair, pc: &Keypair) -> (Link, Link) {
    let (init, m1) = Initiator::start(viewer, [7; 16]).expect("msg 1");
    let (resp, m2) = Responder::start(pc, &m1).expect("msg 2");
    let (vlink, m3) = init.finish(&m2).expect("msg 3");
    let plink = resp.finish(&m3).expect("finish");
    (vlink, plink)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

pub fn run(datagrams: usize) {
    let viewer = Keypair::generate().expect("viewer key");
    let pc = Keypair::generate().expect("pc key");

    // Handshake: wall time per complete XX exchange (both sides; the viewer does about half).
    let mut hs_ms = Vec::with_capacity(HANDSHAKES);
    let mut links = None;
    for _ in 0..HANDSHAKES {
        let t = Instant::now();
        links = Some(handshake(&viewer, &pc));
        hs_ms.push(t.elapsed().as_secs_f64() * 1e3);
    }
    hs_ms.sort_by(f64::total_cmp);
    let (vlink, plink) = links.expect("handshake ran");

    // Seal a stream of full datagrams on "the PC" (frames of 40 full datagrams).
    let mut pk = Packetiser::new(1);
    let frame = vec![0x5a_u8; MAX_PAYLOAD * 40];
    let mut sealed: Vec<Vec<u8>> = Vec::with_capacity(datagrams);
    let mut out = Vec::new();
    let mut scratch = Vec::new();
    let seal_t = Instant::now();
    while sealed.len() < datagrams {
        pk.frame(&frame, false, 0, &mut out).expect("packetise");
        for d in out.iter_mut() {
            plink.seal_datagram(d, &mut scratch).expect("seal");
            sealed.push(d.clone());
        }
    }
    sealed.truncate(datagrams);
    let seal_us = seal_t.elapsed().as_secs_f64() * 1e6 / datagrams as f64;
    assert_eq!(sealed[0].len(), MAX_DATAGRAM);

    // Open them as the receive thread would: thread CPU time per batch.
    let mut plain = Vec::with_capacity(MAX_DATAGRAM);
    let mut per_dgram = Vec::with_capacity(datagrams / BATCH + 1);
    let wall = Instant::now();
    let cpu0 = thread_cpu_us();
    for batch in sealed.chunks(BATCH) {
        let c = thread_cpu_us();
        for d in batch {
            let p = vlink.open_datagram(d, &mut plain).expect("open");
            std::hint::black_box(p.payload.len());
        }
        per_dgram.push((thread_cpu_us() - c) / batch.len() as f64);
    }
    let cpu_total = thread_cpu_us() - cpu0;
    let wall_s = wall.elapsed().as_secs_f64();
    per_dgram.sort_by(f64::total_cmp);

    let mean_us = cpu_total / datagrams as f64;
    let rate = MBIT_PER_S * 1e6 / 8.0 / MAX_PAYLOAD as f64;
    let mb_s = datagrams as f64 * MAX_DATAGRAM as f64 / wall_s / 1e6;
    println!("annex --bench-crypto: {datagrams} datagrams of {MAX_DATAGRAM} B");
    println!(
        "handshake (both sides, XX): p50 {:.2} ms, max {:.2} ms ({HANDSHAKES} runs)",
        percentile(&hs_ms, 0.5),
        percentile(&hs_ms, 1.0)
    );
    println!("seal (PC side, for reference): {seal_us:.1} us/datagram");
    println!(
        "open: mean {mean_us:.1} us/datagram (thread CPU), per-batch p50 {:.1} / p99 {:.1} / max {:.1} us, {mb_s:.1} MB/s",
        percentile(&per_dgram, 0.5),
        percentile(&per_dgram, 0.99),
        percentile(&per_dgram, 1.0)
    );
    println!(
        "at {MBIT_PER_S} Mbit/s ({rate:.0} datagrams/s): {:.1} % of one core; at 20 Mbit/s: {:.1} %",
        mean_us * rate / 1e4,
        mean_us * rate * 20.0 / MBIT_PER_S / 1e4
    );
}
