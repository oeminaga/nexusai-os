# Multi-Agent Runtime — M2 (Full Spawn Patterns) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]`. **Prereq: M0 merged** (M1 not required — M2 is orthogonal to the Gate). Re-verify M0 symbols before starting.

**Goal:** Make the three spawn patterns first-class and reusable by any role — **escalate** (retry the same problem with a different/higher role, carrying the failure), **decompose** (fan out sub-problems, aggregate), **fix-blocker** (resolve a blocker, then resume) — with parent-resume-with-aggregated-results and the no-progress guard exercised end to end.

**Architecture:** Add ergonomic spawn helpers on `AgentRuntime` (`spawn_escalate`/`spawn_decompose`/`spawn_blocker`) that populate `SpawnSpec.relation` + the child's `problem`/`context` per pattern, plus a generic `collect_children_results(parent, sep, out)` helper (generalizing M0's demo aggregation). Add three demo roles that each exercise one pattern, including an escalation role that retries until the no-progress guard fires → `Failed`. No new scheduler logic — the M0 parent-resume rule (resume when all children terminal) already supports all three.

**Tech Stack:** Rust `no_std`. Builds entirely on M0 types.

**Spec:** `docs/superpowers/specs/2026-06-04-multi-agent-runtime-design.md` §5 (spawning), §6 (no-progress).

---

## Conventions
Same as M0 (cargo check / cargo test-host / reimplement-locally mirrors / commit-on-main + trailer).

## File Structure
| File | Modify | Responsibility |
|------|--------|----------------|
| `src/kernel/agent_runtime.rs` | The `spawn_escalate`/`spawn_decompose`/`spawn_blocker` helpers, `collect_children_results`, and three demo roles (`DemoEscalate`, `DemoBlocker`, plus reuse `DemoParent` for decompose). Extend `RoleId`. |
| `tests/kernel_unit_tests.rs` | Mirrors for the per-relation spec population + aggregation order + the no-progress-on-repeat-escalation rule. |

---

## Task 1: Spawn helpers + aggregation

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror of what each helper puts into the child spec):

```rust
// Mirror: each pattern sets relation + the child's problem/context content.
#[derive(PartialEq, Debug)]
enum M2Rel { Escalate, Decompose, Blocker }
// returns (relation, child_problem, child_context)
fn m2_pattern(kind: M2Rel, parent_problem: &str, failure: &str, subproblem: &str, blocker: &str) -> (M2Rel, String, String) {
    match kind {
        // escalate: child retries the SAME problem; failure goes in context
        M2Rel::Escalate => (M2Rel::Escalate, parent_problem.to_string(), format!("prev-failure:{}", failure)),
        // decompose: child gets the sub-problem; context = parent problem
        M2Rel::Decompose => (M2Rel::Decompose, subproblem.to_string(), parent_problem.to_string()),
        // blocker: child gets the blocker; context = parent problem
        M2Rel::Blocker => (M2Rel::Blocker, blocker.to_string(), parent_problem.to_string()),
    }
}
#[test]
fn spawn_patterns_populate_child_correctly() {
    assert_eq!(m2_pattern(M2Rel::Escalate, "build gui", "no model", "", ""),
               (M2Rel::Escalate, "build gui".into(), "prev-failure:no model".into()));
    assert_eq!(m2_pattern(M2Rel::Decompose, "build app", "", "make button", ""),
               (M2Rel::Decompose, "make button".into(), "build app".into()));
    assert_eq!(m2_pattern(M2Rel::Blocker, "synthesize", "", "", "load model"),
               (M2Rel::Blocker, "load model".into(), "synthesize".into()));
}
```

- [ ] **Step 2:** `cargo test-host spawn_patterns_populate_child_correctly` → PASS.

- [ ] **Step 3: implement the helpers in `agent_runtime.rs`** (each builds a `SpawnSpec` then calls the M0 `spawn_child`):

```rust
    fn make_spec(role: RoleId, relation: Relation, problem: &[u8], context: &[u8], tier: AgentTier, budget: u32) -> SpawnSpec {
        let mut s = SpawnSpec {
            role, relation, tier_request: tier, budget_request: budget,
            problem: [0u8; PROBLEM_MAX], problem_len: 0,
            context: [0u8; CTX_MAX], context_len: 0,
        };
        let pn = problem.len().min(PROBLEM_MAX);
        s.problem[..pn].copy_from_slice(&problem[..pn]); s.problem_len = pn;
        let cn = context.len().min(CTX_MAX);
        s.context[..cn].copy_from_slice(&context[..cn]); s.context_len = cn;
        s
    }

    /// Escalate: a child of `role` retries the parent's SAME problem; the
    /// failure reason is carried in the child's context.
    pub fn spawn_escalate(&mut self, parent: AgentId, role: RoleId, failure: &[u8], tier: AgentTier, budget: u32) -> Result<AgentId, SpawnError> {
        let (pbuf, plen) = match self.get(parent) { Some(a) => (a.problem, a.problem_len), None => return Err(SpawnError::TooMany) };
        let spec = Self::make_spec(role, Relation::Escalate, &pbuf[..plen], failure, tier, budget);
        self.spawn_child(parent, &spec)
    }

    /// Decompose: a child of `role` solves `subproblem`; context = parent problem.
    pub fn spawn_decompose(&mut self, parent: AgentId, role: RoleId, subproblem: &[u8], tier: AgentTier, budget: u32) -> Result<AgentId, SpawnError> {
        let (pbuf, plen) = match self.get(parent) { Some(a) => (a.problem, a.problem_len), None => return Err(SpawnError::TooMany) };
        let spec = Self::make_spec(role, Relation::Decompose, subproblem, &pbuf[..plen], tier, budget);
        self.spawn_child(parent, &spec)
    }

    /// Fix-blocker: a child of `role` resolves `blocker`; context = parent problem.
    pub fn spawn_blocker(&mut self, parent: AgentId, role: RoleId, blocker: &[u8], tier: AgentTier, budget: u32) -> Result<AgentId, SpawnError> {
        let (pbuf, plen) = match self.get(parent) { Some(a) => (a.problem, a.problem_len), None => return Err(SpawnError::TooMany) };
        let spec = Self::make_spec(role, Relation::Blocker, blocker, &pbuf[..plen], tier, budget);
        self.spawn_child(parent, &spec)
    }

    /// Concatenate children's results into `out`, separated by `sep`, in id order.
    /// Returns bytes written. (Generalizes M0's demo aggregation.)
    pub fn collect_children_results(&self, parent: AgentId, sep: u8, out: &mut [u8]) -> usize {
        let mut ids: [AgentId; MAX_AGENTS] = [0; MAX_AGENTS];
        let mut k = 0usize;
        for a in self.agents.iter().flatten() {
            if a.parent == Some(parent) && k < MAX_AGENTS { ids[k] = a.id; k += 1; }
        }
        ids[..k].sort_unstable();
        let mut n = 0usize;
        let mut first = true;
        for &cid in &ids[..k] {
            let (rbuf, rlen) = match self.get(cid) { Some(a) => (a.result, a.result_len), None => continue };
            if !first && n < out.len() { out[n] = sep; n += 1; }
            first = false;
            for &b in &rbuf[..rlen] { if n < out.len() { out[n] = b; n += 1; } }
        }
        n
    }
```

