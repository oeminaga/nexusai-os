# Kernel SMP-safety SP1 (AMP foundation) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the RK3588 boot stably with all 8 cores up by adopting an asymmetric-MP (AMP) model — control plane stays on the boot CPU, secondaries run only the lock-free `llm_workers` mailbox or park — which removes the on-silicon `0x10FFFF` crash and the UART garble by construction.

**Architecture:** Three surgical changes plus an on-device gate. (1) Gate the secondary role dispatch (video / service / agent cooperative-scheduler paths) behind a new off-by-default `smp-secondary-tasks` Cargo feature; a released secondary with the feature off runs ONLY `llm_workers::run_worker` (already lock-free / SMP-safe) or parks in `wfe`. (2) Make the UART TX critical section IRQ-safe so a holder can't be preempted mid-write, bounding hold time so the 1M-spin force-unlock (the garble mechanism) never fires under normal multi-core logging; the existing panic-dump bypass is retained unchanged. (3) Bump the per-secondary boot stack 512 KiB → 1 MiB as insurance against a pure stack-overflow cause. Then validate on the Orange Pi 5B.

**Tech Stack:** Bare-metal AArch64 Rust (`no_std`, target `aarch64-unknown-none`); host tests via `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`) in `tests/kernel_unit_tests.rs`, which mount real source through `#[path]`; boot assembly in `src/boot.S`; RK3588 linker script `linker_rk3588.ld`. Spec: `docs/superpowers/specs/2026-06-19-kernel-smp-sp1-design.md`.

## Global Constraints

