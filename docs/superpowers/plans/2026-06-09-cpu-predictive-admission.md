# CPU Predictive Admission Gate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development or superpowers:executing-plans. Steps use `- [ ]` checkboxes.

**Goal:** Predict CPU exhaustion from the existing `metrics.rs` cpu_busy% ring and refuse automated/heavy launches (agent jobs, GUI apps, model load, pip) that would push the forecast over a threshold — with a structured reason the agent reads. Operator CLI never gated.

**Architecture:** Extend `kernel::resource` with a least-squares forecaster over a new read-only `metrics::recent_snapshots()`; stateless `try_admit_cpu(kind)` (forecast + per-kind cost ≥ threshold). Integer/fixed-point math (no float, no panic). Surfaced in `free` + `_resource`.

**Tech Stack:** Rust `no_std`, `i128` fixed-point, MicroPython C module, host tests.

**Spec:** `docs/superpowers/specs/2026-06-09-cpu-predictive-admission-design.md`. **Testability:** pure forecast math reimplemented in `tests/kernel_unit_tests.rs`; glue verified by `cargo check` (rk3588 + default + board).

---

### Task 1: `metrics::recent_snapshots` + `resource::cpu_forecast` (host-tested math)

**Files:** Modify `src/kernel/metrics.rs`, `src/kernel/resource.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Host test** (append; mirrors `resource::forecast_from`)

```rust
// Integer least-squares forecast: returns (forecast_pct, slope_micro, n).
fn cpu_forecast_from(samples: &[(u64, u32)]) -> (u32, i64, usize) {
    let n = samples.len();
    if n < 2 {
        let now = samples.last().map(|s| s.1).unwrap_or(0);
        return (now, 0, n);
    }
    let (mut st, mut sv, mut stv, mut stt) = (0i128, 0i128, 0i128, 0i128);
    for &(t, v) in samples {
        let (t, v) = (t as i128, v as i128);
        st += t; sv += v; stv += t * v; stt += t * t;
    }
    let n128 = n as i128;
    let den = n128 * stt - st * st;
    let now = samples[samples.len() - 1].1;
    if den == 0 {
        return (now, 0, n);
    }
    let num = n128 * stv - st * sv;                 // slope = num/den  (% per tick)
    let slope_micro = ((num * 1_000_000) / den) as i64;
    let t_old = samples[0].0 as i128;
    let t_new = samples[samples.len() - 1].0 as i128;
    let span = t_new - t_old;                        // forecast one window ahead
    let projected = now as i128 + (num * span) / den;
    let forecast = projected.clamp(0, 100) as u32;
    (forecast, slope_micro, n)
}

#[test]
fn cpu_forecast_rising_falling_flat() {
    // rising 10,20,30,40 over t=0,10,20,30 → slope +1%/tick, forecast=40+1*30=70
    let (f, s, _) = cpu_forecast_from(&[(0,10),(10,20),(20,30),(30,40)]);
    assert!(s > 0 && f == 70, "rising: f={f} s={s}");
    let (f2, s2, _) = cpu_forecast_from(&[(0,40),(10,30),(20,20),(30,10)]);
    assert!(s2 < 0 && f2 == 0, "falling clamps to 0: f={f2} s={s2}");
    let (f3, s3, _) = cpu_forecast_from(&[(0,50),(10,50),(20,50)]);
    assert!(s3 == 0 && f3 == 50, "flat: f={f3} s={s3}");
}

#[test]
fn cpu_forecast_degenerate_and_overflow_safe() {
    assert_eq!(cpu_forecast_from(&[]).0, 0);
    assert_eq!(cpu_forecast_from(&[(5, 42)]), (42, 0, 1)); // <2 samples
    // large ticks: i128 keeps it correct, no panic
    let (f, _, _) = cpu_forecast_from(&[(1_000_000_000_000, 60), (1_000_000_000_060, 90)]);
    assert!(f >= 90 && f <= 100);
}
```

- [ ] **Step 2: Run** `cargo test-host cpu_forecast` → PASS (pure local math).
- [ ] **Step 3: Add `recent_snapshots` to `metrics.rs`** (after `latest_snapshot`):

```rust
/// Copy up to `out.len()` most-recent snapshots, NEWEST FIRST, without
/// consuming them (does not touch the drain tail). Returns the count written.
pub fn recent_snapshots(out: &mut [TimestampedSnapshot]) -> usize {
    let head = RING.head.load(Ordering::Acquire);
    let valid = core::cmp::min(head, METRICS_HISTORY_LEN);
    let n = core::cmp::min(out.len(), valid);
    for i in 0..n {
        let slot = head.wrapping_sub(1).wrapping_sub(i) % METRICS_HISTORY_LEN;
        // Safety: single-producer; read-only POD copy, best-effort telemetry.
        out[i] = unsafe { (*RING.slots.get())[slot] };
    }
    n
}
```

- [ ] **Step 4: Add forecaster to `resource.rs`** (mirror `cpu_forecast_from`):

```rust
use crate::kernel::metrics;

