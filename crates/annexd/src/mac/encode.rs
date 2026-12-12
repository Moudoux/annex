//! H.264 with VideoToolbox (PLAN 4.7): what tegra_vde decodes, as `h264_nvenc` is set up on
//! Linux: Main profile with CAVLC, one slice, no B-frames, keyframes only at the start and on
//! request. Checked in the output (M1 Pro, macOS 27.2): level 4.2, 1 ref frame, POC type 0,
//! coded 1376x768 with a right crop of 10.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::mpsc;
use std::time::Instant;

use block2::RcBlock;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVImageBufferYCbCrMatrix_ITU_R_601_4, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_CalculateMeanSquaredError,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_H264EntropyMode,
    kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_PixelTransferProperties, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_YCbCrMatrix,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTH264EntropyMode_CAVLC,
    kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, kVTProfileLevel_H264_Main_AutoLevel,
    kVTSampleAttachmentKey_QualityMetrics,
    kVTSampleAttachmentQualityMetricsKey_LumaMeanSquaredError,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};
use tracing::warn;

use crate::Result;
use crate::sender::EncodedFrame;

/// Average, as on Linux. No DataRateLimits: together with PixelTransferProperties it makes the
/// encoder ignore the average (30-37 Mbit/s measured, macOS 27.2).
const BITRATE: i32 = 12_000_000;

/// An encoded picture and its luma mean squared error against the source (1.0 = 48 dB), if
/// VideoToolbox reports it.
pub type Encoded = (EncodedFrame, Option<f32>);

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    /// For [`Encoder::encode`] (the test source): the picture is copied into it.
    scratch: CFRetained<CVPixelBuffer>,
    width: usize,
    height: usize,
    first_us: Option<u64>,
    last_pts: i64,
}

// SAFETY: compression sessions and pixel buffers are thread-safe CoreFoundation objects;
// `Encoder` hands out no references to them and needs `&mut self` to use them.
unsafe impl Send for Encoder {}

fn check(what: &str, status: i32) -> Result<()> {
    match status {
        0 => Ok(()),
        s => Err(format!("{what}: error {s}").into()),
    }
}

impl Encoder {
    pub fn new(width: u16, height: u16) -> Result<Self> {
        // SAFETY: constant strings of VideoToolbox; documented value types for each key.
        unsafe {
            let spec = CFDictionary::from_slices(
                &[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder],
                &[CFBoolean::new(true)],
            );
            let mut out = ptr::null_mut();
            check(
                "create the H.264 encoder",
                VTCompressionSession::create(
                    None,
                    width.into(),
                    height.into(),
                    kCMVideoCodecType_H264,
                    Some(spec.as_opaque()),
                    None,
                    None,
                    None,
                    ptr::null_mut(),
                    NonNull::from(&mut out),
                ),
            )?;
            let session = NonNull::new(out).ok_or("create the H.264 encoder: no session")?;
            let session = CFRetained::from_raw(session);

            // YCbCrMatrix below is only what the stream says; this is what the conversion from
            // RGB uses (else BT.709, whatever the stream says).
            let transfer = CFDictionary::from_slices(
                &[kVTPixelTransferPropertyKey_DestinationYCbCrMatrix],
                &[kCVImageBufferYCbCrMatrix_ITU_R_601_4],
            );
            let props: [(&CFString, &CFType); 9] = [
                (kVTCompressionPropertyKey_RealTime, CFBoolean::new(true)),
                (
                    kVTCompressionPropertyKey_ProfileLevel,
                    kVTProfileLevel_H264_Main_AutoLevel,
                ),
                (
                    kVTCompressionPropertyKey_H264EntropyMode,
                    kVTH264EntropyMode_CAVLC,
                ),
                (
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    CFBoolean::new(false),
                ),
                (
                    kVTCompressionPropertyKey_MaxKeyFrameInterval,
                    &CFNumber::new_i32(i32::MAX),
                ),
                (
                    kVTCompressionPropertyKey_ExpectedFrameRate,
                    &CFNumber::new_i32(60),
                ),
                (
                    kVTCompressionPropertyKey_AverageBitRate,
                    &CFNumber::new_i32(BITRATE),
                ),
                // What NVENC makes of RGB input, so both look the same on the Surface.
                (
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                ),
                (
                    kVTCompressionPropertyKey_PixelTransferProperties,
                    transfer.as_opaque(),
                ),
            ];
            for (key, value) in props {
                check(
                    &format!("H.264 encoder: set {key}"),
                    VTSessionSetProperty(&session, key, Some(value)),
                )?;
            }
            // For refining coarse pictures; without it there is only no refinement.
            let status = VTSessionSetProperty(
                &session,
                kVTCompressionPropertyKey_CalculateMeanSquaredError,
                Some(CFBoolean::new(true)),
            );
            if status != 0 {
                warn!("the encoder reports no picture quality (error {status}): no refinement");
            }
            check("prepare the encoder", session.prepare_to_encode_frames())?;
            Ok(Self {
                session,
                scratch: pixel_buffer(width.into(), height.into())?,
                width: width.into(),
                height: height.into(),
                first_us: None,
                last_pts: -1,
            })
        }
    }

