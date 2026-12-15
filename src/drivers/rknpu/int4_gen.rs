//! Complete INT4 (mode-10, INT4×INT4→INT16) matmul regcmd GENERATOR for the
//! RK3588 NPU.
//!
//! Written from the INT4 register values decoded from real vendor captures
//! (see `docs/npu/int4-native-bitexact-selftest.md` and
//! `docs/npu/int4-decode-reverse-engineering.md`). Register addresses and
//! field layouts are defined by the RK3588 NPU hardware:
//!
//! - `CNA_CONV_CON1` (0x100C) = `0x360` (`proc_precision=6`, `in_precision=6`,
//!   `conv_mode=0` — both operands int4).
//! - `CNA_CBUF_CON1` (0x1044, feature CBUF entries) = `K/128` (int4 packs
//!   128 activations per 64-byte entry; int8 used `/64`). Verified: vendor
//!   K=8192→64, K=768→6.
//! - `CORE_MISC_CFG` (0x3010) = `(6<<8)|1` = `0x601` (core `proc_precision=6`,
//!   `qd_en=1` — int8 used 0/0).
//! - `DPU_DATA_FORMAT` (0x4010) = `0x38000006` (`out_precision=1` → INT16,
//!   `in_precision=6`, `proc_precision=6`).
//! - `weight_bytes` = `rows*cols/2` (packed int4, no scale trailer);
//!   `weight_bytes_per_kernel` = `cols/2`.
//! - DCOMP block all zero (int4 is NOT the sparse-compression path).
//! - CVT scale unity (`0x00010000`).
//!
//! Every register value the generator emits for the CNA + CORE portion has
//! been checked byte-for-byte against the real captured mode-10 regcmd
//! (`assets/rknpu_matvec/1536x8960x5600_m10.rknnblob`, both K-chunks) — see
//! `int4_gen_matches_captured_vendor_regcmd` in the host test suite. The DPU
//! output-DMA tail (`ops[58..=103]`) is what the captures were TRUNCATED
//! before, so it is generated from the output geometry the hardware requires
//! (the load-bearing `DPU_WDMA_SIZE_0` = `N-1` makes the DPU write all N rows
//! instead of a single 8-row output atom).
//!
//! Output is a full 104-entry config op stream (`ops[0..=103]`). The
//! caller appends the fixed 8-entry PC-framing trailer
//! (`ops[104..=111]`, byte-identical across every working INT8 blob) to obtain
//! a complete, correctly-framed, self-executing single-task program that
//! dispatches through the SAME path as the board-proven INT8 mode-2 blobs.
//!
//! `no_std`, no `alloc`, no hardware access — a pure function, so the host
//! test suite links and exercises it directly.

/// Number of config NPUOPs the generator emits (`ops[0..=103]`).
pub const INT4_GEN_CONFIG_OPS: usize = 104;

const OP_CNA: u64 = 0x0201; // BLOCK_CNA | PC_OP_01
const OP_CORE: u64 = 0x0801; // BLOCK_CORE | PC_OP_01
const OP_DPU: u64 = 0x1001; // BLOCK_DPU | PC_OP_01

const NPU_CBUF_BANK_SIZE: u32 = 32768;
const NPU_CBUF_BANKS: u32 = 12;

/// INT16 output precision code for `DPU_DATA_FORMAT` (decoded from the vendor
/// capture's `0x38000006`: `out_precision` field = 1).
const DPU_OUT_PRECISION_INT16: u32 = 1;
/// INT4 precision code (proc/in), decoded from vendor `CNA_CONV_CON1 = 0x360`.
const PRECISION_INT4: u32 = 6;

#[inline]
const fn npuop(op: u64, value: u32, reg: u16) -> u64 {
    (op << 48) | (((value as u64) & 0xFFFF_FFFF) << 16) | (reg as u64)
}

/// `ceil(a / b)` for the CBUF sizing math (`b > 0`).
#[inline]
const fn div_ceil(a: u32, b: u32) -> u32 {
    a.div_ceil(b)
}

