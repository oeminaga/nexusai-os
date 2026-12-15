# Graph Core Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A pure no_std graph substrate (`src/kernel/graph.rs`) with CSR storage, BFS/DFS/topo/Dijkstra, host tests on the real code, and a `_graph` MicroPython binding.

**Architecture:** `GraphBuilder` (edge list) → `freeze()` → immutable `Csr` (offsets/targets/weights). All algorithms are iterative methods on `Csr`. Zero kernel imports so the file is `#[path]`-included into host tests verbatim. The MicroPython binding is a C shim in `nexusai_mp.c` over `extern "C" nexusai_graph_*` functions in `python.rs` holding a small handle table.

**Tech Stack:** Rust no_std + alloc (`Vec`, `BinaryHeap`), MicroPython C module pattern (`MP_REGISTER_MODULE` scan + `qstrdefsport.h`).

**Spec:** `docs/superpowers/specs/2026-08-21-graph-core-design.md`

## Global Constraints

- `src/kernel/graph.rs` imports NOTHING from the kernel: only `alloc::*` and `core::*`. No statics, no `unsafe`, no recursion, no panics on any public-API input.
- Node ids are dense `u32`; `u32::MAX` is the sentinel `UNREACHED` (never a valid node).
- `GraphLimits::DEFAULT = { max_nodes: 1_048_576, max_edges: 8_388_608 }`.
- Kernel gate after every task: `cargo check --target aarch64-unknown-none` clean.
- Host tests: `cargo test-host --quiet kernel_graph` (alias runs `test --target aarch64-apple-darwin`).
- Commit after each task; messages `feat(graph): ...`.

---

### Task 1: Builder, freeze to CSR, accessors

**Files:**
- Create: `src/kernel/graph.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod graph;` alphabetically near `pub mod grpc;`)
- Test: `tests/kernel_unit_tests.rs` (append `#[path]` include + `mod graph_core_tests`)

**Interfaces:**
- Produces: `GraphError{NodeOutOfRange,TooLarge,Cycle(u32)}`, `GraphLimits{max_nodes,max_edges}` + `DEFAULT`, `GraphBuilder::new(u32)`, `add_edge(&mut self,u32,u32,u32)->Result<(),GraphError>`, `freeze(self,GraphLimits)->Result<Csr,GraphError>`, `Csr::{node_count()->u32, edge_count()->u32, neighbors(u32)->&[u32], neighbor_weights(u32)->(&[u32],&[u32]), out_degree(u32)->u32}`, `pub const UNREACHED: u32`.

- [ ] **Step 1: Write the failing tests** — append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/graph.rs"]
mod kernel_graph;

// ── kernel::graph host tests (the REAL file, #[path]-included) ───────────────
mod graph_core_tests {
    use super::kernel_graph::*;

    pub fn diamond() -> Csr {
        // 0→1(w1), 0→2(w4), 1→3(w2), 2→3(w1)
        let mut b = GraphBuilder::new(4);
        b.add_edge(0, 1, 1).unwrap();
        b.add_edge(0, 2, 4).unwrap();
        b.add_edge(1, 3, 2).unwrap();
        b.add_edge(2, 3, 1).unwrap();
        b.freeze(GraphLimits::DEFAULT).unwrap()
    }

    #[test]
    fn csr_layout_matches_fixture() {
        let g = diamond();
        assert_eq!(g.node_count(), 4);
        assert_eq!(g.edge_count(), 4);
        assert_eq!(g.neighbors(0), &[1, 2]);
        assert_eq!(g.neighbors(1), &[3]);
        assert_eq!(g.neighbors(3), &[] as &[u32]);
        assert_eq!(g.out_degree(0), 2);
        let (t, w) = g.neighbor_weights(0);
        assert_eq!(t, &[1, 2]);
        assert_eq!(w, &[1, 4]);
    }

    #[test]
    fn empty_and_edgeless_graphs() {
        let g = GraphBuilder::new(0).freeze(GraphLimits::DEFAULT).unwrap();
        assert_eq!(g.node_count(), 0);
        assert_eq!(g.edge_count(), 0);
        let g = GraphBuilder::new(3).freeze(GraphLimits::DEFAULT).unwrap();
        assert_eq!(g.neighbors(2), &[] as &[u32]);
    }

    #[test]
    fn self_loops_and_parallel_edges_kept() {
        let mut b = GraphBuilder::new(2);
        b.add_edge(0, 0, 7).unwrap();
        b.add_edge(0, 1, 1).unwrap();
        b.add_edge(0, 1, 2).unwrap();
        let g = b.freeze(GraphLimits::DEFAULT).unwrap();
        assert_eq!(g.neighbors(0), &[0, 1, 1]);
    }

