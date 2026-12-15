# RFC 0001 — EL0 Process Dispatch

**Status:** Accepted — **Option A** (monolithic all-EL1), decided 2026-08-13
**Author:** platform-engineering (analysis by Kimi Code agent, 2026-08-13)
**Reviewers:** @platform-engineering @security-engineering @compliance
**Created:** 2026-08-13
**Last updated:** 2026-08-13
**Supersedes:** —

## Summary

The kernel contains substantial, deliberately-built EL0 scaffolding — a
process table with per-process TTBR0 (`src/kernel/process.rs`),
`ProcessPageTable` with correct AP/UXN hygiene (`src/kernel/vm.rs`),
lower-EL SVC/IRQ exception entries (`src/boot.S:782-957`), `uaccess`
copy primitives, an ELF loader, and spawn/exit/kill/wait syscalls — but
**no process has ever executed one instruction**: nothing creates the
first process and nothing `eret`s into EL0. This RFC frames the pending
decision: enable EL0 process dispatch, or formally keep the monolithic
all-EL1 model and freeze/remove the scaffolding.

## Motivation

Today every workload — including the sandboxed MicroPython VM and any
generated script — runs at EL1 with full kernel privilege
(`SECURITY.md:92` states this explicitly; `docs/compliance/
IEC62304_SOFTWARE_CLASSIFICATION.md:133` flags the absence of
MMU-enforced isolation between, e.g., the Wi-Fi stack and the DICOM
parser). The agent control plane now *generates and executes code* on
device (workflow/script synthesis), which is the strongest argument for
a real privilege boundary: a bug in generated Python that escapes the VM
sandbox today is a kernel compromise; with EL0 dispatch it is a process
kill.

The cost of not deciding is also real: the half-built EL0 path imposes
ongoing maintenance (every syscall audit must consider both regimes of
`user_ptr_acceptable`), and reviewers cannot tell whether the
scaffolding is load-bearing or dead.

## Current-state inventory (verified 2026-08-13)

What exists and works on paper:

- Process table, 16 slots, trap-frame-shaped `SavedRegisters`
  (`src/kernel/process.rs:8,41-87`); `spawn()` hardcodes
  `spsr_el1 = SPSR_EL0T` (`process.rs:307`).
- Per-process page tables copying kernel L1 entries (EL1-only AP) with
  EL0 RW/RO user mappings (`src/kernel/vm.rs:1035-1127`);
  `USER_VA_START = 0x1_0000_0000`, 39-bit T0SZ (`vm.rs:55,298-304`).
- Lower-EL SVC and IRQ entries build/restore full trap frames and
  `eret` (`src/boot.S:782-840, 905-957`).
- `uaccess::copy_from_user/copy_to_user` with TTBR0 walk
  (`src/kernel/uaccess.rs`) — used at exactly 3 sites
  (`src/kernel/syscall.rs:1989,2027,2108`).
- Fail-closed two-regime pointer gate (`syscall.rs:157-194`), host-test
  mirrored (`tests/kernel_unit_tests.rs:23370-23457`).
- ELF loader (`src/kernel/elf.rs:99-220`) — zero callers.
- `sys_spawn`/`exit`/`kill`/`wait` (`syscall.rs` SVC 40-43) — zero SVC
  issuers exist anywhere in the tree; MicroPython uses direct EL1 FFI.

What is missing (sizes estimated):

| # | Work item | Size |
|---|-----------|------|
| 1 | First-dispatch path: synthesize/load trap frame and `eret` to EL0 (`main.rs:3596-3613` currently only switches TTBR0) | Medium |
| 2 | Context save/restore wiring for preemption (`save_current_context` has zero callers; IRQ handler never touches the process table) | Medium |
| 3 | **uaccess migration of ~40-50 syscall handlers** (3 of ~53 done) — named in-tree as *the* prerequisite (`syscall.rs:154`) | Large |
| 4 | First-process creation: kernel-side init spawn, wire up dead `elf::load_elf`, allocate user stacks (`user_stack_base/size` never set) | Medium |
| 5 | TLB hygiene: `switch_ttbr0` is this-core-only, no ASIDs (`vm.rs:29-33`; `docs/CODE_REVIEW_REPORT.md:345`) | Medium |
| 6 | PAN enablement + data-abort fixups for in-flight uaccess copies (`uaccess.rs:29-41`) | Medium |
| 7 | Lower-EL fault handling: route EL0 data-abort/undefined-insn to process kill | Small-Medium |
| 8 | QEMU expect-test: spawn EL0 process, syscall, exit | Medium |

## Decision (2026-08-13)

**Option A — keep monolithic EL1 — is accepted for the current release
line.** Rationale:

- No product requirement needs general userspace; the only workload that
  justifies a privilege boundary (on-device generated scripts) is today
  contained by the MicroPython sandbox, and that containment is where
  hardening effort should go first.
- Option B's partial boundary was rejected on security grounds: an
  EL0-reachable syscall subset surrounded by ~40 unmigrated
  range-check-only handlers is a boundary that looks enforced but is
  not — false confidence on exactly the attack surface that matters.
- Option C is weeks of work across the entire syscall surface and
  forces IEC 62304 re-classification with no customer pull.

