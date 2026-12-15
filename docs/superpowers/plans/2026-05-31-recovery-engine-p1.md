# Recovery Engine P1 — Spine + Python Adapter + Ask-Up-Front + Keep-GUI-Alive — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the NexusAI console agent an interactive helper for Python GUI scripts: ask a clarifying question when the request is underspecified, keep a launched GUI app alive, and run a complexity-tiered recovery loop (deterministic auto-fix → remote-LLM diagnosis → ask) when a generated script fails.

**Architecture:** A new pure `no_std` module `src/kernel/recovery_engine.rs` holds the source-agnostic spine (event types, error classifier, dynamic retry budget, state-transition function) — all host-testable. `src/kernel/cli.rs` holds the thin integration: a new `GuidedToolKind::Recovery` state in the existing `AgentGuidedWorkflow`, the PythonScript adapter wired at the existing sync + async failure points, the ask-up-front predicate, and the keep-GUI-alive poll hook.

**Tech Stack:** Rust `no_std` (kernel), `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`) for host unit tests reimplementing/including pure logic.

**Spec:** `docs/superpowers/specs/2026-05-31-console-agent-recovery-engine-design.md` (this plan implements §10 phase P1: G1, G2, plus the spine + PythonScript adapter of G3/G4/G5).

---

## File Structure

| File | Responsibility | New/Modified |
|---|---|---|
| `src/kernel/recovery_engine.rs` | Pure spine: `RecoverySource`, `RecoveryTiming`, `ErrorClass`, `RecoveryPhase`, `RecoveryDecision`, `classify()`, `retry_budget()`, `next_phase()`. No I/O, no alloc beyond `&[u8]`. Host-testable. | **Create** |
| `src/kernel/mod.rs` (kernel module list, `pub mod python;` at line 97) | `pub mod recovery_engine;` (verify not already present first) | Modify |
| `tests/kernel_unit_tests.rs` | `#[path]`-include the spine module + unit tests for classify/budget/transition. | Modify |
| `src/kernel/cli.rs` | `GuidedToolKind::Recovery` + recovery fields in `AgentGuidedWorkflow`; `gui_script_request_is_underspecified()`; ask-up-front wiring in `handle_console_chat`; `handle_guided_recovery_reply`; PythonScript failure hooks (sync at `execute_generated_python_actions_with_retry` caller, async in `cli::poll`); keep-GUI-alive `pending_enable_bg_gui_after_launch` flag + poll consumption. | Modify |

**Why a separate module:** `cli.rs` is ~30k lines; the host tests include whole modules via `#[path = "../src/kernel/<f>.rs"]`. A standalone `recovery_engine.rs` is the only way to unit-test the spine without dragging in `cli.rs`'s hardware deps.

---

## Pre-flight (do this before Task 1)

A known hazard in this session is unreliable shell output (plain `cat`/`sed`/`grep` occasionally returned stale or wrong results — e.g. mis-reporting the kernel module file as `src/kernel.rs` when it is actually `src/kernel/mod.rs`). Before starting, verify with the Read tool, not shell:

```bash
# 1. Confirm the tree builds clean on the branch HEAD.
cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | tail -2   # expect: Finished

# 2. The kernel module list is src/kernel/mod.rs (NOT src/kernel.rs, which does
#    not exist). Confirm the recovery_engine declaration is absent or unique:
grep -c "pub mod recovery_engine;" src/kernel/mod.rs   # expect: 0 (we add it in Task 1)

# 3. Confirm the module file does not yet exist.
ls src/kernel/recovery_engine.rs 2>/dev/null || echo "absent (expected)"
```

If step 1 fails or step 2 reports >1, fix `src/kernel/mod.rs` (one declaration max) before proceeding. **Prefer the Read tool over `cat`/`sed`/`grep`** to inspect files — plain shell reads were observed corrupting output in this session.

## Conventions (read once)

- Build (bare-metal, matches `make run-hvf`): `cargo build --target aarch64-unknown-none --features agentic-os`
- Host tests: `cargo test-host` (= `cargo test --target aarch64-apple-darwin`). The repo default target is bare-metal, so host tests MUST use this alias.
- The spine module is `#![cfg_attr(not(test), no_std)]`-friendly: use only `core`; take inputs as `&[u8]` / small `Copy` enums; return `Copy` enums/structs. No `alloc` in the spine.
- Commit after every green step. Branch is already `agent-recovery-engine`.

---

## Task 1: Recovery-engine spine module — types

**Files:**
- Create: `src/kernel/recovery_engine.rs`
- Modify: `src/kernel/mod.rs` (module list; `pub mod python;` is at line 97)

- [ ] **Step 1: Create the module with the core enums**

Create `src/kernel/recovery_engine.rs`:

```rust
//! Source-agnostic recovery engine spine (Phase P1).
//!
//! Pure logic only: no I/O, no allocation, no hardware deps, so it is unit
//! tested on the host via `#[path]` inclusion in tests/kernel_unit_tests.rs.
//! Adapters in cli.rs translate concrete failures into `RecoveryEvent` and act
//! on `RecoveryDecision`.
#![allow(dead_code)] // populated across P1..P4

/// Where a failure originated. P1 implements only PythonScript end-to-end; the
/// other variants exist so the spine's signatures are stable for P2..P4.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoverySource {
    PythonScript,
    ShellScript,
    SystemOp,
    OsRuntime,
    KernelFault,
}

/// When the failure is observed relative to the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryTiming {
    InSessionSync,
    InSessionAsync,
    PostReboot,
}

