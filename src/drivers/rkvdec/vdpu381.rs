//! RKVDEC2 (VDPU381) H.264 register image — pure no_std, no MMIO.
//!
//! The hardware decode state lives in two places (mainline rkvdec-vdpu381-*):
//!  1. five MMIO register blocks, memcpy'd (ascending 32-bit writes) to fixed
//!     offsets, then a single DEC_E strobe (this file builds those blocks);
//!  2. a DMA "priv table" (SPS/PPS bitfields + CABAC table + scaling + RPS)
//!     pointed to by an address register (built in a later chunk).
//!
//! This module builds the register-block image + the syntax/geometry fields for
//! a single Constrained-Baseline IDR. Address fields are zero here and filled at
//! submit time (1c). Spec: docs/superpowers/specs/2026-06-16-rkvdec-vdpu381-register-image-design.md
#![allow(dead_code)]

use super::cabac;
use super::h264;

// --- block sizes (u32 words) and their byte offsets in the register window ---
pub const COMMON_WORDS: usize = 25; // reg008..reg032
pub const H264_PARAMS_WORDS: usize = 49; // reg064..reg112
pub const COMMON_ADDR_WORDS: usize = 15; // reg128..reg142
                                         // 38, NOT 40: reserved_160 + reg161 + reserved_162 + reg163 + ref_base[16] +
                                         // scanlist + colmv_base[16] + cabactbl. The ref_base/colmv_base arrays are [16]
                                         // (the reg164_180 / reg182_198 field names imply 17 but the structs declare 16),
                                         // so sizeof(rkvdec_vdpu381_regs_h26x_addr) == 152 B. mainline memcpys exactly
                                         // this many words to 0x280. Verified vs a compiled C reference.
pub const H26X_ADDR_WORDS: usize = 38;
pub const POC_HIGHBIT_WORDS: usize = 5; // reg200..reg204

pub const OFFSET_COMMON: usize = 0x020; // reg008 (word 8)
pub const OFFSET_H264_PARAMS: usize = 0x100; // reg064
pub const OFFSET_COMMON_ADDR: usize = 0x200; // reg128
pub const OFFSET_H26X_ADDR: usize = 0x280; // reg160
pub const OFFSET_POC_HIGHBIT: usize = 0x320; // reg200

// --- trigger + completion (mainline rkvdec-vdpu381-regs.h / rkvdec.c) ---
pub const REG_DEC_E: usize = 0x028; // write DEC_E_BIT to start
pub const DEC_E_BIT: u32 = 1;
pub const REG_STA_INT: usize = 0x380; // read status, write 0 to ack
pub const STA_INT_DEC_RDY: u32 = 1 << 2; // success
pub const STA_INT_ERROR: u32 = 1 << 4;
pub const STA_INT_TIMEOUT: u32 = 1 << 5;
pub const STA_INT_SOFTRESET: u32 = 1 << 9;

pub const VDPU381_MODE_H264: u32 = 1;

/// Word index within the `common` block for register `reg0NN` (reg008 = word 0).
#[inline]
const fn cw(reg: usize) -> usize {
    reg - 8
}

/// The five register-block images. Each is a flat array of 32-bit words written
/// (ascending) to the matching `OFFSET_*` in the RKVDEC register window.
#[derive(Clone)]
pub struct Vdpu381Image {
    pub common: [u32; COMMON_WORDS],
    pub h264_params: [u32; H264_PARAMS_WORDS],
    pub common_addr: [u32; COMMON_ADDR_WORDS],
    pub h26x_addr: [u32; H26X_ADDR_WORDS],
    pub poc_highbit: [u32; POC_HIGHBIT_WORDS],
}

impl Default for Vdpu381Image {
    fn default() -> Self {
        Self {
            common: [0; COMMON_WORDS],
            h264_params: [0; H264_PARAMS_WORDS],
            common_addr: [0; COMMON_ADDR_WORDS],
            h26x_addr: [0; H26X_ADDR_WORDS],
            poc_highbit: [0; POC_HIGHBIT_WORDS],
        }
    }
}

