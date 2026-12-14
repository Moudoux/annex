//! H.264 decoding on tegra_vde through the V4L2 stateless (request) API (PLAN 4.4 (b)).
//!
//! Ported from the M0.3 spike `scratch/m0/vdec` (bit-exact against FFmpeg there). Every V4L2
//! buffer is a tegra-drm GEM buffer from `/dev/dri/renderD128`, imported as a DMABUF: the
//! driver's own MMAP buffers are cached and cost ~9 ms CPU per frame in cache maintenance,
//! DMABUF on both queues ~0.9 ms (M0.3). The bitstream buffer is written through a mapping
//! of its GEM buffer and must be at least 2 MiB (driver minimum). Capture is YM12 (3-plane
//! I420, pitches 1376/688/688, coded 1376x768); the planes stay in their dmabufs, which the
//! display will hand to the compositor (M3 step 2): no CPU pixel copies.
//!
//! One request per frame, decoded synchronously: queue, wait for the capture buffer
//! (~8 ms at p50 on the Surface, M0.3), well inside a frame period. The first keyframe's SPS
//! sets the formats and allocates the buffers.

pub mod h264;
mod sys;
pub mod worker;

use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Instant;

use nix::libc;
use sys::*;

pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

/// Bitstream buffer size: the driver's minimum, and the protocol's largest frame (PLAN 4.2).
const BITSTREAM_SIZE: usize = 2 << 20;
const OUTPUT_BUFFERS: usize = 2;
/// Capture buffers beyond the reference frames: the one being decoded, and the display's
/// (PLAN 4.4): rtshell holds up to ~3 (on screen, flip pending, committed), plus the frames
/// waiting for their vblank (mailbox now, the playout queue later). A buffer the display
/// holds is not decoded into until rtshell releases it.
const EXTRA_CAPTURE: usize = 8;
/// Reference frames there is always room for. The buffers outlive a session, and the next PC's
/// encoder may use more references than the first one's (macOS 1, NVENC 3).
const MIN_REFS: usize = 4;
const BUF_FLAG_ERROR: u32 = 0x40;

fn ck<T>(r: nix::Result<T>, what: &'static str) -> Result<T> {
    r.map_err(|e| format!("{what}: {e}").into())
}

/// A shared, writable or read-only mapping; unmapped on drop.
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

// The mapping is plain memory owned by this value.
unsafe impl Send for Mapping {}

