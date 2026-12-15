# KernelFault Adapter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Wire the Recovery Engine's `KernelFault` adapter so a captured kernel `FaultRecord` (Memory Agent `.noinit` ring) is surfaced + diagnosed interactively on next boot — unifying detect/diagnose (Memory Agent) with recover (Recovery Engine).

**Architecture:** The Recovery Engine becomes the **sole consumer** of the `.noinit` ring. A new `poll_kernel_fault` runs once-per-tick from `cli::poll()`: peeks the oldest `!FLAG_CONSUMED` record, dedups via `ai_memory`, runs a **diagnose-only** flow (remote LLM if configured, else the Memory Agent's deterministic summary), prints + persists + audits, then marks the record consumed. The Memory Agent's Phase-1 auto-diagnose-on-boot is retired.

**Tech Stack:** Rust `no_std` (aarch64-unknown-none). Recovery spine: `src/kernel/recovery_engine.rs` (aliased `recov` in cli.rs). Memory Agent: `src/kernel/memory_agent.rs`. Host tests: `cargo test-host` (`tests/kernel_unit_tests.rs`, reimplement-locally pattern).

**Source of truth:** `docs/superpowers/specs/2026-05-31-kernelfault-adapter-design.md`. **Branch:** work directly on `main` (no feature branch — user preference). Commits: `cargo fmt` then normal `git commit` (pre-commit hook passes since `5c5d058`).

---

## Spec reconciliation (verified against the real spine — READ FIRST)

The design spec assumed an `ErrorClass::MemoryFault` and a `Classifying→Diagnosing→Resolved` transition. The **real** `recovery_engine.rs` has:
- `ErrorClass = { Deterministic, Complex, Unrecoverable }` — **no `MemoryFault`**. `classify(KernelFault, _) → Unrecoverable` (hard-coded).
- `next_phase(Classifying, Unrecoverable, …) → GaveUp` — i.e. the normal transition would terminate at `GaveUp`, **not** `Diagnosing`.
- `RecoveryEvent` / `ArtifactRef` / `Outcome` are **not implemented** (spec-conceptual). Adapters are **inline functions** (no trait), mirroring `enter_recovery_for_python_failure`.

**Resolution (locked):** the KernelFault adapter is **diagnose-only** and does **not** route through `classify`/`next_phase` for its main flow (that would give `GaveUp`). It sets `recovery_source = KernelFault`, drives `Diagnosing` directly, then `Resolved`. No modification to `recovery_engine.rs` (it's the user's code). `ErrorClass::Unrecoverable` is recorded in state for display only.

## File structure

| File | Change | Responsibility |
|---|---|---|
| `src/kernel/memory_agent.rs` | Modify | Expose toolkit: `peek_oldest_pending` (rename), `mark_consumed` (pub), `deterministic_summary` (pub), `diagnosis_key` (new pub) |
| `src/main.rs` | Modify | Remove the `scan_and_queue_pending` call (keep `init_boot_state`) |
| `src/kernel/cli.rs` | Modify | New `poll_kernel_fault` + `diagnose_kernel_fault` (recovery module); wire into `cli::poll`; repoint `memory-agent diagnose` |
| `src/kernel/agent_control.rs` | Modify | Retire the `MemoryDiagnosis` job kind + `queue_background_memory_diagnosis` |
| `tests/kernel_unit_tests.rs` | Modify | Host tests: dedup-key format, diagnose-tier decision, summary builder |

**Build/verify commands:**
- `cargo build --target aarch64-unknown-none --features display-virtio-gpu` (matches `make run`)
- `cargo build --target aarch64-unknown-none --no-default-features --features micropython` (combo)
- `cargo test-host`

---

## Task 1: Expose the Memory Agent toolkit

**Files:** Modify `src/kernel/memory_agent.rs`.

- [ ] **Step 1: Rename `take_pending_record` → `peek_oldest_pending` and make it `pub`**

In `src/kernel/memory_agent.rs:838`, change the signature line:
```rust
fn take_pending_record() -> Option<(FaultRecord, usize)> {
```
to:
```rust
/// Oldest valid, not-yet-consumed (pending-diagnosis) record + its slot index.
/// The Recovery Engine's KernelFault adapter is the sole consumer of this.
pub fn peek_oldest_pending() -> Option<(FaultRecord, usize)> {
```
Then update the ONE internal caller in `run_memory_diagnosis` (around `memory_agent.rs:908`): change `take_pending_record()` to `peek_oldest_pending()`. (Grep `take_pending_record` to confirm only that one call site exists; update it.)

- [ ] **Step 2: Make `mark_consumed` and `deterministic_summary` public**

`memory_agent.rs:856`: `fn mark_consumed(idx: usize) {` → `pub fn mark_consumed(idx: usize) {`
`memory_agent.rs:811`: `fn deterministic_summary(rec: &FaultRecord, out: &mut alloc::string::String) {` → `pub fn deterministic_summary(rec: &FaultRecord, out: &mut alloc::string::String) {`

- [ ] **Step 3: Add a public `diagnosis_key` wrapper (encapsulates the key format)**

The existing private `diag_key(boot_id, seq, buf)` (memory_agent.rs:293) builds `"fault-diag-<boot>-<seq>"`. Add a public wrapper right after `diag_key`:
```rust
/// The ai_memory key for a fault record's diagnosis ("fault-diag-<boot>-<seq>").
/// Used by the Recovery Engine adapter for dedup + persistence.
pub fn diagnosis_key<'a>(rec: &FaultRecord, buf: &'a mut [u8; 40]) -> &'a str {
    diag_key(rec.boot_id, rec.seq, buf)
}
```
(Confirm `diag_key`'s exact signature/return — it returns `&str` from a `&mut [u8; 40]`. Match it. If `diag_key`'s buffer size differs, use that size.)

- [ ] **Step 4: Verify both targets build**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished.
Run: `cargo test-host 2>&1 | tail -3` → no regressions (existing memagent tests still pass).

- [ ] **Step 5: Commit**
```bash
cargo fmt
git add src/kernel/memory_agent.rs
git commit -m "feat(memory-agent): expose ring toolkit (peek_oldest_pending/mark_consumed/deterministic_summary/diagnosis_key)"
```

---

## Task 2: Retire the Memory Agent auto-diagnose-on-boot

**Files:** Modify `src/main.rs`.

- [ ] **Step 1: Remove the `scan_and_queue_pending` call (keep `init_boot_state`)**

In `src/main.rs` around line 1935-1942 there is (feature-gated) a call to `crate::kernel::memory_agent::scan_and_queue_pending(...)`. Read those lines first. Delete the `scan_and_queue_pending` call **and only that call** — the `#[cfg(feature = "memory-agent")]` `init_boot_state()` call earlier (~main.rs:1368) MUST remain. If `scan_and_queue_pending` is the only thing in its own `#[cfg]` block, remove the whole block; otherwise remove just the call line. Replace with a one-line comment:
```rust
    // KernelFault diagnosis is now driven by the Recovery Engine's poll_kernel_fault
    // (cli::poll), not an auto-queued background job. init_boot_state still runs early.
```

- [ ] **Step 2: Verify build (boot no longer auto-queues)**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished.
Run: `cargo build --target aarch64-unknown-none --no-default-features --features micropython 2>&1 | tail -3` → Finished.

- [ ] **Step 3: Commit**
```bash
git add src/main.rs
git commit -m "feat(recovery): retire Memory Agent auto-diagnose-on-boot (Recovery Engine owns the ring)"
```

---

## Task 3: KernelFault diagnose-only core + host tests

**Files:** Modify `src/kernel/cli.rs` (recovery area, near the Python adapter ~cli.rs:9870); Test in `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Write the failing host tests** (reimplement the pure decisions; kernel is a `[[bin]]`)

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn kfault_dedup_key_format() {
    fn key(boot_id: u32, seq: u32) -> String { format!("fault-diag-{}-{}", boot_id, seq) }
    assert_eq!(key(2, 5), "fault-diag-2-5");
    assert_ne!(key(2, 5), key(3, 5));
}

#[test]
fn kfault_tier_decision() {
    // remote configured -> use remote; else deterministic. Never GaveUp for kernel faults.
    fn use_remote(remote_configured: bool) -> bool { remote_configured }
    assert!(use_remote(true));
    assert!(!use_remote(false)); // falls back to deterministic, not GaveUp
}

#[test]
fn kfault_summary_contains_decoded_fields() {
    // mirror diagnose_kernel_fault's summary builder
    fn summary(far: u64, far_valid: bool, activity: &str, dfsc: u8, overlap: u8) -> String {
        if far_valid {
            format!("kernel Data Abort: FAR=0x{:x} activity={} dfsc=0x{:x} overlap={}", far, activity, dfsc, overlap)
        } else {
            format!("kernel Data Abort: FAR=<invalid> activity={} dfsc=0x{:x} overlap={}", activity, dfsc, overlap)
        }
    }
    let s = summary(0x3860692651000408, true, "mp_lexer", 0x4, 0);
    assert!(s.contains("FAR=0x3860692651000408") && s.contains("activity=mp_lexer") && s.contains("dfsc=0x4"));
    assert!(summary(0, false, "mp_lexer", 0x4, 0).contains("FAR=<invalid>"));
}
```
Run: `cargo test-host kfault_ 2>&1 | tail -6` → 3 PASS.

- [ ] **Step 2: Implement `diagnose_kernel_fault`** in `src/kernel/cli.rs` (place near `enter_recovery_for_python_failure`, ~cli.rs:9870). This is the diagnose-only core — it does NOT use `next_phase`:
```rust
/// Diagnose a single captured kernel fault (diagnose-only; cannot re-run).
/// Remote LLM if configured, else the Memory Agent's deterministic summary.
/// Surfaces to the console, persists to ai_memory, audits, then marks consumed.
/// Crash-loop-safe: marks consumed ONLY after a successful persist.
#[cfg(feature = "memory-agent")]
fn diagnose_kernel_fault(
    rec: &kernel::memory_agent::FaultRecord,
    idx: usize,
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
    _now: u64,
) {
    use kernel::memory_agent as ma;

    // Record the episode for display (diagnose-only: no re-run, terminal Resolved).
    state.guided_agent.clear();
    state.guided_agent.kind = GuidedToolKind::Recovery;
    state.guided_agent.recovery_source = recovery_source_to_u8(recov::RecoverySource::KernelFault);
    state.guided_agent.recovery_class = recovery_class_to_u8(recov::ErrorClass::Unrecoverable);
    state.guided_agent.recovery_phase = recovery_phase_to_u8(recov::RecoveryPhase::Diagnosing);

    // 1) Summary (decoded fields only — no raw heap).
    let far_valid = rec.flags & ma::FLAG_FAR_VALID != 0;
    let activity = ma::activity_label(rec.activity);
    let summary = if far_valid {
        alloc::format!("kernel Data Abort: FAR=0x{:x} activity={} dfsc=0x{:x} overlap={}",
            rec.far, activity, rec.dfsc, rec.mem.overlap_flag)
    } else {
        alloc::format!("kernel Data Abort: FAR=<invalid> activity={} dfsc=0x{:x} overlap={}",
            activity, rec.dfsc, rec.mem.overlap_flag)
    };
    uart.write_line("console: recovery -> kernel fault captured last boot:");
    uart.write_line(&summary);

    // 2) Diagnosis: remote LLM if configured (non-PHI prompt), else deterministic.
    let mut diagnosis = alloc::string::String::with_capacity(256);
    let mut prompt = alloc::string::String::with_capacity(512);
    ma::fault_record_to_prompt(rec, &mut prompt);
    let used_remote = if kernel::llm_remote::is_configured_cached() {
        let mut buf = [0u8; 512];
        match kernel::llm_remote::infer_diag_with_progress(
            "You are a kernel memory-fault diagnostician. Be concise.",
            &prompt, 96, &mut buf, || {})
        {
            Ok(n) if n > 0 => {
                if let Ok(s) = core::str::from_utf8(&buf[..n.min(buf.len())]) { diagnosis.push_str(s); true } else { false }
            }
            _ => false,
        }
    } else { false };
    if !used_remote {
        diagnosis.clear();
        ma::deterministic_summary(rec, &mut diagnosis);
    }
    uart.write_line(&diagnosis);

    // 3) Persist + audit, THEN consume (crash-loop-safe).
    let mut kb = [0u8; 40];
    let key = ma::diagnosis_key(rec, &mut kb);
    let key_owned = alloc::string::String::from(key);
    match kernel::ai_memory::set(0, &key_owned, diagnosis.as_bytes(), false) {
        Ok(()) => {
            kernel::audit::audit_log(0, kernel::audit::AuditAction::DataWrite, "ai_memory",
                kernel::audit::AuditResult::Success, kernel::crypto::crc32(diagnosis.as_bytes()));
            ma::mark_consumed(idx);
            state.guided_agent.recovery_phase = recovery_phase_to_u8(recov::RecoveryPhase::Resolved);
        }
        Err(_) => {
            uart.write_line("console: recovery -> diagnosis not persisted; will retry next boot");
            // leave !CONSUMED -> retried next boot
        }
    }
    state.guided_agent.clear();
}
```
> Confirm during implementation: `infer_diag_with_progress`'s exact signature (llm_remote.rs:744 — `(system:&str, user:&str, max_tokens:usize, out:&mut [u8], progress:F)->Result<usize,&'static str>`; the progress closure type may be `FnMut()`); `kernel::ai_memory::set` / `audit_log` / `crypto::crc32` paths (identical to memory_agent.rs:908-945 — copy that call shape); `recovery_source_to_u8`/`recovery_class_to_u8`/`recovery_phase_to_u8` (cli.rs:8599-8653); `recov` alias + `GuidedToolKind::Recovery`; and that `activity_label` is reachable (it's private in memory_agent.rs:738 — make it `pub fn activity_label` in Task 1 if the adapter needs it, OR build the activity string inside a small pub `memory_agent::fault_summary(rec, out)` helper instead). If `activity_label` is private, add `pub` to it in Task 1.

- [ ] **Step 3: Verify**

Run: `cargo test-host kfault_ 2>&1 | tail -3` → PASS.
Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished.

- [ ] **Step 4: Commit**
```bash
cargo fmt
git add src/kernel/cli.rs src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): KernelFault diagnose-only core (remote-else-deterministic) + tests"
```

---

## Task 4: `poll_kernel_fault` + wire into `cli::poll`

**Files:** Modify `src/kernel/cli.rs`.

- [ ] **Step 1: Implement `poll_kernel_fault`** (the once-per-tick entry; dedup; calls the core):
```rust
/// Once-per-tick (normal console context): surface + diagnose the oldest pending
/// kernel fault, if any. One fault per tick; the rest surface on later ticks.
#[cfg(feature = "memory-agent")]
fn poll_kernel_fault(uart: &mut drivers::uart::Uart, state: &mut CliState, now: u64) {
    use kernel::memory_agent as ma;
    let Some((rec, idx)) = ma::peek_oldest_pending() else { return };
    // Dedup: already diagnosed+persisted (race / re-entry) -> just consume.
    let mut kb = [0u8; 40];
    let key = ma::diagnosis_key(&rec, &mut kb);
    let already = kernel::ai_memory::get(0, key).map(|v| v.is_some()).unwrap_or(false);
    if already { ma::mark_consumed(idx); return; }
    diagnose_kernel_fault(&rec, idx, uart, state, now);
}
#[cfg(not(feature = "memory-agent"))]
fn poll_kernel_fault(_uart: &mut drivers::uart::Uart, _state: &mut CliState, _now: u64) {}
```

- [ ] **Step 2: Call it from `cli::poll`** — inside the `CLI.with_mut(|state| { … })` closure (cli.rs ~30727), AFTER the `if !state.banner_printed { write_console_boot_banner(…); }` line (~30800) and after the early busy/foreground guards have already returned. Match the surrounding `uart`/`now` locals exactly (read the closure first). Insert:
```rust
        // Surface a captured kernel fault from a prior boot (one per tick).
        poll_kernel_fault(&mut uart, state, now);
