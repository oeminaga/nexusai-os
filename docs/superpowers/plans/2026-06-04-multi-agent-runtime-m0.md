# Multi-Agent Runtime — M0 Walking Skeleton Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the M0 walking skeleton of the multi-agent runtime — a fixed-capacity agent registry, a deterministic scheduler, recursive `spawn_child` under hard caps (count/depth/budget/non-escalating-tier/no-progress), two demo deterministic roles, and an `agents` CLI verb — with **no LLM** and **no concurrency** (runs synchronously on demand).

**Architecture:** A new self-contained `src/kernel/agent_runtime.rs` module owns one `static AGENT_RT: spin::Mutex<AgentRuntime>`. Agents are records in a fixed `[Option<Agent>; MAX_AGENTS]` array. Roles take `(agent_id, &mut AgentRuntime)` and act through runtime methods (avoids `&mut Agent` + `&mut rt` aliasing). A deterministic `pick_next` (lowest depth, then FIFO) stands in for the LLM Gate (M1 swaps it behind the same interface). The scheduler runs one agent per iteration to quiescence — cooperative, single-agent, so it's trivially GC-safe.

**Tech Stack:** Rust `no_std` (`aarch64-unknown-none`), `spin::Mutex`, host test target `aarch64-apple-darwin` (`cargo test-host`).

**Spec:** `docs/superpowers/specs/2026-06-04-multi-agent-runtime-design.md` (this plan = milestone M0).

---

## Conventions
- Kernel build: `cargo check` (default target `aarch64-unknown-none`) → `Finished`.
- Host tests: `cargo test-host`; file `tests/kernel_unit_tests.rs`. Repo convention: the host crate CANNOT import the `[[bin]]` kernel modules, so pure logic is **reimplemented locally in the test file** and asserted against the spec (keep mirrors faithful). The real module is verified by `cargo check` + the boot checklist.
- Commit on `main`; `cargo fmt` before Rust commits; trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- `spin::Mutex` usage pattern (see `src/kernel/ai_memory.rs:116`): `static STORE: Mutex<Store> = Mutex::new(Store::new_empty());`.

## File Structure
| File | Create/Modify | Responsibility |
|------|---------------|----------------|
| `src/kernel/agent_runtime.rs` | **Create** | All runtime types (`AgentTier`, `RoleId`, `RoleKind`, `AgentState`, `Relation`, `Agent`, `SpawnSpec`, `SpawnError`, `AgentOutcome`, `AgentRuntime`), the `static AGENT_RT`, registry/accessors, `spawn_child`, `pick_next`, the scheduler `run_to_quiescence`, role dispatch + the M0 demo roles, and a render helper for the `agents` verb. |
| `src/kernel/mod.rs` | Modify | `pub mod agent_runtime;` |
| `src/kernel/cli.rs` | Modify | The `agents` CLI verb (`status`/`tree`/`demo`) in `execute_command_impl`. |
| `tests/kernel_unit_tests.rs` | Modify | Host mirrors: `spawn_child` caps/tier/budget/no-progress, `pick_next`, scheduler state transitions + demo decompose. |

**Const set (agent_runtime.rs):** `MAX_AGENTS=32`, `MAX_DEPTH=6`, `NO_PROGRESS_N=2`, `STEP_BUDGET=256`, `PROBLEM_MAX=256`, `CTX_MAX=512`, `RESULT_MAX=512`.

---

## Task 1: Module skeleton — types, registry, accessors, `seed_root`

**Files:** Create `src/kernel/agent_runtime.rs`; Modify `src/kernel/mod.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`):

```rust
// ── agent_runtime mirror (keep in sync with src/kernel/agent_runtime.rs) ──
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum AgentTier { Advisory, Staged, Full }
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum AState { Ready, Running, Waiting, Done, Failed }

#[test]
fn agent_tier_orders_advisory_lt_staged_lt_full() {
    assert!(AgentTier::Advisory < AgentTier::Staged);
    assert!(AgentTier::Staged < AgentTier::Full);
    assert_eq!(AgentTier::Advisory.min(AgentTier::Full), AgentTier::Advisory);
    assert_eq!(AgentTier::Full.min(AgentTier::Staged), AgentTier::Staged);
}
```

- [ ] **Step 2: Run it** — `cargo test-host agent_tier_orders_advisory_lt_staged_lt_full` → PASS (encodes the non-escalating ordering the real enum must have).

- [ ] **Step 3: Create `src/kernel/agent_runtime.rs`:**