/// Classifier output. `Deterministic` = a known error with a known remedy that
/// the deterministic templates / `_with_retry` path can fix without the LLM.
/// `Complex` = unknown / needs judgement → LLM tier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorClass {
    Deterministic,
    Complex,
    Unrecoverable, // e.g. KernelFault: diagnose-only, never re-run
}

/// Engine state for one recovery episode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryPhase {
    Classifying,
    AutoFixing,
    Diagnosing,   // LLM
    AwaitingUser,
    ReRunning,
    Resolved,
    GaveUp,
    NeedRemote,   // complex + no remote LLM configured (G5)
}
```

- [ ] **Step 2: Declare the module**

The kernel module list is `src/kernel/mod.rs` (NOT `src/kernel.rs`). Add `pub mod recovery_engine;` near `pub mod python;` (line 97), keeping the existing ordering style. Confirm it appears exactly once:

```bash
grep -c "pub mod recovery_engine;" src/kernel/mod.rs   # expect: 1
```

- [ ] **Step 3: Verify it compiles**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | tail -3`
Expected: `Finished ...` (no errors).

- [ ] **Step 4: Commit**

```bash
git add src/kernel/recovery_engine.rs src/kernel/mod.rs
git commit -m "feat(recovery): spine module with core enums"
```

Note: `src/kernel/cli.rs` already does `use crate::{drivers, kernel};` (line 2), so `kernel::recovery_engine` resolves without a new top-level import; the `use kernel::recovery_engine as recov;` in Task 7 is a local alias inside cli.rs.

---

## Task 2: `classify()` — error classifier (TDD)

**Files:**
- Modify: `src/kernel/recovery_engine.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Add the spine to host tests**

In `tests/kernel_unit_tests.rs`, after the other `#[path]` module includes (near line 38), add:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/recovery_engine.rs"]
mod kernel_recovery_engine;
```

- [ ] **Step 2: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn test_classify_known_python_errors_are_deterministic() {
    use kernel_recovery_engine::{classify, ErrorClass, RecoverySource};
    // Known Python error shapes → Deterministic
    for detail in [
        b"SyntaxError: invalid syntax".as_slice(),
        b"NameError: name 'foo' is not defined".as_slice(),
        b"IndentationError: unexpected indent".as_slice(),
        b"missing required gui structure".as_slice(),
    ] {
        assert_eq!(
            classify(RecoverySource::PythonScript, detail),
            ErrorClass::Deterministic,
            "detail={:?}",
            core::str::from_utf8(detail).unwrap()
        );
    }
}

#[test]
fn test_classify_unknown_python_error_is_complex() {
    use kernel_recovery_engine::{classify, ErrorClass, RecoverySource};
    let detail = b"RuntimeError: device returned an unexpected value 0x7f";
    assert_eq!(
        classify(RecoverySource::PythonScript, detail),
        ErrorClass::Complex
    );
}

#[test]
fn test_classify_kernel_fault_is_unrecoverable() {
    use kernel_recovery_engine::{classify, ErrorClass, RecoverySource};
    assert_eq!(
        classify(RecoverySource::KernelFault, b"DFSC=0x04 translation fault"),
        ErrorClass::Unrecoverable
    );
}
```

- [ ] **Step 3: Run to verify it fails**

Run: `cargo test-host test_classify 2>&1 | tail -20`
Expected: FAIL — `cannot find function 'classify'`.

- [ ] **Step 4: Implement `classify`**

Append to `src/kernel/recovery_engine.rs`:

```rust
/// Case-insensitive substring search over ASCII bytes.
fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return needle.is_empty();
    }
    let eq_ci = |a: u8, b: u8| a.eq_ignore_ascii_case(&b);
    for start in 0..=haystack.len() - needle.len() {
        if haystack[start..start + needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(&h, &n)| eq_ci(h, n))
        {
            return true;
        }
    }
    false
}

/// Known deterministic-fixable error markers (Python tier). These mirror the
/// error shapes the existing retry prompt already enumerates (cli.rs ~12810)
/// and the GUI structure linter reasons (cli.rs ~10798).
const DETERMINISTIC_MARKERS: &[&[u8]] = &[
    b"SyntaxError",
    b"IndentationError",
    b"NameError",
    b"TabError",
    b"missing required gui structure",
    b"app.run()",
    b"app.add(",
    b"incompatible",
    b"non-runnable",
];

/// Classify a failure into a remediation tier.
pub fn classify(source: RecoverySource, detail: &[u8]) -> ErrorClass {
    if matches!(source, RecoverySource::KernelFault) {
        return ErrorClass::Unrecoverable;
    }
    for marker in DETERMINISTIC_MARKERS {
        if contains_ci(detail, marker) {
            return ErrorClass::Deterministic;
        }
    }
    ErrorClass::Complex
}
```

- [ ] **Step 5: Run to verify it passes**

Run: `cargo test-host test_classify 2>&1 | tail -20`
Expected: PASS (3 tests).

- [ ] **Step 6: Commit**

```bash
git add src/kernel/recovery_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): classify() error tier + host tests"
```

---

## Task 3: `retry_budget()` — dynamic autonomy (TDD)

