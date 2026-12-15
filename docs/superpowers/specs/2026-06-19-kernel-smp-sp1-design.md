# Kernel SMP-safety SP1 — AMP foundation + crash fix + stable boot

- **Date:** 2026-06-19
- **Status:** Design approved; ready for implementation plan
- **Target:** RK3588 / Orange Pi 5B, the bare-metal AArch64 kernel, booting via the
  skeleton → resident BL31 → kernel (see `2026-06-19-rk3588-bl31-smp-design.md`).
- **Goal:** With all 8 cores now booting (BL31 PSCI `cpu_on` works), make the
  system **boot stably with the secondaries up** by adopting an asymmetric-MP
  (AMP) model — the control plane stays on the boot CPU, secondaries run only as
  lock-free compute workers — and fix the on-silicon crash + UART corruption.
  This is **stage 1 of 3** of the broader "make the kernel SMP-safe" effort.

---

## 1. Motivation (on-silicon evidence)

After the BL31 handoff fix, the board boots all 8 cores
(`psci cpu_on success for core 1..7`), but then:
- A core takes a **PC-alignment fault returning to `0x10FFFF`** (ESR EC=0x22, a
  clobbered return address) during the primary's USB active-probe.
- The **UART output garbles** (8 cores contend the TX lock, whose 1M-spin
  force-unlock corrupts mid-write).

Root cause (from the SMP-landscape map): the kernel is single-core-designed
(cooperative scheduler, single-threaded MicroPython interpreter+GC, ~a dozen
unprotected `static mut`), yet `kmain_secondary` **releases secondaries into
single-core-only paths** — core 1 runs the video demo + streaming (heap + Python),
cores 2-3 run full cooperative schedulers executing MicroPython/ONNX. Concurrent
execution of those paths corrupts shared state (GC/heap metadata, scheduler queue)
and overflows the small 512 KiB secondary stacks. The heap and frame allocators
are already SMP-safe (IRQ-masked spinlocks); the `llm_workers` parallel-matvec
**mailbox is already lock-free and SMP-safe**.

---

## 2. Approach — AMP (control plane on boot CPU, lock-free workers), literature-grounded

SP1 does **not** make the scheduler/interpreter/statics concurrent-safe (that is
SP2/SP3). Instead it adopts the established **asymmetric-MP** model: keep all
control-plane work (scheduler, MicroPython VM+GC, drivers, alloc-heavy paths) on
the **boot CPU**, and let secondaries run **only** the already-SMP-safe lock-free
mailbox compute workers (or idle). This removes the concurrency that causes the
corruption, by construction.

This is the convergence of three battle-tested precedents (see §8):
- **AMP control/data-plane split** — OpenAMP master/remote, Xilinx Zynq
  ("Linux on one core, bare-metal workers on others"), DPDK lock-free
  ring-fed worker lcores ("PMD functions are lock-free, assumed never invoked
  in parallel on the same object; per-core private resources").
- **"Big-lock-first, refine later" on-ramp** — Linux BKL / FreeBSD Giant→SMPng.
  Keeping control on one CPU is the zero-tracking-cost form of a giant lock.
- **GIL / one-VM-per-core for the interpreter** — CPython's GIL exists to protect
  refcounts/GC; **MicroPython's RP2040 dual-core port runs GIL-off but enforces
  exactly one VM per core / no shared interpreter state** — the on-the-nose
  precedent for our MicroPython-on-AArch64 stack.

**Enforced SP1 invariant (write it down, not aspirational):**
> No secondary core may touch the MicroPython interpreter/GC, the cooperative
> scheduler's shared state, or any non-SMP-safe `static mut`. Secondaries run
> ONLY the lock-free `llm_workers` mailbox or idle in `wfe`.

---

## 3. The changes

### 3.1 Gate secondary roles → mailbox-only or park
In `kmain_secondary` (`src/main.rs` ~1297-1323), the post-release role dispatch
currently calls: core 1 → `video::play_demo()` + `demo_stream_worker_loop()`;
cores 2-3 → `run_secondary_service_worker` / `run_agent_worker` (cooperative
scheduler running Python/ONNX). **Gate all three behind a new
`smp-secondary-tasks` Cargo feature, OFF by default.** With the feature off, a
released secondary runs only:
```
if llm_workers::is_assigned(core_id) { llm_workers::run_worker(core_id) }  // lock-free mailbox
else { loop { wait_for_event() } }                                         // park
```
(`llm_workers::run_worker` and the mailbox dispatch are unchanged — already
SMP-safe.) The video/service/agent role code is retained but compiled out in SP1;
SP2 re-enables it once per-core interpreter state + scheduler-queue locking land.

### 3.2 IRQ-safe console lock + fault-path bypass
Replace the UART TX lock's plain-CAS + 1M-spin **force-unlock** (the garble
source) with the allocator pattern: a `save_and_disable_interrupts()` +
spinlock acquire/release around the TX critical section, so multi-core output
**serializes cleanly** instead of interleaving. CRITICAL refinement from the
printk literature: the **fault/trap/panic path must use a try-lock, not a
blocking acquire** — if the lock is already held (or a panic is in progress),
skip locking and write directly (accept interleaving) rather than deadlock when a
trap handler logs while the lock is held. Add a `PANIC_IN_PROGRESS` bypass flag.
Keep secondary boot chatter minimal (the existing single-byte `s` breadcrumb).
(`src/drivers/uart.rs` ~101-161, ~375.)

### 3.3 Right-size secondary stacks
Bump per-secondary boot stack from **512 KiB → 1 MiB** (`src/boot.S` ~229 +
the RK3588 linker script `.boot_stack` region). Verify the enlarged `.boot_stack`
still clears the heap (`__heap_start` ~0x4DA2000) and BL31's secure reserve
(`0x0–0x110000`). Per-CPU larger stacks are standard for bare-metal (no separate
IRQ stack / no MMU guard page yet).