/// Aligned output geometry (MB-aligned). `bytesperline` = luma row stride in
/// bytes (= aligned width for 8-bit NV12 luma); `height_px` = aligned height.
#[derive(Clone, Copy)]
pub struct FrameGeom {
    pub bytesperline: u32,
    pub height_px: u32,
}

/// Build the register-block image for one Constrained-Baseline IDR. Sets only the
/// `common` block's syntax/geometry/control words (the rest of the image — h264
/// ref params, POC, and all address registers — stays zero; addresses are filled
/// at submit time in 1c). `stream_len_bytes` = bitstream payload length.
///
/// Field map (mainline rkvdec-vdpu381-h264.c; reg0NN = common[reg-8]):
///  reg009 dec_mode=H264; reg011 clkgate_e|timeout_e|buf_empty_en|pix_range_det_e
///  (NOT irq_dis, so the IRQ fires); reg012 scanlist_addr_valid_en; reg013
///  cur_pic_is_idr; reg016 stream_len; reg017 slice_num=0x3fff; reg018/019
///  y/uv_hor_virstride=bytesperline/16; reg020 y_virstride=bytesperline*h/16;
///  reg026 block_gating_en; reg032 timeout=0xefffff.
pub fn build_idr_image(geom: FrameGeom, stream_len_bytes: u32) -> Vdpu381Image {
    let mut img = Vdpu381Image::default();
    let c = &mut img.common;
    c[cw(9)] = VDPU381_MODE_H264;
    // reg011 important_en (verbatim regs.h bit order): dec_clkgate_e(1) |
    // dec_timeout_e(5) | buf_empty_en(6) | pix_range_det_e(24). NOT dec_irq_dis(4).
    c[cw(11)] = (1 << 1) | (1 << 5) | (1 << 6) | (1 << 24);
    // reg012 secondary_en: scanlist_addr_valid_en (bit8)
    c[cw(12)] = 1 << 8;
    // reg013 en_mode_set: cur_pic_is_idr (bit24, verbatim regs.h)
    c[cw(13)] = 1 << 24;
    // reg016 stream_len (full u32, bytes)
    c[cw(16)] = stream_len_bytes;
    // reg017 slice_num[24:0] = MAX_SLICE_NUMBER
    c[cw(17)] = 0x3fff;
    // reg018/019 y/uv hor virstride[15:0] = bytesperline/16
    c[cw(18)] = (geom.bytesperline / 16) & 0xFFFF;
    c[cw(19)] = (geom.bytesperline / 16) & 0xFFFF;
    // reg020 y_virstride[27:0] = bytesperline*height/16
    c[cw(20)] = (geom.bytesperline.wrapping_mul(geom.height_px) / 16) & 0x0FFF_FFFF;
    // reg026 block_gating_en: inter,filterd,strmd,mcp,dec_ctrl,intra,mc,transd,
    //   sram,cru,reg_cfg_gating (busifd left 0)
    c[cw(26)] = (1 << 0)
        | (1 << 1)
        | (1 << 2)
        | (1 << 3)
        | (1 << 8)
        | (1 << 9)
        | (1 << 10)
        | (1 << 11)
        | (1 << 16)
        | (1 << 17)
        | (1 << 31);
    // reg032 timeout_threshold (<1080p)
    c[cw(32)] = 0x00ef_ffff;
    img
}

/// RCB (row/col cache) scratch buffer sizes in bytes for a `w_px`x`h_px` frame,
/// per mainline rkvdec-rcb.c `vdpu381_rcb_sizes` multipliers. Index 0..9 maps to
/// the `rcb_base[0..9]` address registers (1c allocates these DRAM buffers).
pub fn rcb_sizes(w_px: u32, h_px: u32) -> [u32; 10] {
    let w = w_px;
    let h = h_px;
    [
        6 * w,  // 0 intra row
        1 * w,  // 1 transd row
        1 * h,  // 2 transd col
        3 * w,  // 3 stream-d row
        6 * w,  // 4 inter row
        3 * h,  // 5 inter col
        22 * w, // 6 dblk row
        6 * w,  // 7 sao row
        11 * w, // 8 fbc row
        67 * h, // 9 filt col
    ]
}