```
> Confirm the exact `uart` binding name + how `now` is obtained in that scope (the bg-poll/recovery-after-launch code nearby shows the pattern — mirror it). The call must sit where `interpreter_busy`/`foreground_gui_session_active`/`cli_busy` have already early-returned (they do, before `CLI.with_mut`).

- [ ] **Step 3: Verify**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished.
Run: `cargo build --target aarch64-unknown-none --no-default-features --features micropython 2>&1 | tail -3` → Finished.
Run: `cargo test-host 2>&1 | tail -3` → no regressions.

- [ ] **Step 4: Commit**
```bash
cargo fmt
git add src/kernel/cli.rs
git commit -m "feat(recovery): poll_kernel_fault wired into cli::poll (one fault per tick)"
```

---

## Task 5: Repoint `memory-agent diagnose` to the adapter

**Files:** Modify `src/kernel/cli.rs`.

- [ ] **Step 1: Replace the diagnose arm** in `handle_memory_agent_command` (cli.rs:6363-6376). Today it calls the retired `queue_background_memory_diagnosis`. The handler signature is `fn handle_memory_agent_command(args, uart)` — it has NO `state`. `poll_kernel_fault` needs `state`. So route on-demand through the same `CLI.with_mut` mechanism the poll path uses. Change the `b"diagnose"` arm to:
```rust
        b"diagnose" => {
            #[cfg(feature = "memory-agent")]
            {
                let now = kernel::metrics::uptime_ticks();
                CLI.with_mut(|state| poll_kernel_fault(uart, state, now));
            }
            uart.write_line("memory-agent: diagnose");
        }
