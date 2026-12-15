# Compute-Graph Engine (v1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `src/kernel/cgraph.rs` — operator-graph IR (8 ops, f32, 1-D/2-D), validation + topo scheduling over `kernel::graph`, CPU reference kernels, executor with an injectable NPU matvec backend — plus `ai cgraph selftest|bench` CLI.

**Architecture:** Pure core in `cgraph.rs` (host-mounted next to graph.rs, nested-sibling `#[path]` idiom). Arena execution: one flat `&mut [f32]` holding every tensor at a plan-assigned offset; element-wise ops use indexed access (single borrow), matvec uses a pre-sized scratch for the output span. CLI owns the NPU adapter.

**Tech Stack:** Rust no_std + alloc + `libm` (repo's math provider); `kernel::graph`; existing NPU fp16 matvec dispatch for the adapter.

**Spec:** `docs/superpowers/specs/2026-08-22-compute-graph-engine-design.md`

## Global Constraints

- `cgraph.rs` imports only `alloc::*`, `core::*`, `super::graph`, `libm`. No statics, no unsafe, no recursion, no panics on any public-API input.
- Exact caps: `MAX_TENSORS = 256`, `MAX_OPS = 256`, `MAX_BUFFER_F32 = 1 << 20`.
- Shapes: rank 1 (`[n]`) or 2 (`[rows, cols]`), all dims ≥ 1. Op shape rules exactly per spec (MatVec `[r,c]×[c]→[r]`; Add/Mul `[n],[n]→[n]`; Scale `[n],[1]→[n]`; Softmax/Gelu/Silu `[n]→[n]`; RmsNorm `[n],[n]→[n]`, eps 1e-5).
- Kernel formulas: softmax = shifted-exp normalized; gelu = tanh approx `0.5·x·(1+tanh(0.79788456·(x+0.044715·x³)))`; silu = `x/(1+exp(−x))`; rmsnorm = `a/sqrt(mean(a²)+1e-5)·gamma` — mirroring `llm_numerics` (comment names it as source of truth).
- Host tests: filter `cargo test-host --quiet cg_`. Kernel gate `cargo check --target aarch64-unknown-none` clean after every task. Full suite green before merge. Commits end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: IR — builder, validation, errors

**Files:**
- Create: `src/kernel/cgraph.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod cgraph;` alphabetically, after `pub mod camstream;` region — keep alphabetical, near `cli`)
- Test: `tests/kernel_unit_tests.rs` (append nested mount + `mod cg_tests`)

