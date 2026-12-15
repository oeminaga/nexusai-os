//! Exact-match prompt → response cache (2026-10-20).
//!
//! Wires the vestigial `prompt_cache_entries` runtime config field
//! (`llm_runtime.rs`) to a real cache: an identical repeated prompt under
//! identical generation parameters skips prefill AND decode entirely —
//! the response bytes are replayed from RAM (~0 ms TTFT) instead of
//! re-running the full GEMV pipeline.
//!
//! GREEDY-ONLY GATE (do not weaken): the cache is consulted and stored
//! ONLY when the caller asserts the sampling parameters are greedy
//! (temperature 0 / argmax).  Under temperature > 0 the model's answer is
//! intentionally stochastic; a hit would replay a previous sample verbatim
//! and defeat sampling (every "random" answer to a repeated prompt would be
//! the same one — a silent behavioural regression, and for the agent
//! planner a cached plan must only ever come back when the run was
//! deterministic to begin with).  `lookup`/`store` take `is_greedy: bool`
//! and no-op when it is false; the engine passes
//! `sampling().is_greedy()` at the call site.
//!
//! COLLISION POLICY: the 64-bit FNV key (model seed + sampling params +
//! `max_tokens` + `stop_at_plan_envelope` + prompt token ids) is a lookup
//! accelerator only.  Every candidate hit is verified by an EXACT compare
//! of the stored `prompt_tokens` against the query — wrong response text is
//! user-visible corruption, so hash-only matching is not acceptable here
//! (unlike the KV block store, where the chain hash commits transitively,
//! a response cannot self-check).
//!
//! RAM-only by design: responses and prompts may derive from PHI in the
//! medical posture, so nothing here is persisted and `clear()` zeroes the
//! buffers before release.  The store lives on the loaded model's runtime
//! state, so model unload/reload and `set_sampling` changes invalidate by
//! construction of the call sites; audit rows (`DataRead` on hit,
//! `ConfigChange` on clear/on/off) are emitted by the engine, not here.
//!
//! Leaf module with NO kernel-internal imports (only `alloc`/`core`), so
//! host unit tests mount the real source via `#[path]` (see
//! `tests/kernel_unit_tests.rs`, `prompt_cache_tests`).

extern crate alloc;

use alloc::vec::Vec;

/// FNV-1a-64 constants — the same public-domain Fowler-Noll-Vo values
/// `kv_snapshot` uses (deterministic across platforms, no seed state).
const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Default capacity in entries — the `prompt_cache_entries` default.
pub const DEFAULT_ENTRIES: usize = 16;

/// Default resident-byte budget: 4 MiB.  Whichever of the entry cap or the
/// byte budget binds first evicts; a single entry larger than the budget is
/// never stored (fail-soft skip).
pub const DEFAULT_BUDGET_BYTES: usize = 4 << 20;

/// Mix one u64 into an in-progress FNV-1a hash (byte-wise, little-endian).
fn mix_u64(mut h: u64, v: u64) -> u64 {
    for b in v.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

/// Cache key: FNV-1a-64 over the model identity seed, the full sampling
/// parameter set, `max_tokens`, the `stop_at_plan_envelope` flag, and the
/// prompt token ids (each id as 4 LE bytes — token ids only, never text).
/// Any knob that changes the output distribution or the truncation point is
/// part of the identity, so a `set_sampling` change can never hit an entry
/// captured under different params.
#[allow(clippy::too_many_arguments)]
pub fn prompt_cache_key(
    model_seed: u64,
    temperature_milli: u32,
    top_k: u32,
    top_p_milli: u32,
    rep_penalty_milli: u32,
    max_tokens: u32,
    stop_at_plan_envelope: bool,
    prompt_tokens: &[u32],
) -> u64 {
    let mut h = mix_u64(FNV1A64_OFFSET, model_seed);
    h = mix_u64(h, u64::from(temperature_milli));
    h = mix_u64(h, u64::from(top_k));
    h = mix_u64(h, u64::from(top_p_milli));
    h = mix_u64(h, u64::from(rep_penalty_milli));
    h = mix_u64(h, u64::from(max_tokens));
    h = mix_u64(h, u64::from(stop_at_plan_envelope));
    h = mix_u64(h, prompt_tokens.len() as u64);
    for &t in prompt_tokens {
        h = mix_u64(h, u64::from(t));
    }
    h
}

/// One cached response.  `prompt_tokens` is stored verbatim for the
/// collision-safe exact compare (see the module header).
struct PromptEntry {
    key: u64,
    prompt_tokens: Vec<u32>,
    response: Vec<u8>,
    last_used: u64,
    /// Resident bytes (tokens + response) as accounted against the budget.
    bytes: usize,
}

/// Store counters for `llm cache status`.
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct PromptCacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub hits: u64,
    pub misses: u64,
    /// Non-greedy lookups/stores that bypassed the cache by policy.
    pub bypasses: u64,
    pub evictions: u64,
}

