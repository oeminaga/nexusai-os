# Task/Pipeline DAG Runner — Design Spec

Date: 2026-08-22
Status: approved (approach A)
Sub-project: 2 of 4 in the graph-engineering program
(1 graph core [merged 72e8ccb] → 2 task DAG runner → 3 knowledge graph
for RAG → 4 compute-graph engine)

## Purpose

Declarative pipelines of OS steps (camera capture → medimg preprocess →
LLM summarize → FHIR export, and the like) defined as JSON manifests,
validated and ordered by `kernel::graph`, and executed through the
EXISTING delegated-command path so autonomy tiers, RBAC, and audit rules
keep applying. A DAG can never do more than its operator could type at
the console.

## Non-goals (v1)

- Parallel step execution (single console; sequential topo order).
- Cron/scheduled triggers (on-demand `dag run`; the agent may invoke it).
- A Python authoring API (scripts can write manifest files instead).
- Step-level sandboxing beyond the existing delegation tiers.
- Cross-run persistence of step outputs (steps communicate via the
  filesystem paths named in their own commands).

## Placement

- New file `src/kernel/taskgraph.rs` — manifest parsing + planning
  (pure, host-testable) plus the execution driver (behind a trait).
- CLI wiring in `src/kernel/cli.rs`: `dag run <path>`, `dag check
  <path>`, `dag status`.
- Manifests live anywhere on the FS; conventional home `/etc/dag/`.

## Manifest format

JSON, one object:

```json
{
  "name": "morning-intake",
  "steps": [
    { "id": "capture", "cmd": "camera capture /data/img.raw" },
    { "id": "seg",     "cmd": "medimg segment /data/img.raw /data/seg.raw",
      "needs": ["capture"], "retries": 1 },
    { "id": "report",  "cmd": "llm infer 64 summarize the segmentation",
      "needs": ["seg"] },
    { "id": "export",  "cmd": "fhir export /data/seg.raw",
      "needs": ["seg"] }
  ]
}
```

Rules and caps (validation errors name the offending step id):

- `name`: 1..=32 bytes, ASCII printable.
- `steps`: 1..=64 entries. `id`: 1..=32 bytes, ASCII alphanumeric plus
  `-`/`_`, unique. `cmd`: 1..=256 bytes. `retries`: 0..=3, default 0
  (total attempts = retries + 1). `needs`: 0..=16 ids, each naming an
  EARLIER-declared or later-declared step (forward references allowed;
  resolution happens after all ids are read). `expect`: optional
  1..=64-byte substring that must appear in the step's captured output
  for the step to count as Ok — the explicit success signal, since
  `execute_command_impl` returns no status (discovered at design time:
  CLI commands report outcomes only as text). No `expect` ⇒ the step is
  Ok once it executes without an authorization denial.
- Unknown keys are rejected (medical-grade posture: a typo like
  `"retrys"` must fail loudly, not be ignored).
- Duplicate ids, unknown `needs` ids, self-dependencies → error.
- Cycles: detected via `kernel::graph::topo_sort`; the error message
  names the witness step id (`dag: cycle at step "<id>"`).

## Data model (`taskgraph.rs`)

```rust
pub struct DagManifest {
    pub name: alloc::string::String,
    pub steps: Vec<DagStep>,          // index == graph node id
}
pub struct DagStep {
    pub id: String,
    pub cmd: String,
    pub retries: u8,
    pub needs: Vec<u32>,              // resolved node indices
    pub expect: Option<String>,       // success substring (see rules)
}

pub enum DagError {
    Parse(&'static str),              // grammar/caps violation
    UnknownDependency { step: u32 },  // index of offending step
    DuplicateId { step: u32 },
    Cycle { step: u32 },              // witness from graph::topo_sort
    TooLarge,
}

pub fn parse_manifest(bytes: &[u8]) -> Result<DagManifest, DagError>;

pub struct DagPlan {
    pub order: Vec<u32>,              // topo order from kernel::graph
}
pub fn plan(m: &DagManifest) -> Result<DagPlan, DagError>;
```