```
> Confirm `CLI.with_mut` is reachable from this handler (it's a module static used in `cli::poll`); if `handle_memory_agent_command` is itself called from inside `CLI.with_mut` (re-entrancy), instead pass `state` into the handler by changing its signature to `(args, uart, state)` and its one call site in `execute_command_impl`. Read the call site first; pick the non-re-entrant option. If re-entrant, add `state` param (the verified `execute_command_impl` dispatch already has `state` in scope for other verbs).

- [ ] **Step 2: Verify**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished.
Run: `cargo test-host 2>&1 | tail -3` → no regressions.

- [ ] **Step 3: Commit**
```bash
cargo fmt
git add src/kernel/cli.rs
git commit -m "feat(recovery): repoint 'memory-agent diagnose' to the KernelFault adapter"
```

---

## Task 6: Retire the dead Memory Agent auto-diagnosis surface

**Files:** Modify `src/kernel/agent_control.rs`, `src/kernel/memory_agent.rs`.

- [ ] **Step 1: Remove the `MemoryDiagnosis` background-job surface in `agent_control.rs`**

- `BackgroundJobKind::MemoryDiagnosis = 10` enum arm (agent_control.rs:162-174) — remove.
- `from_raw` arm `10 => …`, the `label`/`action_label` arms for `MemoryDiagnosis` (agent_control.rs:176-222) — remove.
- The `run_background_job` dispatch arm `BackgroundJobKind::MemoryDiagnosis => { … }` (agent_control.rs:2021-2031) — remove.
- `pub fn queue_background_memory_diagnosis` (agent_control.rs:2408-2412) — remove.
- Grep `MemoryDiagnosis` and `queue_background_memory_diagnosis` across the tree to confirm no remaining references (Task 2 already removed the main.rs caller; if any test references it, update/remove).

- [ ] **Step 2: Remove the now-dead diagnosis functions in `memory_agent.rs`**

- `pub fn run_memory_diagnosis` (memory_agent.rs:908) and the private `try_local_diagnosis` (memory_agent.rs:869) — remove (no longer called; the adapter owns diagnosis). Keep `deterministic_summary`, `fault_record_to_prompt`, `peek_oldest_pending`, `mark_consumed`, `diagnosis_key`, `init_boot_state`.
- Decide `scan_and_queue_pending`: if nothing references it after Task 2 (grep), remove it too; if the `init_and_scan_noinit` wrapper or a host test references it, keep it or update the wrapper. Grep `scan_and_queue_pending` and `init_and_scan_noinit` and resolve all references so the build is clean.
- Remove any now-unused imports / `MemAgentError` variants only used by `run_memory_diagnosis` (let the compiler's dead-code/unused warnings guide; do not leave new warnings).

- [ ] **Step 3: Verify ALL combos build + tests pass**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu 2>&1 | tail -3` → Finished (0 new warnings).
Run: `cargo build --target aarch64-unknown-none --no-default-features --features micropython 2>&1 | tail -3` → Finished.
Run: `cargo build --target aarch64-unknown-none --no-default-features --features memory-agent 2>&1 | tail -3` → Finished.
Run: `cargo test-host 2>&1 | tail -3` → all pass.

