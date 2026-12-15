# RAM Availability + Admission Gate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a kernel `resource` module that unifies RAM accounting (frame pool + heap + total) into one report, gates heavy allocations with a race-safe reservation counter, and exposes both to the operator (`free` CLI) and the agent (`_resource` MicroPython module + `_os.run("free")`).

**Architecture:** New `src/kernel/resource.rs` aggregates the existing `frame_allocator::FrameStats` and `allocator::heap_stats()` (no new accounting) and adds an `AtomicU64` committed-reservation counter so concurrent admissions across 8 cores cannot over-commit. Read-only `report()` + `would_admit()`; reserving `try_admit()` returns an RAII `AdmitToken` or a structured `Denied`. Surfaces: `free`/`meminfo` CLI verb, `_resource` MP module (FFI in `python.rs`), and the LLM model-load gate.

**Tech Stack:** Rust `no_std`, `core::sync::atomic`, MicroPython C module (`nexusai_mp.c` + `gen_headers.py`), host test harness (`tests/kernel_unit_tests.rs`, target `aarch64-apple-darwin`).

**Spec:** `docs/superpowers/specs/2026-06-09-ram-resource-manager-design.md`

**Testability note:** The bare-metal `[[bin]]` cannot be imported by host tests, so per the project pattern the *pure math* (report formula, admission CAS invariant) is **reimplemented** in `tests/kernel_unit_tests.rs` and kept byte-identical to `resource.rs`. The on-target glue (FFI, MP module, CLI, gate) is verified by `cargo check` for **both** `--features display-native-rk3588s` (soc-rk3588) and default.

---

### Task 1: Pure report math (host-tested) + `resource::report()`

**Files:**
- Create: `src/kernel/resource.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod resource;`)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`)

```rust
// ---- resource: report math (mirrors src/kernel/resource.rs::compute) ----
fn rc_compute(
    frame_region: u64, frame_free: u64, frame_contig: u64,
    heap_total: u64, heap_in_use: u64, committed: u64, headroom: u64, pressure_pct: u8,
) -> (u64, u64, u64, u64, u64, u64, u8, u64) {
    let heap_free = heap_total.saturating_sub(heap_in_use);
    let total = frame_region + heap_total;
    let free = frame_free + heap_free;
    let used = total.saturating_sub(free);
    let available = free.saturating_sub(committed + headroom);
    // returns (total, used, free, committed, available, largest_contig, pressure, headroom)
    (total, used, free, committed, available, frame_contig, pressure_pct, headroom)
}

#[test]
fn resource_report_basic_math() {
    // 8 GiB frame region, 6 GiB free, 5.9 GiB contiguous; 1 GiB heap, 256 MiB in use.
    let g = 1024 * 1024 * 1024u64;
    let (total, used, free, committed, available, contig, pressure, headroom) =
        rc_compute(8 * g, 6 * g, 6 * g - 100 * 1024 * 1024, g, 256 * 1024 * 1024, 0, 16 * 1024 * 1024, 15);
    assert_eq!(total, 9 * g);
    assert_eq!(free, 6 * g + (g - 256 * 1024 * 1024));
    assert_eq!(used, total - free);
    assert_eq!(available, free - (committed + headroom));
    assert_eq!(contig, 6 * g - 100 * 1024 * 1024);
    assert_eq!(pressure, 15);
    assert_eq!(headroom, 16 * 1024 * 1024);
}