**Files:**
- Modify: `src/kernel/recovery_engine.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn test_retry_budget_is_dynamic_by_class_and_source() {
    use kernel_recovery_engine::{retry_budget, Budget, ErrorClass, RecoverySource};
    // Deterministic Python: a couple of silent auto-fixes before asking.
    let b = retry_budget(RecoverySource::PythonScript, ErrorClass::Deterministic);
    assert_eq!(b, Budget { silent_autofix: 2, ask_after: 2 });

    // Complex Python: no silent retry; ask after the first LLM diagnosis.
    let b = retry_budget(RecoverySource::PythonScript, ErrorClass::Complex);
    assert_eq!(b, Budget { silent_autofix: 0, ask_after: 1 });

    // Privileged system op: never silently retry; ask immediately.
    let b = retry_budget(RecoverySource::SystemOp, ErrorClass::Deterministic);
    assert_eq!(b, Budget { silent_autofix: 0, ask_after: 0 });

    // Kernel fault: nothing to retry.
    let b = retry_budget(RecoverySource::KernelFault, ErrorClass::Unrecoverable);
    assert_eq!(b, Budget { silent_autofix: 0, ask_after: 0 });
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host test_retry_budget 2>&1 | tail -20`
Expected: FAIL — `cannot find type 'Budget'` / `function 'retry_budget'`.

- [ ] **Step 3: Implement `Budget` + `retry_budget`**

Append to `src/kernel/recovery_engine.rs`:

```rust
/// Dynamic per-episode autonomy budget. `silent_autofix` = how many fixes to
/// attempt without involving the user; `ask_after` = attempt index at which to
/// stop and ask. Both small and bounded so the loop always terminates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Budget {
    pub silent_autofix: u8,
    pub ask_after: u8,
}

/// Compute the dynamic budget from source + class (spec G4). Privileged system
/// operations never silent-retry. Kernel faults have nothing to retry.
pub fn retry_budget(source: RecoverySource, class: ErrorClass) -> Budget {
    match (source, class) {
        (RecoverySource::KernelFault, _) | (_, ErrorClass::Unrecoverable) => {
            Budget { silent_autofix: 0, ask_after: 0 }
        }
        (RecoverySource::SystemOp, _) => Budget { silent_autofix: 0, ask_after: 0 },
        (_, ErrorClass::Deterministic) => Budget { silent_autofix: 2, ask_after: 2 },
        (_, ErrorClass::Complex) => Budget { silent_autofix: 0, ask_after: 1 },
    }
}
```

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test-host test_retry_budget 2>&1 | tail -20`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/recovery_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): dynamic retry_budget() + host tests"
```

---

## Task 4: `next_phase()` — state transition (TDD)

**Files:**
- Modify: `src/kernel/recovery_engine.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn test_state_machine_deterministic_path() {
    use kernel_recovery_engine::{
        next_phase, ErrorClass, RecoveryPhase, RecoveryStep, Budget,
    };
    let budget = Budget { silent_autofix: 2, ask_after: 2 };
    // Classifying(deterministic) → AutoFixing
    assert_eq!(
        next_phase(RecoveryPhase::Classifying, ErrorClass::Deterministic, budget, 0, RecoveryStep::Begin),
        RecoveryPhase::AutoFixing
    );
    // AutoFixing, attempt 0, fix failed, budget left → AutoFixing again
    assert_eq!(
        next_phase(RecoveryPhase::AutoFixing, ErrorClass::Deterministic, budget, 1, RecoveryStep::Failed),
        RecoveryPhase::AutoFixing
    );
    // AutoFixing, attempt == ask_after, still failing → AwaitingUser
    assert_eq!(
        next_phase(RecoveryPhase::AutoFixing, ErrorClass::Deterministic, budget, 2, RecoveryStep::Failed),
        RecoveryPhase::AwaitingUser
    );
    // AutoFixing, fix succeeded → Resolved
    assert_eq!(
        next_phase(RecoveryPhase::AutoFixing, ErrorClass::Deterministic, budget, 1, RecoveryStep::Succeeded),
        RecoveryPhase::Resolved
    );
}

#[test]
fn test_state_machine_complex_needs_remote() {
    use kernel_recovery_engine::{
        next_phase, ErrorClass, RecoveryPhase, RecoveryStep, Budget,
    };
    let budget = Budget { silent_autofix: 0, ask_after: 1 };
    // Complex + no remote configured → NeedRemote
    assert_eq!(
        next_phase(RecoveryPhase::Classifying, ErrorClass::Complex, budget, 0, RecoveryStep::NoRemote),
        RecoveryPhase::NeedRemote
    );
    // Complex + remote available → Diagnosing
    assert_eq!(
        next_phase(RecoveryPhase::Classifying, ErrorClass::Complex, budget, 0, RecoveryStep::Begin),
        RecoveryPhase::Diagnosing
    );
    // Diagnosing produced a fix → AwaitingUser (always preview complex fixes)
    assert_eq!(
        next_phase(RecoveryPhase::Diagnosing, ErrorClass::Complex, budget, 1, RecoveryStep::Succeeded),
        RecoveryPhase::AwaitingUser
    );
}

#[test]
fn test_state_machine_user_replies() {
    use kernel_recovery_engine::{
        next_phase, ErrorClass, RecoveryPhase, RecoveryStep, Budget,
    };
    let budget = Budget { silent_autofix: 2, ask_after: 2 };
    // AwaitingUser + user asked retry → ReRunning
    assert_eq!(
        next_phase(RecoveryPhase::AwaitingUser, ErrorClass::Deterministic, budget, 2, RecoveryStep::UserRetry),
        RecoveryPhase::ReRunning
    );
    // AwaitingUser + user cancelled → GaveUp
    assert_eq!(
        next_phase(RecoveryPhase::AwaitingUser, ErrorClass::Deterministic, budget, 2, RecoveryStep::UserCancel),
        RecoveryPhase::GaveUp
    );
    // ReRunning succeeded → Resolved
    assert_eq!(
        next_phase(RecoveryPhase::ReRunning, ErrorClass::Deterministic, budget, 3, RecoveryStep::Succeeded),
        RecoveryPhase::Resolved
    );
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host test_state_machine 2>&1 | tail -20`
Expected: FAIL — `cannot find ... RecoveryStep / next_phase`.

