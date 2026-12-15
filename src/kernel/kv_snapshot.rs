//! Hash-keyed KV prefix snapshot/restore cache (2026-10-06).
//!
//! The agent planner sends a byte-stable prompt prefix every turn
//! (everything above the `Tools:` line since 2026-10-11, ~800 tokens; the
//! whole ~1600-token prompt above `\n\nRequest:\n` before routing — see
//! `agent_plan::plan_prompt_stable_prefix_bytes`).  The live-context prefix reuse
//! (`LoadedModel::kv_cached_tokens`) already skips re-forwarding that
//! prefix while the SAME context stays live, but two cases still pay the
//! full cold prefill: the boot/first turn, and primary-authored plan turns
//! after any chat turn evicted the plan prefix.  This module is the pure
//! core of the fix: snapshot the KV rows of a stable prefix into a
//! hash-keyed store on the model, and on a later turn whose prompt carries
//! a hash-matching prefix, memcpy the rows back (~50 ms) instead of
//! re-forwarding ~1600 tokens.
//!
//! Keying: FNV-1a-64 over the prompt TOKEN IDS of the declared stable
//! prefix plus a model-identity seed (pack model-card hash + manifest path
//! + KV geometry).  No tokenizer or text is involved at lookup time — the
//!   caller hashes token ids only.  Snapshots live on `LoadedModel`, so they
//!   park/swap with the planner slot and drop with the model; prompt-content
//!   changes self-invalidate via hash mismatch (a stale snapshot can never
//!   be RESTORED for a different prompt — its hash simply won't match), so
//!   there is deliberately no tool-db/edit tracking here.
//!
//! Leaf module with NO kernel-internal imports (only `alloc`/`core`), so
//! host unit tests mount the real source via `#[path]` (see
//! `tests/kernel_unit_tests.rs`, `kv_snapshot_tests`).  The engine
//! (`llm_engine.rs`) owns the boundary resolution (prefix text → token
//! count, memoized per model), the `MODEL_HEAP` allocation route, and the
//! capture/restore call sites inside `generate()`.

extern crate alloc;

use alloc::vec::Vec;

/// FNV-1a-64 offset basis / prime (the public-domain Fowler-Noll-Vo
/// constants — deterministic across platforms, no seed state).
const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a-64 over raw bytes.  Pure function of the input.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV1A64_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

