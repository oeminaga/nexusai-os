# Agent-Led Interactive Configuration GUI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let the agent design, build, and interactively drive a configuration GUI on request — applying live firewall changes through a validated, capability-gated, confirm-guarded, audited path — via either pure-Rust `agent_ui` panels (Mode R) or a synthesized `_gui` Python app (Mode P).

**Architecture:** A new `fw_config` Rust module is the single guarded apply layer (validate → arm-gate → confirm-on-destructive → `firewall::*_live` → audit). Mode R (cli.rs) and Mode P (the new `_firewall` MicroPython module via python.rs FFI) both call it. `agent_ui` gains `confirm`/`select`/`form` so the agent can render and drive a config form in pure Rust. A session loop in cli.rs (PLAN → BUILD → INTERACT → REFINE) picks the mode and stays in the loop; `gui <free-form>` and chat both enter it.

**Tech Stack:** Rust (`no_std` kernel, `aarch64-unknown-none`), MicroPython 1.22 C module ABI (`micropython_port/nexusai_mp.c`), host test target `aarch64-apple-darwin` (`cargo test-host`).

**Spec:** `docs/superpowers/specs/2026-06-04-agent-led-config-gui-design.md`

---

## Conventions used throughout

- **Build (kernel):** `cargo check` — default target is `aarch64-unknown-none`. Success = prints `Finished`.
- **Host tests:** `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`). Test file: `tests/kernel_unit_tests.rs`.
- **Test pattern (established repo convention):** the host test crate **cannot** import the `[[bin]]` kernel modules, so pure logic is **reimplemented locally in the test file** and asserted against the spec (see existing `apply_firewall` at `tests/kernel_unit_tests.rs:1812`). Keep the local copy byte-faithful to the real function. Integration code that touches the framebuffer / MicroPython is verified by `cargo check` + the **manual boot checklist** (Task 12), not host tests.
- **Audit:** firewall `*_live` setters already emit `logging::log_security(...)` for the *operation*. The guarded layer adds **one** `logging::log_security` entry recording GUI/agent **provenance** (action `"gui-config-apply"`). This is the in-repo audit mechanism for firewall (the spec said "AUDIT_LOG"; `logging::log_security` is the firewall module's actual audit sink — we follow the code).
- **No feature branch:** per project convention, commit directly to `main`. Re-check `git rev-parse --abbrev-ref HEAD` is `main` before each commit (the working tree has parallel activity). `cargo fmt` before committing Rust changes.
- **MicroPython:** wrappers are lowercase `static` (the `STATIC` macro was removed in 1.22+). New `MP_QSTR_*` symbols are auto-extracted from the C source by the MicroPython build; no `gen_headers.py` run is needed for a C module.

---

## File Structure

| File | Create/Modify | Responsibility |
|------|---------------|----------------|
| `src/kernel/fw_config.rs` | **Create** | The one guarded firewall-apply layer: validate args, classify destructive ops, the arm-gate, confirm-on-destructive, call `firewall::*_live`, provenance audit. Pure helpers split out for host tests. |
| `src/kernel/mod.rs` | Modify | Add `pub mod fw_config;` (`agent_ui` already declared per current tree). |
| `src/kernel/agent_ui.rs` | Modify | Add `confirm`, `select`, `form` + `FieldSpec` + rendering-free state helpers (`select_step`, `form_commit`). |
| `src/kernel/python.rs` | Modify | Add `nexusai_fw_*` FFI entry points (Mode P) delegating to `fw_config`. |
| `micropython_port/nexusai_mp.c` | Modify | `_firewall` module: extern decls, `static` wrappers, `MP_DEFINE_CONST_FUN_OBJ_*`, globals table, `MP_REGISTER_MODULE`. |
| `src/kernel/cli.rs` | Modify | Mode R firewall form handler; PLAN/mode-selection; session loop (REFINE); `gui <free-form>` route; chat entry; synthesis-prompt `_firewall` block; `gui_generated_script_is_compatible` `_firewall` allow. |
| `tests/kernel_unit_tests.rs` | Modify | Host tests for the pure helpers (validation, destructive classifier, enum maps, select/form state machine, mode selection). |

---

# Phase 1 — Foundation (pure, fully host-tested; no integration)

## Task 1: `fw_config` pure helpers — enum parsing, destructive classifier, arm gate

**Files:**
- Create: `src/kernel/fw_config.rs`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing tests** (append to `tests/kernel_unit_tests.rs`)

```rust
// ── fw_config pure helpers (mirror of src/kernel/fw_config.rs) ──────────────
// Local faithful copies; keep in sync with the kernel module (repo test convention).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum FwOp { SetEnabled(bool), SetDefaultDrop, SetDefaultAllow, Flush, AddRule, RemoveRule, EnableRule }

fn fw_op_is_destructive(op: FwOp) -> bool {
    matches!(op, FwOp::SetEnabled(false) | FwOp::SetDefaultDrop | FwOp::Flush)
}

// action: "allow"|"drop"|"reject" -> 0|1|2 ; None on unknown
fn fw_parse_action(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "allow" | "accept" | "0" => Some(0),
        "drop" | "deny" | "1" => Some(1),
        "reject" | "2" => Some(2),
        _ => None,
    }
}

// protocol: "any"|"tcp"|"udp"|"icmp" -> 0|6|17|1 ; None on unknown
fn fw_parse_protocol(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "any" | "*" | "0" => Some(0),
        "tcp" | "6" => Some(6),
        "udp" | "17" => Some(17),
        "icmp" | "1" => Some(1),
        _ => None,
    }
}

#[test]
fn fw_destructive_classifier_matches_spec() {
    assert!(fw_op_is_destructive(FwOp::SetEnabled(false)));
    assert!(fw_op_is_destructive(FwOp::SetDefaultDrop));
    assert!(fw_op_is_destructive(FwOp::Flush));
    // Non-destructive: enabling, default-allow, adding/removing/toggling a rule.
    assert!(!fw_op_is_destructive(FwOp::SetEnabled(true)));
    assert!(!fw_op_is_destructive(FwOp::SetDefaultAllow));
    assert!(!fw_op_is_destructive(FwOp::AddRule));
    assert!(!fw_op_is_destructive(FwOp::RemoveRule));
    assert!(!fw_op_is_destructive(FwOp::EnableRule));
}

#[test]
fn fw_action_parse_table() {
    assert_eq!(fw_parse_action("allow"), Some(0));
    assert_eq!(fw_parse_action("Drop"), Some(1));
    assert_eq!(fw_parse_action(" reject "), Some(2));
    assert_eq!(fw_parse_action("garbage"), None);
}

#[test]
fn fw_protocol_parse_table() {
    assert_eq!(fw_parse_protocol("any"), Some(0));
    assert_eq!(fw_parse_protocol("TCP"), Some(6));
    assert_eq!(fw_parse_protocol("udp"), Some(17));
    assert_eq!(fw_parse_protocol("icmp"), Some(1));
    assert_eq!(fw_parse_protocol("sctp"), None);
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test-host fw_destructive_classifier_matches_spec fw_action_parse_table fw_protocol_parse_table`
Expected: compile error or FAIL (functions defined locally so they should actually PASS once the block compiles — if so, that confirms the *spec* encoding; the real-module wiring is Step 3). If the test block has a typo it FAILs to compile; fix until the three tests pass and encode the intended behavior.

- [ ] **Step 3: Create `src/kernel/fw_config.rs` with the real implementation**

```rust
//! Guarded firewall configuration apply layer (2026-06-04).
//!
//! The SINGLE path through which any agent-driven UI (Mode R = pure-Rust
//! `agent_ui` panels in cli.rs; Mode P = the `_firewall` MicroPython module via
//! python.rs FFI) mutates the firewall.  Every mutation passes four gates:
//!   1. validate args            (this module + `firewall::parse_*`)
//!   2. arm gate                 (cli.rs arms only after the autonomy check)
//!   3. confirm-on-destructive   (`agent_ui::confirm`, pure Rust, unspoofable)
//!   4. provenance audit         (`logging::log_security`, action "gui-config-apply")
//! It then calls the existing `firewall::*_live` setter (which persists + logs
//! the operation itself).

use crate::arch::aarch64;
use crate::kernel::agent_ui;
use crate::kernel::firewall::{self, Action, DefaultPolicy, Protocol, Rule};
use crate::kernel::logging::{self, LogOutcome};
use core::sync::atomic::{AtomicBool, Ordering};

/// Errors surfaced to callers (mapped to console text in Mode R, to a Python
/// exception in Mode P).
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FwConfigError {
    /// The FFI/UI path is not armed (cli.rs did not pass the autonomy gate).
    NotArmed,
    /// A destructive op's confirm modal was declined (or no display / timeout).
    ConfirmDenied,
    /// An argument failed validation.
    BadArg,
    /// The underlying firewall returned an error.
    Firewall(firewall::FirewallError),
}

/// Set only by cli.rs after `console_authorize_delegated_command` passes, for
/// the duration of an agent config session.  Mode P FFI refuses to mutate when
/// this is false, so generated Python cannot exceed the operator's autonomy.
static ARMED: AtomicBool = AtomicBool::new(false);

pub fn arm() {
    ARMED.store(true, Ordering::Release);
}
pub fn disarm() {
    ARMED.store(false, Ordering::Release);
}
pub fn is_armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

/// The three lockout-risky operations require an on-screen confirm.
fn confirm_destructive(title: &str, body: &str) -> Result<(), FwConfigError> {
    if agent_ui::confirm(title, body) {
        Ok(())
    } else {
        Err(FwConfigError::ConfirmDenied)
    }
}

fn audit_provenance(detail: &str) {
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "gui-config-apply",
        "ruleset",
        LogOutcome::Info,
        detail,
    );
}

pub fn parse_action(s: &str) -> Option<Action> {
    match s.trim().to_ascii_lowercase().as_str() {
        "allow" | "accept" | "0" => Some(Action::Allow),
        "drop" | "deny" | "1" => Some(Action::Drop),
        "reject" | "2" => Some(Action::Reject),
        _ => None,
    }
}

pub fn parse_protocol(s: &str) -> Option<Protocol> {
    match s.trim().to_ascii_lowercase().as_str() {
        "any" | "*" | "0" => Some(Protocol::Any),
        "tcp" | "6" => Some(Protocol::Tcp),
        "udp" | "17" => Some(Protocol::Udp),
        "icmp" | "1" => Some(Protocol::Icmp),
        _ => None,
    }
}
```

- [ ] **Step 4: Register the module** — edit `src/kernel/mod.rs`, add next to the existing `pub mod agent_ui;` line:

```rust
pub mod fw_config;
```

- [ ] **Step 5: Build**

Run: `cargo check`
Expected: `Finished` (no errors). If `logging::LogOutcome`/`log_security` path differs, grep `src/kernel/firewall.rs` for the exact `use`/call (it already calls `logging::log_security(...)`) and match it.

- [ ] **Step 6: Run host tests**

Run: `cargo test-host fw_destructive_classifier_matches_spec fw_action_parse_table fw_protocol_parse_table`
Expected: 3 passed.

- [ ] **Step 7: Commit**

```bash
git rev-parse --abbrev-ref HEAD   # confirm: main
cargo fmt
git add src/kernel/fw_config.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(fw_config): guarded firewall apply layer scaffold (parse + classify + arm gate)"
```

---

## Task 2: `fw_config` guarded mutators (wrap `firewall::*_live`)

**Files:**
- Modify: `src/kernel/fw_config.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`) — tests the validation/branch logic, reimplemented locally (the real mutators touch global firewall state, untestable on host):