Consequences:

1. The EL0 scaffolding (`process.rs` spawn/table, `ProcessPageTable`,
   `elf.rs`, SVC 40-43, lower-EL entries in `boot.S`) stays in-tree as
   **inert design inventory** — it has no callers and is not dead-code
   deleted, so a future revisit does not start from zero. Any change
   that would give it a caller requires reopening this RFC.
2. The threat model's "all code runs at EL1" posture
   (`SECURITY.md:92`) is hereby a deliberate design decision, not a
   known-limitation placeholder.
3. The ~53-site uaccess migration is retained as independent
   defense-in-depth backlog — worth doing even without EL0, because it
   hardens the syscall boundary against the confused-deputy class
   regardless of which EL the caller runs at.

**Revisit triggers** (any one reopens this RFC toward Option B):

- Generated-code execution becomes a customer-facing feature with
  real-world prompts (not operator-driven console use).
- A MicroPython sandbox escape is demonstrated or reported.
- A third-party app/dynamic-loading requirement lands on the roadmap.

## Options

### Option A — Keep monolithic EL1 (recommended for the current release line)

Formally decide that all code runs at EL1, update the threat model and
IEC 62304 classification to say so *deliberately* rather than as a
limitation, and either freeze the EL0 scaffolding behind a
`process-el0` Cargo feature (compiled out by default) or remove it.

- Pros: zero new attack surface on the syscall boundary; no TLB/PAN/
  shootdown work; the compliance story stays "no untrusted code
  execution" (SECURITY.md:92); effort redirected to the MicroPython
  sandbox, which is where untrusted-ish code actually runs today.
- Cons: generated-code execution keeps full kernel privilege behind
  only the VM sandbox; the scaffolding rots further; a later reversal
  costs more than it would today.

### Option B — Minimal EL0 for generated scripts only

Do work items 1, 2, 4, 7, 8 plus *only* the syscall subset a script
process needs (console I/O, FS read/write, exit) through uaccess —
roughly 8-12 sites, not 53 — and dispatch generated-script execution
( MicroPython ) into a single EL0 process. Everything else stays EL1.

- Pros: contains the blast radius of exactly the workload that justifies
  EL0; defers the full 53-site migration; feature-flaggable
  (`process-el0`) with EL1 fallback preserving today's behavior.
- Cons: partial boundary invites assumptions the rest of the syscall
  surface does not uphold — any syscall reachable from EL0 that still
  uses `validate_user_ptr` alone is a range check, not a page walk
  (`syscall.rs:150-155`), so the reachable-from-EL0 set must be
  allowlisted explicitly, not "everything minus nothing"; two execution
  regimes to test forever.

### Option C — Full EL0 userspace

All items 1-8: complete uaccess migration, ASIDs + shootdowns, PAN,
preemptive scheduling of EL0 processes, ELF-loaded init.

- Pros: real process isolation; the syscall boundary becomes uniformly
  enforced; foundation for third-party apps.
- Cons: the largest single kernel project on the books (weeks, not
  days); touches the security-critical syscall surface everywhere;
  invalidates parts of the current IEC 62304 classification and requires
  threat-model and UCF updates; no product requirement currently demands
  general userspace.

## UCF / risk register impact

- Controls touched: SOC 2 CC6/CC7 (privilege boundary, change
  management), IEC 62304 §5 (architecture/classification), ISO 27001
  access-control isolation controls.
- Risks touched: syscall confused-deputy class (Group G);
  `syscall.rs:145-148` documents the low-VA identity-map alias that any
  EL0 enablement must keep fail-closed.
- Option A adds no controls. Options B/C introduce new risks (EL0→EL1
  escalation via unmigrated syscall sites) that must be registered
  before implementation starts.

## Patient-safety impact (ISO 14971)

- Option A: no new hazards; generated-code escape remains mitigated by
  the MicroPython sandbox alone (single layer — document as residual
  risk).
- Options B/C: mitigate the sandbox-escape hazard class; introduce a
  transitional hazard (partially-enforced boundary) that must be
  controlled by the EL0-reachable syscall allowlist and its tests.

## Alternatives considered

- **Status quo drift** (no decision): rejected — the scaffolding keeps
  costing review effort and its safety invariants may silently rot.
- **Hardware-enforced partitioning via a second VM** (EL2 hypervisor):
  rejected for this release line — larger than Option C.

## Migration / rollout plan (if Option B is chosen)

1. `process-el0` Cargo feature, default off; all new code behind it.
2. Kernel-side init spawn + first-dispatch `eret`; QEMU expect-test
   green before any real workload moves.
3. Explicit EL0-reachable syscall allowlist, enforced in the SVC
   dispatcher, every entry uaccess-migrated.
4. Move generated-script MicroPython execution into the EL0 process;
   keep EL1 in-VM FFI as the non-feature fallback.
5. Rollback = ship with the feature off; no on-disk format changes.

## Open questions

- Does the product roadmap require general third-party userspace
  (Option C) or is containing generated scripts (Option B) sufficient?
- Is the 53-site uaccess migration worth doing *regardless* of the EL0
  decision, as defense-in-depth on the syscall boundary?
- Who owns the IEC 62304 re-classification if B/C is adopted?
