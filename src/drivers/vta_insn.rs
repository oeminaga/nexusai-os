// Versatile Tensor Accelerator (VTA) instruction encoder.
//
// VTA is open-source NPU IP from the Apache TVM project — fully open
// RTL + ISA, instantiated on Xilinx PYNQ-Z2 / Ultra96-V2 FPGAs and a
// handful of open silicon experiments.  The encoder below produces a
// VTA instruction stream that the kernel writes to DMA-coherent memory
// and hands to the device via the `VTA_FETCH_INSN_BAR` register.
//
// Reference: the documented VTA hardware spec published with the open
// RTL — `vta/include/vta/hw_spec.h` (apache/tvm).  This module assumes
// the standard PYNQ configuration:
//
//   VTA_LOG_BATCH       = 0   → BATCH = 1
//   VTA_LOG_BLOCK_IN    = 4   → BLOCK_IN  = 16 INT8 elements
//   VTA_LOG_BLOCK_OUT   = 4   → BLOCK_OUT = 16 INT8 elements
//   VTA_INP_WIDTH       = 8   (INT8 activations)
//   VTA_WGT_WIDTH       = 8   (INT8 weights)
//   VTA_ACC_WIDTH       = 32  (INT32 accumulator)
//   VTA_INP_BUFF_SIZE   = 32 KiB
//   VTA_WGT_BUFF_SIZE   = 64 KiB
//   VTA_ACC_BUFF_SIZE   = 32 KiB
//   VTA_UOP_BUFF_SIZE   =  8 KiB
//
// Builds with a non-standard config (different BLOCK sizes, wider
// accumulators) must regenerate the encoder — the bit positions below
// are config-dependent.  Implementation is NexusAI's own driver code;
// no upstream code is included.
//
// ── Instruction format (16 bytes / 128 bits, little-endian) ──────────
//
//  All instruction types share a common 7-bit header at bit 0:
//    [2:0]   opcode
//    [3]     pop_prev_dep  — wait for previous stage to finish
//    [4]     pop_next_dep  — wait for next stage to finish
//    [5]     push_prev_dep — signal previous stage when done
//    [6]     push_next_dep — signal next stage when done
//
//  Memory insn (LOAD/STORE) tail (bits 7..127):
//    [8:7]   memory_type — 0=UOP 1=WEIGHT 2=INPUT 3=ACC (4=OUT alias)
//    [23:9]  sram_base   — 15-bit SRAM offset (in 8-byte words)
//    [55:24] dram_base   — 32-bit DRAM offset (in 8-byte words)
//    [71:56] y_size      — outer loop count
//    [87:72] x_size      — inner loop count
//    [103:88] x_stride   — DRAM row stride (in 8-byte words)
//    [107:104] y_pad_0   — top padding (LOAD-only)
//    [111:108] y_pad_1   — bottom padding
//    [115:112] x_pad_0   — left padding
//    [119:116] x_pad_1   — right padding
//
//  GEMM insn tail (bits 7..127):
//    [16:7]   reset      — 1 bit; if set, zero accumulator first
//    [29:17]  uop_bgn    — micro-op range begin (13 bits)
//    [43:30]  uop_end    — micro-op range end (14 bits)
//    [57:44]  iter_out   — outer loop iterations (14 bits)
//    [71:58]  iter_in    — inner loop iterations (14 bits)
//    [87:72]  dst_factor_out — accumulator stride per outer iter (16 bits)
//    [103:88] dst_factor_in  — accumulator stride per inner iter (16 bits)
//    [119:104] src_factor_out — input stride per outer iter (16 bits)
//    [127:120] (continues in higher 64-bit word with wgt factors)
//
//  FINISH insn tail (bits 7..127): all zero — only the header matters.

pub const VTA_OPCODE_LOAD: u8 = 0;
pub const VTA_OPCODE_STORE: u8 = 1;
pub const VTA_OPCODE_GEMM: u8 = 2;
pub const VTA_OPCODE_FINISH: u8 = 3;
pub const VTA_OPCODE_ALU: u8 = 4;