- **Work directly on `main`. NO feature branches, NO worktrees.** Commit directly to `main`; run `cargo fmt` on only the files you changed, then commit. Do NOT push unless explicitly asked.
- **Path-scoped `git add` ONLY. NEVER `git add -A` / `git add .`.** The working tree has unrelated uncommitted user files that must stay untouched and unstaged: `scripts/prepare_board_images.sh`, `src/drivers/usb_xhci.rs`, `src/drivers/vga.rs`, `src/drivers/vop2_rk3588.rs`, `src/main.rs`. NOTE: `src/main.rs` is in that list — when committing the Task 1 change, stage `src/main.rs` explicitly by path (the user's other dirty files are NOT main.rs), but DO NOT run `cargo fmt` across the whole tree or `git add` any of the other four files.
- **Enforced SP1 invariant (do not violate):** No secondary core may touch the MicroPython interpreter/GC, the cooperative scheduler's shared state, or any non-SMP-safe `static mut`. Secondaries run ONLY the lock-free `llm_workers` mailbox or idle in `wfe`.
- **Default build target is bare-metal** (`aarch64-unknown-none`). Host tests MUST use `--target aarch64-apple-darwin` (use the `cargo test-host` alias).
- **Both feature configs must build:** `cargo check` with `smp-secondary-tasks` OFF (default) AND ON.
- **Study references, don't guess** for any asm/linker/boot change (mainline Linux secondary bringup, the existing in-tree patterns). Values in this plan were read from the current source — use them verbatim.
- **HARDWARE-UNVERIFIED until booted on the Orange Pi 5B** — the on-device boot (Task 4) is the acceptance gate; do not claim SP1 done on `cargo check` alone.

---

### Task 1: Gate secondary roles behind `smp-secondary-tasks` (the crash fix) + confirm release-flag ordering

Removes the cause class of the `0x10FFFF` crash: today `kmain_secondary` releases secondaries into single-core-only paths (core 1 → video demo + stream; cores 2-3 → cooperative schedulers running MicroPython/ONNX). This task compiles those out by default and routes a released secondary to the lock-free mailbox worker or a parked `wfe` loop. The role decision is extracted into a pure, host-testable function. This task also confirms (§3.4) the `SECONDARY_BOOT_FLAG` handshake already publishes/observes with correct ordering.

**Files:**
- Create: `src/kernel/smp.rs` (pure role-decision logic — host-testable seam)
- Modify: `Cargo.toml` (add `smp-secondary-tasks` feature, off by default)
- Modify: `src/main.rs:1297-1316` (`kmain_secondary` role dispatch) — add `mod` wire-up near the other `kernel` modules
- Modify: `src/kernel/mod.rs` (declare `pub mod smp;`)
- Test: `tests/kernel_unit_tests.rs` (mount `src/kernel/smp.rs` via `#[path]`, test the truth table)

**Interfaces:**
- Produces:
  - `enum SecondaryRole { LlmWorker, Park }` (in `src/kernel/smp.rs`, `#[derive(Debug, PartialEq, Eq, Clone, Copy)]`)
  - `pub fn secondary_role(smp_tasks_enabled: bool, is_boot_video_core: bool, is_service_core: bool, is_agent_core: bool, llm_assigned: bool) -> SecondaryRole`
- Consumes: `kernel::llm_workers::is_assigned(core_id: u8) -> bool` and `kernel::llm_workers::run_worker(core_id: u8) -> !` (unchanged; already SMP-safe).

- [ ] **Step 1: Write the failing test**

Add to `tests/kernel_unit_tests.rs` (mount the module near the other `#[path]` mounts at the top of the file):

```rust
#[path = "../src/kernel/smp.rs"]
mod smp_under_test;

#[test]
fn secondary_role_default_off_routes_to_mailbox_or_park() {
    use smp_under_test::{secondary_role, SecondaryRole};
    // Feature OFF (default): role flags are ignored; only the lock-free
    // mailbox assignment matters. An assigned core works the mailbox;
    // everything else parks. The video/service/agent paths are never chosen.
    assert_eq!(
        secondary_role(false, true, true, true, true),
        SecondaryRole::LlmWorker,
        "feature off + llm_assigned must be LlmWorker, never a gated role"
    );
    assert_eq!(
        secondary_role(false, true, true, true, false),
        SecondaryRole::Park,
        "feature off + not assigned must Park (no video/service/agent)"
    );
    assert_eq!(
        secondary_role(false, false, false, false, false),
        SecondaryRole::Park
    );
}

#[test]
fn secondary_role_feature_on_still_prefers_mailbox_when_assigned() {
    use smp_under_test::{secondary_role, SecondaryRole};
    // Feature ON is SP2 territory; SP1 only needs the decision to be total
    // and to keep mailbox assignment dominant. With the feature on and no
    // gated role applicable, an assigned core still works the mailbox.
    assert_eq!(
        secondary_role(true, false, false, false, true),
        SecondaryRole::LlmWorker
    );
    assert_eq!(
        secondary_role(true, false, false, false, false),
        SecondaryRole::Park
    );
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host secondary_role`
Expected: FAIL — `smp.rs` / `secondary_role` does not exist yet (compile error "file not found for module" or "cannot find function").

- [ ] **Step 3: Write minimal implementation**

Create `src/kernel/smp.rs`:

```rust
//! SP1 asymmetric-MP (AMP) role decision for secondary cores.
//!
//! SP1 invariant: a secondary core may run ONLY the lock-free `llm_workers`
//! mailbox or idle in `wfe`. The video / cooperative-scheduler (service /
//! agent) roles are single-core-only and are compiled out unless the
//! `smp-secondary-tasks` feature is enabled (SP2 re-enables them once per-core
//! interpreter state + scheduler-queue locking land). This module isolates the
//! pure decision so it is host-testable; `kmain_secondary` consumes it.
//!
//! Crate-free / no MMIO: safe to mount in host tests via `#[path]`.

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SecondaryRole {
    /// Work the lock-free parallel-matvec mailbox (already SMP-safe).
    LlmWorker,
    /// Park in `wfe`; touch no shared kernel state.
    Park,
}

/// Decide what a released secondary core does.
///
/// With `smp_tasks_enabled == false` (SP1 default) the gated role flags
/// (`is_boot_video_core` / `is_service_core` / `is_agent_core`) are ignored
/// entirely — the only choice is mailbox-vs-park, enforcing the SP1 invariant
/// by construction. The gated roles are reserved for SP2 and are not yet
/// represented in the returned enum; this function never selects them.
pub fn secondary_role(
    smp_tasks_enabled: bool,
    is_boot_video_core: bool,
    is_service_core: bool,
    is_agent_core: bool,
    llm_assigned: bool,
) -> SecondaryRole {
    // SP1: gated roles are not selectable. They exist behind the feature for
    // SP2; until then, the lock-free mailbox is the only work a secondary may
    // do. The parameters are accepted now so the call site (and SP2) need no
    // signature change when the gated roles return.
    let _ = (smp_tasks_enabled, is_boot_video_core, is_service_core, is_agent_core);
    if llm_assigned {
        SecondaryRole::LlmWorker
    } else {
        SecondaryRole::Park
    }
}
```

Declare the module in `src/kernel/mod.rs` (add alongside the other `pub mod` lines):

```rust
pub mod smp;
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host secondary_role`
Expected: PASS (both tests).

- [ ] **Step 5: Add the Cargo feature**

In `Cargo.toml`, under `[features]`, add the feature (off by default — do NOT add it to `default`):

```toml
# SP2: re-enable the single-core-only secondary roles (boot video demo,
# cooperative service/agent schedulers running MicroPython/ONNX). OFF in SP1:
# secondaries run ONLY the lock-free llm_workers mailbox or park (AMP model).
# Enabling this before SP2's per-core VM + scheduler-queue locking land will
# reintroduce the cross-core shared-state corruption SP1 removed.
smp-secondary-tasks = []
```

- [ ] **Step 6: Gate the role dispatch in `kmain_secondary`**

In `src/main.rs`, replace the post-release role dispatch (currently `src/main.rs:1297-1316`, the block that starts `if core_id == 1 {` through the `if kernel::llm_workers::is_assigned(core_id) {` block) with the feature-gated version. The current block reads:

```rust
    if core_id == 1 {
        if ENABLE_BOOT_VIDEO_AUTOPLAY {
            kernel::video::play_demo();
        }
        kernel::video::demo_stream_worker_loop();
    }

    if SERVICE_WORKER_CORE.load(Ordering::Acquire) == core_id {
        run_secondary_service_worker(core_id);
    }

    if AGENT_WORKER_CORE.load(Ordering::Acquire) == core_id {
        run_agent_worker(core_id);
    }

    // LLM cross-core matvec worker — claims tiles from the global mailbox
    // whenever the primary publishes a job; spins on WFE otherwise.  Never
    // returns.
    if kernel::llm_workers::is_assigned(core_id) {
        kernel::llm_workers::run_worker(core_id);
    }
```

Replace it with:

```rust
    // SP1 (AMP): a released secondary runs ONLY the lock-free llm_workers
    // mailbox or parks. The single-core-only roles below (boot video,
    // cooperative service/agent schedulers) corrupt shared state when run
    // concurrently with the boot CPU, so they are compiled out unless the
    // `smp-secondary-tasks` feature is enabled (SP2). See
    // docs/superpowers/specs/2026-06-19-kernel-smp-sp1-design.md.
    #[cfg(feature = "smp-secondary-tasks")]
    {
        if core_id == 1 {
            if ENABLE_BOOT_VIDEO_AUTOPLAY {
                kernel::video::play_demo();
            }
            kernel::video::demo_stream_worker_loop();
        }

        if SERVICE_WORKER_CORE.load(Ordering::Acquire) == core_id {
            run_secondary_service_worker(core_id);
        }

        if AGENT_WORKER_CORE.load(Ordering::Acquire) == core_id {
            run_agent_worker(core_id);
        }
    }

    // LLM cross-core matvec worker — claims tiles from the global mailbox
    // whenever the primary publishes a job; spins on WFE otherwise. Never
    // returns. This is the only work a secondary does in SP1 (AMP).
    match kernel::smp::secondary_role(
        cfg!(feature = "smp-secondary-tasks"),
        core_id == 1,
        SERVICE_WORKER_CORE.load(Ordering::Acquire) == core_id,
        AGENT_WORKER_CORE.load(Ordering::Acquire) == core_id,
        kernel::llm_workers::is_assigned(core_id),
    ) {
        kernel::smp::SecondaryRole::LlmWorker => kernel::llm_workers::run_worker(core_id),
        kernel::smp::SecondaryRole::Park => { /* fall through to the wfe park loop below */ }
    }
```

(The existing `loop { arch::aarch64::wait_for_event(); }` park loop that follows is the `Park` arm's destination — leave it in place.)

- [ ] **Step 7: Confirm release-flag ordering (§3.4) — verify, document, no functional change expected**

Read `src/main.rs:48-98` (the `SECONDARY_BOOT_FLAG` / `secondary_boot_released()` / `release_secondary_boot()` handshake) and confirm: the publish path (`release_secondary_boot`) issues `dmb ishst` before AND after the `strb`, and `secondary_boot_released` issues `dmb ishld` after observing a non-zero flag via a volatile `ldrb`. This is the already-correct acquire/release pattern (the project's prior pre-MMU volatile-LDRB fix). If — and only if — it deviates from that, fix it; otherwise add a one-line comment `// SP1 §3.4: verified release/acquire ordering` above `release_secondary_boot` and make no other change. Document the finding in the task report (which path you confirmed, and that no functional change was needed if so).

- [ ] **Step 8: Build both feature configs**

Run: `cargo check 2>&1 | tail -1`
Expected: `Finished` (default — feature OFF).

Run: `cargo check --features smp-secondary-tasks 2>&1 | tail -1`
Expected: `Finished` (feature ON — the gated block compiles).

Run: `cargo check --features soc-rk3588 2>&1 | tail -1`
Expected: `Finished` (the real-silicon profile still builds with the feature off).

- [ ] **Step 9: Run host tests**

Run: `cargo test-host 2>&1 | tail -5`
Expected: all tests pass, including the two new `secondary_role` tests.

- [ ] **Step 10: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/kernel/smp.rs   # format ONLY the new file
git add src/kernel/smp.rs src/kernel/mod.rs Cargo.toml src/main.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
feat(smp): SP1 AMP role gating — secondaries run mailbox-only or park

Gate the single-core-only secondary roles (boot video, cooperative
service/agent schedulers) behind an off-by-default `smp-secondary-tasks`
feature. With it off, a released secondary runs ONLY the lock-free
llm_workers mailbox or parks in wfe — the AMP model that removes the
on-silicon 0x10FFFF cross-core corruption crash by construction.

Pure role decision in src/kernel/smp.rs (host-tested). Confirmed the
SECONDARY_BOOT_FLAG release/acquire ordering (§3.4). HARDWARE-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

NOTE: `src/main.rs` is intentionally staged here BY PATH. Do NOT `git add` the user's other dirty files (`scripts/prepare_board_images.sh`, `src/drivers/usb_xhci.rs`, `src/drivers/vga.rs`, `src/drivers/vop2_rk3588.rs`). Do NOT run a tree-wide `cargo fmt`. If `git status` shows those four still modified after the commit, that is correct — leave them.

---

### Task 2: IRQ-safe UART TX critical section (bounds hold time → force-unlock never fires)

The garble mechanism is the 1M-spin **force-unlock** in `lock_tx`: under sustained multi-core contention a waiter force-breaks the lock mid-write and shreds output. Task 1 already removes the contention source (silent secondaries), but this task closes the mechanism directly: mask interrupts for the duration of the TX critical section so the holder cannot be preempted, keeping hold time bounded (a handful of MMIO stores) so the force-unlock branch becomes unreachable in normal operation. The existing panic-dump bypass (`begin_panic_uart` / `PANIC_UART_OWNER`) and same-core re-entrancy (`UART_TX_OWNER` / `UART_TX_RECURSION`) are retained unchanged. This is hardware-coupled (MMIO + DAIF); the gate is `cargo check` + on-device (Task 4), no synthetic host test (mirrors the BL31 plan's treatment of hardware-only code).

**Files:**
- Modify: `src/drivers/uart.rs` (add `UART_TX_SAVED_DAIF` static; mask in the outermost `lock_tx` acquire; restore in the outermost `unlock_tx` release and on the panic-race re-entry)

**Interfaces:**
- Consumes: `crate::arch::aarch64::save_and_disable_interrupts() -> u64` and `crate::arch::aarch64::restore_daif(daif: u64)` (the exact pattern used in `src/kernel/allocator.rs:183-196`).
- Produces: no public API change.

- [ ] **Step 1: Add the saved-DAIF static**

In `src/drivers/uart.rs`, next to the other UART TX statics (near `static UART_TX_RECURSION: AtomicUsize = ...`), add:

```rust
/// DAIF saved by the outermost `lock_tx` acquirer on the owning core, restored
/// by the matching outermost `unlock_tx`. Masking interrupts for the TX
/// critical section keeps the lock-hold time bounded (a few MMIO stores) so a
/// holder cannot be preempted mid-write — which is what let the 1M-spin
/// force-unlock fire and garble output under multi-core contention. Only the
/// outermost (non-re-entrant) acquire writes this; re-entrant acquires leave
/// it alone.
static UART_TX_SAVED_DAIF: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
```

(If `AtomicU64` is not already imported, use the fully-qualified `core::sync::atomic::AtomicU64` as written above to avoid touching the import block.)

- [ ] **Step 2: Mask interrupts in the outermost `lock_tx` acquire**

In `lock_tx` (`src/drivers/uart.rs:332`), the same-core re-entrant early return stays as-is (it must NOT mask — interrupts are already masked by the outermost acquire):

```rust
        if UART_TX_OWNER.load(Ordering::Acquire) == core_id {
            UART_TX_RECURSION.fetch_add(1, Ordering::Relaxed);
            return;
        }
```

Immediately after that block, before the `let mut spins = 0usize;` spin loop, mask interrupts on this core:

```rust
        // IRQ-safe: mask interrupts before contending for the lock so that once
        // we own it we cannot be preempted mid-write. Saved DAIF is published
        // after we win the lock (below) and restored by the outermost unlock.
        let saved_daif = crate::arch::aarch64::save_and_disable_interrupts();
```

Then, where the acquire succeeds (the existing lines after the spin loop):

```rust
        UART_TX_OWNER.store(core_id, Ordering::Release);
        UART_TX_RECURSION.store(1, Ordering::Release);
```

add immediately after them:

```rust
        UART_TX_SAVED_DAIF.store(saved_daif, Ordering::Release);
```

- [ ] **Step 3: Restore DAIF on the panic-race re-entry path**

The tail of `lock_tx` handles a panic dump that began after we passed the gate but before we won the lock — it releases and re-enters. It must restore the mask before recursing (the recursive call re-masks). Change the existing block:

```rust
        let po = PANIC_UART_OWNER.load(Ordering::Acquire);
        if po != UART_TX_NO_OWNER && po != core_id {
            UART_TX_RECURSION.store(0, Ordering::Release);
            UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
            UART_TX_LOCK.store(false, Ordering::Release);
            self.lock_tx();
        }
```

to:

```rust
        let po = PANIC_UART_OWNER.load(Ordering::Acquire);
        if po != UART_TX_NO_OWNER && po != core_id {
            UART_TX_RECURSION.store(0, Ordering::Release);
            UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
            UART_TX_LOCK.store(false, Ordering::Release);
            // Hand the bus to the panic dump: restore our mask before re-entering
            // (the recursive acquire re-masks). Without this the saved DAIF would
            // leak and interrupts would stay masked after we eventually return.
            crate::arch::aarch64::restore_daif(saved_daif);
            self.lock_tx();
            return;
        }
```

(The added `return` is safe: the recursive `self.lock_tx()` performs the full acquire including re-masking and publishing a fresh `UART_TX_SAVED_DAIF`; there is no further work after this block in `lock_tx`.)

- [ ] **Step 4: Restore DAIF in the outermost `unlock_tx`**

In `unlock_tx` (`src/drivers/uart.rs:398`), the re-entrant depth>1 path stays as-is (does not restore). At the outermost release — where it currently stores recursion 0 and releases the lock — load and restore the saved DAIF as the LAST step (after the lock is released, mirroring `allocator.rs` release order). Locate the outermost-release tail (the lines that set `UART_TX_RECURSION` to 0, clear `UART_TX_OWNER`, and store `UART_TX_LOCK` false) and ensure the restore happens after the lock store:

```rust
        // outermost release (after the depth>1 early-return above)
        let saved_daif = UART_TX_SAVED_DAIF.load(Ordering::Acquire);
        UART_TX_RECURSION.store(0, Ordering::Release);
        UART_TX_OWNER.store(UART_TX_NO_OWNER, Ordering::Release);
        UART_TX_LOCK.store(false, Ordering::Release);
        crate::arch::aarch64::restore_daif(saved_daif);
```

Read the current `unlock_tx` body first and adapt these stores to its exact existing statements (the variable/order of the three stores may already be present — add the `saved_daif` load before them and the `restore_daif` after them; do not duplicate stores). Do NOT change the panic-owner guard at the top of `unlock_tx` (`if UART_TX_OWNER.load(...) != core_id { return; }`).

- [ ] **Step 5: Verify `restore_daif` exists and is the right name**

Run: `grep -n "pub fn restore_daif\|pub fn save_and_disable_interrupts" src/arch/aarch64.rs`
Expected: both functions present. (`save_and_disable_interrupts` is confirmed at `src/arch/aarch64.rs:96`; confirm `restore_daif` — it is the counterpart used in `src/kernel/allocator.rs:196`. If the counterpart is named differently, use the exact name from `allocator.rs:196`.)

- [ ] **Step 6: Build (default + real-silicon profile)**

Run: `cargo check 2>&1 | tail -1`
Expected: `Finished`.

Run: `cargo check --features soc-rk3588 2>&1 | tail -1`
Expected: `Finished`.

- [ ] **Step 7: Run host tests (no regression)**

Run: `cargo test-host 2>&1 | tail -5`
Expected: all tests pass (UART code is not host-mounted; this confirms no build/regression).

- [ ] **Step 8: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/uart.rs
git add src/drivers/uart.rs
git commit -m "$(cat <<'EOF'
fix(uart): IRQ-safe TX critical section so force-unlock never fires

Mask interrupts for the duration of the UART TX critical section
(save_and_disable_interrupts on the outermost acquire, restore on the
outermost release, and on the panic-race re-entry). A holder can no
longer be preempted mid-write, so lock-hold time stays bounded and the
1M-spin force-unlock — the multi-core garble mechanism — becomes
unreachable in normal operation. Panic-dump bypass and same-core
re-entrancy are unchanged. HARDWARE-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

NOTE: `src/drivers/uart.rs` is NOT in the user's dirty-file list, so staging it by path is clean. Still do not run a tree-wide `cargo fmt`.

---

### Task 3: Right-size secondary boot stacks 512 KiB → 1 MiB (insurance)

Insurance against spec §6 risk 1 (the crash could be a pure 512 KiB secondary stack overflow independent of roles). Bump each secondary's slot to 1 MiB and grow the `.boot_stack` reservation accordingly, keeping core 0 at 4 MiB and the layout non-overlapping. The numeric layout is mirrored into a host-testable constant module so the arithmetic is checked and documented; the asm/linker values must match it.

**Files:**
- Create: `src/kernel/boot_stack_layout.rs` (documented layout constants + host test seam)
- Modify: `src/boot.S:228-231` (secondary SP stride 512 KiB → 1 MiB) and `src/boot.S:55` (`.space 8388608` → `.space 12582912`) and the layout comment block `src/boot.S:44-51`
- Modify: `src/kernel/mod.rs` (declare `pub mod boot_stack_layout;`)
- Test: `tests/kernel_unit_tests.rs` (mount the constants, assert the arithmetic)

**Interfaces:**
- Produces (in `src/kernel/boot_stack_layout.rs`):
  - `pub const SECONDARY_STACK_BYTES: usize = 1 << 20;` (1 MiB)
  - `pub const PRIMARY_STACK_BYTES: usize = 4 << 20;` (4 MiB)
  - `pub const SECONDARY_SLOTS: usize = 8;` (cores 1..=7 + one unused, matching the boot.S `__boot_stack_end` top-of-region core-0 SP)
  - `pub const BOOT_STACK_TOTAL_BYTES: usize = SECONDARY_SLOTS * SECONDARY_STACK_BYTES + PRIMARY_STACK_BYTES;`

- [ ] **Step 1: Write the failing test**

Add to `tests/kernel_unit_tests.rs`:

```rust
#[path = "../src/kernel/boot_stack_layout.rs"]
mod boot_stack_layout_under_test;

#[test]
fn boot_stack_layout_matches_boot_s() {
    use boot_stack_layout_under_test as bsl;
    // Mirrors src/boot.S: secondaries 1 MiB each, 8 reserved slots
    // (cores 1..=7 + one unused so core 0's SP = __boot_stack_end), core 0 4 MiB.
    assert_eq!(bsl::SECONDARY_STACK_BYTES, 0x100000, "secondary stride = 1 MiB");
    assert_eq!(bsl::PRIMARY_STACK_BYTES, 0x400000, "core 0 = 4 MiB");
    assert_eq!(bsl::SECONDARY_SLOTS, 8);
    // Total reservation = .space in boot.S = 12 MiB = 0xC00000 = 12582912.
    assert_eq!(bsl::BOOT_STACK_TOTAL_BYTES, 0xC00000);
    assert_eq!(bsl::BOOT_STACK_TOTAL_BYTES, 12582912);
    // No-overlap sanity: the top secondary SP (core 7 = start + 7 MiB) sits
    // below the core-0 region base (start + 8 MiB).
    assert!(7 * bsl::SECONDARY_STACK_BYTES <= bsl::SECONDARY_SLOTS * bsl::SECONDARY_STACK_BYTES);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host boot_stack_layout`
Expected: FAIL — module/consts do not exist.

- [ ] **Step 3: Create the constants module**

Create `src/kernel/boot_stack_layout.rs`:

```rust
//! Boot-stack layout constants — the single documented mirror of the
//! `.boot_stack` reservation and per-core SP arithmetic in `src/boot.S`.
//! Host-testable so the arithmetic is checked; the asm/linker values MUST
//! match these. Crate-free / no MMIO.
//!
//! Layout (matches src/boot.S `.Lsecondary_cpu` and `.Lprimary_cpu`):
//!   secondary core N (N>=1): slot [start+(N-1)*1MiB, start+N*1MiB), SP grows
//!     down from start + N*1MiB.
//!   core 0: SP = __boot_stack_end (top); region [start+8MiB, start+12MiB) = 4MiB.
//! 8 secondary slots are reserved (cores 1..=7 + one unused) so core 0's SP at
//! __boot_stack_end leaves a clean 4 MiB above the secondary region.

/// Per-secondary boot stack (was 512 KiB in SP0; 1 MiB in SP1).
pub const SECONDARY_STACK_BYTES: usize = 1 << 20; // 1 MiB
/// Core 0 (primary) boot stack.
pub const PRIMARY_STACK_BYTES: usize = 4 << 20; // 4 MiB
/// Reserved secondary slots (cores 1..=7 + one unused).
pub const SECONDARY_SLOTS: usize = 8;
/// Total `.boot_stack` reservation = the `.space` directive in src/boot.S.
pub const BOOT_STACK_TOTAL_BYTES: usize =
    SECONDARY_SLOTS * SECONDARY_STACK_BYTES + PRIMARY_STACK_BYTES;
```

Declare it in `src/kernel/mod.rs`:

```rust
pub mod boot_stack_layout;
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host boot_stack_layout`
Expected: PASS.

- [ ] **Step 5: Update `src/boot.S` secondary SP stride**

In `.Lsecondary_cpu` (`src/boot.S:228-231`), change the stack-size literal from 512 KiB to 1 MiB:

```asm
    ldr x1, =__boot_stack_start
    movz x2, #0x10, lsl #16   // 1 MiB (0x100000) stack size per secondary core (SP1)
    mul x2, x0, x2            // Offset = CoreID * 1 MiB  (top of slot CoreID-1)
    add x1, x1, x2            // SP = __boot_stack_start + CoreID * 1 MiB
    mov sp, x1
```

(`#0x10 lsl #16` = `0x10 << 16` = `0x100000` = 1 MiB; the prior value was `#0x8 lsl #16` = `0x80000` = 512 KiB.)

- [ ] **Step 6: Grow the `.space` reservation and update the layout comment**

In `src/boot.S`, change `.space 8388608` (`src/boot.S:55`) to:

```asm
    .space 12582912          // 12 MiB: 8 secondary slots * 1 MiB + core 0 4 MiB (SP1)
```

Update the layout comment block (`src/boot.S:44-51`) to reflect 1 MiB strides:

```asm
    // Layout (total 12 MiB, SP1):
    //   [start + 0*1M  .. start + 1*1M)  → Core 1 stack (1 MiB)
    //   [start + 1*1M  .. start + 2*1M)  → Core 2 stack (1 MiB)
    //   ...
    //   [start + 6*1M  .. start + 7*1M)  → Core 7 stack (1 MiB)
    //   [start + 7*1M  .. start + 8*1M)  → unused slot
    //   [start + 8*1M  .. start + 12*1M) → Core 0 stack (4 MiB, SP = __boot_stack_end)
    // Secondary cores get 1 MiB each (SP1: insurance against stack overflow on
    // the gated AMP mailbox/park path). Core 0 gets 4 MiB (deep Python/GUI).
    // No two cores' stacks overlap.
```

- [ ] **Step 7: Confirm the linker auto-adjusts (no `.boot_stack` size hardcoded in the linker)**

Run: `grep -n "boot_stack\|__heap_start\|0x800000\|8388608\|12582912" linker_rk3588.ld linker.ld`
Expected: `.boot_stack (NOLOAD)` is a `*(.boot_stack)` collector with NO hardcoded size, and `__heap_start = .` follows it — so growing `.space` in boot.S pushes `__heap_start` up automatically. (Confirmed for `linker_rk3588.ld`; verify `linker.ld` too if the QEMU build uses it.) If any linker hardcodes the 8 MiB stack size, update it to 12 MiB; otherwise no linker change is needed. Note the finding in the task report.

- [ ] **Step 8: Build (default + real-silicon profile) and host tests**

Run: `cargo check 2>&1 | tail -1` → `Finished`
Run: `cargo check --features soc-rk3588 2>&1 | tail -1` → `Finished`
Run: `cargo test-host 2>&1 | tail -5` → all pass (incl. `boot_stack_layout_matches_boot_s`).

- [ ] **Step 9: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/kernel/boot_stack_layout.rs
git add src/boot.S src/kernel/boot_stack_layout.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
feat(smp): SP1 bump secondary boot stacks 512 KiB -> 1 MiB

Insurance against the 0x10FFFF crash being a pure secondary stack
overflow (spec risk 1). Secondary SP stride 0x80000 -> 0x100000 and the
.boot_stack reservation 8 MiB -> 12 MiB (8 secondary slots * 1 MiB +
core 0 4 MiB), non-overlapping. Layout mirrored in a host-tested
constants module. HARDWARE-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

(`src/boot.S` is NOT in the user's dirty-file list — clean to stage by path.)

---

### Task 4: On-device validation (Orange Pi 5B, BL31 image) — the acceptance gate

SP1 is HARDWARE-UNVERIFIED until this passes. This task is operator-driven (build + flash + boot-test on real silicon); there is no host substitute.

**Files:** none (build + flash + observe).

- [ ] **Step 1: Build the BL31 SMP image with SP1 changes**

Run: `make image-orangepi-5b-bl31` (the BL31 multicore image; `smp-secondary-tasks` stays OFF — do NOT enable it).
Expected: image builds, e.g. `.state/rk3588-boot/nexusai-5b-bl31.img`.

- [ ] **Step 2: Flash**

Run (operator, with the SD device): `make flash-skeleton SKEL_DISK=/dev/rdiskN SKEL_IMG=.state/rk3588-boot/nexusai-5b-bl31.img`
Expected: flash completes.

- [ ] **Step 3: Boot and observe UART2 @ 1.5M**

Watch the serial console and confirm the DoD (spec §5 / §9):
- `NOTICE: BL31 v2.12.0` then kernel boot.
- `psci cpu_on success for core 1` … `7` (all 8 cores up).
- **No `0x10FFFF` crash** (no PC-alignment fault / EC=0x22 to `0x10FFFF`).
- **UART output is clean (un-garbled)** and the CLI prompt is responsive.
- Secondaries up and parked / mailbox-ready (cores 4-7).

- [ ] **Step 4: DoD gate — if the crash persists, STOP and pin it**

Per spec §4: if the `0x10FFFF` crash still occurs after SP1, do NOT paper over it — STOP and pin the exact cause (instrument secondary entry / SP, add a stack canary at `__boot_stack_start`, check the stack-guard fault). Do not declare SP1 done. If the boot is clean, SP1 is complete.

- [ ] **Step 5: Record the result in memory**

Update the project memory (`memory/rk3588_smp_bl31_2026_06_19.md`) with the on-silicon SP1 boot result (clean vs. residual crash), so the next session has ground truth.

---

## Self-Review

**Spec coverage:**
- §3.1 (gate secondary roles behind `smp-secondary-tasks`, off) → Task 1 ✅
- §3.2 (IRQ-safe console lock + fault-path bypass) → Task 2 ✅ (panic bypass already present and retained; IRQ-mask added to bound hold time so the force-unlock never fires)
- §3.3 (512 KiB → 1 MiB secondary stacks + reservation) → Task 3 ✅
- §3.4 (release-flag ordering — verify, not assume) → Task 1 Step 7 ✅
- §3.5 (GC: no change, covered by invariant) → enforced by Task 1's gating; no code needed ✅
- §4 (crash-handling stance: pin if persists) → Task 4 Step 4 ✅
- §5 host-testable items (UART lock logic; stack-layout constants) → stack constants host-tested (Task 3); the role decision host-tested (Task 1). The UART lock is MMIO/DAIF-coupled (not host-mountable) — gated by `cargo check` + on-device, matching the BL31 plan's treatment of hardware-only code. Documented honestly in Task 2.
- §5 build gates (both feature configs build; `cargo test-host` green) → Task 1 Step 8/9, Task 2 Step 6/7, Task 3 Step 8 ✅
- §5/§9 on-device DoD → Task 4 ✅

**Placeholder scan:** No TBD/TODO; every code step shows the actual code. Task 1 Step 7 and Task 2 Step 4 / Step 5 and Task 3 Step 7 instruct reading the exact current body before editing (the surrounding code was quoted from source) — these are verification-against-source steps, not placeholders.

**Type consistency:** `SecondaryRole { LlmWorker, Park }` and `secondary_role(bool,bool,bool,bool,bool) -> SecondaryRole` are used identically in `smp.rs`, the test, and the `kmain_secondary` call site. `boot_stack_layout` consts (`SECONDARY_STACK_BYTES`, `PRIMARY_STACK_BYTES`, `SECONDARY_SLOTS`, `BOOT_STACK_TOTAL_BYTES`) match between the module, the test, and the boot.S values (1 MiB stride = `0x100000`; total 12 MiB = `12582912`). `save_and_disable_interrupts` / `restore_daif` match the `allocator.rs:183-196` pattern (Task 2 Step 5 verifies the exact `restore_daif` name).