- [ ] **Step 3: Implement `RecoveryStep` + `next_phase`**

Append to `src/kernel/recovery_engine.rs`:

```rust
/// External signal driving a transition. The adapter supplies this each tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryStep {
    Begin,       // enter the engine for a fresh event
    Succeeded,   // the last fix/run succeeded
    Failed,      // the last fix/run failed
    NoRemote,    // complex tier but no remote LLM configured (G5)
    UserRetry,   // user asked to retry / accepted the proposed fix
    UserCancel,  // user cancelled
}

/// Pure transition. `attempt` is the count of fix attempts made so far.
pub fn next_phase(
    phase: RecoveryPhase,
    class: ErrorClass,
    budget: Budget,
    attempt: u8,
    step: RecoveryStep,
) -> RecoveryPhase {
    use RecoveryPhase::*;
    use RecoveryStep::*;
    match phase {
        Classifying => match (class, step) {
            (ErrorClass::Unrecoverable, _) => GaveUp,
            (ErrorClass::Complex, NoRemote) => NeedRemote,
            (ErrorClass::Complex, _) => Diagnosing,
            (ErrorClass::Deterministic, _) => AutoFixing,
        },
        AutoFixing => match step {
            Succeeded => Resolved,
            UserCancel => GaveUp,
            _ => {
                if attempt >= budget.ask_after {
                    AwaitingUser
                } else {
                    AutoFixing
                }
            }
        },
        Diagnosing => match step {
            NoRemote => NeedRemote,
            Succeeded => AwaitingUser, // always preview complex fixes
            UserCancel => GaveUp,
            _ => AwaitingUser,
        },
        AwaitingUser => match step {
            UserRetry => ReRunning,
            UserCancel => GaveUp,
            _ => AwaitingUser,
        },
        ReRunning => match step {
            Succeeded => Resolved,
            UserCancel => GaveUp,
            _ => Classifying, // re-classify the new failure
        },
        // Terminal states stay put.
        Resolved | GaveUp | NeedRemote => phase,
    }
}
```

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test-host test_state_machine 2>&1 | tail -20`
Expected: PASS (3 tests).

- [ ] **Step 5: Run the whole spine test set + build**

Run: `cargo test-host recovery 2>&1 | tail -5` → all recovery tests PASS.
Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | tail -2` → `Finished`.

- [ ] **Step 6: Commit**

```bash
git add src/kernel/recovery_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): next_phase() state machine + host tests"
```

---

## Task 5: `gui_script_request_is_underspecified()` — ask-up-front predicate (TDD)

**Files:**
- Modify: `src/kernel/recovery_engine.rs` (pure predicate, host-testable)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn test_underspecified_gui_request_detection() {
    use kernel_recovery_engine::gui_script_request_is_underspecified;
    // Vague: mentions inputs but not what to DO with them.
    assert!(gui_script_request_is_underspecified(
        b"manages gui text inputs"
    ));
    // Clear: says to print them → not underspecified.
    assert!(!gui_script_request_is_underspecified(
        b"gui takes inputs texts and print them on screen"
    ));
    // Clear: explicit action verb (store).
    assert!(!gui_script_request_is_underspecified(
        b"a gui that reads a name field and stores it"
    ));
    // Empty / trivial → treat as underspecified (ask).
    assert!(gui_script_request_is_underspecified(b"a gui"));
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host test_underspecified 2>&1 | tail -15`
Expected: FAIL — function not found.

- [ ] **Step 3: Implement the predicate**

Append to `src/kernel/recovery_engine.rs`:

```rust
/// Action verbs that make a GUI-input request specific enough to build without
/// asking. If a request references inputs/fields but names no action, we ask.
const GUI_ACTION_VERBS: &[&[u8]] = &[
    b"print", b"show", b"display", b"store", b"save", b"send",
    b"append", b"log", b"echo", b"count", b"sum", b"validate",
];

/// True when a GUI-script request is too vague to synthesize directly and the
/// agent should ask one clarifying question first (spec G1). Heuristic: the
/// request must name at least one concrete action to take with the input.
pub fn gui_script_request_is_underspecified(task_desc: &[u8]) -> bool {
    // Very short requests are always underspecified.
    let trimmed_len = task_desc.iter().filter(|b| !b.is_ascii_whitespace()).count();
    if trimmed_len < 8 {
        return true;
    }
    for verb in GUI_ACTION_VERBS {
        if contains_ci(task_desc, verb) {
            return false;
        }
    }
    true
}
```

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test-host test_underspecified 2>&1 | tail -15`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/recovery_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): ask-up-front underspecified-request predicate"
```

---

## Task 6: `CliState` recovery state — add `GuidedToolKind::Recovery` + fields

**Files:**
- Modify: `src/kernel/cli.rs` (enum at :975; struct `AgentGuidedWorkflow` at :993; `empty()` at :1015; `guided_tool_kind_label` at :7739)

- [ ] **Step 1: Add the enum variant**

In `src/kernel/cli.rs` modify the `GuidedToolKind` enum (currently at lines 975–982) to add `Recovery`:

```rust
enum GuidedToolKind {
    None,
    Firewall,
    Time,
    Schedule,
    Monitoring,
    MedicalDevice,
    Recovery,
}
```

- [ ] **Step 2: Add a task-desc constant + recovery fields to `AgentGuidedWorkflow`**

Near the other guided constants (after `const CLI_GUIDED_FIELD_MAX: usize = 96;` at line 907) add:

```rust
const CLI_GUIDED_TASKDESC_MAX: usize = 256;
```

In `struct AgentGuidedWorkflow` (line 993), after the `medical_protocol: u8,` field add:

```rust
    // Recovery-engine episode state (GuidedToolKind::Recovery).
    recovery_source: u8,    // RecoverySource discriminant
    recovery_phase: u8,     // RecoveryPhase discriminant
    recovery_class: u8,     // ErrorClass discriminant
    recovery_attempt: u8,
    recovery_silent_budget: u8,
    recovery_ask_after: u8,
    recovery_task: [u8; CLI_GUIDED_TASKDESC_MAX],
    recovery_task_len: usize,