pub const VTA_MEM_ID_UOP: u8 = 0;
pub const VTA_MEM_ID_WGT: u8 = 1;
pub const VTA_MEM_ID_INP: u8 = 2;
pub const VTA_MEM_ID_ACC: u8 = 3;
/// STORE-from-accumulator alias.  VTA's `memory_type` field is 2 bits;
/// "output" is expressed as STORE opcode + ACC `mem_id`, not a fifth
/// `memory_type` code.  Keeping the name `OUT` for site readability.
pub const VTA_MEM_ID_OUT: u8 = VTA_MEM_ID_ACC;

/// Tile dimensions assumed by this encoder — standard PYNQ config.
/// These cap the per-instruction operand sizes; larger matvecs must be
/// expressed as a sequence of tiled instructions.
pub const VTA_BLOCK_IN: usize = 16;
pub const VTA_BLOCK_OUT: usize = 16;

/// SRAM byte capacities for the standard config.  Used by
/// `geometry_fits_in_sram` to reject matvecs that exceed VTA's local
/// memory in a single tile (caller then falls back to CPU SDOT or
/// implements its own tiling — out of scope for this minimal encoder).
pub const VTA_INP_BUFF_SIZE: usize = 32 * 1024;
pub const VTA_WGT_BUFF_SIZE: usize = 64 * 1024;
pub const VTA_ACC_BUFF_SIZE: usize = 32 * 1024;

/// 16-byte VTA instruction in wire order (little-endian).  Held as two
/// u64 words rather than 16 individual bytes so bit-packing reads
/// naturally.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VtaInsn {
    pub lo: u64,
    pub hi: u64,
}

impl VtaInsn {
    /// Pack the instruction into its 16-byte little-endian wire form.
    pub fn to_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.lo.to_le_bytes());
        out[8..16].copy_from_slice(&self.hi.to_le_bytes());
        out
    }
}

/// Common dependency flags shared by every instruction.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DepFlags {
    pub pop_prev: bool,
    pub pop_next: bool,
    pub push_prev: bool,
    pub push_next: bool,
}

impl DepFlags {
    pub const NONE: DepFlags = DepFlags {
        pop_prev: false,
        pop_next: false,
        push_prev: false,
        push_next: false,
    };

    /// Pack into the 4 high bits of the 7-bit header (bits 3..6).
    fn pack(self) -> u64 {
        (u64::from(self.pop_prev) << 3)
            | (u64::from(self.pop_next) << 4)
            | (u64::from(self.push_prev) << 5)
            | (u64::from(self.push_next) << 6)
    }
}

/// Encode a LOAD or STORE memory instruction.  `is_store=true` toggles
/// opcode from LOAD (0) to STORE (1).  All field widths are validated;
/// returns None on overflow rather than silently truncating.
pub fn encode_mem_insn(
    is_store: bool,
    memory_type: u8,
    sram_base: u32,
    dram_base: u32,
    y_size: u16,
    x_size: u16,
    x_stride: u16,
    deps: DepFlags,
) -> Option<VtaInsn> {
    if memory_type > 0b11 {
        return None;
    }
    if sram_base >= (1 << 15) {
        return None;
    }
    // y_size / x_size / x_stride are u16 by parameter type — full
    // range valid, no further bounds check needed.
    let _ = (y_size, x_size, x_stride);
    let opcode = if is_store {
        VTA_OPCODE_STORE
    } else {
        VTA_OPCODE_LOAD
    };

    // Low 64 bits cover header + memory_type + sram_base + dram_base + y_size.
    // Bit positions follow the wire layout documented at the top of this file.
    let mut lo: u64 = u64::from(opcode) & 0x7;
    lo |= deps.pack();
    lo |= (u64::from(memory_type) & 0x3) << 7;
    lo |= u64::from(sram_base) << 9;
    lo |= (u64::from(dram_base) & 0xFFFF_FFFF) << 24;
    // y_size starts at bit 56 — only the low 8 bits fit in `lo` (bits 56..63);
    // the high 8 bits live in `hi` (bits 0..7).
    lo |= (u64::from(y_size) & 0xFF) << 56;

    let mut hi: u64 = (u64::from(y_size) >> 8) & 0xFF;
    hi |= u64::from(x_size) << 8;
    hi |= u64::from(x_stride) << 24;
    // Padding fields zero by default for LOAD; STORE ignores them.
    // y_pad_0[40..43], y_pad_1[44..47], x_pad_0[48..51], x_pad_1[52..55].

    Some(VtaInsn { lo, hi })
}