/// Vec-based LRU cache: flat insertion-ordered `Vec<PromptEntry>`, linear
/// scan for the key (n ≤ 16 by default — a hash table would be ceremony),
/// min-`last_used` eviction when the entry cap OR the byte budget binds.
pub struct PromptCache {
    entries: Vec<PromptEntry>,
    cap_entries: usize,
    budget_bytes: usize,
    total_bytes: usize,
    enabled: bool,
    hits: u64,
    misses: u64,
    bypasses: u64,
    evictions: u64,
}

impl PromptCache {
    /// `const` so the engine can place the cache in a `static` `spin::Mutex`
    /// (`llm_engine.rs` `PROMPT_CACHE`, 2026-10-20) — every field is
    /// const-constructible (`Vec::new()` allocates nothing).
    pub const fn new() -> Self {
        Self::with_limits(DEFAULT_ENTRIES, DEFAULT_BUDGET_BYTES)
    }

    pub const fn with_limits(cap_entries: usize, budget_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            cap_entries,
            budget_bytes,
            total_bytes: 0,
            enabled: true,
            hits: 0,
            misses: 0,
            bypasses: 0,
            evictions: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enable/disable without dropping contents (`llm cache off` bypasses;
    /// `clear()` is the flush).
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    pub fn cap_entries(&self) -> usize {
        self.cap_entries
    }

    /// Resize the entry cap (the `llm cache entries <n>` write path),
    /// evicting LRU until the population fits.
    pub fn set_cap_entries(&mut self, n: usize) {
        self.cap_entries = n;
        while self.entries.len() > self.cap_entries {
            self.evict_lru();
        }
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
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

    pub fn stats(&self) -> PromptCacheStats {
        PromptCacheStats {
            entries: self.entries.len(),
            bytes: self.total_bytes,
            hits: self.hits,
            misses: self.misses,
            bypasses: self.bypasses,
            evictions: self.evictions,
        }
    }

    /// Look up `key` and return the cached response bytes.  `None` — and no
    /// state change beyond the bypass counter — when disabled or when
    /// `is_greedy` is false (the greedy-only gate).  A key hit whose stored
    /// prompt tokens do not EXACTLY equal the query's is a miss, not a hit:
    /// the FNV key is only an accelerator.
    pub fn lookup(
        &mut self,
        key: u64,
        prompt_tokens: &[u32],
        is_greedy: bool,
        tick: u64,
    ) -> Option<&[u8]> {
        if !self.enabled {
            return None;
        }
        if !is_greedy {
            self.bypasses += 1;
            return None;
        }
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.key == key && e.prompt_tokens[..] == prompt_tokens[..])
        {
            e.last_used = tick;
            self.hits += 1;
            Some(&e.response[..])
        } else {
            self.misses += 1;
            None
        }
    }

    fn evict_lru(&mut self) {
        let Some(victim) = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(i, _)| i)
        else {
            return;
        };
        let e = self.entries.swap_remove(victim);
        self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
        self.evictions += 1;
    }

    /// Store `response` under `key` for `prompt_tokens`.  Best effort:
    /// returns `false` (caching nothing) when disabled, non-greedy, the
    /// entry alone exceeds the byte budget, the cap is 0, or an allocation
    /// fails.  A re-store under the same key AND same tokens replaces the
    /// response in place (re-generation after an abort).
    pub fn store(
        &mut self,
        key: u64,
        prompt_tokens: &[u32],
        response: &[u8],
        is_greedy: bool,
        tick: u64,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        if !is_greedy {
            self.bypasses += 1;
            return false;
        }
        // An empty reply (stop token decoded first) is a failed turn, not an
        // answer: storing it replays "no output" for every repeat until a
        // clear or reload (board 2026-11-01, `llm infer 100 hello?`).
        if response.is_empty() {
            return false;
        }
        let bytes = core::mem::size_of_val(prompt_tokens) + response.len();
        if self.cap_entries == 0 || bytes > self.budget_bytes {
            return false;
        }
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.key == key && e.prompt_tokens[..] == prompt_tokens[..])
        {
            self.total_bytes = self.total_bytes.saturating_sub(e.bytes) + bytes;
            e.response.clear();
            if e.response.try_reserve_exact(response.len()).is_err() {
                // Keep the old entry marked-LRU rather than corrupting it.
                e.last_used = 0;
                return false;
            }
            e.response.extend_from_slice(response);
            e.bytes = bytes;
            e.last_used = tick;
            return true;
        }
        while self.entries.len() >= self.cap_entries || self.total_bytes + bytes > self.budget_bytes
        {
            if self.entries.is_empty() {
                return false;
            }
            self.evict_lru();
        }
        let mut tokens: Vec<u32> = Vec::new();
        let mut resp: Vec<u8> = Vec::new();
        if tokens.try_reserve_exact(prompt_tokens.len()).is_err()
            || resp.try_reserve_exact(response.len()).is_err()
        {
            return false;
        }
        tokens.extend_from_slice(prompt_tokens);
        resp.extend_from_slice(response);
        self.entries.push(PromptEntry {
            key,
            prompt_tokens: tokens,
            response: resp,
            last_used: tick,
            bytes,
        });
        self.total_bytes += bytes;
        true
    }

