# Task/Pipeline DAG Runner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `src/kernel/taskgraph.rs` — JSON DAG manifests parsed, validated, planned via `kernel::graph`, executed through the existing delegated-command path — plus `dag check/run/status` CLI.

**Architecture:** Pure parser/planner/executor core (`taskgraph.rs`, host-testable, no driver deps; graph reached via `super::graph` so tests can mount both files under one parent mod). CLI layer owns the real `StepExecutor` (authorization + `execute_command_impl` under UART intercept) and the last-run report in `CliState`.

**Tech Stack:** Rust no_std + alloc; `kernel::graph` (merged, 72e8ccb); existing CLI delegation/intercept machinery.

**Spec:** `docs/superpowers/specs/2026-08-22-task-dag-runner-design.md`

## Global Constraints

- `taskgraph.rs` imports only `alloc::*`, `core::*`, and `super::graph`. No statics, no `unsafe`, no recursion, no panics on any public-API input.
- Caps (exact): name 1..=32 printable-ASCII bytes; 1..=64 steps; id 1..=32 bytes of `[A-Za-z0-9_-]`, unique; cmd 1..=256 bytes; retries 0..=3 (default 0); needs 0..=16; expect optional 1..=64 bytes; manifest file cap 64 KiB. Unknown JSON keys REJECTED. Strings are printable ASCII only; escapes limited to `\"`, `\\`, `\/`.
- A step's `cmd` may not invoke `dag` (first token check at validation) — no recursive runs.
- Graph limits at freeze: `GraphLimits { max_nodes: 64, max_edges: 1024 }`.
- Host tests: real source `#[path]`-mounted; filter `cargo test-host --quiet dag_`. Kernel gate: `cargo check --target aarch64-unknown-none` clean after every task.
- Commits end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: Manifest parser + validation

**Files:**
- Create: `src/kernel/taskgraph.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod taskgraph;` alphabetically, after `pub mod syscall;` region — keep alphabetical)
- Test: `tests/kernel_unit_tests.rs` (append mount + `mod dag_tests`)

**Interfaces:**
- Produces: `DagError{Parse(&'static str), UnknownDependency{step:u32}, DuplicateId{step:u32}, Cycle{step:u32}, TooLarge}` (derives Debug, Clone, Copy, PartialEq, Eq); `DagStep{id:String, cmd:String, retries:u8, needs:Vec<u32>, expect:Option<String>}`; `DagManifest{name:String, steps:Vec<DagStep>}`; `pub fn parse_manifest(bytes: &[u8]) -> Result<DagManifest, DagError>`; `pub const MAX_MANIFEST_BYTES: usize = 65536`.

- [ ] **Step 1: Write the failing tests** — append at the END of `tests/kernel_unit_tests.rs`:

