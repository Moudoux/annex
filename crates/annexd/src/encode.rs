//! H.264 with `h264_nvenc` (PLAN 4.3). Settings from M0.2: tegra_vde decodes Baseline and
//! Main with CAVLC only (no CABAC, no High). Low latency: preset p1, tune ull, zerolatency,
//! no B-frames, delay 0, one slice. Infinite GOP; keyframes only at the start and on request.

use std::time::Instant;

use ffmpeg_next::packet::side_data;
use ffmpeg_next::{Dictionary, Packet, Rational, codec, encoder, ffi, format, frame, picture};

use crate::Result;
use crate::sender::EncodedFrame;

/// Average bitrate for VBR; peaks are capped at [`MAX_BITRATE`] (PLAN 2: 8-15 typical, 20 cap).
const BITRATE: usize = 12_000_000;
const MAX_BITRATE: usize = 20_000_000;

pub struct Encoder {
    enc: encoder::Video,
    frame: frame::Video,
    packet: Packet,
    width: usize,
    height: usize,
    first_us: Option<u64>,
    /// Average QP of the last frame, as NVENC reports it.
    last_qp: Option<f32>,
}

impl Encoder {
    pub fn new(width: u16, height: u16) -> Result<Self> {
        let codec =
            encoder::find_by_name("h264_nvenc").ok_or("FFmpeg has no h264_nvenc encoder")?;
        let mut enc = codec::Context::new_with_codec(codec).encoder().video()?;
        enc.set_width(width.into());
        enc.set_height(height.into());
        enc.set_format(format::Pixel::BGRZ); // bgr0: NVENC converts to YUV on the GPU
        // Frames come only on damage, so timestamps are capture times in microseconds.
        enc.set_time_base(Rational::new(1, 1_000_000));
        enc.set_frame_rate(Some(Rational::new(60, 1)));
        enc.set_max_b_frames(0);
        enc.set_bit_rate(BITRATE);
        enc.set_max_bit_rate(MAX_BITRATE);

        let mut opts = Dictionary::new();
        for (k, v) in [
            ("preset", "p1"),
            ("tune", "ull"),
            ("zerolatency", "1"),
            ("delay", "0"),
            ("rc", "vbr"),
            // VBV of two frames at the cap: bounds keyframe size and queueing.
            ("bufsize", "666666"),
            ("profile", "main"),
            ("coder", "cavlc"),
            ("level", "4.2"),
            ("slices", "1"),
            // "Infinite" GOP: 2^31 frames is a year at 60 fps. Keyframes are requested.
            ("g", "2147483647"),
            ("forced-idr", "1"),
            ("bf", "0"),
        ] {
            opts.set(k, v);
        }
        let enc = enc.open_with(opts)?;
        let frame = frame::Video::new(format::Pixel::BGRZ, width.into(), height.into());
        Ok(Self {
            enc,
            frame,
            packet: Packet::empty(),
            width: width.into(),
            height: height.into(),
            first_us: None,
            last_qp: None,
        })
    }

    /// Encode one BGRx picture (`stride` bytes per row). With zerolatency and no B-frames
    /// each input gives exactly one output, returned here.
    pub fn encode(
        &mut self,
        src: &[u8],
        stride: usize,
        capture_us: u64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let row = self.width * 4;
        if stride < row || src.len() < stride * (self.height - 1) + row {
            return Err(format!("picture too small: {} bytes, stride {stride}", src.len()).into());
        }
        let t0 = Instant::now();
        let dst_stride = self.frame.stride(0);
        let dst = self.frame.data_mut(0);
        for y in 0..self.height {
            dst[y * dst_stride..y * dst_stride + row]
                .copy_from_slice(&src[y * stride..y * stride + row]);
        }
        self.submit(capture_us, force_keyframe, t0)
    }

    /// Encode the last picture again: each time at a lower QP while the rate control has bits
    /// to spare, so a coarse picture becomes clean.
    pub fn repeat(
        &mut self,
        capture_us: u64,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        self.submit(capture_us, force_keyframe, Instant::now())
    }

    /// Average QP of the last encoded frame (H.264: 0-51, lower is better).
    pub fn last_qp(&self) -> Option<f32> {
        self.last_qp
    }

    /// Encode what is in `self.frame`.
    fn submit(
        &mut self,
        capture_us: u64,
        force_keyframe: bool,
        t0: Instant,
    ) -> Result<Option<EncodedFrame>> {
        let first = *self.first_us.get_or_insert(capture_us);
        self.frame
            .set_pts(Some(capture_us.saturating_sub(first) as i64));
        self.frame.set_kind(if force_keyframe {
            picture::Type::I
        } else {
            picture::Type::None
        });
        self.enc.send_frame(&self.frame)?;
        match self.enc.receive_packet(&mut self.packet) {
            Ok(()) => {}
            Err(ffmpeg_next::Error::Other {
                errno: nix::libc::EAGAIN,
            }) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        self.last_qp = self
            .packet
            .side_data()
            .find(|d| d.kind() == side_data::Type::QualityStats)
            .and_then(|d| d.data().first_chunk::<4>().copied())
            .map(|b| u32::from_le_bytes(b) as f32 / ffi::FF_QP2LAMBDA as f32);
        let data = self.packet.data().ok_or("empty packet")?.to_vec();
        Ok(Some(EncodedFrame {
            data,
            keyframe: self.packet.is_key(),
            capture_us,
            encode_us: t0.elapsed().as_micros() as u32,
        }))
    }
}