pub const CPU_FORECAST_WINDOW: usize = 16;

#[derive(Clone, Copy)]
pub struct CpuForecast {
    pub now_pct: u32,
    pub forecast_pct: u32,
    pub slope_micro: i64,
    pub n_samples: usize,
}

fn forecast_from(samples: &[(u64, u32)]) -> CpuForecast {
    let n = samples.len();
    if n < 2 {
        let now = samples.last().map(|s| s.1).unwrap_or(0);
        return CpuForecast { now_pct: now, forecast_pct: now, slope_micro: 0, n_samples: n };
    }
    let (mut st, mut sv, mut stv, mut stt) = (0i128, 0i128, 0i128, 0i128);
    for &(t, v) in samples {
        let (t, v) = (t as i128, v as i128);
        st += t; sv += v; stv += t * v; stt += t * t;
    }
    let n128 = n as i128;
    let den = n128 * stt - st * st;
    let now = samples[n - 1].1;
    if den == 0 {
        return CpuForecast { now_pct: now, forecast_pct: now, slope_micro: 0, n_samples: n };
    }
    let num = n128 * stv - st * sv;
    let slope_micro = ((num * 1_000_000) / den) as i64;
    let span = samples[n - 1].0 as i128 - samples[0].0 as i128;
    let projected = now as i128 + (num * span) / den;
    CpuForecast {
        now_pct: now,
        forecast_pct: projected.clamp(0, 100) as u32,
        slope_micro,
        n_samples: n,
    }
}

pub fn cpu_forecast() -> CpuForecast {
    let mut buf = [metrics::TimestampedSnapshot::zero(); CPU_FORECAST_WINDOW];
    let n = metrics::recent_snapshots(&mut buf);
    // recent_snapshots returns NEWEST FIRST; forecast_from wants OLDEST FIRST.
    let mut samples = [(0u64, 0u32); CPU_FORECAST_WINDOW];
    for i in 0..n {
        let s = buf[n - 1 - i];
        samples[i] = (s.uptime_ticks, s.snapshot.cpu_busy_percent);
    }
    forecast_from(&samples[..n])
}
```

(Note: `TimestampedSnapshot::zero()` and field access must be `pub` — verify; `zero()` is already used in metrics, expose `pub` if needed.)

- [ ] **Step 5: Verify** `cargo check --target aarch64-unknown-none` + `--features display-native-rk3588s` → Finished; `cargo test-host cpu_forecast` → PASS.
- [ ] **Step 6: Commit** `feat(resource): CPU utilization forecaster over metrics ring`.

---

### Task 2: `LaunchKind` + cost table + `try_admit_cpu`/`would_admit_cpu`

**Files:** Modify `src/kernel/resource.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Host test** (threshold logic)

```rust
fn cpu_admits(forecast: u32, cost: u32, threshold: u32) -> bool {
    forecast.saturating_add(cost) < threshold
}
#[test]
fn cpu_admit_threshold() {
    assert!(!cpu_admits(70, 35, 90)); // 105 ≥ 90 → deny
    assert!(cpu_admits(50, 15, 90));  // 65 < 90 → admit
    assert!(!cpu_admits(80, 10, 90)); // 90 ≥ 90 → deny (boundary)
}
```

- [ ] **Step 2: Run** `cargo test-host cpu_admit_threshold` → PASS.
- [ ] **Step 3: Add to `resource.rs`**

