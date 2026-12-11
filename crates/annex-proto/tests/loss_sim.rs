//! End-to-end loss recovery without sockets: the PC (packetiser, retransmit history,
//! keyframe gate) and the viewer (replay window, reassembler with NACKs, keyframe
//! requester) exchange datagrams through a lossy link with a fixed one-way delay. The
//! control channel (NACKs, keyframe requests) is reliable, like TCP.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use annex_proto::control::CounterRange;
use annex_proto::keyframe::{Gate, Requester};
use annex_proto::reassembly::Reassembler;
use annex_proto::replay::ReplayWindow;
use annex_proto::retransmit::History;
use annex_proto::video::{self, Packetiser};

const SESSION: u32 = 7;
const FRAME_US: u64 = 16_667;
/// Gap between datagrams of one frame (pacing at ~150 Mbit/s in groups).
const PACE_US: u64 = 65;

#[derive(Debug)]
enum Event {
    /// The PC encodes and sends frame n.
    Frame(u32),
    ToViewer(Vec<u8>),
    Nack(Vec<CounterRange>),
    KeyRequest(Option<u32>),
    /// The viewer's poll timeout.
    Wake,
}

/// Which datagrams the link drops, by send time.
enum Loss {
    /// Per-mille chance per datagram.
    Random(u64),
    /// Everything sent in `[k * every, k * every + len)`, k >= 1.
    Burst { every_us: u64, len_us: u64 },
}