#[test]
fn resource_report_saturates_when_overcommitted() {
    // in_use > total (a core racing past 100%) and committed > free must not underflow.
    let (_t, _u, _f, _c, available, _ctg, _p, _h) =
        rc_compute(1000, 0, 0, 100, 500 /*>heap_total*/, 10_000 /*committed*/, 50, 0);
    assert_eq!(available, 0, "available must saturate to 0, never underflow");
}
```

- [ ] **Step 2: Run to verify it fails** — Run: `cargo test-host resource_report` — Expected: FAIL (functions present but `resource.rs` not yet created; this task only needs the *test* to compile+pass against the local `rc_compute`, which it will — so instead verify the mirror by creating `resource.rs` next and checking the formula matches). Practical gate: `cargo test-host resource_report` PASSES (pure local math), proving the formula is what we want to mirror.

- [ ] **Step 3: Create `src/kernel/resource.rs` mirroring the math**

```rust
//! Unified RAM availability + admission gate. Aggregates the existing frame
//! pool (`frame_allocator`) and heap (`allocator`) accounting into one report
//! and adds a race-safe committed-reservation counter so concurrent allocators
//! across cores cannot over-commit. See docs/superpowers/specs/2026-06-09-*.
use core::sync::atomic::{AtomicU64, Ordering};

use crate::kernel::allocator;
use crate::kernel::frame_allocator::PAGE_FRAMES;
use crate::kernel::memory;

/// Safety margin always kept free for IRQ paths / trap dumper / fault recorder.
const MIN_HEADROOM: u64 = 16 * 1024 * 1024;
static COMMITTED: AtomicU64 = AtomicU64::new(0);
static HEADROOM: AtomicU64 = AtomicU64::new(MIN_HEADROOM);

#[derive(Clone, Copy)]
pub struct MemReport {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub committed: u64,
    pub available: u64,
    pub largest_contig: u64,
    pub pressure_pct: u8,
    pub headroom: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    LlmModel,
    LlmWorkerBuf,
    Generic,
}

#[derive(Clone, Copy)]
pub struct Denied {
    pub needed: u64,
    pub available: u64,
    pub headroom: u64,
    pub fragmented: bool,
}

/// Pure formula — kept byte-identical to `rc_compute` in the host tests.
fn compute(
    frame_region: u64,
    frame_free: u64,
    frame_contig: u64,
    heap_total: u64,
    heap_in_use: u64,
    committed: u64,
    headroom: u64,
    pressure_pct: u8,
) -> MemReport {
    let heap_free = heap_total.saturating_sub(heap_in_use);
    let total = frame_region + heap_total;
    let free = frame_free + heap_free;
    let used = total.saturating_sub(free);
    let available = free.saturating_sub(committed + headroom);
    MemReport {
        total,
        used,
        free,
        committed,
        available,
        largest_contig: frame_contig,
        pressure_pct,
        headroom,
    }
}

/// Read the live frame-pool numbers as (region_bytes, free_bytes, contig_bytes, pressure_pct).
fn frame_snapshot() -> (u64, u64, u64, u8) {
    let s = PAGE_FRAMES.stats();
    let page = memory::PAGE_SIZE_4K as u64;
    let region = (s.region_end.saturating_sub(s.region_start)) as u64;
    let contig = (s.region_end.saturating_sub(s.bump_ptr)) as u64;
    let free = contig + (s.free_list_len as u64) * page;
    let total_frames = if page == 0 { 0 } else { region / page };
    let free_frames = if page == 0 { 0 } else { free / page };
    let in_use = total_frames.saturating_sub(free_frames);
    let pressure = if total_frames == 0 {
        0
    } else {
        ((in_use.saturating_mul(100) / total_frames) as u8).min(100)
    };
    (region, free, contig, pressure)
}

pub fn report() -> MemReport {
    let (region, frame_free, contig, frame_pressure) = frame_snapshot();
    let hs = allocator::heap_stats();
    let heap_total = (hs.heap_end.saturating_sub(hs.heap_start)) as u64;
    let heap_in_use = hs.bytes_allocated.saturating_sub(hs.bytes_freed);
    let pressure = core::cmp::max(allocator::heap_pressure_percent(), frame_pressure);
    compute(
        region,
        frame_free,
        contig,
        heap_total,
        heap_in_use,
        COMMITTED.load(Ordering::Acquire),
        HEADROOM.load(Ordering::Relaxed),
        pressure,
    )
}