impl Mapping {
    fn new(fd: RawFd, len: usize, prot: i32) -> Result<Self> {
        // SAFETY: a fresh shared mapping of a dmabuf we hold; no Rust references alias it.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
        if p == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()).into());
        }
        Ok(Self { ptr: p.cast(), len })
    }

    fn slice(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` readable bytes for our lifetime.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, mapped writable (bitstream buffers only).
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly what `new` mapped.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// A tegra-drm GEM buffer exported as a dmabuf (the dmabuf keeps the buffer alive).
fn gem_dmabuf(render: RawFd, size: u32) -> Result<OwnedFd> {
    let mut g = TegraGemCreate {
        size: u64::from(size),
        flags: 0,
        handle: 0,
    };
    // SAFETY: ioctls on the render node with correctly laid out argument structs.
    ck(
        unsafe { drm_tegra_gem_create(render, &mut g) },
        "TEGRA_GEM_CREATE",
    )?;
    let mut ph = PrimeHandle {
        handle: g.handle,
        flags: (libc::O_CLOEXEC | libc::O_RDWR) as u32,
        fd: -1,
    };
    // SAFETY: as above.
    let r = unsafe { drm_prime_handle_to_fd(render, &mut ph) };
    // SAFETY: as above; the dmabuf (if any) holds its own reference.
    let _ = unsafe {
        drm_gem_close(
            render,
            &GemClose {
                handle: g.handle,
                pad: 0,
            },
        )
    };
    ck(r, "PRIME_HANDLE_TO_FD")?;
    // SAFETY: the kernel just gave us this fd.
    Ok(unsafe { OwnedFd::from_raw_fd(ph.fd) })
}

/// One capture buffer: a dmabuf per plane (Y, U, V).
pub struct CaptureBuffer {
    pub planes: [OwnedFd; 3],
}

/// Capture layout, from the driver.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub coded: (u32, u32),
    /// The picture without the SPS crop (1366x768).
    pub visible: (u32, u32),
    pub pitches: [u32; 3],
    pub sizes: [u32; 3],
}

#[derive(Clone, Copy)]
struct Ref {
    ts_ns: u64,
    frame_num: u16,
    poc: i32,
    cap: usize,
}

struct Stream {
    sps: h264::Sps,
    c_sps: Box<CtrlSps>,
    c_pps: CtrlPps,
    pps: h264::Pps,
    layout: Layout,
    out: Vec<(OwnedFd, Mapping)>,
    caps: Vec<CaptureBuffer>,
    req: OwnedFd,
}

/// What one `decode` call did.
#[derive(Debug, Clone, Copy)]
pub struct Decoded {
    /// Capture buffer holding the picture.
    pub buffer: usize,
    /// The driver flagged the buffer as an error (the picture may be corrupt).
    pub error: bool,
    /// Queue -> capture buffer back, us.
    pub hw_us: u32,
}

pub struct Decoder {
    vdev: File,
    mdev: File,
    render: File,
    stream: Option<Stream>,
    dpb: Vec<Ref>,
    prev_fn: i32,
    fn_offset: i32,
    prev_poc_msb: i32,
    prev_poc_lsb: i32,
    next_out: usize,
    ts_counter: u64,
}

fn open_rw(path: &str) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open {path}: {e}").into())
}

impl Decoder {
    pub fn open() -> Result<Self> {
        Ok(Self {
            vdev: open_rw("/dev/video0")?,
            mdev: open_rw("/dev/media0")?,
            render: open_rw("/dev/dri/renderD128")?,
            stream: None,
            dpb: Vec::new(),
            prev_fn: 0,
            fn_offset: 0,
            prev_poc_msb: 0,
            prev_poc_lsb: 0,
            next_out: 0,
            ts_counter: 0,
        })
    }

    /// Whether a capture buffer is free to decode into: not a reference and not in `held`
    /// (bit `i` = buffer `i`, held by the display). True before the buffers exist.
    pub fn has_free(&self, held: u32) -> bool {
        self.stream.as_ref().is_none_or(|s| {
            (0..s.caps.len()).any(|c| held & (1 << c) == 0 && !self.dpb.iter().any(|r| r.cap == c))
        })
    }

    /// The capture buffers (duplicated dmabuf fds, per buffer Y/U/V) and their layout, once
    /// the first keyframe has set the decoder up.
    pub fn export(&self) -> Result<Option<(Layout, Vec<[OwnedFd; 3]>)>> {
        let Some(s) = self.stream.as_ref() else {
            return Ok(None);
        };
        let mut v = Vec::with_capacity(s.caps.len());
        for c in &s.caps {
            v.push([
                c.planes[0].try_clone()?,
                c.planes[1].try_clone()?,
                c.planes[2].try_clone()?,
            ]);
        }
        Ok(Some((s.layout, v)))
    }

    /// Decode one access unit (Annex B) synchronously into a capture buffer that is neither
    /// a reference nor in `held` (see [`Self::has_free`]). Returns `None` for an access unit
    /// without a picture, or a P-frame before the first keyframe.
    pub fn decode(&mut self, au: &[u8], held: u32) -> Result<Option<Decoded>> {
        let mut nals = Vec::with_capacity(8);
        h264::nals(au, &mut nals);
        let mut sps = None;
        let mut pps = None;
        for n in &nals {
            match n.kind {
                h264::NAL_SPS => sps = Some(h264::parse_sps(n.data)?),
                h264::NAL_PPS => pps = Some(h264::parse_pps(n.data)?),
                _ => {}
            }
        }
        if let (Some(sps), Some(pps)) = (sps, pps) {
            self.set_parameters(sps, pps)?;
        }
        let Some(s) = self.stream.as_mut() else {
            return Ok(None); // nothing decodable before the first SPS/PPS
        };

        // Slices: header from the first, data of all into the bitstream buffer.
        let mut first: Option<(h264::SliceHeader, u8, bool)> = None;
        let oi = self.next_out;
        let bs = s.out[oi].1.slice_mut();
        let mut len = 0usize;
        for n in &nals {
            if n.kind != h264::NAL_SLICE && n.kind != h264::NAL_IDR {
                continue;
            }
            let (nal, ref_idc) = (n.data, n.ref_idc);
            let idr = n.kind == h264::NAL_IDR;
            if first.is_none() {
                let h = h264::parse_slice(nal, idr, &s.sps, &s.pps)?;
                if h.first_mb != 0 {
                    return Err("first slice doesn't start at macroblock 0".into());
                }
                if h.slice_type == 1 {
                    return Err("B slices are not supported".into());
                }
                first = Some((h, ref_idc, idr));
            }
            if len + 3 + nal.len() > bs.len() {
                return Err("access unit larger than the bitstream buffer".into());
            }
            bs[len..len + 3].copy_from_slice(&[0, 0, 1]);
            bs[len + 3..len + 3 + nal.len()].copy_from_slice(nal);
            len += 3 + nal.len();
        }
        let Some((hdr, ref_idc, idr)) = first else {
            return Ok(None);
        };

        // Picture order count (types 0 and 2).
        let sps = &s.sps;
        let fnum = i32::from(hdr.frame_num);
        let max_frame_num = 1i32 << (sps.log2_max_frame_num_minus4 + 4);
        if idr {
            self.dpb.clear();
            self.prev_poc_msb = 0;
            self.prev_poc_lsb = 0;
            self.prev_fn = 0;
            self.fn_offset = 0;
        }
        let poc = match sps.poc_type {
            0 => {
                let max_lsb = 1i32 << (sps.log2_max_poc_lsb_minus4 + 4);
                let lsb = i32::from(hdr.poc_lsb);
                let (pm, pl) = (self.prev_poc_msb, self.prev_poc_lsb);
                let msb = if lsb < pl && pl - lsb >= max_lsb / 2 {
                    pm + max_lsb
                } else if lsb > pl && lsb - pl > max_lsb / 2 {
                    pm - max_lsb
                } else {
                    pm
                };
                if ref_idc != 0 {
                    self.prev_poc_msb = msb;
                    self.prev_poc_lsb = lsb;
                }
                msb + lsb
            }
            2 => {
                if !idr && self.prev_fn > fnum {
                    self.fn_offset += max_frame_num;
                }
                self.prev_fn = fnum;
                if idr {
                    0
                } else if ref_idc != 0 {
                    2 * (self.fn_offset + fnum)
                } else {
                    2 * (self.fn_offset + fnum) - 1
                }
            }
            _ => return Err("pic_order_cnt_type 1 is not supported".into()),
        };

        let mut dp = CtrlDecodeParams {
            nal_ref_idc: u16::from(ref_idc),
            frame_num: hdr.frame_num,
            top_field_order_cnt: poc,
            bottom_field_order_cnt: poc + hdr.delta_poc_bottom,
            idr_pic_id: hdr.idr_pic_id,
            pic_order_cnt_lsb: hdr.poc_lsb,
            delta_pic_order_cnt_bottom: hdr.delta_poc_bottom,
            delta_pic_order_cnt0: hdr.delta_poc[0],
            delta_pic_order_cnt1: hdr.delta_poc[1],
            ..Default::default()
        };
        if idr {
            dp.flags |= DECODE_PARAM_FLAG_IDR_PIC;
        }
        if matches!(hdr.slice_type, 0 | 3) {
            dp.flags |= DECODE_PARAM_FLAG_PFRAME;
        }
        for (e, r) in dp.dpb.iter_mut().zip(&self.dpb) {
            let wrap = if i32::from(r.frame_num) > fnum {
                i32::from(r.frame_num) - max_frame_num
            } else {
                i32::from(r.frame_num)
            };
            *e = DpbEntry {
                reference_ts: r.ts_ns,
                pic_num: wrap as u32,
                frame_num: r.frame_num,
                fields: H264_FRAME_REF,
                reserved: [0; 5],
                top_field_order_cnt: r.poc,
                bottom_field_order_cnt: r.poc,
                flags: DPB_ENTRY_FLAG_VALID | DPB_ENTRY_FLAG_ACTIVE,
            };
        }

        let vfd = self.vdev.as_raw_fd();
        let rfd = s.req.as_raw_fd();
        let mut ctrls = [
            ext_ctrl(CID_H264_SPS, &*s.c_sps),
            ext_ctrl(CID_H264_PPS, &s.c_pps),
            ext_ctrl(CID_H264_DECODE_PARAMS, &dp),
        ];
        let mut cs = ExtControls {
            which: CTRL_WHICH_REQUEST_VAL,
            count: ctrls.len() as u32,
            error_idx: 0,
            request_fd: rfd,
            reserved: 0,
            controls: ctrls.as_mut_ptr() as usize,
        };
        // SAFETY: the controls point at live structs of the sizes given.
        ck(unsafe { vidioc_s_ext_ctrls(vfd, &mut cs) }, "S_EXT_CTRLS")?;

        self.ts_counter += 1;
        let ts_us = self.ts_counter as i64;
        let ts_ns = self.ts_counter * 1000;
        let mut op = [Plane {
            bytesused: len as u32,
            length: BITSTREAM_SIZE as u32,
            m: s.out[oi].0.as_raw_fd() as u32,
            ..Default::default()
        }];
        let mut ob = Buffer::new(BUF_TYPE_OUTPUT_MPLANE, MEMORY_DMABUF, oi as u32, &mut op);
        ob.flags = BUF_FLAG_REQUEST_FD;
        ob.request_fd = rfd;
        ob.tv_sec = ts_us / 1_000_000;
        ob.tv_usec = ts_us % 1_000_000;
        // SAFETY: `ob.m` points at `op`, alive across the call.
        ck(unsafe { vidioc_qbuf(vfd, &mut ob) }, "QBUF output")?;

        // A capture buffer no reference frame lives in and the display doesn't hold; round
        // robin, so a released buffer rests a while.
        let ncap = s.caps.len();
        let ci = (0..ncap)
            .map(|k| (self.ts_counter as usize + k) % ncap)
            .find(|c| held & (1 << c) == 0 && !self.dpb.iter().any(|r| r.cap == *c))
            .ok_or("no free capture buffer")?;
        let mut cp = [Plane::default(); 3];
        for (p, (fd, sz)) in cp
            .iter_mut()
            .zip(s.caps[ci].planes.iter().zip(&s.layout.sizes))
        {
            p.m = fd.as_raw_fd() as u32;
            p.length = *sz;
        }
        let mut cb = Buffer::new(BUF_TYPE_CAPTURE_MPLANE, MEMORY_DMABUF, ci as u32, &mut cp);
        // SAFETY: as above.
        ck(unsafe { vidioc_qbuf(vfd, &mut cb) }, "QBUF capture")?;

        let t0 = Instant::now();
        // SAFETY: plain ioctls on the request fd.
        ck(unsafe { media_request_ioc_queue(rfd) }, "REQUEST_QUEUE")?;
        let mut cp = [Plane::default(); 3];
        let mut cb = Buffer::new(BUF_TYPE_CAPTURE_MPLANE, MEMORY_DMABUF, 0, &mut cp);
        // SAFETY: as above.
        ck(unsafe { vidioc_dqbuf(vfd, &mut cb) }, "DQBUF capture")?;
        let hw_us = t0.elapsed().as_micros() as u32;
        let mut op = [Plane::default()];
        let mut ob = Buffer::new(BUF_TYPE_OUTPUT_MPLANE, MEMORY_DMABUF, 0, &mut op);
        // SAFETY: as above.
        ck(unsafe { vidioc_dqbuf(vfd, &mut ob) }, "DQBUF output")?;
        // SAFETY: as above.
        ck(unsafe { media_request_ioc_reinit(rfd) }, "REQUEST_REINIT")?;
        if cb.index as usize != ci {
            return Err(format!("capture buffer {} came back, expected {ci}", cb.index).into());
        }
        self.next_out = (oi + 1) % OUTPUT_BUFFERS;

        if ref_idc != 0 {
            self.dpb.push(Ref {
                ts_ns,
                frame_num: hdr.frame_num,
                poc,
                cap: ci,
            });
            if self.dpb.len() > usize::from(sps.max_num_ref_frames.max(1)) {
                self.dpb.remove(0);
            }
        }
        Ok(Some(Decoded {
            buffer: ci,
            error: cb.flags & BUF_FLAG_ERROR != 0,
            hw_us,
        }))
    }

    /// New SPS/PPS (each keyframe carries them): sets up the device the first time; later
    /// only the controls change. A change of picture size isn't supported (annexd's is
    /// fixed).
    fn set_parameters(&mut self, sps: h264::Sps, pps: h264::Pps) -> Result<()> {
        let c_sps = Box::new(ctrl_sps(&sps));
        let c_pps = ctrl_pps(&pps);
        if let Some(s) = self.stream.as_mut() {
            if s.sps.coded_size() != sps.coded_size() || s.sps.crop != sps.crop {
                return Err("the stream changed its picture size".into());
            }
            if usize::from(sps.max_num_ref_frames) > s.caps.len() - EXTRA_CAPTURE {
                return Err("the stream needs more reference frames".into());
            }
            s.sps = sps;
            s.pps = pps;
            s.c_sps = c_sps;
            s.c_pps = c_pps;
            return Ok(());
        }
        self.stream = Some(self.setup(sps, pps, c_sps, c_pps)?);
        Ok(())
    }

    fn setup(
        &mut self,
        sps: h264::Sps,
        pps: h264::Pps,
        c_sps: Box<CtrlSps>,
        c_pps: CtrlPps,
    ) -> Result<Stream> {
        let vfd = self.vdev.as_raw_fd();
        let (cw, ch) = sps.coded_size();

        let mut fmt = Format {
            type_: BUF_TYPE_OUTPUT_MPLANE,
            pix_mp: PixFormatMplane::default(),
            pad: [0; 8],
        };
        fmt.pix_mp.width = cw;
        fmt.pix_mp.height = ch;
        fmt.pix_mp.pixelformat = PIX_FMT_H264_SLICE;
        fmt.pix_mp.num_planes = 1;
        fmt.pix_mp.plane_fmt[0].sizeimage = BITSTREAM_SIZE as u32;
        // SAFETY: format struct of the right layout.
        ck(unsafe { vidioc_s_fmt(vfd, &mut fmt) }, "S_FMT output")?;

        // Frame-based, Annex B: best effort (the driver's defaults are the same).
        for id in [CID_H264_DECODE_MODE, CID_H264_START_CODE] {
            let mut c = [ExtControl {
                id,
                size: 0,
                reserved2: 0,
                ptr: 1,
            }];
            let mut cs = ExtControls {
                which: CTRL_CLASS_CODEC_STATELESS,
                count: 1,
                error_idx: 0,
                request_fd: 0,
                reserved: 0,
                controls: c.as_mut_ptr() as usize,
            };
            // SAFETY: as above.
            if let Err(e) = unsafe { vidioc_s_ext_ctrls(vfd, &mut cs) } {
                tracing::debug!("control {id:#x}: {e}");
            }
        }
        // The SPS first (outside a request), so the driver knows the capture size.
        let mut c = [ext_ctrl(CID_H264_SPS, &*c_sps)];
        let mut cs = ExtControls {
            which: CTRL_CLASS_CODEC_STATELESS,
            count: 1,
            error_idx: 0,
            request_fd: 0,
            reserved: 0,
            controls: c.as_mut_ptr() as usize,
        };
        // SAFETY: as above.
        ck(
            unsafe { vidioc_s_ext_ctrls(vfd, &mut cs) },
            "S_EXT_CTRLS SPS",
        )?;

        let mut cfmt = Format {
            type_: BUF_TYPE_CAPTURE_MPLANE,
            pix_mp: PixFormatMplane::default(),
            pad: [0; 8],
        };
        // SAFETY: as above.
        ck(unsafe { vidioc_g_fmt(vfd, &mut cfmt) }, "G_FMT capture")?;
        cfmt.pix_mp.pixelformat = PIX_FMT_YUV420M;
        // SAFETY: as above.
        ck(unsafe { vidioc_s_fmt(vfd, &mut cfmt) }, "S_FMT capture")?;
        let pm = cfmt.pix_mp;
        let (np, pf, pixfmt) = (pm.num_planes, pm.plane_fmt, pm.pixelformat);
        if np != 3 || pixfmt != PIX_FMT_YUV420M {
            return Err(format!(
                "capture format {} with {np} planes, expected YM12 with 3",
                String::from_utf8_lossy(&pixfmt.to_le_bytes())
            )
            .into());
        }
        let layout = Layout {
            coded: (pm.width, pm.height),
            visible: sps.cropped_size(),
            pitches: [0, 1, 2].map(|i| pf[i].bytesperline),
            sizes: [0, 1, 2].map(|i| pf[i].sizeimage),
        };
        tracing::info!(
            "decoder: {}x{} YM12 (visible {}x{}), pitches {:?}, profile {} level {}, {} refs",
            layout.coded.0,
            layout.coded.1,
            layout.visible.0,
            layout.visible.1,
            layout.pitches,
            sps.profile_idc,
            sps.level_idc,
            sps.max_num_ref_frames
        );

        let rfd = self.render.as_raw_fd();
        let mut rb = RequestBuffers {
            count: OUTPUT_BUFFERS as u32,
            type_: BUF_TYPE_OUTPUT_MPLANE,
            memory: MEMORY_DMABUF,
            ..Default::default()
        };
        // SAFETY: as above.
        ck(unsafe { vidioc_reqbufs(vfd, &mut rb) }, "REQBUFS output")?;
        let mut out = Vec::new();
        for _ in 0..OUTPUT_BUFFERS {
            let fd = gem_dmabuf(rfd, BITSTREAM_SIZE as u32)?;
            let map = Mapping::new(
                fd.as_raw_fd(),
                BITSTREAM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
            )?;
            out.push((fd, map));
        }

        let ncap = usize::from(sps.max_num_ref_frames).max(MIN_REFS) + EXTRA_CAPTURE;
        if ncap > 32 {
            return Err(format!("{ncap} capture buffers: the display's mask holds 32").into());
        }
        let mut rb = RequestBuffers {
            count: ncap as u32,
            type_: BUF_TYPE_CAPTURE_MPLANE,
            memory: MEMORY_DMABUF,
            ..Default::default()
        };
        // SAFETY: as above.
        ck(unsafe { vidioc_reqbufs(vfd, &mut rb) }, "REQBUFS capture")?;
        if rb.count as usize != ncap {
            return Err(format!("driver gave {} capture buffers, asked {ncap}", rb.count).into());
        }
        let mut caps = Vec::with_capacity(ncap);
        for _ in 0..ncap {
            caps.push(CaptureBuffer {
                planes: [
                    gem_dmabuf(rfd, layout.sizes[0])?,
                    gem_dmabuf(rfd, layout.sizes[1])?,
                    gem_dmabuf(rfd, layout.sizes[2])?,
                ],
            });
        }

        for t in [BUF_TYPE_OUTPUT_MPLANE, BUF_TYPE_CAPTURE_MPLANE] {
            // SAFETY: as above.
            ck(unsafe { vidioc_streamon(vfd, &(t as i32)) }, "STREAMON")?;
        }
        let mut req_fd: i32 = -1;
        // SAFETY: as above.
        ck(
            unsafe { media_ioc_request_alloc(self.mdev.as_raw_fd(), &mut req_fd) },
            "REQUEST_ALLOC",
        )?;
        // SAFETY: the kernel just gave us this fd.
        let req = unsafe { OwnedFd::from_raw_fd(req_fd) };
        Ok(Stream {
            sps,
            c_sps,
            c_pps,
            pps,
            layout,
            out,
            caps,
            req,
        })
    }

    /// The visible picture of capture buffer `i` as tight I420 (Y, U, V planes without
    /// padding), read through a CPU mapping: slow (uncached), for `--verify` only.
    pub fn read_i420(&self, i: usize, out: &mut Vec<u8>) -> Result<()> {
        let s = self.stream.as_ref().ok_or("decoder not set up")?;
        let (w, h) = (s.layout.visible.0 as usize, s.layout.visible.1 as usize);
        out.clear();
        for (p, (pw, ph)) in [(w, h), (w / 2, h / 2), (w / 2, h / 2)]
            .into_iter()
            .enumerate()
        {
            let size = s.layout.sizes[p] as usize;
            let map = Mapping::new(s.caps[i].planes[p].as_raw_fd(), size, libc::PROT_READ)?;
            let pitch = s.layout.pitches[p] as usize;
            let d = map.slice();
            for y in 0..ph {
                out.extend_from_slice(&d[y * pitch..y * pitch + pw]);
            }
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if self.stream.is_some() {
            let vfd = self.vdev.as_raw_fd();
            for t in [BUF_TYPE_OUTPUT_MPLANE, BUF_TYPE_CAPTURE_MPLANE] {
                // SAFETY: as above.
                let _ = unsafe { vidioc_streamoff(vfd, &(t as i32)) };
            }
        }
    }
}

fn ext_ctrl<T>(id: u32, v: &T) -> ExtControl {
    ExtControl {
        id,
        size: std::mem::size_of::<T>() as u32,
        reserved2: 0,
        ptr: v as *const T as usize as u64,
    }
}

fn ctrl_sps(sps: &h264::Sps) -> CtrlSps {
    let mut c = CtrlSps {
        profile_idc: sps.profile_idc,
        constraint_set_flags: sps.constraint_flags,
        level_idc: sps.level_idc,
        seq_parameter_set_id: sps.id,
        chroma_format_idc: 1,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
        log2_max_frame_num_minus4: sps.log2_max_frame_num_minus4,
        pic_order_cnt_type: sps.poc_type,
        log2_max_pic_order_cnt_lsb_minus4: sps.log2_max_poc_lsb_minus4,
        max_num_ref_frames: sps.max_num_ref_frames,
        num_ref_frames_in_pic_order_cnt_cycle: sps.offset_for_ref_frame.len() as u8,
        offset_for_ref_frame: [0; 255],
        offset_for_non_ref_pic: sps.offset_for_non_ref_pic,
        offset_for_top_to_bottom_field: sps.offset_for_top_to_bottom_field,
        pic_width_in_mbs_minus1: sps.width_mbs_minus1,
        pic_height_in_map_units_minus1: sps.height_map_units_minus1,
        flags: 0,
    };
    for (d, s) in c
        .offset_for_ref_frame
        .iter_mut()
        .zip(&sps.offset_for_ref_frame)
    {
        *d = *s;
    }
    for (on, f) in [
        (
            sps.delta_pic_order_always_zero,
            SPS_FLAG_DELTA_PIC_ORDER_ALWAYS_ZERO,
        ),
        (sps.gaps_allowed, SPS_FLAG_GAPS_IN_FRAME_NUM_VALUE_ALLOWED),
        (sps.frame_mbs_only, SPS_FLAG_FRAME_MBS_ONLY),
        (sps.direct_8x8, SPS_FLAG_DIRECT_8X8_INFERENCE),
    ] {
        if on {
            c.flags |= f;
        }
    }
    c
}

fn ctrl_pps(pps: &h264::Pps) -> CtrlPps {
    let mut c = CtrlPps {
        pic_parameter_set_id: pps.id,
        seq_parameter_set_id: pps.sps_id,
        num_slice_groups_minus1: 0,
        num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_minus1,
        num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_minus1,
        weighted_bipred_idc: pps.weighted_bipred_idc,
        pic_init_qp_minus26: pps.pic_init_qp_minus26,
        pic_init_qs_minus26: pps.pic_init_qs_minus26,
        chroma_qp_index_offset: pps.chroma_qp_index_offset,
        second_chroma_qp_index_offset: pps.chroma_qp_index_offset,
        flags: 0,
    };
    for (on, f) in [
        (pps.entropy_coding_mode, PPS_FLAG_ENTROPY_CODING_MODE),
        (
            pps.bottom_field_pic_order_present,
            PPS_FLAG_BOTTOM_FIELD_PIC_ORDER_IN_FRAME_PRESENT,
        ),
        (pps.weighted_pred, PPS_FLAG_WEIGHTED_PRED),
        (
            pps.deblocking_filter_control_present,
            PPS_FLAG_DEBLOCKING_FILTER_CONTROL_PRESENT,
        ),
        (pps.constrained_intra_pred, PPS_FLAG_CONSTRAINED_INTRA_PRED),
        (
            pps.redundant_pic_cnt_present,
            PPS_FLAG_REDUNDANT_PIC_CNT_PRESENT,
        ),
    ] {
        if on {
            c.flags |= f;
        }
    }
    c
}