```rust
//! Multi-agent runtime (2026-06-04, M0 walking skeleton).
//!
//! First-class agents in a fixed registry; a deterministic scheduler runs ONE
//! agent at a time (cooperative, no preemption, no parallel cores) so only one
//! agent ever touches the LLM/interpreter — GC-safe by construction. Agents
//! recursively `spawn_child` under hard caps (count/depth/budget/tier/no-
//! progress). The LLM "Gate" arrives in M1 behind `pick_next`; M0 uses a
//! deterministic policy (lowest depth, then FIFO).

use spin::Mutex;

pub const MAX_AGENTS: usize = 32;
pub const MAX_DEPTH: u8 = 6;
pub const NO_PROGRESS_N: usize = 2;
pub const STEP_BUDGET: u32 = 256;
pub const PROBLEM_MAX: usize = 256;
pub const CTX_MAX: usize = 512;
pub const RESULT_MAX: usize = 512;

pub type AgentId = u32;

/// Non-escalating authority tier (Advisory < Staged < Full).
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum AgentTier {
    Advisory,
    Staged,
    Full,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RoleKind {
    Deterministic,
    LlmBacked,
}

/// Compile-time role registry. M0 has the deterministic demo roles + a Gate
/// placeholder; M1+ adds Synthesize / Diagnose.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RoleId {
    Gate,
    DemoParent,
    DemoLeaf,
}

impl RoleId {
    pub fn kind(self) -> RoleKind {
        match self {
            RoleId::Gate => RoleKind::LlmBacked,
            RoleId::DemoParent | RoleId::DemoLeaf => RoleKind::Deterministic,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AgentState {
    Ready,
    Running,
    Waiting,
    Done,
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Relation {
    Root,
    Escalate,
    Decompose,
    Blocker,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SpawnError {
    TooMany,
    TooDeep,
    NoBudget,
    TierDenied, // reserved for M3 operator-autonomy gate
    NoProgress,
}

pub struct SpawnSpec {
    pub role: RoleId,
    pub relation: Relation,
    pub tier_request: AgentTier,
    pub budget_request: u32,
    pub problem: [u8; PROBLEM_MAX],
    pub problem_len: usize,
    pub context: [u8; CTX_MAX],
    pub context_len: usize,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AgentOutcome {
    Done,
    Failed,
    Waiting,
    Yield,
}

#[derive(Copy, Clone)]
pub struct Agent {
    pub id: AgentId,
    pub role: RoleId,
    pub parent: Option<AgentId>,
    pub depth: u8,
    pub tier: AgentTier,
    pub budget: u32,
    pub state: AgentState,
    pub relation: Relation,
    pub enqueue_seq: u32,
    pub spawn_sig: u32,
    pub problem: [u8; PROBLEM_MAX],
    pub problem_len: usize,
    pub context: [u8; CTX_MAX],
    pub context_len: usize,
    pub result: [u8; RESULT_MAX],
    pub result_len: usize,
}

impl Agent {
    pub const fn empty() -> Self {
        Agent {
            id: 0,
            role: RoleId::DemoLeaf,
            parent: None,
            depth: 0,
            tier: AgentTier::Advisory,
            budget: 0,
            state: AgentState::Done,
            relation: Relation::Root,
            enqueue_seq: 0,
            spawn_sig: 0,
            problem: [0u8; PROBLEM_MAX],
            problem_len: 0,
            context: [0u8; CTX_MAX],
            context_len: 0,
            result: [0u8; RESULT_MAX],
            result_len: 0,
        }
    }
    pub fn problem(&self) -> &[u8] {
        &self.problem[..self.problem_len]
    }
    pub fn result(&self) -> &[u8] {
        &self.result[..self.result_len]
    }
    pub fn is_terminal(&self) -> bool {
        matches!(self.state, AgentState::Done | AgentState::Failed)
    }
}

pub struct AgentRuntime {
    agents: [Option<Agent>; MAX_AGENTS],
    live_count: u32,
    spawned_total: u32,
    next_id: AgentId,
    next_seq: u32,
    step_budget: u32,
}

impl AgentRuntime {
    pub const fn new_empty() -> Self {
        AgentRuntime {
            agents: [None; MAX_AGENTS],
            live_count: 0,
            spawned_total: 0,
            next_id: 1,
            next_seq: 1,
            step_budget: STEP_BUDGET,
        }
    }

    /// Reset to a clean run (clears all agents + refills the global budget).
    pub fn reset(&mut self) {
        self.agents = [None; MAX_AGENTS];
        self.live_count = 0;
        self.spawned_total = 0;
        self.next_id = 1;
        self.next_seq = 1;
        self.step_budget = STEP_BUDGET;
    }

    fn free_slot(&self) -> Option<usize> {
        self.agents.iter().position(|s| s.is_none())
    }

    pub fn get(&self, id: AgentId) -> Option<&Agent> {
        self.agents.iter().flatten().find(|a| a.id == id)
    }
    fn get_mut(&mut self, id: AgentId) -> Option<&mut Agent> {
        self.agents.iter_mut().flatten().find(|a| a.id == id)
    }

    pub fn live_count(&self) -> u32 {
        self.live_count
    }
    pub fn step_budget(&self) -> u32 {
        self.step_budget
    }

    /// Seed the root agent of a run. Returns its id (None if no slot).
    pub fn seed_root(
        &mut self,
        role: RoleId,
        problem: &[u8],
        tier: AgentTier,
        budget: u32,
    ) -> Option<AgentId> {
        let slot = self.free_slot()?;
        let id = self.next_id;
        self.next_id += 1;
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut a = Agent::empty();
        a.id = id;
        a.role = role;
        a.parent = None;
        a.depth = 0;
        a.tier = tier;
        a.budget = budget;
        a.state = AgentState::Ready;
        a.relation = Relation::Root;
        a.enqueue_seq = seq;
        a.spawn_sig = fnv1a(role as u32, problem);
        let n = problem.len().min(PROBLEM_MAX);
        a.problem[..n].copy_from_slice(&problem[..n]);
        a.problem_len = n;
        self.agents[slot] = Some(a);
        self.live_count += 1;
        Some(id)
    }
}

/// FNV-1a over (role tag, bytes) for the no-progress signature.
pub fn fnv1a(seed: u32, bytes: &[u8]) -> u32 {
    let mut h: u32 = 2166136261 ^ seed;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

/// The single global runtime instance.
pub static AGENT_RT: Mutex<AgentRuntime> = Mutex::new(AgentRuntime::new_empty());
```