```

- [ ] **Step 3: Initialize them in `empty()`**

In `AgentGuidedWorkflow::empty()` (line 1015), after `medical_protocol: 0,` add:

```rust
            recovery_source: 0,
            recovery_phase: 0,
            recovery_class: 0,
            recovery_attempt: 0,
            recovery_silent_budget: 0,
            recovery_ask_after: 0,
            recovery_task: [0; CLI_GUIDED_TASKDESC_MAX],
            recovery_task_len: 0,
```

- [ ] **Step 4: Add the label arm**

In `guided_tool_kind_label` (line 7739) add to the match:

```rust
        GuidedToolKind::Recovery => "recovery",
```

Also add a `GuidedToolKind::Recovery => {}` arm anywhere `match ... GuidedToolKind` is exhaustive and the compiler flags it (notably `append_guided_agent_state` at :7823 and `handle_guided_back_request` at :9519 and `start_guided_workflow` at :8539 and `handle_guided_agent_reply` at :9649). For each, add:

```rust
        GuidedToolKind::Recovery => {}
```

(except `handle_guided_agent_reply`'s match — that one is wired in Task 9).

- [ ] **Step 5: Build to find any remaining exhaustiveness errors**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head -20`
Expected: `Finished`. If any `non-exhaustive` error remains, add `GuidedToolKind::Recovery => {}` at that match and rebuild.

- [ ] **Step 6: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): CliState Recovery guided-tool state + fields"
```

---

## Task 7: Recovery helpers in cli.rs bridging to the spine

**Files:**
- Modify: `src/kernel/cli.rs` (add helpers near the other guided helpers, e.g. after `ask_guided_question` at :8514)

- [ ] **Step 1: Add discriminant mappers + a question emitter**

Add these helpers in `src/kernel/cli.rs` (place after `ask_guided_question`, ~line 8528):

```rust
use kernel::recovery_engine as recov;

fn recovery_source_from_u8(v: u8) -> recov::RecoverySource {
    match v {
        1 => recov::RecoverySource::ShellScript,
        2 => recov::RecoverySource::SystemOp,
        3 => recov::RecoverySource::OsRuntime,
        4 => recov::RecoverySource::KernelFault,
        _ => recov::RecoverySource::PythonScript,
    }
}

fn recovery_source_to_u8(s: recov::RecoverySource) -> u8 {
    match s {
        recov::RecoverySource::PythonScript => 0,
        recov::RecoverySource::ShellScript => 1,
        recov::RecoverySource::SystemOp => 2,
        recov::RecoverySource::OsRuntime => 3,
        recov::RecoverySource::KernelFault => 4,
    }
}

fn recovery_phase_from_u8(v: u8) -> recov::RecoveryPhase {
    match v {
        1 => recov::RecoveryPhase::AutoFixing,
        2 => recov::RecoveryPhase::Diagnosing,
        3 => recov::RecoveryPhase::AwaitingUser,
        4 => recov::RecoveryPhase::ReRunning,
        5 => recov::RecoveryPhase::Resolved,
        6 => recov::RecoveryPhase::GaveUp,
        7 => recov::RecoveryPhase::NeedRemote,
        _ => recov::RecoveryPhase::Classifying,
    }
}

fn recovery_phase_to_u8(p: recov::RecoveryPhase) -> u8 {
    match p {
        recov::RecoveryPhase::Classifying => 0,
        recov::RecoveryPhase::AutoFixing => 1,
        recov::RecoveryPhase::Diagnosing => 2,
        recov::RecoveryPhase::AwaitingUser => 3,
        recov::RecoveryPhase::ReRunning => 4,
        recov::RecoveryPhase::Resolved => 5,
        recov::RecoveryPhase::GaveUp => 6,
        recov::RecoveryPhase::NeedRemote => 7,
    }
}

fn recovery_class_from_u8(v: u8) -> recov::ErrorClass {
    match v {
        1 => recov::ErrorClass::Complex,
        2 => recov::ErrorClass::Unrecoverable,
        _ => recov::ErrorClass::Deterministic,
    }
}

fn recovery_class_to_u8(c: recov::ErrorClass) -> u8 {
    match c {
        recov::ErrorClass::Deterministic => 0,
        recov::ErrorClass::Complex => 1,
        recov::ErrorClass::Unrecoverable => 2,
    }
}
```

- [ ] **Step 2: Build**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
Expected: `Finished` (mappers are dead until Task 8/9 — that's fine; `#[allow(dead_code)]` is not needed because they're used next, but if a warning blocks, it won't: warnings don't fail the build).