```rust
// Mirror of fw_config::build_rule validation (keep in sync).
// Returns Err on bad IP/port; on success returns (action, proto, port).
fn fw_build_rule_validate(action: &str, proto: &str, src: &str, dst: &str, port: &str)
    -> Result<(u8, u8, u16), ()> {
    let a = fw_parse_action(action).ok_or(())?;
    let p = fw_parse_protocol(proto).ok_or(())?;
    // empty src/dst == wildcard (allowed); non-empty must be a valid dotted/CIDR quad
    let ip_ok = |s: &str| s.is_empty() || s.split('.').count() == 4;
    if !ip_ok(src) || !ip_ok(dst) { return Err(()); }
    let port_num: u16 = if port.trim().is_empty() { 0 } else { port.trim().parse().map_err(|_| ())? };
    Ok((a, p, port_num))
}

#[test]
fn fw_build_rule_rejects_bad_input() {
    assert!(fw_build_rule_validate("allow", "tcp", "10.0.0.1", "", "443").is_ok());
    assert!(fw_build_rule_validate("allow", "tcp", "", "", "").is_ok()); // all wildcard
    assert!(fw_build_rule_validate("nope", "tcp", "", "", "443").is_err()); // bad action
    assert!(fw_build_rule_validate("allow", "sctp", "", "", "443").is_err()); // bad proto
    assert!(fw_build_rule_validate("allow", "tcp", "999.1", "", "443").is_err()); // bad ip
    assert!(fw_build_rule_validate("allow", "tcp", "", "", "70000").is_err()); // bad port
}
```

- [ ] **Step 2: Run to verify it passes the spec encoding**

Run: `cargo test-host fw_build_rule_rejects_bad_input`
Expected: PASS (encodes intended validation).

- [ ] **Step 3: Add the real guarded mutators to `src/kernel/fw_config.rs`**

```rust
/// Build + validate a `Rule` from string fields (used by both modes).
/// `src`/`dst` accept "" (wildcard), a dotted quad, or CIDR; `port` "" == any.
pub fn build_rule(
    action: &str,
    proto: &str,
    src: &str,
    dst: &str,
    port: &str,
    comment: &str,
) -> Result<Rule, FwConfigError> {
    let action = parse_action(action).ok_or(FwConfigError::BadArg)?;
    let protocol = parse_protocol(proto).ok_or(FwConfigError::BadArg)?;

    let mut rule = Rule::empty();
    rule.action = action;
    rule.protocol = protocol;
    rule.enabled = true;

    if !src.trim().is_empty() {
        let (ip, mask) = firewall::parse_cidr(src.trim().as_bytes()).ok_or(FwConfigError::BadArg)?;
        rule.src_ip = ip;
        rule.src_mask = mask;
    }
    if !dst.trim().is_empty() {
        let (ip, mask) = firewall::parse_cidr(dst.trim().as_bytes()).ok_or(FwConfigError::BadArg)?;
        rule.dst_ip = ip;
        rule.dst_mask = mask;
    }
    if !port.trim().is_empty() {
        let p = firewall::parse_port(port.trim().as_bytes()).ok_or(FwConfigError::BadArg)?;
        rule.dst_port_lo = p;
        rule.dst_port_hi = p;
    }
    let cbytes = comment.as_bytes();
    let n = cbytes.len().min(rule.comment.len());
    rule.comment[..n].copy_from_slice(&cbytes[..n]);
    rule.comment_len = n as u8;
    Ok(rule)
}

pub fn add_rule(
    action: &str,
    proto: &str,
    src: &str,
    dst: &str,
    port: &str,
    comment: &str,
) -> Result<u32, FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    let rule = build_rule(action, proto, src, dst, port, comment)?;
    audit_provenance("add-rule");
    firewall::add_rule_live(rule).map_err(FwConfigError::Firewall)
}

pub fn remove_rule(id: u32) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    audit_provenance("remove-rule");
    firewall::remove_rule_live(id).map_err(FwConfigError::Firewall)
}

pub fn enable_rule(id: u32, on: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    audit_provenance(if on { "enable-rule" } else { "disable-rule" });
    firewall::set_rule_enabled(id, on).map_err(FwConfigError::Firewall)
}

pub fn set_enabled(on: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    if !on {
        confirm_destructive(
            "Disable firewall?",
            "This turns OFF all packet filtering. The device will accept all traffic. Continue?",
        )?;
    }
    audit_provenance(if on { "enable-firewall" } else { "disable-firewall" });
    firewall::set_enabled_live(on).map_err(FwConfigError::Firewall)
}

pub fn set_default_policy_drop(drop: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    if drop {
        confirm_destructive(
            "Default policy -> DROP?",
            "Packets matching no rule will be DROPPED. A wrong rule set can lock out all network access. Continue?",
        )?;
    }
    audit_provenance(if drop { "default-drop" } else { "default-allow" });
    let policy = if drop { DefaultPolicy::Drop } else { DefaultPolicy::Allow };
    firewall::set_default_policy_live(policy).map_err(FwConfigError::Firewall)
}

pub fn flush() -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    confirm_destructive(
        "Flush ALL rules?",
        "Every firewall rule will be removed. Only the default policy will remain. Continue?",
    )?;
    audit_provenance("flush");
    firewall::flush_rules();
    Ok(())
}
```