### 3.4 Secondary release-flag memory ordering (verify, not assume)
The `SECONDARY_BOOT_FLAG` / `secondary_boot_released()` handshake
(`src/main.rs` ~48-98) must use correct acquire/release (or a barrier + the
volatile-LDRB fix already applied for the pre-MMU case). This is a first-class
SP1 correctness item — secondary bring-up's classic sharp edge (the project has
hit it before). Confirm the release path publishes after all primary setup and
the secondaries observe it with acquire ordering.

### 3.5 GC: no change (covered by the invariant)
With Python gated off secondaries (§3.1), only the boot CPU touches the
MicroPython GC/heap → no concurrent access → no GC mutex needed in SP1. The GC
lock / per-core VM is **SP2** (and SP2 should prefer per-core VM instances,
PEP-684 style, over a coarse interpreter GIL). The spec records this dependency.

---

## 4. Crash-handling stance (honesty)

SP1 removes the **cause class** of the `0x10FFFF` crash (concurrent execution of
non-SMP-safe paths on secondaries) rather than first pinning the exact corrupted
byte — pinning it precisely needs slow on-hardware instrumentation, and the
gating + stack bump should make it vanish. **DoD gate:** if the crash persists
after §3 lands, STOP and pin it (instrument secondary entry/stack, add a stack
canary/guard) before declaring SP1 done — do not paper over it.

---

## 5. Testing & DoD

- **Host-testable (cargo test-host):** the UART lock state machine
  (acquire/release/try-lock-bypass logic as pure functions) and the
  stack-size/layout constants (assert `.boot_stack` end < `__heap_start` and the
  per-core stride). SMP behavior itself is hardware-only.
- **Build gates:** `cargo check` (default + the BL31 image features),
  `cargo test-host` green; the `smp-secondary-tasks` feature compiles both on and
  off.
- **On-device DoD (Orange Pi 5B, BL31 image):**
  - Boots stably to the CLI; `psci cpu_on success for core 1..7`.
  - **No `0x10FFFF` crash.**
  - **UART output is clean (un-garbled)** and the CLI prompt is responsive.
  - Secondaries are up + parked/mailbox-ready (cores 4-7); the lock-free
    parallel-matvec still dispatches correctly when exercised (the LLM speedup
    materializes when `llm-runtime` is enabled — out of scope to enable here).

---

## 6. Risks

1. The crash might be a **pure 512 KiB stack overflow** independent of roles — the
   §3.3 bump covers it; the §4 "pin if persists" gate catches any residue.
2. The IRQ-safe console lock must **not deadlock in the fault path** — mitigated by
   the try-lock/`PANIC_IN_PROGRESS` bypass (§3.2). Get this exactly right; it bites
   even in pure AMP.
3. Gating roles off secondaries **removes the boot video demo + secondary
   scheduler tasks** until SP2 — accepted (cores up + parked is the SP1 goal).
4. HARDWARE-UNVERIFIED until booted on the 5B.
5. **Organizational (from BKL history):** SP1 is so effective that SP2/SP3 may
   stall. Mitigation: this spec records the enforced invariant (§2) and the
   per-CPU-vs-lock decision rule, and SP2/SP3 are committed follow-ups, not
   someday-maybe.

---

## 7. Scope boundaries

**In SP1:** role gating behind `smp-secondary-tasks` (off); IRQ-safe console lock
+ fault-path try-lock bypass; 1 MiB secondary stacks; release-flag ordering
verification; on-device stable-boot validation. The invariant (§2) documented.

**Deferred — SP2:** per-core MicroPython VM/state (PEP-684-style one-VM-per-core
preferred over a coarse GIL), ONNX model-cache locking, scheduler shared-queue
locking → re-enable the gated secondary roles. **SP3:** audit + per-CPU/lock the
remaining shared statics (GLES ctx, RBAC, DNS, gRPC, sandbox state…), using the
rule: per-CPU where each core owns its copy (no lock); a lock only where remote
write/cross-core sync is needed.

---

## 8. References (studied, not guessed)

- AMP control/data-plane: OpenAMP overview (openamp.readthedocs.io); Xilinx Zynq
  OpenAMP wiki; DPDK Poll-Mode-Driver guide (lock-free per-core workers).
- Big-lock-first on-ramp: kernelnewbies BigKernelLock; LWN "The real BKL end game"
  (424657); FreeBSD SMPng Design (docs.freebsd.org arch-handbook/smp).
- Interpreter: CPython GIL / PEP 703 (free-threading), PEP 684 (per-interpreter
  GIL); MicroPython RP2040 one-VM-per-core (github discussions #11867, #10135).
- Per-CPU data: docs.kernel.org core-api/this_cpu_ops (per-CPU vs lock rule).
- Console: LWN "The perils of printk()" (705938) — per-CPU buffers + try-lock /
  deferred output to avoid fault-path deadlock; the lockless-ringbuffer rework
  (780556/825750) is the SP2/SP3 upgrade.
- Secondary bring-up/stacks: AArch64 secondary bootup (wenboshen.org); Linux
  THREAD_SIZE / per-CPU idle task.

---

## 9. Definition of Done

Host tests green (UART-lock logic + stack-layout constants); both feature configs
build; and on the Orange Pi 5B the BL31 image boots stably to a responsive CLI
with `psci cpu_on success` for cores 1-7, **no `0x10FFFF` crash, and clean UART
output** — secondaries up and parked/mailbox-ready. That delivers a stable
multicore boot (the foundation), with SP2/SP3 as the committed path to using the
cores for general concurrent work.
