# Recovery Engine — KernelFault Adapter + Memory Agent ownership handoff

- **Date:** 2026-05-31
- **Status:** Approved design, pending implementation plan
- **Scope:** The `KernelFault` adapter for the Console Agent Recovery Engine (spec §5.3), plus the subtractive change to the Memory Agent that hands ring ownership to the Recovery Engine.
- **References (do not duplicate):** `2026-05-31-console-agent-recovery-engine-design.md` §5.1 (spine), §5.2 (CliState integration), §5.3 (adapters), §5.4 (classification/tiering); `2026-05-31-memory-agent-design.md` (the `.noinit` `FaultRecord` ring + diagnosis).

---

## 1. Goal & decisions

Close the loop between the two subsystems built so far: the **Memory Agent** captures kernel memory faults into the `.noinit` ring (producer); the **Recovery Engine** surfaces + diagnoses them interactively on next boot (consumer). This is the `KernelFault` arm of the source-agnostic recovery loop (G3) — `RecoverySource::KernelFault = 4` and `ArtifactRef::FaultRecordSeq` already exist in the spine.

**Locked decisions:**
1. **Recovery Engine is the SOLE consumer** of the `.noinit` ring and the sole writer of `FLAG_CONSUMED`. The Memory Agent's Phase-1 auto-diagnose-on-boot is retired (it was a stand-in for exactly this adapter).
2. **Diagnosis tier (G4/G5):** kernel faults classify as *complex* → remote LLM if configured, else fall back to the Memory Agent's **deterministic summary** (NOT `GaveUp` — memory faults have a useful deterministic hypothesis).
3. **Diagnose-only:** a kernel fault cannot be re-run; the adapter's `rerun` is a no-op.

## 2. Memory Agent changes (subtractive + small toolkit)