// ---------------------------------------------------------------------------
// DMA priv-table layout (mainline `struct rkvdec_h264_priv_tbl`):
//   cabac_table[4][464][2] ++ scaling_list ++ param_set[256] ++ rps
// Sizes/offsets are verified against a compiled C reference of the verbatim
// structs (host test `test_rkvdec_vdpu381_priv_table_offsets`). The struct is
// NOT __packed but every member has alignment 1, so offsets are cumulative.
// ---------------------------------------------------------------------------

/// `s8 cabac_table[4][464][2]` size in bytes (copied unconditionally, even CAVLC).
pub const PRIV_CABAC_TABLE_BYTES: usize = 4 * 464 * 2; // 3712
/// `struct rkvdec_h264_scaling_list` = 4x4[6][16] + 8x8[6][64] + padding[128].
pub const PRIV_SCALING_LIST_BYTES: usize = 6 * 16 + 6 * 64 + 128; // 608
/// One `struct rkvdec_sps_pps` (sps 32 + pps 16).
pub const PRIV_PARAM_SET_ENTRY_BYTES: usize = 48;
/// HW indexes `param_set[256]` by pps_id.
pub const PRIV_PARAM_SET_COUNT: usize = 256;
/// `struct rkvdec_rps` (frame_num[16] + reserved0 + entries[12] + reserved1[66]).
pub const PRIV_RPS_BYTES: usize = 2 * 16 + 4 + 12 * 7 + 4 * 66; // 384

pub const PRIV_OFFSET_CABAC: usize = 0; // reg199_cabactbl_base
pub const PRIV_OFFSET_SCALING_LIST: usize = PRIV_OFFSET_CABAC + PRIV_CABAC_TABLE_BYTES; // 3712, reg181
pub const PRIV_OFFSET_PARAM_SET: usize = PRIV_OFFSET_SCALING_LIST + PRIV_SCALING_LIST_BYTES; // 4320, reg161
pub const PRIV_OFFSET_RPS: usize =
    PRIV_OFFSET_PARAM_SET + PRIV_PARAM_SET_ENTRY_BYTES * PRIV_PARAM_SET_COUNT; // 16608, reg163
pub const PRIV_TABLE_BYTES: usize = PRIV_OFFSET_RPS + PRIV_RPS_BYTES; // 16992

/// Decode-output DMA buffer layout: the HW writes the NV12 frame then a
/// collocated-MV (colmv) tail into one buffer; `colmv_offset == nv12_size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeOutputLayout {
    pub nv12_size: u32,    // NV12 luma+chroma plane bytes (== colmv_offset)
    pub colmv_offset: u32, // byte offset to the colmv tail within the buffer
    pub colmv_size: u32,   // colmv (collocated MV) scratch bytes
    pub total_size: u32,   // full decode-output DMA buffer size to allocate
}

/// Compute the decode-output buffer layout for an 8-bit NV12 `width_px`×
/// `height_px` frame, mirroring mainline `rkvdec_fill_decoded_pixfmt` +
/// `rkvdec_colmv_size` (rkvdec.c): NV12 plane = w·h·3/2, then a colmv tail of
/// `128·⌈w/16⌉·⌈h/16⌉` bytes at `colmv_offset = nv12_size`.
pub fn decode_output_layout(width_px: u32, height_px: u32) -> DecodeOutputLayout {
    let nv12 = width_px.saturating_mul(height_px).saturating_mul(3) / 2;
    let mbw = width_px.div_ceil(16);
    let mbh = height_px.div_ceil(16);
    let colmv = 128u32.saturating_mul(mbw).saturating_mul(mbh);
    DecodeOutputLayout {
        nv12_size: nv12,
        colmv_offset: nv12,
        colmv_size: colmv,
        total_size: nv12.saturating_add(colmv),
    }
}

// ---------------------------------------------------------------------------
// DMA priv-table SPS/PPS (the struct the HW reads via reg161). These are GCC
// `__packed` C bitfield structs => contiguous LSB-first bit packing (verified
// against a compiled C reference: sizeof sps=32, pps=16). We emulate that with a
// little-endian bit writer. Field order is verbatim from mainline
// rkvdec-vdpu381-h264.c struct rkvdec_sps / rkvdec_pps.
// ---------------------------------------------------------------------------