#[cfg(test)]
pub fn set_headroom_bytes(bytes: u64) {
    HEADROOM.store(bytes, Ordering::Relaxed);
}
```

- [ ] **Step 4: Register the module** — in `src/kernel/mod.rs` add `pub mod resource;` near the other `pub mod` lines (alphabetical-ish, next to `pub mod rbac;`).

- [ ] **Step 5: Verify both builds compile** — Run: `cargo check --target aarch64-unknown-none --features display-native-rk3588s 2>&1 | tail -3` then `cargo check --target aarch64-unknown-none 2>&1 | tail -3` — Expected: both `Finished`. And `cargo test-host resource_report` — Expected: PASS (2 tests).

- [ ] **Step 6: Commit** — `git add src/kernel/resource.rs src/kernel/mod.rs tests/kernel_unit_tests.rs && git commit` (message: `feat(resource): unified RAM report aggregator + host-tested math`).

---

### Task 2: Admission gate (`try_admit`/`would_admit`/`AdmitToken`) + concurrency invariant test

**Files:**
- Modify: `src/kernel/resource.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing concurrency test** (append to `tests/kernel_unit_tests.rs`)

```rust
// Mirrors resource::try_admit's CAS loop: N threads, each wants `chunk`.
// Exactly floor(free/chunk) must succeed; COMMITTED must never exceed free.
#[test]
fn resource_admit_never_overcommits_under_concurrency() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    let free: u64 = 8;
    let headroom: u64 = 0;
    let chunk: u64 = 3; // floor(8/3) = 2 should succeed
    let committed = Arc::new(AtomicU64::new(0));
    let ok = Arc::new(AtomicU64::new(0));
    let mut handles = vec![];
    for _ in 0..16 {
        let committed = committed.clone();
        let ok = ok.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let c = committed.load(Ordering::Acquire);
                let avail = free.saturating_sub(c + headroom);
                if chunk > avail {
                    break;
                }
                if committed
                    .compare_exchange(c, c + chunk, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    ok.fetch_add(1, Ordering::AcqRel);
                    break;
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(ok.load(Ordering::Acquire), 2, "exactly floor(8/3)=2 admits fit");
    assert!(committed.load(Ordering::Acquire) <= free, "never over-commits");
}
```

- [ ] **Step 2: Run to verify it passes the invariant** — Run: `cargo test-host resource_admit_never_overcommits` — Expected: PASS (proves the CAS loop we are about to mirror is correct).

- [ ] **Step 3: Add the admission code to `resource.rs`**

```rust
/// RAII reservation. Drop releases the committed bytes. `leak()` is for an
/// allocation that succeeded and now shows up in frame/heap `used` — the
/// reservation is removed (so it is not double-counted) but the bytes remain
/// accounted as real usage.
pub struct AdmitToken {
    bytes: u64,
    active: bool,
}

impl AdmitToken {
    pub fn leak(mut self) {
        if self.active {
            self.active = false;
            COMMITTED.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }
}

impl Drop for AdmitToken {
    fn drop(&mut self) {
        if self.active {
            COMMITTED.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }
}

fn avail_now() -> (u64, u64, u64) {
    // (available, headroom, largest_contig)
    let (_region, frame_free, contig, _p) = frame_snapshot();
    let hs = allocator::heap_stats();
    let heap_total = (hs.heap_end.saturating_sub(hs.heap_start)) as u64;
    let heap_free = heap_total.saturating_sub(hs.bytes_allocated.saturating_sub(hs.bytes_freed));
    let free = frame_free + heap_free;
    let headroom = HEADROOM.load(Ordering::Relaxed);
    (free, headroom, contig)
}

/// Race-safe reservation. Across cores the CAS makes over-commit impossible.
pub fn try_admit(bytes: u64, purpose: Purpose) -> Result<AdmitToken, Denied> {
    loop {
        let (free, headroom, contig) = avail_now();
        let c = COMMITTED.load(Ordering::Acquire);
        let available = free.saturating_sub(c + headroom);
        if bytes > available {
            return Err(Denied { needed: bytes, available, headroom, fragmented: false });
        }
        if purpose == Purpose::LlmModel && bytes > contig {
            return Err(Denied { needed: bytes, available, headroom, fragmented: true });
        }
        if COMMITTED
            .compare_exchange(c, c + bytes, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(AdmitToken { bytes, active: true });
        }
        // lost the race against another core's admit/release — recompute & retry
    }
}

/// Non-reserving probe for agent pre-flight ("can a model of N bytes fit?").
pub fn would_admit(bytes: u64) -> bool {
    let (free, headroom, _contig) = avail_now();
    let c = COMMITTED.load(Ordering::Acquire);
    bytes <= free.saturating_sub(c + headroom)
}
```