    /// Encode one BGRx picture (`stride` bytes per row) and wait for the result.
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
        let scratch = self.scratch.clone();
        // SAFETY: the buffer is `height` rows of `bytes_per_row` >= `row` bytes while locked,
        // and the encoder is done with the last picture (the wait below).
        unsafe {
            let flags = CVPixelBufferLockFlags(0);
            check(
                "lock picture",
                CVPixelBufferLockBaseAddress(&scratch, flags),
            )?;
            let dst = CVPixelBufferGetBaseAddress(&scratch).cast::<u8>();
            let dst_stride = CVPixelBufferGetBytesPerRow(&scratch);
            for y in 0..self.height {
                ptr::copy_nonoverlapping(src[y * stride..].as_ptr(), dst.add(y * dst_stride), row);
            }
            check(
                "unlock picture",
                CVPixelBufferUnlockBaseAddress(&scratch, flags),
            )?;
        }
        let (tx, rx) = mpsc::channel();
        self.submit(&scratch, capture_us, force_keyframe, move |r| {
            let _ = tx.send(r);
        })?;
        let encoded = rx.recv().map_err(|_| "the encoder gave no answer")??;
        Ok(encoded.map(|(frame, _)| frame))
    }

    /// Encode a picture without copying it. `done` runs once, on VideoToolbox's thread and in
    /// the order of the pictures; `Ok(None)` means the encoder skipped this one.
    pub fn submit(
        &mut self,
        picture: &CVPixelBuffer,
        capture_us: u64,
        force_keyframe: bool,
        done: impl Fn(Result<Option<Encoded>>) + Send + 'static,
    ) -> Result<()> {
        let t0 = Instant::now();
        let first = *self.first_us.get_or_insert(capture_us);
        // Timestamps must increase.
        let pts = (capture_us.saturating_sub(first) as i64).max(self.last_pts + 1);
        self.last_pts = pts;
        let handler = RcBlock::new(
            move |status: i32, _: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
                // SAFETY: VideoToolbox passes null or a sample buffer valid during the call.
                let frame = match (status, unsafe { sample.as_ref() }) {
                    (0, None) => Ok(None),
                    (0, Some(s)) => read_sample(s).map(|(data, keyframe)| {
                        let frame = EncodedFrame {
                            data,
                            keyframe,
                            capture_us,
                            encode_us: t0.elapsed().as_micros() as u32,
                        };
                        Some((frame, luma_mse(s)))
                    }),
                    (s, _) => Err(format!("VideoToolbox error {s}").into()),
                };
                done(frame);
            },
        );
        // SAFETY: the option has the documented type; VideoToolbox copies the block and
        // retains the picture.
        unsafe {
            let options = force_keyframe.then(|| {
                CFDictionary::from_slices(
                    &[kVTEncodeFrameOptionKey_ForceKeyFrame],
                    &[CFBoolean::new(true)],
                )
            });
            check(
                "encode",
                self.session.encode_frame_with_output_handler(
                    picture,
                    CMTime::new(pts, 1_000_000),
                    kCMTimeInvalid,
                    options.as_ref().map(|o| o.as_opaque()),
                    ptr::null_mut(),
                    RcBlock::as_ptr(&handler),
                ),
            )
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: nothing uses the session after this; all `done` callbacks have run when
        // complete_frames returns.
        unsafe {
            let status = self.session.complete_frames(kCMTimeInvalid);
            if status != 0 {
                warn!("encoder: finishing the last frames: error {status}");
            }
            self.session.invalidate();
        }
    }
}