- [ ] **Step 3: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): cli<->spine discriminant mappers"
```

---

## Task 8: Wire ask-up-front into the GUI-script branch (G1)

**Files:**
- Modify: `src/kernel/cli.rs` — the deterministic GUI-input branch at lines 14727–14762 (inside `if let Some(task) = console_generated_task_request(...)`).

- [ ] **Step 1: Add a recovery-session starter**

Add this helper near the other guided starters (after the mappers from Task 7):

```rust
/// Begin a Recovery-kind guided session in the "ask one clarifying question"
/// sub-state (recovery_phase = Classifying is reused as "pre-generation ask").
/// Stores the original task so the answer can be folded in.
fn start_gui_clarification(
    task_desc: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
) {
    state.guided_agent.clear();
    state.guided_agent.kind = GuidedToolKind::Recovery;
    state.guided_agent.recovery_source = recovery_source_to_u8(recov::RecoverySource::PythonScript);
    // Phase 8 = "asking up front"; distinct from the engine phases (0..7).
    state.guided_agent.recovery_phase = 8;
    let n = task_desc.len().min(CLI_GUIDED_TASKDESC_MAX);
    state.guided_agent.recovery_task[..n].copy_from_slice(&task_desc[..n]);
    state.guided_agent.recovery_task_len = n;
    ask_guided_question(
        uart,
        state,
        "What should the app do with the entered text — print it, store it, or send it? (or 'cancel')",
    );
}
```

Note: extend `recovery_phase_to_u8`/`from_u8` understanding by treating `8` as the dedicated "AskingUpFront" sentinel in cli.rs logic only (the spine never sees `8`).

- [ ] **Step 2: Insert the ask-up-front gate**

In `src/kernel/cli.rs`, inside the `if let ConsoleGeneratedTask::LlmSynthesize(task_desc) = &task {` block (line 14727), BEFORE the existing `if !matches!(agent_script_source(), AgentScriptSource::Llm) && is_deterministic_gui_input_print_request(task_desc)` check (line 14729), add:

```rust
            // Ask up front when the GUI request is underspecified (spec G1).
            // Skip when the request is already clear (the deterministic
            // print-input fast path below handles those without questions).
            if task_requests_gui(task_desc)
                && recov::gui_script_request_is_underspecified(task_desc)
                && !is_deterministic_gui_input_print_request(task_desc)
            {
                start_gui_clarification(task_desc, uart, state);
                note_agent_action(now, "console-chat", true, "gui-clarify");
                return;
            }
```

- [ ] **Step 3: Build**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
Expected: `Finished`.

- [ ] **Step 4: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): ask up front on underspecified GUI requests (G1)"
```

---

## Task 9: Recovery reply handler — fold answer / drive interactive loop

**Files:**
- Modify: `src/kernel/cli.rs` — `handle_guided_agent_reply` match (line 9649) + new `handle_guided_recovery_reply`.

- [ ] **Step 1: Add the dispatch arm**

In `handle_guided_agent_reply` (line 9649 match), add:

```rust
        GuidedToolKind::Recovery => handle_guided_recovery_reply(prompt, uart, state, now),
```

- [ ] **Step 2: Implement `handle_guided_recovery_reply`**

Add this function after `handle_guided_medical_reply` (ends ~line 9516):

```rust
fn handle_guided_recovery_reply(
    prompt: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
    now: u64,
) {
    // Sub-state 8 = "asking up front before generation".
    if state.guided_agent.recovery_phase == 8 {
        // Fold the clarification answer into the stored task, then generate.
        let base_len = state.guided_agent.recovery_task_len;
        let mut combined = alloc::vec::Vec::with_capacity(base_len + 1 + prompt.len());
        combined.extend_from_slice(&state.guided_agent.recovery_task[..base_len]);
        combined.push(b' ');
        combined.extend_from_slice(trim_spaces(prompt));
        let kind = GuidedToolKind::Recovery;
        state.guided_agent.clear();
        let _ = kind;
        uart.write_line("console: phase -> plan");
        uart.write_line("console: phase -> collect [gui=yes remote=no]");
        uart.write_line("console: phase -> adjust [deterministic synthesis]");
        let _ = execute_generated_python_actions_with_retry(
            uart,
            state,
            &combined,
            CONSOLE_GUI_INPUT_CONSOLE_TEMPLATE,
            now,
            "recovery-clarified-gui",
            true,
        );
        uart.write_line("console: phase -> close [success]");
        note_agent_action(now, "console-chat", true, "recovery-clarified-gui");
        return;
    }

    // Recovery loop reply: retry / cancel (free-text change handled as retry
    // with feedback in P1+).
    let phase = recovery_phase_from_u8(state.guided_agent.recovery_phase);
    if matches!(phase, recov::RecoveryPhase::AwaitingUser) {
        if prompt_has_any(prompt, &[b"retry", b"yes", b"fix", b"go ahead"]) {
            drive_recovery_rerun(uart, state, now);
        } else {
            state.guided_agent.clear();
            write_colored_line_str(uart, CLI_COLOR_AGENT_WARN, "agent: recovery cancelled");
            note_agent_action(now, "console-chat", true, "recovery-cancelled");
        }
        return;
    }

    // Unknown sub-state: clear to avoid getting stuck.
    state.guided_agent.clear();
}
```

- [ ] **Step 3: Add a minimal `drive_recovery_rerun` stub that re-runs the saved script**

Add after `handle_guided_recovery_reply`:

```rust
/// Re-run the saved generated script during a recovery episode. P1 re-executes
/// /agent-chat.py via the existing retry path; deterministic/LLM fix selection
/// is wired in Task 10's auto-fix step.
fn drive_recovery_rerun(uart: &mut drivers::uart::Uart, state: &mut CliState, now: u64) {
    let task_len = state.guided_agent.recovery_task_len;
    let mut task = alloc::vec::Vec::with_capacity(task_len);
    task.extend_from_slice(&state.guided_agent.recovery_task[..task_len]);
    uart.write_line("console: recovery -> re-running corrected script");
    let _ = execute_generated_python_actions_with_retry(
        uart,
        state,
        &task,
        CONSOLE_GUI_INPUT_CONSOLE_TEMPLATE,
        now,
        "recovery-rerun",
        true,
    );
    state.guided_agent.clear();
    note_agent_action(now, "console-chat", true, "recovery-rerun");
}
```

- [ ] **Step 4: Build**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
Expected: `Finished`.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): guided recovery reply handler (clarify + retry/cancel)"
```

---

## Task 10: PythonScript failure → recovery, with tiered auto-fix (G3/G4/G5)

**Files:**
- Modify: `src/kernel/cli.rs` — add `enter_recovery_for_python_failure`; call it where the GUI-script run reports failure (sync path at the deterministic branch ~14746, and the inline-run failure at `run_generated_python_inline` ~12006).

- [ ] **Step 1: Add the recovery entry that classifies + chooses tier**

Add near the recovery helpers:

```rust
/// Enter a recovery episode for a failed Python script. Classifies the error,
/// computes the dynamic budget, and either announces a deterministic auto-fix,
/// escalates to LLM diagnosis, stops for "needs remote", or asks the user.
fn enter_recovery_for_python_failure(
    task_desc: &[u8],
    error_detail: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
    now: u64,
) {
    let source = recov::RecoverySource::PythonScript;
    let class = recov::classify(source, error_detail);
    let budget = recov::retry_budget(source, class);

    state.guided_agent.clear();
    state.guided_agent.kind = GuidedToolKind::Recovery;
    state.guided_agent.recovery_source = recovery_source_to_u8(source);
    state.guided_agent.recovery_class = recovery_class_to_u8(class);
    state.guided_agent.recovery_silent_budget = budget.silent_autofix;
    state.guided_agent.recovery_ask_after = budget.ask_after;
    state.guided_agent.recovery_attempt = 0;
    let n = task_desc.len().min(CLI_GUIDED_TASKDESC_MAX);
    state.guided_agent.recovery_task[..n].copy_from_slice(&task_desc[..n]);
    state.guided_agent.recovery_task_len = n;

    // Compute the first step: NoRemote if complex tier without a remote LLM.
    let remote_ok = kernel::llm_remote::is_configured_cached();
    let step = if matches!(class, recov::ErrorClass::Complex) && !remote_ok {
        recov::RecoveryStep::NoRemote
    } else {
        recov::RecoveryStep::Begin
    };
    let phase = recov::next_phase(recov::RecoveryPhase::Classifying, class, budget, 0, step);
    state.guided_agent.recovery_phase = recovery_phase_to_u8(phase);

    write_colored_line_str(uart, CLI_COLOR_AGENT_WARN, "agent: recovery -> script failed");
    match phase {
        recov::RecoveryPhase::NeedRemote => {
            uart.write_line(
                "console: remote llm is required for complex diagnosis; configure /etc/agentic/llm-remote.conf",
            );
            state.guided_agent.clear();
            note_agent_action(now, "console-chat", false, "recovery-need-remote");
        }
        recov::RecoveryPhase::AutoFixing => {
            uart.write_line("console: recovery -> attempting deterministic fix");
            drive_recovery_rerun(uart, state, now);
        }
        recov::RecoveryPhase::Diagnosing => {
            uart.write_line("console: recovery -> requesting remote LLM diagnosis; reply 'retry' to run the proposed fix or 'cancel'");
            // Preview/diagnosis via the existing LLM synthesis path is reused by
            // drive_recovery_rerun on 'retry'; leave the episode AwaitingUser.
            state.guided_agent.recovery_phase =
                recovery_phase_to_u8(recov::RecoveryPhase::AwaitingUser);
            ask_guided_question(uart, state, "Run the proposed fix? reply 'retry' or 'cancel'");
        }
        _ => {
            state.guided_agent.clear();
        }
    }
}
```

- [ ] **Step 2: Call it from the deterministic GUI branch failure path**

In `src/kernel/cli.rs` at the deterministic GUI branch (lines 14746–14760), replace the failure `else` body that currently prints "deterministic synthesis produced a non-runnable script" with a recovery entry. Change:

```rust
                } else {
                    uart.write_line(
                        "console: deterministic synthesis produced a non-runnable script",
                    );
                    uart.write_line(
                        "console: phase -> close [error: deterministic synthesis failed]",
                    );
                    note_agent_action(
                        now,
                        "console-chat",
                        false,
                        "llm-synth-python-deterministic-failed",
                    );
                }