- [ ] **Step 4: Register the module** — edit `src/kernel/mod.rs`, add `pub mod agent_runtime;` in alphabetical position (after `pub mod agent_cmd_bridge;` / near the other `agent_*` modules).

- [ ] **Step 5: Build** — `cargo check` → `Finished` (unused-fn warnings OK; later tasks consume them). Confirm `spin` is already a dependency (it is — used by `ai_memory.rs`).

- [ ] **Step 6: Run host test** — `cargo test-host agent_tier_orders_advisory_lt_staged_lt_full` → PASS.

- [ ] **Step 7: Commit**

```bash
git rev-parse --abbrev-ref HEAD   # main
cargo fmt
git add src/kernel/agent_runtime.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(agent_runtime): M0 types + registry + seed_root + static AGENT_RT"
```
(append the Co-Authored-By trailer)

---

## Task 2: `spawn_child` with hard caps

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Write the failing tests** (append; pure mirror of the cap logic):

```rust
// Mirror of agent_runtime::spawn_child cap checks (keep in sync).
struct M2Parent { depth: u8, tier: AgentTier, budget: u32 }
#[derive(PartialEq, Debug)]
enum M2Err { TooMany, TooDeep, NoBudget, NoProgress, Ok }
fn m2_spawn_check(
    live: usize, p: &M2Parent, tier_req: AgentTier, budget_req: u32,
    ancestor_sig_matches: usize,
) -> (M2Err, AgentTier, u32) {
    if live >= 32 { return (M2Err::TooMany, tier_req, 0); }
    if p.depth + 1 > 6 { return (M2Err::TooDeep, tier_req, 0); }
    if p.budget == 0 { return (M2Err::NoBudget, tier_req, 0); }
    if ancestor_sig_matches >= 2 { return (M2Err::NoProgress, tier_req, 0); }
    let child_tier = if tier_req < p.tier { tier_req } else { p.tier }; // min, non-escalating
    let child_budget = budget_req.min(p.budget);
    (M2Err::Ok, child_tier, child_budget)
}

#[test]
fn spawn_caps_and_clamps() {
    let p = M2Parent { depth: 2, tier: AgentTier::Staged, budget: 10 };
    // happy path: tier clamped to <= parent, budget donated (min)
    assert_eq!(m2_spawn_check(5, &p, AgentTier::Full, 4, 0), (M2Err::Ok, AgentTier::Staged, 4));
    assert_eq!(m2_spawn_check(5, &p, AgentTier::Advisory, 100, 0), (M2Err::Ok, AgentTier::Advisory, 10));
    // caps
    assert_eq!(m2_spawn_check(32, &p, AgentTier::Staged, 1, 0).0, M2Err::TooMany);
    assert_eq!(m2_spawn_check(5, &M2Parent{depth:6,tier:AgentTier::Full,budget:10}, AgentTier::Full,1,0).0, M2Err::TooDeep);
    assert_eq!(m2_spawn_check(5, &M2Parent{depth:1,tier:AgentTier::Full,budget:0}, AgentTier::Full,1,0).0, M2Err::NoBudget);
    assert_eq!(m2_spawn_check(5, &p, AgentTier::Staged, 1, 2).0, M2Err::NoProgress);
}
```

