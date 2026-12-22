//! INT8 M>1 regcmd synthesis and prefill geometry for RKNPU2.
//!
//! Derived from the ISC-licensed oRKLLM/ork-driver INT8 implementation:
//! <https://github.com/oRKLLM/ork-driver/tree/main/src/npu/i8>
//!
//! Copyright (c) 2025-2026 Michael Fischer / oRKLLM
//!
//! Permission to use, copy, modify, and/or distribute this software for any
//! purpose with or without fee is hereby granted, provided that the above
//! copyright notice and this permission notice appear in all copies.
//!
//! THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
//! WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
//! MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
//! SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//! WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
//! ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR
//! IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

#![allow(clippy::unreadable_literal)] // Keep the upstream register template byte-comparable.

use super::int8_layout::tile_index;

pub const REGCMD_WORDS: usize = 224;
pub const REGCMD_BYTES: usize = REGCMD_WORDS * 4;
/// Register entries ahead of the 4-entry PC tail (next-address, regcfg
/// amount, version, op-enable).
pub const REGCFG_ENTRIES: usize = REGCMD_WORDS / 2 - 4;
/// Slice length the dispatcher hands to `job::pc_data_amount`.  That formula
/// (`len / 8 - 8` register entries) was fitted to the generated M=1 blobs:
/// 104 register entries + tail + 4 zero entries of padding in 896 bytes.
/// This template is the same 896 bytes but carries 108 register entries and
/// NO padding, so its own length programs `PC_DATA_AMOUNT` = 53 and the PC
/// unit stops four entries short - it never fetches the op-enable entry and
/// the job never reaches DPU-done (board 2026-12-05, `DigiCyst`: all three
/// `npu int8-batched-selftest 8` forms timed out, `dispatch_err=1`, 6.0 s =
/// grouped 3 s + sequential 3 s).  Four zero entries of padding restore the
/// convention: amount 55 = 112 fetched entries.
pub const SUBMIT_BYTES: usize = REGCMD_BYTES + 32;
pub const MAX_SINGLE_TASK_ROWS: usize = 8192;
/// Hard ceiling on tokens per submit: the K=1024 schedule cap (5 groups of
/// 64).  The cap that applies is per shape (`max_m`): `mg_max * 64`, e.g. 192
/// at K=1536, 128 at K=2048, 64 at K=4096 - upstream's validated M-tile
/// bound, its main prefill lever (every submit re-streams the whole weight).
pub const PREFILL_MAX_M: usize = 320;
/// Cap for K outside the schedule (small or non-512-multiple K, e.g. the
/// 0.5B's 896): the fixed template constants are only proven to M=64.
pub const UNSCHEDULED_MAX_M: usize = 64;
/// Tile size the engine uses unless `npu prefill-batch m <n>` raises it; the
/// only size run end to end on silicon so far (board 2026-12-05).
pub const DEFAULT_TILE_M: usize = 192;
pub const K_CHUNK: usize = 1024;
const CBUF_ELEMENTS: usize = 360448;