**Interfaces:**
- Produces: `OpKind{MatVec,Add,Mul,Scale,Softmax,RmsNorm,Gelu,Silu}`, `TensorId(pub u16)`, `CgError{TooManyTensors,TooManyOps,BufferBudget,BadShape{tensor:u16},BadArity{op:u16},ShapeMismatch{op:u16},OutputConflict{op:u16},UnwrittenTensor{tensor:u16},Cycle{op:u16}}` (all Copy+PartialEq+Eq+Debug), `CgBuilder::{new, tensor(&mut self,&[u32],bool)->Result<TensorId,CgError>, op(&mut self,OpKind,&[TensorId],TensorId)->Result<(),CgError>}`, consts. (`finalize` lands in Task 2 — Task 1's tests only exercise builder-side validation.)

- [ ] **Step 1: Write the failing tests** — append at END of `tests/kernel_unit_tests.rs`:

```rust
// ── kernel::cgraph host tests (real source; graph as nested sibling) ────────
#[allow(dead_code)]
#[path = "."]
mod kernel_cg_host {
    #[path = "../src/kernel/graph.rs"]
    pub mod graph;
    #[path = "../src/kernel/cgraph.rs"]
    pub mod cgraph;
}

mod cg_tests {
    use super::kernel_cg_host::cgraph::*;

    #[test]
    fn cg_tensor_shapes_validated() {
        let mut b = CgBuilder::new();
        let t = b.tensor(&[4], true).unwrap();
        assert_eq!(t, TensorId(0));
        assert!(b.tensor(&[2, 3], true).is_ok());
        assert_eq!(b.tensor(&[], true), Err(CgError::BadShape { tensor: 2 }));
        assert_eq!(b.tensor(&[1, 2, 3], true), Err(CgError::BadShape { tensor: 2 }));
        assert_eq!(b.tensor(&[0], true), Err(CgError::BadShape { tensor: 2 }));
    }

    #[test]
    fn cg_budget_and_caps() {
        let mut b = CgBuilder::new();
        // One tensor over the f32 budget.
        assert_eq!(
            b.tensor(&[1 << 21], true),
            Err(CgError::BufferBudget)
        );
        // Tensor-count cap.
        let mut b = CgBuilder::new();
        for _ in 0..MAX_TENSORS {
            b.tensor(&[1], true).unwrap();
        }
        assert_eq!(b.tensor(&[1], true), Err(CgError::TooManyTensors));
    }

    #[test]
    fn cg_op_shape_rules() {
        let mut b = CgBuilder::new();
        let w = b.tensor(&[3, 4], true).unwrap();
        let x = b.tensor(&[4], true).unwrap();
        let y = b.tensor(&[3], false).unwrap();
        let z = b.tensor(&[4], false).unwrap();
        let s = b.tensor(&[1], true).unwrap();
        b.op(OpKind::MatVec, &[w, x], y).unwrap();
        // Wrong matvec x length.
        let bad = b.tensor(&[5], true).unwrap();
        let out2 = b.tensor(&[3], false).unwrap();
        assert_eq!(
            b.op(OpKind::MatVec, &[w, bad], out2),
            Err(CgError::ShapeMismatch { op: 1 })
        );
        // Add needs equal lengths.
        assert_eq!(
            b.op(OpKind::Add, &[x, s], z),
            Err(CgError::ShapeMismatch { op: 1 })
        );
        // Scale wants scalar second input.
        b.op(OpKind::Scale, &[x, s], z).unwrap();
        // Arity errors.
        let out3 = b.tensor(&[4], false).unwrap();
        // Two ops committed so far (MatVec, Scale) — failed attempts do
        // not consume an op index, so these report op index 2.
        assert_eq!(
            b.op(OpKind::Softmax, &[x, x], out3),
            Err(CgError::BadArity { op: 2 })
        );
        assert_eq!(
            b.op(OpKind::MatVec, &[w], out3),
            Err(CgError::BadArity { op: 2 })
        );
    }

    #[test]
    fn cg_output_conflicts() {
        let mut b = CgBuilder::new();
        let x = b.tensor(&[4], true).unwrap();
        let y = b.tensor(&[4], false).unwrap();
        // Output may not be an input-flagged tensor.
        assert_eq!(
            b.op(OpKind::Gelu, &[y], x),
            Err(CgError::OutputConflict { op: 0 })
        );
        b.op(OpKind::Gelu, &[x], y).unwrap();
        // Output written twice.
        assert_eq!(
            b.op(OpKind::Silu, &[x], y),
            Err(CgError::OutputConflict { op: 1 })
        );
        // Op-count cap.
        let mut b = CgBuilder::new();
        let x = b.tensor(&[1], true).unwrap();
        for _ in 0..MAX_OPS {
            let o = b.tensor(&[1], false).unwrap();
            b.op(OpKind::Gelu, &[x], o).unwrap();
        }
        let o = b.tensor(&[1], false).unwrap();
        assert_eq!(b.op(OpKind::Gelu, &[x], o), Err(CgError::TooManyOps));
    }

    #[test]
    fn cg_builder_no_panic_sweep() {
        let mut b = CgBuilder::new();
        // Unknown tensor ids in op() must error, not panic.
        let x = b.tensor(&[2], true).unwrap();
        let y = b.tensor(&[2], false).unwrap();
        assert_eq!(
            b.op(OpKind::Add, &[x, TensorId(99)], y),
            Err(CgError::BadShape { tensor: 99 })
        );
        assert_eq!(
            b.op(OpKind::Gelu, &[x], TensorId(500)),
            Err(CgError::BadShape { tensor: 500 })
        );
        let _ = b.tensor(&[u32::MAX, u32::MAX], true); // overflow-safe budget math
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet cg_` → compile FAIL.

- [ ] **Step 3: Implement** — create `src/kernel/cgraph.rs`:

```rust
//! Compute-graph engine v1: operator IR + topo schedule + arena executor.
//!
//! PURE module — `alloc`/`core` + sibling `graph` + `libm` only.  No
//! statics, no unsafe, no recursion, no panics from public API.  Kernel
//! formulas mirror `llm_numerics` (gelu_tanh / silu / rmsnorm) — that
//! module is the source of truth for the math; this one keeps local
//! scalar copies so it stays host-mountable without kernel deps.
//! Spec: docs/superpowers/specs/2026-08-22-compute-graph-engine-design.md

use alloc::vec::Vec;

pub const MAX_TENSORS: usize = 256;
pub const MAX_OPS: usize = 256;
/// Total f32 arena budget (1M f32 = 4 MiB).
pub const MAX_BUFFER_F32: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpKind {
    MatVec,
    Add,
    Mul,
    Scale,
    Softmax,
    RmsNorm,
    Gelu,
    Silu,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TensorId(pub u16);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CgError {
    TooManyTensors,
    TooManyOps,
    BufferBudget,
    /// Bad rank/zero dim at creation, or an op referenced a tensor id
    /// that does not exist (payload = the offending id).
    BadShape { tensor: u16 },
    BadArity { op: u16 },
    ShapeMismatch { op: u16 },
    OutputConflict { op: u16 },
    UnwrittenTensor { tensor: u16 },
    Cycle { op: u16 },
}

#[derive(Clone, Copy)]
struct TensorMeta {
    dims: [u32; 2],
    rank: u8,
    is_input: bool,
    /// f32 offset into the arena; assigned at creation (running total).
    offset: usize,
    len: usize,
}

impl TensorMeta {
    fn is_vec(&self) -> bool {
        self.rank == 1
    }
    fn n(&self) -> u32 {
        self.dims[0]
    }
}

#[derive(Clone)]
struct OpNode {
    kind: OpKind,
    inputs: Vec<u16>,
    output: u16,
}

pub struct CgBuilder {
    tensors: Vec<TensorMeta>,
    ops: Vec<OpNode>,
    written: Vec<bool>, // parallel to tensors
    total_f32: usize,
}

impl CgBuilder {
    pub fn new() -> Self {
        Self {
            tensors: Vec::new(),
            ops: Vec::new(),
            written: Vec::new(),
            total_f32: 0,
        }
    }

    pub fn tensor(&mut self, shape: &[u32], is_input: bool) -> Result<TensorId, CgError> {
        let id = self.tensors.len() as u16;
        if self.tensors.len() >= MAX_TENSORS {
            return Err(CgError::TooManyTensors);
        }
        let (rank, dims) = match shape {
            [n] => (1u8, [*n, 1]),
            [r, c] => (2u8, [*r, *c]),
            _ => return Err(CgError::BadShape { tensor: id }),
        };
        if dims[0] == 0 || dims[1] == 0 {
            return Err(CgError::BadShape { tensor: id });
        }
        let len = (dims[0] as usize)
            .checked_mul(dims[1] as usize)
            .ok_or(CgError::BufferBudget)?;
        let total = self
            .total_f32
            .checked_add(len)
            .ok_or(CgError::BufferBudget)?;
        if total > MAX_BUFFER_F32 {
            return Err(CgError::BufferBudget);
        }
        self.tensors.push(TensorMeta {
            dims,
            rank,
            is_input,
            offset: self.total_f32,
            len,
        });
        self.written.push(false);
        self.total_f32 = total;
        Ok(TensorId(id))
    }

    fn meta(&self, t: TensorId) -> Result<TensorMeta, CgError> {
        self.tensors
            .get(t.0 as usize)
            .copied()
            .ok_or(CgError::BadShape { tensor: t.0 })
    }

    pub fn op(
        &mut self,
        kind: OpKind,
        inputs: &[TensorId],
        output: TensorId,
    ) -> Result<(), CgError> {
        let op_index = self.ops.len() as u16;
        if self.ops.len() >= MAX_OPS {
            return Err(CgError::TooManyOps);
        }
        let expected_arity: usize = match kind {
            OpKind::MatVec | OpKind::Add | OpKind::Mul | OpKind::Scale | OpKind::RmsNorm => 2,
            OpKind::Softmax | OpKind::Gelu | OpKind::Silu => 1,
        };
        if inputs.len() != expected_arity {
            return Err(CgError::BadArity { op: op_index });
        }
        let out = self.meta(output)?;
        let ins: Vec<TensorMeta> = {
            let mut v = Vec::new();
            for t in inputs {
                v.push(self.meta(*t)?);
            }
            v
        };
        let shape_ok = match kind {
            OpKind::MatVec => {
                ins[0].rank == 2
                    && ins[1].is_vec()
                    && out.is_vec()
                    && ins[1].n() == ins[0].dims[1]
                    && out.n() == ins[0].dims[0]
            }
            OpKind::Add | OpKind::Mul | OpKind::RmsNorm => {
                ins[0].is_vec()
                    && ins[1].is_vec()
                    && out.is_vec()
                    && ins[0].n() == ins[1].n()
                    && out.n() == ins[0].n()
            }
            OpKind::Scale => {
                ins[0].is_vec()
                    && ins[1].is_vec()
                    && ins[1].n() == 1
                    && out.is_vec()
                    && out.n() == ins[0].n()
            }
            OpKind::Softmax | OpKind::Gelu | OpKind::Silu => {
                ins[0].is_vec() && out.is_vec() && out.n() == ins[0].n()
            }
        };
        if !shape_ok {
            return Err(CgError::ShapeMismatch { op: op_index });
        }
        if out.is_input || self.written[output.0 as usize] {
            return Err(CgError::OutputConflict { op: op_index });
        }
        self.written[output.0 as usize] = true;
        self.ops.push(OpNode {
            kind,
            inputs: inputs.iter().map(|t| t.0).collect(),
            output: output.0,
        });
        Ok(())
    }
}
```

Register `pub mod cgraph;` in `src/kernel/mod.rs`.

- [ ] **Step 4: Verify** — `cargo test-host --quiet cg_` → 5 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add src/kernel/cgraph.rs src/kernel/mod.rs tests/kernel_unit_tests.rs && git commit -m "feat(cgraph): operator IR — builder, shape validation, caps"`

---

### Task 2: finalize() — scheduling + CgPlan

**Files:** modify `src/kernel/cgraph.rs`; tests in `mod cg_tests`.

**Interfaces:**
- Consumes: Task 1 + `super::graph`.
- Produces: `CgPlan` (private fields: tensors, ops, `schedule: Vec<u32>`, `buffer_len: usize`, `max_matvec_rows: usize`) with `pub fn buffer_len(&self)->usize`, `pub fn tensor_span(&self,TensorId)->Option<(usize,usize)>` (offset, len), `pub fn op_count(&self)->u32`; `CgBuilder::finalize(self)->Result<CgPlan,CgError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod cg_tests`:

```rust
fn diamond_graph() -> (CgBuilder, TensorId, TensorId) {
    // x → gelu → a ; x → silu → b ; a+b → y
    let mut bld = CgBuilder::new();
    let x = bld.tensor(&[4], true).unwrap();
    let a = bld.tensor(&[4], false).unwrap();
    let b = bld.tensor(&[4], false).unwrap();
    let y = bld.tensor(&[4], false).unwrap();
    bld.op(OpKind::Gelu, &[x], a).unwrap();
    bld.op(OpKind::Silu, &[x], b).unwrap();
    bld.op(OpKind::Add, &[a, b], y).unwrap();
    (bld, x, y)
}

#[test]
fn cg_finalize_schedules_dependencies_first() {
    let (bld, x, y) = diamond_graph();
    let plan = bld.finalize().unwrap();
    assert_eq!(plan.op_count(), 3);
    assert_eq!(plan.buffer_len(), 16);
    assert_eq!(plan.tensor_span(x), Some((0, 4)));
    assert_eq!(plan.tensor_span(y), Some((12, 4)));
    assert_eq!(plan.tensor_span(TensorId(99)), None);
}

#[test]
fn cg_finalize_rejects_unwritten_intermediate() {
    let mut bld = CgBuilder::new();
    let x = bld.tensor(&[4], true).unwrap();
    let dangling = bld.tensor(&[4], false).unwrap();
    let y = bld.tensor(&[4], false).unwrap();
    bld.op(OpKind::Gelu, &[x], y).unwrap();
    let _ = dangling;
    assert_eq!(
        bld.finalize().unwrap_err(),
        CgError::UnwrittenTensor { tensor: 1 }
    );
}

#[test]
fn cg_finalize_empty_graph_ok() {
    // Inputs only, no ops — legal (degenerate) plan.
    let mut bld = CgBuilder::new();
    bld.tensor(&[4], true).unwrap();
    let plan = bld.finalize().unwrap();
    assert_eq!(plan.op_count(), 0);
    assert_eq!(plan.buffer_len(), 4);
}
```

- [ ] **Step 2: Run to verify failure**, then **Step 3: Implement**:

```rust
pub struct CgPlan {
    tensors: Vec<TensorMeta>,
    ops: Vec<OpNode>,
    schedule: Vec<u32>,
    buffer_len: usize,
    max_matvec_rows: usize,
}

impl CgPlan {
    pub fn buffer_len(&self) -> usize {
        self.buffer_len
    }
    pub fn op_count(&self) -> u32 {
        self.ops.len() as u32
    }
    pub fn tensor_span(&self, t: TensorId) -> Option<(usize, usize)> {
        self.tensors.get(t.0 as usize).map(|m| (m.offset, m.len))
    }
}

impl CgBuilder {
    /// Validate completeness and topo-schedule the ops via the graph
    /// core.  Edge = producer op → consumer op through a shared tensor.
    pub fn finalize(self) -> Result<CgPlan, CgError> {
        for (i, meta) in self.tensors.iter().enumerate() {
            if !meta.is_input && !self.written[i] {
                return Err(CgError::UnwrittenTensor { tensor: i as u16 });
            }
        }
        // writer_of[tensor] = op index that produces it.
        let mut writer_of: Vec<Option<u16>> = Vec::new();
        writer_of.resize(self.tensors.len(), None);
        for (oi, op) in self.ops.iter().enumerate() {
            writer_of[op.output as usize] = Some(oi as u16);
        }
        let mut builder = super::graph::GraphBuilder::new(self.ops.len() as u32);
        for (oi, op) in self.ops.iter().enumerate() {
            for &input in &op.inputs {
                if let Some(producer) = writer_of[input as usize] {
                    builder
                        .add_edge(producer as u32, oi as u32, 0)
                        .map_err(|_| CgError::TooManyOps)?;
                }
            }
        }
        let csr = builder
            .freeze(super::graph::GraphLimits {
                max_nodes: MAX_OPS as u32,
                max_edges: (MAX_OPS * 8) as u32,
            })
            .map_err(|_| CgError::TooManyOps)?;
        let schedule = match csr.topo_sort() {
            Ok(order) => order,
            Err(super::graph::GraphError::Cycle(witness)) => {
                return Err(CgError::Cycle { op: witness as u16 });
            }
            Err(_) => return Err(CgError::TooManyOps),
        };
        let max_matvec_rows = self
            .ops
            .iter()
            .filter(|op| op.kind == OpKind::MatVec)
            .map(|op| self.tensors[op.output as usize].len)
            .max()
            .unwrap_or(0);
        Ok(CgPlan {
            buffer_len: self.total_f32,
            max_matvec_rows,
            tensors: self.tensors,
            ops: self.ops,
            schedule,
        })
    }
}
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet cg_` → 8 passed; kernel gate clean.
- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(cgraph): finalize — completeness check + topo schedule + arena plan"`

---

### Task 3: kernels + execute + CpuOnly

**Files:** modify `src/kernel/cgraph.rs`; tests in `mod cg_tests`.

**Interfaces:**
- Produces: `pub trait CgBackend { fn matvec(&mut self, w:&[f32], rows:u32, cols:u32, x:&[f32], out:&mut [f32]) -> bool; }`; `pub struct CpuOnly;` (matvec → false); `pub struct CgRunStats { pub ops_run:u32, pub npu_matvecs:u32, pub cpu_matvecs:u32 }`; `pub fn execute(plan:&CgPlan, arena:&mut [f32], backend:&mut dyn CgBackend) -> Result<CgRunStats,CgError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod cg_tests`:

```rust
struct FakeNpu {
    serve: bool,
    calls: alloc::vec::Vec<(u32, u32)>,
}
impl CgBackend for FakeNpu {
    fn matvec(&mut self, w: &[f32], rows: u32, cols: u32, x: &[f32], out: &mut [f32]) -> bool {
        self.calls.push((rows, cols));
        if !self.serve {
            return false;
        }
        for r in 0..rows as usize {
            let mut acc = 0.0f32;
            for c in 0..cols as usize {
                acc += w[r * cols as usize + c] * x[c];
            }
            out[r] = acc;
        }
        true
    }
}

fn approx(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol * (1.0 + b.abs())
}

#[test]
fn cg_elementwise_kernels_match_fixtures() {
    let mut bld = CgBuilder::new();
    let x = bld.tensor(&[3], true).unwrap();
    let g = bld.tensor(&[3], true).unwrap();
    let sm = bld.tensor(&[3], false).unwrap();
    let rn = bld.tensor(&[3], false).unwrap();
    let gl = bld.tensor(&[3], false).unwrap();
    let sl = bld.tensor(&[3], false).unwrap();
    bld.op(OpKind::Softmax, &[x], sm).unwrap();
    bld.op(OpKind::RmsNorm, &[x, g], rn).unwrap();
    bld.op(OpKind::Gelu, &[x], gl).unwrap();
    bld.op(OpKind::Silu, &[x], sl).unwrap();
    let plan = bld.finalize().unwrap();
    let mut arena = alloc::vec![0f32; plan.buffer_len()];
    let (xo, _) = plan.tensor_span(x).unwrap();
    let (go, _) = plan.tensor_span(g).unwrap();
    arena[xo..xo + 3].copy_from_slice(&[1.0, 2.0, 3.0]);
    arena[go..go + 3].copy_from_slice(&[1.0, 1.0, 1.0]);
    let stats = execute(&plan, &mut arena, &mut CpuOnly).unwrap();
    assert_eq!(stats.ops_run, 4);
    let (so, _) = plan.tensor_span(sm).unwrap();
    let sum: f32 = arena[so..so + 3].iter().sum();
    assert!(approx(sum, 1.0, 1e-5), "softmax sums to 1, got {sum}");
    assert!(arena[so] < arena[so + 1] && arena[so + 1] < arena[so + 2]);
    let (ro, _) = plan.tensor_span(rn).unwrap();
    // rms of [1,2,3] = sqrt(14/3 + 1e-5); rn[i] = x[i]/rms.
    let rms = ((14.0f32 / 3.0) + 1e-5).sqrt();
    for i in 0..3 {
        assert!(approx(arena[ro + i], (i as f32 + 1.0) / rms, 1e-5));
    }
    let (glo, _) = plan.tensor_span(gl).unwrap();
    assert!(approx(arena[glo], 0.841192, 1e-3), "gelu(1)");
    let (slo, _) = plan.tensor_span(sl).unwrap();
    assert!(approx(arena[slo], 0.731059, 1e-3), "silu(1)");
}

#[test]
fn cg_matvec_backend_routing_and_fallback() {
    let mut bld = CgBuilder::new();
    let w = bld.tensor(&[2, 3], true).unwrap();
    let x = bld.tensor(&[3], true).unwrap();
    let y = bld.tensor(&[2], false).unwrap();
    bld.op(OpKind::MatVec, &[w, x], y).unwrap();
    let plan = bld.finalize().unwrap();
    let fill = |arena: &mut [f32]| {
        let (wo, _) = plan.tensor_span(w).unwrap();
        let (xo, _) = plan.tensor_span(x).unwrap();
        arena[wo..wo + 6].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        arena[xo..xo + 3].copy_from_slice(&[1.0, 1.0, 1.0]);
    };
    // Backend serves.
    let mut arena = alloc::vec![0f32; plan.buffer_len()];
    fill(&mut arena);
    let mut npu = FakeNpu { serve: true, calls: alloc::vec::Vec::new() };
    let stats = execute(&plan, &mut arena, &mut npu).unwrap();
    let (yo, _) = plan.tensor_span(y).unwrap();
    assert_eq!(&arena[yo..yo + 2], &[6.0, 15.0]);
    assert_eq!((stats.npu_matvecs, stats.cpu_matvecs), (1, 0));
    assert_eq!(npu.calls, alloc::vec![(2, 3)]);
    // Backend declines → CPU fallback, same numbers.
    let mut arena = alloc::vec![0f32; plan.buffer_len()];
    fill(&mut arena);
    let mut npu = FakeNpu { serve: false, calls: alloc::vec::Vec::new() };
    let stats = execute(&plan, &mut arena, &mut npu).unwrap();
    assert_eq!(&arena[yo..yo + 2], &[6.0, 15.0]);
    assert_eq!((stats.npu_matvecs, stats.cpu_matvecs), (0, 1));
}

#[test]
fn cg_mlp_end_to_end_matches_scalar_reference() {
    // 2-in → matvec[3,2] → add bias → silu → matvec[2,3] → softmax.
    let mut bld = CgBuilder::new();
    let x = bld.tensor(&[2], true).unwrap();
    let w1 = bld.tensor(&[3, 2], true).unwrap();
    let b1 = bld.tensor(&[3], true).unwrap();
    let h0 = bld.tensor(&[3], false).unwrap();
    let h1 = bld.tensor(&[3], false).unwrap();
    let h2 = bld.tensor(&[3], false).unwrap();
    let w2 = bld.tensor(&[2, 3], true).unwrap();
    let o0 = bld.tensor(&[2], false).unwrap();
    let out = bld.tensor(&[2], false).unwrap();
    bld.op(OpKind::MatVec, &[w1, x], h0).unwrap();
    bld.op(OpKind::Add, &[h0, b1], h1).unwrap();
    bld.op(OpKind::Silu, &[h1], h2).unwrap();
    bld.op(OpKind::MatVec, &[w2, h2], o0).unwrap();
    bld.op(OpKind::Softmax, &[o0], out).unwrap();
    let plan = bld.finalize().unwrap();
    let mut arena = alloc::vec![0f32; plan.buffer_len()];
    let put = |arena: &mut [f32], t: TensorId, v: &[f32]| {
        let (o, l) = plan.tensor_span(t).unwrap();
        arena[o..o + l].copy_from_slice(v);
    };
    put(&mut arena, x, &[0.5, -1.0]);
    put(&mut arena, w1, &[0.1, 0.2, -0.3, 0.4, 0.5, -0.6]);
    put(&mut arena, b1, &[0.01, -0.02, 0.03]);
    put(&mut arena, w2, &[0.7, -0.8, 0.9, -1.0, 1.1, -1.2]);
    execute(&plan, &mut arena, &mut CpuOnly).unwrap();
    // Straight-line scalar reference of the same computation.
    let silu_s = |v: f32| v / (1.0 + (-v).exp());
    let h = [
        silu_s(0.1 * 0.5 + 0.2 * -1.0 + 0.01),
        silu_s(-0.3 * 0.5 + 0.4 * -1.0 - 0.02),
        silu_s(0.5 * 0.5 + -0.6 * -1.0 + 0.03),
    ];
    let o = [
        0.7 * h[0] - 0.8 * h[1] + 0.9 * h[2],
        -1.0 * h[0] + 1.1 * h[1] - 1.2 * h[2],
    ];
    let m = if o[0] > o[1] { o[0] } else { o[1] };
    let e = [(o[0] - m).exp(), (o[1] - m).exp()];
    let z = e[0] + e[1];
    let (oo, _) = plan.tensor_span(out).unwrap();
    assert!(approx(arena[oo], e[0] / z, 1e-4));
    assert!(approx(arena[oo + 1], e[1] / z, 1e-4));
}

#[test]
fn cg_execute_arena_mismatch_and_no_panic() {
    let (bld, _, _) = diamond_graph();
    let plan = bld.finalize().unwrap();
    let mut short = alloc::vec![0f32; 3];
    assert_eq!(
        execute(&plan, &mut short, &mut CpuOnly).unwrap_err(),
        CgError::BufferBudget
    );
    let mut exact = alloc::vec![0f32; plan.buffer_len()];
    let _ = execute(&plan, &mut exact, &mut CpuOnly).unwrap();
}
```

- [ ] **Step 2: fail**, **Step 3: Implement** — append to `cgraph.rs`:

```rust
pub trait CgBackend {
    /// Offload one matvec; return false to request the CPU fallback.
    fn matvec(&mut self, w: &[f32], rows: u32, cols: u32, x: &[f32], out: &mut [f32]) -> bool;
}

/// Always-CPU backend.
pub struct CpuOnly;
impl CgBackend for CpuOnly {
    fn matvec(&mut self, _w: &[f32], _r: u32, _c: u32, _x: &[f32], _o: &mut [f32]) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CgRunStats {
    pub ops_run: u32,
    pub npu_matvecs: u32,
    pub cpu_matvecs: u32,
}

// Scalar activation formulas — source of truth: kernel::llm_numerics
// (gelu_tanh, silu).  Kept local so this module stays host-mountable
// with zero kernel-internal imports.
fn gelu_scalar(x: f32) -> f32 {
    const C: f32 = 0.7978845608_f32; // sqrt(2/π)
    let x3 = x * x * x;
    0.5 * x * (1.0 + libm::tanhf(C * (x + 0.044715 * x3)))
}

fn silu_scalar(x: f32) -> f32 {
    x / (1.0 + libm::expf(-x))
}

pub fn execute(
    plan: &CgPlan,
    arena: &mut [f32],
    backend: &mut dyn CgBackend,
) -> Result<CgRunStats, CgError> {
    if arena.len() != plan.buffer_len {
        return Err(CgError::BufferBudget);
    }
    let mut stats = CgRunStats::default();
    // One scratch sized for the largest matvec output; reused per op.
    let mut scratch: Vec<f32> = Vec::new();
    scratch.resize(plan.max_matvec_rows, 0.0);

    for &op_index in &plan.schedule {
        let Some(op) = plan.ops.get(op_index as usize) else {
            continue; // schedule indices come from finalize; stay defensive
        };
        let out_meta = plan.tensors[op.output as usize];
        let (oo, ol) = (out_meta.offset, out_meta.len);
        let in0 = plan.tensors[op.inputs[0] as usize];
        match op.kind {
            OpKind::MatVec => {
                let w = in0;
                let x = plan.tensors[op.inputs[1] as usize];
                let rows = w.dims[0] as usize;
                let cols = w.dims[1] as usize;
                let out_buf = &mut scratch[..rows];
                // Disjoint spans, but the borrow checker cannot see it:
                // route through the scratch, then copy into the arena.
                let served = {
                    let wsl = &arena[w.offset..w.offset + w.len];
                    let xsl = &arena[x.offset..x.offset + x.len];
                    backend.matvec(wsl, rows as u32, cols as u32, xsl, out_buf)
                };
                if served {
                    stats.npu_matvecs += 1;
                } else {
                    for r in 0..rows {
                        let mut acc = 0.0f32;
                        let row_off = w.offset + r * cols;
                        for c in 0..cols {
                            acc += arena[row_off + c] * arena[x.offset + c];
                        }
                        out_buf[r] = acc;
                    }
                    stats.cpu_matvecs += 1;
                }
                arena[oo..oo + ol].copy_from_slice(out_buf);
            }
            OpKind::Add | OpKind::Mul => {
                let b = plan.tensors[op.inputs[1] as usize];
                for i in 0..ol {
                    let av = arena[in0.offset + i];
                    let bv = arena[b.offset + i];
                    arena[oo + i] = match op.kind {
                        OpKind::Add => av + bv,
                        _ => av * bv,
                    };
                }
            }
            OpKind::Scale => {
                let s = plan.tensors[op.inputs[1] as usize];
                let sv = arena[s.offset];
                for i in 0..ol {
                    arena[oo + i] = arena[in0.offset + i] * sv;
                }
            }
            OpKind::Softmax => {
                let mut max = f32::NEG_INFINITY;
                for i in 0..ol {
                    let v = arena[in0.offset + i];
                    if v > max {
                        max = v;
                    }
                }
                let mut sum = 0.0f32;
                for i in 0..ol {
                    let e = libm::expf(arena[in0.offset + i] - max);
                    arena[oo + i] = e;
                    sum += e;
                }
                let inv = if sum > 0.0 { 1.0 / sum } else { 0.0 };
                for i in 0..ol {
                    arena[oo + i] *= inv;
                }
            }
            OpKind::RmsNorm => {
                let gamma = plan.tensors[op.inputs[1] as usize];
                let mut ss = 0.0f32;
                for i in 0..ol {
                    let v = arena[in0.offset + i];
                    ss += v * v;
                }
                let inv = 1.0 / libm::sqrtf(ss / ol as f32 + 1e-5);
                for i in 0..ol {
                    arena[oo + i] = arena[in0.offset + i] * inv * arena[gamma.offset + i];
                }
            }
            OpKind::Gelu => {
                for i in 0..ol {
                    arena[oo + i] = gelu_scalar(arena[in0.offset + i]);
                }
            }
            OpKind::Silu => {
                for i in 0..ol {
                    arena[oo + i] = silu_scalar(arena[in0.offset + i]);
                }
            }
        }
        stats.ops_run += 1;
    }
    Ok(stats)
}
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet cg_` → 12 passed; kernel gate clean.
- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(cgraph): CPU kernels + arena executor with backend hook"`

---

### Task 4: NPU adapter + `ai cgraph` CLI

**Files:** modify `src/kernel/cli.rs` (and, if cleaner for the adapter, a small `src/kernel/cgraph_npu.rs` + mod.rs entry).

**Interfaces:**
- Consumes: `kernel::cgraph::*`; the NPU matvec dispatch that `llm_engine`'s offload path uses (grep `MatvecOffload`/`npu::NpuBackend` in llm_engine.rs and `npu_matvec`/fp16 entries in `src/drivers/npu.rs` for the callable surface — pick the SAME entry llm_engine calls for fp16 matvec, single-shot, no weight caching; if the only usable entries require staged weight caches, implement the adapter as fp32→fp16 conversion + the one-shot path, and if NO single-shot path exists report the constraint and fall back to `available() == false`).
- Produces: `ai cgraph selftest` and `ai cgraph bench [rows cols]` under the existing `ai` command family (grep `b"bench"`/`ai precision` handling ~cli.rs:22190 for the arm), both Advisory tier (mirror how `ai bench` is tiered).

- [ ] **Step 1:** NPU adapter struct implementing `CgBackend` (return false whenever the NPU path is unavailable or dispatch fails — never block; count is the executor's job).
- [ ] **Step 2:** `ai cgraph selftest`: fixed MLP per spec (dims 8→16→8; weights from a fixed LCG seed 0x1234_5678, values in [-0.5, 0.5)); run CpuOnly then the adapter; print `cgraph: ops=<n> cpu_run stats / npu_run stats max_rel=<e> PASS|FAIL` with PASS at max_rel ≤ 0.02; `note_agent_action(now, "cgraph-selftest", pass, "cli")`.
- [ ] **Step 3:** `ai cgraph bench [rows cols]` (defaults 256 256; caps ≤ 1024): a single matvec graph, N=8 iterations per backend, print µs/op both backends (use the timer idiom `drivers::timer::Timer` + `counter_frequency_hz` the way `ai bench npu` does).
- [ ] **Step 4:** Register `cgraph` in the `ai` subcommand keyword/fuzzy/help sites (mirror `ai bench`); usage line `ai cgraph [selftest|bench [rows cols]]`.
- [ ] **Step 5: Verify** — kernel gate clean; full `cargo test-host --quiet` green (no new host tests — CLI is board-tested).
- [ ] **Step 6: Commit** — `git add -u && git commit -m "feat(cgraph): NPU matvec adapter + ai cgraph selftest/bench CLI"`