```rust
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind { AgentJob, GuiApp, ModelLoad, Pip, Worker }

const CPU_COST_PCT: [u32; 5] = [20, 15, 35, 20, 10];
const CPU_EXHAUSTION_THRESHOLD_PCT: u32 = 90;

fn cpu_cost(kind: LaunchKind) -> u32 {
    CPU_COST_PCT[kind as usize]
}

#[derive(Clone, Copy)]
pub struct CpuDenied {
    pub now_pct: u32,
    pub forecast_pct: u32,
    pub projected_pct: u32,
    pub slope_micro: i64,
    pub threshold_pct: u32,
    pub kind: LaunchKind,
}

/// Refuse iff forecast + cost(kind) >= threshold. Stateless, alloc-free, no panic.
pub fn try_admit_cpu(kind: LaunchKind) -> Result<(), CpuDenied> {
    let f = cpu_forecast();
    let projected = f.forecast_pct.saturating_add(cpu_cost(kind));
    if projected >= CPU_EXHAUSTION_THRESHOLD_PCT {
        return Err(CpuDenied {
            now_pct: f.now_pct,
            forecast_pct: f.forecast_pct,
            projected_pct: projected,
            slope_micro: f.slope_micro,
            threshold_pct: CPU_EXHAUSTION_THRESHOLD_PCT,
            kind,
        });
    }
    Ok(())
}

pub fn would_admit_cpu(kind: LaunchKind) -> bool {
    try_admit_cpu(kind).is_ok()
}
```

- [ ] **Step 4: Verify** both `cargo check` + `cargo test-host cpu_` → all PASS.
- [ ] **Step 5: Commit** `feat(resource): stateless predictive CPU admission (try_admit_cpu)`.

---

### Task 3: Gate the four automated launch sites

**Files:** `src/kernel/agent_control.rs`, `src/kernel/cli.rs`, `src/kernel/llm_engine.rs`.

- [ ] **Step 1: agent jobs** — at the top of `queue_background_job` (after the existing dedupe/guard, before it commits the job), add:

```rust
if let Err(d) = crate::kernel::resource::try_admit_cpu(crate::kernel::resource::LaunchKind::AgentJob) {
    log_cpu_refusal("agent job", &d);
    return BackgroundJobQueueResult::Deferred; // use the existing "not queued" variant
}
```
(Use whatever `BackgroundJobQueueResult` variant already signals "not queued now"; if none, add `Deferred`. `log_cpu_refusal` = a small shared helper, see Step 4.)

- [ ] **Step 2: GUI-app launch** — in `queue_pending_generated_gui_launch`, before setting the pending flag:

```rust
if let Err(d) = kernel::resource::try_admit_cpu(kernel::resource::LaunchKind::GuiApp) {
    // print structured reason; do not queue
    // (caller treats false as "not queued")
    return false;
}
```

- [ ] **Step 3: model load** — in `llm_engine` next to the RAM `try_admit` (the block added by the RAM plan), add before the allocation:

```rust
if let Err(d) = crate::kernel::resource::try_admit_cpu(crate::kernel::resource::LaunchKind::ModelLoad) {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write("nexusai: model load deferred — CPU exhaustion predicted (now ".as_bytes());
    uart.write_dec(d.now_pct); uart.write("% → ".as_bytes());
    uart.write_dec(d.projected_pct); uart.write_line("%)");
    return Err(EngineErrorCode::MemoryBudgetExceeded);
}
```