/// LSB-first bit writer over a fixed buffer (bit i of `val` -> the next bit;
/// within a byte, bit position 0 is the LSB). Matches GCC packed-bitfield layout.
struct BitWriter<'a> {
    buf: &'a mut [u8],
    bitpos: usize,
}
impl<'a> BitWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, bitpos: 0 }
    }
    fn put(&mut self, val: u32, bits: u32) {
        for i in 0..bits {
            if (val >> i) & 1 != 0 {
                self.buf[self.bitpos / 8] |= 1 << (self.bitpos % 8);
            }
            self.bitpos += 1;
        }
    }
}

/// SPS fields the HW priv-table needs (pre-masked to their bit widths).
#[derive(Debug, Clone, Copy, Default)]
pub struct PrivSps {
    pub seq_parameter_set_id: u32,
    pub profile_idc: u32,
    pub constraint_set3_flag: u32,
    pub chroma_format_idc: u32,
    pub bit_depth_luma: u32,   // minus8
    pub bit_depth_chroma: u32, // minus8
    pub qpprime: u32,
    pub log2_max_frame_num_minus4: u32,
    pub max_num_ref_frames: u32,
    pub pic_order_cnt_type: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    pub delta_pic_order_always_zero: u32,
    pub pic_width_in_mbs: u32,
    pub pic_height_in_mbs: u32,
    pub frame_mbs_only_flag: u32,
    pub mb_adaptive: u32,
    pub direct_8x8: u32,
    pub mvc_extension_enable: u32,
    pub num_views: u32,
}

/// PPS fields the HW priv-table needs (signed values pre-masked to their widths).
#[derive(Debug, Clone, Copy, Default)]
pub struct PrivPps {
    pub pic_parameter_set_id: u32,
    pub pps_seq_parameter_set_id: u32,
    pub entropy_coding_mode_flag: u32,
    pub bottom_field_pic_order_in_frame_present_flag: u32,
    pub num_ref_idx_l0_default_active_minus1: u32,
    pub num_ref_idx_l1_default_active_minus1: u32,
    pub weighted_pred_flag: u32,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: u32,    // 7-bit two's complement
    pub pic_init_qs_minus26: u32,    // 6-bit
    pub chroma_qp_index_offset: u32, // 5-bit
    pub deblocking_filter_control_present_flag: u32,
    pub constrained_intra_pred_flag: u32,
    pub redundant_pic_cnt_present: u32,
    pub transform_8x8_mode_flag: u32,
    pub second_chroma_qp_index_offset: u32, // 5-bit
    pub scaling_list_enable_flag: u32,
    pub scaling_list_address: u32, // DMA addr (priv + offsetof(scaling_list))
    pub is_longterm: u16,
}

/// Pack `rkvdec_sps` into its 32-byte DMA layout (10 bytes of bitfields, the
/// rest reserved/zero).
pub fn build_priv_sps(s: &PrivSps) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut w = BitWriter::new(&mut out);
    w.put(s.seq_parameter_set_id, 4);
    w.put(s.profile_idc, 8);
    w.put(s.constraint_set3_flag, 1);
    w.put(s.chroma_format_idc, 2);
    w.put(s.bit_depth_luma, 3);
    w.put(s.bit_depth_chroma, 3);
    w.put(s.qpprime, 1);
    w.put(s.log2_max_frame_num_minus4, 4);
    w.put(s.max_num_ref_frames, 5);
    w.put(s.pic_order_cnt_type, 2);
    w.put(s.log2_max_pic_order_cnt_lsb_minus4, 4);
    w.put(s.delta_pic_order_always_zero, 1);
    w.put(s.pic_width_in_mbs, 12);
    w.put(s.pic_height_in_mbs, 12);
    w.put(s.frame_mbs_only_flag, 1);
    w.put(s.mb_adaptive, 1);
    w.put(s.direct_8x8, 1);
    w.put(s.mvc_extension_enable, 1);
    w.put(s.num_views, 2);
    w.put(0, 12); // reserved_bits
    out
}