```rust
// ── kernel::taskgraph host tests (real source; graph mounted as sibling so
//    taskgraph's `use super::graph` resolves exactly as in the kernel) ──────
#[allow(dead_code)]
#[path = "."]
mod kernel_dag_host {
    #[path = "../src/kernel/graph.rs"]
    pub mod graph;
    #[path = "../src/kernel/taskgraph.rs"]
    pub mod taskgraph;
}

mod dag_tests {
    use super::kernel_dag_host::taskgraph::*;

    pub const GOLDEN: &str = r#"{
      "name": "morning-intake",
      "steps": [
        { "id": "capture", "cmd": "camera capture /data/img.raw" },
        { "id": "seg", "cmd": "medimg segment /data/img.raw /data/seg.raw",
          "needs": ["capture"], "retries": 1, "expect": "medimg: ok" },
        { "id": "report", "cmd": "llm infer 64 summarize the segmentation",
          "needs": ["seg"] },
        { "id": "export", "cmd": "fhir export /data/seg.raw", "needs": ["seg"] }
      ]
    }"#;

    #[test]
    fn dag_parses_golden_manifest() {
        let m = parse_manifest(GOLDEN.as_bytes()).unwrap();
        assert_eq!(m.name, "morning-intake");
        assert_eq!(m.steps.len(), 4);
        assert_eq!(m.steps[0].id, "capture");
        assert_eq!(m.steps[0].retries, 0);
        assert!(m.steps[0].needs.is_empty());
        assert_eq!(m.steps[0].expect, None);
        assert_eq!(m.steps[1].retries, 1);
        assert_eq!(m.steps[1].needs, &[0]);
        assert_eq!(m.steps[1].expect.as_deref(), Some("medimg: ok"));
        assert_eq!(m.steps[3].needs, &[1]);
    }

    #[test]
    fn dag_forward_references_resolve() {
        let m = parse_manifest(
            br#"{"name":"f","steps":[
                {"id":"b","cmd":"x","needs":["a"]},
                {"id":"a","cmd":"y"}]}"#,
        )
        .unwrap();
        assert_eq!(m.steps[0].needs, &[1]);
    }

    #[test]
    fn dag_rejects_unknown_keys_and_caps() {
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a","cmd":"x","retrys":1}]}"#),
            Err(DagError::Parse("unknown step key"))
        );
        assert_eq!(
            parse_manifest(br#"{"name":"n","bogus":1,"steps":[{"id":"a","cmd":"x"}]}"#),
            Err(DagError::Parse("unknown manifest key"))
        );
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a","cmd":"x","retries":4}]}"#),
            Err(DagError::Parse("retries out of range"))
        );
        // id charset
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a b","cmd":"x"}]}"#),
            Err(DagError::Parse("invalid id character"))
        );
        // steps required and non-empty
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[]}"#),
            Err(DagError::Parse("steps empty"))
        );
        // oversize input
        let big = alloc::vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert_eq!(parse_manifest(&big), Err(DagError::TooLarge));
    }

    #[test]
    fn dag_rejects_duplicate_and_unknown_ids() {
        assert_eq!(
            parse_manifest(
                br#"{"name":"n","steps":[{"id":"a","cmd":"x"},{"id":"a","cmd":"y"}]}"#
            ),
            Err(DagError::DuplicateId { step: 1 })
        );
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a","cmd":"x","needs":["zz"]}]}"#),
            Err(DagError::UnknownDependency { step: 0 })
        );
    }

    #[test]
    fn dag_rejects_dag_reentrancy_and_trailing_garbage() {
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a","cmd":"dag run /etc/dag/x.json"}]}"#),
            Err(DagError::Parse("dag steps may not invoke dag"))
        );
        assert_eq!(
            parse_manifest(br#"{"name":"n","steps":[{"id":"a","cmd":"x"}]} trailing"#),
            Err(DagError::Parse("trailing bytes"))
        );
    }

    #[test]
    fn dag_parser_no_panic_sweep() {
        let cases: &[&[u8]] = &[
            b"",
            b"{",
            b"}",
            br#"{"name""#,
            br#"{"name":"n","steps":[{"id":"a","cmd":"x","needs":["#,
            br#"{"name":"n","steps":[{"id":"a","cmd":"x","retries":99999999999}]}"#,
            br#"{"name":"\u0041","steps":[{"id":"a","cmd":"x"}]}"#, // \u escapes unsupported
            &[0xffu8; 64],
        ];
        for c in cases {
            let _ = parse_manifest(c); // must return Err, never panic
            assert!(parse_manifest(c).is_err());
        }
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet dag_` → compile FAIL (taskgraph.rs missing).

- [ ] **Step 3: Implement** — create `src/kernel/taskgraph.rs`:

