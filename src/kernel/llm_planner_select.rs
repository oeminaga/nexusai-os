//! Planner-slot auto-selection policy for the LLM model registry.
//!
//! Pure (`core`-only, no kernel-internal imports) so the host test crates
//! can `#[path]`-mount the REAL heuristic — `llm_runtime.rs` itself cannot
//! compile on the host (pulls fs/npu/blk), and the 2026-10-09 board
//! session showed why this policy must be pinned by tests: the operator
//! ran `llm model select 1` twice trying to open the planner, because
//! nothing chose a planner slot for them.
//!
//! Contract (2026-10-10, zero-step `llm planner open`): pick an ACTIVE
//! slot that is NOT the chat-selected slot — loading the primary pack a
//! second time as its own planner defeats the slot's purpose (a small,
//! permanently-resident author so plan turns never evict the chat KV and
//! never pay the 1.5B prefill).  Smallest declared profile wins
//! (`ModelProfile` repr: Tiny=0 < Small=1 < Custom=2); ties break to the
//! lowest slot index so the choice is stable across registry edits.

/// `slots[i]` is `Some(profile_raw)` when slot `i` is active, `None`
/// otherwise; `profile_raw` is the `llm_runtime::ModelProfile` repr
/// (Tiny=0, Small=1, Custom=2).  `selected` is the chat-selected slot, if
/// any.  Returns the planner candidate slot, or `None` when no active
/// slot qualifies (empty registry, or only the chat model registered).
pub fn autoselect_candidate(slots: &[Option<u8>], selected: Option<usize>) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, slot) in slots.iter().enumerate() {
        let Some(profile) = slot else { continue };
        if selected == Some(i) {
            continue;
        }
        let replace = match best {
            None => true,
            Some(b) => *profile < slots[b].expect("best is an active slot"),
        };
        if replace {
            best = Some(i);
        }
    }
    best
}