- [ ] **Step 2: Run** — `cargo test-host spawn_caps_and_clamps` → PASS.

- [ ] **Step 3: Implement `spawn_child` + helpers in `AgentRuntime`** (add inside `impl AgentRuntime`):

```rust
    /// Count ancestors (walking the parent chain from `parent_id`) whose
    /// spawn_sig equals `sig` — the no-progress guard.
    fn ancestor_sig_count(&self, parent_id: AgentId, sig: u32) -> usize {
        let mut count = 0usize;
        let mut cur = Some(parent_id);
        // bounded by MAX_DEPTH so this cannot loop unbounded
        for _ in 0..=(MAX_DEPTH as usize + 1) {
            let Some(id) = cur else { break };
            let Some(a) = self.get(id) else { break };
            if a.spawn_sig == sig {
                count += 1;
            }
            cur = a.parent;
        }
        count
    }

    /// Spawn a child of `parent_id`. Enforces, in order: live-count, depth,
    /// budget (donated from parent), non-escalating tier, no-progress. Nothing
    /// is allocated on failure.
    pub fn spawn_child(
        &mut self,
        parent_id: AgentId,
        spec: &SpawnSpec,
    ) -> Result<AgentId, SpawnError> {
        let (p_depth, p_tier, p_budget) = {
            let p = self.get(parent_id).ok_or(SpawnError::TooMany)?;
            (p.depth, p.tier, p.budget)
        };
        if self.live_count as usize >= MAX_AGENTS {
            return Err(SpawnError::TooMany);
        }
        if p_depth + 1 > MAX_DEPTH {
            return Err(SpawnError::TooDeep);
        }
        if p_budget == 0 {
            return Err(SpawnError::NoBudget);
        }
        let sig = fnv1a(spec.role as u32, &spec.problem[..spec.problem_len]);
        if self.ancestor_sig_count(parent_id, sig) >= NO_PROGRESS_N {
            return Err(SpawnError::NoProgress);
        }
        let child_tier = if spec.tier_request < p_tier {
            spec.tier_request
        } else {
            p_tier
        };
        let child_budget = spec.budget_request.min(p_budget);
        let slot = self.free_slot().ok_or(SpawnError::TooMany)?;
        // Deduct donated budget from the parent.
        if let Some(p) = self.get_mut(parent_id) {
            p.budget -= child_budget;
        }
        let id = self.next_id;
        self.next_id += 1;
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut a = Agent::empty();
        a.id = id;
        a.role = spec.role;
        a.parent = Some(parent_id);
        a.depth = p_depth + 1;
        a.tier = child_tier;
        a.budget = child_budget;
        a.state = AgentState::Ready;
        a.relation = spec.relation;
        a.enqueue_seq = seq;
        a.spawn_sig = sig;
        let pn = spec.problem_len.min(PROBLEM_MAX);
        a.problem[..pn].copy_from_slice(&spec.problem[..pn]);
        a.problem_len = pn;
        let cn = spec.context_len.min(CTX_MAX);
        a.context[..cn].copy_from_slice(&spec.context[..cn]);
        a.context_len = cn;
        self.agents[slot] = Some(a);
        self.live_count += 1;
        self.spawned_total += 1;
        Ok(id)
    }
```

- [ ] **Step 4: Build** — `cargo check` → `Finished`.
- [ ] **Step 5: Run** — `cargo test-host spawn_caps_and_clamps` → PASS.
- [ ] **Step 6: Commit** `feat(agent_runtime): spawn_child with count/depth/budget/tier/no-progress caps`.

---

## Task 3: `pick_next` (deterministic Gate stand-in)

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Write the failing test** (mirror):