```rust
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

/// Manifest files larger than this are rejected before parsing.
pub const MAX_MANIFEST_BYTES: usize = 65536;

const MAX_STEPS: usize = 64;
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
    UnknownDependency { step: u32 },
    /// Two steps share an id; `step` is the second occurrence.
    DuplicateId { step: u32 },
    /// Dependency cycle; `step` is a witness node from topo_sort.
    Cycle { step: u32 },
    TooLarge,
}

pub struct DagStep {
    pub id: String,
    pub cmd: String,
    pub retries: u8,
    /// Resolved step indices this step depends on.
    pub needs: Vec<u32>,
    /// Optional success substring that must appear in captured output.
    pub expect: Option<String>,
}

pub struct DagManifest {
    pub name: String,
    pub steps: Vec<DagStep>,
}

/// Flat byte cursor over the fixed-shape manifest grammar.
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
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
            value = value * 10 + (c - b'0') as u32;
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
```

Register in `src/kernel/mod.rs` (alphabetical): `pub mod taskgraph;`

- [ ] **Step 4: Verify** — `cargo test-host --quiet dag_` → 6 passed. `cargo check --target aarch64-unknown-none` clean.

- [ ] **Step 5: Commit** — `git add src/kernel/taskgraph.rs src/kernel/mod.rs tests/kernel_unit_tests.rs && git commit -m "feat(dag): strict manifest parser + validation"`

---

### Task 2: Planner over kernel::graph

**Files:**
- Modify: `src/kernel/taskgraph.rs` (append)
- Test: `tests/kernel_unit_tests.rs` (`mod dag_tests`)

**Interfaces:**
- Consumes: Task 1's `DagManifest`, `DagError`; `super::graph::{GraphBuilder, GraphLimits, GraphError}`.
- Produces: `DagPlan{order: Vec<u32>}`; `pub fn plan(m: &DagManifest) -> Result<DagPlan, DagError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod dag_tests`:

```rust
#[test]
fn dag_plan_orders_golden() {
    let m = parse_manifest(GOLDEN.as_bytes()).unwrap();
    let p = plan(&m).unwrap();
    assert_eq!(p.order.len(), 4);
    let pos = |i: u32| p.order.iter().position(|&x| x == i).unwrap();
    // capture(0) before seg(1); seg before report(2) and export(3).
    assert!(pos(0) < pos(1));
    assert!(pos(1) < pos(2));
    assert!(pos(1) < pos(3));
}

#[test]
fn dag_plan_names_cycle_step() {
    let m = parse_manifest(
        br#"{"name":"c","steps":[
            {"id":"a","cmd":"x","needs":["b"]},
            {"id":"b","cmd":"y","needs":["a"]},
            {"id":"solo","cmd":"z"}]}"#,
    )
    .unwrap();
    match plan(&m).unwrap_err() {
        DagError::Cycle { step } => assert!(step == 0 || step == 1),
        other => panic!("expected Cycle, got {:?}", other),
    }
}

#[test]
fn dag_plan_self_dependency_is_cycle() {
    let m = parse_manifest(
        br#"{"name":"s","steps":[{"id":"a","cmd":"x","needs":["a"]}]}"#,
    )
    .unwrap();
    assert_eq!(plan(&m).unwrap_err(), DagError::Cycle { step: 0 });
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet dag_` → FAIL (`plan` not found).

- [ ] **Step 3: Implement** — append to `taskgraph.rs`:

```rust
use super::graph;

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
```

(Put the `use super::graph;` with the other `use` lines at the top of the file.)

- [ ] **Step 4: Verify** — `cargo test-host --quiet dag_` → 9 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(dag): planner — topo order + cycle witness via kernel::graph"`

---

### Task 3: Executor semantics

**Files:**
- Modify: `src/kernel/taskgraph.rs` (append)
- Test: `tests/kernel_unit_tests.rs` (`mod dag_tests`)

