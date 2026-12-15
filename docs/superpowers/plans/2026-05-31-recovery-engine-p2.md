# Recovery Engine P2 — Shell Failure Signal + ShellScript & SystemOp Adapters — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Extend the console-agent recovery engine (P1) to cover generated SHELL/nxsh scripts and guided SYSTEM operations: add a shell-command failure signal, enter recovery when a generated nxsh plan fails, and when a guided system op (firewall/schedule) fails, explain the error and re-enter the guided workflow at the failed field so the user can correct the bad parameter.

**Architecture:** Reuse the P1 source-agnostic spine (`src/kernel/recovery_engine.rs`) and the `GuidedToolKind::Recovery` machinery. Add a lightweight shell failure flag (`CLI_LAST_COMMAND_FAILED`, mirroring the existing `CLI_PENDING_*` atomics) that the bounded set of agent-emittable command handlers set on their EXISTING error branches. The `script run` plan path checks the flag after execution and routes into recovery. For system ops, capture the already-available outcome (firewall runs via `execute_command_impl` → covered by the shell flag; schedule already returns `Result`) and on failure re-drive the guided workflow at the failed field instead of auto-rerunning a privileged op (spec §9: always ask).

**Tech Stack:** Rust `no_std` kernel; `cargo test-host` for host unit tests; `cargo build --target aarch64-unknown-none --features agentic-os` for bare-metal.

**Spec:** `docs/superpowers/specs/2026-05-31-console-agent-recovery-engine-design.md` (P2 of §10). **Builds on P1 (merged at main `198c8eb`).**

---

## Scouting findings that shape this plan (verified before writing)

