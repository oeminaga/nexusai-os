# Multi-Agent Runtime — M1 (LLM Gate) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans. Steps use `- [ ]`. **Prereq: M0 is merged** (`agent_runtime.rs` with `AGENT_RT`, `Agent`, `AgentRuntime`, `pick_next`, `run_to_quiescence`, the `agents` verb). Re-verify M0 symbols exist before starting (line numbers below are approximate — confirm at implementation).

**Goal:** Replace the deterministic Gate with an **LLM Gate** that *proposes* the next ready agent, while the runtime *clamps* the proposal to a valid ready id within caps and falls back to the M0 deterministic policy on any failure — and charge the gate's LLM call against the step budget.

**Architecture:** Add a `gate_pick_next(&mut self) -> Option<AgentId>` that (1) builds the ready-set candidate list via the existing M0 logic, (2) if an LLM is configured and the candidate set is non-trivial, serializes the ready agents into a compact prompt and calls `kernel::llm_remote::infer`, (3) parses an agent id, (4) clamps it to a candidate (FIFO fallback otherwise), (5) decrements the budget for the gate call. The scheduler calls `gate_pick_next` instead of `pick_next`; `pick_next` stays as the deterministic clamp/fallback (unchanged).

**Tech Stack:** Rust `no_std`; `kernel::llm_remote::infer(system: &str, user: &str, max_tokens: usize, out: &mut [u8]) -> Option<usize>`; `kernel::llm_remote::is_configured() -> bool`; `kernel::llm_runtime::priority().allows_remote()`.

**Spec:** `docs/superpowers/specs/2026-06-04-multi-agent-runtime-design.md` §4 (the Gate).

---

## Conventions
Same as M0: `cargo check` (aarch64-unknown-none), `cargo test-host`, reimplement-locally mirrors, commit on `main` with `cargo fmt` + the `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>` trailer. The LLM Gate itself is **boot-verified** (needs a configured model); host tests cover the pure parse/clamp/fallback logic.

## File Structure
| File | Modify | Responsibility |
|------|--------|----------------|
| `src/kernel/agent_runtime.rs` | The ready-candidate serializer, `parse_gate_choice` (pure), `gate_pick_next` (does the infer + clamp + budget), and the scheduler swap (`run_to_quiescence` calls `gate_pick_next`). |
| `tests/kernel_unit_tests.rs` | Mirrors for `parse_gate_choice` (extract id / STOP / garbage) and the clamp-to-candidate rule. |

---

## Task 1: Pure gate-choice parsing + clamp

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror) — the Gate's reply is parsed to an id, then clamped to the candidate set:

```rust
// Mirror of agent_runtime::parse_gate_choice + clamp (keep in sync).
// Reply -> Some(id) if the reply names a candidate id; None = stop/invalid.
fn m1_parse_gate_choice(reply: &str, candidates: &[u32]) -> Option<u32> {
    // take the first integer token in the reply
    let mut num: Option<u32> = None;
    let mut cur: Option<u32> = None;
    for ch in reply.chars() {
        if let Some(d) = ch.to_digit(10) {
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add(d));
        } else if let Some(v) = cur.take() {
            num = Some(v);
            break;
        }
    }
    let id = num.or(cur)?;
    if candidates.contains(&id) { Some(id) } else { None } // clamp: must be a candidate
}
#[test]
fn gate_choice_parses_and_clamps() {
    let cands = [2u32, 3, 7];
    assert_eq!(m1_parse_gate_choice("run agent 3 next", &cands), Some(3));
    assert_eq!(m1_parse_gate_choice("7", &cands), Some(7));
    assert_eq!(m1_parse_gate_choice("agent 99", &cands), None); // not a candidate -> fallback
    assert_eq!(m1_parse_gate_choice("STOP", &cands), None);
    assert_eq!(m1_parse_gate_choice("", &cands), None);
}
```

- [ ] **Step 2:** `cargo test-host gate_choice_parses_and_clamps` → PASS.