- [ ] **Step 4: pip** — at the top of `handle_pip_command` (after parsing it's an install), add the same `try_admit_cpu(Pip)` guard, printing the reason and returning early.

- [ ] **Step 5: shared refusal logger** (in `resource.rs`, used where a `Uart` isn't handy):

```rust
pub fn log_cpu_denied(label: &str, d: &CpuDenied) {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write("nexusai: ".as_bytes());
    uart.write(label.as_bytes());
    uart.write(" deferred — CPU exhaustion predicted (now ".as_bytes());
    uart.write_dec(d.now_pct);
    uart.write("% forecast ".as_bytes());
    uart.write_dec(d.forecast_pct);
    uart.write("% +cost ".as_bytes());
    uart.write_dec(d.projected_pct);
    uart.write("% ≥ ".as_bytes());
    uart.write_dec(d.threshold_pct);
    uart.write_line("%)");
}
```
(Replace the inline prints in Steps 1-4 with `kernel::resource::log_cpu_denied(...)` where convenient.)

- [ ] **Step 6: Verify** `cargo check` rk3588 + default + `--features board-orangepi-5b` → Finished (fix any non-exhaustive match on the new `BackgroundJobQueueResult` variant if added).
- [ ] **Step 7: Commit** `feat(resource): gate agent-job/GUI/model/pip launches on CPU forecast`.

---

### Task 4: Surfaces — `free` CPU line + `_resource` cpu fields + `can_launch`

**Files:** `src/kernel/cli.rs` (`cli_free`), `src/kernel/python.rs` (FFI), `micropython_port/nexusai_mp.c`.

- [ ] **Step 1: `cli_free`** — append after the RAM lines:

```rust
let cf = kernel::resource::cpu_forecast();
write_bytes(uart, b"CPU        now=");
write_u64(uart, cf.now_pct as u64);
write_bytes(uart, b"% forecast=");
write_u64(uart, cf.forecast_pct as u64);
write_bytes(uart, b"% slope_micro=");
// signed slope
if cf.slope_micro < 0 { write_bytes(uart, b"-"); }
write_u64(uart, cf.slope_micro.unsigned_abs());
uart.write_line("/tick");
```

- [ ] **Step 2: python.rs FFI** — extend the report array to 11 slots (append cpu_now, cpu_forecast, cpu_slope_micro as u64; slope as i64 bit-cast to u64) and add:

```rust
#[no_mangle]
pub unsafe extern "C" fn nexusai_resource_would_admit_cpu(kind: u32) -> u32 {
    let k = match kind {
        0 => crate::kernel::resource::LaunchKind::AgentJob,
        1 => crate::kernel::resource::LaunchKind::GuiApp,
        2 => crate::kernel::resource::LaunchKind::ModelLoad,
        3 => crate::kernel::resource::LaunchKind::Pip,
        _ => crate::kernel::resource::LaunchKind::Worker,
    };
    if crate::kernel::resource::would_admit_cpu(k) { 1 } else { 0 }
}
```
Extend `nexusai_resource_report` to write 11 u64s: `[...8 RAM..., cpu_now, cpu_forecast, cpu_slope_micro_as_u64]`.

- [ ] **Step 3: `_resource` MP module** — bump the report buffer to `uint64_t v[11]`, add the 3 keys (`cpu_now`,`cpu_forecast`,`cpu_slope_micro`), and add:

```c
extern uint32_t nexusai_resource_would_admit_cpu(uint32_t kind);
static mp_obj_t resource_can_launch_fn(mp_obj_t kind_obj) {
    const char *s = mp_obj_str_get_str(kind_obj);
    uint32_t k = 0; // agent_job default
    if (!strcmp(s,"gui_app")) k=1; else if (!strcmp(s,"model")) k=2;
    else if (!strcmp(s,"pip")) k=3; else if (!strcmp(s,"worker")) k=4;
    return nexusai_resource_would_admit_cpu(k) ? mp_const_true : mp_const_false;
}
static MP_DEFINE_CONST_FUN_OBJ_1(resource_can_launch_obj, resource_can_launch_fn);
// add to resource_module_globals_table:
//   { MP_ROM_QSTR(MP_QSTR_can_launch), MP_ROM_PTR(&resource_can_launch_obj) },
```

- [ ] **Step 4: Verify** `cargo build --target aarch64-unknown-none` (compiles C + new QSTRs) → Finished.
- [ ] **Step 5: Commit** `feat(resource): surface CPU forecast in free + _resource (can_launch)`.

---

### Task 5: Full verification + kernel.bin

- [ ] **Step 1:** `cargo check` rk3588 + default + `board-orangepi-5b` → all Finished.
- [ ] **Step 2:** `cargo test-host 2>&1 | tail -5` → all pass incl. `cpu_forecast_*`, `cpu_admit_threshold`.
- [ ] **Step 3:** `make kernel-bin BOARD_FEATURE=board-orangepi-5b` → kernel.bin written.
- [ ] **Step 4: Commit** `feat(resource): CPU predictive admission gate (forecast + free/_resource + gates)`.

---

## Self-Review

- **Spec coverage:** forecaster §3.2 → T1; cost+admit §3.3-3.4 → T2; gates §4 → T3; surfaces §5 → T4; tests §7 → T1-2; acceptance §9 → T5. ✓
- **Type consistency:** `CpuForecast{now_pct,forecast_pct,slope_micro,n_samples}`, `LaunchKind` (5, order = cost table index), `CpuDenied`, `try_admit_cpu`/`would_admit_cpu` consistent across T2/T3/T4. FFI report grows 8→11 slots; MP `v[11]` matches. ✓
- **Placeholder scan:** cost numbers concrete; the only "verify" notes (T1 Step 4 `pub` on `TimestampedSnapshot`/`zero()`, T3 Step 1 `BackgroundJobQueueResult` variant) reference real existing symbols to check, not invented ones. ✓