- [ ] **Step 4: Verify builds** — Run the two `cargo check` commands from Task 1 Step 5; Expected: both `Finished`. `cargo test-host resource_` — Expected: all resource tests PASS.

- [ ] **Step 5: Commit** — `git add -p` resource.rs + tests; commit `feat(resource): race-safe try_admit/would_admit + AdmitToken + concurrency test`.

---

### Task 3: `free`/`meminfo` CLI verb

**Files:**
- Modify: `src/kernel/cli.rs` (the top-level verb dispatcher — find where verbs like `"virtio"`/`"memory"` are matched; add a `free`/`meminfo` arm that calls `kernel::resource::report()` and prints a table).

- [ ] **Step 1: Implement the verb** — add a handler (mirror the byte-slice match style already in `cli.rs`):

```rust
fn cli_free(uart: &mut crate::drivers::uart::Uart) {
    let r = crate::kernel::resource::report();
    let mib = |b: u64| b / (1024 * 1024);
    uart.write_line("              total       used       free  available    largest  pressure");
    uart.write("RAM        ".as_bytes());
    write_dec_mib(uart, mib(r.total));
    write_dec_mib(uart, mib(r.used));
    write_dec_mib(uart, mib(r.free));
    write_dec_mib(uart, mib(r.available));
    write_dec_mib(uart, mib(r.largest_contig));
    uart.write("   ".as_bytes());
    uart.write_dec(r.pressure_pct as u32);
    uart.write_line("%");
    uart.write("committed ".as_bytes());
    write_dec_mib(uart, mib(r.committed));
    uart.write("  headroom ".as_bytes());
    write_dec_mib(uart, mib(r.headroom));
    uart.write_line(" (MiB)");
}

// helper: right-aligned " NNNN" MiB field
fn write_dec_mib(uart: &mut crate::drivers::uart::Uart, v: u64) {
    uart.write("  ".as_bytes());
    uart.write_dec(v as u32);
    uart.write(" MiB".as_bytes());
}
```

Wire it into the verb dispatch: add `b"free" | b"meminfo" => cli_free(uart),` (match the exact dispatch idiom used nearby — if the dispatcher compares `cmd == b"..."`, use `if cmd == b"free" || cmd == b"meminfo" { cli_free(uart); return; }`).

- [ ] **Step 2: Verify builds** — both `cargo check` commands; Expected: `Finished`.
- [ ] **Step 3: Commit** — `feat(cli): add free/meminfo verb backed by resource::report`.

---

### Task 4: `python.rs` FFI getters for the report + `would_admit`

**Files:**
- Modify: `src/kernel/python.rs` (add `#[no_mangle] pub unsafe extern "C"` getters near the other FFI entry points).

- [ ] **Step 1: Add the FFI** (one getter returning the whole report by out-params, plus the probe)

