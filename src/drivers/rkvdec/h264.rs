//! H.264 (AVC) Constrained-Baseline IDR bitstream parser — pure no_std, no MMIO.
//! Reads headers only; the RKVDEC hardware decodes the slice data. See the spec
//! `docs/superpowers/specs/2026-06-16-rkvdec-h264-parser-design.md`.
#![allow(dead_code)]

/// MSB-first bit reader over RBSP bytes with Exp-Golomb helpers. Bounded: reads
/// past the end set `err` and return 0; callers check `had_error()`.
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    err: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit_pos: 0,
            err: false,
        }
    }
    pub fn had_error(&self) -> bool {
        self.err
    }
    pub fn bits_left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.bit_pos)
    }
    /// H.264 `more_rbsp_data()` (spec §7.2): true if bits remain before the
    /// `rbsp_stop_one_bit`. The stop bit is the last `1` in the RBSP (in
    /// MSB-first read order = the lowest set bit of the highest non-zero byte).
    pub fn more_rbsp_data(&self) -> bool {
        let total_bits = self.data.len() * 8;
        if self.bit_pos >= total_bits {
            return false;
        }
        // Highest non-zero byte holds the stop bit.
        let mut hb = None;
        for idx in (0..self.data.len()).rev() {
            if self.data[idx] != 0 {
                hb = Some(idx);
                break;
            }
        }
        let hb = match hb {
            Some(i) => i,
            None => return false, // no stop bit at all (malformed) → no data
        };
        // Lowest set bit (read last in MSB-first order) is the stop bit.
        let tz = self.data[hb].trailing_zeros() as usize; // 0..=7
        let stop_bit = hb * 8 + (7 - tz);
        self.bit_pos < stop_bit
    }
    /// Read a single bit (0/1). On overrun: set err, return 0.
    fn bit(&mut self) -> u32 {
        let byte = self.bit_pos / 8;
        if byte >= self.data.len() {
            self.err = true;
            return 0;
        }
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        ((self.data[byte] >> shift) & 1) as u32
    }
    /// Read `n` bits (n <= 32) MSB-first.
    pub fn u(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit();
        }
        v
    }
    pub fn flag(&mut self) -> bool {
        self.bit() != 0
    }
    /// Exp-Golomb unsigned: count leading zeros = `lz`, then read `lz` bits.
    pub fn ue(&mut self) -> u32 {
        let mut lz = 0u32;
        while self.bit() == 0 {
            // lz==31 is the legitimate max (codeNum up to 0xFFFFFFFE); a 32nd
            // leading zero is out of range. Stop at 31 so `1u32 << lz` (below)
            // can never overflow on a malformed bitstream.
            if self.err || lz >= 31 {
                self.err = true;
                return 0;
            }
            lz += 1;
        }
        if lz == 0 {
            return 0;
        }
        (1u32 << lz) - 1 + self.u(lz)
    }
    /// Exp-Golomb signed: 0->0, 1->1, 2->-1, 3->2, 4->-2, ...
    pub fn se(&mut self) -> i32 {
        let k = self.ue();
        let m = ((k + 1) / 2) as i32;
        if k & 1 == 1 {
            m
        } else {
            -m
        }
    }
}

// ---------------------------------------------------------------------------
// NAL layer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalInfo {
    pub nal_ref_idc: u8,
    pub nal_unit_type: u8,
    /// RBSP byte range within the caller's scratch buffer.
    pub start: usize,
    pub end: usize,
}

/// NAL unit types we care about.
pub const NAL_IDR_SLICE: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;

#[inline]
fn is_start_code(b: &[u8], p: usize) -> bool {
    p + 2 < b.len() && b[p] == 0 && b[p + 1] == 0 && b[p + 2] == 1
}

