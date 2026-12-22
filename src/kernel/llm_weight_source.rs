//! Small helpers for streamed local-LLM weight reads.
//!
//! Kept kernel-import-free so host tests can pin the range math used by the
//! board disk-blob reader without mounting the full LLM engine.

#![allow(dead_code)]

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ReadWindow {
    pub aligned_start: usize,
    pub valid_len: usize,
    pub read_len: usize,
}

/// Pick the disk-blob streaming-window size: **resident-if-fits**.
///
/// If the whole pack fits in half the LLM memory budget, use the pack size
/// itself as the window — the first forward pass then streams every byte
/// exactly once and all later passes run at RAM speed (the ≥10× first-token
/// lever on storage-starved boards).  The half-budget rule leaves the other
/// half for the KV cache, f32 workspaces, tokenizer and the rest of the
/// kernel; `memory_budget_ok` (which sees the model geometry) remains the
/// hard gate and the caller shrinks back to `default_window` if it fails.
pub fn effective_window_bytes(
    pack_bytes: usize,
    default_window: usize,
    budget_bytes: u64,
) -> usize {
    if pack_bytes == 0 {
        return default_window;
    }
    if (pack_bytes as u64) <= budget_bytes / 2 {
        pack_bytes
    } else {
        default_window
    }
}

/// What the disk-blob reader does when the RESIDENT-sized window allocation
/// fails (the budget said the pack fits, the heap had no such block).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ResidentAllocFailure {
    /// Dense pack under the require-resident policy: refuse loudly
    /// (`PackNotResident`) — the 2026-08-23 silent-degrade guard.
    RefuseNotResident,
    /// Fall back to the plain streaming window and keep loading.
    Stream,
    /// Even the default streaming window could not be allocated.
    OutOfMemory,
}

/// Decide the resident-allocation-failure outcome.
///
/// `window_was_resident` MUST be sampled BEFORE the caller probes the pack
/// header for `is_moe`: that probe reads through the same window, and its
/// own allocation-failure path already shrinks the window to the default.
/// Asking "did the shrink do anything?" afterwards answered `false` and the
/// load died with `memory-budget-exceeded` instead of streaming (board
/// 2026-11-13, `OLMoE` Q3S 2.86 GiB into a fragmented 4 GiB high-DRAM
/// window; the QEMU stream gates never reached this branch because their
/// packs exceed budget/2 and choose streaming up front).
pub fn resident_alloc_failure_action(
    require_resident: bool,
    is_moe: bool,
    window_was_resident: bool,
) -> ResidentAllocFailure {
    if require_resident && !is_moe {
        ResidentAllocFailure::RefuseNotResident
    } else if window_was_resident {
        ResidentAllocFailure::Stream
    } else {
        ResidentAllocFailure::OutOfMemory
    }
}

/// How a pack that wants to be resident gets its contiguous block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ResidentRoomPlan {
    /// The heap already has a large-enough block.
    Fits,
    /// Only evicting the parked planner produces the block.
    EvictPlanner,
    /// No block even with the planner gone — evicting would lose the
    /// planner for nothing, so nothing is evicted.
    Fragmented,
}

/// Pick the cheapest action that yields one `pack_bytes` block.
///
/// `largest_now` is the heap's largest allocatable block with the outgoing
/// live model already dropped; `largest_without_planner` is the simulated
/// figure with the parked planner's buffers freed as well (`None` when no
/// planner is parked).  The allocator rounds requests up to a usize
/// multiple, so the comparison does too.
pub fn resident_room_plan(
    pack_bytes: usize,
    largest_now: usize,
    largest_without_planner: Option<usize>,
) -> ResidentRoomPlan {
    let need = pack_bytes.saturating_add(7) & !7;
    if largest_now >= need {
        ResidentRoomPlan::Fits
    } else if largest_without_planner.is_some_and(|l| l >= need) {
        ResidentRoomPlan::EvictPlanner
    } else {
        ResidentRoomPlan::Fragmented
    }
}

/// The window that follows `cur_start + cur_valid` in a sequential sweep of
/// the pack — what the prefetch worker should read next while compute
/// consumes the current window.  `None` at end-of-pack.
pub fn next_sequential_window(
    pack_bytes: usize,
    sector_size: usize,
    window_bytes: usize,
    cur_start: usize,
    cur_valid: usize,
) -> Option<ReadWindow> {
    let next_start = cur_start.checked_add(cur_valid)?;
    if next_start >= pack_bytes || sector_size == 0 {
        return None;
    }
    // Anchor with a 1-byte request; `compute_read_window` expands it to the
    // full window (clamped to the pack tail).
    compute_read_window(pack_bytes, sector_size, window_bytes, next_start, 1)
}