**Interfaces:**
- Consumes: Tasks 1–2.
- Produces: `StepOutcome{Ok, Failed, Skipped}` (derives Debug, Clone, Copy, PartialEq, Eq); `StepExecutor` trait with `fn run(&mut self, step_index: u32, cmd: &str, expect: Option<&str>) -> Result<(), ()>`; `DagRunReport{outcomes: Vec<StepOutcome>, attempts: Vec<u8>, failed_count: u32}`; `pub fn execute(m: &DagManifest, p: &DagPlan, exec: &mut dyn StepExecutor) -> DagRunReport`.

- [ ] **Step 1: Write the failing tests** — append inside `mod dag_tests`:

```rust
/// Scripted executor: per-index list of how many failures to serve
/// before succeeding; u8::MAX = always fail. Records calls.
struct Fake {
    fail_first: alloc::vec::Vec<u8>,
    served: alloc::vec::Vec<u8>,
    calls: alloc::vec::Vec<(u32, alloc::string::String)>,
}

impl Fake {
    fn new(fail_first: &[u8]) -> Self {
        Fake {
            fail_first: fail_first.to_vec(),
            served: alloc::vec![0; fail_first.len()],
            calls: alloc::vec::Vec::new(),
        }
    }
}

impl StepExecutor for Fake {
    fn run(&mut self, i: u32, cmd: &str, _expect: Option<&str>) -> Result<(), ()> {
        self.calls.push((i, cmd.into()));
        let idx = i as usize;
        if self.fail_first[idx] == u8::MAX {
            return Err(());
        }
        if self.served[idx] < self.fail_first[idx] {
            self.served[idx] += 1;
            return Err(());
        }
        Ok(())
    }
}

#[test]
fn dag_execute_all_ok() {
    let m = parse_manifest(GOLDEN.as_bytes()).unwrap();
    let p = plan(&m).unwrap();
    let mut f = Fake::new(&[0, 0, 0, 0]);
    let r = execute(&m, &p, &mut f);
    assert!(r.outcomes.iter().all(|&o| o == StepOutcome::Ok));
    assert_eq!(r.failed_count, 0);
    assert_eq!(r.attempts, &[1, 1, 1, 1]);
    assert_eq!(f.calls.len(), 4);
}

#[test]
fn dag_execute_retry_then_success() {
    // seg (index 1) has retries:1 in GOLDEN — one failure, then success.
    let m = parse_manifest(GOLDEN.as_bytes()).unwrap();
    let p = plan(&m).unwrap();
    let mut f = Fake::new(&[0, 1, 0, 0]);
    let r = execute(&m, &p, &mut f);
    assert_eq!(r.outcomes[1], StepOutcome::Ok);
    assert_eq!(r.attempts[1], 2);
    assert_eq!(r.failed_count, 0);
}

#[test]
fn dag_execute_failure_skips_descendants_not_siblings() {
    // a→b, a→c, d independent; a always fails (0 retries).
    let m = parse_manifest(
        br#"{"name":"n","steps":[
            {"id":"a","cmd":"w"},
            {"id":"b","cmd":"x","needs":["a"]},
            {"id":"c","cmd":"y","needs":["a"]},
            {"id":"d","cmd":"z"}]}"#,
    )
    .unwrap();
    let p = plan(&m).unwrap();
    let mut f = Fake::new(&[u8::MAX, 0, 0, 0]);
    let r = execute(&m, &p, &mut f);
    assert_eq!(r.outcomes[0], StepOutcome::Failed);
    assert_eq!(r.outcomes[1], StepOutcome::Skipped);
    assert_eq!(r.outcomes[2], StepOutcome::Skipped);
    assert_eq!(r.outcomes[3], StepOutcome::Ok);
    assert_eq!(r.failed_count, 1);
    assert_eq!(r.attempts[0], 1); // retries 0 → one attempt
    assert_eq!(r.attempts[1], 0); // skipped: executor never called
    assert!(f.calls.iter().all(|(i, _)| *i == 0 || *i == 3));
}

#[test]
fn dag_execute_exhausted_retries_fail() {
    let m = parse_manifest(
        br#"{"name":"n","steps":[{"id":"a","cmd":"x","retries":3}]}"#,
    )
    .unwrap();
    let p = plan(&m).unwrap();
    let mut f = Fake::new(&[u8::MAX]);
    let r = execute(&m, &p, &mut f);
    assert_eq!(r.outcomes[0], StepOutcome::Failed);
    assert_eq!(r.attempts[0], 4); // 1 + 3 retries
    assert_eq!(r.failed_count, 1);
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet dag_` → FAIL (`execute` not found).