/// Pack `rkvdec_pps` into its 16-byte DMA layout (7 bytes bitfields, u32
/// scaling_list_address @ byte 7, u16 is_longterm @ byte 11, 3 reserved).
pub fn build_priv_pps(p: &PrivPps) -> [u8; 16] {
    let mut out = [0u8; 16];
    {
        let mut w = BitWriter::new(&mut out);
        w.put(p.pic_parameter_set_id, 8);
        w.put(p.pps_seq_parameter_set_id, 5);
        w.put(p.entropy_coding_mode_flag, 1);
        w.put(p.bottom_field_pic_order_in_frame_present_flag, 1);
        w.put(p.num_ref_idx_l0_default_active_minus1, 5);
        w.put(p.num_ref_idx_l1_default_active_minus1, 5);
        w.put(p.weighted_pred_flag, 1);
        w.put(p.weighted_bipred_idc, 2);
        w.put(p.pic_init_qp_minus26 & 0x7f, 7);
        w.put(p.pic_init_qs_minus26 & 0x3f, 6);
        w.put(p.chroma_qp_index_offset & 0x1f, 5);
        w.put(p.deblocking_filter_control_present_flag, 1);
        w.put(p.constrained_intra_pred_flag, 1);
        w.put(p.redundant_pic_cnt_present, 1);
        w.put(p.transform_8x8_mode_flag, 1);
        w.put(p.second_chroma_qp_index_offset & 0x1f, 5);
        w.put(p.scaling_list_enable_flag, 1);
    }
    out[7..11].copy_from_slice(&p.scaling_list_address.to_le_bytes());
    out[11..13].copy_from_slice(&p.is_longterm.to_le_bytes());
    out
}

/// Pack `rkvdec_sps_pps` (one 48-byte param_set[pps_id] entry).
pub fn build_priv_sps_pps(s: &PrivSps, p: &PrivPps) -> [u8; 48] {
    let mut out = [0u8; 48];
    out[0..32].copy_from_slice(&build_priv_sps(s));
    out[32..48].copy_from_slice(&build_priv_pps(p));
    out
}

/// Map a parsed H.264 frame onto the HW priv-table `PrivSps`/`PrivPps`, mirroring
/// mainline `assemble_hw_pps` (rkvdec-vdpu381-h264.c). `scaling_list_address` is
/// left 0 here and patched at priv-table assembly time (1c) to
/// `priv_base + offsetof(scaling_list)`. Signed PPS values are stored as their
/// two's-complement bit patterns; `build_priv_pps` masks them to width.
pub fn map_priv(f: &h264::ParsedFrame) -> (PrivSps, PrivPps) {
    let s = &f.sps;
    let p = &f.pps;
    let sps = PrivSps {
        seq_parameter_set_id: s.seq_parameter_set_id,
        profile_idc: s.profile_idc as u32,
        constraint_set3_flag: s.constraint_set3_flag as u32,
        chroma_format_idc: s.chroma_format_idc,
        bit_depth_luma: s.bit_depth_luma_minus8,
        bit_depth_chroma: s.bit_depth_chroma_minus8,
        qpprime: s.qpprime_y_zero_transform_bypass_flag as u32,
        log2_max_frame_num_minus4: s.log2_max_frame_num.saturating_sub(4),
        max_num_ref_frames: s.max_num_ref_frames,
        pic_order_cnt_type: s.pic_order_cnt_type,
        log2_max_pic_order_cnt_lsb_minus4: s.log2_max_pic_order_cnt_lsb_minus4,
        delta_pic_order_always_zero: s.delta_pic_order_always_zero_flag as u32,
        // assemble_hw_pps uses the SPS macroblock dims directly (minus1 + 1).
        pic_width_in_mbs: s.pic_width_in_mbs,
        pic_height_in_mbs: s.pic_height_in_map_units,
        frame_mbs_only_flag: s.frame_mbs_only_flag as u32,
        mb_adaptive: s.mb_adaptive_frame_field_flag as u32,
        direct_8x8: s.direct_8x8_inference_flag as u32,
        mvc_extension_enable: 1, // hardcoded in assemble_hw_pps
        num_views: 1,            // hardcoded in assemble_hw_pps
    };
    let pps = PrivPps {
        pic_parameter_set_id: p.pic_parameter_set_id,
        pps_seq_parameter_set_id: p.seq_parameter_set_id,
        entropy_coding_mode_flag: p.entropy_coding_mode_flag as u32,
        bottom_field_pic_order_in_frame_present_flag: p.bottom_field_pic_order_in_frame_present_flag
            as u32,
        num_ref_idx_l0_default_active_minus1: p.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1: p.num_ref_idx_l1_default_active_minus1,
        weighted_pred_flag: p.weighted_pred_flag as u32,
        weighted_bipred_idc: p.weighted_bipred_idc,
        pic_init_qp_minus26: p.pic_init_qp_minus26 as u32,
        pic_init_qs_minus26: p.pic_init_qs_minus26 as u32,
        chroma_qp_index_offset: p.chroma_qp_index_offset as u32,
        deblocking_filter_control_present_flag: p.deblocking_filter_control_present_flag as u32,
        constrained_intra_pred_flag: p.constrained_intra_pred_flag as u32,
        redundant_pic_cnt_present: p.redundant_pic_cnt_present_flag as u32,
        transform_8x8_mode_flag: p.transform_8x8_mode_flag as u32,
        second_chroma_qp_index_offset: p.second_chroma_qp_index_offset as u32,
        scaling_list_enable_flag: p.pic_scaling_matrix_present_flag as u32,
        scaling_list_address: 0, // patched at priv-table assembly (1c)
        is_longterm: 0,          // IDR: no long-term references
    };
    (sps, pps)
}

