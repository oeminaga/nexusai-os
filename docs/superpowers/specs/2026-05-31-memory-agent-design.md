# Memory Agent — Design Spec (Phase 1: fault side)

- **Date:** 2026-05-31
- **Status:** Approved design (revised after adversarial review), pending implementation plan
- **Scope:** Phase 1 only (memory-*fault* management). Memory-*management* (leak/pressure/GC-tuning) is Phase 2, designed-for but not built here.
- **Revision:** v2 — folds in a 4-lens adversarial review (feasibility-vs-code, completeness, consistency, safety/HIPAA). The §12 "Locked decisions" section records the resolutions.

---

## 1. Context & motivation

The OS repeatedly hits a kernel Data Abort when the console agent generates `/agent-chat.py` and it runs `import gui` (wild-pointer read, `FAR=0x3860692651000408`, during MicroPython lexing of `gui.py`). Symptom-patched 4+ times without confirmed root cause. Manual debugging established:

- the GC register/stack scan is sound (disassembly-verified — not the cause);
- the 128 MiB MicroPython GC heap is **not isolated** — `nexusai_alloc_frames` (`src/kernel/python.rs:1183`) calls the same Rust global allocator (`alloc_zeroed`) that backs the VGA framebuffers (`src/drivers/vga.rs:199`) and every kernel buffer (independently re-confirmed by codebase mapping);
- the fault is **deterministic** (identical `FAR`/data-registers across two builds with different layouts) — the wild pointer derives from invariant data, not a runtime address;
- guard-canary instrumentation showed the GC-heap **edges intact** (not an edge overrun) — leaving interior aliasing or a deterministic mis-computation.

This is the failure class a **Memory Agent** should own: detect, capture, and have the on-device AI explain it — instead of a human decoding register dumps by hand.