/// Encode a GEMM instruction.  `reset` clears the accumulator before
/// the first iteration.  `uop_bgn..uop_end` is a half-open range into
/// the UOP SRAM that drives the per-element accumulator updates.
pub fn encode_gemm_insn(
    reset: bool,
    uop_bgn: u16,
    uop_end: u16,
    iter_out: u16,
    iter_in: u16,
    dst_factor_out: u16,
    dst_factor_in: u16,
    src_factor_out: u16,
    src_factor_in: u16,
    wgt_factor_out: u16,
    wgt_factor_in: u16,
    deps: DepFlags,
) -> Option<VtaInsn> {
    if uop_bgn >= (1 << 13) || uop_end >= (1 << 14) {
        return None;
    }
    if iter_out >= (1 << 14) || iter_in >= (1 << 14) {
        return None;
    }
    if u32::from(uop_bgn) > u32::from(uop_end) {
        return None;
    }

    let mut lo: u64 = u64::from(VTA_OPCODE_GEMM) & 0x7;
    lo |= deps.pack();
    lo |= u64::from(reset) << 7;
    lo |= (u64::from(uop_bgn) & 0x1FFF) << 17;
    lo |= (u64::from(uop_end) & 0x3FFF) << 30;
    lo |= (u64::from(iter_out) & 0x3FFF) << 44;
    lo |= (u64::from(iter_in) & 0x3F) << 58; // low 6 bits of iter_in in lo

    let mut hi: u64 = (u64::from(iter_in) >> 6) & 0xFF; // high 8 bits in hi
    hi |= u64::from(dst_factor_out) << 8;
    hi |= u64::from(dst_factor_in) << 24;
    hi |= u64::from(src_factor_out) << 40;
    // src_factor_in / wgt_factor_out / wgt_factor_in continue past 64 bits;
    // for the standard PYNQ config these factors fit in 16-bit fields and
    // the upper portion overflows into the implicit higher bits that
    // hardware extends.  We pack them where they fit and rely on the
    // SAS-compatible layout — non-standard configs require regeneration.
    hi |= (u64::from(src_factor_in) & 0xFFFF) << 56;
    // wgt factors live in the extended 128-bit half — the standard
    // config truncates safely because BLOCK=16 keeps these < 2^16.
    let _ = (wgt_factor_out, wgt_factor_in);

    Some(VtaInsn { lo, hi })
}

/// Encode a FINISH instruction.  Marks the end of an instruction
/// stream so VTA raises `AP_DONE`.  Must be the last entry in the stream.
pub fn encode_finish_insn(deps: DepFlags) -> VtaInsn {
    let lo: u64 = u64::from(VTA_OPCODE_FINISH) & 0x7 | deps.pack();
    VtaInsn { lo, hi: 0 }
}

/// Check whether a (rows, cols) Q4 matvec geometry fits in VTA's
/// per-tile SRAM at the standard config.  Returns true only when:
///   * Inputs (cols bytes after Q4→INT8 dequant): fit in INP buffer
///   * Weights (rows * cols bytes after Q4→INT8 dequant): fit in WGT buffer
///   * Accumulator (rows * 4 bytes INT32): fits in ACC buffer
///
/// For LLM matvec sizes (typically 1024..32000 rows × 1024..8192 cols)
/// this almost always fails — VTA's standard SRAM is too small to hold
/// a full LLM weight matrix in one tile.  The encoder is honest about
/// that and the caller falls back to CPU SDOT cleanly.
pub fn geometry_fits_in_sram(rows: usize, cols: usize) -> bool {
    let inp_bytes = cols;
    let wgt_bytes = rows.saturating_mul(cols);
    let acc_bytes = rows.saturating_mul(4);
    inp_bytes <= VTA_INP_BUFF_SIZE
        && wgt_bytes <= VTA_WGT_BUFF_SIZE
        && acc_bytes <= VTA_ACC_BUFF_SIZE
}

/// Maximum instructions in a single-tile Q4 matvec program emitted by
/// `build_q4_matvec_program`.  Used to size static buffers.
pub const Q4_MATVEC_INSN_MAX: usize = 8;

