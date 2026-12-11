//! Hand-written uapi structs and ioctls: V4L2 (mplane, stateless H.264), media requests,
//! tegra-drm GEM. From the M0.3 spike `scratch/m0/vdec`. Layouts are for armv7 (32-bit
//! pointers, 8-byte-aligned u64); sizes are checked below.
#![allow(dead_code)]

#[cfg(target_pointer_width = "32")]
use std::mem::size_of;

pub const BUF_TYPE_CAPTURE_MPLANE: u32 = 9;
pub const BUF_TYPE_OUTPUT_MPLANE: u32 = 10;
pub const MEMORY_MMAP: u32 = 1;
pub const MEMORY_DMABUF: u32 = 4;
pub const BUF_FLAG_REQUEST_FD: u32 = 0x0080_0000;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
pub const PIX_FMT_H264_SLICE: u32 = fourcc(b"S264");
pub const PIX_FMT_YUV420M: u32 = fourcc(b"YM12");

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct PlanePixFormat {
    pub sizeimage: u32,
    pub bytesperline: u32,
    pub reserved: [u16; 6],
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct PixFormatMplane {
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    pub field: u32,
    pub colorspace: u32,
    pub plane_fmt: [PlanePixFormat; 8],
    pub num_planes: u8,
    pub flags: u8,
    pub ycbcr_enc: u8,
    pub quantization: u8,
    pub xfer_func: u8,
    pub reserved: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Format {
    pub type_: u32,
    pub pix_mp: PixFormatMplane,
    pub pad: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RequestBuffers {
    pub count: u32,
    pub type_: u32,
    pub memory: u32,
    pub capabilities: u32,
    pub flags: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Plane {
    pub bytesused: u32,
    pub length: u32,
    /// mem_offset (MMAP) or fd (DMABUF)
    pub m: u32,
    pub data_offset: u32,
    pub reserved: [u32; 11],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timecode {
    pub type_: u32,
    pub flags: u32,
    pub frames: u8,
    pub seconds: u8,
    pub minutes: u8,
    pub hours: u8,
    pub userbits: [u8; 4],
}

/// Native (time64) v4l2_buffer of a 32-bit kernel.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Buffer {
    pub index: u32,
    pub type_: u32,
    pub bytesused: u32,
    pub flags: u32,
    pub field: u32,
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub timecode: Timecode,
    pub sequence: u32,
    pub memory: u32,
    /// planes pointer for mplane
    pub m: usize,
    pub length: u32,
    pub reserved2: u32,
    pub request_fd: i32,
}

impl Buffer {
    pub fn new(type_: u32, memory: u32, index: u32, planes: &mut [Plane]) -> Self {
        Buffer {
            index,
            type_,
            bytesused: 0,
            flags: 0,
            field: 0,
            tv_sec: 0,
            tv_usec: 0,
            timecode: Timecode::default(),
            sequence: 0,
            memory,
            m: planes.as_mut_ptr() as usize,
            length: planes.len() as u32,
            reserved2: 0,
            request_fd: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ExportBuffer {
    pub type_: u32,
    pub index: u32,
    pub plane: u32,
    pub flags: u32,
    pub fd: i32,
    pub reserved: [u32; 11],
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct ExtControl {
    pub id: u32,
    pub size: u32,
    pub reserved2: u32,
    /// union value64 / ptr (pointer in the low 32 bits, little endian)
    pub ptr: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExtControls {
    pub which: u32,
    pub count: u32,
    pub error_idx: u32,
    pub request_fd: i32,
    pub reserved: u32,
    pub controls: usize,
}

pub const CTRL_CLASS_CODEC_STATELESS: u32 = 0x00a4_0000;
pub const CTRL_WHICH_REQUEST_VAL: u32 = 0x0f01_0000;
const STATELESS_BASE: u32 = CTRL_CLASS_CODEC_STATELESS | 0x900;
pub const CID_H264_DECODE_MODE: u32 = STATELESS_BASE;
pub const CID_H264_START_CODE: u32 = STATELESS_BASE + 1;
pub const CID_H264_SPS: u32 = STATELESS_BASE + 2;
pub const CID_H264_PPS: u32 = STATELESS_BASE + 3;
pub const CID_H264_DECODE_PARAMS: u32 = STATELESS_BASE + 7;

pub const SPS_FLAG_DELTA_PIC_ORDER_ALWAYS_ZERO: u32 = 0x04;
pub const SPS_FLAG_GAPS_IN_FRAME_NUM_VALUE_ALLOWED: u32 = 0x08;
pub const SPS_FLAG_FRAME_MBS_ONLY: u32 = 0x10;
pub const SPS_FLAG_DIRECT_8X8_INFERENCE: u32 = 0x40;

pub const PPS_FLAG_ENTROPY_CODING_MODE: u16 = 0x0001;
pub const PPS_FLAG_BOTTOM_FIELD_PIC_ORDER_IN_FRAME_PRESENT: u16 = 0x0002;
pub const PPS_FLAG_WEIGHTED_PRED: u16 = 0x0004;
pub const PPS_FLAG_DEBLOCKING_FILTER_CONTROL_PRESENT: u16 = 0x0008;
pub const PPS_FLAG_CONSTRAINED_INTRA_PRED: u16 = 0x0010;
pub const PPS_FLAG_REDUNDANT_PIC_CNT_PRESENT: u16 = 0x0020;

pub const DPB_ENTRY_FLAG_VALID: u32 = 0x01;
pub const DPB_ENTRY_FLAG_ACTIVE: u32 = 0x02;
pub const H264_FRAME_REF: u8 = 3;

pub const DECODE_PARAM_FLAG_IDR_PIC: u32 = 0x01;
pub const DECODE_PARAM_FLAG_PFRAME: u32 = 0x08;
pub const DECODE_PARAM_FLAG_BFRAME: u32 = 0x10;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CtrlSps {
    pub profile_idc: u8,
    pub constraint_set_flags: u8,
    pub level_idc: u8,
    pub seq_parameter_set_id: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_max_frame_num_minus4: u8,
    pub pic_order_cnt_type: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub max_num_ref_frames: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub offset_for_ref_frame: [i32; 255],
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub pic_width_in_mbs_minus1: u16,
    pub pic_height_in_map_units_minus1: u16,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CtrlPps {
    pub pic_parameter_set_id: u8,
    pub seq_parameter_set_id: u8,
    pub num_slice_groups_minus1: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub weighted_bipred_idc: u8,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub flags: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DpbEntry {
    pub reference_ts: u64,
    pub pic_num: u32,
    pub frame_num: u16,
    pub fields: u8,
    pub reserved: [u8; 5],
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CtrlDecodeParams {
    pub dpb: [DpbEntry; 16],
    pub nal_ref_idc: u16,
    pub frame_num: u16,
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    pub idr_pic_id: u16,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt0: i32,
    pub delta_pic_order_cnt1: i32,
    pub dec_ref_pic_marking_bit_size: u32,
    pub pic_order_cnt_bit_size: u32,
    pub slice_group_change_cycle: u32,
    pub reserved: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TegraGemCreate {
    pub size: u64,
    pub flags: u32,
    pub handle: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PrimeHandle {
    pub handle: u32,
    pub flags: u32,
    pub fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GemClose {
    pub handle: u32,
    pub pad: u32,
}

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<PixFormatMplane>() == 192);
    assert!(size_of::<Format>() == 204);
    assert!(size_of::<RequestBuffers>() == 20);
    assert!(size_of::<Plane>() == 60);
    assert!(size_of::<Buffer>() == 80);
    assert!(size_of::<ExportBuffer>() == 64);
    assert!(size_of::<ExtControl>() == 20);
    assert!(size_of::<ExtControls>() == 24);
    assert!(size_of::<CtrlSps>() == 1048);
    assert!(size_of::<CtrlPps>() == 12);
    assert!(size_of::<DpbEntry>() == 32);
    assert!(size_of::<CtrlDecodeParams>() == 560);
    assert!(size_of::<TegraGemCreate>() == 16);
    assert!(size_of::<PrimeHandle>() == 12);
};

nix::ioctl_readwrite!(vidioc_g_fmt, b'V', 4, Format);
nix::ioctl_readwrite!(vidioc_s_fmt, b'V', 5, Format);
nix::ioctl_readwrite!(vidioc_reqbufs, b'V', 8, RequestBuffers);
nix::ioctl_readwrite!(vidioc_querybuf, b'V', 9, Buffer);
nix::ioctl_readwrite!(vidioc_qbuf, b'V', 15, Buffer);
nix::ioctl_readwrite!(vidioc_expbuf, b'V', 16, ExportBuffer);
nix::ioctl_readwrite!(vidioc_dqbuf, b'V', 17, Buffer);
nix::ioctl_write_ptr!(vidioc_streamon, b'V', 18, i32);
nix::ioctl_write_ptr!(vidioc_streamoff, b'V', 19, i32);
nix::ioctl_readwrite!(vidioc_s_ext_ctrls, b'V', 72, ExtControls);

nix::ioctl_read!(media_ioc_request_alloc, b'|', 0x05, i32);
nix::ioctl_none!(media_request_ioc_queue, b'|', 0x80);
nix::ioctl_none!(media_request_ioc_reinit, b'|', 0x81);

nix::ioctl_readwrite!(drm_tegra_gem_create, b'd', 0x40, TegraGemCreate);
nix::ioctl_readwrite!(drm_prime_handle_to_fd, b'd', 0x2d, PrimeHandle);
nix::ioctl_write_ptr!(drm_gem_close, b'd', 0x09, GemClose);