/// A BGRA picture the encoder can read without a copy (backed by an IOSurface).
fn pixel_buffer(width: usize, height: usize) -> Result<CFRetained<CVPixelBuffer>> {
    let empty = CFDictionary::<CFString, CFType>::empty();
    // SAFETY: the attribute has the documented type; `out` outlives the call.
    unsafe {
        let attributes =
            CFDictionary::from_slices(&[kCVPixelBufferIOSurfacePropertiesKey], &[&*empty]);
        let mut out = ptr::null_mut();
        check(
            "allocate a picture",
            CVPixelBufferCreate(
                None,
                width,
                height,
                kCVPixelFormatType_32BGRA,
                Some(attributes.as_opaque()),
                NonNull::from(&mut out),
            ),
        )?;
        let out = NonNull::new(out).ok_or("allocate a picture: none returned")?;
        Ok(CFRetained::from_raw(out))
    }
}

/// The frame as Annex B (a keyframe with its SPS and PPS first), and whether it is a keyframe.
fn read_sample(sample: &CMSampleBuffer) -> Result<(Vec<u8>, bool)> {
    // SAFETY: the pointers given to CoreMedia outlive the calls; the parameter sets belong to
    // the format description, which outlives the copies.
    unsafe {
        let block = sample.data_buffer().ok_or("encoded frame without data")?;
        let mut avcc = vec![0u8; block.data_length()];
        let dst = NonNull::new(avcc.as_mut_ptr().cast::<c_void>()).ok_or("empty frame")?;
        check(
            "read encoded frame",
            block.copy_data_bytes(0, avcc.len(), dst),
        )?;

        let keyframe = !attachment_is_true(sample, kCMSampleAttachmentKey_NotSync);
        let mut out = Vec::with_capacity(avcc.len() + 64);
        if keyframe {
            let format = sample
                .format_description()
                .ok_or("keyframe without format")?;
            for i in 0..2 {
                let (mut set, mut len) = (ptr::null(), 0usize);
                check(
                    "read SPS/PPS",
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        &format,
                        i,
                        &mut set,
                        &mut len,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ),
                )?;
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(std::slice::from_raw_parts(set, len));
            }
        }
        annex_b(&avcc, &mut out)?;
        Ok((out, keyframe))
    }
}

/// Whether the sample's attachment `key` is true; absent means false.
fn attachment_is_true(sample: &CMSampleBuffer, key: &CFString) -> bool {
    attachment(sample, key)
        .and_then(|v| v.downcast::<CFBoolean>().ok())
        .is_some_and(|b| b.as_bool())
}

/// The (first) sample's attachment `key`.
pub fn attachment(sample: &CMSampleBuffer, key: &CFString) -> Option<CFRetained<CFType>> {
    // SAFETY: CoreMedia documents an array of dictionaries with CFString keys.
    unsafe {
        let all = sample.sample_attachments_array(false)?;
        let all = CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(all);
        all.get(0)?.get(key)
    }
}

