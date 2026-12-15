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
        let mut offsets = alloc::vec![0; n + 1];
        for &(from, _, _) in &self.edges {
            offsets[from as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..n].to_vec();
        let mut targets = alloc::vec![0; self.edges.len()];
        let mut weights = alloc::vec![0; self.edges.len()];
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

/// Result of `Csr::bfs`.
#[derive(Debug)]
pub struct BfsResult {
    pub order: Vec<u32>,
    pub parent: Vec<u32>,
}

/// Result of `Csr::dijkstra`.  `dist[n] == UNREACHED` means unreachable;
/// `predecessor` supports `path_to`.
#[derive(Debug)]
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

/// Immutable compressed-sparse-row adjacency.  Payloads live in the
/// caller's own parallel `Vec`s — this struct holds topology only.
#[derive(Debug)]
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

    /// Transposed CSR (every edge u→v becomes v→u, weight kept).  O(V+E)
    /// counting sort. Output rows are grouped in ascending-source order;
    /// `reverse()` twice restores the edge MULTISET per node (targets+weights
    /// as pairs), not necessarily the original insertion order within a row.
    /// The DAG runner reads in-edges from this; the knowledge graph uses it
    /// for back-links.
    pub fn reverse(&self) -> Csr {
        let n = self.node_count as usize;
        let mut offsets = alloc::vec![0; n + 1];
        for &to in &self.targets {
            offsets[to as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..n].to_vec();
        let mut targets = alloc::vec![0; self.targets.len()];
        let mut weights = alloc::vec![0; self.targets.len()];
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

    /// Kahn's algorithm.  `Err(Cycle(witness))` names one node left with
    /// nonzero in-degree — a node on (or downstream of) a cycle — so
    /// callers can report the offender.
    pub fn topo_sort(&self) -> Result<Vec<u32>, GraphError> {
        let n = self.node_count as usize;
        let mut in_degree = alloc::vec![0; n];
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

    /// BFS reachability; the start node is always marked reached.
    pub fn reachable_from(&self, start: u32) -> Result<Vec<bool>, GraphError> {
        let bfs = self.bfs(start)?;
        let mut reached = Vec::new();
        reached.resize(self.node_count as usize, false);
        for &node in &bfs.order {
            reached[node as usize] = true;
        }
        Ok(reached)
    }
}