```rust
/// Fill an 8-slot u64 array with the live RAM report (see _resource MP module).
/// Order: [total, used, free, available, committed, largest_contig, pressure_pct, headroom].
/// # Safety: `out` must point to at least 8 writable u64 slots.
#[no_mangle]
pub unsafe extern "C" fn nexusai_resource_report(out: *mut u64) {
    if out.is_null() {
        return;
    }
    let r = crate::kernel::resource::report();
    let vals = [
        r.total, r.used, r.free, r.available, r.committed, r.largest_contig,
        r.pressure_pct as u64, r.headroom,
    ];
    for (i, v) in vals.iter().enumerate() {
        core::ptr::write(out.add(i), *v);
    }
}

/// 1 if an allocation of `bytes` would currently be admitted, else 0. Non-reserving.
#[no_mangle]
pub unsafe extern "C" fn nexusai_resource_would_admit(bytes: u64) -> u32 {
    if crate::kernel::resource::would_admit(bytes) { 1 } else { 0 }
}
```

- [ ] **Step 2: Verify builds** — both `cargo check`; Expected: `Finished`.
- [ ] **Step 3: Commit** — `feat(resource): C FFI getters for report + would_admit`.

---

### Task 5: `_resource` MicroPython module

**Files:**
- Modify: `micropython_port/nexusai_mp.c` (add the module next to `_openvino`/`_camera`, following that exact template: extern decls → `static mp_obj_t` wrappers → `MP_DEFINE_CONST_FUN_OBJ_*` → globals table → `MP_REGISTER_MODULE(MP_QSTR__resource, mp_module_resource)`).
- Run after: `cd micropython_port && python3 gen_headers.py ../third_party/micropython_lib` (regenerates frozen headers, per the project memory).

- [ ] **Step 1: Add extern decls** (top of file, with the other `nexusai_*` externs)

```c
extern void nexusai_resource_report(uint64_t *out);
extern uint32_t nexusai_resource_would_admit(uint64_t bytes);
```

- [ ] **Step 2: Add the wrappers + module table** (near the `_camera`/`_audio` modules)

```c
// _resource — RAM availability for the agent
static mp_obj_t resource_available(void) {
    uint64_t v[8];
    nexusai_resource_report(v);
    mp_obj_t d = mp_obj_new_dict(8);
    const char *keys[8] = {"total","used","free","available","committed","largest_contig","pressure_pct","headroom"};
    for (int i = 0; i < 8; i++) {
        mp_obj_dict_store(d, mp_obj_new_str(keys[i], strlen(keys[i])), mp_obj_new_int_from_ull(v[i]));
    }
    return d;
}
static MP_DEFINE_CONST_FUN_OBJ_0(resource_available_obj, resource_available);

static mp_obj_t resource_can_fit(mp_obj_t bytes_in) {
    uint64_t bytes = (uint64_t)mp_obj_get_int_truncated(bytes_in);
    return nexusai_resource_would_admit(bytes) ? mp_const_true : mp_const_false;
}
static MP_DEFINE_CONST_FUN_OBJ_1(resource_can_fit_obj, resource_can_fit);

static const mp_rom_map_elem_t resource_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__resource) },
    { MP_ROM_QSTR(MP_QSTR_available), MP_ROM_PTR(&resource_available_obj) },
    { MP_ROM_QSTR(MP_QSTR_can_fit), MP_ROM_PTR(&resource_can_fit_obj) },
};
static MP_DEFINE_CONST_DICT(resource_module_globals, resource_module_globals_table);
const mp_obj_module_t mp_module_resource = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&resource_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__resource, mp_module_resource);
```

- [ ] **Step 3: Regenerate headers** — Run: `cd micropython_port && python3 gen_headers.py ../third_party/micropython_lib` — Expected: no error.
- [ ] **Step 4: Verify builds (with micropython)** — Run: `cargo check --target aarch64-unknown-none --features display-native-rk3588s,micropython 2>&1 | tail -3` — Expected: `Finished` (the C module compiles via build.rs).
- [ ] **Step 5: Commit** — `feat(resource): _resource MicroPython module (available/can_fit)`.

---

### Task 6: Wire the admission gate into LLM model load