- [ ] **Step 4: Build**

Run: `cargo check`
Expected: `Finished`. (If `firewall::flush_rules` returns `()` — it does — `flush()` maps to `Ok(())`.)

- [ ] **Step 5: Run host tests**

Run: `cargo test-host fw_build_rule_rejects_bad_input`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/kernel/fw_config.rs tests/kernel_unit_tests.rs
git commit -m "feat(fw_config): guarded mutators (add/remove/enable/flush/default/enabled) with confirm + audit"
```

---

## Task 3: `agent_ui::confirm`

**Files:**
- Modify: `src/kernel/agent_ui.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test** (the testable part is the keycode→outcome decision, factored into a pure fn):

```rust
// Mirror of agent_ui::confirm_key_outcome (keep in sync).
// Returns Some(true) on ENTER/'y', Some(false) on ESC/'n', None to keep waiting.
fn confirm_key_outcome(code: u16) -> Option<bool> {
    match code {
        28 => Some(true),   // ENTER
        1 => Some(false),   // ESC
        21 => Some(true),   // 'y'
        49 => Some(false),  // 'n'
        _ => None,
    }
}

#[test]
fn confirm_key_outcome_maps_enter_esc_yn() {
    assert_eq!(confirm_key_outcome(28), Some(true));
    assert_eq!(confirm_key_outcome(1), Some(false));
    assert_eq!(confirm_key_outcome(21), Some(true));   // y
    assert_eq!(confirm_key_outcome(49), Some(false));  // n
    assert_eq!(confirm_key_outcome(30), None);         // 'a' -> keep waiting
}
```

- [ ] **Step 2: Run to verify**

Run: `cargo test-host confirm_key_outcome_maps_enter_esc_yn`
Expected: PASS (spec encoding).

- [ ] **Step 3: Implement `confirm` in `src/kernel/agent_ui.rs`** (append after `ask_gui`, reusing `draw_panel_frame`, `for_each_wrapped`, `virtio_input`, `now_ticks`, `timeout_ticks`, and the existing color consts):

```rust
/// Pure key→outcome decision for the confirm modal (host-testable; no I/O).
pub fn confirm_key_outcome(code: u16) -> Option<bool> {
    match code {
        KEY_ENTER => Some(true),
        KEY_ESC => Some(false),
        21 => Some(true),  // 'y'
        49 => Some(false), // 'n'
        _ => None,
    }
}

/// Modal yes/no confirmation drawn in pure Rust.  ENTER/'y' = yes, ESC/'n' = no.
/// Returns `false` when no display is active or on the safety timeout, so a
/// destructive op is never auto-approved.
pub fn confirm(title: &str, body: &str) -> bool {
    if !display_active() {
        return false;
    }
    let (w, h) = vga::display_resolution();
    let cols = (w.saturating_sub(48)) / 8;

    draw_panel_frame(title);
    let mut y = 64usize;
    for_each_wrapped(body, cols, |line| {
        font::draw_str_scaled(24, y, line, TEXT, None, 1);
        y += 18;
    });
    font::draw_str_scaled(
        24,
        h.saturating_sub(28),
        "ENTER / Y: yes        ESC / N: no",
        HINT,
        None,
        1,
    );
    vga::end_frame();

    let deadline = now_ticks().saturating_add(timeout_ticks(120));
    loop {
        virtio_input::poll();
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed {
                continue;
            }
            if let Some(outcome) = confirm_key_outcome(ev.code) {
                return outcome;
            }
        }
        if now_ticks() >= deadline {
            return false;
        }
    }
}
```

- [ ] **Step 4: Build**

Run: `cargo check`
Expected: `Finished`.

- [ ] **Step 5: Run host tests**

Run: `cargo test-host confirm_key_outcome_maps_enter_esc_yn`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/kernel/agent_ui.rs tests/kernel_unit_tests.rs
git commit -m "feat(agent_ui): add pure-Rust confirm() modal + testable key-outcome helper"
```

---

## Task 4: `agent_ui::select` + `form` + `FieldSpec`

**Files:**
- Modify: `src/kernel/agent_ui.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test** (the selection-cursor state machine, factored pure):

```rust
// Mirror of agent_ui::select_step (keep in sync).
// (cursor, n_options, key) -> (new_cursor, Option<result>)
// result: Some(Some(i)) = picked i ; Some(None) = cancelled ; None = continue
fn select_step(cursor: usize, n: usize, code: u16) -> (usize, Option<Option<usize>>) {
    match code {
        103 => (cursor.saturating_sub(1), None),                 // UP
        108 => ((cursor + 1).min(n.saturating_sub(1)), None),    // DOWN
        28 => (cursor, Some(Some(cursor))),                      // ENTER -> pick
        1 => (cursor, Some(None)),                               // ESC -> cancel
        _ => (cursor, None),
    }
}

#[test]
fn select_step_navigates_and_picks() {
    assert_eq!(select_step(0, 3, 108), (1, None));        // down
    assert_eq!(select_step(2, 3, 108), (2, None));        // clamp at bottom
    assert_eq!(select_step(0, 3, 103), (0, None));        // clamp at top
    assert_eq!(select_step(1, 3, 28), (1, Some(Some(1)))); // enter picks 1
    assert_eq!(select_step(1, 3, 1), (1, Some(None)));     // esc cancels
}
```

- [ ] **Step 2: Run to verify**

Run: `cargo test-host select_step_navigates_and_picks`
Expected: PASS.

- [ ] **Step 3: Implement `select`, `FieldSpec`, `form` in `src/kernel/agent_ui.rs`**

