//! Multi-agent runtime (2026-06-04, M0 walking skeleton).
//!
//! First-class agents in a fixed registry; a deterministic scheduler runs ONE
//! agent at a time (cooperative, no preemption, no parallel cores) so only one
//! agent ever touches the LLM/interpreter — GC-safe by construction. Agents
//! recursively `spawn_child` under hard caps (count/depth/budget/tier/no-
//! progress). The LLM "Gate" arrives in M1 behind `pick_next`; M0 uses a
//! deterministic policy (lowest depth, then FIFO).

use core::fmt::Write as _;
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
        self.agents.iter().position(core::option::Option::is_none)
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

    /// Count ancestors (walking the parent chain from `parent_id`) whose
    /// `spawn_sig` equals `sig` — the no-progress guard.
    fn ancestor_sig_count(&self, parent_id: AgentId, sig: u32) -> usize {
        let mut count = 0usize;
        let mut cur = Some(parent_id);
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

    /// M0 deterministic Gate: among Ready agents pick lowest depth, then lowest
    /// `enqueue_seq` (FIFO). M1 replaces the body with a clamped LLM call behind
    /// this same signature, so the scheduler is unchanged.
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

    /// True if `id` has at least one child and ALL its children are terminal.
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
                    if let Some(pid) = self.get(id).and_then(|a| a.parent) {
                        let parent_waiting = self
                            .get(pid)
                            .is_some_and(|p| p.state == AgentState::Waiting);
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
/// and `&mut rt` at once). M1+ adds `LlmBacked` role bodies here.
fn run_role(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome {
    let role = match rt.get(id) {
        Some(a) => a.role,
        None => return AgentOutcome::Failed,
    };
    match role {
        RoleId::DemoLeaf => run_demo_leaf(id, rt),
        RoleId::DemoParent => run_demo_parent(id, rt),
        RoleId::Gate => AgentOutcome::Done,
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
/// (children terminal) it concatenates their results as "agg:<r1>|<r2>".
fn run_demo_parent(id: AgentId, rt: &mut AgentRuntime) -> AgentOutcome {
    let has_children = rt.agents.iter().flatten().any(|a| a.parent == Some(id));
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
            if rt.spawn_child(id, &spec).is_err() {
                return AgentOutcome::Failed;
            }
        }
        return AgentOutcome::Waiting;
    }
    // Resume: aggregate children results in id order.
    let mut buf = [0u8; RESULT_MAX];
    let mut n = 0usize;
    for &b in b"agg:" {
        if n < RESULT_MAX {
            buf[n] = b;
            n += 1;
        }
    }
    let mut kids: [AgentId; MAX_AGENTS] = [0; MAX_AGENTS];
    let mut kc = 0usize;
    for a in rt.agents.iter().flatten() {
        if a.parent == Some(id) && kc < MAX_AGENTS {
            kids[kc] = a.id;
            kc += 1;
        }
    }
    for x in 1..kc {
        let mut y = x;
        while y > 0 && kids[y - 1] > kids[y] {
            kids.swap(y - 1, y);
            y -= 1;
        }
    }
    let mut first = true;
    for &cid in &kids[..kc] {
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

/// FNV-1a over (role tag, bytes) for the no-progress signature.
pub fn fnv1a(seed: u32, bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5 ^ seed;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

/// The single global runtime instance.
pub static AGENT_RT: Mutex<AgentRuntime> = Mutex::new(AgentRuntime::new_empty());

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

/// M0 demo: reset, seed a `DemoParent` root, run to quiescence, then dump.
pub fn run_demo(out: &mut impl core::fmt::Write) {
    {
        let mut rt = AGENT_RT.lock();
        rt.reset();
        rt.seed_root(RoleId::DemoParent, b"demo-root", AgentTier::Staged, 64);
        let steps = rt.run_to_quiescence();
        let _ = writeln!(out, "agents demo: ran {steps} steps");
    }
    render_status(out);
}