    /// Drop every entry, ZEROING the token/response buffers before release:
    /// prompts and responses may carry PHI (medical posture), so
    /// `llm cache clear` and model unload must not leave them scannable in
    /// freed heap.  Returns the number of bytes zeroed (observable for the
    /// audit/status path and the host tests).
    pub fn clear(&mut self) -> usize {
        let mut zeroed = 0usize;
        for e in &mut self.entries {
            e.prompt_tokens.fill(0);
            e.response.fill(0);
            zeroed += e.bytes;
        }
        self.entries = Vec::new();
        self.total_bytes = 0;
        zeroed
    }
}

impl Default for PromptCache {
    fn default() -> Self {
        Self::new()
    }
}

// ── CPU-rescue gate (2026-11-13) ─────────────────────────────────────────────
// Companion to the empty-reply store rule above: an empty reply on a
// hardware-backed decode is a failed turn, and this predicate decides whether
// the engine re-runs it once on the pure-CPU matvec path.  Board 2026-11-13:
// the dense Qwen2.5-1.5B argmax'd a stop token at decode position 0 on an
// 11-token `llm infer 10 hello!` while the pack, tokenizer and template were
// all healthy (HEAD reproduces correct answers on the QEMU CPU path) — the
// residual suspect is the on-silicon NPU dispatch, which only the CPU A/B can
// convict in place.

/// Largest prompt (tokens) the CPU rescue will re-prefill.  The rescue pays a
/// full cold CPU prefill of the prompt — ~150-340 ms/token on the 5B — so it
/// is bounded to the short interactive class (`llm infer`, short chat turns).
/// Plan turns are excluded by their own flag and long synthesis prompts fall
/// above this cap: those paths report their own diagnostics.
pub const CPU_RESCUE_MAX_PROMPT_TOKENS: usize = 256;

/// Whether `llm_engine` re-runs a generation on the CPU reference path after
/// the hardware backend produced a zero-byte reply.  Every clause is a
/// distinct "the retry would be pointless or harmful" guard:
///
/// * `out_len == 0`        — the rescue exists for empty replies only.
/// * `max_tokens > 0`      — `max_tokens = 0` is the prefill-only warm path,
///                           where zero output is the intended result.
/// * `!stop_at_plan_envelope` — plan turns own their early-stop semantics.
/// * `hw_backend`          — the A/B needs attempt 1 to have had the NPU
///                           available; on a pure-CPU host (QEMU) the retry
///                           would recompute the identical bytes.
/// * `!force_cpu`          — with `npu offload off` already set, attempt 1
///                           WAS the CPU run.
/// * `prompt_tokens <= CPU_RESCUE_MAX_PROMPT_TOKENS` — bounds the cold CPU
///                           re-prefill to seconds, not minutes.
pub fn cpu_rescue_applies(
    out_len: usize,
    max_tokens: usize,
    stop_at_plan_envelope: bool,
    hw_backend: bool,
    force_cpu: bool,
    prompt_tokens: usize,
) -> bool {
    out_len == 0
        && max_tokens > 0
        && !stop_at_plan_envelope
        && hw_backend
        && !force_cpu
        && prompt_tokens <= CPU_RESCUE_MAX_PROMPT_TOKENS
}
