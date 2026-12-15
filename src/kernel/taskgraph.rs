//! Declarative task-DAG pipelines: JSON manifest → validated steps →
//! (Task 2) topo plan over `super::graph` → (Task 3) sequential executor.
//!
//! Pure module: only `alloc`/`core` plus the sibling `graph` module — no
//! drivers, no statics, no unsafe, no recursion (the manifest grammar is
//! fixed-depth, so the parser is a flat cursor, not a general JSON
//! parser).  Host tests mount this file verbatim next to `graph.rs`.
//! Spec: docs/superpowers/specs/2026-08-22-task-dag-runner-design.md

use alloc::string::String;
use alloc::vec::Vec;

use super::graph;

/// Manifest files larger than this are rejected before parsing.
pub const MAX_MANIFEST_BYTES: usize = 65536;

const MAX_STEPS: usize = 64;
/// Public alias of the manifest step cap for the plan-bench coverage gate
/// in `cli.rs` (its `cmds` array is sized by this).  Kept in lockstep with
/// `MAX_STEPS` — the parser rejects manifests longer than this, so a
/// bench-side array of this size can hold every step of any valid plan.
pub const MAX_PLAN_STEPS: usize = MAX_STEPS;
const MAX_NEEDS: usize = 16;
const MAX_NAME: usize = 32;
const MAX_ID: usize = 32;
const MAX_CMD: usize = 256;
const MAX_EXPECT: usize = 64;
const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DagError {
    /// Grammar or cap violation; the payload is a stable diagnostic.
    Parse(&'static str),
    /// `needs` names an id that no step declares.
    UnknownDependency {
        step: u32,
    },
    /// Two steps share an id; `step` is the second occurrence.
    DuplicateId {
        step: u32,
    },
    /// Dependency cycle; `step` is a witness node from `topo_sort`.
    Cycle {
        step: u32,
    },
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagStep {
    pub id: String,
    pub cmd: String,
    pub retries: u8,
    /// Resolved step indices this step depends on.
    pub needs: Vec<u32>,
    /// Optional success substring that must appear in captured output.
    pub expect: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagManifest {
    pub name: String,
    pub steps: Vec<DagStep>,
}

/// Flat byte cursor over the fixed-shape manifest grammar.
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8, msg: &'static str) -> Result<(), DagError> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(DagError::Parse(msg))
        }
    }

    /// Quoted printable-ASCII string; escapes limited to \" \\ \/.
    fn string(&mut self, max: usize) -> Result<String, DagError> {
        self.eat(b'"', "expected string")?;
        let mut out = String::new();
        loop {
            let Some(&c) = self.b.get(self.i) else {
                return Err(DagError::Parse("unterminated string"));
            };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.b.get(self.i) else {
                        return Err(DagError::Parse("unterminated string"));
                    };
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        _ => return Err(DagError::Parse("unsupported escape")),
                    }
                }
                0x20..=0x7e => out.push(c as char),
                _ => return Err(DagError::Parse("non-printable byte in string")),
            }
            if out.len() > max {
                return Err(DagError::Parse("string too long"));
            }
        }
        if out.is_empty() {
            return Err(DagError::Parse("empty string"));
        }
        Ok(out)
    }

    /// Bare unsigned integer, bounded to avoid overflow scans.
    fn small_uint(&mut self) -> Result<u32, DagError> {
        self.skip_ws();
        let start = self.i;
        let mut value: u32 = 0;
        while let Some(&c) = self.b.get(self.i) {
            if !c.is_ascii_digit() {
                break;
            }
            if self.i - start >= 9 {
                return Err(DagError::Parse("number too long"));
            }
            value = value * 10 + u32::from(c - b'0');
            self.i += 1;
        }
        if self.i == start {
            return Err(DagError::Parse("expected number"));
        }
        Ok(value)
    }
}