/// Mix one u64 into an in-progress FNV-1a hash (byte-wise, little-endian).
fn fnv1a64_mix_u64(mut h: u64, v: u64) -> u64 {
    for b in v.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

/// Model-identity component of the snapshot key.  Snapshots are stored on
/// the `LoadedModel` itself, so cross-model poisoning cannot occur through
/// the store — this seed is defence in depth mirroring the NPU-cache
/// cross-model poisoning note (`drop_model_and_caches`, audit 2026-08-26):
/// if a snapshot buffer were EVER moved across models, identical prefix
/// tokens from two different packs must not collide.
pub fn model_identity_seed(
    model_card_hash: u32,
    manifest_path: &str,
    layers: usize,
    kv_heads: usize,
    head_size: usize,
    seq_len: usize,
) -> u64 {
    let mut h = fnv1a64(manifest_path.as_bytes());
    h = fnv1a64_mix_u64(h, u64::from(model_card_hash));
    h = fnv1a64_mix_u64(h, layers as u64);
    h = fnv1a64_mix_u64(h, kv_heads as u64);
    h = fnv1a64_mix_u64(h, head_size as u64);
    fnv1a64_mix_u64(h, seq_len as u64)
}

/// Snapshot key: FNV-1a-64 over the model seed and the prefix token ids
/// (each id mixed as 4 LE bytes).  Token ids only — never text.
pub fn snapshot_hash(model_seed: u64, prefix_tokens: &[u32]) -> u64 {
    let mut h = fnv1a64_mix_u64(FNV1A64_OFFSET, model_seed);
    h = fnv1a64_mix_u64(h, prefix_tokens.len() as u64);
    for &t in prefix_tokens {
        h = fnv1a64_mix_u64(h, u64::from(t));
    }
    h
}

/// Longest-common-prefix length of two token-id slices — the same walk
/// `generate()` does between `kv_cached_tokens` and the fresh prompt.
/// Extracted so the restore-seed equivalence test compares against the
/// real computation, not a re-implementation of it.
pub fn lcp_len(a: &[u32], b: &[u32]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// KV-cache geometry: the engine stores K and V head-contiguous as
/// `[layer][kv_head][seq_len][head_size]` f32 (see `kv_head_off` in
/// `forward_token` — reads are the hot path and sequential, so the
/// per-token write scatters by head).  A prefix snapshot therefore copies,
/// per (layer, `kv_head`), one contiguous run of `prefix_len * head_size`
/// floats out of a `seq_len * head_size` strided segment.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct KvGeometry {
    pub layers: usize,
    pub kv_heads: usize,
    pub head_size: usize,
    pub seq_len: usize,
}

impl KvGeometry {
    /// f32 elements of the full live cache (one of K or V).
    pub fn cache_elems(&self) -> usize {
        self.layers * self.kv_heads * self.seq_len * self.head_size
    }

    /// f32 elements of a `prefix_len`-row snapshot (one of K or V), stored
    /// compact as `[layer][kv_head][prefix_len][head_size]`.
    pub fn snapshot_elems(&self, prefix_len: usize) -> usize {
        self.layers * self.kv_heads * prefix_len * self.head_size
    }

    /// Total snapshot bytes (K + V + token ids) for console reporting.
    pub fn snapshot_bytes(&self, prefix_len: usize) -> usize {
        self.snapshot_elems(prefix_len) * 2 * core::mem::size_of::<f32>()
            + prefix_len * core::mem::size_of::<u32>()
    }

    /// Copy rows `0..prefix_len` OUT of the live caches into the compact
    /// snapshot buffers.  Lengths are asserted exactly so a geometry slip
    /// panics in test instead of corrupting the cache on-device.
    pub fn capture(
        &self,
        k_cache: &[f32],
        v_cache: &[f32],
        prefix_len: usize,
        k_out: &mut [f32],
        v_out: &mut [f32],
    ) {
        assert!(prefix_len <= self.seq_len);
        assert_eq!(k_cache.len(), self.cache_elems());
        assert_eq!(v_cache.len(), self.cache_elems());
        let elems = self.snapshot_elems(prefix_len);
        assert_eq!(k_out.len(), elems);
        assert_eq!(v_out.len(), elems);
        let seg_src = self.seq_len * self.head_size;
        let seg_dst = prefix_len * self.head_size;
        for seg in 0..self.layers * self.kv_heads {
            let src = seg * seg_src;
            let dst = seg * seg_dst;
            k_out[dst..dst + seg_dst].copy_from_slice(&k_cache[src..src + seg_dst]);
            v_out[dst..dst + seg_dst].copy_from_slice(&v_cache[src..src + seg_dst]);
        }
    }

    /// Copy snapshot rows back INTO the live caches (positions
    /// `0..prefix_len` per segment).  Rows at/after `prefix_len` are not
    /// touched — the subsequent prefill loop overwrites them from the
    /// reuse point on.
    pub fn restore(
        &self,
        k_snap: &[f32],
        v_snap: &[f32],
        prefix_len: usize,
        k_cache: &mut [f32],
        v_cache: &mut [f32],
    ) {
        assert!(prefix_len <= self.seq_len);
        assert_eq!(k_cache.len(), self.cache_elems());
        assert_eq!(v_cache.len(), self.cache_elems());
        let elems = self.snapshot_elems(prefix_len);
        assert_eq!(k_snap.len(), elems);
        assert_eq!(v_snap.len(), elems);
        let seg_src = prefix_len * self.head_size;
        let seg_dst = self.seq_len * self.head_size;
        for seg in 0..self.layers * self.kv_heads {
            let src = seg * seg_src;
            let dst = seg * seg_dst;
            k_cache[dst..dst + seg_src].copy_from_slice(&k_snap[src..src + seg_src]);
            v_cache[dst..dst + seg_src].copy_from_slice(&v_snap[src..src + seg_src]);
        }
    }
}

/// One captured prefix: the hash key, the token ids whose KV rows were
/// copied (positions `0..len`), and the compact K/V rows.  `Vec` rather
/// than `Box<[…]>` because the engine's `MODEL_HEAP` route hands out
/// `Vec<f32>` (`highdram::alloc_zeroed_f32_from`); dealloc routes back by
/// address either way.
pub struct PrefixSnapshot {
    pub hash: u64,
    pub tokens: Vec<u32>,
    pub k: Vec<f32>,
    pub v: Vec<f32>,
    /// Token/row count covered (`tokens.len()` — kept separate for the
    /// status print and the restore-seed comparison).
    pub len: usize,
}

/// Resident snapshot bytes (K + V + ids), for `agent plan-kvcache status`.
impl PrefixSnapshot {
    pub fn resident_bytes(&self) -> usize {
        (self.k.len() + self.v.len()) * core::mem::size_of::<f32>()
            + self.tokens.len() * core::mem::size_of::<u32>()
    }
}

/// Per-model snapshot store.  Cap is small on purpose: the plan prefix is
/// byte-stable per residency, so one entry is the steady state; the second
/// slot absorbs an A/B (catalog full→filtered or an extra-rules edit)
/// without thrashing.  Eviction is oldest-first — a prefix that changed
/// will never be requested again (its hash is dead), so LRU bookkeeping
/// would be ceremony.
///
/// 2 -> 4 (2026-10-20): the primary model now carries FOUR stable prefixes
/// when no parked planner is loaded — plan head, synthesis GUI arm,
/// synthesis plain arm, and the chat system head (chat turns declare a
/// boundary since the same day).  At 2 the third prefix evicted the first
/// on every alternation and the store thrashed into permanent re-prefill.
/// Cost is bounded by actual use: snapshots are captured lazily per prefix
/// the workload really touches (~56 KiB per prefix token on the 1.5B).
pub const MAX_SNAPSHOTS: usize = 4;

#[derive(Default)]
pub struct SnapshotStore {
    snaps: Vec<PrefixSnapshot>,
}

impl SnapshotStore {
    pub const fn new() -> Self {
        Self { snaps: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.snaps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snaps.is_empty()
    }

    pub fn find(&self, hash: u64) -> Option<&PrefixSnapshot> {
        self.snaps.iter().find(|s| s.hash == hash)
    }

    pub fn contains(&self, hash: u64) -> bool {
        self.find(hash).is_some()
    }

    /// Drop every snapshot, ZEROING the K/V/token buffers first: the rows
    /// derive from prompt content (PHI class, same discipline as the prompt
    /// cache's `clear()`), and the 2026-11-13 `llm kvsnap clear` verb exists
    /// specifically to destroy snapshots captured under a broken compute
    /// path.  Returns the bytes zeroed (observable for the status line).
    pub fn clear(&mut self) -> usize {
        let mut zeroed = 0usize;
        for s in &mut self.snaps {
            s.tokens.fill(0);
            s.k.fill(0.0);
            s.v.fill(0.0);
            zeroed += s.resident_bytes();
        }
        self.snaps = Vec::new();
        zeroed
    }

    /// Insert, evicting the oldest snapshot when at capacity.  A snapshot
    /// with the same hash is replaced in place (re-capture after an
    /// alloc-fallback skip, or a geometry-identical re-warm).
    pub fn insert(&mut self, snap: PrefixSnapshot) {
        if let Some(existing) = self.snaps.iter_mut().find(|s| s.hash == snap.hash) {
            *existing = snap;
            return;
        }
        if self.snaps.len() >= MAX_SNAPSHOTS && !self.snaps.is_empty() {
            self.snaps.remove(0);
        }
        self.snaps.push(snap);
    }

    pub fn iter(&self) -> impl Iterator<Item = &PrefixSnapshot> {
        self.snaps.iter()
    }

    pub fn total_resident_bytes(&self) -> usize {
        self.snaps.iter().map(PrefixSnapshot::resident_bytes).sum()
    }
}