```rust
/// Pure state transition for the list selector (host-testable).
/// Returns (new_cursor, outcome): outcome None = keep waiting,
/// Some(Some(i)) = picked, Some(None) = cancelled.
pub fn select_step(cursor: usize, n: usize, code: u16) -> (usize, Option<Option<usize>>) {
    match code {
        103 => (cursor.saturating_sub(1), None),
        108 => ((cursor + 1).min(n.saturating_sub(1)), None),
        KEY_ENTER => (cursor, Some(Some(cursor))),
        KEY_ESC => (cursor, Some(None)),
        _ => (cursor, None),
    }
}

/// Modal arrow-key list picker.  Returns the chosen index, or `None` on
/// ESC / timeout / no-display.
pub fn select(title: &str, options: &[&str]) -> Option<usize> {
    if !display_active() || options.is_empty() {
        return None;
    }
    let (_w, h) = vga::display_resolution();
    let mut cursor = 0usize;

    let render = |cursor: usize| {
        draw_panel_frame(title);
        let mut y = 72usize;
        for (i, opt) in options.iter().enumerate() {
            let (fg, marker) = if i == cursor { (ACCENT, "> ") } else { (TEXT, "  ") };
            let mut row = String::from(marker);
            row.push_str(opt);
            font::draw_str_scaled(32, y, &row, fg, None, 2);
            y += 30;
        }
        font::draw_str_scaled(24, h.saturating_sub(28), "UP/DOWN: move   ENTER: select   ESC: cancel", HINT, None, 1);
        vga::end_frame();
    };

    render(cursor);
    let deadline = now_ticks().saturating_add(timeout_ticks(120));
    loop {
        virtio_input::poll();
        while let Some(ev) = virtio_input::pop_key_event() {
            if !ev.pressed {
                continue;
            }
            let (next, outcome) = select_step(cursor, options.len(), ev.code);
            if next != cursor {
                cursor = next;
                render(cursor);
            }
            if let Some(result) = outcome {
                return result;
            }
        }
        if now_ticks() >= deadline {
            return None;
        }
    }
}

/// One field in a `form`.
pub enum FieldKind<'a> {
    Text,
    Choice(&'a [&'a str]),
}
pub struct FieldSpec<'a> {
    pub label: &'a str,
    pub kind: FieldKind<'a>,
}

/// Collect a multi-field form by composing `ask_gui` (text rows) and `select`
/// (choice rows).  Returns one String per field (choice rows return the chosen
/// option text), or `None` if any field is cancelled / times out.
pub fn form(title: &str, fields: &[FieldSpec]) -> Option<alloc::vec::Vec<String>> {
    if !display_active() {
        return None;
    }
    let mut out = alloc::vec::Vec::with_capacity(fields.len());
    for f in fields {
        let mut heading = String::from(title);
        heading.push_str(" - ");
        heading.push_str(f.label);
        match &f.kind {
            FieldKind::Text => {
                let v = ask_gui(&heading)?;
                out.push(v);
            }
            FieldKind::Choice(opts) => {
                let idx = select(&heading, opts)?;
                out.push(String::from(opts[idx]));
            }
        }
    }
    Some(out)
}
```

