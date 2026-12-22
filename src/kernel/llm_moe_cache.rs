//! Bounded LRU policy for per-expert NPU weight staging (pack v4 `MoE`).
//!
//! Pure leaf — zero kernel dependencies, host-testable via `#[path]` mount
//! (see `tests/kernel_unit_tests.rs`).  The kernel keeps the DMA buffers;
//! this module owns ONLY the admission/eviction bookkeeping: which staged
//! expert slices (keyed by their pack byte offset) fit the byte budget, and
//! which least-recently-used slices must be dropped to make room.
//!
//! Why this exists (2026-11-06): the dense-model staging caches
//! (`int8_weight_cache` etc.) are uncapped Vecs — sound when the resident
//! set converges to a dense model's fixed per-layer slices.  Under top-k `MoE`
//! routing the slice set is `layers × experts × projections` (3072 for
//! OLMoE-1B-7B, ≈ 6 GiB as int8), so expert staging MUST be budget-bounded
//! with eviction, and eviction must not strand memory: the kernel drops the
//! evicted entry's staged buffer via the `evict` callback (a `MODEL_HEAP`
//! `Vec` since 2026-11-09 — see `MoeExpertInt8Entry`).

extern crate alloc;

use alloc::vec::Vec;

/// One staged slice: caller-chosen key (pack byte offset of the slice),
/// resident bytes, and the last-use tick.
#[derive(Copy, Clone, Debug)]
struct LruEntry {
    key: u64,
    bytes: usize,
    last_used: u64,
}

/// Default staging budget: 256 MiB.  Sized to hold ~85 `OLMoE` expert
/// gate+up+down int8 stagings (~3 MB each) — over 8% of the 3072-slice
/// space, enough for the hot set of a bursty conversation without
/// threatening the low-heap staging headroom the 2026-10-02 OOM came from.
/// Used where staged bytes come from the LOW heap (no high-DRAM window).
pub const DEFAULT_BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// Default for `npu-high-dram-model-heap` builds (2026-11-09): 1 GiB.
/// Board find: the per-TOKEN expert working set is ~790 MiB int8
/// (16 layers × 8 experts × 3 slices × ~2 MiB), so the 256 MiB default
/// re-staged ~2/3 of every token's slices — 26 s/tok measured with
/// `npu moe-experts on`, all staging, no reuse.  1 GiB holds one token's
/// full route set plus churn margin and fits the ~1.4 GiB the `MODEL_HEAP`
/// has free after the resident Q2S pack + parked planner; admission
/// failure degrades to the CPU slice path, never an error.
pub const HIGH_HEAP_BUDGET_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpertStageStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub budget_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    /// Inserts refused because the single slice exceeds the whole budget.
    pub oversized: u64,
}

pub struct ExpertStageLru {
    budget_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: Vec<LruEntry>,
    hits: u64,
    misses: u64,
    evictions: u64,
    oversized: u64,
}

impl ExpertStageLru {
    /// `const` so `EngineState::new()` (a const fn) can build it.
    pub const fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            tick: 0,
            entries: Vec::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            oversized: 0,
        }
    }

    /// Touch `key` on hit.  Returns true when the slice is staged.
    pub fn lookup(&mut self, key: u64) -> bool {
        self.tick += 1;
        if let Some(e) = self.entries.iter_mut().find(|e| e.key == key) {
            e.last_used = self.tick;
            self.hits += 1;
            true
        } else {
            self.misses += 1;
            false
        }
    }

    /// Admit `key` occupying `bytes`.  Evicts least-recently-used entries
    /// (oldest `last_used`; ties toward the FRONT of the Vec for
    /// determinism) until the slice fits the budget, reporting each evicted
    /// key to `evict` (the kernel frees the matching DMA buffer there).
    /// Returns false — admitting nothing — when the slice alone exceeds the
    /// budget (evicting everything could never make it fit).
    pub fn insert(&mut self, key: u64, bytes: usize, evict: &mut dyn FnMut(u64)) -> bool {
        self.tick += 1;
        if bytes > self.budget_bytes {
            self.oversized += 1;
            return false;
        }
        // Re-insert of a live key: just refresh and grow/shrink accounting.
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            self.used_bytes -= self.entries[pos].bytes;
            self.entries[pos] = LruEntry {
                key,
                bytes,
                last_used: self.tick,
            };
            self.used_bytes += bytes;
            return true;
        }
        while self.used_bytes + bytes > self.budget_bytes {
            let Some((victim_pos, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
            else {
                break; // empty and still over budget cannot happen (checked above)
            };
            let victim = self.entries.remove(victim_pos);
            self.used_bytes -= victim.bytes;
            self.evictions += 1;
            evict(victim.key);
        }
        self.entries.push(LruEntry {
            key,
            bytes,
            last_used: self.tick,
        });
        self.used_bytes += bytes;
        true
    }

    /// Resize the budget, evicting LRU-first until the contents fit.
    pub fn set_budget(&mut self, budget_bytes: usize, evict: &mut dyn FnMut(u64)) {
        self.budget_bytes = budget_bytes;
        while self.used_bytes > self.budget_bytes {
            let Some((victim_pos, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
            else {
                break;
            };
            let victim = self.entries.remove(victim_pos);
            self.used_bytes -= victim.bytes;
            self.evictions += 1;
            evict(victim.key);
        }
    }

    /// Drop everything, reporting each key to `evict`.
    pub fn clear(&mut self, evict: &mut dyn FnMut(u64)) {
        for e in self.entries.drain(..) {
            evict(e.key);
        }
        self.used_bytes = 0;
    }

    /// Remove `key` outright (no eviction accounting).  Used by the kernel
    /// when a slice was ADMITTED but its backing allocation or fill failed:
    /// the old rollback re-inserted the key with 0 bytes, which left a
    /// phantom entry the next `lookup` would "hit", retry the failed alloc
    /// every token, and — worst — evict REAL entries to make room for the
    /// phantom (board-observed OOM churn, 2026-11-07).  Removing the key is
    /// the honest rollback: the next access is a clean miss.
    pub fn remove(&mut self, key: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            let e = self.entries.remove(pos);
            self.used_bytes -= e.bytes;
            true
        } else {
            false
        }
    }

    pub fn stats(&self) -> ExpertStageStats {
        ExpertStageStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            budget_bytes: self.budget_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            oversized: self.oversized,
        }
    }
}