- [ ] **Step 3: implement in `agent_runtime.rs`:**

```rust
    /// Ready agent ids in deterministic (lowest-depth, FIFO) order — the
    /// candidate set the Gate chooses from (and the fallback order).
    fn ready_candidates(&self, out: &mut [AgentId; MAX_AGENTS]) -> usize {
        let mut n = 0;
        for a in self.agents.iter().flatten() {
            if a.state == AgentState::Ready && n < MAX_AGENTS {
                out[n] = a.id;
                n += 1;
            }
        }
        // sort by (depth, enqueue_seq)
        out[..n].sort_unstable_by_key(|&id| {
            self.get(id).map(|a| (a.depth, a.enqueue_seq)).unwrap_or((u8::MAX, u32::MAX))
        });
        n
    }
```

```rust
/// Parse the first integer in `reply`; return it only if it is in `candidates`
/// (the clamp). None = stop / invalid / not-a-candidate -> caller uses FIFO.
pub fn parse_gate_choice(reply: &[u8], candidates: &[AgentId]) -> Option<AgentId> {
    let mut cur: Option<u32> = None;
    let mut found: Option<u32> = None;
    for &b in reply {
        if b.is_ascii_digit() {
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add((b - b'0') as u32));
        } else if let Some(v) = cur.take() {
            found = Some(v);
            break;
        }
    }
    let id = found.or(cur)?;
    if candidates.contains(&id) {
        Some(id)
    } else {
        None
    }
}
```

- [ ] **Step 4:** `cargo check` → Finished. **Step 5:** test PASS. **Step 6: commit** `feat(agent_runtime): M1 gate-choice parsing + ready-candidate ordering`.

---

## Task 2: `gate_pick_next` (LLM infer + clamp + budget) and scheduler swap

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: failing test** (mirror of the budget/fallback decision — the infer itself is boot-only):

```rust
// Mirror: gate cost is charged once; on LLM unavailable or unparsable, fall back
// to the first candidate (FIFO). Returns (chosen, budget_after, used_llm).
fn m1_gate_decide(candidates: &[u32], llm_reply: Option<&str>, budget: u32) -> (Option<u32>, u32, bool) {
    if candidates.is_empty() { return (None, budget, false); }
    match llm_reply {
        Some(r) if budget > 0 => {
            let b2 = budget - 1; // gate call costs 1
            let choice = m1_parse_gate_choice(r, candidates).or_else(|| candidates.first().copied());
            (choice, b2, true)
        }
        _ => (candidates.first().copied(), budget, false), // FIFO fallback, no charge
    }
}
#[test]
fn gate_decide_charges_and_falls_back() {
    assert_eq!(m1_gate_decide(&[2,3,7], Some("3"), 10), (Some(3), 9, true));
    assert_eq!(m1_gate_decide(&[2,3,7], Some("junk"), 10), (Some(2), 9, true)); // fallback to first candidate
    assert_eq!(m1_gate_decide(&[2,3,7], None, 10), (Some(2), 10, false));        // no LLM -> FIFO, no charge
    assert_eq!(m1_gate_decide(&[], Some("3"), 10), (None, 10, false));
}
```

- [ ] **Step 2:** `cargo test-host gate_decide_charges_and_falls_back` → PASS.

- [ ] **Step 3: implement `gate_pick_next` + the prompt serializer in `agent_runtime.rs`:**

