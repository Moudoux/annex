//! Minimal H.264 Annex B parsing: what tegra_vde needs (SPS/PPS fields, the slice header up
//! to the picture order count). The hardware parses the slices itself.
//!
//! Covers what annexd sends (PLAN 4.3): Main profile, CAVLC, frame_mbs_only, one slice group,
//! poc type 2 (0 too). No VUI, no High-profile extensions (tegra_vde has none). Ported from
//! the M0.3 spike `scratch/m0/vdec`, with errors instead of panics.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "H.264: {}", self.0)
    }
}

impl std::error::Error for Error {}

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;

pub struct Nal<'a> {
    pub ref_idc: u8,
    pub kind: u8,
    /// The whole NAL with its 1-byte header, without the start code, still with emulation
    /// prevention bytes.
    pub data: &'a [u8],
}

/// Splits an Annex B access unit at 00 00 01 / 00 00 00 01 start codes.
pub fn nals<'a>(buf: &'a [u8], out: &mut Vec<Nal<'a>>) {
    out.clear();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            if let Some(s) = start {
                push_nal(buf, s, i, out);
            }
            start = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        push_nal(buf, s, buf.len(), out);
    }
}

fn push_nal<'a>(buf: &'a [u8], s: usize, mut e: usize, out: &mut Vec<Nal<'a>>) {
    // A 4-byte start code (and trailing_zero_8bits) leave zeros on the previous NAL.
    while e > s && buf[e - 1] == 0 {
        e -= 1;
    }
    if e > s {
        out.push(Nal {
            ref_idc: (buf[s] >> 5) & 3,
            kind: buf[s] & 0x1f,
            data: &buf[s..e],
        });
    }
}

/// Bit reader over a NAL's payload, skipping emulation prevention bytes on the fly.
struct Bits<'a> {
    d: &'a [u8],
    /// Byte index of the next byte to load.
    i: usize,
    zeros: u8,
    cur: u8,
    /// Bits left in `cur`.
    left: u8,
    over: bool,
}

impl<'a> Bits<'a> {
    /// Over a NAL including its header byte (skipped).
    fn new(nal: &'a [u8]) -> Self {
        Self {
            d: nal,
            i: 1,
            zeros: 0,
            cur: 0,
            left: 0,
            over: false,
        }
    }

    fn bit(&mut self) -> u32 {
        if self.left == 0 {
            loop {
                let Some(&b) = self.d.get(self.i) else {
                    self.over = true;
                    return 0;
                };
                self.i += 1;
                if self.zeros >= 2 && b == 3 {
                    self.zeros = 0;
                    continue;
                }
                self.zeros = if b == 0 { self.zeros + 1 } else { 0 };
                self.cur = b;
                self.left = 8;
                break;
            }
        }
        self.left -= 1;
        u32::from((self.cur >> self.left) & 1)
    }