- **Retire auto-consume-on-boot:** remove the `scan_and_queue_pending(now)` call in `kmain` (`src/main.rs:1942`) and the `MemoryDiagnosis` background-job auto-queue path. **Keep `init_boot_state()`** (early: boot_id bump + `RING_HEAD`/`RING_DROPPED` re-seed — still required so this-boot faults stamp correctly and append after survivors rather than clobbering them).
- **Expose a toolkit** for the adapter (no duplicated diagnosis code):
  - `pub fn peek_oldest_pending() -> Option<(FaultRecord, usize)>` — oldest valid `!FLAG_CONSUMED` record + slot index (the read half of today's `take_pending_record`).
  - `pub fn mark_consumed(idx: usize)` — make public.
  - `pub fn fault_record_to_prompt(rec, out)` — already public (the non-PHI sanitizer; used to build the remote prompt).
  - `pub fn deterministic_summary(rec, out)` — make public (the no-remote fallback).
- The local-LLM path (`try_local_diagnosis`) is **no longer used** by the boot flow (the Recovery Engine uses remote-else-deterministic). It may be removed with the retired auto-diagnose, or kept dormant; the plan decides (YAGNI → remove unless a headless mode wants it).
- `BackgroundJobKind::MemoryDiagnosis` + `queue_background_memory_diagnosis`: retire the enum arm + queue fn, OR leave them unused. The plan decides; removing keeps the surface clean.

## 3. KernelFault adapter (new, in the `cli.rs` recovery module)

Implements the spine's two ops (per §5.3, "each adapter implements `to_event` and `rerun`"):

- `to_event(rec: &FaultRecord, seq_idx: usize) -> RecoveryEvent`:
  - `source = KernelFault`, `timing = PostReboot`, `attempt = 0`
  - `summary` (bounded): `"kernel Data Abort: FAR=0x… activity=<label> dfsc=0x… overlap=<0|1>"` (decoded fields only — no raw heap)
  - `detail` (bounded): `fault_record_to_prompt(rec)` output (sanitized, non-PHI)
  - `artifact = ArtifactRef::FaultRecordSeq(seq_idx)`
  - `class = ErrorClass::MemoryFault` (new/complex class; add to the classifier §5.4)
- `rerun(_corrected) -> Outcome::DiagnoseOnly` — no-op; a kernel fault can't be replayed.

## 4. Boot trigger & flow

- **Trigger:** in `cli::poll()` once the console is up (normal context — alloc/LLM/persist allowed; NOT the fault path). A new `recovery::poll_kernel_fault(state, uart, now)`:
  1. `memory_agent::peek_oldest_pending()` → if `None`, return.
  2. Dedup: if `ai_memory::get(0, "fault-diag-<boot>-<seq>")` already exists → `mark_consumed(idx)` and return (already handled).
  3. Start a `GuidedToolKind::Recovery` episode (source=KernelFault, phase=Diagnosing, PostReboot).
  4. Run the **diagnose-only** spine path (§5):
     `Classifying` → `MemoryFault` (complex) → `Diagnosing`:
       - remote configured (`llm_remote::is_configured_cached()` + priority allows) → remote LLM on `detail` (reuse the recovery engine's existing remote-diagnosis path used by other adapters);
       - else → `deterministic_summary(rec)`.
     → print summary + diagnosis + recommended next probe to the console → persist `ai_memory::set(0, "fault-diag-<boot>-<seq>", text, /*phi=*/false)` + `audit_log` → `mark_consumed(idx)` → `Resolved`.
  5. One fault surfaced per poll-tick; remaining records surface on subsequent ticks.
- No `AutoFixing`/`ReRunning` (can't re-run). `AwaitingUser` is optional (only if an explicit ack is wanted; default: print + `Resolved`).

## 5. CLI

- Repoint `memory-agent diagnose` (cli.rs handler) to call `recovery::poll_kernel_fault` (on-demand surfacing) instead of the retired background-job queue.
- `memory-agent faults` stays a read-only decoded list (unchanged).

## 6. Safety & invariants

- Runs in **normal console context** (not the fault path) — allocation/LLM/persist are fine.
- **Crash-loop-safe (preserve the Memory Agent invariant):** `mark_consumed` only **after** the diagnosis is surfaced + persisted. Since `deterministic_summary` always succeeds, the no-remote path always surfaces something and consumes; if remote is attempted and errors, fall back to deterministic (still surface + consume). A genuine persist failure leaves the record `!CONSUMED` → retried next boot.
- **Idempotent** via the `fault-diag-<boot>-<seq>` ai_memory key (step 2 dedup).
- **HIPAA:** remote is fed only `fault_record_to_prompt` output (regs omitted, non-code frames redacted, `far` only if `FAR_VALID`) — non-PHI by construction; persisted `phi=false`.

## 7. Testing (`cargo test-host`, reimplement pattern — like the existing `next_phase` tests)

- `to_event` mapping: a `FaultRecord` → `RecoveryEvent` with the right source/timing/artifact and a summary containing FAR/activity/dfsc.
- Classifier: `MemoryFault` class for kernel faults; routes to the complex/remote tier.
- Diagnose-only terminal flow: `Diagnosing → Resolved`, never `ReRunning`/`AutoFixing`.
- No-remote fallback: produces the deterministic summary (non-empty, contains the hypothesis), still consumes.
- Dedup key uniqueness (`fault-diag-<boot>-<seq>`); consume-only-after-surface.

## 8. Verified integration points

| Area | Anchor | Note |
|---|---|---|
| Spine source enum | `cli.rs:8599-8616` `recovery_source_from_u8`/`to_u8` (KernelFault=4) | already present |
| Spine event artifact | `RecoveryEvent.artifact = FaultRecordSeq` (recovery spec §5.1) | already designed |
| Recovery reply handler | `handle_guided_recovery_reply` (recovery spec §5.2; cli.rs:9610 area) | reuse for optional ack |
| Memory Agent ring | `memory_agent.rs`: `take_pending_record`→`peek_oldest_pending`, `mark_consumed`, `fault_record_to_prompt`, `deterministic_summary`, `FLAG_CONSUMED` | expose the toolkit |
| Retire auto-consume | `src/main.rs:1942` `scan_and_queue_pending` call; `agent_control` `MemoryDiagnosis` arm | remove |
| Remote diagnosis | `llm_remote::is_configured_cached()` + the recovery engine's existing Diagnosing remote path | reuse |
| Persist + audit | `ai_memory::set(0, key, …, false)`; `audit_log(0, DataWrite, "ai_memory", Success, crc32)` | unchanged from Memory Agent |

## 9. Out of scope (other recovery adapters / Memory Agent Phase 2)

ShellScript / SystemOp / OsRuntime adapters (other §5.3 rows) and Memory Agent Phase 2 (leak/pressure/GC-tuning + gated actuators) are separate, later work.
