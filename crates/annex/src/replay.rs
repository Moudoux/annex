//! `annex --replay TRACE.csv [--scheduler] [options]`: a presentation policy (the FIFO, or
//! the scheduler of [`crate::pacing`]) on a recorded display trace (`--trace`), offline (runs
//! on the PC too).
//! The frames keep their recorded capture and decode times; the vblank grid is the trace's
//! own (period and phase from its presentations: the panel against the Surface's clock, which
//! drifts against the PC's about as much as the panel's 59.996 Hz does). Prints skips/repeats per 10 s and
//! capture->shown, as the display would count them, assuming rtshell shows each commit at the
//! vblank it aims at.

use std::collections::HashMap;

use crate::Result;
use crate::pacing::{self, FrameIn, Present};
use crate::stats::pct;

const NOMINAL_PERIOD_US: f64 = 1e6 / 60.0;
const WINDOW_US: u64 = 10_000_000;

struct Row {
    frame: FrameIn,
    /// Our clock minus the PC's for this frame (from the trace's two capture columns).
    offset: Option<i64>,
}

/// (first and last (presented us, vblank seq)) of the trace.
type Span = Option<((u64, u64), (u64, u64))>;

fn parse(path: &str) -> Result<(Vec<Row>, Span)> {
    let text = std::fs::read_to_string(path)?;
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().ok_or("empty trace")?.split(',').collect();
    let col = |name: &str| {
        header
            .iter()
            .position(|h| *h == name)
            .ok_or(format!("trace has no column {name}"))
    };
    let (cpc, cl, dec, pres, seq) = (
        col("capture_pc_us")?,
        col("capture_us")?,
        col("decoded_us")?,
        col("presented_us")?,
        col("seq")?,
    );
    let mut rows = Vec::new();
    let mut span: Span = None;
    for l in lines {
        let f: Vec<&str> = l.split(',').collect();
        let num = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok());
        let (Some(capture_pc_us), Some(decoded_us)) = (num(cpc), num(dec)) else {
            continue;
        };
        if let (Some(t), Some(q)) = (num(pres), num(seq)) {
            span = Some(match span {
                None => ((t, q), (t, q)),
                Some((a, b)) => (
                    if q < a.1 { (t, q) } else { a },
                    if q > b.1 { (t, q) } else { b },
                ),
            });
        }
        rows.push(Row {
            frame: FrameIn {
                id: 0,
                capture_pc_us,
                decoded_us,
            },
            offset: num(cl).map(|c| c as i64 - capture_pc_us as i64),
        });
    }
    rows.sort_by_key(|r| r.frame.decoded_us);
    for (i, r) in rows.iter_mut().enumerate() {
        r.frame.id = i as u64;
    }
    Ok((rows, span))
}

const SOURCE_PERIOD_US: f64 = 1e6 / 60.0;

pub fn run<P: Present>(path: &str, policy: P, label: &str) -> Result<()> {
    let (rows, span) = parse(path)?;
    if rows.is_empty() {
        return Err("no frames in the trace".into());
    }
    let frames: Vec<FrameIn> = rows.iter().map(|r| r.frame).collect();
    let period = match span {
        Some((a, b)) if b.1 > a.1 + 600 => (b.0 - a.0) as f64 / (b.1 - a.1) as f64,
        _ => NOMINAL_PERIOD_US,
    };
    let phase = span.map_or(0.0, |(a, _)| a.0 as f64 % period);
    let (shown, mut p) = pacing::simulate(policy, &frames, period, phase);
    let vblank = |seq: i64| phase + seq as f64 * period;

    // Per 10 s window (by decode time): skips, repeats, capture->shown.
    let t0 = frames[0].decoded_us;
    let win = |t: u64| ((t - t0) / WINDOW_US) as usize;
    let nwin = win(frames.last().unwrap().decoded_us) + 1;
    let mut skips = vec![0u64; nwin];
    let mut reps = vec![0u64; nwin];
    let mut lat = Vec::new();
    let mut order = Vec::new();
    for (r, s) in rows.iter().zip(&shown) {
        let w = win(r.frame.decoded_us);
        match s {
            None => skips[w] += 1,
            Some(seq) => {
                order.push((*seq, r.frame.capture_pc_us, w));
                if let Some(o) = r.offset {
                    let cap = r.frame.capture_pc_us as i64 + o;
                    lat.push((vblank(*seq) - cap as f64).max(0.0) as u32);
                }
            }
        }
    }
    order.sort_unstable();
    for x in order.windows(2) {
        let dc = ((x[1].1 as f64 - x[0].1 as f64) / SOURCE_PERIOD_US).round() as i64;
        let ds = x[1].0 - x[0].0;
        if (1..=3).contains(&dc) && ds > dc {
            reps[x[1].2] += (ds - dc) as u64;
        }
    }
    let (total_skips, total_reps) = pacing::events(&frames, &shown, SOURCE_PERIOD_US);
    // Whole windows only: not the first (start) and the last (partial).
    let inner = 1..nwin.saturating_sub(1).max(1);
    let ev: Vec<u64> = inner.clone().map(|w| skips[w] + reps[w]).collect();
    let mut by: HashMap<u64, u32> = HashMap::new();
    for e in &ev {
        *by.entry(*e).or_default() += 1;
    }
    let mut hist: Vec<_> = by.into_iter().collect();
    hist.sort_unstable();
    println!(
        "{path}: {} frames, panel {:.5} Hz; {label}",
        frames.len(),
        1e6 / period,
    );
    println!(
        "skips {total_skips} repeats {total_reps}; per whole 10 s window: mean {:.2}, max {}, histogram (events: windows) {:?}",
        ev.iter().sum::<u64>() as f64 / ev.len().max(1) as f64,
        ev.iter().max().unwrap_or(&0),
        hist
    );
    println!(
        "capture->shown ms: p50 {:.1} p99 {:.1} max {:.1}; {}",
        f64::from(pct(&mut lat, 50)) / 1000.0,
        f64::from(pct(&mut lat, 99)) / 1000.0,
        f64::from(pct(&mut lat, 100)) / 1000.0,
        p.report()
    );
    let busy: Vec<String> = (0..nwin)
        .filter(|w| skips[*w] + reps[*w] > 0)
        .map(|w| format!("{}s:{}+{}", w * 10, skips[w], reps[w]))
        .collect();
    println!(
        "windows with events (start s: skips+repeats): {}",
        busy.join(" ")
    );
    Ok(())
}