pub fn compute_read_window(
    pack_bytes: usize,
    sector_size: usize,
    window_bytes: usize,
    offset: usize,
    len: usize,
) -> Option<ReadWindow> {
    if sector_size == 0 {
        return None;
    }
    let end = offset.checked_add(len)?;
    if end > pack_bytes {
        return None;
    }

    let aligned_start = offset / sector_size * sector_size;
    // The window must cover the ALIGNMENT SKEW as well as `len` — a
    // non-sector-aligned request with `len >= window_bytes` otherwise
    // overruns the read buffer by up to `sector_size - 1` bytes (board
    // panic 2026-11-07: MoE Q4 slice fills are the first callers whose
    // `len` exceeds the default window; the old per-row reads were small
    // enough that the skew never mattered).
    let skew = offset - aligned_start;
    let min_window = window_bytes.max(skew + len);
    let valid_len = min_window.min(pack_bytes - aligned_start);
    let read_sectors = valid_len.div_ceil(sector_size);
    Some(ReadWindow {
        aligned_start,
        valid_len,
        read_len: read_sectors.checked_mul(sector_size)?,
    })
}

// ── `llm verify disk` (2026-11-15) ──────────────────────────────────────────
// Board: a boot-loaded dense Qwen decoded garbage on BOTH the NPU and CPU
// paths while `npu-validate` (NPU vs CPU over the SAME resident bytes) passed,
// and a re-open from SD fixed it.  `llm verify` (one CRC) can only say "the
// resident pack differs"; this accumulator says WHERE and HOW: the shape of
// the damage (8 MiB-chunk tails = the SD read path; one contiguous span =
// a stray writer) names the culprit class.

/// Damaged spans kept with their offsets; later ones are only counted.
pub const PACK_DIFF_MAX_RUNS: usize = 16;

/// One span of differing bytes: `[start, end)` in pack-byte offsets, with
/// `diff_bytes` of them actually differing (matching gaps up to the merge
/// distance are folded into the span).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffRun {
    pub start: usize,
    pub end: usize,
    pub diff_bytes: u64,
}

/// Streaming RAM-vs-disk comparison of a pack, fed chunk by chunk in
/// ascending offset order.  A run stays open across chunk boundaries.
pub struct PackDiff {
    merge_gap: usize,
    pub compared_bytes: u64,
    pub diff_bytes: u64,
    pub runs: u64,
    /// The widest span seen (by `end - start`), even past the stored cap.
    pub max_run: DiffRun,
    stored: [DiffRun; PACK_DIFF_MAX_RUNS],
    stored_len: usize,
    cur: Option<DiffRun>,
    /// `cur` is mirrored in `stored[stored_len - 1]`.
    cur_stored: bool,
}

impl PackDiff {
    /// `merge_gap`: up to this many matching bytes between two differing
    /// bytes keep them in one run.
    pub const fn new(merge_gap: usize) -> Self {
        Self {
            merge_gap,
            compared_bytes: 0,
            diff_bytes: 0,
            runs: 0,
            max_run: DiffRun {
                start: 0,
                end: 0,
                diff_bytes: 0,
            },
            stored: [DiffRun {
                start: 0,
                end: 0,
                diff_bytes: 0,
            }; PACK_DIFF_MAX_RUNS],
            stored_len: 0,
            cur: None,
            cur_stored: false,
        }
    }

    pub fn is_clean(&self) -> bool {
        self.diff_bytes == 0
    }

    /// Runs with offsets (the first `PACK_DIFF_MAX_RUNS`), the open one included.
    pub fn stored_runs(&self) -> &[DiffRun] {
        &self.stored[..self.stored_len]
    }

    /// Compare `ram` against `disk` (equal lengths; the shorter one bounds
    /// the comparison) at pack offset `base`.
    pub fn add_chunk(&mut self, base: usize, ram: &[u8], disk: &[u8]) {
        let len = ram.len().min(disk.len());
        self.compared_bytes += len as u64;
        // Fast path: equal 4 KiB blocks are skipped with one slice compare
        // (memcmp); only a differing block is walked byte by byte.
        const BLOCK: usize = 4096;
        let mut off = 0;
        while off < len {
            let end = (off + BLOCK).min(len);
            if ram[off..end] != disk[off..end] {
                for i in off..end {
                    if ram[i] != disk[i] {
                        self.note_diff(base + i);
                    }
                }
            }
            off = end;
        }
    }

    fn note_diff(&mut self, at: usize) {
        self.diff_bytes += 1;
        if let Some(mut run) = self.cur {
            if at >= run.end && at - run.end <= self.merge_gap {
                run.end = at + 1;
                run.diff_bytes += 1;
                self.set_cur(run);
                return;
            }
        }
        self.runs += 1;
        let run = DiffRun {
            start: at,
            end: at + 1,
            diff_bytes: 1,
        };
        if self.stored_len < PACK_DIFF_MAX_RUNS {
            self.stored_len += 1;
            self.cur_stored = true;
        } else {
            self.cur_stored = false;
        }
        self.set_cur(run);
    }

    fn set_cur(&mut self, run: DiffRun) {
        self.cur = Some(run);
        if self.cur_stored {
            self.stored[self.stored_len - 1] = run;
        }
        if run.end - run.start > self.max_run.end - self.max_run.start {
            self.max_run = run;
        } else if run.start == self.max_run.start {
            // Same run grew in diff_bytes without widening.
            self.max_run = run;
        }
    }
}
