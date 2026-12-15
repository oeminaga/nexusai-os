# Graph Core Library — Design Spec

Date: 2026-08-21
Status: approved (approach A)
Sub-project: 1 of 4 in the graph-engineering program
(1 graph core → 2 task/pipeline DAG runner → 3 knowledge graph for RAG →
4 compute-graph engine; each later sub-project gets its own spec)

## Purpose

A single reusable graph substrate for the kernel, so the three upcoming
consumers (task DAG runner, knowledge-graph RAG, compute-graph engine) do
not each hand-roll adjacency structures. The library holds topology only —
never domain data — and is pure enough to be host-tested verbatim.

## Non-goals

- Persistence / serialization (consumers decide their own on-disk forms).
- Mutation after freeze (rebuild instead; builders are cheap).
- Generic weight types (u32 only until a consumer demonstrates need).
- Concurrency (instances are owned and used by one consumer at a time).
- Graphs larger than the freeze-time caps (this is a kernel, not a DB).

## Placement and constraints

- New file `src/kernel/graph.rs`, registered in `src/kernel/mod.rs`.
- `no_std` + `alloc` only. Zero imports from the rest of the kernel: no
  `fs`, no drivers, no statics, no `unsafe`, no recursion (kernel stacks
  are small; all traversals are iterative with explicit work lists).
- Host tests include the file directly via `#[path]` in
  `tests/kernel_unit_tests.rs` (same mechanism as `protobuf.rs`) — the
  REAL code is tested, not a replica.

## Data model

Nodes are dense `u32` indices `0..node_count`. Callers keep node payloads
in their own parallel `Vec`s; the library never sees them.

```rust
pub struct GraphBuilder {
    node_count: u32,
    edges: Vec<(u32, u32, u32)>, // (from, to, weight)
}

impl GraphBuilder {
    pub fn new(node_count: u32) -> Self;
    pub fn add_edge(&mut self, from: u32, to: u32, weight: u32)
        -> Result<(), GraphError>;               // NodeOutOfRange checked here
    pub fn freeze(self, limits: GraphLimits) -> Result<Csr, GraphError>;
}

pub struct GraphLimits { pub max_nodes: u32, pub max_edges: u32 }
impl GraphLimits { pub const DEFAULT: Self; /* 1_048_576 nodes, 8_388_608 edges */ }

pub struct Csr {
    offsets: Vec<u32>,  // len = node_count + 1
    targets: Vec<u32>,  // len = edge_count, sorted per source node
    weights: Vec<u32>,  // len = edge_count, parallel to targets
}
```

`Csr` is immutable after `freeze()`. Edges are directed; undirected
callers add both arcs. Parallel edges and self-loops are permitted
(consumers that care filter at build time).

Accessors: `node_count()`, `edge_count()`, `neighbors(u) -> &[u32]`,
`neighbor_weights(u) -> (&[u32], &[u32])`, `out_degree(u)`.

`Csr::reverse(&self) -> Csr` builds the transpose (counting sort over
targets, O(V+E)) — the DAG runner needs in-edges for readiness tracking,
the knowledge graph needs back-links.

## Algorithms (phase 1)

All iterative, all O(V+E) memory or better, all returning plain `Vec`s:

- `bfs(&self, start: u32) -> Result<BfsResult, GraphError>` —
  `order: Vec<u32>` plus `parent: Vec<u32>` (`u32::MAX` = unreached).
- `dfs_post_order(&self, start: u32) -> Result<Vec<u32>, GraphError>` —
  explicit stack, no recursion.
- `topo_sort(&self) -> Result<Vec<u32>, GraphError>` — Kahn's algorithm;
  on cycle returns `GraphError::Cycle(witness)` where `witness` is one
  node on a cycle (a leftover node with nonzero in-degree), so the DAG
  runner and CLI can name the offender.
- `dijkstra(&self, start: u32) -> Result<ShortestPaths, GraphError>` —
  binary heap over `(dist, node)`; `dist: Vec<u32>` saturating at
  `u32::MAX` = unreachable, plus `predecessor: Vec<u32>` for path
  reconstruction (`path_to(target) -> Vec<u32>` helper).
- `reachable_from(&self, start: u32) -> Result<Vec<bool>, GraphError>`
  (out-of-range start errors, matching the other traversals).

## Errors

```rust
pub enum GraphError {
    NodeOutOfRange, // add_edge/query with node >= node_count
    TooLarge,       // freeze() over GraphLimits
    Cycle(u32),     // topo_sort only; payload = witness node on a cycle
}
```

No panics on any input reachable from public API (enforced by tests,
including the degenerate cases: 0 nodes, 0 edges, self-loops, parallel
edges, star and chain shapes at limit boundaries).

## MicroPython binding `_graph` (thin, last step)

Same native-module mechanism as `_llm`, memory-accounted against the
sandbox budget:

- `_graph.build(node_count, [(u, v, w), ...]) -> handle`
- `_graph.topo(handle) -> list | raises ValueError("cycle at <n>")`
- `_graph.bfs(handle, start) -> list`
- `_graph.shortest_path(handle, start, target) -> (cost, [nodes])`
- `_graph.free(handle)`

Handles are indices into a small fixed-capacity table (e.g. 16 live
graphs per sandbox); exceeding it raises. Binding failures never touch
kernel state beyond the table.

## Testing

Host-side in `tests/kernel_unit_tests.rs` (`#[path]` include):

- CSR construction: offsets/targets/weights against hand-computed
  fixtures; empty graph; duplicate + self-loop edges; limit rejection.
- `reverse()`: transpose of fixtures; double-reverse == original.
- BFS/DFS: orders and parents on diamond, chain, disconnected shapes.
- Topo: valid order property-checked (every edge u→v has u before v);
  cycle detection returns a node actually on the cycle.
- Dijkstra: fixtures with known distances, unreachable nodes,
  zero-weight edges, saturation at u32::MAX.
- No-panic sweep over degenerate inputs.

Kernel build gate: `cargo check --target aarch64-unknown-none` clean.

## Build sequence (implementation plan input)

1. `graph.rs`: builder + freeze + CSR accessors, with tests.
2. `reverse`, BFS, DFS, with tests.
3. `topo_sort`, `dijkstra` + `path_to`, `reachable_from`, with tests.
4. Register in `mod.rs`; kernel target check.
5. `_graph` MicroPython binding + sandbox accounting, smoke-tested via
   the existing python test path.