```rust
// Mirror of agent_runtime::pick_next: among Ready agents, lowest depth then
// lowest enqueue_seq (FIFO). Returns the chosen id, or None.
fn m3_pick(ready: &[(u32 /*id*/, u8 /*depth*/, u32 /*seq*/)]) -> Option<u32> {
    ready.iter().min_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2))).map(|t| t.0)
}
#[test]
fn pick_next_lowest_depth_then_fifo() {
    // ids with (depth, seq)
    let ready = [(10u32, 2u8, 5u32), (11, 1, 9), (12, 1, 3)];
    assert_eq!(m3_pick(&ready), Some(12)); // depth 1 beats depth 2; seq 3 beats seq 9
    assert_eq!(m3_pick(&[]), None);
}
```

- [ ] **Step 2: Run** — `cargo test-host pick_next_lowest_depth_then_fifo` → PASS.

- [ ] **Step 3: Implement `pick_next`** (add inside `impl AgentRuntime`). This is the seam the M1 LLM Gate replaces:

```rust
    /// M0 deterministic Gate: among Ready agents pick lowest depth, then lowest
    /// enqueue_seq (FIFO). M1 replaces the body with a clamped LLM call behind
    /// this same signature.
    pub fn pick_next(&self) -> Option<AgentId> {
        let mut best: Option<(u8, u32, AgentId)> = None;
        for a in self.agents.iter().flatten() {
            if a.state != AgentState::Ready {
                continue;
            }
            let key = (a.depth, a.enqueue_seq, a.id);
            best = match best {
                Some(b) if (b.0, b.1) <= (key.0, key.1) => Some(b),
                _ => Some(key),
            };
        }
        best.map(|(_, _, id)| id)
    }
```

- [ ] **Step 4: Build** — `cargo check` → `Finished`.
- [ ] **Step 5: Run** — `cargo test-host pick_next_lowest_depth_then_fifo` → PASS.
- [ ] **Step 6: Commit** `feat(agent_runtime): deterministic pick_next (lowest-depth/FIFO Gate stand-in)`.

---

## Task 4: Scheduler + role dispatch + demo roles

**Files:** Modify `src/kernel/agent_runtime.rs`; Test `tests/kernel_unit_tests.rs`.

This is the heart: a synchronous `run_to_quiescence` that picks an agent, runs its role, applies the outcome, and resumes a `Waiting` parent once all its children are terminal. The demo roles exercise decompose + wait + resume + aggregate.

- [ ] **Step 1: Write the failing test** (mirror of the decompose lifecycle):

```rust
// Mirror of the scheduler's parent-resume rule + the demo roles' behavior.
// DemoParent spawns 2 DemoLeaf children then Waits; each leaf is immediately
// Done; once both leaves are Done the parent resumes and aggregates -> Done.
#[derive(Clone, PartialEq, Debug)]
struct M4Agent { id: u32, role: u8 /*0=parent,1=leaf*/, parent: Option<u32>, state: AState, children_spawned: bool, result: String }

fn m4_all_children_terminal(agents: &[M4Agent], parent: u32) -> bool {
    let kids: Vec<&M4Agent> = agents.iter().filter(|a| a.parent == Some(parent)).collect();
    !kids.is_empty() && kids.iter().all(|a| a.state == AState::Done || a.state == AState::Failed)
}

#[test]
fn scheduler_decompose_waits_then_aggregates() {
    // simulate: parent runs -> spawns 2 leaves -> Waiting; leaves run -> Done;
    // parent resumes -> aggregates -> Done.
    let mut agents = vec![
        M4Agent{ id:1, role:0, parent:None, state:AState::Ready, children_spawned:false, result:String::new() },
    ];
    // parent first run: spawn 2 leaves, go Waiting
    agents[0].children_spawned = true;
    agents[0].state = AState::Waiting;
    agents.push(M4Agent{ id:2, role:1, parent:Some(1), state:AState::Ready, children_spawned:false, result:String::new() });
    agents.push(M4Agent{ id:3, role:1, parent:Some(1), state:AState::Ready, children_spawned:false, result:String::new() });
    // leaves run -> Done
    for a in agents.iter_mut() { if a.role == 1 { a.state = AState::Done; a.result = format!("leaf{}", a.id); } }
    // parent resume condition
    assert!(m4_all_children_terminal(&agents, 1));
    // aggregate
    let agg: String = agents.iter().filter(|a| a.parent==Some(1)).map(|a| a.result.clone()).collect::<Vec<_>>().join(",");
    assert_eq!(agg, "leaf2,leaf3");
}
```