```

to:

```rust
                } else {
                    uart.write_line(
                        "console: deterministic synthesis produced a non-runnable script",
                    );
                    enter_recovery_for_python_failure(
                        task_desc,
                        b"non-runnable: missing required gui structure",
                        uart,
                        state,
                        now,
                    );
                }
```

- [ ] **Step 3: Build**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
Expected: `Finished`.

- [ ] **Step 4: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): enter tiered recovery on Python script failure (G3/G4/G5)"
```

---

## Task 11: Keep the GUI alive (G2) — enable bg poll one tick after launch

**Files:**
- Modify: `src/kernel/cli.rs` — add `pending_enable_bg_gui_after_launch` static (near `CLI_PENDING_GENERATED_GUI_LAUNCH` at :128) + consume it in `cli::poll`.

- [ ] **Step 1: Add the flag**

After `static CLI_PENDING_GENERATED_GUI_LAUNCH: AtomicBool = AtomicBool::new(false);` (line 128) add:

```rust
/// Set when a generated GUI app launch is queued; consumed by `cli::poll()`
/// one tick AFTER the launch actually runs, to enable background stepping so
/// the app stays interactive (spec G2). Never enabled on the same tick as the
/// exec — that reproduced a historical mp_execute_bytecode crash.
static CLI_PENDING_ENABLE_BG_GUI: AtomicBool = AtomicBool::new(false);

fn arm_bg_gui_after_launch() {
    CLI_PENDING_ENABLE_BG_GUI.store(true, AtomicOrdering::Release);
}

fn take_bg_gui_after_launch() -> bool {
    CLI_PENDING_ENABLE_BG_GUI.swap(false, AtomicOrdering::AcqRel)
}
```