#[derive(Debug, Default)]
struct Outcome {
    delivered: u64,
    lost: u64,
    skipped: u64,
    repaired: u64,
    keyframe_requests: u64,
    keyframes_sent: u64,
    resent: u64,
    nack_missing: u64,
    nack_abandoned: u64,
    /// Longest wait for a repaired frame, capture to hand-out (us).
    max_repaired_latency: u64,
    max_latency: u64,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn simulate(frames: u32, loss: Loss, owd_us: u64, seed: u64) -> Outcome {
    let mut rng = Rng(seed | 1);
    let mut queue: BinaryHeap<Reverse<(u64, u64, usize)>> = BinaryHeap::new();
    let mut events: Vec<Option<Event>> = Vec::new();
    let mut seq = 0u64;
    let mut schedule = |queue: &mut BinaryHeap<_>, events: &mut Vec<Option<Event>>, t, e| {
        events.push(Some(e));
        queue.push(Reverse((t, seq, events.len() - 1)));
        seq += 1;
    };
    let dropped = |t_send: u64, rng: &mut Rng| match loss {
        Loss::Random(pm) => rng.next() % 1000 < pm,
        Loss::Burst { every_us, len_us } => t_send >= every_us && t_send % every_us < len_us,
    };

    // PC
    let mut pk = Packetiser::new(SESSION);
    let mut history = History::default();
    let mut gate = Gate::default();
    let mut force_key = true;
    let mut datagrams = Vec::new();
    // Viewer
    let mut r = Reassembler::new(SESSION);
    let mut replay = ReplayWindow::default();
    let mut requester = Requester::starting_at(0);
    let mut last: Option<u32> = None;
    let mut out = Outcome::default();
    r.set_rtt(2 * owd_us);

    schedule(&mut queue, &mut events, 0, Event::Frame(0));
    let mut next_wake = u64::MAX;
    while let Some(Reverse((now, _, id))) = queue.pop() {
        let mut viewer_turn = false;
        match events[id].take().unwrap() {
            Event::Frame(n) => {
                let key = std::mem::take(&mut force_key);
                // Frame sizes: keyframes 70 kB, P-frames 5-30 kB.
                let len = if key {
                    70_000
                } else {
                    5_000 + (rng.next() % 25_000) as usize
                };
                let data: Vec<u8> = (0..len).map(|i| (i as u32 ^ n) as u8).collect();
                let (f, count) = pk.frame(&data, key, now, &mut datagrams).unwrap();
                assert_eq!(f, n);
                history.store_frame(&datagrams[..count]).unwrap();
                if key {
                    gate.keyframe_sent(n, now);
                    out.keyframes_sent += 1;
                }
                for (k, d) in datagrams[..count].iter().enumerate() {
                    let t = now + k as u64 * PACE_US;
                    if !dropped(t, &mut rng) {
                        schedule(
                            &mut queue,
                            &mut events,
                            t + owd_us,
                            Event::ToViewer(d.clone()),
                        );
                    }
                }
                if n + 1 < frames {
                    schedule(&mut queue, &mut events, now + FRAME_US, Event::Frame(n + 1));
                }
            }
            Event::Nack(ranges) => {
                let mut counters = Vec::new();
                history.answer(&ranges, &mut counters);
                for (k, c) in counters.into_iter().enumerate() {
                    let t = now + k as u64 * PACE_US;
                    let d = history.get(c).unwrap().to_vec();
                    if !dropped(t, &mut rng) {
                        schedule(&mut queue, &mut events, t + owd_us, Event::ToViewer(d));
                    }
                }
            }
            Event::KeyRequest(last_good) => {
                if gate.request(last_good, now) {
                    force_key = true;
                }
            }
            Event::ToViewer(d) => {
                let p = video::parse(&d).unwrap();
                if replay.accept(p.outer.counter) {
                    r.push_packet(&p, now);
                }
                viewer_turn = true;
            }
            Event::Wake => viewer_turn = true,
        }
        if !viewer_turn {
            continue;
        }
        r.poll(now);
        while let Some(f) = r.pop() {
            assert!(
                f.keyframe || last == Some(f.frame.wrapping_sub(1)),
                "undecodable frame {} after {last:?}",
                f.frame
            );
            last = Some(f.frame);
            let latency = now - f.capture_us;
            out.max_latency = out.max_latency.max(latency);
            if f.repaired {
                out.max_repaired_latency = out.max_repaired_latency.max(latency);
            }
        }
        let mut ranges = Vec::new();
        while r.nacks(now, &mut ranges) {
            schedule(
                &mut queue,
                &mut events,
                now + owd_us,
                Event::Nack(std::mem::take(&mut ranges)),
            );
        }
        if requester.poll(r.needs_keyframe(), now) {
            out.keyframe_requests += 1;
            schedule(
                &mut queue,
                &mut events,
                now + owd_us,
                Event::KeyRequest(r.last_good()),
            );
        }
        // One pending wake at the earliest deadline (extra wakes are harmless).
        if let Some(d) = r.deadline_us()
            && (d < next_wake || next_wake <= now)
        {
            next_wake = d.max(now + 1);
            schedule(&mut queue, &mut events, next_wake, Event::Wake);
        }
    }
    // Everything settled: the last frames are resolved by the timeouts above.
    let st = r.stats;
    out.delivered = st.delivered;
    out.lost = st.lost;
    out.skipped = st.skipped;
    out.repaired = st.repaired;
    out.resent = history.stats.resent;
    out.nack_missing = r.nack_stats().missing;
    out.nack_abandoned = r.nack_stats().abandoned;
    out
}

const FRAMES: u32 = 60 * 60; // one minute

#[test]
fn no_loss() {
    let o = simulate(FRAMES, Loss::Random(0), 2_000, 1);
    assert_eq!(o.delivered, u64::from(FRAMES), "{o:?}");
    assert_eq!(
        (o.resent, o.keyframe_requests, o.repaired),
        (0, 0, 0),
        "{o:?}"
    );
}

#[test]
fn random_half_percent_is_repaired() {
    for seed in 1..=4 {
        let o = simulate(FRAMES, Loss::Random(5), 2_000, seed);
        eprintln!("0.5 %: {o:?}");
        assert!(o.repaired > 50, "{o:?}");
        // A retransmit is lost too 0.5 % of the time, but is requested again.
        assert!(o.delivered >= u64::from(FRAMES) - 2, "{o:?}");
        assert!(o.keyframe_requests <= 1, "{o:?}");
        assert!(o.max_repaired_latency < 25_000, "{o:?}");
    }
}

#[test]
fn random_two_percent_is_repaired() {
    let o = simulate(FRAMES, Loss::Random(20), 2_000, 9);
    eprintln!("2 %: {o:?}");
    assert!(o.delivered >= u64::from(FRAMES) * 99 / 100, "{o:?}");
}

#[test]
fn short_bursts_are_repaired() {
    for len_us in [10_000, 20_000, 40_000] {
        let o = simulate(
            FRAMES,
            Loss::Burst {
                every_us: 2_000_000,
                len_us,
            },
            2_000,
            3,
        );
        eprintln!("burst {} ms: {o:?}", len_us / 1000);
        assert_eq!(o.keyframe_requests, 0, "{len_us}: {o:?}");
        assert_eq!(o.delivered, u64::from(FRAMES), "{len_us}: {o:?}");
    }
}

#[test]
fn burst_under_the_outage_limit_is_repaired_late() {
    // 150 ms is ~140 datagrams of P-frames: requested and resent in one go.
    let o = simulate(
        FRAMES,
        Loss::Burst {
            every_us: 2_000_000,
            len_us: 150_000,
        },
        2_000,
        3,
    );
    eprintln!("burst 150 ms: {o:?}");
    assert_eq!(o.keyframe_requests, 0, "{o:?}");
    assert_eq!(o.delivered, u64::from(FRAMES), "{o:?}");
    assert!(o.max_repaired_latency < 170_000, "{o:?}");
}

#[test]
fn outages_fall_back_to_keyframes() {
    let o = simulate(
        FRAMES,
        Loss::Burst {
            every_us: 2_000_000,
            len_us: 400_000,
        },
        2_000,
        3,
    );
    eprintln!("burst 400 ms: {o:?}");
    assert!(o.keyframe_requests >= 25, "{o:?}");
    assert!(o.delivered > u64::from(FRAMES) * 70 / 100, "{o:?}");
    assert!(o.lost > 0, "{o:?}");
}
