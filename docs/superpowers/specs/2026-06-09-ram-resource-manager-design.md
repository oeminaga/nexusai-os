# RAM Availability + Admission Gate — Design Spec

**Date:** 2026-06-09
**Status:** Approved (approach ①: central aggregator + reservation counter)
**Scope:** Telemetry **+ admission gate** (not a full resource manager — no eviction, no CPU/storage budgets, no per-process accounting).

## 1. Goal

Give NexusAI a single, authoritative view of RAM availability and let it **refuse** heavy
allocations that would exceed available RAM, returning a structured reason the on-device
agent can act on (e.g. "need 1.8 GB, have 1.1 GB → pick a smaller model"). Both the
operator (CLI) and the agent (MicroPython + `_os.run`) can query it.

This is **not** new accounting — the heap (`allocator::heap_stats`) and frame pool
(`frame_allocator::FrameStats`) already track usage. The feature **aggregates** them into
one report and adds a **reservation-based admission** layer so concurrent allocators (8
cores) cannot over-commit.

## 2. Non-goals (explicitly out of scope)

- Pressure-based **eviction** / OOM-killer.
- **CPU/core/worker** or **storage** budgeting.
- **Per-process** memory accounting (the Python sandbox already has its own budget via
  `sandbox_try_reserve_memory`; that stays as-is and is unaffected).
- Changing the heap or frame allocator internals.

## 3. Architecture

New module: **`src/kernel/resource.rs`** — the single source of truth. Pure aggregator over
existing accountants plus one atomic reservation counter. No allocation of its own; safe to
call from any context (no locks beyond `Atomic*`).

```
                 ┌─────────────────────────────┐
  heap_stats() ─▶│                             │─▶ report() -> MemReport   (read-only snapshot)
 FrameStats ────▶│   kernel::resource          │
 COMMITTED ─────▶│   (atomic reservation ctr)  │─▶ try_admit(bytes,purpose)
                 └─────────────────────────────┘      -> Ok(AdmitToken) | Err(Denied)
        ▲                         │                         │
        │                         ▼                         ▼
   CLI `free` verb        `_resource` MP module      LLM model-load gate
        │                  (_resource.available())   (load_selected_model_with_progress)
        └── also reachable via `_os.run("free")`
```

### 3.1 Data model

```rust
/// Read-only RAM snapshot. All fields are bytes unless suffixed _pct.
pub struct MemReport {
    pub total: u64,           // managed RAM = frame-region bytes + heap-span bytes
    pub used: u64,            // frame in-use + heap in-use
    pub free: u64,            // total - used
    pub committed: u64,       // outstanding try_admit reservations not yet released
    pub available: u64,       // free.saturating_sub(committed + headroom)
    pub largest_contig: u64,  // biggest single allocation possible (frame bump tail)
    pub pressure_pct: u8,     // max(heap_pressure_percent, frame_pressure_percent)
    pub headroom: u64,        // reserved safety margin (see 3.4)
}

/// Why an op may allocate; recorded for telemetry/denials. &'static str only (no PHI).
pub enum Purpose { LlmModel, LlmWorkerBuf, Generic }

/// Structured admission failure the agent can adapt to.
pub struct Denied { pub needed: u64, pub available: u64, pub headroom: u64, pub purpose: Purpose }
```

### 3.2 Computing the report (data flow)

- **Frame pool** from `PAGE_FRAMES.stats()`:
  - `region_bytes = region_end - region_start`
  - `frame_free = (region_end - bump_ptr) + free_list_len * PAGE_SIZE_4K`
  - `largest_contig = region_end - bump_ptr` (the contiguous bump tail — what a model
    mmap needs; recycled free-list fragments are not guaranteed contiguous so they do
    **not** count toward `largest_contig`).
- **Heap** from `heap_stats()`: `heap_total = heap_end - heap_start`,
  `heap_in_use = bytes_allocated - bytes_freed`, `heap_free = heap_total - heap_in_use`.
- `total = region_bytes + heap_total`; `used = (region_bytes - frame_free) + heap_in_use`;
  `free = frame_free + heap_free`.
- `pressure_pct = max(allocator::heap_pressure_percent(), frame pressure_percent())`.

All subtractions use `saturating_sub` (an accountant briefly racing past 100% must never
underflow to a huge "available").

### 3.3 Admission (reservation counter)

```rust
static COMMITTED: AtomicU64 = AtomicU64::new(0);

pub fn try_admit(bytes: u64, purpose: Purpose) -> Result<AdmitToken, Denied>;
```

- `try_admit` reads a fresh `report()`, then **atomically** commits via a CAS loop:
  `loop { c = COMMITTED.load(); avail = free.saturating_sub(c + headroom);
          if bytes > avail { return Err(Denied{..}) };
          if purpose == LlmModel && bytes > largest_contig { return Err(Denied{.. /*fragmented*/}) };
          if COMMITTED.cas(c, c + bytes).ok() { break } }`.
  The CAS makes two cores admitting at once mutually exclusive on the counter, so they
  cannot both pass when only one fits. (This is the SMP-correctness reason approach ① was
  chosen over a stateless check.)
- For `Purpose::LlmModel` the check also requires `bytes <= largest_contig` (a model needs
  one contiguous span), and the `Denied.hint` distinguishes "not enough free" vs
  "fragmented — no contiguous span".
- **`AdmitToken`** is RAII: `Drop` does `COMMITTED.fetch_sub(bytes)`. Holding the token
  across the actual allocation prevents a second admit from counting the same bytes twice.
  `AdmitToken::leak()` is provided for allocations whose lifetime outlives a scope (the
  reservation is converted to "permanently used" — i.e. the real allocation now shows up in
  frame/heap accounting, so we sub it from COMMITTED but the bytes remain `used`).