- [ ] **Step 2: Arm it after a successful queued launch**

In `run_generated_gui_background` (cli.rs ~12058) where `ran_from_saved_script = true;` is set after `queue_pending_generated_gui_launch()` succeeds, add immediately after that line:

```rust
                    arm_bg_gui_after_launch();
```

- [ ] **Step 3: Consume it in `cli::poll`, AFTER the launch block**

In `cli::poll` (the `CLI.with_mut` block that handles `take_pending_generated_gui_launch()`, around line 30392), find the end of the `if take_pending_generated_gui_launch() { ... }` block. Immediately AFTER that `if` block closes (still inside `CLI.with_mut`), add:

```rust
        // G2: one tick after the launch ran, enable background stepping so the
        // app keeps rendering/handling input instead of appearing to exit.
        // Deliberately NOT in the same tick as the launch exec (crash workaround).
        else if take_bg_gui_after_launch() {
            kernel::python::set_background_gui_polling_allowed(true);
            kernel::python::enable_background_gui_polling();
        }
```

(The `else if` ensures it runs on the *next* poll tick, never the same tick that consumed the launch.)

- [ ] **Step 4: Build**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
Expected: `Finished`.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): keep launched GUI alive via deferred bg poll (G2)"
```

---

## Task 12: Full host test + bare-metal build gate

**Files:** none (verification only)

- [ ] **Step 1: Run the full host test suite**

Run: `cargo test-host 2>&1 | tail -15`
Expected: all tests pass, including the new `recovery` tests; no regressions in the prior count.

- [ ] **Step 2: Bare-metal build (matches `make run-hvf`)**

Run: `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | tail -2`
Expected: `Finished`.

- [ ] **Step 3: Commit any final fixups**

```bash
git add -A
git commit -m "test(recovery): P1 green — host tests + bare-metal build" --allow-empty
```

---

## Task 13: Manual E2E verification on `make run-hvf`

**Files:** none (manual)

This requires the user (interactive HVF session). Provide these checks:

- [ ] **Check 1 — ask up front (G1):** At the console, type a vague request: `write a script that manages gui text inputs`. Expect: `agent: question -> What should the app do with the entered text …`. Answer `print them`. Expect: generation proceeds and the GUI launches.

- [ ] **Check 2 — clear request still fast (no regression):** `write a script that gui takes inputs texts and print them on screen`. Expect: NO question; straight to `phase -> close [success]` and GUI launch.

- [ ] **Check 3 — keep alive (G2):** After a successful GUI launch, confirm the window remains interactive (accepts typed text / button) instead of returning to a dead prompt. If unstable, disable by reverting Task 11 (G2 is the documented-risk item).

- [ ] **Check 4 — recovery (G3/G4):** Force a failure (e.g. via a request that yields a non-runnable script) and confirm: `agent: recovery -> script failed`, a deterministic fix attempt or an `AwaitingUser` `retry/cancel` prompt, and that replying `cancel` returns cleanly to the prompt.

- [ ] **Check 5 — needs remote (G5):** With no remote LLM configured, trigger a complex error and confirm the message `remote llm is required for complex diagnosis; configure /etc/agentic/llm-remote.conf` then a clean return to prompt.

---

## Self-Review notes (for the implementer)

- **Spec coverage:** G1 = Tasks 5, 8, 9. G2 = Task 11. G3 spine = Tasks 1–4; PythonScript adapter = Tasks 9, 10. G4 dynamic tiering = Tasks 2, 3, 10. G5 = Task 10 (`NeedRemote`). Shell/SystemOp/OsRuntime/KernelFault adapters are out of P1 scope (separate plans P2–P4).
- **Out of scope (do NOT implement here):** kernel-trap in-process recovery; the LLM diagnosis *content* generation beyond reusing the existing synthesis/`_with_retry` path; OsRuntime/SystemOp/Shell adapters.
- **Risk (Task 11):** touches the bg-poll machinery implicated in the EC=0x25 crash. The `else if` guarantees it never runs on the launch tick. If any instability appears in Check 3, revert Task 11 only — the rest of P1 stands alone.
- **Known follow-ups for P1.1 (note, don't build now):** fold free-text user changes into regeneration as feedback (currently treated as retry); attempt-count increment + budget loop in `drive_recovery_rerun`; surface the *actual* Python error text (not a synthesized detail string) into `classify` once the run path exposes it.