- [ ] **Step 3: Implement** — append to `taskgraph.rs`:

```rust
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
/// keep running.
pub fn execute(m: &DagManifest, p: &DagPlan, exec: &mut dyn StepExecutor) -> DagRunReport {
    let n = m.steps.len();
    let mut outcomes = Vec::new();
    outcomes.resize(n, StepOutcome::Skipped);
    let mut attempts = Vec::new();
    attempts.resize(n, 0u8);
    let mut failed_count = 0u32;
    for &node in &p.order {
        let step = &m.steps[node as usize];
        let ready = step
            .needs
            .iter()
            .all(|&dep| outcomes[dep as usize] == StepOutcome::Ok);
        if !ready {
            continue; // stays Skipped
        }
        let total_attempts = step.retries as u32 + 1;
        let mut ok = false;
        for attempt in 1..=total_attempts {
            attempts[node as usize] = attempt as u8;
            if exec
                .run(node, &step.cmd, step.expect.as_deref())
                .is_ok()
            {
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
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet dag_` → 13 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(dag): sequential executor — retries, descendant skip, run report"`

---

### Task 4: CLI wiring (`dag check/run/status`)

**Files:**
- Modify: `src/kernel/cli.rs`

**Interfaces:**
- Consumes: `kernel::taskgraph::{parse_manifest, plan, execute, DagError, DagManifest, DagPlan, DagRunReport, StepExecutor, StepOutcome, MAX_MANIFEST_BYTES}`.
- Produces: top-level `dag` CLI command; `CliState.last_dag_run: Option<DagLastRun>`.

This task is integration work in a very large file — follow the file's existing idioms exactly; the sub-steps below name the exact anchor points.

- [ ] **Step 1: Delegation tier.** In the function containing `console_delegation_required_tier` command matching (near the `if name == b"llm"` block at ~13760), add:

```rust
    if name == b"dag" {
        let (subcmd, _) = split_once_space(args);
        if subcmd == b"check" || subcmd == b"status" {
            return ConsoleDelegationTier::Advisory;
        }
        return ConsoleDelegationTier::Full; // `dag run` executes arbitrary commands
    }
```

- [ ] **Step 2: State.** Add to `CliState` (near the chat-turn fields) and its `new()`:

```rust
    /// Last `dag run` report for `dag status` (name, per-step id/outcome/
    /// attempts, end ticks). Boxed indirection unnecessary: small.
    last_dag_run: Option<DagLastRun>,
```

```rust
struct DagLastRun {
    name: alloc::string::String,
    step_ids: alloc::vec::Vec<alloc::string::String>,
    outcomes: alloc::vec::Vec<kernel::taskgraph::StepOutcome>,
    attempts: alloc::vec::Vec<u8>,
    finished_ticks: u64,
}
```

(init `last_dag_run: None` in the constructor.)

- [ ] **Step 3: Command handler.** Add a `dag` branch in the top-level command dispatch (same layer as other `if name == b"..."` handlers; find where e.g. `b"rag"` is dispatched). Implementation:

