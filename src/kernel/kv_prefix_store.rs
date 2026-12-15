//! Chain-hashed KV prefix block store — the "memorize" half of prefill
//! avoidance (2026-10-20).
//!
//! `kv_snapshot.rs` covers four byte-stable WHOLE prefixes; this module
//! generalizes that to any previously computed prefix by storing the KV
//! rows of fixed 64-token blocks keyed by a hash chain (`RadixAttention`
//! semantics, `TokenChunkCache` mechanics).  A later prompt that shares a
//! prefix with anything ever captured restores those rows from RAM instead
//! of re-forwarding them through the NPU/CPU GEMV path (~335 ms/token on
//! the 5B — prefill is N sequential M=1 GEMV forwards, weight-streaming
//! bound; batched M>1 GEMM is board-refuted, `docs/npu/BATCHED_PREFILL_GEMM.md`).
//!
//! SOUNDNESS INVARIANT (do not weaken): a token's KV depends on the ENTIRE
//! preceding context — attention over all previous tokens plus
//! absolute-position `RoPE` (`apply_rope`, `llm_engine.rs`).  Per-word or
//! mid-sequence caching is therefore unsound; only contiguous-from-position-0
//! prefixes are representable here, and the chain hash enforces that BY
//! CONSTRUCTION: block i's key commits to block i-1's key (and transitively
//! to the model identity seed as block 0's parent), so an entry can only be
//! found by walking from position 0 through every intermediate block.  There
//! is deliberately NO API that restores a block at a non-zero absolute start
//! or under a different parent — `resolve` always starts the walk at the
//! model seed, and `restore_plan` always writes blocks in order from row 0.
//!
//! Eviction is LRU by resident bytes under a configurable budget, and
//! evicting a block recursively drops its children: their chain hash commits
//! to the evicted parent, so without the parent they can never be resolved
//! again and would only squat on budget.  Inserts of non-root blocks whose
//! parent is absent are refused for the same reason (an orphan is provably
//! unreachable — fail-soft, the engine re-captures parent-first on the next
//! prefill anyway).
//!
//! Memory math (KV bytes/token = layers x `kv_heads` x `head_size` x 2 x f32):
//! Qwen2.5-1.5B: 28x2x128 = 56 KiB/token, 3.5 MiB per 64-token block;
//! TinyLlama-1.1B: 22x4x64 = 44 KiB/token.  Hence the budgets below are
//! hard caps, not targets — the engine routes the blocks through `MODEL_HEAP`
//! and every allocation is `try_reserve`'d, fail-soft (insert failure = skip
//! caching, never abort the inference that produced the KV).
//!
//! Every entry carries the `backend_tag` that was live at capture:
//! NPU-int8, CPU-f32 and W4A4 KV bytes differ, and a restore across
//! backends would be silent corruption (the persisted-snapshot spec exists
//! for exactly this class), so `resolve` rejects mismatched tags.
//!
//! Leaf module with NO kernel-internal imports beyond the equally-pure
//! `kv_snapshot` (whose `KvGeometry` math and FNV-1a-64 constants this
//! reuses), so host unit tests mount the real source via `#[path]` (see
//! `tests/kernel_unit_tests.rs`, `kv_prefix_store_tests`).  The engine owns
//! the `MODEL_HEAP` allocation route, the backend tag, the tick source, and
//! the capture/restore call sites inside `generate()`.

extern crate alloc;

use alloc::vec::Vec;

use crate::kernel::kv_snapshot::KvGeometry;

/// Tokens per block.  64 matches the `RadixAttention` grain and keeps the
/// per-block FNV walk + exact-compare cheap; the tail of a prompt shorter
/// than one block (or its sub-block remainder) is simply never cached.
pub const BLOCK_TOKENS: usize = 64;

/// Default resident-byte budget: 256 MiB ≈ 4,500 tokens / ~70 blocks of
/// 1.5B KV.  Only sane on the `MODEL_HEAP` route; the engine caps to
/// [`LOW_HEAP_BUDGET_BYTES`] on non-`npu-high-dram-model-heap` builds.
pub const DEFAULT_BUDGET_BYTES: usize = 256 << 20;

/// Budget cap for builds that must share the 2.81 GiB low heap with weight
/// staging (the 2026-10-02 staging-OOM latch incident class): 32 MiB.
pub const LOW_HEAP_BUDGET_BYTES: usize = 32 << 20;