/// The encoder's own measure of a frame's quality.
fn luma_mse(sample: &CMSampleBuffer) -> Option<f32> {
    // SAFETY: constant strings of VideoToolbox, which documents a dictionary of numbers with
    // CFString keys.
    unsafe {
        let metrics = attachment(sample, kVTSampleAttachmentKey_QualityMetrics)?
            .downcast::<CFDictionary>()
            .ok()?;
        CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(metrics)
            .get(kVTSampleAttachmentQualityMetricsKey_LumaMeanSquaredError)?
            .downcast::<CFNumber>()
            .ok()?
            .as_f32()
    }
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// VideoToolbox puts a 4-byte big-endian length before each NAL unit; the stream has start
/// codes instead.
fn annex_b(mut avcc: &[u8], out: &mut Vec<u8>) -> Result<()> {
    while !avcc.is_empty() {
        let (len, rest) = avcc.split_first_chunk::<4>().ok_or("cut NAL length")?;
        let len = u32::from_be_bytes(*len) as usize;
        if len == 0 || len > rest.len() {
            return Err(format!("bad NAL length {len} of {}", rest.len()).into());
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&rest[..len]);
        avcc = &rest[len..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_become_start_codes() {
        let mut out = Vec::new();
        annex_b(&[0, 0, 0, 2, 0x65, 7, 0, 0, 0, 1, 0x41], &mut out).unwrap();
        assert_eq!(out, [0, 0, 0, 1, 0x65, 7, 0, 0, 0, 1, 0x41]);
        assert!(annex_b(&[0, 0, 0, 3, 1], &mut out).is_err());
        assert!(annex_b(&[0, 0, 0, 0], &mut out).is_err());
        assert!(annex_b(&[0, 0], &mut out).is_err());
    }

    /// What refining relies on: the reported error is there and falls with repeats.
    #[test]
    fn repeats_refine_a_sudden_change() {
        let (w, h) = (1366usize, 768usize);
        let mut enc = Encoder::new(w as u16, h as u16).unwrap();
        let picture = pixel_buffer(w, h).unwrap();
        let mut seed = 1u32;
        // SAFETY: rows of at least `w` * 4 bytes while locked.
        unsafe {
            CVPixelBufferLockBaseAddress(&picture, CVPixelBufferLockFlags(0));
            let base = CVPixelBufferGetBaseAddress(&picture).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&picture);
            for (y, x) in (0..h).flat_map(|y| (0..w * 4).map(move |x| (y, x))) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *base.add(y * stride + x) = (x / 12 + y / 8) as u8 / 2 + (seed >> 27) as u8;
            }
            CVPixelBufferUnlockBaseAddress(&picture, CVPixelBufferLockFlags(0));
        }
        let (tx, rx) = mpsc::channel();
        let mse: Vec<f32> = (0..15u64)
            .map(|n| {
                let tx = tx.clone();
                enc.submit(&picture, 1_000 + n * 30_000, false, move |r| {
                    tx.send(r.unwrap().expect("a frame").1).unwrap();
                })
                .unwrap();
                rx.recv().unwrap().expect("VideoToolbox reports the error")
            })
            .collect();
        assert!(mse[14] < mse[0] / 2.0, "{mse:?}");
    }

    /// The limits of tegra_vde and of `annex`'s parser (needs a Mac with a hardware encoder).
    #[test]
    fn frames_are_what_the_surface_decodes() {
        let (w, h) = (1366usize, 768usize);
        let mut enc = Encoder::new(w as u16, h as u16).unwrap();
        for n in 0..6u64 {
            let picture: Vec<u8> = (0..w * h * 4)
                .map(|i| (i as u64 / 97 + n * 5) as u8)
                .collect();
            let f = enc
                .encode(&picture, w * 4, 1_000 + n * 16_667, n == 4)
                .unwrap()
                .expect("a frame for every picture");
            let nals: Vec<u8> = f
                .data
                .windows(5)
                .filter(|b| b[..4] == START_CODE)
                .map(|b| b[4] & 31)
                .filter(|t| *t != 6) // SEI: skipped by viewers
                .collect();
            if n == 0 || n == 4 {
                assert!(f.keyframe);
                assert_eq!(nals, [7, 8, 5], "SPS, PPS, one IDR slice");
                assert_eq!(f.data[5], 77, "Main profile");
            } else {
                assert!(!f.keyframe);
                assert_eq!(nals, [1], "one slice");
            }
        }
    }
}