/// The four priv-table sub-pointers the address registers carry (filled in 1c):
/// reg161=param_set, reg163=rps, reg181=scaling_list, reg199=cabac_table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivAddrs {
    pub pps_base: u32,      // reg161_pps_base
    pub rps_base: u32,      // reg163_rps_base
    pub scanlist_addr: u32, // reg181_scanlist_addr
    pub cabac_base: u32,    // reg199_cabactbl_base
}

/// Compute the priv-table address-register pointers from the table's physical
/// base. `priv_phys` must be the DMA/physical address of the assembled buffer.
pub fn priv_addrs(priv_phys: u32) -> PrivAddrs {
    PrivAddrs {
        pps_base: priv_phys.wrapping_add(PRIV_OFFSET_PARAM_SET as u32),
        rps_base: priv_phys.wrapping_add(PRIV_OFFSET_RPS as u32),
        scanlist_addr: priv_phys.wrapping_add(PRIV_OFFSET_SCALING_LIST as u32),
        cabac_base: priv_phys.wrapping_add(PRIV_OFFSET_CABAC as u32),
    }
}

// h26x_addr (reg160 block @0x280) field word offsets — verified against the
// compiled `rkvdec_vdpu381_regs_h26x_addr` struct. NOTE the field NAMES drift
// from the positional reg numbers because ref_base/colmv_base are [16] not [17].
pub const H26X_PPS_BASE_WORD: usize = 1; // reg161_pps_base
pub const H26X_RPS_BASE_WORD: usize = 3; // reg163_rps_base
pub const H26X_REF_BASE_WORD: usize = 4; // reg164_180_ref_base[0..15]
pub const H26X_SCANLIST_WORD: usize = 20; // reg181_scanlist_addr
pub const H26X_COLMV_BASE_WORD: usize = 21; // reg182_198_colmv_base[0..15]
pub const H26X_CABACTBL_WORD: usize = 37; // reg199_cabactbl_base
pub const H26X_REF_COUNT: usize = 16; // DPB entries (ref_base/colmv_base length)

