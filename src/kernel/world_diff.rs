//! Agent world model: predicted vs observed after a plan run (2026-12-02).
//!
//! Pure leaf over `world_fact` / `world_sim`; host tests in
//! `tests/world_model_tests.rs`.  Plan Task 5.
//!
//! The prediction replays the declared effects of the steps that actually
//! SUCCEEDED (in execution order) on the pre-run snapshot, then compares
//! only those effect keys with a fresh snapshot:
//!
//! * `now` effect, observed differs           -> drift
//! * `eventually` effect, observed differs     -> pending (not drift: DHCP,
//!   a model load, an NTP answer take time; the window lives in facts.json)
//! * observed `unknown`                        -> neither (unchecked)
//!
//! A later successful step that sets the same key wins (last writer), so a
//! `llm_open` followed by `llm_unload` predicts `loaded=false`.  Drift is
//! reported and journaled; it never rolls anything back.

use super::world_fact::{Snapshot, Value, Vocab};
use super::world_sim::{self, ToolModel, When};
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    /// Index into the caller's step list.
    pub step: usize,
    pub key: String,
    pub expected: Value,
    pub observed: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffReport {
    pub drift: Vec<Mismatch>,
    pub pending: Vec<Mismatch>,
    /// Effect keys compared (after last-writer dedup).
    pub checked: usize,
}

/// `order`: execution order (indices into `models` / `succeeded`).
pub fn compare(
    pre: &Snapshot,
    observed: &Snapshot,
    vocab: &Vocab,
    order: &[usize],
    models: &[Option<&ToolModel>],
    succeeded: &[bool],
) -> DiffReport {
    let mut predicted = pre.clone();
    // (key, owning step, when) — last writer wins.
    let mut owners: Vec<(String, usize, When)> = Vec::new();
    for &i in order {
        let (Some(Some(m)), Some(true)) = (models.get(i), succeeded.get(i)) else {
            continue;
        };
        for e in &m.eff {
            world_sim::apply(&mut predicted, vocab, e);
            owners.retain(|(k, _, _)| *k != e.key);
            owners.push((e.key.clone(), i, e.when));
        }
    }
    let mut r = DiffReport {
        checked: owners.len(),
        ..DiffReport::default()
    };
    for (key, step, when) in owners {
        let expected = predicted.get(&key).cloned().unwrap_or(Value::Unknown);
        let got = observed.get(&key).cloned().unwrap_or(Value::Unknown);
        if expected == Value::Unknown || got == Value::Unknown || expected == got {
            continue;
        }
        let m = Mismatch {
            step,
            key,
            expected,
            observed: got,
        };
        match when {
            When::Now => r.drift.push(m),
            When::Eventually => r.pending.push(m),
        }
    }
    r
}