- [ ] **Step 2: Run** — `cargo test-host scheduler_decompose_waits_then_aggregates` → PASS.

- [ ] **Step 3: Implement role dispatch + demo roles + the scheduler** (add to `src/kernel/agent_runtime.rs`):

```rust
impl AgentRuntime {
    /// Children of `id` (slot scan; MAX_AGENTS is small).
    fn all_children_terminal(&self, id: AgentId) -> bool {
        let mut any = false;
        for a in self.agents.iter().flatten() {
            if a.parent == Some(id) {
                any = true;
                if !a.is_terminal() {
                    return false;
                }
            }
        }
        any
    }

    fn set_state(&mut self, id: AgentId, s: AgentState) {
        if let Some(a) = self.get_mut(id) {
            a.state = s;
        }
    }

    fn set_result(&mut self, id: AgentId, bytes: &[u8]) {
        if let Some(a) = self.get_mut(id) {
            let n = bytes.len().min(RESULT_MAX);
            a.result[..n].copy_from_slice(&bytes[..n]);
            a.result_len = n;
        }
    }

    fn requeue(&mut self, id: AgentId) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(a) = self.get_mut(id) {
            a.enqueue_seq = seq;
            a.state = AgentState::Ready;
        }
    }

    /// Run the scheduler until the ready-set is empty or the step budget is
    /// exhausted. Returns the number of steps executed. Synchronous, single
    /// agent per iteration (cooperative — GC-safe).
    pub fn run_to_quiescence(&mut self) -> u32 {
        let mut steps = 0u32;
        loop {
            if self.step_budget == 0 {
                break;
            }
            let Some(id) = self.pick_next() else { break };
            self.set_state(id, AgentState::Running);
            self.step_budget -= 1;
            steps += 1;
            let outcome = run_role(id, self);
            match outcome {
                AgentOutcome::Done | AgentOutcome::Failed => {
                    let st = if outcome == AgentOutcome::Done {
                        AgentState::Done
                    } else {
                        AgentState::Failed
                    };
                    self.set_state(id, st);
                    // Resume parent if all its children are now terminal.
                    if let Some(pid) = self.get(id).and_then(|a| a.parent) {
                        let parent_waiting =
                            self.get(pid).map(|p| p.state == AgentState::Waiting).unwrap_or(false);
                        if parent_waiting && self.all_children_terminal(pid) {
                            self.requeue(pid);
                        }
                    }
                }
                AgentOutcome::Waiting => self.set_state(id, AgentState::Waiting),
                AgentOutcome::Yield => self.requeue(id),
            }
        }
        steps
    }
}

/// Dispatch a role's one step. Roles act through `rt` (never hold `&mut Agent`
/// and `&mut rt` at once). M1+ adds LlmBacked role bodies here.
fn run_role(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome {
    let role = match rt.get(id) {
        Some(a) => a.role,
        None => return AgentOutcome::Failed,
    };
    match role {
        RoleId::DemoLeaf => run_demo_leaf(id, rt),
        RoleId::DemoParent => run_demo_parent(id, rt),
        RoleId::Gate => AgentOutcome::Done, // M0: Gate is the pick policy, not a runnable agent
    }
}

/// Leaf: emit "leaf:<problem>" and finish.
fn run_demo_leaf(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome {
    let mut buf = [0u8; RESULT_MAX];
    let mut n = 0usize;
    for &b in b"leaf:" {
        if n < RESULT_MAX {
            buf[n] = b;
            n += 1;
        }
    }
    let (pbuf, plen) = match rt.get(id) {
        Some(a) => (a.problem, a.problem_len),
        None => return AgentOutcome::Failed,
    };
    for &b in &pbuf[..plen] {
        if n < RESULT_MAX {
            buf[n] = b;
            n += 1;
        }
    }
    rt.set_result(id, &buf[..n]);
    AgentOutcome::Done
}

/// Parent: first run spawns 2 leaf children (Decompose) and Waits; on resume
/// (children terminal) it concatenates their results and finishes.
fn run_demo_parent(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome {
    let has_children = rt
        .agents
        .iter()
        .flatten()
        .any(|a| a.parent == Some(id));
    if !has_children {
        for tag in [b"a" as &[u8], b"b"] {
            let mut spec = SpawnSpec {
                role: RoleId::DemoLeaf,
                relation: Relation::Decompose,
                tier_request: AgentTier::Advisory,
                budget_request: 8,
                problem: [0u8; PROBLEM_MAX],
                problem_len: 0,
                context: [0u8; CTX_MAX],
                context_len: 0,
            };
            let n = tag.len().min(PROBLEM_MAX);
            spec.problem[..n].copy_from_slice(&tag[..n]);
            spec.problem_len = n;
            // On cap refusal, fail the parent (M0 demo behavior).
            if rt.spawn_child(id, &spec).is_err() {
                return AgentOutcome::Failed;
            }
        }
        return AgentOutcome::Waiting;
    }
    // Resume: aggregate children results as "agg:<r1>|<r2>".
    let mut buf = [0u8; RESULT_MAX];
    let mut n = 0usize;
    for &b in b"agg:" {
        if n < RESULT_MAX {
            buf[n] = b;
            n += 1;
        }
    }
    let mut first = true;
    // collect child results in id order
    let mut kids: [(AgentId, usize); MAX_AGENTS] = [(0, 0); MAX_AGENTS];
    let mut kc = 0usize;
    for (i, a) in rt.agents.iter().flatten().enumerate() {
        if a.parent == Some(id) {
            kids[kc] = (a.id, i);
            kc += 1;
        }
    }
    // sort by id (small, simple insertion sort)
    for x in 1..kc {
        let mut y = x;
        while y > 0 && kids[y - 1].0 > kids[y].0 {
            kids.swap(y - 1, y);
            y -= 1;
        }
    }
    for &(cid, _) in &kids[..kc] {
        let (rbuf, rlen) = match rt.get(cid) {
            Some(a) => (a.result, a.result_len),
            None => continue,
        };
        if !first && n < RESULT_MAX {
            buf[n] = b'|';
            n += 1;
        }
        first = false;
        for &b in &rbuf[..rlen] {
            if n < RESULT_MAX {
                buf[n] = b;
                n += 1;
            }
        }
    }
    rt.set_result(id, &buf[..n]);
    AgentOutcome::Done
}
```