### 3.4 Headroom

A configurable safety margin kept free so the kernel itself (IRQ paths, the trap dumper,
fault recorder) can always allocate. Default: `max(16 MiB, 3% of total)`. Constant in
`resource.rs`, overridable via a setter (`set_headroom_bytes`) for tests.

## 4. Surfaces

### 4.1 CLI: `free`
New top-level verb in `cli.rs` (distinct from the existing sandbox-only `sandbox mem`).
Prints a `free(1)`-style table from `resource::report()`:
```
              total       used       free  available   largest   pressure
RAM        8192 MiB   1240 MiB   6952 MiB   6936 MiB  6800 MiB        15%
committed     0 MiB   headroom    245 MiB
```
`meminfo` is an alias. Routable through the existing `_os.run("free")` bridge (no special
casing — it's just another CLI verb), giving the agent a text path.

### 4.2 Agent: `_resource` MicroPython module
Registered in `micropython_port/nexusai_mp.c` following the `_openvino`/`_camera` template,
backed by FFI in `src/kernel/python.rs`:
- `_resource.available()` → dict `{total, used, free, available, committed, largest_contig,
  pressure_pct, headroom}` (all ints, bytes).
- `_resource.can_fit(bytes)` → `True`/`False` (non-reserving probe — calls a read-only
  `resource::would_admit(bytes)`; does NOT hold a reservation, for agent pre-flight only).

The agent does **not** get `try_admit`/tokens (reservations are a kernel-internal lifetime
concern); it gets read-only visibility + a probe, which is enough to "pick a smaller model".

## 5. Gate wiring (admission consumers)

- **LLM model load** — `llm_engine::load_selected_model_with_progress` (the real loader,
  `llm_engine.rs:5036`). Before allocating weights, compute the model's required bytes from
  the registry entry and `try_admit(size, Purpose::LlmModel)`. On `Denied`: add a fieldless
  `EngineErrorCode::InsufficientRam` variant and return it, **and** log the structured
  `Denied{needed, available, hint}` via the existing boot/progress log so operator and agent
  see "need X, have Y". The agent's primary path is the read-only `_resource.can_fit(size)`
  pre-flight (checks *before* attempting the load, then adapts).
- **(Optional, lighter) LLM worker buffers** — if `llm_workers` allocates per-worker
  scratch, wrap it in `try_admit(.., LlmWorkerBuf)`. Worker *stacks* are static
  (`.boot_stack`) and are **not** gated. If workers allocate nothing dynamic, this site is
  skipped (YAGNI).

The Python sandbox path keeps its own `sandbox_try_reserve_memory` and is left untouched
(separate concern, already correct).

## 6. Error handling

- Reports never panic / never underflow (`saturating_sub` throughout).
- `try_admit` is allocation-free and lock-free (CAS only) → callable from constrained
  contexts.
- Denials are values, not panics: model load returns an error the agent can read.
- If accounting is briefly inconsistent (a core mid-allocation), the worst case is a
  slightly conservative `available` (we under-report, never over-report) — fail-safe.

## 7. Testing (host: `cargo test-host`)

Algorithms are reimplemented in `tests/kernel_unit_tests.rs` per the project's host-test
pattern (can't import the `[[bin]]`). New tests:
1. `report` math: given synthetic frame/heap inputs → correct total/used/free/available.
2. `saturating` safety: in-use > total (racing) → available == 0, no underflow.
3. `try_admit` success below available; `Denied` above; `Denied.needed/available` correct.
4. **Concurrency invariant** (the core guarantee): N threads each `try_admit(free/ (N-1))`
   → exactly the ones that fit succeed; `COMMITTED` never exceeds `free`; over-commit is
   impossible (simulate the CAS loop on `AtomicU64` in the host test).
5. `AdmitToken` Drop decrements `COMMITTED`; `leak()` leaves bytes as used not committed.
6. `largest_contig` gates a contiguous-only `LlmModel` even when fragmented free ≥ bytes.

## 8. Files touched

| File | Change |
|------|--------|
| `src/kernel/resource.rs` | **new** — `MemReport`, `report()`, `try_admit`, `AdmitToken`, `would_admit`, headroom |
| `src/kernel/mod.rs` (or `main.rs` mod list) | register `pub mod resource;` |
| `src/kernel/frame_allocator.rs` | expose a `free_bytes()` / `largest_contig_bytes()` helper if not already public (read-only) |
| `src/kernel/cli.rs` | `free`/`meminfo` verb |
| `src/kernel/python.rs` | FFI: `resource_report_*` getters + `resource_would_admit` |
| `micropython_port/nexusai_mp.c` | `_resource` module (`available`, `can_fit`) |
| `src/kernel/llm_engine.rs` | gate `load_selected_model_with_progress`; add `InsufficientRam` error |
| `tests/kernel_unit_tests.rs` | the 6 tests above |

## 9. Acceptance

- `cargo check` (rk3588 + default) clean; `cargo test-host` green incl. the new concurrency
  test.
- `free` CLI verb prints a correct table; `_os.run("free")` returns it.
- `_resource.available()` returns the structured dict; `_resource.can_fit(n)` agrees with a
  subsequent real allocation outcome.
- Loading a model larger than available RAM is **refused** with `needed`/`available`, not an
  OOM crash.
- No regression: existing heap/frame/sandbox behavior unchanged.