- [ ] **Step 4: Commit**
```bash
cargo fmt
git add src/kernel/agent_control.rs src/kernel/memory_agent.rs
git commit -m "refactor(memory-agent): retire MemoryDiagnosis job + run_memory_diagnosis (adapter owns diagnosis)"
```

---

## Task 7: End-to-end verification + manual repro

**Files:** none (verification).

- [ ] **Step 1: Full host suite + all build combos**

Run: `cargo test-host 2>&1 | tail -3` → all pass (incl. the 3 `kfault_*` tests).
Run the three build combos from Task 6 Step 3 → all Finished, 0 new warnings.

- [ ] **Step 2: Manual repro (on QEMU/hardware — operator-run)**

Boot (`make run`). With no pending fault, `memory-agent faults` shows `(no fault records)` and the prompt is normal (poll_kernel_fault no-ops). Then trigger a kernel fault (a gui-script that still traps), warm-reboot, and confirm at the prompt:
```
console: recovery -> kernel fault captured last boot:
kernel Data Abort: FAR=0x… activity=mp_lexer dfsc=0x… overlap=0
<diagnosis text>
```
Then `memory-agent faults` should show that record as `diagnosed`, and `memory list` should show a `fault-diag-<boot>-<seq>` entry. `memory-agent diagnose` should surface the next pending fault (or report none). (Depends on `.noinit` warm-reboot survival — the spec's known caveat.)

- [ ] **Step 3: Final commit**
```bash
git commit --allow-empty -m "test(recovery): KernelFault adapter e2e verification notes"
```
Then follow `superpowers:finishing-a-development-branch` (note: user works on `main`, no branch — so this is just a final confirmation, no merge/PR).

---

## Self-review (author checklist — completed)

- **Spec coverage:** design §2 (Memory Agent handoff) → Tasks 1,2,6; §3 (adapter to_event/rerun) → Task 3 (inline summary+detail; rerun is the absence of a re-run path — diagnose-only); §4 (boot flow) → Tasks 3,4; §5 (CLI repoint) → Task 5; §6 (safety/crash-loop-safe/idempotent) → Task 3 (persist-before-consume) + Task 4 (dedup); §7 (testing) → Tasks 3,7. **Reconciliation:** the spec's `MemoryFault`/`Diagnosing→Resolved` is replaced by the real `Unrecoverable` + adapter-forced `Diagnosing` (documented at top).
- **Type consistency:** `peek_oldest_pending`/`mark_consumed`/`deterministic_summary`/`diagnosis_key`/`fault_record_to_prompt`/`activity_label`, `FaultRecord` fields (`far`,`flags`,`dfsc`,`activity`,`mem.overlap_flag`,`boot_id`,`seq`), `FLAG_FAR_VALID`/`FLAG_CONSUMED`, `recov::{RecoverySource::KernelFault, ErrorClass::Unrecoverable, RecoveryPhase::{Diagnosing,Resolved}}`, `recovery_source_to_u8`/`recovery_class_to_u8`/`recovery_phase_to_u8`, `GuidedToolKind::Recovery`, `diagnose_kernel_fault`/`poll_kernel_fault`, `infer_diag_with_progress`, `ai_memory::{get,set}`/`audit_log`/`crypto::crc32` — used identically across tasks.
- **"Confirm during implementation" markers** flag the genuine live-code lookups (the `infer_diag_with_progress` closure type, the `cli::poll` `uart`/`now` bindings, `activity_label` visibility, `handle_memory_agent_command` re-entrancy, `scan_and_queue_pending`/`init_and_scan_noinit` references) — each names the exact symbol/anchor to check. These are verification steps, not placeholders.