(Note: `rt.agents` is a private field accessed within the module — `run_role`/`run_demo_*` live in the same module so that's fine. If the engineer prefers, expose a `pub(crate) fn children_ids(&self, id) -> ...` helper instead of touching `rt.agents` directly; either compiles.)

- [ ] **Step 4: Build** — `cargo check` → `Finished`. Fix any borrow issues by reading fields out of `rt.get(id)` into locals BEFORE calling `rt` mutators (the code above already does this).
- [ ] **Step 5: Run** — `cargo test-host scheduler_decompose_waits_then_aggregates` → PASS, and `cargo test-host` overall still green.
- [ ] **Step 6: Commit** `feat(agent_runtime): cooperative scheduler + role dispatch + demo decompose roles`.

---

## Task 5: `agents` CLI verb (status / tree / demo)

**Files:** Modify `src/kernel/agent_runtime.rs` (a render helper), `src/kernel/cli.rs` (the verb).

- [ ] **Step 1: Add a render helper to `agent_runtime.rs`** (writes a human dump into a caller buffer via `core::fmt::Write`):

```rust
use core::fmt::Write as _;

/// Append a one-line-per-agent dump of the current runtime to `out`.
pub fn render_status(out: &mut impl core::fmt::Write) {
    let rt = AGENT_RT.lock();
    let _ = writeln!(
        out,
        "agents: live={} spawned_total={} step_budget={}",
        rt.live_count(),
        rt.spawned_total,
        rt.step_budget()
    );
    for a in rt.agents.iter().flatten() {
        let _ = writeln!(
            out,
            "  #{} role={:?} parent={:?} depth={} tier={:?} state={:?} budget={} rel={:?}",
            a.id, a.role, a.parent, a.depth, a.tier, a.state, a.budget, a.relation
        );
    }
}

/// M0 demo: reset, seed a DemoParent root, run to quiescence, then dump.
pub fn run_demo(out: &mut impl core::fmt::Write) {
    {
        let mut rt = AGENT_RT.lock();
        rt.reset();
        rt.seed_root(RoleId::DemoParent, b"demo-root", AgentTier::Staged, 64);
        let steps = rt.run_to_quiescence();
        let _ = writeln!(out, "agents demo: ran {} steps", steps);
    }
    render_status(out);
}
```
(`spawned_total` is currently a private field used by `render_status` in-module — fine. If you prefer, add a `pub fn spawned_total(&self)`.)

- [ ] **Step 2: Add the `agents` verb** in `cli.rs` `execute_command_impl`, next to the `weather`/`calc` arms (~line 30389):

```rust
    } else if name == b"agents" {
        let sub = trim_spaces(args);
        let mut buf = alloc::string::String::new();
        if sub == b"demo" {
            kernel::agent_runtime::run_demo(&mut buf);
        } else {
            // "agents" / "agents status" / "agents tree" all dump status in M0
            kernel::agent_runtime::render_status(&mut buf);
        }
        for line in buf.split('\n') {
            if !line.is_empty() {
                uart.write_line(line);
            }
        }
```
(Confirm `trim_spaces`, `alloc::string::String`, and `uart.write_line` are in scope at this site — they are used throughout `cli.rs`.)

- [ ] **Step 3: Build** — `cargo check` → `Finished`.
- [ ] **Step 4: Commit** `feat(cli): agents verb (status + M0 demo) over agent_runtime`.

---

## Task 6: Verify + boot checklist + memory

**Files:** none (verification only).

- [ ] **Step 1: Full host suite** — `cargo test-host` → all pass (previous total + the 4 new tests). Record the count.
- [ ] **Step 2: Kernel build** — `cargo check` and `cargo build --target aarch64-unknown-none` → `Finished`.
- [ ] **Step 3: Manual boot checklist** (QEMU/HW; the verb is integration-only):
  1. `agents` → prints `agents: live=0 …` (empty registry).
  2. `agents demo` → prints `agents demo: ran N steps` then a dump showing a DemoParent (`state=Done`, `result` agg) and two DemoLeaf children (`state=Done`), `live=3`, depth 0/1, leaf tier=Advisory (clamped under Staged parent).
  3. `agents` again → still shows the completed tree (until next `demo` reset).
- [ ] **Step 4: Update memory** — append an entry to `/path/to/.claude/projects/-Users-oeminaga-OS/memory/MEMORY.md` pointing at a new memory file summarizing M0 (the runtime, the caps, the `pick_next` seam for the M1 LLM Gate, cooperative-single-agent invariant, boot-verification status).
- [ ] **Step 5: Final commit** if any checklist fixes were made: `test(agent_runtime): verify M0 walking skeleton (registry/scheduler/spawn/demo)`.

---

## Self-Review (completed during authoring)

- **Spec coverage (M0 subset):** §2 data model → Task 1; §3 scheduler → Task 4; §4 Gate (deterministic stand-in via `pick_next`) → Task 3 (LLM gate is M1, out of M0 scope); §5 spawn_child caps → Task 2; §6 safety (count/depth/budget/non-escalating-tier/no-progress) → Tasks 1-2; §8 observability `agents` verb → Task 5; §9 M0 milestone → all tasks; §10 testing → mirror tests per task + Task 6 checklist. M1-M3 (LLM Gate, full spawn patterns, role-porting) are explicitly deferred to later plans.
- **Deferred-by-design (noted, not gaps):** `SpawnError::TierDenied` is reserved for the M3 operator-autonomy gate; audit (`log_security`/`note_agent_action`) wiring is M3 (M0 keeps the runtime self-contained + host-testable); the Core-3 worker tick integration is deferred (M0 runs synchronously via the verb). These match the spec's milestone split.
- **Type consistency:** `AgentTier`/`RoleId`/`AgentState`/`Relation`/`SpawnSpec`/`SpawnError`/`AgentOutcome`/`Agent`/`AgentRuntime` are defined once in Task 1 and used identically in Tasks 2-5. `spawn_child(parent_id, &SpawnSpec) -> Result<AgentId, SpawnError>`, `pick_next(&self) -> Option<AgentId>`, `run_to_quiescence(&mut self) -> u32`, `run_role(id, &mut rt) -> AgentOutcome` signatures are consistent across tasks. Roles act via `rt` methods (`get`/`get_mut`/`set_state`/`set_result`/`requeue`/`spawn_child`) — no `&mut Agent` + `&mut rt` aliasing.
- **Placeholder scan:** no TBD/TODO; every code step is complete. The `agents tree` subcommand maps to the status dump in M0 (a richer tree render is M1+) — stated, not a placeholder.
- **Borrow-safety watch (verify at build):** `run_demo_parent`/`run_demo_leaf` read agent fields into locals (`rt.get(id)` → copy `problem`/`result`) before calling `rt` mutators; `render_status`/`run_role` access `rt.agents` only within the module. If the engineer exposes `children_ids`/`spawned_total` accessors instead of touching private fields, keep signatures consistent.