/// Generate the 104 config NPUOPs for a single-task INT4 matvec:
/// `M = 1`, `N = rows` (output rows / weight kernels), `K = cols` (this task's
/// K-chunk). `input_pa`/`weight_pa`/`output_pa` are the DMA physical addresses
/// baked into `CNA_FEATURE_DATA_ADDR` (0x1070), `CNA_DCOMP_ADDR0` (0x1110), and
/// `DPU_DST_BASE_ADD` (0x4020) respectively. `out_size_e` is the
/// `DPU_BS_OW_CFG` `size_e` code for the INT16 output (board-swept: int8 output
/// used 7, fp16 used 1 — the int16 value is the one on-silicon unknown).
///
/// `out_shift` sets `CORE_CLIP_TRUNCATE` (0x301C, the accumulator right-shift
/// applied before the INT16 write). The bit-exact selftest keeps sums tiny and
/// uses `0`; real matvecs over large K overflow the INT16 output and need a
/// nonzero shift to fit `[-32768, 32767]` — the exact value is a per-scale
/// characterisation done on-silicon.
///
/// Requirements (caller-checked): `rows >= 1`, `cols >= 2` and even (two int4
/// per byte), and the per-task K-chunk must fit CBUF (`weight_bytes_per_kernel`
/// = `cols/2` ≤ one 32 KiB bank), which every captured K-chunk satisfies.
pub fn gen_int4_native_matmul_config(
    rows: u32,
    cols: u32,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
    out_size_e: u8,
    out_shift: u8,
) -> [u64; INT4_GEN_CONFIG_OPS] {
    // ── CNA descriptor (matvec M=1) ──
    let m: u32 = 1;
    let datain_channel = cols;
    let weight_kernels = rows;
    // INT4: two 4-bit weights per byte.
    let weight_bytes_per_kernel = cols / 2;
    let weight_bytes = weight_bytes_per_kernel * weight_kernels;

    // Feature data is int4 (mode 10, in_precision=6) → half the byte count.
    let fd_bytes = cols / 2;
    let fd_banks = if fd_bytes == 0 {
        0
    } else {
        div_ceil(fd_bytes, NPU_CBUF_BANK_SIZE)
    };
    // The vendor gives the weights every bank the feature data does not use
    // (matches captured CBUF_CON0=0xb1 → weight_bank=11, data_bank=1 for a
    // single feature bank).
    let weight_bank = NPU_CBUF_BANKS - fd_banks;
    let data_bank = fd_banks;

    // INT4 feature CBUF entries: 128 packed int4 activations per entry.
    let data_entries = div_ceil(cols, 128);

    // Feature line/surf strides (identical to the int8 generator — precision
    // agnostic geometry). surf_stride = line_stride*((M/4)-1) with M=1 gives
    // -3, stored masked to 0x0FFFFFFD (matches the capture).
    // 2026-10-29 (IEC 62304 §5.5.2): `1 * 4` is M=1 row x 4 bytes — the
    // decomposition mirrors the capture notes, keep it literal.
    #[allow(clippy::identity_op)]
    let line_stride: u32 = 1 * 4;
    let surf_stride: i32 = {
        let s = (line_stride as i32) * (((m as i32) / 4) - 1);
        if s < 0 {
            s + 1
        } else {
            s
        }
    };

    // ── CORE descriptor ──
    let core_dataout_channel = weight_kernels - 1; // N-1

    // ── DPU descriptor (M=1 matvec, INT16 output) ──
    let dst_surf_stride: u32 = 1; // dataout_height*dataout_width = 1
    let dpu_channel = core_dataout_channel; // N-1
    let channel_wdma = core_dataout_channel; // N-1  (drives writing all N rows)
                                             // int16 output element = 2 bytes.
    let surf_add: u32 = dst_surf_stride * 2;
    let se = u32::from(out_size_e & 0x7);

    let mut ops = [0u64; INT4_GEN_CONFIG_OPS];

    // ops[0]: DPU single-register-group pointer (matches vendor 0x4004=0xE).
    ops[0] = npuop(OP_DPU, 0xE, 0x4004);

    // ── CNA block ──
    // CONV_CON1: proc=6, in=6, conv=0 → 0x360 (third precision field is 0).
    ops[1] = npuop(
        OP_CNA,
        (PRECISION_INT4 << 7) | (PRECISION_INT4 << 4),
        0x100C,
    );
    // CONV_CON2: kernel_groups=0, feature_grains=(m+1).
    ops[2] = npuop(OP_CNA, ((m + 1) & 0x3FF) << 4, 0x1010);
    // CONV_CON3: y_stride=1, x_stride=1.
    ops[3] = npuop(OP_CNA, (1 << 3) | 1, 0x1014);
    // DATA_SIZE0: datain_width=1, datain_height=M=1.
    ops[4] = npuop(OP_CNA, (1 << 16) | m, 0x1020);
    // DATA_SIZE1: (channel-1)<<16 | channel.
    ops[5] = npuop(
        OP_CNA,
        ((datain_channel - 1) & 0xFFFF) << 16 | (datain_channel & 0xFFFF),
        0x1024,
    );
    // DATA_SIZE2: dataout_width=1.
    ops[6] = npuop(OP_CNA, 1, 0x1028);
    // DATA_SIZE3: dataout_atomics=1.
    ops[7] = npuop(OP_CNA, 1, 0x102C);
    // WEIGHT_SIZE0/1/2.
    ops[8] = npuop(OP_CNA, weight_bytes, 0x1030);
    ops[9] = npuop(OP_CNA, weight_bytes_per_kernel & 0x7FFFF, 0x1034);
    ops[10] = npuop(
        OP_CNA,
        (1 << 24) | (1 << 16) | (weight_kernels & 0x3FFF),
        0x1038,
    );
    // CBUF_CON0: weight_bank | data_bank.
    ops[11] = npuop(
        OP_CNA,
        ((weight_bank & 0xF) << 4) | (data_bank & 0xF),
        0x1040,
    );
    // CBUF_CON1: feature CBUF entries.
    ops[12] = npuop(OP_CNA, data_entries & 0x1FFF, 0x1044);
    // CVT_CON0: data_sign=1, cvt_type=1, cvt_bypass=1 → 0xB.
    ops[13] = npuop(OP_CNA, (1 << 3) | (1 << 1) | 1, 0x104C);
    // CVT_CON1..4: unity scale (0x00010000).
    ops[14] = npuop(OP_CNA, 1 << 16, 0x1050);
    ops[15] = npuop(OP_CNA, 1 << 16, 0x1054);
    ops[16] = npuop(OP_CNA, 1 << 16, 0x1058);
    ops[17] = npuop(OP_CNA, 1 << 16, 0x105C);
    // FC_CON0 (fc_skip_en=0), FC_CON1 (data_offset=0), PAD_CON0.
    ops[18] = npuop(OP_CNA, 0, 0x1060);
    ops[19] = npuop(OP_CNA, 0, 0x1064);
    ops[20] = npuop(OP_CNA, 0, 0x1068);
    // FEATURE_DATA_ADDR (input).
    ops[21] = npuop(OP_CNA, input_pa, 0x1070);
    // FC_CON2 (weight_offset=0).
    ops[22] = npuop(OP_CNA, 0, 0x1074);
    // DMA_CON0: weight_burst=0xf, data_burst=0xf → 0x000f000f.
    ops[23] = npuop(OP_CNA, (0xF << 16) | 0xF, 0x1078);
    // DMA_CON1: line_stride.
    ops[24] = npuop(OP_CNA, line_stride & 0x0FFF_FFFF, 0x107C);
    // DMA_CON2: surf_stride (masked).
    ops[25] = npuop(OP_CNA, (surf_stride as u32) & 0x0FFF_FFFF, 0x1080);
    // FC_DATA_SIZE0: dma_width=1, dma_height=1.
    ops[26] = npuop(OP_CNA, (1 << 16) | 1, 0x1084);
    // FC_DATA_SIZE1: dma_channel = K (this task's K-chunk).
    ops[27] = npuop(OP_CNA, datain_channel & 0xFFFF, 0x1088);
    // DCOMP block: OFF (int4 is not the sparse-compression path).
    ops[28] = npuop(OP_CNA, 0, 0x1100); // DCOMP_CTRL
    ops[29] = npuop(OP_CNA, 0, 0x1104); // DCOMP_REGNUM
    ops[30] = npuop(OP_CNA, weight_pa, 0x1110); // DCOMP_ADDR0 (weight)
                                                // 16 DCOMP_AMOUNT regs (0x1140..0x117C), all zero.
    let mut i = 0;
    while i < 16 {
        ops[31 + i] = npuop(OP_CNA, 0, 0x1140 + (i as u16) * 4);
        i += 1;
    }
    // CVT_CON5, PAD_CON1.
    ops[47] = npuop(OP_CNA, 0, 0x1180);
    ops[48] = npuop(OP_CNA, 0, 0x1184);

    // ── CORE block ──
    // MISC_CFG: proc_precision=6, qd_en=1 → 0x601.
    ops[49] = npuop(OP_CORE, (PRECISION_INT4 << 8) | 1, 0x3010);
    // DATAOUT_SIZE_0: dataout_height-1=0, dataout_width-1=0.
    ops[50] = npuop(OP_CORE, 0, 0x3014);
    // DATAOUT_SIZE_1: dataout_channel = N-1.
    ops[51] = npuop(OP_CORE, core_dataout_channel & 0xFFFF, 0x3018);
    ops[52] = npuop(OP_CORE, u32::from(out_shift) & 0x3F, 0x301C); // CLIP_TRUNCATE (accum >> shift)
    ops[53] = npuop(OP_CORE, 0, 0x3030);

    // ── DPU block ──
    // FEATURE_MODE_CFG: burst=0xf, conv_mode=0, output_mode=2, flying=0 → 0x1E4.
    ops[54] = npuop(OP_DPU, (0xF << 5) | (2 << 1), 0x400C);
    // DATA_FORMAT: out=INT16(1), in=int4(6), proc=int4(6) → 0x38000006.
    ops[55] = npuop(
        OP_DPU,
        (DPU_OUT_PRECISION_INT16 << 29) | (PRECISION_INT4 << 26) | PRECISION_INT4,
        0x4010,
    );
    ops[56] = npuop(OP_DPU, 0, 0x4014); // OFFSET_PEND
                                        // DST_BASE (output). This is where the vendor capture was truncated; the
                                        // ops below (the output-DMA tail) are what make the DPU write all N rows.
    ops[57] = npuop(OP_DPU, output_pa, 0x4020);
    // DST_SURF_STRIDE = dst_surf_stride<<4.
    ops[58] = npuop(OP_DPU, (dst_surf_stride & 0x0FFF_FFFF) << 4, 0x4024);
    ops[59] = npuop(OP_DPU, 0, 0x4030); // DATA_CUBE_WIDTH = width-1 = 0
    ops[60] = npuop(OP_DPU, 0, 0x4034); // DATA_CUBE_HEIGHT = M-1 = 0
    ops[61] = npuop(OP_DPU, 0, 0x4038); // NOTCH
                                        // DATA_CUBE_CHANNEL = (N-1)<<16 | (N-1).
    ops[62] = npuop(
        OP_DPU,
        ((dpu_channel & 0x1FFF) << 16) | (dpu_channel & 0x1FFF),
        0x403C,
    );
    // BS_CFG: all bypass → 0x53.
    ops[63] = npuop(OP_DPU, (1 << 6) | (1 << 4) | (1 << 1) | 1, 0x4040);
    ops[64] = npuop(OP_DPU, 0, 0x4044);
    ops[65] = npuop(OP_DPU, 0, 0x4048);
    ops[66] = npuop(OP_DPU, 0, 0x404C);
    // BS_OW_CFG: size_e_2/1/0 = out_size_e, od_bypass=1.
    ops[67] = npuop(OP_DPU, (se << 8) | (se << 5) | (se << 2) | (1 << 1), 0x4050);
    ops[68] = npuop(OP_DPU, 0, 0x4054);
    // WDMA_SIZE_0 = channel_wdma = N-1  ← THE fix: write all N output rows.
    ops[69] = npuop(OP_DPU, channel_wdma & 0x1FFF, 0x4058);
    ops[70] = npuop(OP_DPU, 0, 0x405C); // WDMA_SIZE_1 (width/height-1 = 0)
                                        // BN_CFG: all bypass → 0x53.
    ops[71] = npuop(OP_DPU, (1 << 6) | (1 << 4) | (1 << 1) | 1, 0x4060);
    ops[72] = npuop(OP_DPU, 0, 0x4064);
    ops[73] = npuop(OP_DPU, 0, 0x4068);
    ops[74] = npuop(OP_DPU, 0, 0x406C);
    // EW_CFG: all bypass → 0x383.
    ops[75] = npuop(
        OP_DPU,
        (1 << 9) | (1 << 8) | (1 << 7) | (1 << 1) | 1,
        0x4070,
    );
    ops[76] = npuop(OP_DPU, 0, 0x4074);
    ops[77] = npuop(OP_DPU, 1, 0x4078); // EW_CVT_SCALE_VALUE = 1
    ops[78] = npuop(OP_DPU, 0, 0x407C);
    ops[79] = npuop(OP_DPU, 0, 0x4080);
    // OUT_CVT_SCALE: fp32tofp16_en=0, out_cvt_scale=1.
    ops[80] = npuop(OP_DPU, 1, 0x4084);
    ops[81] = npuop(OP_DPU, 0, 0x4088);
    // EW_OP_VALUE_0..7 (0x4090..0x40AC), all zero.
    let mut j = 0;
    while j < 8 {
        ops[82 + j] = npuop(OP_DPU, 0, 0x4090 + (j as u16) * 4);
        j += 1;
    }
    // SURFACE_ADD = surf_add<<4 (int16 stride*2).
    ops[90] = npuop(OP_DPU, (surf_add & 0x0FFF_FFFF) << 4, 0x40C0);
    ops[91] = npuop(OP_DPU, 0, 0x40C4);
    // LUT block (0x4100..0x412C), all zero (EW/LUT bypassed).
    ops[92] = npuop(OP_DPU, 0, 0x4100);
    ops[93] = npuop(OP_DPU, 0, 0x4104);
    ops[94] = npuop(OP_DPU, 0, 0x4108);
    ops[95] = npuop(OP_DPU, 0, 0x410C);
    ops[96] = npuop(OP_DPU, 0, 0x4110);
    ops[97] = npuop(OP_DPU, 0, 0x4114);
    ops[98] = npuop(OP_DPU, 0, 0x4118);
    ops[99] = npuop(OP_DPU, 0, 0x411C);
    ops[100] = npuop(OP_DPU, 0, 0x4120);
    ops[101] = npuop(OP_DPU, 0, 0x4124);
    ops[102] = npuop(OP_DPU, 0, 0x4128);
    ops[103] = npuop(OP_DPU, 0, 0x412C);

    ops
}

/// Extract the value field of the config op that writes register `reg`
/// (the last write wins, matching the hardware). Test/introspection helper.
pub fn config_reg_value(ops: &[u64], reg: u16) -> Option<u32> {
    let mut found = None;
    for &w in ops {
        if (w & 0xFFFF) as u16 == reg {
            found = Some(((w >> 16) & 0xFFFF_FFFF) as u32);
        }
    }
    found
}