- [ ] **Step 4:** `cargo check` → Finished. **Step 5:** test PASS. **Step 6: commit** `feat(agent_runtime): M2 spawn helpers (escalate/decompose/blocker) + collect_children_results`.

---

## Task 2: Demo roles for escalate + blocker + no-progress

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror of the escalation-until-no-progress lifecycle):

```rust
// Mirror: an escalating role that keeps retrying the SAME (role,problem) signature
// is stopped by the no-progress guard after NO_PROGRESS_N(=2) ancestors share it.
fn m2_no_progress_depth(ancestors_with_same_sig: usize) -> bool { ancestors_with_same_sig >= 2 }
#[test]
fn escalation_stops_at_no_progress() {
    assert!(!m2_no_progress_depth(1)); // first escalation allowed
    assert!(m2_no_progress_depth(2));  // third same-sig spawn refused -> NoProgress
}
```

- [ ] **Step 2:** `cargo test-host escalation_stops_at_no_progress` → PASS.

- [ ] **Step 3: extend `RoleId` + add demo roles.** Add `DemoEscalate` and `DemoBlocker` to the `RoleId` enum (and `RoleId::kind` → `Deterministic`). Add to `run_role`'s match. Implement:
  - `run_demo_blocker(id, rt)`: first run → `spawn_blocker(id, RoleId::DemoLeaf, b"blocker-x", AgentTier::Advisory, 8)` then `Waiting`; on resume → result `"unblocked:"+ child result`, `Done`.
  - `run_demo_escalate(id, rt)`: first run → `spawn_escalate(id, RoleId::DemoEscalate, b"failed-once", parent.tier, budget)` then `Waiting`; this child has the SAME (role=DemoEscalate, problem=parent's problem) signature, so the chain hits `SpawnError::NoProgress` after `NO_PROGRESS_N` levels → the spawn returns `Err` → the role returns `Failed`. (Demonstrates the guard stopping a runaway escalation.)
  Follow the M0 read-into-locals borrow pattern (copy fields out of `rt.get(id)` before mutating `rt`).

- [ ] **Step 4:** `cargo check` → Finished. **Step 5:** `cargo test-host` green. **Step 6: commit** `feat(agent_runtime): M2 demo roles (blocker fix + escalation-until-no-progress)`.

---

## Task 3: Wire demo selection into the `agents` verb + verify

**Files:** Modify `src/kernel/agent_runtime.rs` (`run_demo` takes a pattern), `src/kernel/cli.rs` (verb args).

- [ ] **Step 1:** extend `run_demo(out, which: DemoKind)` (or add `run_demo_blocker`/`run_demo_escalate` entry fns) so `agents demo decompose` / `agents demo blocker` / `agents demo escalate` each seed the matching root role and run to quiescence.
- [ ] **Step 2:** in the `cli.rs` `agents` verb, route `demo <kind>` to the right entry (default `demo` = decompose, preserving M0 behavior).
- [ ] **Step 3:** `cargo check` + `cargo build` → Finished; `cargo test-host` green. **Commit** `feat(cli): agents demo {decompose|blocker|escalate} patterns`.
- [ ] **Step 4: boot checklist:** `agents demo blocker` → parent unblocked + Done; `agents demo escalate` → escalation chain stops with a `Failed` root at depth ≤ MAX_DEPTH and a NoProgress audit. Update memory (M2 done).

## Self-review
- Spec §5 coverage: escalate/decompose/blocker helpers ✓ (each sets relation + the right problem/context per §5); aggregation ✓ (collect_children_results); §6 no-progress exercised end-to-end ✓ (DemoEscalate). Parent-resume needs no change (M0 rule covers all three).
- Type consistency: `spawn_{escalate,decompose,blocker}(parent, role, bytes, tier, budget) -> Result<AgentId, SpawnError>`; `collect_children_results(parent, sep, &mut [u8]) -> usize`; new `RoleId::{DemoEscalate,DemoBlocker}` added to `kind()` + `run_role`.
- No placeholders: all helper bodies given; the demo-role bodies are specified behaviorally with the exact spawn calls + the borrow pattern to follow (the implementer writes the few-line bodies per the M0 demo template).