### Decisions locked this session
1. **Scope:** unified memory agent (faults + management); **fault side first** (this spec).
2. **Autonomy:** **observe + diagnose + explain only.** The AI is a background advisor; it never runs in the fault path and never *actuates* (no restart/compaction/throttle) in Phase 1. (It *does* do side-effectful background work — inference, persistence, audit — which is not "actuation"; see §12.)
3. **Architecture:** **Approach A** — `no_std` Rust collectors + deterministic policy + AI reasoning background job. (Python-forward options rejected: a memory monitor must not depend on the MicroPython runtime that is the prime suspect.)
4. **Alloc-overlap registry** is a first-class collector (generalization of the current bug).
5. **Hard faults:** black-box recorder. Always emit a **structured UART record** (reliable, like today's dump); *additionally* persist into a linker-reserved **`.noinit`** ring for **auto-diagnosis on next (warm) boot** when `.noinit` survival is confirmed (§12).

## 2. Goals / non-goals

**Goals (Phase 1)**
- Capture every EL1 synchronous Data Abort (EC=0x25) into a fixed-size record from the Rust exception handler, then keep the existing fail-safe halt.
- Continuously collect heap/frame/GC-heap stats, guard-canary state, and an allocation-range registry that auto-flags overlaps.
- On next boot (hard fault) or on a live soft signal (canary trip / overlap), run a **bounded** AI diagnosis (local LLM) producing {classification, ranked root-cause hypotheses, recommended next probe, confidence}; degrade to a deterministic textual summary if the LLM is unavailable or over budget.
- Persist diagnoses (idempotently) and surface them via a `memory-agent` CLI verb.

**Non-goals (Phase 1 — YAGNI)**
- No autonomous remediation / self-healing.
- No leak detection / pressure prediction / GC tuning (Phase 2).
- No EL0 (EC=0x24 lower-EL) coverage beyond recording if trivial.
- No cold-power-cycle persistence (warm-reboot survival only; otherwise the UART record is the source of truth).

## 3. Architecture

```
┌────────────────────────── Memory Agent (advisory) ──────────────────────────┐
│ COLLECTORS  (no_std Rust)                                                     │
│  • alloc registry + OVERLAP detection (spinlock, fixed 32 slots)              │
│  • heap/frame/GC-heap stats          • guard canaries (permanent edge sensors)│
│  • HARD-FAULT recorder: a Rust call inside exception_default_handler, AFTER   │
│    the prologue saves x0..x30, BEFORE the halt — writes a FaultRecord to the  │
│    .noinit ring (zero-alloc, lock-free CAS, nested-fault guarded)             │
│  • SOFT-SIGNAL recorder: collectors in NORMAL context write records on canary │
│    trip / overlap                                                             │
│                                                                               │
│ POLICY / GUARDRAILS  (deterministic)  — agent_control::AutonomyMode            │
│  advisory-only: AI may read + diagnose + persist; never actuates              │
│                                                                               │
│ AI REASONING  (bounded background job; NEVER in the fault path)               │
│  fault record → SANITIZED non-PHI prompt → local LLM (or deterministic        │
│  fallback) → structured diagnosis                                             │
│                                                                               │
│ PERSISTENCE  ai_memory (system ns, phi=false, idempotent key)  AUDIT  audit_log│
│ SURFACE      `memory-agent status|map|faults|show|diagnose|watch`              │
└───────────────────────────────────────────────────────────────────────────────┘
```

**Module:** new `src/kernel/memory_agent.rs` (registry, record types, ring, policy, diagnosis-job body, sanitizer, CLI helpers), feature `memory-agent` (default-on; gates the *code*). The **`.noinit` reservation is unconditional** (≤8 KiB; avoids dual linker scripts). A small C FFI shim is added to `micropython_port/nexusai_mp.c` for GC stats + region registration.

## 4. Components (grounded in verified anchors)

### 4.1 Hard-fault recorder — in the Rust exception handler (REVISED)
**Resolution of the "impossible boot.S insertion point" + "register capture without clobber" findings:** do **not** add an asm hook before the prologue. The EC=0x25 path already runs the full register-saving prologue (`src/boot.S:541-556`, `x0` = pointer to the saved x0..x30 frame) and lands in `exception_default_handler` (`src/kernel/interrupts.rs:101`), which already reads ESR/ELR/FAR and decodes ISS (DFSC/WnR/S1PTW/FnV/ISV). Insert the recorder there, **just before the halt loop** (`interrupts.rs:369-371`):

```rust
// inside exception_default_handler, after ESR decode, before the halt loop:
if ec == 0x25 /* or 0x24 */ {
    memory_agent::record_hard_fault(saved_regs, esr, elr, far, mpidr);
}
// ... existing UART dump (always) ... then the existing `loop { spin_loop() }`
```
- **Context (verified):** MMU **ON**, IRQs masked (DAIFSET), EL1, valid kernel stack, full register frame already saved. No pre-prologue asm, no clobber risk.
- `record_hard_fault` is **zero-alloc**, calls **no** `audit`/`ai_memory`/LLM, and is bounded.
- **Circuit breakers (mandatory):** set `far_valid = (ISV==1 && FnV==0)`; never dereference `FAR`/`ELR` (the recorder copies register *values*, it does not follow them); nested-fault guard (§7).
- The existing structured UART dump is **retained and always runs** (reliable record even if `.noinit` doesn't survive).

### 4.2 `.noinit` reset-surviving region
- `zero_bss` (`src/arch/aarch64.rs:7`, called from `src/main.rs:758`) clears only `[__bss_start,__bss_end)`. Add a page-aligned **`.noinit (NOLOAD)`** section *after* `.bss` with `__noinit_start/__noinit_end` in **both** linker scripts (precedent: `.boot_stack (NOLOAD)`). Reserved **unconditionally** (~8 KiB). Exact patch (both `linker.ld` after :44 and `linker_rk3588.ld` after :43):
  ```ld
  . = ALIGN(4096);
  __noinit_start = .;
  .noinit (NOLOAD) : { KEEP(*(.noinit*)) }
  . = __noinit_start + 0x2000;   /* 8 KiB */
  __noinit_end = .;
  ```
- Rust ring is a `#[link_section = ".noinit"]` static.
- **Survival is warm-reboot only**, bootloader-dependent → **validated as a Phase-1 task** (QEMU + RK3588). If it does not survive, the UART record (§4.1) is authoritative and auto-next-boot-diagnosis is disabled.

### 4.3 Allocation-range registry + overlap detection (REVISED)
- Fixed-capacity (**32 slots**) `no_std` table of `{base, end, tag}`, guarded by a `no_std` **spinlock** (registration is rare; reads are O(n)). Each insert runs an overlap check vs existing entries and sets a per-entry + global `overlap_flag` (the generalized VGA_FB⊂GC_HEAP test).
- **Registration sites** (audited in the impl plan): GC heap + its guard bands (via new FFI `int nexusai_memagent_register_region(const char* tag, uintptr_t base, uintptr_t end)` called after `gc_init`), `ensure_display_pixels` (`vga.rs`), pystack alloc, large model buffers. Runtime registrations from secondary cores go through the spinlock.

### 4.4 Stats collectors (REVISED)
- **Rust heap:** `allocator::heap_stats()` → `HeapStats{...}`, `bytes_in_use()`, `heap_pressure_percent()`, `heap_pressure_high()` (`src/kernel/allocator.rs:528+`).
- **Frame allocator:** `frame_allocator::frame_stats()` → `FrameStats{...}` (`:371+`).
- **MicroPython GC:** add a C shim that returns the **full** struct (the 4-field signature in v1 was wrong — `gc_info_t` has 8 fields):
  ```c
  void nexusai_gc_info(gc_info_t *out);   // verify MICROPY_GC stats are compiled
  ```
  Expose to Rust as `extern "C"` + a `#[repr(C)]` mirror of `gc_info_t`. **GC stats may be stale/invalid after a heap-corruption fault** — flag them advisory in the record and prompt.
- All stats are Relaxed-atomic snapshots (advisory).

### 4.5 Guard canaries
- The 64 KiB GC-heap guard bands (already added) become permanent edge sensors owned by the agent. `nexusai_gc_canary_check()` returns a typed result; on clobber the **soft-signal recorder** (§4.10) writes a `CanaryTrip` record. UART logging becomes optional/agent-routed.

### 4.6 Policy / autonomy
- Reuse `agent_control::AutonomyMode` (variant **`Advisory`** confirmed at `agent_control.rs:65`). Phase-1 enforcement point: **the queue function** `queue_background_memory_diagnosis()` gates on `mode >= Advisory` (fail-safe: don't even queue if `Off`). Actuation is structurally absent in Phase 1; the policy layer is the single chokepoint a future actuator must pass.

### 4.7 AI reasoning job (REVISED — bounded, degrading, idempotent)
- Add `BackgroundJobKind::MemoryDiagnosis = 10` (new; `MedicalDevice` stays 9) — extend the enum (`agent_control.rs:162`), `from_raw` (`:176`), `label`/`action_label`, `run_background_job` dispatch (`:1985`) → `run_memory_diagnosis(now) -> Result<(), MemErr>`, and public `queue_background_memory_diagnosis(now)` (pattern `:2373`).
- **Execution model (locked, §12):** runs on the **agent background worker**, **never during `foreground_gui_session_active`**, **never in the fault path**. Inference is **hard-bounded**: input ≤384 tokens (sanitized), output ≤96 tokens, wall-clock budget; if the LLM is unavailable or would exceed budget, emit a **deterministic textual summary** instead (so the job always completes quickly).
- Build the prompt via the **sanitizer** (§7) and call `llm_engine::infer_with_progress_control(prompt, ≤96, now, buf, |_| Ok(()))` (local, HIPAA-clean), mirroring `run_local_planner` (`agent_control.rs:1374`).
- **Failure/recovery:** `complete_background_job` is always called (RAII guard) even on error/panic → state → `Failed`, not stuck `Running`; a stuck-`Running` watchdog timeout re-opens the queue.
- **Idempotency:** persist under key `fault-diag-<boot_id>-<seq>`; boot-scan checks if the key already exists before re-queueing (so a crash-then-reboot doesn't duplicate diagnoses).

### 4.8 Persistence + audit
- `ai_memory::set(0, "fault-diag-<boot_id>-<seq>", diagnosis, /*phi=*/false)` (system ns, user_id=0) (`ai_memory.rs:334`); queryable via `list(0)`/`get(0,key)`.
- `audit::audit_log(0, AuditAction::DataWrite, "ai_memory", AuditResult::Success, crc32(diagnosis))` (`audit.rs:447`); resource ≤64 bytes, stable.

### 4.9 CLI surface (REVISED — distinct top-level verb)
- **`memory-agent` is a NEW top-level verb**, distinct from the existing `memory` verb (which is `ai_memory` recall, `handle_memory_command` at `cli.rs:6223`). Add `} else if name == b"memory-agent" { handle_memory_agent_command(args, uart, state); }` after the `"memory"` branch (`cli.rs:29067`) + a `write_help` line (`:28967`).
- Subcommands (outputs defined):
  - `status` — one line: `pending=N diagnoses=M last=ok|FAILED canary=ok|TRIP overlap=none|<tag>`
  - `map` — registry rows `0x<base>..0x<end> (<size>) <tag> [OVERLAP]`
  - `faults [N]` — last N ring records (decoded, FIFO)
  - `show <idx>` — full record + its diagnosis
  - `diagnose [<idx>]` — force a run (specific idx, or all pending)
  - `watch on|off` — stream new fault notices to UART until off

### 4.10 Soft-signal recording (NEW — separates soft vs hard paths)
Resolves the "soft vs hard path conflation" finding. **Hard faults** (EC=0x25) are recorded only by §4.1 (exception context). **Soft signals** are detected by collectors running in **normal context** — the canary check already bracketed around the bg poll (`cli.rs:30356/30378`) and the overlap check at registration — and they write a `FaultRecord` (kind `CanaryTrip`/`OverlapDetected`) into the **same ring** (safe: normal context, same lock-free CAS) then `queue_background_memory_diagnosis()` immediately. Polling cadence: collector tick on the agent worker (~existing tick rate); canary/overlap checks fire synchronously at their existing call sites.

## 5. Fault-record format (FINALIZED)

`#[repr(C)]`, fixed **512 bytes**, zero-alloc, one ring slot:

```
magic: u32, version: u16, flags: u16          // flags: CONSUMED, DROPPED, FAR_VALID, GC_STALE
boot_id: u32, seq: u32, timestamp_ticks: u64, core_id: u8, kind: u8
                                              // kind: DataAbort|InstrAbort|OomApprox|CanaryTrip|OverlapDetected
esr: u64, far: u64, elr: u64, sp: u64, dfsc: u8, wnr: u8, s1ptw: u8, fnv: u8, isv: u8
regs: [u64; 31]                               // x0..x30 (values only; never dereferenced)
backtrace: [u64; 16]                          // bounded stack scan (values only)
activity: u32                                 // breadcrumb activity CODE (see below), not a pointer
mem: { gc_base:u64, gc_end:u64, gc_used:u64, frames_free:u64,
       canary_lo_ok:u8, canary_hi_ok:u8, overlap_flag:u8 }
_pad to 512
```
- **Ring:** 14–15 slots fit in 8 KiB. Lock-free CAS advances a head index; **wrap = overwrite oldest**; boot-scan processes `!CONSUMED` slots oldest-first; on a full-during-write race set `DROPPED`. A separate `RingHeader{ magic, boot_id, head, dropped_count }` lives at the start of `.noinit`.
- **Breadcrumb = activity code:** a static `AtomicU32 CURRENT_ACTIVITY` set at instrumented transitions (e.g., `ACTIVITY_MP_IMPORT_GUI`, `ACTIVITY_MP_LEXER`) and read by the recorder at a **stable static address** (no pointer deref). The prompt maps code→label.

## 6. Data flow (REVISED — boot_id + dedup)

1. **Boot scan (early in `kmain`, before secondary cores release, after allocator init):** `memory_agent::init_and_scan_noinit(now)`:
   - read `RingHeader`; if `magic` valid, **bump a persistent `boot_id`** stored in the header (so this boot's records are distinguishable; stale records from older boots are skipped);
   - for each `!CONSUMED` record: if `ai_memory` already has `fault-diag-<boot_id>-<seq>` → mark `CONSUMED` (dedup); else `queue_background_memory_diagnosis`, then mark `CONSUMED` (write the flag back to the slot);
   - best-effort: any error → log to UART, continue.
2. **Live soft signal:** collector detects canary trip / overlap (normal context) → write record → queue diagnosis.
3. **Diagnosis job (worker, bounded):** sanitize → local LLM or deterministic fallback → `ai_memory::set` + `audit_log`.
4. **Hard fault:** §4.1 records to `.noinit` (+ structured UART dump always) → existing **halt**. Operator warm-reboots → step 1.
5. **CLI:** inspect status/map/faults/diagnoses.

## 7. Error handling & safety (REVISED)

- **Fail-safe halt preserved** — §4.1 only *adds* a record before the existing halt; no recovery attempted in Phase 1.
- **Fault path is zero-alloc / no-LLM / no-audit / no-ai_memory.** Ring write is a **lock-free CAS** on the head index (no spinlock in exception context); a **re-entry guard** (`AtomicBool IN_RECORDER`) makes a nested fault during recording set `DROPPED` and bail rather than recurse.
- **No dereference of fault pointers:** the recorder copies register/`FAR` *values*; it never follows them. `FAR` is only rendered later if `FAR_VALID (ISV==1 && FnV==0)`.
- **HIPAA prompt sanitizer (`fault_record_to_prompt`) — explicit algorithm:**
  - registers `x0..x30` and backtrace are **never emitted as raw addresses**;
  - a backtrace frame is included only if it lies within `[__text_start, __text_end)`, rendered as `code+0x<off>`; otherwise `redacted`;
  - decoded fields (ESR/DFSC/WnR/S1PTW/FnV/ISV, `far` only if `FAR_VALID`), the alloc map (tags + overlap), canary state, and the activity label are included;
  - **no raw heap bytes, ever**; GC stats flagged advisory if `GC_STALE`.
  - Local LLM only (HIPAA-compliant by construction — do **not** add `validate_hipaa()` to local inference); diagnoses stored `phi=false`.
- **Spinlock discipline:** registry/`ai_memory`/`audit` locks are held only in normal context for short critical sections.

## 8. Testing (`cargo test-host`, reimplement-locally pattern)

- FaultRecord (de)serialize round-trip; `size_of == 512`; magic/version/`boot_id` validation; ring CAS wrap + oldest-first boot-scan; `CONSUMED`/`DROPPED` semantics; dedup by `<boot_id,seq>`.
- Registry overlap: `VGA_FB ⊂ GC_HEAP` flags; adjacent-disjoint does not; capacity-32 saturation.
- Canary fill/check + clobber fingerprint.
- **Sanitizer test (HIPAA gate):** given a record with heap-pointing registers/backtrace, assert the prompt contains **no** raw 64-bit address outside the code range; in-code frames render as `code+0x..`.
- Policy: `Off` mode never queues; advisory never actuates.
- Diagnosis job: `Result` error path → state `Failed` (not stuck `Running`); stuck-`Running` watchdog; **stub LLM backend** returns canned diagnosis; LLM-unavailable → deterministic summary path.
- Re-entrancy: simulated nested record write sets `DROPPED`, no corruption.

## 9. Phasing

- **Phase 1 (this spec):** collectors (registry+overlap, stats incl. `nexusai_gc_info`, canaries) · hard-fault recorder in the Rust handler + `.noinit` ring + soft-signal recorder · bounded advisory diagnosis job · persistence/audit · CLI. Subsumes the canary instrumentation; auto-diagnoses the current crash (best-effort root-cause hypothesis — see §12).
- **Phase 2 (future spec):** leak detection, pressure prediction, GC-tuning recommendations; optional gated actuators behind an autonomy bump.

## 10. Remaining open questions (non-blocking; resolve in plan)
1. Exact agent-worker core for diagnosis vs the documented "background jobs on Core 0" note — pin in the plan; the *constraints* (bounded, never-foreground, degrading) are locked (§12).
2. EC=0x24 (lower-EL/instruction-abort) coverage — record if cheap, else defer.
3. `.noinit` warm-reboot survival on each target — a Phase-1 validation task; UART record is the fallback.

## 11. Verified integration points (parallel codebase mapping, 2026-05-31)

| Area | Anchor | Note |
|---|---|---|
| Exception handler (EC=0x25) | `src/boot.S:215,224,541-556`; `interrupts.rs:101,369` | record in the **Rust handler** post-prologue, before halt; MMU on |
| BSS zeroing / linker | `arch/aarch64.rs:7`; `main.rs:758`; `linker.ld:39-44`, `linker_rk3588.ld:38-43` | add `.noinit (NOLOAD)`; `.boot_stack` precedent |
| Background jobs / autonomy | `agent_control.rs:162,176,1985,2373`; `AutonomyMode::Advisory` @ `:65` | add `MemoryDiagnosis=10`; queue-time Advisory gate |
| Heap/frame/GC stats | `allocator.rs:528`; `frame_allocator.rs:371`; `python.rs:1183`; `py/gc.h:70-83` | full `gc_info_t` shim |
| CLI dispatch | `cli.rs:29010,29067,6223,28967` | new top-level `memory-agent` verb |
| Persistence / LLM / audit | `ai_memory.rs:334`; `llm_engine.rs:5123`; `agent_control.rs:1374`; `audit.rs:447` | local LLM; system ns; non-PHI |

## 12. Locked decisions (from adversarial review)

1. **Hard-fault capture site:** Rust `exception_default_handler`, post-prologue, pre-halt — **not** a boot.S asm hook (dissolves the impossible-insertion-point and register-clobber findings).
2. **Hard vs soft paths separated:** §4.1 (exception context, DataAbort only) vs §4.10 (normal context, CanaryTrip/Overlap). Same ring, both lock-free CAS.
3. **`boot_id`:** monotonic counter persisted in the `.noinit` `RingHeader`, bumped once at boot-scan before any fault can be recorded; dedup by `<boot_id,seq>`.
4. **Diagnosis job:** bounded (≤96 out / ≤384 in tokens + wall-clock budget), on the agent worker, never during foreground GUI, degrades to a deterministic summary; `Result` + RAII completion (no stuck `Running`); idempotent persistence key.
5. **Sanitizer:** registers/backtrace never raw; in-code frames as `code+0x..`, else redacted; `FAR` only if `FAR_VALID`; no heap bytes; unit-tested.
6. **Ring:** lock-free CAS, overwrite-oldest, re-entry guard sets `DROPPED`; `RingHeader` for head/boot_id/dropped_count.
7. **`.noinit`:** unconditional reservation (~8 KiB) in both linker scripts; warm-reboot survival validated as a task; UART record is the reliable fallback.
8. **`gc_info` shim:** full `gc_info_t*`, not the 4-field signature; GC stats flagged advisory under fault.
9. **CLI:** `memory-agent` is a distinct top-level verb (not a `memory` subcommand).
10. **Diagnostic honesty:** Phase-1 diagnosis emits a structured summary + **ranked hypotheses + recommended next probe + confidence**, not a guaranteed root cause (the registry gives strong signal but not proof).
```