/// Fill the `common_addr` register block (reg128..reg142 @0x200) for one frame,
/// per mainline `config_registers` (rkvdec-vdpu381-h264.c): rlc/rlcwrite = input
/// bitstream phys; decout/error_ref = NV12 output phys; colmv_cur = output +
/// `colmv_offset`; rcb_base[0..9] = the 10 RCB scratch phys addresses.
pub fn build_common_addr_block(
    input_phys: u32,
    decout_phys: u32,
    colmv_offset: u32,
    rcb: &[u32; 10],
) -> [u32; COMMON_ADDR_WORDS] {
    let mut b = [0u32; COMMON_ADDR_WORDS];
    b[0] = input_phys; // rlc_base
    b[1] = input_phys; // rlcwrite_base
    b[2] = decout_phys; // decout_base
    b[3] = decout_phys.wrapping_add(colmv_offset); // colmv_cur_base
    b[4] = decout_phys; // error_ref_base
    for (i, &r) in rcb.iter().enumerate() {
        b[5 + i] = r; // rcb_base[0..9]
    }
    b
}

/// Fill the `h26x_addr` register block (reg160 region @0x280) for one IDR.
/// `priv` = the priv-table sub-pointers (`priv_addrs`); `decout_phys` = NV12
/// output; `colmv_offset` from `decode_output_layout`. For an IDR with no
/// references, every `ref_base[*]` = decout and every `colmv_base[*]` =
/// decout + colmv_offset (mainline maps unused DPB entries to the dst buffer).
pub fn build_h26x_addr_block_idr(
    pa: &PrivAddrs,
    decout_phys: u32,
    colmv_offset: u32,
) -> [u32; H26X_ADDR_WORDS] {
    let mut b = [0u32; H26X_ADDR_WORDS];
    b[H26X_PPS_BASE_WORD] = pa.pps_base;
    b[H26X_RPS_BASE_WORD] = pa.rps_base;
    let colmv = decout_phys.wrapping_add(colmv_offset);
    for i in 0..H26X_REF_COUNT {
        b[H26X_REF_BASE_WORD + i] = decout_phys;
        b[H26X_COLMV_BASE_WORD + i] = colmv;
    }
    b[H26X_SCANLIST_WORD] = pa.scanlist_addr;
    b[H26X_CABACTBL_WORD] = pa.cabac_base;
    b
}

/// Assemble the full DMA priv table into `buf` for one Constrained-Baseline IDR:
/// CABAC table at offset 0, a zeroed scaling list (no scaling matrix), the
/// `param_set[pps_id]` SPS/PPS entry (with `scaling_list_address` patched to
/// `priv_phys + scaling_list offset`), and a zeroed RPS (no references). `buf`
/// must be at least `PRIV_TABLE_BYTES`; `priv_phys` is the buffer's physical
/// base. Returns false if the buffer is too small or `pps_id` is out of range.
pub fn assemble_priv_table(buf: &mut [u8], priv_phys: u32, sps: &PrivSps, pps: &PrivPps) -> bool {
    if buf.len() < PRIV_TABLE_BYTES {
        return false;
    }
    let pps_id = pps.pic_parameter_set_id as usize;
    if pps_id >= PRIV_PARAM_SET_COUNT {
        return false;
    }
    // Zero the table; scaling_list and rps stay zero for a baseline IDR.
    for b in buf[..PRIV_TABLE_BYTES].iter_mut() {
        *b = 0;
    }
    // CABAC table (s8 → u8 bit-for-bit) at offset 0.
    for (d, &s) in buf[PRIV_OFFSET_CABAC..PRIV_OFFSET_CABAC + PRIV_CABAC_TABLE_BYTES]
        .iter_mut()
        .zip(cabac::RKVDEC_H264_CABAC_TABLE.iter())
    {
        *d = s as u8;
    }
    // param_set[pps_id]: patch scaling_list_address to the in-table scaling list.
    let mut entry_pps = *pps;
    entry_pps.scaling_list_address = priv_phys.wrapping_add(PRIV_OFFSET_SCALING_LIST as u32);
    let entry = build_priv_sps_pps(sps, &entry_pps);
    let off = PRIV_OFFSET_PARAM_SET + pps_id * PRIV_PARAM_SET_ENTRY_BYTES;
    buf[off..off + PRIV_PARAM_SET_ENTRY_BYTES].copy_from_slice(&entry);
    true
}