/// FNV-1a-64 constants — the same public-domain Fowler-Noll-Vo values
/// `kv_snapshot` uses (deterministic across platforms, no seed state).
const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Mix one u64 into an in-progress FNV-1a hash (byte-wise, little-endian) —
/// mirrors `kv_snapshot`'s private mixer; duplicated because the chain hash
/// must stay stable regardless of what `kv_snapshot` exposes.
fn mix_u64(mut h: u64, v: u64) -> u64 {
    for b in v.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

/// Block chain key: FNV-1a-64 over the PARENT chain hash, the block length,
/// and this block's token ids (each id as 4 LE bytes — token ids only,
/// never text).  Block 0's parent is the model identity seed
/// (`kv_snapshot::model_identity_seed`), so the whole chain also commits to
/// the pack identity + KV geometry.
pub fn block_chain_hash(parent_chain: u64, block_tokens: &[u32]) -> u64 {
    let mut h = mix_u64(FNV1A64_OFFSET, parent_chain);
    h = mix_u64(h, block_tokens.len() as u64);
    for &t in block_tokens {
        h = mix_u64(h, u64::from(t));
    }
    h
}

/// f32 elements of one 64-token block for ONE of K or V, stored compact as
/// `[layer][kv_head][64][head_size]` (same head-contiguous segment order as
/// the live caches, just with a 64-row segment stride).
pub fn block_elems(geo: &KvGeometry) -> usize {
    geo.layers * geo.kv_heads * BLOCK_TOKENS * geo.head_size
}

/// Resident bytes of one block entry (K + V + token ids) — the budget unit.
pub fn block_entry_bytes(geo: &KvGeometry) -> usize {
    block_elems(geo) * 2 * core::mem::size_of::<f32>() + BLOCK_TOKENS * core::mem::size_of::<u32>()
}

/// Copy rows `[block_index*64, block_index*64+64)` OUT of the live caches
/// into freshly allocated compact block buffers.  Returns `None` when the
/// block would exceed `seq_len` or the allocation fails (fail-soft: the
/// prefill that produced the KV still succeeded; caching is best effort).
pub fn capture_block(
    geo: &KvGeometry,
    block_index: usize,
    k_cache: &[f32],
    v_cache: &[f32],
) -> Option<(Vec<f32>, Vec<f32>)> {
    let start = block_index.checked_mul(BLOCK_TOKENS)?;
    if start + BLOCK_TOKENS > geo.seq_len {
        return None;
    }
    if k_cache.len() != geo.cache_elems() || v_cache.len() != geo.cache_elems() {
        return None;
    }
    let elems = block_elems(geo);
    let mut k: Vec<f32> = Vec::new();
    let mut v: Vec<f32> = Vec::new();
    if k.try_reserve_exact(elems).is_err() || v.try_reserve_exact(elems).is_err() {
        return None;
    }
    k.resize(elems, 0.0);
    v.resize(elems, 0.0);
    let seg_src = geo.seq_len * geo.head_size;
    let seg_dst = BLOCK_TOKENS * geo.head_size;
    let row0 = start * geo.head_size;
    for seg in 0..geo.layers * geo.kv_heads {
        let src = seg * seg_src + row0;
        let dst = seg * seg_dst;
        k[dst..dst + seg_dst].copy_from_slice(&k_cache[src..src + seg_dst]);
        v[dst..dst + seg_dst].copy_from_slice(&v_cache[src..src + seg_dst]);
    }
    Some((k, v))
}

/// Copy one compact block back INTO the live caches at its absolute rows.
/// Only called from `restore_plan`, which walks blocks in order from row 0
/// by construction — lengths are asserted exactly so a geometry slip panics
/// in test instead of corrupting the cache on-device (same discipline as
/// `KvGeometry::capture`/`restore`).
pub fn restore_block(
    geo: &KvGeometry,
    block_index: usize,
    k_blk: &[f32],
    v_blk: &[f32],
    k_cache: &mut [f32],
    v_cache: &mut [f32],
) {
    let start = block_index * BLOCK_TOKENS;
    assert!(start + BLOCK_TOKENS <= geo.seq_len);
    assert_eq!(k_cache.len(), geo.cache_elems());
    assert_eq!(v_cache.len(), geo.cache_elems());
    let elems = block_elems(geo);
    assert_eq!(k_blk.len(), elems);
    assert_eq!(v_blk.len(), elems);
    let seg_src = BLOCK_TOKENS * geo.head_size;
    let seg_dst = geo.seq_len * geo.head_size;
    let row0 = start * geo.head_size;
    for seg in 0..geo.layers * geo.kv_heads {
        let src = seg * seg_src;
        let dst = seg * seg_dst + row0;
        k_cache[dst..dst + seg_src].copy_from_slice(&k_blk[src..src + seg_src]);
        v_cache[dst..dst + seg_src].copy_from_slice(&v_blk[src..src + seg_src]);
    }
}

/// One captured 64-token block: the chain key, the parent it commits to,
/// the token ids whose KV rows were copied, the compact K/V rows, and the
/// backend that produced them.  `Vec` rather than `Box<[…]>` because the
/// engine's `MODEL_HEAP` route hands out `Vec<f32>`
/// (`highdram::alloc_zeroed_f32_from`); dealloc routes back by address
/// either way.
struct BlockEntry {
    chain: u64,
    parent: u64,
    block_index: u32,
    tokens: Vec<u32>,
    k: Vec<f32>,
    v: Vec<f32>,
    backend_tag: u64,
    last_used: u64,
    /// Resident bytes (K + V + ids) as accounted against the budget.
    bytes: usize,
}

/// Result of a successful [`KvPrefixStore::resolve`]: the number of prefix
/// tokens whose KV rows can be restored (a multiple of [`BLOCK_TOKENS`])
/// plus the ordered store-internal entry refs.  Consume it with
/// [`KvPrefixStore::restore_plan`] before any other mutating call — the
/// borrow checker enforces this (resolve takes `&mut self`, restore `&self`).
pub struct PrefixPlan {
    pub tokens: usize,
    pub entries: Vec<u32>,
}

/// Store counters for `llm kvmemo status`.  `hits` counts matched blocks,
/// `misses` counts failed probes (each resolve ends with exactly one unless
/// the prompt was fully covered).
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct PrefixStoreStats {
    pub blocks: usize,
    pub tokens: usize,
    pub bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Per-model KV prefix block store.  Open-addressing hash table over a flat
/// `entries: Vec<BlockEntry>` (slots hold `entry index + 1`, 0 = empty) —
/// the `TokenChunkCache` idiom, adapted for deletion: removals `swap_remove`
/// and rebuild the slot table wholesale, which keeps the structure free of
/// tombstones.  n is tiny (budget / ~3.5 MiB ≈ 70 blocks on the 1.5B), so
/// the O(n) rebuild on evict is noise next to the memcpys it unlocks.
pub struct KvPrefixStore {
    slots: Vec<u32>,
    entries: Vec<BlockEntry>,
    budget_bytes: usize,
    total_bytes: usize,
    enabled: bool,
    hits: u64,
    misses: u64,
    evictions: u64,
}

const INIT_SLOTS: usize = 64;

impl KvPrefixStore {
    pub fn new() -> Self {
        Self::with_budget(DEFAULT_BUDGET_BYTES)
    }

    pub fn with_budget(budget_bytes: usize) -> Self {
        Self {
            slots: Vec::new(),
            entries: Vec::new(),
            budget_bytes,
            total_bytes: 0,
            enabled: true,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable/disable without dropping contents (the `llm kvmemo off`
    /// semantics: bypass, don't flush — `clear()` is the flush).
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// Lower/raise the budget at runtime, evicting LRU (with cascades) until
    /// the resident bytes fit.
    pub fn set_budget_bytes(&mut self, bytes: usize) {
        self.budget_bytes = bytes;
        while self.total_bytes > self.budget_bytes && !self.entries.is_empty() {
            self.evict_lru_cascade();
        }
    }

    /// Addresses of every K/V row buffer the store holds — for the
    /// allocator's what-if survey (`largest_allocatable_if_freed`), which
    /// needs to know exactly which high-DRAM blocks die with the model.
    pub fn for_each_buffer_addr(&self, f: &mut dyn FnMut(usize)) {
        for e in &self.entries {
            f(e.k.as_ptr() as usize);
            f(e.v.as_ptr() as usize);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn stats(&self) -> PrefixStoreStats {
        PrefixStoreStats {
            blocks: self.entries.len(),
            tokens: self.entries.iter().map(|e| e.tokens.len()).sum(),
            bytes: self.total_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    /// Hash-table probe with EXACT token-id compare: the chain hash already
    /// commits to the tokens, but the compare is 64 u32s — cheap insurance
    /// against ever trusting a hash-only match with KV bytes.
    fn find(&self, chain: u64, block_tokens: &[u32]) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = usize::try_from(chain).unwrap_or(usize::MAX) & mask;
        loop {
            let s = self.slots[i];
            if s == 0 {
                return None;
            }
            let e = &self.entries[s as usize - 1];
            if e.chain == chain && e.tokens[..] == block_tokens[..] {
                return Some(s as usize - 1);
            }
            i = (i + 1) & mask;
        }
    }

    /// Parent-presence probe (hash only — the resolve path re-verifies each
    /// block's tokens exactly on the way down).
    fn contains_chain(&self, chain: u64) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        let mask = self.slots.len() - 1;
        let mut i = usize::try_from(chain).unwrap_or(usize::MAX) & mask;
        loop {
            let s = self.slots[i];
            if s == 0 {
                return false;
            }
            if self.entries[s as usize - 1].chain == chain {
                return true;
            }
            i = (i + 1) & mask;
        }
    }

    /// Rebuild the slot table from `entries` (after any removal).  Fails
    /// only by allocation — the table is already-sized, so this is infallible
    /// in practice; on failure the store degrades to "always miss", which is
    /// safe (resolve/insert re-probe and re-add).
    fn rebuild_slots(&mut self) {
        let want = INIT_SLOTS.max(self.entries.len().next_power_of_two() * 2);
        let mut slots: Vec<u32> = Vec::new();
        if slots.try_reserve_exact(want).is_err() {
            self.slots = Vec::new();
            return;
        }
        slots.resize(want, 0);
        let mask = want - 1;
        for (ei, e) in self.entries.iter().enumerate() {
            let mut i = usize::try_from(e.chain).unwrap_or(usize::MAX) & mask;
            while slots[i] != 0 {
                i = (i + 1) & mask;
            }
            slots[i] = u32::try_from(ei + 1).unwrap_or(u32::MAX);
        }
        self.slots = slots;
    }

    /// Evict the least-recently-used block AND recursively every descendant
    /// (their chain hashes commit to it — without the parent they are
    /// unreachable dead weight; see the module-header invariant).
    fn evict_lru_cascade(&mut self) {
        let Some(victim) = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(i, _)| i)
        else {
            return;
        };
        let mut dead: Vec<u64> = alloc::vec![self.entries[victim].chain];
        let mut i = 0;
        while i < dead.len() {
            let d = dead[i];
            for e in &self.entries {
                if e.parent == d && !dead.contains(&e.chain) {
                    dead.push(e.chain);
                }
            }
            i += 1;
        }
        let freed: usize = self
            .entries
            .iter()
            .filter(|e| dead.contains(&e.chain))
            .map(|e| e.bytes)
            .sum();
        self.entries.retain(|e| !dead.contains(&e.chain));
        self.total_bytes = self.total_bytes.saturating_sub(freed);
        self.evictions += dead.len() as u64;
        self.rebuild_slots();
    }

    /// Walk `prompt_tokens` in 64-token blocks from position 0, rolling the
    /// chain hash from `seed`; the deepest contiguous hit wins.  Returns
    /// `None` when the store is disabled, the prompt is shorter than one
    /// block, block 0 is absent, or the first missing/tag-mismatched block
    /// is at depth 0.  A tag mismatch or a gap STOPS the walk — nothing
    /// past it is restorable (the invariant).
    pub fn resolve(
        &mut self,
        seed: u64,
        prompt_tokens: &[u32],
        backend_tag: u64,
        tick: u64,
    ) -> Option<PrefixPlan> {
        if !self.enabled {
            return None;
        }
        let full_blocks = prompt_tokens.len() / BLOCK_TOKENS;
        if full_blocks == 0 {
            self.misses += 1;
            return None;
        }
        let mut entries: Vec<u32> = Vec::new();
        if entries.try_reserve(full_blocks).is_err() {
            self.misses += 1;
            return None;
        }
        let mut parent = seed;
        for b in 0..full_blocks {
            let toks = &prompt_tokens[b * BLOCK_TOKENS..(b + 1) * BLOCK_TOKENS];
            let chain = block_chain_hash(parent, toks);
            match self.find(chain, toks) {
                Some(ei)
                    if self.entries[ei].backend_tag == backend_tag
                        && self.entries[ei].block_index == u32::try_from(b).unwrap_or(u32::MAX) =>
                {
                    self.entries[ei].last_used = tick;
                    self.hits += 1;
                    entries.push(u32::try_from(ei).unwrap_or(u32::MAX));
                    parent = chain;
                }
                _ => {
                    self.misses += 1;
                    break;
                }
            }
        }
        if entries.is_empty() {
            None
        } else {
            Some(PrefixPlan {
                tokens: entries.len() * BLOCK_TOKENS,
                entries,
            })
        }
    }

    /// Restore a resolved plan into the live caches: blocks in order, rows
    /// 0..plan.tokens per segment.  Geometry is re-verified against every
    /// entry — a store/restored-geometry slip asserts in test rather than
    /// corrupting the cache on-device.
    pub fn restore_plan(
        &self,
        plan: &PrefixPlan,
        geo: &KvGeometry,
        k_cache: &mut [f32],
        v_cache: &mut [f32],
    ) {
        for (b, &ei) in plan.entries.iter().enumerate() {
            let e = &self.entries[ei as usize];
            restore_block(geo, b, &e.k, &e.v, k_cache, v_cache);
        }
    }

    /// Insert one captured block.  Best effort: returns `false` (caching
    /// nothing) when disabled, when the block exceeds the budget alone, when
    /// a non-root block's parent chain is absent (orphans are unreachable),
    /// or when a table allocation fails.  On success the LRU budget
    /// enforcement runs first; if that eviction dropped the very parent this
    /// block commits to, the insert is refused instead of orphaning.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_block(
        &mut self,
        parent: u64,
        block_index: u32,
        block_tokens: &[u32],
        backend_tag: u64,
        tick: u64,
        k: Vec<f32>,
        v: Vec<f32>,
    ) -> bool {
        if !self.enabled
            || block_tokens.is_empty()
            || block_tokens.len() > BLOCK_TOKENS
            || k.len() != v.len()
        {
            return false;
        }
        let chain = block_chain_hash(parent, block_tokens);
        if let Some(ei) = self.find(chain, block_tokens) {
            // Re-capture of a known block (re-warm after a backend-identical
            // re-prefill): refresh, don't duplicate.
            self.entries[ei].last_used = tick;
            return true;
        }
        if block_index > 0 && !self.contains_chain(parent) {
            return false;
        }
        let bytes = (k.len() + v.len()) * core::mem::size_of::<f32>()
            + core::mem::size_of_val(block_tokens);
        if bytes > self.budget_bytes {
            return false;
        }
        while self.total_bytes + bytes > self.budget_bytes && !self.entries.is_empty() {
            self.evict_lru_cascade();
        }
        if self.total_bytes + bytes > self.budget_bytes {
            return false;
        }
        if block_index > 0 && !self.contains_chain(parent) {
            return false;
        }
        if self.entries.len() + 1 > self.slots.len() / 2 {
            self.rebuild_slots();
            if self.slots.is_empty() {
                return false;
            }
        }
        if self.entries.try_reserve(1).is_err() {
            return false;
        }
        let ei = self.entries.len();
        self.entries.push(BlockEntry {
            chain,
            parent,
            block_index,
            tokens: {
                let mut t: Vec<u32> = Vec::new();
                if t.try_reserve_exact(block_tokens.len()).is_err() {
                    return false;
                }
                t.extend_from_slice(block_tokens);
                t
            },
            k,
            v,
            backend_tag,
            last_used: tick,
            bytes,
        });
        let mask = self.slots.len() - 1;
        let mut i = usize::try_from(chain).unwrap_or(usize::MAX) & mask;
        while self.slots[i] != 0 {
            i = (i + 1) & mask;
        }
        self.slots[i] = u32::try_from(ei + 1).unwrap_or(u32::MAX);
        self.total_bytes += bytes;
        true
    }

    /// Drop every block, ZEROING the K/V/token buffers before release:
    /// prefix KV derives from prompt content (PHI in the medical posture),
    /// so `llm kvmemo clear` and model unload must not leave it scannable in
    /// freed heap.  Returns the number of bytes zeroed (observable for the
    /// audit/status path and the host tests).
    pub fn clear(&mut self) -> usize {
        let mut zeroed = 0usize;
        for e in &mut self.entries {
            e.k.fill(0.0);
            e.v.fill(0.0);
            e.tokens.fill(0);
            zeroed += e.bytes;
        }
        self.entries = Vec::new();
        self.slots = Vec::new();
        self.total_bytes = 0;
        zeroed
    }
}

impl Default for KvPrefixStore {
    fn default() -> Self {
        Self::new()
    }
}