/// Split an Annex-B bitstream into NAL units, writing each unit's RBSP
/// (emulation-prevention bytes 00 00 03 -> 00 00 removed) into `scratch`.
/// Returns the count; `out[..count]` ranges point into `scratch`.
/// `scratch` must be >= annexb.len().
pub fn nal_units(annexb: &[u8], scratch: &mut [u8], out: &mut [NalInfo]) -> usize {
    let mut n = 0usize;
    let mut sp = 0usize; // scratch write cursor
    let mut i = 0usize;

    // Skip to the first start code.
    while i + 2 < annexb.len() && !is_start_code(annexb, i) {
        i += 1;
    }
    while i + 2 < annexb.len() && is_start_code(annexb, i) {
        let nal_start = i + 3;
        // Find the next start code (or EOF) = NAL end.
        let mut j = nal_start;
        while j + 2 < annexb.len() && !is_start_code(annexb, j) {
            j += 1;
        }
        let ne = if j + 2 < annexb.len() {
            // Trim Annex-B zero_byte padding preceding the next start code so a
            // four-byte `00 00 00 01` start code's leading zero(s) don't leak
            // into this NAL's RBSP (is_start_code only matches the `00 00 01`).
            let mut e = j;
            while e > nal_start && annexb[e - 1] == 0 {
                e -= 1;
            }
            e
        } else {
            annexb.len()
        };

        if nal_start < ne {
            let hdr = annexb[nal_start];
            let nal_ref_idc = (hdr >> 5) & 0x3;
            let nal_unit_type = hdr & 0x1f;
            // Copy payload (after the 1-byte NAL header) into scratch, removing
            // emulation-prevention bytes (00 00 03 -> 00 00).
            let rbsp_start = sp;
            let mut k = nal_start + 1;
            let mut zeros = 0u32;
            while k < ne {
                let b = annexb[k];
                if zeros >= 2 && b == 3 {
                    zeros = 0; // drop emulation_prevention_three_byte
                    k += 1;
                    continue;
                }
                if sp < scratch.len() {
                    scratch[sp] = b;
                    sp += 1;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                k += 1;
            }
            if n < out.len() {
                out[n] = NalInfo {
                    nal_ref_idc,
                    nal_unit_type,
                    start: rbsp_start,
                    end: sp,
                };
                n += 1;
            }
        }
        i = if j + 2 < annexb.len() {
            j
        } else {
            annexb.len()
        };
    }
    n
}

// ---------------------------------------------------------------------------
// Syntax structs + parsers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Sps {
    pub profile_idc: u8,
    pub level_idc: u8,
    pub seq_parameter_set_id: u32,
    pub constraint_set3_flag: bool,
    pub chroma_format_idc: u32,
    pub bit_depth_luma_minus8: u32,
    pub bit_depth_chroma_minus8: u32,
    pub qpprime_y_zero_transform_bypass_flag: bool,
    pub log2_max_frame_num: u32,
    pub pic_order_cnt_type: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    pub delta_pic_order_always_zero_flag: bool,
    pub max_num_ref_frames: u32,
    pub pic_width_in_mbs: u32,
    pub pic_height_in_map_units: u32,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Pps {
    pub pic_parameter_set_id: u32,
    pub seq_parameter_set_id: u32,
    pub entropy_coding_mode_flag: bool, // false = CAVLC
    pub bottom_field_pic_order_in_frame_present_flag: bool,
    pub num_ref_idx_l0_default_active_minus1: u32,
    pub num_ref_idx_l1_default_active_minus1: u32,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i32,
    pub pic_init_qs_minus26: i32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_filter_control_present_flag: bool,
    pub constrained_intra_pred_flag: bool,
    pub redundant_pic_cnt_present_flag: bool,
    pub transform_8x8_mode_flag: bool,
    pub pic_scaling_matrix_present_flag: bool,
    pub second_chroma_qp_index_offset: i32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SliceHeader {
    pub first_mb_in_slice: u32,
    pub slice_type: u32,
    pub pic_parameter_set_id: u32,
    pub frame_num: u32,
}

/// Parse SPS from an RBSP (excludes the NAL header byte). Baseline subset: the
/// high-profile branch (chroma/bit-depth/scaling) is only entered for the
/// high-profile `profile_idc` values, not baseline.
pub fn parse_sps(rbsp: &[u8]) -> Option<Sps> {
    let mut r = BitReader::new(rbsp);
    let mut s = Sps::default();
    s.profile_idc = r.u(8) as u8;
    let constraint_flags = r.u(8); // constraint_set0..5 + 2 reserved (MSB-first)
    s.constraint_set3_flag = (constraint_flags >> 4) & 1 == 1;
    s.level_idc = r.u(8) as u8;
    s.seq_parameter_set_id = r.ue();
    s.chroma_format_idc = 1; // 4:2:0 default for baseline
    let high = matches!(
        s.profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    );
    if high {
        s.chroma_format_idc = r.ue();
        if s.chroma_format_idc == 3 {
            let _separate_colour_plane = r.flag();
        }
        s.bit_depth_luma_minus8 = r.ue();
        s.bit_depth_chroma_minus8 = r.ue();
        s.qpprime_y_zero_transform_bypass_flag = r.flag();
        let seq_scaling = r.flag();
        if seq_scaling {
            return None; // scaling lists not supported in this baseline-first cut
        }
    }
    s.log2_max_frame_num = r.ue() + 4;
    s.pic_order_cnt_type = r.ue();
    if s.pic_order_cnt_type == 0 {
        s.log2_max_pic_order_cnt_lsb_minus4 = r.ue();
    } else if s.pic_order_cnt_type == 1 {
        s.delta_pic_order_always_zero_flag = r.flag();
        let _offset_for_non_ref = r.se();
        let _offset_for_top_to_bottom = r.se();
        let num_ref = r.ue();
        for _ in 0..num_ref {
            let _ = r.se();
        }
    }
    s.max_num_ref_frames = r.ue();
    let _gaps_in_frame_num = r.flag();
    s.pic_width_in_mbs = r.ue() + 1;
    s.pic_height_in_map_units = r.ue() + 1;
    s.frame_mbs_only_flag = r.flag();
    if !s.frame_mbs_only_flag {
        s.mb_adaptive_frame_field_flag = r.flag();
    }
    s.direct_8x8_inference_flag = r.flag();
    let frame_cropping = r.flag();
    let (mut cl, mut cr, mut ct, mut cb) = (0u32, 0u32, 0u32, 0u32);
    if frame_cropping {
        cl = r.ue();
        cr = r.ue();
        ct = r.ue();
        cb = r.ue();
    }
    if r.had_error() {
        return None;
    }
    // Crop units for 4:2:0 progressive: x=2, y=2*(2-frame_mbs_only).
    let crop_x = if s.chroma_format_idc == 0 { 1 } else { 2 };
    let crop_y =
        (if s.chroma_format_idc == 0 { 1 } else { 2 }) * (2 - s.frame_mbs_only_flag as u32);
    s.width = s.pic_width_in_mbs * 16 - crop_x * (cl + cr);
    s.height =
        (2 - s.frame_mbs_only_flag as u32) * s.pic_height_in_map_units * 16 - crop_y * (ct + cb);
    Some(s)
}

/// Parse a PPS RBSP. Constrained-Baseline subset: a single slice group only
/// (FMO → `None`) and no picture scaling matrix (→ `None`); the rest is parsed
/// in full so the priv-table PPS can be populated.
pub fn parse_pps(rbsp: &[u8]) -> Option<Pps> {
    let mut r = BitReader::new(rbsp);
    let mut p = Pps::default();
    p.pic_parameter_set_id = r.ue();
    p.seq_parameter_set_id = r.ue();
    p.entropy_coding_mode_flag = r.flag();
    p.bottom_field_pic_order_in_frame_present_flag = r.flag();
    let num_slice_groups_minus1 = r.ue();
    if num_slice_groups_minus1 > 0 {
        return None; // FMO / multiple slice groups out of scope
    }
    p.num_ref_idx_l0_default_active_minus1 = r.ue();
    p.num_ref_idx_l1_default_active_minus1 = r.ue();
    p.weighted_pred_flag = r.flag();
    p.weighted_bipred_idc = r.u(2);
    p.pic_init_qp_minus26 = r.se();
    p.pic_init_qs_minus26 = r.se();
    p.chroma_qp_index_offset = r.se();
    p.deblocking_filter_control_present_flag = r.flag();
    p.constrained_intra_pred_flag = r.flag();
    p.redundant_pic_cnt_present_flag = r.flag();
    // Optional trailing group (present iff more_rbsp_data). When absent,
    // second_chroma_qp_index_offset defaults to chroma_qp_index_offset.
    p.second_chroma_qp_index_offset = p.chroma_qp_index_offset;
    if r.more_rbsp_data() {
        p.transform_8x8_mode_flag = r.flag();
        p.pic_scaling_matrix_present_flag = r.flag();
        if p.pic_scaling_matrix_present_flag {
            return None; // picture scaling matrix out of scope
        }
        p.second_chroma_qp_index_offset = r.se();
    }
    if r.had_error() {
        return None;
    }
    Some(p)
}

/// Parse an IDR slice header (subset). `sps` provides log2_max_frame_num.
pub fn parse_slice_header(rbsp: &[u8], sps: &Sps) -> Option<SliceHeader> {
    let mut r = BitReader::new(rbsp);
    let mut h = SliceHeader::default();
    h.first_mb_in_slice = r.ue();
    h.slice_type = r.ue();
    h.pic_parameter_set_id = r.ue();
    h.frame_num = r.u(sps.log2_max_frame_num);
    if r.had_error() {
        return None;
    }
    Some(h)
}

#[derive(Debug, Clone, Copy)]
pub struct ParsedFrame {
    pub sps: Sps,
    pub pps: Pps,
    pub slice: SliceHeader,
    pub width: u32,
    pub height: u32,
    pub is_idr: bool,
    pub is_cavlc: bool,
}

/// Parse an Annex-B Constrained-Baseline IDR bitstream. `scratch` must be
/// >= `annexb.len()`. Returns None if SPS/PPS/IDR-slice missing, CABAC, or error.
pub fn parse(annexb: &[u8], scratch: &mut [u8]) -> Option<ParsedFrame> {
    let mut nals = [NalInfo {
        nal_ref_idc: 0,
        nal_unit_type: 0,
        start: 0,
        end: 0,
    }; 16];
    let n = nal_units(annexb, scratch, &mut nals);
    let mut sps: Option<Sps> = None;
    let mut pps: Option<Pps> = None;
    let mut idr: Option<NalInfo> = None;
    for ni in nals.iter().take(n) {
        match ni.nal_unit_type {
            NAL_SPS if sps.is_none() => sps = parse_sps(&scratch[ni.start..ni.end]),
            NAL_PPS if pps.is_none() => pps = parse_pps(&scratch[ni.start..ni.end]),
            NAL_IDR_SLICE if idr.is_none() => idr = Some(*ni),
            _ => {}
        }
    }
    let sps = sps?;
    let pps = pps?;
    if pps.entropy_coding_mode_flag {
        return None; // CABAC out of scope for 1a
    }
    let idr = idr?;
    let slice = parse_slice_header(&scratch[idr.start..idr.end], &sps)?;
    Some(ParsedFrame {
        sps,
        pps,
        slice,
        width: sps.width,
        height: sps.height,
        is_idr: true,
        is_cavlc: !pps.entropy_coding_mode_flag,
    })
}