fn valid_id(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// First whitespace-delimited token of a command.
fn first_token(cmd: &str) -> &str {
    cmd.split_ascii_whitespace().next().unwrap_or("")
}

/// One raw step as parsed, before `needs` ids resolve to indices.
struct RawStep {
    id: String,
    cmd: String,
    retries: u8,
    needs: Vec<String>,
    expect: Option<String>,
}

fn parse_step(cur: &mut Cursor<'_>) -> Result<RawStep, DagError> {
    cur.eat(b'{', "expected step object")?;
    let mut id: Option<String> = None;
    let mut cmd: Option<String> = None;
    let mut retries: Option<u32> = None;
    let mut needs: Option<Vec<String>> = None;
    let mut expect: Option<String> = None;
    loop {
        let key = cur.string(32)?;
        cur.eat(b':', "expected ':'")?;
        match key.as_str() {
            "id" if id.is_none() => id = Some(cur.string(MAX_ID)?),
            "cmd" if cmd.is_none() => cmd = Some(cur.string(MAX_CMD)?),
            "expect" if expect.is_none() => expect = Some(cur.string(MAX_EXPECT)?),
            "retries" if retries.is_none() => {
                let v = cur.small_uint()?;
                if v > MAX_RETRIES {
                    return Err(DagError::Parse("retries out of range"));
                }
                retries = Some(v);
            }
            "needs" if needs.is_none() => {
                cur.eat(b'[', "expected needs array")?;
                let mut list = Vec::new();
                if cur.peek() != Some(b']') {
                    loop {
                        list.push(cur.string(MAX_ID)?);
                        if list.len() > MAX_NEEDS {
                            return Err(DagError::Parse("too many needs"));
                        }
                        match cur.peek() {
                            Some(b',') => {
                                cur.i += 1;
                            }
                            _ => break,
                        }
                    }
                }
                cur.eat(b']', "unterminated needs array")?;
                needs = Some(list);
            }
            "id" | "cmd" | "retries" | "needs" | "expect" => {
                return Err(DagError::Parse("duplicate step key"));
            }
            _ => return Err(DagError::Parse("unknown step key")),
        }
        match cur.peek() {
            Some(b',') => {
                cur.i += 1;
            }
            _ => break,
        }
    }
    cur.eat(b'}', "unterminated step object")?;
    let Some(id) = id else {
        return Err(DagError::Parse("step missing id"));
    };
    let Some(cmd) = cmd else {
        return Err(DagError::Parse("step missing cmd"));
    };
    if !valid_id(&id) {
        return Err(DagError::Parse("invalid id character"));
    }
    if first_token(&cmd) == "dag" {
        return Err(DagError::Parse("dag steps may not invoke dag"));
    }
    Ok(RawStep {
        id,
        cmd,
        retries: retries.unwrap_or(0) as u8,
        needs: needs.unwrap_or_default(),
        expect,
    })
}

pub fn parse_manifest(bytes: &[u8]) -> Result<DagManifest, DagError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(DagError::TooLarge);
    }
    let mut cur = Cursor { b: bytes, i: 0 };
    cur.eat(b'{', "expected manifest object")?;
    let mut name: Option<String> = None;
    let mut raw_steps: Option<Vec<RawStep>> = None;
    loop {
        let key = cur.string(32)?;
        cur.eat(b':', "expected ':'")?;
        match key.as_str() {
            "name" if name.is_none() => name = Some(cur.string(MAX_NAME)?),
            "steps" if raw_steps.is_none() => {
                cur.eat(b'[', "expected steps array")?;
                let mut list = Vec::new();
                if cur.peek() != Some(b']') {
                    loop {
                        list.push(parse_step(&mut cur)?);
                        if list.len() > MAX_STEPS {
                            return Err(DagError::Parse("too many steps"));
                        }
                        match cur.peek() {
                            Some(b',') => {
                                cur.i += 1;
                            }
                            _ => break,
                        }
                    }
                }
                cur.eat(b']', "unterminated steps array")?;
                raw_steps = Some(list);
            }
            "name" | "steps" => return Err(DagError::Parse("duplicate manifest key")),
            _ => return Err(DagError::Parse("unknown manifest key")),
        }
        match cur.peek() {
            Some(b',') => {
                cur.i += 1;
            }
            _ => break,
        }
    }
    cur.eat(b'}', "unterminated manifest object")?;
    if cur.peek().is_some() {
        return Err(DagError::Parse("trailing bytes"));
    }
    let Some(name) = name else {
        return Err(DagError::Parse("manifest missing name"));
    };
    let Some(raw_steps) = raw_steps else {
        return Err(DagError::Parse("manifest missing steps"));
    };
    if raw_steps.is_empty() {
        return Err(DagError::Parse("steps empty"));
    }

    // Duplicate-id detection (n<=64: linear scan is fine).
    for (i, s) in raw_steps.iter().enumerate() {
        if raw_steps[..i].iter().any(|p| p.id == s.id) {
            return Err(DagError::DuplicateId { step: i as u32 });
        }
    }
    // Resolve needs (forward references allowed).
    let mut steps = Vec::new();
    for (i, s) in raw_steps.iter().enumerate() {
        let mut needs = Vec::new();
        for want in &s.needs {
            match raw_steps.iter().position(|p| &p.id == want) {
                Some(dep) => needs.push(dep as u32),
                None => return Err(DagError::UnknownDependency { step: i as u32 }),
            }
        }
        steps.push(DagStep {
            id: s.id.clone(),
            cmd: s.cmd.clone(),
            retries: s.retries,
            needs,
            expect: s.expect.clone(),
        });
    }
    Ok(DagManifest { name, steps })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagPlan {
    /// Topological order of step indices (dependencies first).
    pub order: Vec<u32>,
}