(Note: `ask_gui`'s prompt parameter is reused as the per-field heading. `String`/`alloc::vec::Vec` are already in scope via `alloc::string::String` at the top of the file; add `use alloc::vec::Vec;` if the build complains, or fully-qualify as written.)

- [ ] **Step 4: Build**

Run: `cargo check`
Expected: `Finished`.

- [ ] **Step 5: Run host tests**

Run: `cargo test-host select_step_navigates_and_picks`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/kernel/agent_ui.rs tests/kernel_unit_tests.rs
git commit -m "feat(agent_ui): add select() + form()/FieldSpec + testable select_step helper"
```

---

# Phase 2 — Mode R end-to-end (firewall form in pure Rust)

## Task 5: Mode R firewall config session handler in cli.rs

**Files:**
- Modify: `src/kernel/cli.rs` (new fn `run_firewall_config_session`)
- Test: `tests/kernel_unit_tests.rs` (menu-action mapping, pure)

- [ ] **Step 1: Write the failing test** — the menu index → action mapping is pure:

```rust
// Mirror of cli.rs fw_menu_action (keep in sync).
#[derive(PartialEq, Eq, Debug)]
enum FwMenu { Show, AddRule, RemoveRule, ToggleEnabled, SetDefault, Flush, Done }
fn fw_menu_action(i: usize) -> FwMenu {
    match i {
        0 => FwMenu::Show,
        1 => FwMenu::AddRule,
        2 => FwMenu::RemoveRule,
        3 => FwMenu::ToggleEnabled,
        4 => FwMenu::SetDefault,
        5 => FwMenu::Flush,
        _ => FwMenu::Done,
    }
}
#[test]
fn fw_menu_maps_indices() {
    assert_eq!(fw_menu_action(0), FwMenu::Show);
    assert_eq!(fw_menu_action(1), FwMenu::AddRule);
    assert_eq!(fw_menu_action(6), FwMenu::Done);
    assert_eq!(fw_menu_action(99), FwMenu::Done);
}
```

- [ ] **Step 2: Run to verify**

Run: `cargo test-host fw_menu_maps_indices`
Expected: PASS.

- [ ] **Step 3: Implement `run_firewall_config_session` in `src/kernel/cli.rs`** (place near `handle_gui_command`, ~line 18435). It assumes `fw_config::arm()` was called by the caller (Task 10/11); for the direct Task 6 entry it arms/disarms itself.

```rust
/// Mode R: the agent renders + drives the firewall config form in pure Rust.
/// Caller must have passed the autonomy gate and armed `fw_config`.
fn run_firewall_config_session(uart: &mut drivers::uart::Uart) {
    use crate::kernel::{agent_ui, firewall, fw_config};

    if !agent_ui::display_active() {
        uart.write_line("firewall config: no display active — use the `firewall` CLI verb instead");
        return;
    }

    loop {
        // SHOW current state as the menu subtitle by drawing a text panel first
        // on explicit Show; the menu itself is the interaction loop.
        let menu = [
            "Show current rules",
            "Add a rule",
            "Remove a rule",
            "Toggle firewall on/off",
            "Set default policy",
            "Flush all rules",
            "Done",
        ];
        let choice = match agent_ui::select("Firewall configuration", &menu) {
            Some(i) => i,
            None => return, // ESC / timeout
        };
        match choice {
            0 => {
                let mut body = alloc::string::String::new();
                fw_render_state(&mut body);
                agent_ui::show_text_panel("Firewall state", &body, uart);
            }
            1 => {
                let fields = [
                    agent_ui::FieldSpec { label: "action (allow/drop/reject)", kind: agent_ui::FieldKind::Choice(&["allow", "drop", "reject"]) },
                    agent_ui::FieldSpec { label: "protocol", kind: agent_ui::FieldKind::Choice(&["any", "tcp", "udp", "icmp"]) },
                    agent_ui::FieldSpec { label: "source IP/CIDR (blank=any)", kind: agent_ui::FieldKind::Text },
                    agent_ui::FieldSpec { label: "dest IP/CIDR (blank=any)", kind: agent_ui::FieldKind::Text },
                    agent_ui::FieldSpec { label: "dest port (blank=any)", kind: agent_ui::FieldKind::Text },
                    agent_ui::FieldSpec { label: "comment", kind: agent_ui::FieldKind::Text },
                ];
                if let Some(v) = agent_ui::form("Add rule", &fields) {
                    match fw_config::add_rule(&v[0], &v[1], &v[2], &v[3], &v[4], &v[5]) {
                        Ok(id) => fw_toast(uart, "rule added"),
                        Err(_) => fw_toast(uart, "rule rejected (bad input or denied)"),
                    }
                }
            }
            2 => {
                if let Some(idstr) = agent_ui::ask_gui("Rule id to remove:") {
                    if let Ok(id) = idstr.trim().parse::<u32>() {
                        let _ = fw_config::remove_rule(id).map(|_| fw_toast(uart, "rule removed"));
                    }
                }
            }
            3 => {
                let on = firewall::is_enabled();
                let _ = fw_config::set_enabled(!on).map(|_| fw_toast(uart, "firewall toggled"));
            }
            4 => {
                let pick = agent_ui::select("Default policy", &["allow", "drop"]);
                if let Some(p) = pick {
                    let _ = fw_config::set_default_policy_drop(p == 1).map(|_| fw_toast(uart, "default policy set"));
                }
            }
            5 => {
                let _ = fw_config::flush().map(|_| fw_toast(uart, "rules flushed"));
            }
            _ => return, // Done
        }
    }
}

/// Render firewall state into `body` for the show panel.
fn fw_render_state(body: &mut alloc::string::String) {
    use crate::kernel::firewall;
    use core::fmt::Write;
    let s = firewall::stats();
    let _ = writeln!(
        body,
        "enabled={} default={} rules={}",
        firewall::is_enabled(),
        match firewall::default_policy() {
            firewall::DefaultPolicy::Allow => "allow",
            firewall::DefaultPolicy::Drop => "drop",
        },
        firewall::rule_count(),
    );
    let _ = writeln!(
        body,
        "evaluated={} allowed={} dropped={}",
        s.packets_evaluated, s.packets_allowed, s.packets_dropped
    );
    let (rules, n) = firewall::snapshot_rules();
    for r in rules.iter().take(n) {
        let mut ip = [0u8; 16];
        let len = firewall::fmt_ipv4(r.src_ip, &mut ip);
        let _ = writeln!(
            body,
            "#{} {} proto={} dport={}-{} en={}",
            r.id,
            match r.action {
                firewall::Action::Allow => "allow",
                firewall::Action::Drop => "drop",
                firewall::Action::Reject => "reject",
            },
            r.protocol as u8,
            r.dst_port_lo,
            r.dst_port_hi,
            r.enabled,
        );
        let _ = len;
        let _ = &ip;
    }
}

fn fw_toast(uart: &mut drivers::uart::Uart, msg: &str) {
    uart.write_line(msg);
}
```

(If `firewall::fmt_ipv4`'s signature differs, adjust; it is `fn fmt_ipv4(ip: u32, buf: &mut [u8;16]) -> usize`. The `let _ = len;` keeps the example minimal — extend the line to include the formatted IP if desired.)

- [ ] **Step 4: Build**

Run: `cargo check`
Expected: `Finished`. Fix any borrow/enum-path mismatches against `firewall.rs`.

- [ ] **Step 5: Run host tests**

Run: `cargo test-host fw_menu_maps_indices`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(cli): Mode R run_firewall_config_session (agent-driven Rust firewall form)"
```

---

## Task 6: Temporary direct entry `gui firewall` → Mode R (smoke wiring)

**Files:**
- Modify: `src/kernel/cli.rs` (`handle_gui_command`, the `else` usage branch ~18617)

This gives an immediately bootable way to exercise Mode R before the full session loop (Task 10/11) lands. The full free-form router supersedes it later but keeps `gui firewall` working.

- [ ] **Step 1: Add the branch** — in `handle_gui_command`, just before the final `else { ...usage... }`:

```rust
    } else if subcmd == b"firewall" || subcmd.starts_with(b"firewall ") {
        // Mode R smoke entry: agent-driven Rust firewall config form.
        // The autonomy gate runs here before arming the apply layer.
        let now = kernel::metrics::uptime_ticks();
        if !console_authorize_delegated_command(b"firewall configure", uart, now) {
            note_agent_action(now, "gui-firewall", false, "autonomy-denied");
            return;
        }
        kernel::fw_config::arm();
        run_firewall_config_session(uart);
        kernel::fw_config::disarm();
        note_agent_action(now, "gui-firewall", true, "mode-r-session");
```

- [ ] **Step 2: Update the usage string** in the final `else` to include `firewall`:

Change the usage line to:
```rust
        uart.write_line("gui: usage: gui [demo|widgets|text-echo|firewall|run|run-capture [section]|interactive [source]|illustration|python|desktop|clear|poll-background [on|off|status]]");
```

- [ ] **Step 3: Build**

Run: `cargo check`
Expected: `Finished`. (Confirm `kernel::metrics::uptime_ticks`, `console_authorize_delegated_command`, `note_agent_action` are in scope at this call site — they are used elsewhere in `cli.rs`.)

- [ ] **Step 4: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs
git commit -m "feat(cli): gui firewall -> Mode R session (gated + armed), update usage"
```

- [ ] **Step 5: Manual boot smoke (record result)** — defer full checklist to Task 12, but you may verify now: boot, run `gui firewall`, navigate the menu, add an allow/tcp/443 rule, confirm with the `firewall` CLI verb that the rule exists; set default → drop and verify the confirm modal appears.

---

# Phase 3 — Mode P (`_firewall` MicroPython module)

## Task 7: `nexusai_fw_*` FFI in python.rs

**Files:**
- Modify: `src/kernel/python.rs`

These mirror the `nexusai_gui_*` pattern (`#[no_mangle] pub unsafe extern "C"`), delegate to `fw_config`, and return small int status codes / values. String args arrive as `*const u8` + length (the C wrapper passes `mp_obj_str_get_str` results; we rebuild `&str`).

- [ ] **Step 1: Add the FFI block** near the existing `nexusai_gui_*` functions in `src/kernel/python.rs`:

```rust
    /// Helper: build a &str from a (ptr,len) pair passed from the C wrapper.
    unsafe fn fw_str<'a>(ptr: *const u8, len: usize) -> &'a str {
        if ptr.is_null() || len == 0 {
            return "";
        }
        match core::str::from_utf8(core::slice::from_raw_parts(ptr, len)) {
            Ok(s) => s,
            Err(_) => "",
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_is_enabled() -> i32 {
        crate::kernel::firewall::is_enabled() as i32
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_default_policy() -> i32 {
        match crate::kernel::firewall::default_policy() {
            crate::kernel::firewall::DefaultPolicy::Allow => 0,
            crate::kernel::firewall::DefaultPolicy::Drop => 1,
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_rule_count() -> i32 {
        crate::kernel::firewall::rule_count() as i32
    }

    /// Returns the rule id on success, or a negative error code:
    /// -1 NotArmed, -2 ConfirmDenied, -3 BadArg, -4 Firewall error.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_add_rule(
        action: *const u8, action_len: usize,
        proto: *const u8, proto_len: usize,
        src: *const u8, src_len: usize,
        dst: *const u8, dst_len: usize,
        port: *const u8, port_len: usize,
        comment: *const u8, comment_len: usize,
    ) -> i32 {
        let r = crate::kernel::fw_config::add_rule(
            fw_str(action, action_len),
            fw_str(proto, proto_len),
            fw_str(src, src_len),
            fw_str(dst, dst_len),
            fw_str(port, port_len),
            fw_str(comment, comment_len),
        );
        match r {
            Ok(id) => id as i32,
            Err(e) => fw_err_code(e),
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_remove_rule(id: u32) -> i32 {
        status(crate::kernel::fw_config::remove_rule(id))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_enable_rule(id: u32, on: u32) -> i32 {
        status(crate::kernel::fw_config::enable_rule(id, on != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_set_enabled(on: u32) -> i32 {
        status(crate::kernel::fw_config::set_enabled(on != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_set_default_drop(drop: u32) -> i32 {
        status(crate::kernel::fw_config::set_default_policy_drop(drop != 0))
    }

    #[no_mangle]
    pub unsafe extern "C" fn nexusai_fw_flush() -> i32 {
        status(crate::kernel::fw_config::flush())
    }

    fn fw_err_code(e: crate::kernel::fw_config::FwConfigError) -> i32 {
        use crate::kernel::fw_config::FwConfigError::*;
        match e {
            NotArmed => -1,
            ConfirmDenied => -2,
            BadArg => -3,
            Firewall(_) => -4,
        }
    }
    fn status(r: Result<(), crate::kernel::fw_config::FwConfigError>) -> i32 {
        match r {
            Ok(()) => 0,
            Err(e) => fw_err_code(e),
        }
    }
```

(Place `fw_str`/`fw_err_code`/`status` at the same module scope as the FFI fns. If python.rs wraps FFI in an `extern "C"`-adjacent module, match its bracketing.)

- [ ] **Step 2: Build**

Run: `cargo check`
Expected: `Finished`.

- [ ] **Step 3: Commit**

```bash
cargo fmt
git add src/kernel/python.rs
git commit -m "feat(python-ffi): nexusai_fw_* entry points delegating to fw_config"
```

---

## Task 8: `_firewall` MicroPython module in nexusai_mp.c

**Files:**
- Modify: `micropython_port/nexusai_mp.c`

Mirror the `_gui` module block (extern decls ~3730; globals table ~4781; register ~4860).

- [ ] **Step 1: Add extern declarations** (near the other `extern` blocks, e.g. after the `nexusai_gui_*` externs):

```c
/* ─── Firewall config FFI (Mode P) ─────────────────────────────────────── */
extern int nexusai_fw_is_enabled(void);
extern int nexusai_fw_default_policy(void);
extern int nexusai_fw_rule_count(void);
extern int nexusai_fw_add_rule(const unsigned char *action, size_t action_len,
                               const unsigned char *proto, size_t proto_len,
                               const unsigned char *src, size_t src_len,
                               const unsigned char *dst, size_t dst_len,
                               const unsigned char *port, size_t port_len,
                               const unsigned char *comment, size_t comment_len);
extern int nexusai_fw_remove_rule(unsigned int id);
extern int nexusai_fw_enable_rule(unsigned int id, unsigned int on);
extern int nexusai_fw_set_enabled(unsigned int on);
extern int nexusai_fw_set_default_drop(unsigned int drop);
extern int nexusai_fw_flush(void);
```

- [ ] **Step 2: Add the `static` wrappers + `MP_DEFINE_CONST_FUN_OBJ_*`** (near the other module wrapper blocks):

```c
/* ─── _firewall module ─────────────────────────────────────────────────── */
static mp_obj_t fw_is_enabled(void) { return mp_obj_new_bool(nexusai_fw_is_enabled()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_is_enabled_obj, fw_is_enabled);

static mp_obj_t fw_default_policy(void) { return mp_obj_new_int(nexusai_fw_default_policy()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_default_policy_obj, fw_default_policy);

static mp_obj_t fw_rule_count(void) { return mp_obj_new_int(nexusai_fw_rule_count()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_rule_count_obj, fw_rule_count);

static mp_obj_t fw_add_rule(size_t n_args, const mp_obj_t *args) {
    size_t al, pl, sl, dl, ql, cl;
    const char *a = mp_obj_str_get_data(args[0], &al);
    const char *p = mp_obj_str_get_data(args[1], &pl);
    const char *s = mp_obj_str_get_data(args[2], &sl);
    const char *d = mp_obj_str_get_data(args[3], &dl);
    const char *q = mp_obj_str_get_data(args[4], &ql);
    const char *c = (n_args > 5) ? mp_obj_str_get_data(args[5], &cl) : "";
    if (n_args <= 5) cl = 0;
    int r = nexusai_fw_add_rule((const unsigned char *)a, al,
                                (const unsigned char *)p, pl,
                                (const unsigned char *)s, sl,
                                (const unsigned char *)d, dl,
                                (const unsigned char *)q, ql,
                                (const unsigned char *)c, cl);
    if (r < 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall add_rule rejected"));
    return mp_obj_new_int(r);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(fw_add_rule_obj, 5, 6, fw_add_rule);

static mp_obj_t fw_remove_rule(mp_obj_t id_obj) {
    int r = nexusai_fw_remove_rule(mp_obj_get_int(id_obj));
    if (r != 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall remove_rule failed"));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_remove_rule_obj, fw_remove_rule);

static mp_obj_t fw_enable_rule(mp_obj_t id_obj, mp_obj_t on_obj) {
    int r = nexusai_fw_enable_rule(mp_obj_get_int(id_obj), mp_obj_is_true(on_obj));
    if (r != 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall enable_rule failed"));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(fw_enable_rule_obj, fw_enable_rule);

static mp_obj_t fw_set_enabled(mp_obj_t on_obj) {
    int r = nexusai_fw_set_enabled(mp_obj_is_true(on_obj));
    if (r != 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall set_enabled denied"));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_set_enabled_obj, fw_set_enabled);

static mp_obj_t fw_set_default_drop(mp_obj_t drop_obj) {
    int r = nexusai_fw_set_default_drop(mp_obj_is_true(drop_obj));
    if (r != 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall set_default_drop denied"));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_set_default_drop_obj, fw_set_default_drop);

static mp_obj_t fw_flush(void) {
    int r = nexusai_fw_flush();
    if (r != 0) mp_raise_ValueError(MP_ERROR_TEXT("firewall flush denied"));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(fw_flush_obj, fw_flush);
```

(If `mp_obj_str_get_data` is unavailable in this port, use `mp_obj_str_get_str` (NUL-terminated) and compute length via `strlen`; the `nexusai_gui_message_box` wrapper at python.rs:5055 / its C side shows the string-passing convention this port uses — match it.)

- [ ] **Step 3: Add the globals table + module struct + register** (after the wrappers):

```c
static const mp_rom_map_elem_t firewall_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),        MP_ROM_QSTR(MP_QSTR__firewall)        },
    { MP_ROM_QSTR(MP_QSTR_is_enabled),      MP_ROM_PTR(&fw_is_enabled_obj)        },
    { MP_ROM_QSTR(MP_QSTR_default_policy),  MP_ROM_PTR(&fw_default_policy_obj)    },
    { MP_ROM_QSTR(MP_QSTR_rule_count),      MP_ROM_PTR(&fw_rule_count_obj)        },
    { MP_ROM_QSTR(MP_QSTR_add_rule),        MP_ROM_PTR(&fw_add_rule_obj)          },
    { MP_ROM_QSTR(MP_QSTR_remove_rule),     MP_ROM_PTR(&fw_remove_rule_obj)       },
    { MP_ROM_QSTR(MP_QSTR_enable_rule),     MP_ROM_PTR(&fw_enable_rule_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_enabled),     MP_ROM_PTR(&fw_set_enabled_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_default_drop),MP_ROM_PTR(&fw_set_default_drop_obj)  },
    { MP_ROM_QSTR(MP_QSTR_flush),           MP_ROM_PTR(&fw_flush_obj)             },
};
MP_DEFINE_CONST_DICT(firewall_module_globals, firewall_module_globals_table);

const mp_obj_module_t mp_module_firewall = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&firewall_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__firewall, mp_module_firewall);
```

- [ ] **Step 4: Build the full image** (C + Rust)

Run: `cargo check` then the project's MicroPython/C build (the build that compiles `nexusai_mp.c`; e.g. `make` per the repo's normal kernel build, or `cargo build` if the C is compiled via `build.rs`).
Expected: compiles; new `MP_QSTR_*` symbols auto-extracted. If a qstr is reported missing, confirm the build's qstr-collection step ran (clean rebuild of the MicroPython port).

