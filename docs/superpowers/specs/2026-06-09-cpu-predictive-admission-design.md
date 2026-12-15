# CPU Predictive Admission Gate — Design Spec

**Date:** 2026-06-09
**Status:** Approved (approach ①: forecast over the metrics ring + per-purpose cost; stateless, no reservation)
**Builds on:** `2026-06-09-ram-resource-manager-design.md` (same `kernel::resource` module).

## 1. Goal

Predict CPU exhaustion *before it happens* and refuse to admit **automated/heavy
launches** when the forecast says they'd push the system over a threshold — returning a
structured reason the on-device agent can act on ("now 85%, +12%/s, →97% in ~2s → defer").
The interactive operator CLI is **never** gated.

It reuses the existing `metrics.rs` 64-sample `cpu_busy_percent` ring as the history source —
no new sampling. Per the chosen model this is **forecast + cost** and **stateless** (no
committed-CPU counter; that reservation variant was explicitly not chosen).

## 2. Non-goals

- No committed-CPU reservation counter (burst-of-simultaneous-admits protection is out —
  the forecast + single-task cost is the agreed model).
- No per-core or scheduler-ready-queue modelling.
- No auto-defer/retry (refuse is terminal; the caller re-tries later if it wants).
- Operator CLI commands are never gated.

## 3. Architecture

Extends **`src/kernel/resource.rs`** with a CPU forecaster that reads `metrics.rs`. One new
read-only accessor is added to `metrics.rs`; everything else lives in `resource.rs`.

```
 metrics.rs RING ──recent_cpu_samples()──▶ resource::cpu_forecast(H)
   (cpu_busy% history)                         │
                                               ▼
                          try_admit_cpu(kind) ── forecast + cost(kind) ≥ threshold?
                                               │            │
                                  Ok(()) ◀─────┘            └──▶ Err(CpuDenied{...})
                                               │
   gate sites: agent-job submit · GUI-app launch · model load · pip install
   surfaces:  `free` (cpu now/forecast/slope) · `_resource.available()` + can_launch()
```

### 3.1 metrics.rs addition (read-only)

```rust
/// Copy up to `out.len()` most-recent snapshots, NEWEST FIRST, without
/// consuming them (does not touch the drain tail, so it coexists with
/// `drain_snapshots`). Returns the count written.
pub fn recent_snapshots(out: &mut [TimestampedSnapshot]) -> usize;
```

Reads `slots[(head-1-i) % LEN]` for `i in 0..min(out.len(), min(head, LEN))`. Best-effort
(single-producer; a torn POD read is acceptable telemetry).

### 3.2 Forecaster (resource.rs) — pure, host-tested

```rust
pub struct CpuForecast {
    pub now_pct: u32,        // most recent cpu_busy_percent
    pub forecast_pct: u32,   // projected one window-span ahead, clamped 0..=100
    pub slope_micro: i64,    // micro-percent per tick (signed); 0 if <2 samples
    pub n_samples: usize,    // samples used
}
pub fn cpu_forecast() -> CpuForecast;
```

- Pull up to `CPU_FORECAST_WINDOW` (= 16) recent snapshots via `recent_snapshots`.
- Build `(t_i = uptime_ticks, v_i = cpu_busy_percent)`. **Integer least-squares** slope:
  `slope = (n·Σ(t·v) − Σt·Σv) / (n·Σ(t²) − (Σt)²)` computed in `i128`, stored as
  `slope_micro` = slope × 1_000_000 (fixed-point, no float).
- **Frequency-independent horizon:** `window_span = t_newest − t_oldest`. Forecast one
  window ahead: `forecast = clamp(now + slope·window_span, 0, 100)`. (If `<2` samples or
  `window_span == 0`: `slope=0`, `forecast=now`.)

### 3.3 Per-launch CPU cost (tunable consts)

```rust
pub enum LaunchKind { AgentJob, GuiApp, ModelLoad, Pip, Worker }
// expected steady CPU% a launch of this kind adds; heuristic, tune on hardware.
const CPU_COST_PCT: [u32; 5] = [20, 15, 35, 20, 10]; // AgentJob,GuiApp,ModelLoad,Pip,Worker
const CPU_EXHAUSTION_THRESHOLD_PCT: u32 = 90;
```

### 3.4 Admission (stateless)

```rust
pub struct CpuDenied {
    pub now_pct: u32,
    pub forecast_pct: u32,
    pub projected_pct: u32,   // forecast + cost(kind)
    pub slope_micro: i64,
    pub threshold_pct: u32,
    pub kind: LaunchKind,
}
/// Refuse iff forecast + cost(kind) >= threshold.
pub fn try_admit_cpu(kind: LaunchKind) -> Result<(), CpuDenied>;
/// Non-reserving probe for agent pre-flight.
pub fn would_admit_cpu(kind: LaunchKind) -> bool;
```