/// Build the dependency graph (edge dep → step) and topo-sort it.
pub fn plan(m: &DagManifest) -> Result<DagPlan, DagError> {
    let mut builder = graph::GraphBuilder::new(m.steps.len() as u32);
    for (i, s) in m.steps.iter().enumerate() {
        for &dep in &s.needs {
            builder
                .add_edge(dep, i as u32, 0)
                .map_err(|_| DagError::TooLarge)?;
        }
    }
    let csr = builder
        .freeze(graph::GraphLimits {
            max_nodes: 64,
            max_edges: 1024,
        })
        .map_err(|_| DagError::TooLarge)?;
    match csr.topo_sort() {
        Ok(order) => Ok(DagPlan { order }),
        Err(graph::GraphError::Cycle(witness)) => Err(DagError::Cycle { step: witness }),
        Err(_) => Err(DagError::TooLarge),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Ok,
    Failed,
    Skipped,
}

/// One step-command execution.  The CLI's implementation authorizes via
/// the delegated-command tier check, runs `execute_command_impl` under a
/// UART intercept, and — when `expect` is Some — reports Ok only if the
/// captured output contains the substring.  Host tests use a fake.
pub trait StepExecutor {
    fn run(&mut self, step_index: u32, cmd: &str, expect: Option<&str>) -> Result<(), ()>;
}

pub struct DagRunReport {
    /// Parallel to `m.steps`.
    pub outcomes: Vec<StepOutcome>,
    /// Attempts actually used per step (0 = never invoked).
    pub attempts: Vec<u8>,
    pub failed_count: u32,
}

/// Sequential execution in topo order.  A step runs only when every
/// dependency ended Ok; otherwise it is Skipped without invoking the
/// executor.  Failure poisons descendants only — independent branches
/// keep running.  Inconsistent hand-built inputs (indices out of range)
/// are ignored/skipped, never panic.
pub fn execute(m: &DagManifest, p: &DagPlan, exec: &mut dyn StepExecutor) -> DagRunReport {
    let n = m.steps.len();
    let mut outcomes = Vec::new();
    outcomes.resize(n, StepOutcome::Skipped);
    let mut attempts = alloc::vec![0; n];
    let mut failed_count = 0u32;
    for &node in &p.order {
        let Some(step) = m.steps.get(node as usize) else {
            continue;
        };
        let ready = step
            .needs
            .iter()
            .all(|&d| outcomes.get(d as usize) == Some(&StepOutcome::Ok));
        if !ready {
            continue; // stays Skipped
        }
        let total_attempts = u32::from(step.retries) + 1;
        let mut ok = false;
        for attempt in 1..=total_attempts {
            attempts[node as usize] = attempt.min(u32::from(u8::MAX)) as u8;
            if exec.run(node, &step.cmd, step.expect.as_deref()).is_ok() {
                ok = true;
                break;
            }
        }
        if ok {
            outcomes[node as usize] = StepOutcome::Ok;
        } else {
            outcomes[node as usize] = StepOutcome::Failed;
            failed_count += 1;
        }
    }
    DagRunReport {
        outcomes,
        attempts,
        failed_count,
    }
}