- **Shell/nxsh is fire-and-forget.** `ConsoleGeneratedTask::Plan` (cli.rs ~14510) = `[write /agent-chat.nxsh, script run <path>]`, matched in `handle_console_chat` (~15754) → `execute_command_impl` per command, return value discarded. `handle_script_command` (~25816) runs lines via `execute_command`, discards count. `execute_command_impl` returns `()` (cli.rs:29360). NO shell failure flag exists (only Python's `PY_LAST_SCRIPT_FAILED`).
- **The synthesizer emits a BOUNDED command set** (`synthesize_console_script_body` ~14279 + `build_console_chat_plan` ~14652): the `agent`/`llm`/`fw`/`fs`/`status`/`script`/`python` families + `CLI_COMMAND_NAMES`. So failure instrumentation targets a small, known surface — NOT all 75 dispatch branches.
- **System ops:** firewall guided-apply (`apply_guided_firewall` ~8844) runs commands via `execute_command_impl` (so the shell flag covers `fw add`'s existing error branches at cli.rs ~27715-27826); schedule (`apply_guided_schedule` ~8878) already checks `add_scheduled_agent_job -> Result` (~8889). time/monitoring/medical are NOP/fire-and-forget — OUT of P2 scope (nothing to detect).
- `note_agent_action(now, who, ok: bool, reason)` already records success/failure to the audit trail.

---

## File Structure

| File | Responsibility | New/Modified |
|---|---|---|
| `src/kernel/cli.rs` | `CLI_LAST_COMMAND_FAILED` atomic + `mark_command_failed`/`take_command_failed`/`clear_command_failed`; set the flag in the existing error branches of the agent-emittable handlers (start with `fw add`); check it in the `Plan` execution arm → enter recovery; SystemOp param-fix re-entry for firewall/schedule. | Modify |
| `src/kernel/recovery_engine.rs` | Extend `classify` markers for shell/system error shapes; (optional) a `recovery_kind_for_source` helper if needed. Pure, host-tested. | Modify |
| `tests/kernel_unit_tests.rs` | Host tests for the new classify markers + any new pure helper. | Modify |

---

## Conventions (read once)

- Build (bare-metal): `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head`
- Host tests: `cargo test-host 2>&1 | grep "test result:"` (expect 711+ passed; new tests add to the count)
- Use the Read tool, not cat/sed (this repo's shell output has been unreliable). RE-CONFIRM line numbers before each edit — they shift.
- Branch: create `recovery-p2` off `main` (`git checkout -b recovery-p2`). Confirm `git rev-parse --abbrev-ref HEAD` before each commit. pre-commit `cargo fmt --check` may fail the commit → `cargo fmt && git add -A` then re-commit.
- Commit after every green step.

---

## Task 1: Shell-command failure flag (infrastructure)

**Files:** Modify `src/kernel/cli.rs` (flag near `CLI_PENDING_ENABLE_BG_GUI` ~line 134; helpers alongside).

- [ ] **Step 1: Add the flag + helpers**

Near the other `CLI_*` atomics (after `CLI_PENDING_RECOVERY_AFTER_LAUNCH`), add:

```rust
/// Set by command handlers (in their existing error branches) when a command
/// the agent ran failed. Lets the generated-shell-script (`script run`) plan
/// path detect failure — shell commands otherwise return `()` with no signal.
/// Mirrors Python's PY_LAST_SCRIPT_FAILED but for the CLI command path.
static CLI_LAST_COMMAND_FAILED: AtomicBool = AtomicBool::new(false);

fn mark_command_failed() {
    CLI_LAST_COMMAND_FAILED.store(true, AtomicOrdering::Release);
}

fn clear_command_failed() {
    CLI_LAST_COMMAND_FAILED.store(false, AtomicOrdering::Release);
}

fn take_command_failed() -> bool {
    CLI_LAST_COMMAND_FAILED.swap(false, AtomicOrdering::AcqRel)
}
```

- [ ] **Step 2: Build** — `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | grep -E "error|Finished" | head` → Finished (helpers may be unused this step; warnings OK, errors not).

- [ ] **Step 3: Commit**
```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): CLI_LAST_COMMAND_FAILED shell failure flag"
```

---

## Task 2: Set the flag in the `fw add` error branches

**Files:** Modify `src/kernel/cli.rs` — the `fw add` handler error branches (~27715–27826).

Rationale: `fw add` is the system op that runs through `execute_command_impl` and has the most specific, user-correctable errors ("bad src address", "bad dst address", "rule table full", "expected protocol", "unexpected token"). Instrument exactly these EXISTING error `write_line` sites.

- [ ] **Step 1: Locate the error sites** with the Read tool. Each looks like `uart.write_line("fw add: bad src address (use a.b.c.d/prefix or *)");` (and similar at the lines from scouting: ~27715 expected protocol, ~27735 bad src, ~27757 bad dst, ~27814 unexpected token, ~27826 rule table full).

- [ ] **Step 2: Add `mark_command_failed();` immediately after EACH of those `fw add:` error `write_line` calls.** Example transform:
```rust
                        uart.write_line("fw add: bad src address (use a.b.c.d/prefix or *)");
                        mark_command_failed();
```
Do this for all 5 `fw add:` error branches. Also the `Err(_) => uart.write_line("fw add: rule table full"),` arm becomes:
```rust
            Err(_) => {
                uart.write_line("fw add: rule table full");
                mark_command_failed();
            }
```

- [ ] **Step 3: Build** → Finished.

- [ ] **Step 4: Commit**
```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): mark_command_failed on fw add error branches"
```

---

## Task 3: Clear the flag before, check it after, in the nxsh Plan path

**Files:** Modify `src/kernel/cli.rs` — the `ConsoleGeneratedTask::Plan(plan)` match arm in `handle_console_chat` (~15754).

- [ ] **Step 1: Read the Plan arm** (the `for command in plan.commands.iter() { ... execute_command_impl(command, uart, state); }` loop ~15774).

- [ ] **Step 2: Clear before, detect after.** Immediately BEFORE the execution loop add `clear_command_failed();`. Immediately AFTER the loop, add:
```rust
            if take_command_failed() {
                let mut exc_buf = [0u8; 48];
                let detail = recovery_detail_from_last_exception(
                    &mut exc_buf,
                    b"generated shell script command failed",
                );
                enter_recovery_for_shell_failure(detail, uart, state, now);
            }
```
(`recovery_detail_from_last_exception` exists from P1.1; shell failures won't set an MP exception type, so it uses the fallback — that's correct.)

- [ ] **Step 3: Add `enter_recovery_for_shell_failure`** near `enter_recovery_for_python_failure` (~9831). It mirrors the Python entry but uses `RecoverySource::ShellScript` and stores no regenerable task (P2 shell recovery = explain + ask, since the nxsh body isn't NL-regenerable here):
```rust
/// Enter a recovery episode for a failed generated shell/nxsh script. Shell
/// scripts have no NL task to regenerate from at this point, so this classifies
/// the failure, reports it, and (for the deterministic tier) leaves the user at
/// an AwaitingUser prompt to retry or cancel.
fn enter_recovery_for_shell_failure(
    error_detail: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
    now: u64,
) {
    let source = recov::RecoverySource::ShellScript;
    let class = recov::classify(source, error_detail);
    state.guided_agent.clear();
    state.guided_agent.kind = GuidedToolKind::Recovery;
    state.guided_agent.recovery_source = recovery_source_to_u8(source);
    state.guided_agent.recovery_class = recovery_class_to_u8(class);
    state.guided_agent.recovery_phase =
        recovery_phase_to_u8(recov::RecoveryPhase::AwaitingUser);
    write_colored_line_str(uart, CLI_COLOR_AGENT_WARN, "agent: recovery -> shell command failed");
    ask_guided_question(uart, state, "Reply 'retry' to re-run, 'cancel' to stop, or describe a change.");
}
```

- [ ] **Step 4: Build** → Finished.

- [ ] **Step 5: Commit**
```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): enter recovery when generated nxsh plan fails"
```

---

## Task 4: SystemOp param-fix — firewall failure re-enters the guided field

**Files:** Modify `src/kernel/cli.rs` — `apply_guided_firewall` (~8844).

Currently `apply_guided_firewall` runs the commands via `execute_command_impl`, then unconditionally prints "applied" + notes success + clears. With Task 2, a failed `fw add` now sets the flag. Make the apply path detect it and, instead of falsely reporting success, re-enter the guided workflow at the failed field so the user corrects the bad parameter (spec §9: never auto-rerun a privileged op).

- [ ] **Step 1: Read `apply_guided_firewall`** (~8844–8876).

- [ ] **Step 2: Clear before the loop, check after.** Before the `for command in commands.iter() { ... execute_command_impl ... }` execution loop add `clear_command_failed();`. Replace the post-loop success tail:
```rust
    write_agent_dashboard(uart, state, "firewall", "applied", "", false);
    note_agent_action(now, "agent-guided-firewall", true, "applied");
    state.guided_agent.clear();
```
with:
```rust
    if take_command_failed() {
        // The privileged op failed (e.g. bad address / table full). Don't claim
        // success — explain and re-enter the guided workflow so the user can fix
        // the offending parameter. We do NOT auto-rerun a privileged op (spec 9).
        note_agent_action(now, "agent-guided-firewall", false, "apply-failed");
        write_colored_line_str(
            uart,
            CLI_COLOR_AGENT_WARN,
            "agent: firewall change failed - re-enter the value to correct it",
        );
        // Re-drive the firewall workflow at the field most likely at fault: clear
        // the destination (last collected addr field) and re-ask, keeping action.
        state.guided_agent.confirm_pending = false;
        state.guided_agent.dest_len = 0;
        state.guided_agent.port_len = 0;
        ask_guided_question(uart, state, firewall_guided_question(&state.guided_agent));
        return;
    }
    write_agent_dashboard(uart, state, "firewall", "applied", "", false);
    note_agent_action(now, "agent-guided-firewall", true, "applied");
    state.guided_agent.clear();
```
(Use the Read tool to confirm `firewall_guided_question(&state.guided_agent)` exists and the field names `dest_len`/`port_len`/`confirm_pending` — they do, from P1 Task 6 + the firewall workflow.)

- [ ] **Step 3: Build** → Finished.

- [ ] **Step 4: Commit**
```bash
git add src/kernel/cli.rs
git commit -m "feat(recovery): firewall apply re-enters guided field on failure (param-fix)"
```

---

## Task 5: classify markers for shell/system error shapes (TDD)

**Files:** Modify `src/kernel/recovery_engine.rs` + `tests/kernel_unit_tests.rs`.

The P1 `DETERMINISTIC_MARKERS` are Python-shaped. Add shell/system deterministic markers so the new sources tier correctly.

- [ ] **Step 1: Write failing test.** Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn test_classify_shell_and_system_errors() {
    use kernel_recovery_engine::{classify, ErrorClass, RecoverySource};
    // Shell/system errors with a known remedy → Deterministic.
    for detail in [
        b"fw add: bad src address".as_slice(),
        b"rule table full".as_slice(),
        b"generated shell script command failed".as_slice(),
        b"unknown command".as_slice(),
    ] {
        assert_eq!(
            classify(RecoverySource::ShellScript, detail),
            ErrorClass::Deterministic,
            "detail={:?}",
            core::str::from_utf8(detail).unwrap()
        );
    }
    // SystemOp with a known parameter remedy → Deterministic.
    assert_eq!(
        classify(RecoverySource::SystemOp, b"bad dst address"),
        ErrorClass::Deterministic
    );
}
```

- [ ] **Step 2: Run → FAIL** (`unknown command`, `fw add`, `rule table full`, `bad src/dst address` not yet markers): `cargo test-host test_classify_shell 2>&1 | tail -10`.

- [ ] **Step 3: Extend `DETERMINISTIC_MARKERS`** in `recovery_engine.rs` — add these entries to the existing array:
```rust
    b"fw add:",
    b"bad src address",
    b"bad dst address",
    b"rule table full",
    b"unknown command",
    b"shell script command failed",
    b"expected protocol",
```

- [ ] **Step 4: Run → PASS.** `cargo test-host test_classify 2>&1 | tail -6` (the existing Python classify tests + the new shell/system test all pass).

- [ ] **Step 5: Commit**
```bash
git add src/kernel/recovery_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(recovery): classify shell/system error markers + host tests"
```

---

## Task 6: Verification gate (controller-run)

- [ ] **Step 1: Full host tests** — `cargo test-host 2>&1 | grep "test result:"` → all passed (711 + the new classify test).
- [ ] **Step 2: Bare-metal build** — `cargo build --target aarch64-unknown-none --features agentic-os 2>&1 | tail -2` → Finished.

---

## Task 7: Manual E2E (user, on `make run-hvf`)

- [ ] **Check 1 — generated shell failure:** ask the agent for a shell-script task that emits a command that fails (e.g. references a bad firewall address); confirm `agent: recovery -> shell command failed` + a retry/cancel/describe prompt instead of silent success.
- [ ] **Check 2 — firewall param-fix:** drive `agent` → firewall with a bad address; confirm on failure it says `firewall change failed - re-enter the value` and re-asks the firewall question rather than printing "applied".
- [ ] **Check 3 — no regression:** a VALID firewall change still prints "applied" and clears.

---

## Self-Review notes (for the implementer)

- **Scope:** P2 covers ShellScript (via the new flag) + SystemOp firewall (param-fix) + schedule (already has Result; if time permits, mirror the firewall param-fix in `apply_guided_schedule`'s `Err` arm — but it already notes failure, so this is optional). time/monitoring/medical are out (nothing to detect — they're NOP/fire-and-forget).
- **Do NOT** try to instrument all 75 `execute_command_impl` branches — only the bounded agent-emittable error sites (Task 2 does `fw add`; extend to other emittable handlers' EXISTING error branches only if a concrete failure path exists).
- **Privileged ops are never auto-rerun** (spec §9) — firewall failure re-enters the guided field for user correction; it does not silently re-apply.
- **Known P2.1 follow-ups (note, don't build):** instrument more agent-emittable command families (fs/llm/agent) error branches; schedule param-fix re-entry; real shell stderr capture (vs the bounded marker set).