`try_admit_cpu` is allocation-free, lock-free, never panics, returns a value (no token —
nothing is reserved). `would_admit_cpu` is the agent's pre-flight (same predicate).

## 4. Gate wiring (automated launches only)

| Site | File | Call |
|------|------|------|
| Agent background jobs | `agent_control::queue_background_job` | `try_admit_cpu(AgentJob)` → on `Err`, return a `QueueResult` "deferred: predicted CPU exhaustion" + log |
| GUI-app synth/launch | `cli::queue_pending_generated_gui_launch` | `try_admit_cpu(GuiApp)` → on `Err`, skip queueing + print the structured reason |
| Model load | `llm_engine` (next to the RAM `try_admit`) | `try_admit_cpu(ModelLoad)` → on `Err`, return `MemoryBudgetExceeded`* + log |
| pip install | `cli::handle_pip_command` | `try_admit_cpu(Pip)` → on `Err`, print the reason, abort install |

\* Model load reuses `MemoryBudgetExceeded` (no new enum variant); the structured CPU reason
goes to the log line. Worker spawn is **not** wired in v1 (workers are statically core-pinned,
not dynamically "added" — YAGNI; the API supports it if that changes).

**Never gated:** the operator CLI dispatch in `cli.rs` (status/fs/free/python/etc.). The
gate is only at the four automated chokepoints above.

## 5. Surfaces

- **`free`/`meminfo` CLI** — append a CPU line: `CPU now=NN% forecast=NN% slope=±N.NNN%/Ktick`.
- **`_resource.available()`** — add keys `cpu_now`, `cpu_forecast`, `cpu_slope_micro`.
- **`_resource.can_launch(kind_str)`** → bool — agent pre-flight; `kind_str` ∈
  {"agent_job","gui_app","model","pip","worker"} (maps to `LaunchKind`, unknown → `Generic`
  treated as `AgentJob` cost). Backed by `nexusai_resource_would_admit_cpu(u32 kind)` FFI.

## 6. Error handling

- Forecast never panics; `<2` samples ⇒ `slope=0, forecast=now` (no spurious refusals at
  boot when the ring is cold).
- `i128` intermediates prevent overflow in the least-squares sums; division guards `den==0`.
- Refusals are values, surfaced as structured reasons + a log line — no aborts.
- Fail-safe direction: if history is missing/flat, the gate admits (never falsely blocks).

## 7. Testing (host: `cargo test-host`)

Mirror the pure forecast math in `tests/kernel_unit_tests.rs` (bin not importable):
1. **Rising load** → positive slope, `forecast > now`.
2. **Falling load** → negative slope, `forecast < now`.
3. **Flat load** → slope ≈ 0, `forecast == now`.
4. **<2 samples** → slope 0, forecast = the single value (no NaN/overflow).
5. **Admit threshold:** forecast 70% + ModelLoad cost 35 = 105 ≥ 90 → denied;
   forecast 50% + GuiApp 15 = 65 < 90 → admitted.
6. **Overflow safety:** large `uptime_ticks` (~1e12) values → `i128` math stays correct, no panic.

## 8. Files touched

| File | Change |
|------|--------|
| `src/kernel/metrics.rs` | **add** `recent_snapshots()` read-only accessor |
| `src/kernel/resource.rs` | **add** `CpuForecast`, `cpu_forecast()`, `LaunchKind`, cost table, `try_admit_cpu`, `would_admit_cpu`, `CpuDenied` |
| `src/kernel/cli.rs` | extend `cli_free` with the CPU line; gate `queue_pending_generated_gui_launch` + `handle_pip_command` |
| `src/kernel/agent_control.rs` | gate `queue_background_job` |
| `src/kernel/llm_engine.rs` | add `try_admit_cpu(ModelLoad)` next to the RAM gate |
| `src/kernel/python.rs` | FFI: extend `nexusai_resource_report` (3 cpu fields) + `nexusai_resource_would_admit_cpu(kind)` |
| `micropython_port/nexusai_mp.c` | extend `_resource.available()` dict + add `can_launch(kind)` |
| `tests/kernel_unit_tests.rs` | the 6 tests above |

## 9. Acceptance

- `cargo check` (rk3588 + default + board) clean; `cargo test-host` green incl. the forecast tests.
- `free` shows the CPU forecast line; `_resource.available()` has the cpu_* keys;
  `_resource.can_launch("model")` agrees with `try_admit_cpu(ModelLoad)`.
- Under (simulated) rising load, an automated launch is refused with a structured reason;
  the operator CLI still runs everything.
- No regression: existing metrics/htop/RAM-gate behavior unchanged.