    #[test]
    fn out_of_range_and_limits_rejected() {
        let mut b = GraphBuilder::new(2);
        assert_eq!(b.add_edge(0, 2, 1), Err(GraphError::NodeOutOfRange));
        assert_eq!(b.add_edge(2, 0, 1), Err(GraphError::NodeOutOfRange));
        let b = GraphBuilder::new(10);
        let tiny = GraphLimits { max_nodes: 4, max_edges: 4 };
        assert_eq!(b.freeze(tiny).unwrap_err(), GraphError::TooLarge);
        let mut b = GraphBuilder::new(2);
        b.add_edge(0, 1, 1).unwrap();
        b.add_edge(1, 0, 1).unwrap();
        let tiny = GraphLimits { max_nodes: 4, max_edges: 1 };
        assert_eq!(b.freeze(tiny).unwrap_err(), GraphError::TooLarge);
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kernel_graph` → FAIL (module `kernel_graph` unresolved / file missing).

- [ ] **Step 3: Minimal implementation** — create `src/kernel/graph.rs`:

```rust
//! Pure graph substrate: builder → frozen CSR + iterative algorithms.
//!
//! Shared by the task-DAG runner, knowledge-graph RAG, and compute-graph
//! engine (see docs/superpowers/specs/2026-08-21-graph-core-design.md).
//! This file imports NOTHING from the rest of the kernel — only
//! `alloc`/`core` — so `tests/kernel_unit_tests.rs` includes it verbatim
//! via `#[path]` and tests the real code on the host.  Keep it that way:
//! no statics, no unsafe, no recursion (kernel stacks are small), and no
//! panics on any input reachable through the public API.

use alloc::vec::Vec;

/// Sentinel in `parent`/`predecessor`/`dist` vectors: not reached.
/// Never a valid node id (`GraphLimits` caps node counts far below it).
pub const UNREACHED: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphError {
    /// `add_edge`/traversal argument names a node >= `node_count`.
    NodeOutOfRange,
    /// `freeze()` found more nodes/edges than the caller's `GraphLimits`.
    TooLarge,
    /// `topo_sort` on a cyclic graph; payload is one node on a cycle.
    Cycle(u32),
}

/// Freeze-time size caps so a bad manifest can't OOM the kernel.
#[derive(Debug, Clone, Copy)]
pub struct GraphLimits {
    pub max_nodes: u32,
    pub max_edges: u32,
}

impl GraphLimits {
    pub const DEFAULT: Self = Self {
        max_nodes: 1_048_576,
        max_edges: 8_388_608,
    };
}

/// Edge-list accumulator.  Cheap; rebuild instead of mutating a `Csr`.
pub struct GraphBuilder {
    node_count: u32,
    edges: Vec<(u32, u32, u32)>, // (from, to, weight)
}

impl GraphBuilder {
    pub fn new(node_count: u32) -> Self {
        Self {
            node_count,
            edges: Vec::new(),
        }
    }

    /// Directed edge; undirected callers add both arcs.  Self-loops and
    /// parallel edges are allowed (consumers filter if they care).
    pub fn add_edge(&mut self, from: u32, to: u32, weight: u32) -> Result<(), GraphError> {
        if from >= self.node_count || to >= self.node_count {
            return Err(GraphError::NodeOutOfRange);
        }
        self.edges.push((from, to, weight));
        Ok(())
    }

    /// Counting-sort the edge list into an immutable CSR.  Stable: each
    /// node's out-edges keep insertion order.
    pub fn freeze(self, limits: GraphLimits) -> Result<Csr, GraphError> {
        if self.node_count > limits.max_nodes || self.edges.len() > limits.max_edges as usize {
            return Err(GraphError::TooLarge);
        }
        let n = self.node_count as usize;
        let mut offsets = Vec::new();
        offsets.resize(n + 1, 0u32);
        for &(from, _, _) in &self.edges {
            offsets[from as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..n].to_vec();
        let mut targets = Vec::new();
        targets.resize(self.edges.len(), 0u32);
        let mut weights = Vec::new();
        weights.resize(self.edges.len(), 0u32);
        for &(from, to, w) in &self.edges {
            let slot = cursor[from as usize] as usize;
            targets[slot] = to;
            weights[slot] = w;
            cursor[from as usize] += 1;
        }
        Ok(Csr {
            node_count: self.node_count,
            offsets,
            targets,
            weights,
        })
    }
}

/// Immutable compressed-sparse-row adjacency.  Payloads live in the
/// caller's own parallel `Vec`s — this struct holds topology only.
pub struct Csr {
    node_count: u32,
    offsets: Vec<u32>, // len node_count+1
    targets: Vec<u32>, // len edge_count, grouped by source
    weights: Vec<u32>, // parallel to targets
}

impl Csr {
    pub fn node_count(&self) -> u32 {
        self.node_count
    }

    pub fn edge_count(&self) -> u32 {
        self.targets.len() as u32
    }

    fn span(&self, node: u32) -> (usize, usize) {
        let lo = self.offsets[node as usize] as usize;
        let hi = self.offsets[node as usize + 1] as usize;
        (lo, hi)
    }

    /// Out-neighbors of `node`; empty slice when out of range (accessors
    /// are total; only traversal entry points return errors).
    pub fn neighbors(&self, node: u32) -> &[u32] {
        if node >= self.node_count {
            return &[];
        }
        let (lo, hi) = self.span(node);
        &self.targets[lo..hi]
    }

    /// `(targets, weights)` slices for `node`, parallel and same length.
    pub fn neighbor_weights(&self, node: u32) -> (&[u32], &[u32]) {
        if node >= self.node_count {
            return (&[], &[]);
        }
        let (lo, hi) = self.span(node);
        (&self.targets[lo..hi], &self.weights[lo..hi])
    }

    pub fn out_degree(&self, node: u32) -> u32 {
        self.neighbors(node).len() as u32
    }
}
```

Register in `src/kernel/mod.rs` (alphabetical, next to `pub mod grpc;`):

```rust
pub mod graph;
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet kernel_graph` → 4 passed. `cargo check --target aarch64-unknown-none` → clean.

- [ ] **Step 5: Commit** — `git add src/kernel/graph.rs src/kernel/mod.rs tests/kernel_unit_tests.rs && git commit -m "feat(graph): CSR graph core — builder, freeze, accessors"`

---

### Task 2: reverse(), BFS, DFS post-order

**Files:**
- Modify: `src/kernel/graph.rs` (append `impl Csr` methods + `BfsResult`)
- Test: `tests/kernel_unit_tests.rs` (`mod graph_core_tests`)

**Interfaces:**
- Consumes: Task 1's `Csr`, `GraphError`, `UNREACHED`, `graph_core_tests::diamond()`.
- Produces: `Csr::reverse(&self)->Csr`, `BfsResult{order:Vec<u32>,parent:Vec<u32>}`, `Csr::bfs(&self,u32)->Result<BfsResult,GraphError>`, `Csr::dfs_post_order(&self,u32)->Result<Vec<u32>,GraphError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod graph_core_tests`:

```rust
#[test]
fn reverse_transposes_and_double_reverse_restores() {
    let g = diamond();
    let r = g.reverse();
    assert_eq!(r.neighbors(3), &[1, 2]);
    assert_eq!(r.neighbors(0), &[] as &[u32]);
    let (t, w) = r.neighbor_weights(3);
    assert_eq!((t, w), (&[1u32, 2][..], &[2u32, 1][..]));
    let rr = r.reverse();
    for n in 0..4u32 {
        assert_eq!(rr.neighbors(n), g.neighbors(n));
    }
}

#[test]
fn bfs_orders_and_parents() {
    let g = diamond();
    let b = g.bfs(0).unwrap();
    assert_eq!(b.order, &[0, 1, 2, 3]);
    assert_eq!(b.parent[0], UNREACHED);
    assert_eq!(b.parent[3], 1); // first discoverer wins
    // Disconnected: start at 3 reaches only itself.
    let b = g.bfs(3).unwrap();
    assert_eq!(b.order, &[3]);
    assert_eq!(b.parent[1], UNREACHED);
    assert_eq!(g.bfs(4).unwrap_err(), GraphError::NodeOutOfRange);
}

#[test]
fn dfs_post_order_children_before_parents() {
    let g = diamond();
    let post = g.dfs_post_order(0).unwrap();
    assert_eq!(post.len(), 4);
    assert_eq!(*post.last().unwrap(), 0);
    let pos = |n: u32| post.iter().position(|&x| x == n).unwrap();
    assert!(pos(3) < pos(1) && pos(3) < pos(2));
    assert_eq!(g.dfs_post_order(9).unwrap_err(), GraphError::NodeOutOfRange);
}

#[test]
fn traversals_survive_self_loops() {
    let mut b = GraphBuilder::new(2);
    b.add_edge(0, 0, 1).unwrap();
    b.add_edge(0, 1, 1).unwrap();
    let g = b.freeze(GraphLimits::DEFAULT).unwrap();
    assert_eq!(g.bfs(0).unwrap().order, &[0, 1]);
    assert_eq!(g.dfs_post_order(0).unwrap(), &[1, 0]);
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kernel_graph` → FAIL (`reverse` not found).

- [ ] **Step 3: Implement** — append to `impl Csr` in `src/kernel/graph.rs`:

```rust
    /// Transposed CSR (every edge u→v becomes v→u, weight kept).  O(V+E)
    /// counting sort.  The DAG runner reads in-edges from this; the
    /// knowledge graph uses it for back-links.
    pub fn reverse(&self) -> Csr {
        let n = self.node_count as usize;
        let mut offsets = Vec::new();
        offsets.resize(n + 1, 0u32);
        for &to in &self.targets {
            offsets[to as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..n].to_vec();
        let mut targets = Vec::new();
        targets.resize(self.targets.len(), 0u32);
        let mut weights = Vec::new();
        weights.resize(self.targets.len(), 0u32);
        for from in 0..self.node_count {
            let (lo, hi) = self.span(from);
            for i in lo..hi {
                let to = self.targets[i] as usize;
                let slot = cursor[to] as usize;
                targets[slot] = from;
                weights[slot] = self.weights[i];
                cursor[to] += 1;
            }
        }
        Csr {
            node_count: self.node_count,
            offsets,
            targets,
            weights,
        }
    }

    /// Breadth-first traversal from `start`.  `order` lists reached nodes
    /// in visit order; `parent[n]` is the discovering node (`UNREACHED`
    /// for the start and unreached nodes).
    pub fn bfs(&self, start: u32) -> Result<BfsResult, GraphError> {
        if start >= self.node_count {
            return Err(GraphError::NodeOutOfRange);
        }
        let n = self.node_count as usize;
        let mut parent = Vec::new();
        parent.resize(n, UNREACHED);
        let mut seen = Vec::new();
        seen.resize(n, false);
        let mut order: Vec<u32> = Vec::new();
        seen[start as usize] = true;
        order.push(start);
        // `order` doubles as the FIFO queue: `head` chases the tail.
        let mut head = 0usize;
        while head < order.len() {
            let node = order[head];
            head += 1;
            for &next in self.neighbors(node) {
                if !seen[next as usize] {
                    seen[next as usize] = true;
                    parent[next as usize] = node;
                    order.push(next);
                }
            }
        }
        Ok(BfsResult { order, parent })
    }

    /// Iterative depth-first post-order of the nodes reachable from
    /// `start` (children appear before parents).  Explicit stack of
    /// (node, next-child-index) — kernel stacks are too small for
    /// recursion on big graphs.
    pub fn dfs_post_order(&self, start: u32) -> Result<Vec<u32>, GraphError> {
        if start >= self.node_count {
            return Err(GraphError::NodeOutOfRange);
        }
        let n = self.node_count as usize;
        let mut seen = Vec::new();
        seen.resize(n, false);
        let mut post: Vec<u32> = Vec::new();
        let mut stack: Vec<(u32, usize)> = Vec::new();
        seen[start as usize] = true;
        stack.push((start, 0));
        while let Some(&mut (node, ref mut child)) = stack.last_mut() {
            let kids = self.neighbors(node);
            if *child < kids.len() {
                let next = kids[*child];
                *child += 1;
                if !seen[next as usize] {
                    seen[next as usize] = true;
                    stack.push((next, 0));
                }
            } else {
                post.push(node);
                stack.pop();
            }
        }
        Ok(post)
    }
```

And above `impl Csr`:

```rust
/// Result of `Csr::bfs`.
pub struct BfsResult {
    pub order: Vec<u32>,
    pub parent: Vec<u32>,
}
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet kernel_graph` → 8 passed; kernel `cargo check` clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(graph): reverse transpose, BFS, iterative DFS post-order"`

---

### Task 3: topo_sort, Dijkstra + path_to, reachable_from, no-panic sweep

**Files:**
- Modify: `src/kernel/graph.rs`
- Test: `tests/kernel_unit_tests.rs` (`mod graph_core_tests`)

**Interfaces:**
- Consumes: Tasks 1–2.
- Produces: `Csr::topo_sort(&self)->Result<Vec<u32>,GraphError>`, `ShortestPaths{dist:Vec<u32>,predecessor:Vec<u32>}` + `ShortestPaths::path_to(&self,u32)->Vec<u32>`, `Csr::dijkstra(&self,u32)->Result<ShortestPaths,GraphError>`, `Csr::reachable_from(&self,u32)->Result<Vec<bool>,GraphError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod graph_core_tests`:

```rust
#[test]
fn topo_sort_respects_edges() {
    let g = diamond();
    let order = g.topo_sort().unwrap();
    assert_eq!(order.len(), 4);
    let pos = |n: u32| order.iter().position(|&x| x == n).unwrap();
    for from in 0..4u32 {
        for &to in g.neighbors(from) {
            assert!(pos(from) < pos(to), "edge {}->{} out of order", from, to);
        }
    }
}

#[test]
fn topo_sort_names_a_cycle_node() {
    let mut b = GraphBuilder::new(4);
    b.add_edge(0, 1, 1).unwrap();
    b.add_edge(1, 2, 1).unwrap();
    b.add_edge(2, 1, 1).unwrap(); // cycle 1↔2; node 3 isolated
    let g = b.freeze(GraphLimits::DEFAULT).unwrap();
    match g.topo_sort().unwrap_err() {
        GraphError::Cycle(witness) => assert!(witness == 1 || witness == 2),
        other => panic!("expected Cycle, got {:?}", other),
    }
}

#[test]
fn dijkstra_distances_and_path() {
    let g = diamond(); // 0→3 best is 0→1→3 = 3, not 0→2→3 = 5
    let sp = g.dijkstra(0).unwrap();
    assert_eq!(sp.dist, &[0, 1, 4, 3]);
    assert_eq!(sp.path_to(3), &[0, 1, 3]);
    assert_eq!(sp.path_to(0), &[0]);
    // Unreachable: start at 3.
    let sp = g.dijkstra(3).unwrap();
    assert_eq!(sp.dist[0], UNREACHED);
    assert_eq!(sp.path_to(0), &[] as &[u32]);
    assert_eq!(g.dijkstra(4).unwrap_err(), GraphError::NodeOutOfRange);
}

#[test]
fn dijkstra_zero_weights_and_saturation() {
    let mut b = GraphBuilder::new(3);
    b.add_edge(0, 1, 0).unwrap();
    b.add_edge(1, 2, u32::MAX - 1).unwrap();
    let g = b.freeze(GraphLimits::DEFAULT).unwrap();
    let sp = g.dijkstra(0).unwrap();
    assert_eq!(sp.dist[1], 0);
    // MAX-1 + 0 stays below the UNREACHED sentinel; saturating math
    // means even absurd sums cap at UNREACHED instead of wrapping.
    assert_eq!(sp.dist[2], u32::MAX - 1);
}

#[test]
fn reachability() {
    let g = diamond();
    let r = g.reachable_from(1).unwrap();
    assert_eq!(r, &[false, true, false, true]);
    assert_eq!(g.reachable_from(7).unwrap_err(), GraphError::NodeOutOfRange);
}

#[test]
fn no_panic_degenerate_sweep() {
    // Every public entry point on: empty graph, edgeless graph, chain,
    // star, all-self-loops.  Nothing here may panic.
    let shapes: [Csr; 5] = [
        GraphBuilder::new(0).freeze(GraphLimits::DEFAULT).unwrap(),
        GraphBuilder::new(5).freeze(GraphLimits::DEFAULT).unwrap(),
        {
            let mut b = GraphBuilder::new(4);
            for i in 0..3 {
                b.add_edge(i, i + 1, i).unwrap();
            }
            b.freeze(GraphLimits::DEFAULT).unwrap()
        },
        {
            let mut b = GraphBuilder::new(5);
            for i in 1..5 {
                b.add_edge(0, i, 1).unwrap();
            }
            b.freeze(GraphLimits::DEFAULT).unwrap()
        },
        {
            let mut b = GraphBuilder::new(3);
            for i in 0..3 {
                b.add_edge(i, i, 9).unwrap();
            }
            b.freeze(GraphLimits::DEFAULT).unwrap()
        },
    ];
    for g in &shapes {
        let _ = g.reverse();
        let _ = g.topo_sort();
        for n in 0..g.node_count().saturating_add(1) {
            let _ = g.neighbors(n);
            let _ = g.neighbor_weights(n);
            let _ = g.out_degree(n);
            let _ = g.bfs(n);
            let _ = g.dfs_post_order(n);
            let _ = g.dijkstra(n);
            let _ = g.reachable_from(n);
        }
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kernel_graph` → FAIL (`topo_sort` not found).

- [ ] **Step 3: Implement** — append to `graph.rs`:

```rust
/// Result of `Csr::dijkstra`.  `dist[n] == UNREACHED` means unreachable;
/// `predecessor` supports `path_to`.
pub struct ShortestPaths {
    pub dist: Vec<u32>,
    pub predecessor: Vec<u32>,
}

impl ShortestPaths {
    /// Start→target node sequence (inclusive); empty if unreachable.
    pub fn path_to(&self, target: u32) -> Vec<u32> {
        let mut path: Vec<u32> = Vec::new();
        if target as usize >= self.dist.len() || self.dist[target as usize] == UNREACHED {
            return path;
        }
        let mut node = target;
        path.push(node);
        while self.predecessor[node as usize] != UNREACHED {
            node = self.predecessor[node as usize];
            path.push(node);
        }
        path.reverse();
        path
    }
}
```

and to `impl Csr`:

```rust
    /// Kahn's algorithm.  `Err(Cycle(witness))` names one node left with
    /// nonzero in-degree — a node on (or downstream of) a cycle — so
    /// callers can report the offender.
    pub fn topo_sort(&self) -> Result<Vec<u32>, GraphError> {
        let n = self.node_count as usize;
        let mut in_degree = Vec::new();
        in_degree.resize(n, 0u32);
        for &to in &self.targets {
            in_degree[to as usize] += 1;
        }
        let mut order: Vec<u32> = Vec::new();
        for node in 0..self.node_count {
            if in_degree[node as usize] == 0 {
                order.push(node);
            }
        }
        let mut head = 0usize;
        while head < order.len() {
            let node = order[head];
            head += 1;
            for &next in self.neighbors(node) {
                in_degree[next as usize] -= 1;
                if in_degree[next as usize] == 0 {
                    order.push(next);
                }
            }
        }
        if order.len() < n {
            let witness = (0..self.node_count)
                .find(|&node| in_degree[node as usize] > 0)
                .unwrap_or(0);
            return Err(GraphError::Cycle(witness));
        }
        Ok(order)
    }

    /// Single-source shortest paths, non-negative u32 weights, binary
    /// heap; distances saturate at `UNREACHED`.
    pub fn dijkstra(&self, start: u32) -> Result<ShortestPaths, GraphError> {
        if start >= self.node_count {
            return Err(GraphError::NodeOutOfRange);
        }
        let n = self.node_count as usize;
        let mut dist = Vec::new();
        dist.resize(n, UNREACHED);
        let mut predecessor = Vec::new();
        predecessor.resize(n, UNREACHED);
        let mut heap: alloc::collections::BinaryHeap<core::cmp::Reverse<(u32, u32)>> =
            alloc::collections::BinaryHeap::new();
        dist[start as usize] = 0;
        heap.push(core::cmp::Reverse((0, start)));
        while let Some(core::cmp::Reverse((d, node))) = heap.pop() {
            if d > dist[node as usize] {
                continue; // stale entry
            }
            let (targets, weights) = self.neighbor_weights(node);
            for i in 0..targets.len() {
                let next = targets[i];
                // Cap below the sentinel: a real distance never equals
                // UNREACHED, so `dist == UNREACHED` stays unambiguous.
                let candidate = d.saturating_add(weights[i]).min(UNREACHED - 1);
                if candidate < dist[next as usize] {
                    dist[next as usize] = candidate;
                    predecessor[next as usize] = node;
                    heap.push(core::cmp::Reverse((candidate, next)));
                }
            }
        }
        Ok(ShortestPaths { dist, predecessor })
    }

    /// BFS reachability from `start`; the start node is always marked
    /// reached.
    pub fn reachable_from(&self, start: u32) -> Result<Vec<bool>, GraphError> {
        let bfs = self.bfs(start)?;
        let mut reached = Vec::new();
        reached.resize(self.node_count as usize, false);
        for &node in &bfs.order {
            reached[node as usize] = true;
        }
        Ok(reached)
    }
```

NOTE: the `reachability` test above expects `reachable_from(1)` on the
diamond to return `[false, true, false, true]` — BFS semantics (start
reached). The doc comment must say exactly that; strip the waffling
draft comment when writing the real file and document plainly: "BFS
reachability; the start node is always marked reached."

- [ ] **Step 4: Verify** — `cargo test-host --quiet kernel_graph` → 14 passed; kernel `cargo check` clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(graph): Kahn topo with cycle witness, Dijkstra + path_to, reachability"`

---

### Task 4: `_graph` MicroPython binding

**Files:**
- Modify: `src/kernel/python.rs` (append `nexusai_graph_*` extern "C" fns + handle table)
- Modify: `micropython_port/nexusai_mp.c` (append `_graph` module after `_net`)
- Modify: `micropython_port/qstrdefsport.h` (add `Q(_graph)` + method qstrs)

**Interfaces:**
- Consumes: `kernel::graph::{GraphBuilder, GraphLimits, Csr, GraphError, UNREACHED}`.
- Produces (Python): `_graph.build(node_count, edges) -> handle` (edges = list of `(u, v, w)` tuples), `_graph.topo(h) -> list`, `_graph.bfs(h, start) -> list`, `_graph.shortest_path(h, start, target) -> (cost, list)`, `_graph.free(h)`.
- Produces (C ABI, in python.rs): see signatures in Step 1 code.

- [ ] **Step 1: Rust side** — append to `src/kernel/python.rs` inside the existing `pub mod ffi`-style region (same place the other `nexusai_*` fns live), following the file's locking idiom for its tables. Handle table: 16 slots per kernel (not per sandbox — matches how other `python.rs` tables are kernel-global), `Option<crate::kernel::graph::Csr>` guarded by the module's existing mutex pattern:

```rust
    // ── _graph module bridge ────────────────────────────────────────────
    // 16 live graphs max; slots are reused after free.  Rebuild-not-
    // mutate (Csr is immutable), so the bridge is 5 calls: build / topo /
    // bfs / shortest_path / free.  All outputs are written into caller
    // buffers as u32 arrays; rc<0 = error, rc>=0 = element count.
    const GRAPH_HANDLES: usize = 16;
    static GRAPH_TABLE: crate::kernel::sync::Mutex<
        [Option<crate::kernel::graph::Csr>; GRAPH_HANDLES],
    > = crate::kernel::sync::Mutex::new([const { None }; GRAPH_HANDLES]);

    /// rc: >=0 handle; -1 table full; -2 bad edge/node; -3 over limits.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_build(
        node_count: u32,
        edges: *const u32, // triples (u,v,w), edge_count*3 u32s
        edge_count: u32,
    ) -> i32 {
        let mut builder = crate::kernel::graph::GraphBuilder::new(node_count);
        for i in 0..edge_count as usize {
            let u = *edges.add(i * 3);
            let v = *edges.add(i * 3 + 1);
            let w = *edges.add(i * 3 + 2);
            if builder.add_edge(u, v, w).is_err() {
                return -2;
            }
        }
        let csr = match builder.freeze(crate::kernel::graph::GraphLimits::DEFAULT) {
            Ok(csr) => csr,
            Err(_) => return -3,
        };
        let mut table = GRAPH_TABLE.lock();
        for (slot, entry) in table.iter_mut().enumerate() {
            if entry.is_none() {
                *entry = Some(csr);
                return slot as i32;
            }
        }
        -1
    }

    /// rc: node count written to `out`; -1 bad handle; -4 cycle (cycle
    /// witness written to out[0]); -5 out buffer too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_topo(
        handle: i32,
        out: *mut u32,
        out_cap: u32,
    ) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some(csr)) = table.get(handle as usize).map(|e| e.as_ref()) else {
            return -1;
        };
        match csr.topo_sort() {
            Ok(order) => {
                if order.len() > out_cap as usize {
                    return -5;
                }
                for (i, node) in order.iter().enumerate() {
                    *out.add(i) = *node;
                }
                order.len() as i32
            }
            Err(crate::kernel::graph::GraphError::Cycle(witness)) => {
                if out_cap > 0 {
                    *out = witness;
                }
                -4
            }
            Err(_) => -1,
        }
    }

    /// rc: reached count written to `out`; -1 bad handle; -2 bad start;
    /// -5 out too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_bfs(
        handle: i32,
        start: u32,
        out: *mut u32,
        out_cap: u32,
    ) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some(csr)) = table.get(handle as usize).map(|e| e.as_ref()) else {
            return -1;
        };
        match csr.bfs(start) {
            Ok(res) => {
                if res.order.len() > out_cap as usize {
                    return -5;
                }
                for (i, node) in res.order.iter().enumerate() {
                    *out.add(i) = *node;
                }
                res.order.len() as i32
            }
            Err(_) => -2,
        }
    }

    /// rc: path length written to `out` (cost via *cost); 0 = target
    /// unreachable; -1 bad handle; -2 bad start; -5 out too small.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_shortest_path(
        handle: i32,
        start: u32,
        target: u32,
        cost: *mut u32,
        out: *mut u32,
        out_cap: u32,
    ) -> i32 {
        let table = GRAPH_TABLE.lock();
        let Some(Some(csr)) = table.get(handle as usize).map(|e| e.as_ref()) else {
            return -1;
        };
        let sp = match csr.dijkstra(start) {
            Ok(sp) => sp,
            Err(_) => return -2,
        };
        let path = sp.path_to(target);
        if path.is_empty() {
            return 0;
        }
        if path.len() > out_cap as usize {
            return -5;
        }
        *cost = sp.dist[target as usize];
        for (i, node) in path.iter().enumerate() {
            *out.add(i) = *node;
        }
        path.len() as i32
    }

    /// rc: 0 freed; -1 bad handle.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_graph_free(handle: i32) -> i32 {
        let mut table = GRAPH_TABLE.lock();
        match table.get_mut(handle as usize) {
            Some(entry @ Some(_)) => {
                *entry = None;
                0
            }
            _ => -1,
        }
    }
```

(Adapt the mutex type/path to whatever `python.rs` already uses for its
static tables — reuse the existing lock idiom found in the file, don't
invent a new one. If the file's tables use a different guard, match it.)

Spec requires sandbox memory accounting: in `nexusai_graph_build`,
before `freeze()`, estimate the CSR footprint as
`(node_count as usize + 1 + 2 * edge_count as usize) * 4` bytes and call
the file's existing `sandbox_try_reserve_memory(bytes)`; return -3 if it
refuses. Store the reserved byte count alongside the slot
(`[Option<(crate::kernel::graph::Csr, usize)>; GRAPH_HANDLES]`) and call
`sandbox_release_memory(bytes)` in `nexusai_graph_free` (and on the
error paths after a successful reserve). Adjust the table accesses in
the other fns to match the tuple (`entry.as_ref().map(|(csr, _)| csr)`).

- [ ] **Step 2: C side** — append to `micropython_port/nexusai_mp.c` after the `_net` module, mirroring its shape:

```c
// ─────────────────────────────────────────────────────────────────────────────
// _graph — kernel graph core (CSR: topo/bfs/shortest_path) for scripts
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_graph_build(unsigned int node_count, const unsigned int *edges,
                               unsigned int edge_count);
extern int nexusai_graph_topo(int handle, unsigned int *out, unsigned int out_cap);
extern int nexusai_graph_bfs(int handle, unsigned int start, unsigned int *out,
                             unsigned int out_cap);
extern int nexusai_graph_shortest_path(int handle, unsigned int start,
                                       unsigned int target, unsigned int *cost,
                                       unsigned int *out, unsigned int out_cap);
extern int nexusai_graph_free(int handle);

#define GRAPH_MAX_OUT 4096u

/* _graph.build(node_count, [(u, v, w), ...]) -> handle */
static mp_obj_t graph_build(mp_obj_t node_count_in, mp_obj_t edges_in) {
    mp_int_t node_count = mp_obj_get_int(node_count_in);
    size_t n_edges;
    mp_obj_t *items;
    mp_obj_get_array(edges_in, &n_edges, &items);
    unsigned int *flat = m_new(unsigned int, n_edges * 3);
    for (size_t i = 0; i < n_edges; i++) {
        size_t tlen;
        mp_obj_t *tup;
        mp_obj_get_array(items[i], &tlen, &tup);
        if (tlen != 3) {
            m_del(unsigned int, flat, n_edges * 3);
            mp_raise_ValueError(MP_ERROR_TEXT("edge must be (u, v, w)"));
        }
        flat[i * 3]     = (unsigned int)mp_obj_get_int(tup[0]);
        flat[i * 3 + 1] = (unsigned int)mp_obj_get_int(tup[1]);
        flat[i * 3 + 2] = (unsigned int)mp_obj_get_int(tup[2]);
    }
    int rc = nexusai_graph_build((unsigned int)node_count, flat,
                                 (unsigned int)n_edges);
    m_del(unsigned int, flat, n_edges * 3);
    if (rc == -1) mp_raise_ValueError(MP_ERROR_TEXT("graph table full"));
    if (rc == -2) mp_raise_ValueError(MP_ERROR_TEXT("edge node out of range"));
    if (rc < 0)   mp_raise_ValueError(MP_ERROR_TEXT("graph too large"));
    return MP_OBJ_NEW_SMALL_INT(rc);
}
MP_DEFINE_CONST_FUN_OBJ_2(graph_build_obj, graph_build);

static mp_obj_t graph_list_from(unsigned int *buf, int count) {
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (int i = 0; i < count; i++) {
        mp_obj_list_append(list, MP_OBJ_NEW_SMALL_INT(buf[i]));
    }
    return list;
}

/* _graph.topo(handle) -> [nodes] | raises ValueError on cycle */
static mp_obj_t graph_topo(mp_obj_t handle_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    int rc = nexusai_graph_topo(mp_obj_get_int(handle_in), out, GRAPH_MAX_OUT);
    if (rc < 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        if (rc == -4) mp_raise_ValueError(MP_ERROR_TEXT("graph has a cycle"));
        mp_raise_ValueError(MP_ERROR_TEXT("bad graph handle"));
    }
    mp_obj_t list = graph_list_from(out, rc);
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_1(graph_topo_obj, graph_topo);

/* _graph.bfs(handle, start) -> [nodes in visit order] */
static mp_obj_t graph_bfs(mp_obj_t handle_in, mp_obj_t start_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    int rc = nexusai_graph_bfs(mp_obj_get_int(handle_in),
                               (unsigned int)mp_obj_get_int(start_in),
                               out, GRAPH_MAX_OUT);
    if (rc < 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        mp_raise_ValueError(MP_ERROR_TEXT("bad handle or start"));
    }
    mp_obj_t list = graph_list_from(out, rc);
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_2(graph_bfs_obj, graph_bfs);

/* _graph.shortest_path(handle, start, target) -> (cost, [nodes]) | None */
static mp_obj_t graph_shortest_path(mp_obj_t handle_in, mp_obj_t start_in,
                                    mp_obj_t target_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    unsigned int cost = 0;
    int rc = nexusai_graph_shortest_path(mp_obj_get_int(handle_in),
                                         (unsigned int)mp_obj_get_int(start_in),
                                         (unsigned int)mp_obj_get_int(target_in),
                                         &cost, out, GRAPH_MAX_OUT);
    if (rc < 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        mp_raise_ValueError(MP_ERROR_TEXT("bad handle or start"));
    }
    if (rc == 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        return mp_const_none;
    }
    mp_obj_t items[2] = { mp_obj_new_int_from_uint(cost), graph_list_from(out, rc) };
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_3(graph_shortest_path_obj, graph_shortest_path);

/* _graph.free(handle) -> None */
static mp_obj_t graph_free_fn(mp_obj_t handle_in) {
    if (nexusai_graph_free(mp_obj_get_int(handle_in)) != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad graph handle"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(graph_free_fn_obj, graph_free_fn);

static const mp_rom_map_elem_t graph_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),      MP_ROM_QSTR(MP_QSTR__graph)          },
    { MP_ROM_QSTR(MP_QSTR_build),         MP_ROM_PTR(&graph_build_obj)         },
    { MP_ROM_QSTR(MP_QSTR_topo),          MP_ROM_PTR(&graph_topo_obj)          },
    { MP_ROM_QSTR(MP_QSTR_bfs),           MP_ROM_PTR(&graph_bfs_obj)           },
    { MP_ROM_QSTR(MP_QSTR_shortest_path), MP_ROM_PTR(&graph_shortest_path_obj) },
    { MP_ROM_QSTR(MP_QSTR_free),          MP_ROM_PTR(&graph_free_fn_obj)       },
};
MP_DEFINE_CONST_DICT(graph_module_globals, graph_module_globals_table);

const mp_obj_module_t mp_module__graph = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&graph_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__graph, mp_module__graph);
```

Add to `micropython_port/qstrdefsport.h` (near `Q(_net)`):

```c
Q(_graph)
Q(shortest_path)
```

(`build`, `topo`, `bfs`, `free` qstrs likely already exist from other
modules — grep first; add any that are missing.)

- [ ] **Step 3: Verify** — `make build-with-micropython` (or the repo's micropython build target) compiles clean; `cargo check --target aarch64-unknown-none` clean without the micropython feature too.

- [ ] **Step 4: Smoke test** — run the repo's existing python test path (e.g. `make test-pip-cli` or QEMU python console) and execute:

```python
import _graph
h = _graph.build(4, [(0,1,1),(0,2,4),(1,3,2),(2,3,1)])
assert _graph.topo(h)[0] == 0
assert _graph.bfs(h, 0) == [0,1,2,3]
assert _graph.shortest_path(h, 0, 3) == (3, [0,1,3])
_graph.free(h)
```

If the QEMU python path is blocked by the HIPAA seed gate ordering (known
quirk), the compile-clean build is the merge gate and the script above
runs on the board instead.

- [ ] **Step 5: Commit** — `git add -u micropython_port src/kernel/python.rs && git commit -m "feat(graph): _graph MicroPython module (build/topo/bfs/shortest_path/free)"`