    fn u(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | self.bit())
    }

    fn flag(&mut self) -> bool {
        self.bit() == 1
    }

    fn ue(&mut self) -> Result<u32, Error> {
        let mut lz = 0;
        while self.bit() == 0 {
            lz += 1;
            if lz > 31 || self.over {
                return Err(Error("bad exp-Golomb code"));
            }
        }
        Ok(((1u64 << lz) - 1 + u64::from(self.u(lz))) as u32)
    }

    fn se(&mut self) -> Result<i32, Error> {
        let k = i64::from(self.ue()?);
        Ok((if k & 1 == 1 { (k + 1) / 2 } else { -(k / 2) }) as i32)
    }

    fn check(&self) -> Result<(), Error> {
        if self.over {
            Err(Error("truncated header"))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Sps {
    pub profile_idc: u8,
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub id: u8,
    pub log2_max_frame_num_minus4: u8,
    pub poc_type: u8,
    pub log2_max_poc_lsb_minus4: u8,
    pub delta_pic_order_always_zero: bool,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: Vec<i32>,
    pub max_num_ref_frames: u8,
    pub gaps_allowed: bool,
    pub width_mbs_minus1: u16,
    pub height_map_units_minus1: u16,
    pub frame_mbs_only: bool,
    pub direct_8x8: bool,
    /// left, right, top, bottom, in 2-pixel units (4:2:0)
    pub crop: [u32; 4],
}

impl Sps {
    pub fn coded_size(&self) -> (u32, u32) {
        (
            (u32::from(self.width_mbs_minus1) + 1) * 16,
            (u32::from(self.height_map_units_minus1) + 1) * 16,
        )
    }

    pub fn cropped_size(&self) -> (u32, u32) {
        let (w, h) = self.coded_size();
        let [l, r, t, b] = self.crop;
        (w.saturating_sub(2 * (l + r)), h.saturating_sub(2 * (t + b)))
    }
}

pub fn parse_sps(nal: &[u8]) -> Result<Sps, Error> {
    let mut b = Bits::new(nal);
    let mut s = Sps {
        profile_idc: b.u(8) as u8,
        constraint_flags: b.u(8) as u8,
        level_idc: b.u(8) as u8,
        ..Default::default()
    };
    s.id = b.ue()? as u8;
    if matches!(
        s.profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        return Err(Error(
            "High profiles are not supported (tegra_vde has none)",
        ));
    }
    s.log2_max_frame_num_minus4 = b.ue()? as u8;
    s.poc_type = b.ue()? as u8;
    match s.poc_type {
        0 => s.log2_max_poc_lsb_minus4 = b.ue()? as u8,
        1 => {
            s.delta_pic_order_always_zero = b.flag();
            s.offset_for_non_ref_pic = b.se()?;
            s.offset_for_top_to_bottom_field = b.se()?;
            let n = b.ue()?;
            if n > 255 {
                return Err(Error("too many ref frames in the POC cycle"));
            }
            s.offset_for_ref_frame = (0..n).map(|_| b.se()).collect::<Result<_, _>>()?;
        }
        2 => {}
        _ => return Err(Error("bad pic_order_cnt_type")),
    }
    s.max_num_ref_frames = b.ue()? as u8;
    s.gaps_allowed = b.flag();
    s.width_mbs_minus1 = b.ue()? as u16;
    s.height_map_units_minus1 = b.ue()? as u16;
    s.frame_mbs_only = b.flag();
    if !s.frame_mbs_only {
        return Err(Error("interlaced streams are not supported"));
    }
    s.direct_8x8 = b.flag();
    if b.flag() {
        s.crop = [b.ue()?, b.ue()?, b.ue()?, b.ue()?];
    }
    b.check()?;
    Ok(s)
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Pps {
    pub id: u8,
    pub sps_id: u8,
    pub entropy_coding_mode: bool,
    pub bottom_field_pic_order_present: bool,
    pub num_ref_idx_l0_default_minus1: u8,
    pub num_ref_idx_l1_default_minus1: u8,
    pub weighted_pred: bool,
    pub weighted_bipred_idc: u8,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub deblocking_filter_control_present: bool,
    pub constrained_intra_pred: bool,
    pub redundant_pic_cnt_present: bool,
}

pub fn parse_pps(nal: &[u8]) -> Result<Pps, Error> {
    let mut b = Bits::new(nal);
    let mut p = Pps {
        id: b.ue()? as u8,
        sps_id: b.ue()? as u8,
        ..Default::default()
    };
    p.entropy_coding_mode = b.flag();
    if p.entropy_coding_mode {
        return Err(Error("CABAC is not supported (tegra_vde has none)"));
    }
    p.bottom_field_pic_order_present = b.flag();
    if b.ue()? != 0 {
        return Err(Error("slice groups are not supported"));
    }
    p.num_ref_idx_l0_default_minus1 = b.ue()? as u8;
    p.num_ref_idx_l1_default_minus1 = b.ue()? as u8;
    p.weighted_pred = b.flag();
    p.weighted_bipred_idc = b.u(2) as u8;
    p.pic_init_qp_minus26 = b.se()? as i8;
    p.pic_init_qs_minus26 = b.se()? as i8;
    p.chroma_qp_index_offset = b.se()? as i8;
    p.deblocking_filter_control_present = b.flag();
    p.constrained_intra_pred = b.flag();
    p.redundant_pic_cnt_present = b.flag();
    b.check()?;
    Ok(p)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceHeader {
    pub first_mb: u32,
    /// 0 P, 1 B, 2 I, 3 SP, 4 SI
    pub slice_type: u8,
    pub pps_id: u8,
    pub frame_num: u16,
    pub idr_pic_id: u16,
    pub poc_lsb: u16,
    pub delta_poc_bottom: i32,
    pub delta_poc: [i32; 2],
}

pub fn parse_slice(nal: &[u8], idr: bool, sps: &Sps, pps: &Pps) -> Result<SliceHeader, Error> {
    let mut b = Bits::new(nal);
    let first_mb = b.ue()?;
    let slice_type = (b.ue()? % 5) as u8;
    let pps_id = b.ue()? as u8;
    let frame_num = b.u(u32::from(sps.log2_max_frame_num_minus4) + 4) as u16;
    let idr_pic_id = if idr { b.ue()? as u16 } else { 0 };
    let (mut poc_lsb, mut delta_poc_bottom, mut delta_poc) = (0, 0, [0, 0]);
    if sps.poc_type == 0 {
        poc_lsb = b.u(u32::from(sps.log2_max_poc_lsb_minus4) + 4) as u16;
        if pps.bottom_field_pic_order_present {
            delta_poc_bottom = b.se()?;
        }
    } else if sps.poc_type == 1 && !sps.delta_pic_order_always_zero {
        delta_poc[0] = b.se()?;
        if pps.bottom_field_pic_order_present {
            delta_poc[1] = b.se()?;
        }
    }
    b.check()?;
    Ok(SliceHeader {
        first_mb,
        slice_type,
        pps_id,
        frame_num,
        idr_pic_id,
        poc_lsb,
        delta_poc_bottom,
        delta_poc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPS and PPS as annexd's NVENC writes them (from `scratch/m1/motion.h264`'s first
    /// access unit): Main, level 4.2, poc type 2, 3 refs, 86x48 MBs cropped to 1366x768.
    /// Built here bit by bit, so the test doesn't need the file.
    struct W {
        bits: Vec<bool>,
    }

    impl W {
        fn u(&mut self, n: u32, v: u32) -> &mut Self {
            for i in (0..n).rev() {
                self.bits.push((v >> i) & 1 == 1);
            }
            self
        }
        fn ue(&mut self, v: u32) -> &mut Self {
            let x = v + 1;
            let n = 32 - x.leading_zeros();
            self.u(n - 1, 0).u(n, x)
        }
        fn se(&mut self, v: i32) -> &mut Self {
            self.ue(if v > 0 {
                2 * v as u32 - 1
            } else {
                (-2 * v) as u32
            })
        }
        /// NAL with header byte, rbsp trailing bits and emulation prevention.
        fn nal(&mut self, header: u8) -> Vec<u8> {
            self.bits.push(true);
            while !self.bits.len().is_multiple_of(8) {
                self.bits.push(false);
            }
            let raw: Vec<u8> = self
                .bits
                .chunks(8)
                .map(|c| c.iter().fold(0, |v, &b| (v << 1) | u8::from(b)))
                .collect();
            let mut out = vec![header];
            let mut zeros = 0;
            for b in raw {
                if zeros >= 2 && b <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                out.push(b);
            }
            out
        }
    }

    fn w() -> W {
        W { bits: Vec::new() }
    }

    fn sps_nal() -> Vec<u8> {
        w().u(8, 77)
            .u(8, 0)
            .u(8, 42)
            .ue(0) // id
            .ue(4) // log2_max_frame_num_minus4
            .ue(2) // poc type
            .ue(3) // refs
            .u(1, 0) // gaps
            .ue(85)
            .ue(47)
            .u(1, 1) // frame_mbs_only
            .u(1, 1) // direct_8x8
            .u(1, 1) // cropping
            .ue(0)
            .ue(5)
            .ue(0)
            .ue(0)
            .u(1, 0) // no VUI
            .nal(0x67)
    }

    fn pps_nal() -> Vec<u8> {
        w().ue(0)
            .ue(0)
            .u(1, 0) // CAVLC
            .u(1, 0)
            .ue(0) // slice groups
            .ue(2)
            .ue(0)
            .u(1, 0)
            .u(2, 0)
            .se(-3)
            .se(0)
            .se(0)
            .u(1, 1)
            .u(1, 0)
            .u(1, 0)
            .nal(0x68)
    }

    #[test]
    fn parses_annexd_headers() {
        let sps = parse_sps(&sps_nal()).unwrap();
        assert_eq!(sps.profile_idc, 77);
        assert_eq!(sps.level_idc, 42);
        assert_eq!(sps.poc_type, 2);
        assert_eq!(sps.max_num_ref_frames, 3);
        assert_eq!(sps.coded_size(), (1376, 768));
        assert_eq!(sps.cropped_size(), (1366, 768));
        let pps = parse_pps(&pps_nal()).unwrap();
        assert_eq!(pps.num_ref_idx_l0_default_minus1, 2);
        assert_eq!(pps.pic_init_qp_minus26, -3);
        assert!(pps.deblocking_filter_control_present);

        // A P slice: first_mb 0, type 5 (P, all), pps 0, frame_num 9 (8 bits).
        let slice = w().ue(0).ue(5).ue(0).u(8, 9).nal(0x41);
        let h = parse_slice(&slice, false, &sps, &pps).unwrap();
        assert_eq!((h.first_mb, h.slice_type, h.frame_num), (0, 0, 9));
        // IDR: type 7 (I, all), idr_pic_id 1.
        let idr = w().ue(0).ue(7).ue(0).u(8, 0).ue(1).nal(0x65);
        let h = parse_slice(&idr, true, &sps, &pps).unwrap();
        assert_eq!((h.slice_type, h.idr_pic_id), (2, 1));
    }

    #[test]
    fn rejects_cabac_and_truncation() {
        let cabac = w().ue(0).ue(0).u(1, 1).nal(0x68);
        assert!(parse_pps(&cabac).is_err());
        let sps = sps_nal();
        assert!(parse_sps(&sps[..6]).is_err());
    }

    #[test]
    fn splits_access_units() {
        let mut au = vec![0, 0, 0, 1];
        au.extend(sps_nal());
        au.extend([0, 0, 1]);
        au.extend(pps_nal());
        au.extend([0, 0, 0, 1, 0x65, 0x88, 0, 0, 3, 1, 0x80]);
        let mut v = Vec::new();
        nals(&au, &mut v);
        let kinds: Vec<u8> = v.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, [NAL_SPS, NAL_PPS, NAL_IDR]);
        assert_eq!(v[0].data, &sps_nal()[..]);
        assert_eq!(v[2].data, &[0x65, 0x88, 0, 0, 3, 1, 0x80]);
    }
}