```rust
fn execute_dag_command(
    subcmd: &[u8],
    rest: &[u8],
    uart: &mut drivers::uart::Uart,
    state: &mut CliState,
    now: u64,
) {
    use kernel::taskgraph as tg;

    if subcmd == b"status" {
        let Some(run) = state.last_dag_run.as_ref() else {
            uart.write_line("dag: no run recorded");
            return;
        };
        write_bytes(uart, b"dag: last run name=");
        write_bytes(uart, run.name.as_bytes());
        uart.write_byte(b'\r');
        uart.write_byte(b'\n');
        for (i, id) in run.step_ids.iter().enumerate() {
            write_bytes(uart, b"dag:   ");
            write_bytes(uart, id.as_bytes());
            write_bytes(uart, b" -> ");
            write_bytes(
                uart,
                match run.outcomes[i] {
                    tg::StepOutcome::Ok => b"ok".as_slice(),
                    tg::StepOutcome::Failed => b"failed".as_slice(),
                    tg::StepOutcome::Skipped => b"skipped".as_slice(),
                },
            );
            write_bytes(uart, b" attempts=");
            write_u64(uart, run.attempts[i] as u64);
            uart.write_byte(b'\r');
            uart.write_byte(b'\n');
        }
        return;
    }

    if subcmd != b"check" && subcmd != b"run" {
        uart.write_line("dag: usage dag [check <path>|run <path>|status]");
        return;
    }
    let path_raw = trim_spaces(rest);
    if path_raw.is_empty() {
        uart.write_line("dag: usage dag [check <path>|run <path>|status]");
        return;
    }
    // Resolve + read the manifest (existing helpers/idiom: resolve_cli_path
    // + kernel::fs::read_file_path with a MAX_MANIFEST_BYTES buffer).
    let mut path_buf = [0u8; CLI_PATH_MAX];
    let Some(path) = resolve_cli_path(state, path_raw, &mut path_buf) else {
        uart.write_line("dag: bad path");
        return;
    };
    let mut buf = alloc::vec![0u8; tg::MAX_MANIFEST_BYTES];
    let len = match kernel::fs::read_file_path(path, &mut buf) {
        Ok(len) => len,
        Err(_) => {
            uart.write_line("dag: manifest read failed");
            return;
        }
    };
    let manifest = match tg::parse_manifest(&buf[..len]) {
        Ok(m) => m,
        Err(e) => {
            write_dag_error(uart, &e, None);
            return;
        }
    };
    let dag_plan = match tg::plan(&manifest) {
        Ok(p) => p,
        Err(e) => {
            write_dag_error(uart, &e, Some(&manifest));
            return;
        }
    };

    if subcmd == b"check" {
        write_bytes(uart, b"dag: ok name=");
        write_bytes(uart, manifest.name.as_bytes());
        write_bytes(uart, b" steps=");
        write_u64(uart, manifest.steps.len() as u64);
        write_bytes(uart, b" order=");
        for (k, &i) in dag_plan.order.iter().enumerate() {
            if k > 0 {
                write_bytes(uart, b",");
            }
            write_bytes(uart, manifest.steps[i as usize].id.as_bytes());
        }
        uart.write_byte(b'\r');
        uart.write_byte(b'\n');
        note_agent_action(now, "dag-check", true, "cli");
        return;
    }

    // dag run
    note_agent_action(now, "dag-run", true, "start");
    let total = manifest.steps.len();
    // SAFETY-idiom: same raw-pointer pattern as infer_streaming_notice's
    // closure pair — the executor's calls are strictly sequential.
    let uart_ptr: *mut drivers::uart::Uart = uart;
    let state_ptr: *mut CliState = state;
    struct ConsoleExec {
        uart: *mut drivers::uart::Uart,
        state: *mut CliState,
        now: u64,
        total: usize,
        step_no: usize,
    }
    impl tg::StepExecutor for ConsoleExec {
        fn run(&mut self, _i: u32, cmd: &str, expect: Option<&str>) -> Result<(), ()> {
            // SAFETY: executor calls are sequential; no aliasing.
            let uart = unsafe { &mut *self.uart };
            let state = unsafe { &mut *self.state };
            if !console_authorize_delegated_command(cmd.as_bytes(), uart, self.now) {
                return Err(());
            }
            drivers::uart::intercept_begin();
            execute_command_impl(cmd.as_bytes(), uart, state);
            let captured = drivers::uart::intercept_end();
            // Echo the step's output (same pattern as the ReAct tool path).
            let captured_owned: alloc::vec::Vec<u8> = captured.to_vec();
            if !captured_owned.is_empty() {
                write_bytes(uart, &captured_owned);
                if !captured_owned.ends_with(b"\n") {
                    uart.write_byte(b'\r');
                    uart.write_byte(b'\n');
                }
            }
            match expect {
                None => Ok(()),
                Some(want) => {
                    if kernel::llm_codec::find_subsequence(&captured_owned, want.as_bytes())
                        .is_some()
                    {
                        Ok(())
                    } else {
                        Err(())
                    }
                }
            }
        }
    }
    let mut exec = ConsoleExec { uart: uart_ptr, state: state_ptr, now, total, step_no: 0 };
    // Per-step progress lines are printed here in the run loop wrapper:
    // simplest is printing before/after inside ConsoleExec::run via step_no.
    let report = tg::execute(&manifest, &dag_plan, &mut exec);
    let ok = report.outcomes.iter().filter(|&&o| o == tg::StepOutcome::Ok).count();
    let skipped = report
        .outcomes
        .iter()
        .filter(|&&o| o == tg::StepOutcome::Skipped)
        .count();
    write_bytes(uart, b"dag: done ok=");
    write_u64(uart, ok as u64);
    write_bytes(uart, b" failed=");
    write_u64(uart, report.failed_count as u64);
    write_bytes(uart, b" skipped=");
    write_u64(uart, skipped as u64);
    uart.write_byte(b'\r');
    uart.write_byte(b'\n');
    note_agent_action(
        now,
        "dag-run",
        report.failed_count == 0,
        if report.failed_count == 0 { "ok" } else { "failed" },
    );
    let timer = drivers::timer::Timer::new();
    state.last_dag_run = Some(DagLastRun {
        name: manifest.name.clone(),
        step_ids: manifest.steps.iter().map(|s| s.id.clone()).collect(),
        outcomes: report.outcomes.clone(),
        attempts: report.attempts.clone(),
        finished_ticks: timer.ticks(),
    });
}
```