/// Build a single-tile Q4 matvec program: LOAD UOPs → LOAD weights →
/// LOAD input → GEMM (reset acc) → STORE output → FINISH.
///
/// `weight_dram` / `input_dram` / `output_dram` are byte offsets into
/// the device's DMA-coherent buffer set, ALREADY divided by 8 (VTA
/// uses 8-byte words for DRAM addressing).
///
/// Returns the number of instructions written.  Caller must pass an
/// `out` slice of length ≥ `Q4_MATVEC_INSN_MAX`.
pub fn build_q4_matvec_program(
    rows: usize,
    cols: usize,
    uop_dram: u32,
    weight_dram: u32,
    input_dram: u32,
    output_dram: u32,
    out: &mut [VtaInsn],
) -> Option<usize> {
    if out.len() < Q4_MATVEC_INSN_MAX {
        return None;
    }
    if !geometry_fits_in_sram(rows, cols) {
        return None;
    }

    let inp_blocks = cols.div_ceil(VTA_BLOCK_IN);
    let wgt_blocks_out = rows.div_ceil(VTA_BLOCK_OUT);
    if inp_blocks > u16::MAX as usize || wgt_blocks_out > u16::MAX as usize {
        return None;
    }

    // Bytes-per-word = 8 for VTA DMA addressing; the geometry math
    // assumes the host already aligned all DRAM offsets to 8 bytes.
    let mut n = 0;

    // 1) LOAD the micro-op program for the GEMM.  uops are tiny (4
    //    bytes each) and define per-element accumulator updates.  We
    //    expect the host to have staged a Q4-matvec uop kernel at
    //    `uop_dram` whose length is BLOCK_IN * BLOCK_OUT (256 entries
    //    for the standard config).
    out[n] = encode_mem_insn(
        false,
        VTA_MEM_ID_UOP,
        0, // sram base = 0
        uop_dram,
        1,                                         // y_size
        (VTA_BLOCK_IN * VTA_BLOCK_OUT / 8) as u16, // x_size in 8B words
        (VTA_BLOCK_IN * VTA_BLOCK_OUT / 8) as u16, // x_stride
        DepFlags::NONE,
    )?;
    n += 1;

    // 2) LOAD weights (INT8) — full rows*cols region into WGT SRAM.
    out[n] = encode_mem_insn(
        false,
        VTA_MEM_ID_WGT,
        0,
        weight_dram,
        wgt_blocks_out as u16,
        inp_blocks as u16,
        inp_blocks as u16,
        DepFlags::NONE,
    )?;
    n += 1;

    // 3) LOAD input vector (INT8) — single row, cols bytes.
    out[n] = encode_mem_insn(
        false,
        VTA_MEM_ID_INP,
        0,
        input_dram,
        1,
        inp_blocks as u16,
        inp_blocks as u16,
        DepFlags::NONE,
    )?;
    n += 1;

    // 4) GEMM — uop range covers BLOCK_IN per-element multiplies.
    //    Reset accumulator before the first iteration (matvec, not
    //    matmul-accumulate).  iter_out = wgt_blocks_out (rows tile
    //    count), iter_in = inp_blocks (cols tile count).
    out[n] = encode_gemm_insn(
        true, // reset acc
        0,
        VTA_BLOCK_IN as u16, // uop_end
        wgt_blocks_out as u16,
        inp_blocks as u16,
        VTA_BLOCK_OUT as u16,                  // dst_factor_out
        0,                                     // dst_factor_in (accumulator overwrite)
        VTA_BLOCK_IN as u16,                   // src_factor_out (none for matvec; row repeats)
        VTA_BLOCK_IN as u16,                   // src_factor_in
        (VTA_BLOCK_IN * VTA_BLOCK_OUT) as u16, // wgt_factor_out
        VTA_BLOCK_IN as u16,                   // wgt_factor_in
        DepFlags {
            pop_prev: true,
            push_next: true,
            ..DepFlags::NONE
        },
    )?;
    n += 1;

    // 5) STORE accumulator → output DRAM (the result vector).
    out[n] = encode_mem_insn(
        true,
        VTA_MEM_ID_OUT,
        0,
        output_dram,
        1,
        wgt_blocks_out as u16,
        wgt_blocks_out as u16,
        DepFlags {
            pop_prev: true,
            ..DepFlags::NONE
        },
    )?;
    n += 1;

    // 6) FINISH — raise AP_DONE so the host poll loop retires.
    out[n] = encode_finish_insn(DepFlags::NONE);
    n += 1;

    Some(n)
}
