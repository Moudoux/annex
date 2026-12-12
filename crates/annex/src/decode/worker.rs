//! The decode thread: complete frames from the receive thread, decoded in order on
//! tegra_vde. A P-frame decodes only if the frame before it did; after a gap (the queue
//! overflowed or a decode failed) it waits for a keyframe and asks for one through
//! [`Shared::decoder_needs_key`].
//!
//! With a display, each decoded picture goes to it with its capture buffer marked held
//! ([`Shared::hold`]); the display lets go of it when rtshell releases the `wl_buffer`. A
//! buffer the display holds is never decoded into, and decoding waits while every buffer is
//! a reference or held.
//!
//! The thread lives as long as the app: frames carry their session, and a new session
//! (a reconnect) starts again at a keyframe.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use tracing::{info, warn};

use super::{Decoder, h264};
use crate::clock::now_us;
use crate::display::{Frame, ToDisplay};
use crate::net::receive::Job;
use crate::verify::Verifier;
use crate::{Result, Shared};

pub type DisplayTx = smithay_client_toolkit::reexports::calloop::channel::Sender<ToDisplay>;

/// Per-period decode statistics; the main thread takes them every 5 s.
#[derive(Debug, Default)]
pub struct DecodeStats {
    pub decoded: u64,
    /// Frames the driver flagged as errors, or that failed to parse.
    pub errors: u64,
    /// Frames not decodable because one before them wasn't decoded.
    pub skipped: u64,
    /// Queue -> capture buffer back (hardware + driver), us.
    pub hw_us: Vec<u32>,
    /// PC capture -> handed out by the reassembler (network + reassembly), us.
    pub ready_us: Vec<u32>,
    /// PC capture -> decoded, us.
    pub decoded_us: Vec<u32>,
    /// The same, frames that waited for a retransmit.
    pub repaired_us: Vec<u32>,
    /// Waits for the display to release a capture buffer, and their total time, us.
    pub buffer_waits: u64,
    pub buffer_wait_us: u64,
}

/// Wait until a capture buffer is free; the held mask then, or `None` when stopping.
fn wait_free(dec: &Decoder, shared: &Shared) -> Option<u32> {
    let mut held = shared.held.lock().unwrap();
    if dec.has_free(*held) {
        return Some(*held);
    }
    let t0 = now_us();
    while !dec.has_free(*held) {
        if shared.stop.load(Ordering::Acquire) {
            return None;
        }
        held = shared
            .released
            .wait_timeout(held, Duration::from_millis(100))
            .unwrap()
            .0;
    }
    let h = *held;
    drop(held);
    let mut s = shared.dec.lock().unwrap();
    s.buffer_waits += 1;
    s.buffer_wait_us += now_us() - t0;
    Some(h)
}

pub fn run(
    jobs: Receiver<Job>,
    shared: &Shared,
    verify: Option<PathBuf>,
    display: Option<DisplayTx>,
) -> Result<()> {
    let mut dec = Decoder::open()?;
    let mut exported = false;
    let mut verifier = verify.as_deref().map(Verifier::create).transpose()?;
    let mut picture = Vec::new();
    let mut last: Option<u32> = None;
    // The decoder and its buffers outlive sessions (reconnects); a new session starts over
    // at its first keyframe.
    let mut session = 0;
    loop {
        let job = match jobs.recv_timeout(Duration::from_millis(200)) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) if !shared.stop.load(Ordering::Acquire) => continue,
            Err(_) => break,
        };
        if job.session != session {
            session = job.session;
            last = None;
        }
        if !job.keyframe && last.map(|l| l.wrapping_add(1)) != Some(job.frame) {
            shared.dec.lock().unwrap().skipped += 1;
            shared.decoder_needs_key.store(true, Ordering::Release);
            continue;
        }
        let Some(held) = wait_free(&dec, shared) else {
            break;
        };
        let d = match dec.decode(&job.data, held) {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            Err(e) if e.downcast_ref::<h264::Error>().is_some() => {
                warn!("frame {}: {e}", job.frame);
                shared.dec.lock().unwrap().errors += 1;
                last = None;
                shared.decoder_needs_key.store(true, Ordering::Release);
                continue;
            }
            Err(e) => return Err(format!("decode frame {}: {e}", job.frame).into()),
        };
        let done = now_us();
        last = Some(job.frame);
        if job.keyframe {
            shared.decoder_needs_key.store(false, Ordering::Release);
        }
        if d.error {
            // A corrupt picture would be a reference for what follows: start over.
            warn!("frame {}: the decoder flagged an error", job.frame);
            last = None;
            shared.decoder_needs_key.store(true, Ordering::Release);
        }
        let capture = shared.clock.lock().unwrap().to_local(job.capture_us);
        {
            let mut s = shared.dec.lock().unwrap();
            s.decoded += 1;
            s.errors += u64::from(d.error);
            s.hw_us.push(d.hw_us);
            if let Some(c) = capture {
                s.ready_us.push(job.ready_us.saturating_sub(c) as u32);
                let lat = done.saturating_sub(c) as u32;
                s.decoded_us.push(lat);
                if job.repaired {
                    s.repaired_us.push(lat);
                }
            }
        }
        if let Some(v) = verifier.as_mut() {
            dec.read_i420(d.buffer, &mut picture)?;
            v.frame(&job.data, &picture)?;
        }
        if let Some(tx) = &display {
            if !exported && let Some((layout, planes)) = dec.export()? {
                exported = true;
                if tx.send(ToDisplay::Buffers { layout, planes }).is_err() {
                    break;
                }
            }
            shared.hold(d.buffer);
            let f = Frame {
                session: job.session,
                buffer: d.buffer,
                frame: job.frame,
                capture_pc_us: job.capture_us,
                capture_us: capture,
                ready_us: job.ready_us,
                decoded_us: done,
            };
            if tx.send(ToDisplay::Frame(f)).is_err() {
                shared.release(d.buffer);
                break;
            }
        }
    }
    if let Some(v) = verifier.as_mut() {
        v.flush()?;
        info!("verify: wrote {} frames", v.frames);
    }
    Ok(())
}