- [ ] **Step 5: Manual smoke (defer full run to Task 12)** — once integration lands you will verify `import _firewall; _firewall.rule_count()` from `gui python` returns a number.

- [ ] **Step 6: Commit**

```bash
git add micropython_port/nexusai_mp.c
git commit -m "feat(mp): _firewall MicroPython module (Mode P apply via fw_config FFI)"
```

---

## Task 9: Teach synthesis about `_firewall` + permit it in the compatibility checker

**Files:**
- Modify: `src/kernel/cli.rs` (`gui_generated_script_is_compatible` ~10958; the `_gui` system instruction ~12811; `build_remote_python_synthesis_prompt` ~12840)

- [ ] **Step 1: Permit `_firewall` in `gui_generated_script_is_compatible`** — it currently requires `import _gui` and forbids the `gui.App` framework. Add, right after the `import _gui` requirement block, a guard that *allows* `_firewall` and rejects unknown `_firewall.*` calls:

```rust
    // Mode P config GUIs may also drive the firewall via the `_firewall` module.
    // Permit it, but reject calls to methods that do not exist (cheap guard,
    // same style as the _gui checks above).
    if contains_ascii_case(body, b"import _firewall") {
        const FW_METHODS: &[&[u8]] = &[
            b"_firewall.is_enabled(", b"_firewall.default_policy(", b"_firewall.rule_count(",
            b"_firewall.add_rule(", b"_firewall.remove_rule(", b"_firewall.enable_rule(",
            b"_firewall.set_enabled(", b"_firewall.set_default_drop(", b"_firewall.flush(",
        ];
        // Find any `_firewall.<token>(` and ensure it is one of the known methods.
        if let Some(bad) = first_unknown_dotted_call(body, b"_firewall.", FW_METHODS) {
            let _ = bad;
            return Some("unknown _firewall method — valid calls are: is_enabled(), default_policy(), rule_count(), add_rule(action, proto, src, dst, port[, comment]), remove_rule(id), enable_rule(id, on), set_enabled(on), set_default_drop(drop), flush()");
        }
    }
```

Add the helper `first_unknown_dotted_call` near the other `gui_*` byte helpers in cli.rs:

```rust
/// Scan `body` for `prefix` + an identifier + `(`; return the first match whose
/// full `prefix.ident(` is NOT in `allowed`.  Returns None if all calls are known.
fn first_unknown_dotted_call<'a>(
    body: &'a [u8],
    prefix: &[u8],
    allowed: &[&[u8]],
) -> Option<&'a [u8]> {
    let mut i = 0usize;
    while let Some(off) = find_ascii_case(&body[i..], prefix) {
        let start = i + off;
        // Walk to the '(' that closes this dotted call.
        let mut j = start + prefix.len();
        while j < body.len() && (body[j].is_ascii_alphanumeric() || body[j] == b'_') {
            j += 1;
        }
        if j < body.len() && body[j] == b'(' {
            let call = &body[start..=j];
            let known = allowed.iter().any(|m| eq_ascii_case(call, m));
            if !known {
                return Some(call);
            }
        }
        i = start + prefix.len();
    }
    None
}
```

(If `eq_ascii_case`/`find_ascii_case` aren't the exact existing helper names, use the file's equivalents — `contains_ascii_case` already exists; add a small case-insensitive slice-equality if needed.)

- [ ] **Step 2: Add a `_firewall` doc block to the synthesis prompt, only for firewall requests.** In `build_remote_python_synthesis_prompt` (~12840), after the `_gui` rules string, append conditionally:

```rust
    if contains_ascii_case(task_str.as_bytes(), b"firewall")
        || contains_ascii_case(task_str.as_bytes(), b"fw ")
    {
        out.push_str(" To read or change the firewall, ALSO `import _firewall`. Read first: `_firewall.is_enabled()` (bool), `_firewall.default_policy()` (0=allow,1=drop), `_firewall.rule_count()`. Apply on a user action: `_firewall.add_rule(action, proto, src, dst, port, comment)` where action is 'allow'|'drop'|'reject', proto is 'any'|'tcp'|'udp'|'icmp', src/dst are '' (any) or dotted/CIDR strings, port is '' (any) or a number string; `_firewall.remove_rule(id)`, `_firewall.enable_rule(id, on)`, `_firewall.set_enabled(on)`, `_firewall.set_default_drop(drop)`, `_firewall.flush()`. These may raise ValueError on bad input or if the operator declines a confirmation — wrap apply calls in try/except and show the outcome on screen. Do NOT print firewall internals to the terminal.");
    }
```

(`task_str` is the request string already available in this function — see its signature at ~12840. If the kwarg is named differently, use the local request string.)

- [ ] **Step 3: Build**

Run: `cargo check`
Expected: `Finished`.

- [ ] **Step 4: Add a host test for the unknown-call guard** (reimplement `first_unknown_dotted_call` locally and assert):

```rust
fn first_unknown_call_local(body: &[u8], prefix: &[u8], allowed: &[&[u8]]) -> bool {
    // returns true if an unknown call exists (simplified mirror)
    let s = core::str::from_utf8(body).unwrap();
    let pfx = core::str::from_utf8(prefix).unwrap();
    for (idx, _) in s.match_indices(pfx) {
        let rest = &s[idx + pfx.len()..];
        let ident_end = rest.find('(').unwrap_or(rest.len());
        let call = &s[idx..idx + pfx.len() + ident_end + 1.min(rest.len().saturating_sub(ident_end).min(1))];
        let _ = call;
        let ident: String = rest[..ident_end].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let full = format!("{}{}(", pfx, ident);
        if !allowed.iter().any(|m| core::str::from_utf8(m).unwrap() == full) {
            return true;
        }
    }
    false
}

#[test]
fn firewall_unknown_method_rejected() {
    let allowed: &[&[u8]] = &[b"_firewall.add_rule(", b"_firewall.flush("];
    assert!(!first_unknown_call_local(b"_firewall.add_rule(0)", b"_firewall.", allowed));
    assert!(first_unknown_call_local(b"_firewall.nuke()", b"_firewall.", allowed));
}
```

Run: `cargo test-host firewall_unknown_method_rejected`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(cli): synthesis prompt + compatibility checker learn the _firewall module"
```

---

# Phase 4 — Session loop, mode selection, free-form routing

## Task 10: PLAN + mode selection + REFINE session loop

**Files:**
- Modify: `src/kernel/cli.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test** — mode selection is pure:

```rust
// Mirror of cli.rs plan_select_mode (keep in sync).
// Mode R when the request targets a subsystem with an apply-binding (firewall).
#[derive(PartialEq, Eq, Debug)]
enum BuildMode { R, P }
fn plan_select_mode(req: &str) -> BuildMode {
    let r = req.to_ascii_lowercase();
    let firewall = r.contains("firewall") || r.contains(" fw ") || r.ends_with(" fw");
    // "custom"/"dashboard"/"visual" force the Python path even for firewall.
    let force_p = r.contains("custom") || r.contains("dashboard") || r.contains("visual");
    if firewall && !force_p { BuildMode::R } else { BuildMode::P }
}

#[test]
fn plan_select_mode_routes_firewall_to_r() {
    assert_eq!(plan_select_mode("firewall configuration"), BuildMode::R);
    assert_eq!(plan_select_mode("configure the firewall"), BuildMode::R);
    assert_eq!(plan_select_mode("a custom firewall dashboard"), BuildMode::P);
    assert_eq!(plan_select_mode("a snake game"), BuildMode::P);
}
```

Run: `cargo test-host plan_select_mode_routes_firewall_to_r`
Expected: PASS.

- [ ] **Step 2: Implement the session loop in `src/kernel/cli.rs`**

```rust
#[derive(Copy, Clone, PartialEq, Eq)]
enum GuiBuildMode {
    RustForm,
    PythonApp,
}

/// PLAN: choose the build mode. Mode R for subsystems with an apply-binding
/// (firewall in v1); Mode P otherwise. "custom"/"dashboard"/"visual" force P.
fn plan_select_mode(req: &[u8]) -> GuiBuildMode {
    let firewall = contains_ascii_case(req, b"firewall");
    let force_p = contains_ascii_case(req, b"custom")
        || contains_ascii_case(req, b"dashboard")
        || contains_ascii_case(req, b"visual");
    if firewall && !force_p {
        GuiBuildMode::RustForm
    } else {
        GuiBuildMode::PythonApp
    }
}

/// The agent-led session: PLAN -> BUILD -> INTERACT -> REFINE loop. Entered by
/// both `gui <free-form>` (Task 11) and chat. Caller passed the autonomy gate.
fn run_agent_gui_session(
    request: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
) {
    use crate::kernel::{agent_ui, fw_config};
    let mut mode = plan_select_mode(request);
    loop {
        match mode {
            GuiBuildMode::RustForm => {
                fw_config::arm();
                run_firewall_config_session(uart);
                fw_config::disarm();
            }
            GuiBuildMode::PythonApp => {
                // Reuse the existing LLM synthesis path. fw_config is armed so a
                // firewall-related synthesized app can apply via _firewall.
                fw_config::arm();
                GUI_CLARIFY_REENTRANT.store(true, AtomicOrdering::Relaxed);
                handle_console_chat(request, uart, state);
                GUI_CLARIFY_REENTRANT.store(false, AtomicOrdering::Relaxed);
                fw_config::disarm();
            }
        }
        // REFINE: only when a display is active; headless ends after one build.
        if !agent_ui::display_active() {
            return;
        }
        let choice = agent_ui::select(
            "Refine",
            &["Keep / done", "Change it (rebuild)", "Switch to the other style"],
        );
        match choice {
            Some(1) => { /* rebuild same mode */ }
            Some(2) => {
                mode = match mode {
                    GuiBuildMode::RustForm => GuiBuildMode::PythonApp,
                    GuiBuildMode::PythonApp => GuiBuildMode::RustForm,
                };
            }
            _ => return, // keep/done, ESC, timeout
        }
    }
}
```

(Confirm `AtomicOrdering` is the alias used in cli.rs for `core::sync::atomic::Ordering` — the diff in Task references `AtomicOrdering::Relaxed`, so it exists. `GUI_CLARIFY_REENTRANT` already exists.)

- [ ] **Step 3: Build**

Run: `cargo check`
Expected: `Finished`.

- [ ] **Step 4: Run host tests**

Run: `cargo test-host plan_select_mode_routes_firewall_to_r`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(cli): agent-led GUI session loop (PLAN/mode-select/BUILD/REFINE)"
```

---

## Task 11: `gui <free-form>` routing + chat entry

**Files:**
- Modify: `src/kernel/cli.rs` (`handle_gui_command` ~18435; the chat GUI detection that today calls `start_gui_clarification`/synthesis)

- [ ] **Step 1: Route unknown `gui` args to the session** — replace the Task 6 `gui firewall` branch with a general free-form route. In `handle_gui_command`, change the final `else` so that a non-empty, non-known-subcommand `subcmd` enters the session instead of printing usage:

```rust
    } else if !subcmd.is_empty() {
        // Free-form GUI request: anything that is not a known subcommand is a
        // natural-language request the agent designs/builds/drives.
        let now = kernel::metrics::uptime_ticks();
        if !console_authorize_delegated_command(b"gui synthesize", uart, now) {
            note_agent_action(now, "gui-freeform", false, "autonomy-denied");
            return;
        }
        // Build a request prompt carrying the GUI synthesis trigger so chat's
        // PLAN treats it as a build request.
        let mut req = alloc::vec::Vec::with_capacity(subcmd.len() + 16);
        req.extend_from_slice(b"build a gui for ");
        req.extend_from_slice(subcmd);
        run_agent_gui_session(&req, uart, state);
        note_agent_action(now, "gui-freeform", true, "session");
    } else {
        uart.write_line("gui: usage: gui [demo|widgets|text-echo|firewall|run|run-capture [section]|interactive [source]|illustration|python|desktop|clear|poll-background [on|off|status]] OR gui <free-form request>");
    }
```

**Important:** `handle_gui_command` must now take `state: &mut CliState`. Update its signature (`fn handle_gui_command(args: &[u8], uart: &mut drivers::uart::Uart, state: &mut CliState)`) and its single call site (grep `handle_gui_command(` in cli.rs and thread `state`). The known-subcommand branches (`demo`, `widgets`, `firewall` from Task 6, etc.) are unaffected — keep the explicit `firewall` branch too, since `gui firewall` should go straight to Mode R without the "build a gui for" wrapping.

- [ ] **Step 2: Route chat GUI requests through the session.** Find where chat currently triggers GUI synthesis (the path that reaches `start_gui_clarification` / `execute_generated_python_actions_with_retry` for GUI tasks inside `handle_console_chat`). At the point where a GUI build is confirmed (after clarification, before raw synthesis), call `run_agent_gui_session(prompt, uart, state)` **only when not already inside it** — guard with a new re-entrancy flag to avoid infinite recursion (the session calls `handle_console_chat` for Mode P):

```rust
// near the other static flags (e.g. next to GUI_CLARIFY_REENTRANT)
static GUI_SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);
```

In `run_agent_gui_session` Step (Task 10), set `GUI_SESSION_ACTIVE` true on entry / false on exit. In `handle_console_chat`, where a GUI synthesis would start, add at the top of that branch:

```rust
        if !GUI_SESSION_ACTIVE.load(AtomicOrdering::Relaxed) {
            GUI_SESSION_ACTIVE.store(true, AtomicOrdering::Relaxed);
            let now = kernel::metrics::uptime_ticks();
            run_agent_gui_session(prompt, uart, state);
            GUI_SESSION_ACTIVE.store(false, AtomicOrdering::Relaxed);
            note_agent_action(now, "console-chat", true, "gui-session");
            return;
        }
        // else: already inside the session's Mode P -> fall through to raw synthesis
```

(Identify the exact branch by locating where `task_requests_gui(...)` is true and synthesis begins inside `handle_console_chat` at ~14578. Place the guard at the start of that branch so chat enters the unified session, while the session's own Mode P call re-enters and falls through to the existing synthesis machinery.)

- [ ] **Step 3: Build**

Run: `cargo check`
Expected: `Finished`. Resolve the `handle_gui_command` signature change at its call site.

- [ ] **Step 4: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs
git commit -m "feat(cli): gui <free-form> + chat enter the unified agent-led GUI session"
```

---

## Task 12: Full verification + manual boot checklist

**Files:** none (verification only)

- [ ] **Step 1: Full host test run**

Run: `cargo test-host`
Expected: all tests pass (previous count + the new fw_config/agent_ui/cli tests). Record the new total.

- [ ] **Step 2: Kernel build**

Run: `cargo check`
Expected: `Finished`, no new errors.

- [ ] **Step 3: Full image build + boot** (the repo's normal run target, e.g. `make run-...` / QEMU). Then walk the checklist, recording PASS/FAIL for each:
  1. `gui firewall` → Mode R menu appears; **Show** lists current state.
  2. Add rule → choose allow / tcp / blank src / blank dst / `443` / comment → after the form, the `firewall` CLI verb shows the new rule.
  3. **Set default policy → drop** → the pure-Rust **confirm modal fires**; ESC cancels (no change), re-do and press ENTER → default policy is `drop` (verify via `firewall` verb); a `gui-config-apply` security-log line is present.
  4. `gui firewall configuration` (free-form, no exact subcommand) → enters the session, PLAN picks Mode R.
  5. Chat: `build me a custom firewall dashboard` → PLAN picks **Mode P**; a `_gui` app is synthesized; if it calls `_firewall`, adding a rule from it persists (verify via `firewall` verb); the REFINE menu offers keep/change/switch.
  6. REFINE → "Switch to the other style" from Mode P → lands in Mode R form.
  7. Headless (serial only, no virtio display): `gui firewall` → prints the "no display" notice and does **not** apply any destructive op; `_firewall.set_default_drop(1)` from `gui python` returns the ConfirmDenied error code (-2).
  8. Regression: `gui widgets`, `gui text-echo`, `gui demo` still launch as before.

- [ ] **Step 4: Update project memory** — append a line to `/path/to/.claude/projects/-Users-oeminaga-OS/memory/MEMORY.md` pointing at a new memory file summarizing the feature (files touched, the arm-gate invariant, the confirm-on-destructive policy, and the boot-verification status).

- [ ] **Step 5: Final commit** (if any checklist fixes were made)

```bash
cargo fmt
git add -A
git commit -m "test(gui-config): verify agent-led firewall config GUI end-to-end (Mode R + Mode P)"
```

---

## Self-Review (completed during authoring)

- **Spec coverage:** §1 decisions → Tasks 1–11; §2 session loop → Task 10; §3 agent_ui (confirm/select/form) → Tasks 3–4; §4 mode selection → Task 10; §5 Mode R → Task 5; §6 Mode P + iterate → Tasks 7–9 + Task 10 REFINE; §7 apply-safety (validate/arm/confirm/audit) → Tasks 1–2; §8 prompt + checker → Task 9; §9 triggers → Tasks 6 & 11; §10 error handling → FFI codes (Task 7) + Mode R re-ask (Task 5) + no-display deny (Task 3); §11 testing → host tests in each task + Task 12 checklist; §12 out-of-scope → not implemented (correct).
- **Audit deviation noted:** spec said "AUDIT_LOG"; implementation uses `logging::log_security` (firewall's real sink) — documented in Conventions.
- **Type consistency:** `FwConfigError` variants identical across fw_config (Task 1/2) and python.rs codes (Task 7: NotArmed=-1, ConfirmDenied=-2, BadArg=-3, Firewall=-4); `GuiBuildMode`/`plan_select_mode` consistent (Task 10/11); `FieldSpec`/`FieldKind` consistent (Task 4/5); `confirm`/`select`/`form` signatures consistent across definition and call sites.
- **Known integration risks to watch (verify against live code, not placeholders):** exact `mp_obj_str_get_data` vs `mp_obj_str_get_str` availability in this MicroPython port (Task 8 Step 2 note); the precise chat branch where `task_requests_gui` synthesis begins (Task 11 Step 2); `handle_gui_command` call-site signature update (Task 11 Step 1).