Adjustment latitude (implementer): exact helper names (`resolve_cli_path` arg types, `kernel::fs::read_file_path`, `find_subsequence` location — grep `llm_codec` for it, else use a local substring scan; `intercept_begin/intercept_end` exact names — grep `intercept_end` at cli.rs:2288 for the real API) MUST be verified against the file and matched. Per-step progress lines (`dag: [i/N] <id> ...`) print around each executor invocation. `write_dag_error` is a small helper mapping `DagError` to one line, naming the step id when the variant carries an index and a manifest is available (e.g. `dag: cycle at step "b"`, `dag: unknown dependency at step "a"`, `dag: parse error: <msg>`).

- [ ] **Step 4: Register the command name** so dispatch, fuzzy-correction, and help know it: add `b"dag"` wherever top-level command keyword arrays require it (grep how `b"rag"` is registered: dispatch site, suggestion lists, help text `dag [check <path>|run <path>|status]`).

- [ ] **Step 5: Verify** — `cargo check --target aarch64-unknown-none` clean; full `cargo test-host --quiet` still green (no new host tests in this task — the CLI layer is board-tested; the pure semantics are already covered).

- [ ] **Step 6: Manual QEMU smoke (best-effort)** — if the repo has a `make run`-style QEMU console target that boots to CLI, run `dag check` against a manifest written via the CLI's file-write commands; if the QEMU path is blocked (known HIPAA seed-gate ordering quirk), compile-clean + host tests are the merge gate and the board smoke goes to the user follow-up list.

- [ ] **Step 7: Commit** — `git add -u && git commit -m "feat(dag): dag check/run/status CLI over delegated execution"`