**Files:**
- Modify: `src/kernel/llm_engine.rs` (`load_selected_model_with_progress`, ~line 5036) and the `EngineErrorCode` enum.

- [ ] **Step 1: Add the error variant** — in the `EngineErrorCode` enum add `InsufficientRam,` (fieldless; structured detail goes to the log).

- [ ] **Step 2: Gate the load** — at the top of `load_selected_model_with_progress`, after resolving the registry `entry` and its byte size (`entry.size_bytes` or the weights length the loader already computes), insert:

```rust
let needed = entry_size_bytes; // bytes the loader is about to allocate for weights
match crate::kernel::resource::try_admit(needed, crate::kernel::resource::Purpose::LlmModel) {
    Ok(token) => {
        // Keep the reservation until the real allocation lands, then convert
        // it to real usage so it is not double-counted.
        // ... existing load path ...
        token.leak();
    }
    Err(d) => {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write("nexusai: model load refused — need ".as_bytes());
        uart.write_dec((d.needed / (1024 * 1024)) as u32);
        uart.write(" MiB, available ".as_bytes());
        uart.write_dec((d.available / (1024 * 1024)) as u32);
        uart.write_line(if d.fragmented { " MiB (fragmented)" } else { " MiB" });
        return Err(EngineErrorCode::InsufficientRam);
    }
}
```

(Adapt to the function's actual control flow: wrap the existing allocation/return in the `Ok` arm; if the loader has multiple early returns, hold `token` in an outer `let` and call `token.leak()` on the success path.)

- [ ] **Step 3: Verify builds** — both `cargo check`; Expected: `Finished`. Confirm no other `match EngineErrorCode` became non-exhaustive (add the arm where the compiler flags it — typically a CLI/agent error-string mapper; map `InsufficientRam => "insufficient RAM for model"`).
- [ ] **Step 4: Commit** — `feat(resource): gate LLM model load on available RAM (structured refusal)`.

---

### Task 7: Full verification + final commit

- [ ] **Step 1: Both target builds** — `cargo check --target aarch64-unknown-none --features display-native-rk3588s,micropython 2>&1 | tail -3` and `cargo check --target aarch64-unknown-none 2>&1 | tail -3` — Expected: both `Finished`.
- [ ] **Step 2: Full host suite** — `cargo test-host 2>&1 | tail -5` — Expected: all pass (prior count + the new `resource_*` tests), 0 failed.
- [ ] **Step 3: Build the board kernel.bin** — `make kernel-bin BOARD_FEATURE=board-orangepi-5b 2>&1 | tail -2` — Expected: `kernel-bin: .state/kernel.bin (...)`.
- [ ] **Step 4: Final commit** — ensure all touched files committed; message `feat(resource): RAM availability + admission gate (CLI free, _resource module, model-load gate)`.

---

## Self-Review

- **Spec coverage:** §3 report → Task 1; §3.3 admission/CAS → Task 2; §4.1 CLI `free` → Task 3; §4.2 `_resource` (available/can_fit) → Tasks 4-5; §5 model-load gate → Task 6; §7 tests (report math, saturating, admit, concurrency) → Tasks 1-2; build acceptance §9 → Task 7. Worker-buffer gate (§5 optional) intentionally omitted — YAGNI unless `llm_workers` allocates dynamically (it uses static stacks).
- **Type consistency:** `MemReport` field set identical across spec/Task 1/Task 4/Task 5 (8 fields, same order in the FFI array and MP dict keys). `Purpose::LlmModel` used in Task 2 + Task 6. `Denied{needed, available, headroom, fragmented}` consistent. `AdmitToken::leak()` defined Task 2, used Task 6.
- **Placeholder scan:** no TBD/TODO; every code step has complete code. The only adaptation note is Task 6 Step 2 (control-flow fit) and the CLI dispatch idiom (Task 3) — both reference the exact existing pattern to match rather than inventing one.