const CNA: u32 = 0x0201;
const CORE: u32 = 0x0801;
const DPU: u32 = 0x1001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KChunk {
    pub start: usize,
    /// Real columns in this chunk.
    pub len: usize,
    /// K the NPU task runs at: `len`, or `K_CHUNK` for every chunk of a
    /// K-chunked shape.  The last chunk (8960 -> 768 real columns) is padded
    /// with zero weights and zero activations, which add nothing to the
    /// sums, so every chunk is a SCHEDULED K=1024 task: one proven constant
    /// set and the 320-token cap instead of the unscheduled 64.
    pub task_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NSplit {
    pub row_start: usize,
    pub rows: usize,
}

#[inline]
pub const fn scheduled(k: usize) -> bool {
    k >= 512 && k <= 4096 && k.is_multiple_of(512)
}

/// One full-K task serves K <= 1024 and every scheduled K (multiples of 512
/// up to 4096), exactly the upstream full-K gate (`K % 512 == 0 && K <=
/// 4096`).  Such shapes read the M=1 staged weights in place: no repack and
/// no partial sums.  Only wider K (Qwen's 8960 down projection) is cut into
/// `K_CHUNK` pieces.  2026-12-05: K=1536 was previously cut into 1024 + 512,
/// which repacked every Qwen projection on every dispatch.
#[inline]
pub const fn full_k(cols: usize) -> bool {
    cols <= K_CHUNK || scheduled(cols)
}

pub fn k_chunk_count(cols: usize) -> Option<usize> {
    if cols == 0 || !cols.is_multiple_of(32) {
        return None;
    }
    if full_k(cols) {
        return Some(1);
    }
    Some(cols.div_ceil(K_CHUNK))
}

/// Columns of the K-chunk repack: `cols` rounded up to whole chunks.
pub fn padded_cols(cols: usize) -> Option<usize> {
    let count = k_chunk_count(cols)?;
    Some(if count == 1 { cols } else { count * K_CHUNK })
}

/// Widest task K `k_chunk` returns for this K.
pub const fn max_chunk_len(cols: usize) -> usize {
    if full_k(cols) {
        cols
    } else {
        K_CHUNK
    }
}

pub fn k_chunk(cols: usize, index: usize) -> Option<KChunk> {
    let count = k_chunk_count(cols)?;
    if index >= count {
        return None;
    }
    if count == 1 {
        return Some(KChunk {
            start: 0,
            len: cols,
            task_len: cols,
        });
    }
    let start = index * K_CHUNK;
    Some(KChunk {
        start,
        len: if cols - start < K_CHUNK {
            cols - start
        } else {
            K_CHUNK
        },
        task_len: K_CHUNK,
    })
}

pub fn chunk_rows(rows: usize) -> Option<usize> {
    if rows == 0 || !rows.is_multiple_of(32) {
        return None;
    }
    if rows <= MAX_SINGLE_TASK_ROWS {
        return Some(rows);
    }
    let mut candidate = MAX_SINGLE_TASK_ROWS;
    while candidate > 32 {
        if rows.is_multiple_of(candidate) {
            return Some(candidate);
        }
        candidate -= 32;
    }
    Some(32)
}

pub fn n_splits(rows: usize) -> Option<[NSplit; 3]> {
    if rows == 0 || !rows.is_multiple_of(32) {
        return None;
    }
    let each = (rows / 3).div_ceil(32) * 32;
    if each == 0 || each > MAX_SINGLE_TASK_ROWS {
        return None;
    }
    let first = rows.min(each);
    let second = (rows - first).min(each);
    Some([
        NSplit {
            row_start: 0,
            rows: first,
        },
        NSplit {
            row_start: first,
            rows: second,
        },
        NSplit {
            row_start: first + second,
            rows: rows - first - second,
        },
    ])
}

fn schedule_constants(k: usize, m: usize) -> (u32, u32, usize) {
    if !scheduled(k) {
        return (0xb1, 16 * (m + 1) as u32, UNSCHEDULED_MAX_M);
    }
    let r_exact = (2 * CBUF_ELEMENTS) / k;
    let mut r = 1usize;
    while r * 2 <= r_exact.max(1) {
        r *= 2;
    }
    let base = (192 * 512 - 15 * k) / 512;
    let slope = 15 * k / 512;
    let mg = m.div_ceil(64);
    let v = base.saturating_sub(slope * (mg - 1)).max(0x1b);
    let max_groups = if base >= 0x1b {
        (base - 0x1b) / slope + 1
    } else {
        0
    };
    let rows = (m + 1).min(r);
    (v as u32, 16 * rows as u32, (max_groups * 64).max(1))
}

pub fn schedule_max_m(cols: usize) -> Option<usize> {
    let chunks = k_chunk_count(cols)?;
    let mut i = 0;
    let mut cap = usize::MAX;
    while i < chunks {
        let chunk = k_chunk(cols, i)?;
        let (_, _, m) = schedule_constants(chunk.task_len, 1);
        cap = cap.min(m);
        i += 1;
    }
    Some(cap)
}

pub fn max_m(cols: usize) -> Option<usize> {
    Some(schedule_max_m(cols)?.min(PREFILL_MAX_M))
}

pub fn prefill_m(shapes: &[(usize, usize)]) -> Option<usize> {
    let mut cap = PREFILL_MAX_M;
    for &(rows, cols) in shapes {
        chunk_rows(rows)?;
        cap = cap.min(max_m(cols)?);
    }
    (cap > 1).then_some(cap)
}

fn set_reg(rc: &mut [u32; REGCMD_WORDS], block: u32, reg: u32, value: u32) -> bool {
    let mut found = false;
    for pair in rc.chunks_exact_mut(2) {
        if pair[0] & 0xffff == reg && pair[1] >> 16 == block {
            pair[0] = reg | (value << 16);
            pair[1] = (block << 16) | (value >> 16);
            found = true;
        }
    }
    found
}

fn patch(rc: &mut [u32; REGCMD_WORDS], block: u32, reg: u32, value: u32) -> Result<(), ()> {
    if set_reg(rc, block, reg, value) {
        Ok(())
    } else {
        Err(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn synthesize(
    m: usize,
    rows: usize,
    cols: usize,
    output_stride: usize,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
    rc: &mut [u32; REGCMD_WORDS],
) -> Result<(), ()> {
    if m == 0
        || rows == 0
        || !rows.is_multiple_of(32)
        || rows > MAX_SINGLE_TASK_ROWS
        || cols == 0
        || !cols.is_multiple_of(32)
        || output_stride < rows
        || !output_stride.is_multiple_of(4)
        || m > schedule_max_m(cols).ok_or(())?
        || k_chunk_count(cols).ok_or(())? != 1
    {
        return Err(());
    }
    *rc = TEMPLATE;
    let m32 = m as u32;
    let n32 = rows as u32;
    let k32 = cols as u32;
    let stride32 = output_stride as u32;
    let (con0, con2, _) = schedule_constants(cols, m);
    for (block, reg, value) in [
        (CNA, 0x1024, ((k32 - 1) << 16) | k32),
        (CNA, 0x1030, k32 * n32),
        (CNA, 0x1034, k32),
        (CNA, 0x1044, k32.div_ceil(64)),
        (CNA, 0x1088, k32),
        (CNA, 0x107c, k32 / 16),
        (CNA, 0x1020, 0x10000 | m32),
        (CNA, 0x1084, 0x10000 | m32),
        (CNA, 0x102c, m32),
        (DPU, 0x4034, m32 - 1),
        (DPU, 0x405c, (m32 - 1) << 16),
        (CORE, 0x3014, (m32 - 1) << 16),
        (DPU, 0x403c, ((stride32 - 1) << 16) | (n32 - 1)),
        (DPU, 0x4058, n32 - 1),
        (DPU, 0x4038, ((stride32 / 4 - 1) << 16) | (n32 / 4 - 1)),
        (CNA, 0x1038, 0x1010000 | n32),
        (CORE, 0x3018, n32 - 1),
        (CNA, 0x1010, con2),
        (CNA, 0x1040, con0),
        (CNA, 0x1070, input_pa),
        (CNA, 0x1110, weight_pa),
        (DPU, 0x4020, output_pa),
    ] {
        patch(rc, block, reg, value)?;
    }
    Ok(())
}

pub fn write_bytes(rc: &[u32; REGCMD_WORDS], out: &mut [u8]) -> bool {
    if out.len() < REGCMD_BYTES {
        return false;
    }
    for (i, word) in rc.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    // Zero the `SUBMIT_BYTES` padding when the caller's buffer has room for
    // it: pooled DMA buffers are reused and are not zeroed on lease.
    let pad_end = out.len().min(SUBMIT_BYTES);
    out[REGCMD_BYTES..pad_end].fill(0);
    true
}

/// Repack a whole native-tiled matrix into its K chunks, chunk `i` starting
/// at byte `rows * k_chunk(cols, i).start` of `out` (`rows * padded_cols`
/// bytes in all).  Done once per staged matrix so a dispatch only patches addresses.
pub fn pack_all_k_chunks(source: &[i8], rows: usize, cols: usize, out: &mut [i8]) -> bool {
    let Some(count) = k_chunk_count(cols) else {
        return false;
    };
    let Some(padded) = padded_cols(cols) else {
        return false;
    };
    if out.len() < rows * padded {
        return false;
    }
    for i in 0..count {
        let Some(chunk) = k_chunk(cols, i) else {
            return false;
        };
        let dst = &mut out[rows * chunk.start..rows * (chunk.start + chunk.task_len)];
        if !pack_k_chunk(source, rows, cols, chunk, dst) {
            return false;
        }
    }
    true
}

pub fn pack_k_chunk(
    source: &[i8],
    rows: usize,
    cols: usize,
    chunk: KChunk,
    out: &mut [i8],
) -> bool {
    if rows == 0
        || !rows.is_multiple_of(32)
        || chunk.start >= cols
        || chunk.len == 0
        || !chunk.len.is_multiple_of(32)
        || chunk.start + chunk.len > cols
        || chunk.task_len < chunk.len
        || !chunk.task_len.is_multiple_of(32)
        || source.len() < rows * cols
        || out.len() < rows * chunk.task_len
    {
        return false;
    }
    let task_tiles = chunk.task_len / 32;
    for nt in 0..rows / 32 {
        for kt in 0..task_tiles {
            let dst = (nt * task_tiles + kt) * 1024;
            if kt < chunk.len / 32 {
                let src = tile_index(nt * 32, chunk.start + kt * 32, cols);
                out[dst..dst + 1024].copy_from_slice(&source[src..src + 1024]);
            } else {
                out[dst..dst + 1024].fill(0);
            }
        }
    }
    true
}

const TEMPLATE: [u32; REGCMD_WORDS] = [
    0x00b11040, 0x02010000, 0x00001104, 0x02010000, 0x00001100, 0x02010000, 0x0000100c, 0x02012000,
    0x000e4004, 0x10010000, 0x0000100c, 0x02012000, 0x00501010, 0x02010000, 0x00091014, 0x02010000,
    0x00041020, 0x02010001, 0x00201024, 0x0201001f, 0x00011028, 0x02010000, 0x0004102c, 0x02010000,
    0x04001030, 0x02010000, 0x00201034, 0x02010000, 0x00201038, 0x02010101, 0x00b11040, 0x02010000,
    0x00011044, 0x02010000, 0x000b104c, 0x02010000, 0x00001050, 0x02010001, 0x00001054, 0x02010001,
    0x00001058, 0x02010001, 0x0000105c, 0x02010001, 0x00001060, 0x02010000, 0x00001064, 0x02010000,
    0x00001068, 0x02010000, 0x40001070, 0x0201fffe, 0x00001074, 0x02010000, 0x000f1078, 0x0201000f,
    0x0002107c, 0x02010000, 0x00001080, 0x02010000, 0x00041084, 0x02010001, 0x00201088, 0x02010000,
    0x00001100, 0x02010000, 0x00001104, 0x02010000, 0x50001110, 0x0201fffe, 0x00001140, 0x02010000,
    0x00001144, 0x02010000, 0x00001148, 0x02010000, 0x0000114c, 0x02010000, 0x00001150, 0x02010000,
    0x00001154, 0x02010000, 0x00001158, 0x02010000, 0x0000115c, 0x02010000, 0x00001160, 0x02010000,
    0x00001164, 0x02010000, 0x00001168, 0x02010000, 0x0000116c, 0x02010000, 0x00001170, 0x02010000,
    0x00001174, 0x02010000, 0x00001178, 0x02010000, 0x0000117c, 0x02010000, 0x00001180, 0x02010000,
    0x00001184, 0x02010000, 0x00013010, 0x08010000, 0x00003014, 0x08010003, 0x001f3018, 0x08010000,
    0x0000301c, 0x08010000, 0x00003030, 0x08010000, 0x01e4400c, 0x10010000, 0x00004010, 0x10018000,
    0x00004014, 0x10010000, 0x20004020, 0x1001fffe, 0x00104024, 0x10010000, 0x00004030, 0x10010000,
    0x00034034, 0x10010000, 0x00074038, 0x10010007, 0x001f403c, 0x1001001f, 0x00534040, 0x10010000,
    0x00004044, 0x10010000, 0x00004048, 0x10010000, 0x0000404c, 0x10010000, 0x07fc4050, 0x10010000,
    0x00004054, 0x10010000, 0x001f4058, 0x10010000, 0x0000405c, 0x10010003, 0x00534060, 0x10010000,
    0x00004064, 0x10010000, 0x00004068, 0x10010000, 0x0000406c, 0x10010000, 0x03834070, 0x10010000,
    0x00004074, 0x10010000, 0x00014078, 0x10010000, 0x0000407c, 0x10010000, 0x00004080, 0x10010000,
    0x00014084, 0x10010000, 0x00004088, 0x10010000, 0x00004090, 0x10010000, 0x00004094, 0x10010000,
    0x00004098, 0x10010000, 0x0000409c, 0x10010000, 0x000040a0, 0x10010000, 0x000040a4, 0x10010000,
    0x000040a8, 0x10010000, 0x000040ac, 0x10010000, 0x008040c0, 0x10010000, 0x000040c4, 0x10010000,
    0x00004100, 0x10010000, 0x00004104, 0x10010000, 0x00004108, 0x10010000, 0x0000410c, 0x10010000,
    0x00004110, 0x10010000, 0x00004114, 0x10010000, 0x00004118, 0x10010000, 0x0000411c, 0x10010000,
    0x00004120, 0x10010000, 0x00004124, 0x10010000, 0x00004128, 0x10010000, 0x0000412c, 0x10010000,
    0x00000000, 0x00000000, 0x00000014, 0x01010000, 0x00000000, 0x00410000, 0x000d0008, 0x00810000,
];