```rust
    /// Serialize the ready candidates into `out` (a compact list the Gate reads).
    /// Format: one line per agent "id=<id> role=<role> depth=<d> problem=<...>".
    fn serialize_ready(&self, cands: &[AgentId], out: &mut impl core::fmt::Write) {
        let _ = writeln!(out, "Ready agents (choose ONE id to run next, or reply STOP):");
        for &id in cands {
            if let Some(a) = self.get(id) {
                let plen = a.problem_len.min(80);
                let _ = write!(out, "id={} role={:?} depth={} problem=", a.id, a.role, a.depth);
                for &b in &a.problem[..plen] {
                    let c = if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' };
                    let _ = out.write_char(c);
                }
                let _ = writeln!(out);
            }
        }
    }

    /// M1 LLM Gate: ask the model which ready agent runs next; clamp to a valid
    /// candidate; FIFO fallback when no LLM / unparsable; charge the budget for
    /// the gate call. The scheduler calls this instead of `pick_next`.
    pub fn gate_pick_next(&mut self) -> Option<AgentId> {
        let mut cbuf = [0u32; MAX_AGENTS];
        let n = self.ready_candidates(&mut cbuf);
        if n == 0 {
            return None;
        }
        let cands = &cbuf[..n];
        // Use the LLM only when configured + remote allowed + budget remains.
        let llm_ok = crate::kernel::llm_remote::is_configured()
            && crate::kernel::llm_runtime::priority().allows_remote()
            && self.step_budget > 0;
        if !llm_ok {
            return Some(cands[0]); // FIFO fallback, no charge
        }
        // Build the prompt into a fixed buffer (no alloc).
        let mut prompt = ArrayWriter::new();
        self.serialize_ready(cands, &mut prompt);
        const SYS: &str = "You are the Gate scheduler for a multi-agent runtime. Reply with ONLY the integer id of the one ready agent that should run next, or the word STOP. No other text.";
        let mut reply = [0u8; 32];
        self.step_budget -= 1; // gate call costs one budget step
        let got = crate::kernel::llm_remote::infer(SYS, prompt.as_str(), 8, &mut reply);
        match got {
            Some(len) => parse_gate_choice(&reply[..len], cands).or(Some(cands[0])),
            None => Some(cands[0]),
        }
    }
```

Add a tiny fixed-capacity `core::fmt::Write` sink (no alloc) near the top of the module:
```rust
struct ArrayWriter {
    buf: [u8; 1024],
    len: usize,
}
impl ArrayWriter {
    fn new() -> Self {
        ArrayWriter { buf: [0u8; 1024], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}
impl core::fmt::Write for ArrayWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}
```

- [ ] **Step 4: swap the scheduler** — in `run_to_quiescence`, change `let Some(id) = self.pick_next() else { break };` to `let Some(id) = self.gate_pick_next() else { break };`. Keep `pick_next` (now the documented deterministic fallback used inside `gate_pick_next`'s candidate ordering — `ready_candidates` already encodes it).
- [ ] **Step 5:** `cargo check` + `cargo build --target aarch64-unknown-none` → Finished. `cargo test-host` → green.
- [ ] **Step 6: commit** `feat(agent_runtime): M1 LLM Gate (gate_pick_next: infer + clamp + budget + FIFO fallback)`.

---

## Task 3: Verify + boot checklist + memory

- [ ] `cargo test-host` all pass; `cargo build` Finished.
- [ ] **Boot checklist (needs a configured remote LLM):** with an LLM configured, `agents demo` still completes (the Gate now drives ordering); with NO LLM, `agents demo` behaves exactly as M0 (FIFO) — confirm both. Verify the gate call draws budget (the run uses ≥1 extra step per scheduling decision vs M0).
- [ ] Update the memory entry `multi_agent_runtime_2026_06_04.md`: M1 done, Gate now LLM-driven behind `gate_pick_next`, clamped + FIFO-fallback + budgeted.

## Self-review
- Spec §4 coverage: LLM proposes (gate_pick_next infer) ✓; runtime clamps to a ready candidate ✓; FIFO fallback on unavailable/invalid ✓; gate budgeted ✓; never bypasses caps (it only picks among already-`ready_candidates`, which are within caps) ✓.
- No placeholders: `infer`/`is_configured`/`priority().allows_remote()` are the real APIs (`llm_remote.rs:725`, etc.) — re-confirm signatures at implementation. `ArrayWriter` avoids alloc in the no_std gate path.
- Type consistency: `gate_pick_next(&mut self) -> Option<AgentId>` mirrors `pick_next`'s return; `parse_gate_choice(&[u8], &[AgentId]) -> Option<AgentId>`.