`plan()` builds a `graph::GraphBuilder` with one edge per `needs` entry
(dep → step), freezes with tight limits (64 nodes / 1024 edges), and
topo-sorts. Weights are unused (0).

## Execution

```rust
pub enum StepOutcome { Ok, Failed, Skipped }

pub trait StepExecutor {
    /// Run one step command; Ok(()) on success. The CLI's implementation
    /// routes through the SAME authorization the agent's delegated
    /// commands use, then `execute_command_impl` under a UART intercept;
    /// when `expect` is Some it reports Ok only if the captured output
    /// contains the substring.
    fn run(&mut self, step_index: u32, cmd: &str, expect: Option<&str>) -> Result<(), ()>;
}

pub struct DagRunReport {
    pub outcomes: Vec<StepOutcome>,   // parallel to steps
    pub attempts: Vec<u8>,
    pub failed_count: u32,
}

pub fn execute(
    m: &DagManifest,
    p: &DagPlan,
    exec: &mut dyn StepExecutor,
) -> DagRunReport;
```

Semantics:

- Steps run sequentially in `p.order`.
- A step runs only when EVERY dependency's outcome is `Ok`; otherwise it
  is marked `Skipped` without invoking the executor. Failure poisons
  descendants only — independent branches keep running.
- A failing step is retried up to `retries` extra attempts immediately
  (no backoff in v1); `attempts` records the count actually used.
- The executor's failure signal: authorization denial, or a missing
  `expect` substring in the captured output. Denial by autonomy tier
  counts as `Failed`, not `Skipped`.

`execute` is pure over the trait — host tests drive it with a scripted
fake executor. No statics in `taskgraph.rs` except none; the last-run
report for `dag status` is owned by the CLI layer (one `Option<...>` in
`CliState`, matching how other CLI state lives there).

## CLI surface

- `dag check <path>` — read + `parse_manifest` + `plan`; print step
  count, topo order, or the precise validation error. Never executes.
- `dag run <path>` — check, then execute with the real executor; per
  step prints `dag: [i/N] <id> ... ok|failed (attempt k)|skipped`, and a
  final `dag: done ok=X failed=Y skipped=Z`. Journals one
  `note_agent_action("dag-run", ...)` with counts only (no PHI, no
  command text — command text may embed patient paths).
- `dag status` — replay the stored last-run report (name, per-step
  outcomes, tick timestamps).
- Delegation tier for `dag run` = Full (it executes arbitrary commands);
  `dag check`/`dag status` = Advisory. Each STEP is additionally gated
  through the delegated-command authorization at run time.

## Security / compliance

- No new execution capability: steps pass through
  `console_authorize_delegated_command` + `execute_command_impl`.
- Audit: run start/end via `note_agent_action` with counts; step command
  text never enters the audit log (may contain PHI-adjacent paths).
- Manifest size cap 64 KiB read buffer; reject larger.

## Testing (host, `#[path]`-included real source)

- Parser: golden manifest (the 4-step example above); every validation
  error (dup id, unknown need, self-dep, cycle-with-witness-id, caps,
  unknown key, oversize); forward references resolve.
- Planner: topo order respects `needs` on diamond and chain shapes.
- Executor semantics with a scripted fake: retry-until-success uses
  correct attempt counts; failure skips descendants but not siblings;
  denial = Failed; report counts correct.
- No-panic sweep over malformed JSON fragments (truncated, deep
  nesting rejected by depth cap, huge numbers).

Kernel gate: `cargo check --target aarch64-unknown-none` clean; full
host suite stays green.

## Build sequence (plan input)

1. Parser + validation with tests.
2. Planner over `kernel::graph` with tests (cycle witness mapped to id).
3. `execute` + fake-executor tests.
4. CLI wiring (`dag check/run/status`), real executor via the delegated
   path, journaling; kernel gate.
