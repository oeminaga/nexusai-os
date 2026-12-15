# Compute-Graph Engine (v1) — Design Spec

Date: 2026-08-22
Status: approved (approach A)
Sub-project: 4 of 4 in the graph-engineering program
(1 graph core [72e8ccb] → 2 task DAG runner [6ef7de5] → 3 KG for RAG
[79b218d] → 4 compute-graph engine)

## Purpose

An operator-graph IR + scheduler + executor: numeric pipelines declared
as graphs of tensors and ops, validated and topo-scheduled via
`kernel::graph`, executed with pure CPU reference kernels plus an
injectable NPU backend hook for matvec. This is the substrate future
work plugs into.

## Non-goals (v1) — explicit

- Replacing or migrating `llm_engine`/`onnx.rs` pipelines (they can
  adopt ops later, op-by-op).
- ONNX file ingestion (onnx.rs's inspector already covers summaries).
- Quantized tensors (f32 only), batching, training, op fusion,
  KV-cache semantics, 3-D+ shapes.

## Placement

- New file `src/kernel/cgraph.rs` — PURE: IR, validation/shape
  inference, scheduling (over `super::graph`), CPU kernels, executor
  over an injected backend trait. Only `alloc`/`core` +
  `super::graph` + the `libm` crate (the repo's no_std math provider,
  already used by the host-mounted `llm_numerics`). Scalar activation
  formulas mirror `llm_numerics` (`gelu_tanh`, `silu`) — duplicated
  locally with a comment naming that source of truth, so the module
  needs no kernel-internal imports beyond `super::graph`. No statics,
  no unsafe, no recursion, no public-API panics.
- Glue + CLI in `src/kernel/cli.rs` (+ a small NPU backend adapter
  either in cli.rs or a `cgraph_npu.rs` sibling if cleaner): `ai
  cgraph selftest`, `ai cgraph bench [rows cols]`.

## IR

```rust
pub const MAX_TENSORS: usize = 256;
pub const MAX_OPS: usize = 256;
pub const MAX_BUFFER_F32: usize = 1 << 20;   // 4 MiB total f32 budget

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpKind { MatVec, Add, Mul, Scale, Softmax, RmsNorm, Gelu, Silu }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TensorId(pub u16);

pub struct CgBuilder { .. }
impl CgBuilder {
    pub fn new() -> Self;
    /// 1-D `[n]` or 2-D `[rows, cols]` tensor; `is_input` marks
    /// caller-provided data (inputs AND weights/consts alike — the
    /// caller fills them in the buffer set before execute).
    pub fn tensor(&mut self, shape: &[u32], is_input: bool)
        -> Result<TensorId, CgError>;
    /// Adds an op node; `output` must be a non-input tensor written by
    /// no other op.
    pub fn op(&mut self, kind: OpKind, inputs: &[TensorId], output: TensorId)
        -> Result<(), CgError>;
    pub fn finalize(self) -> Result<CgPlan, CgError>;
}

pub struct CgPlan {
    // op schedule (topo order), tensor table with shapes + buffer
    // offsets into one flat f32 arena; opaque to callers.
}
impl CgPlan {
    pub fn buffer_len(&self) -> usize;              // arena length in f32
    pub fn tensor_span(&self, t: TensorId) -> Option<(usize, usize)>;
    pub fn op_count(&self) -> u32;
}

pub enum CgError {
    TooManyTensors, TooManyOps, BufferBudget,
    BadShape { tensor: u16 },        // rank 0 or >2, zero dim
    BadArity { op: u16 },
    ShapeMismatch { op: u16 },       // per-op shape rules violated
    OutputConflict { op: u16 },      // output is input tensor or written twice
    UnwrittenTensor { tensor: u16 }, // non-input tensor no op writes
    Cycle { op: u16 },               // witness op from graph::topo_sort
}
```

Op shape rules (validated at `op()` + `finalize`):

- `MatVec`: inputs `[w: [r,c], x: [c]]` → output `[r]`.
- `Add`/`Mul`: inputs `[a: [n], b: [n]]` → output `[n]`.
- `Scale`: inputs `[a: [n], s: [1]]` → output `[n]`.
- `Softmax`/`Gelu`/`Silu`: input `[a: [n]]` → output `[n]`.
- `RmsNorm`: inputs `[a: [n], gamma: [n]]` → output `[n]`
  (eps 1e-5, matching the LLM path's convention).

Scheduling: op-dependency graph (edge producer-op → consumer-op via
shared tensors) built with `kernel::graph`; `topo_sort` order is the
schedule; `Cycle(witness)` maps to `CgError::Cycle` (unreachable when
each tensor has one writer and outputs never feed backwards, but the
validator does not assume it — the graph decides).

## Execution

```rust
pub trait CgBackend {
    /// Offload one matvec; return false to request the CPU fallback.
    fn matvec(&mut self, w: &[f32], rows: u32, cols: u32,
              x: &[f32], out: &mut [f32]) -> bool;
}

/// Always-CPU backend (matvec returns false).
pub struct CpuOnly;

pub struct CgRunStats { pub ops_run: u32, pub npu_matvecs: u32,
                        pub cpu_matvecs: u32 }

pub fn execute(plan: &CgPlan, arena: &mut [f32], backend: &mut dyn CgBackend)
    -> Result<CgRunStats, CgError>;
```

- `arena.len() != plan.buffer_len()` → `Err(BufferBudget)`.
- Walks the schedule; MatVec goes to `backend.matvec` first, CPU
  reference on `false`. All other ops always run the CPU kernels.
- CPU kernel semantics: softmax = shifted-exp normalized (sum 1.0);
  gelu = tanh approximation and silu = x·sigmoid(x) matching the
  llm_numerics conventions; rmsnorm = a / sqrt(mean(a²)+1e-5) · gamma.
- No allocation inside `execute` beyond small locals; no panics for
  any plan produced by `finalize` (defensive `.get` on arena spans —
  inconsistent hand-built plans are impossible since `CgPlan` fields
  are private, but the executor still avoids unchecked indexing).

## Kernel/CLI glue

- NPU adapter implementing `CgBackend` over the existing fp16 matvec
  dispatch path (same entry `llm_engine`'s offload uses, single-op
  granularity, no weight caching in v1; unavailable NPU ⇒ return
  false ⇒ CPU fallback, counted in stats).
- `ai cgraph selftest` (Staged — inherits the ai-family tier; hardware-touching diagnostic family, matching `ai bench`): builds a fixed 2-layer MLP graph
  (matvec → add bias → silu → matvec → softmax, deterministic
  pseudo-random weights from a fixed seed), runs once with `CpuOnly`
  and once with the NPU adapter, prints per-run stats + max relative
  error between the two runs and PASS/FAIL at rel ≤ 0.02 (fp16
  tolerance; matches the npu selftest style).
- `ai cgraph bench [rows cols]` (Staged, same rationale): times N matvec-graph
  iterations CPU vs NPU adapter, prints µs/op (defaults 256×256).
- Journaling: `note_agent_action` counts/outcome only.

## Testing (host, real source `#[path]`-mounted next to graph.rs)

- Builder/validator: every CgError variant reachable by a minimal
  fixture; shape inference per op kind; caps.
- Scheduler: diamond dependency order; independent chains; the
  cycle-witness path via a hand-built (invalid) plan if constructible,
  else validated-unreachable is documented.
- Kernels: hand-computed fixtures per op (incl. softmax sum≈1,
  rmsnorm vs scalar reference, gelu/silu spot values); MLP end-to-end
  against a straight-line scalar computation of the same weights.
- Executor: fake backend asserting matvec routing, `false` fallback,
  stats counts; arena-length mismatch error; no-panic sweep.

Kernel gate `cargo check --target aarch64-unknown-none` clean; full
host suite green before merge.

## Build sequence (plan input)

1. IR: builder, tensor/op validation, shape rules, caps, errors; tests.
2. Scheduler over `kernel::graph` + `CgPlan` arena layout; tests.
3. CPU kernels + `execute` + `CpuOnly` + stats + fake-backend tests;
   MLP end-to-end fixture.
4. NPU adapter + `ai cgraph selftest|bench` CLI; kernel gate; board
   smoke deferred to the standing queue.
