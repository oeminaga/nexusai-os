# Deployable Workflow File Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A developer writes one `<name>.workflow.json` (or `.yaml`) file, checks it on the host, pushes it to a device with `nxdev workflow push`, and runs it with `agent workflow run <name>`, without an OS rebuild.

**Architecture:** A new pure kernel leaf parses the JSON file and renders it to the existing `SKILL.md` text, so an installed workflow is stored, audited, boot-restored, routed and executed by the unchanged skill path. Three optional frontmatter keys (`version`, `publisher`, `origin`) mark it. The host tool validates with a Python mirror held to the kernel by shared fixtures, converts YAML to JSON, uploads over SFTP and calls the install verb.

**Tech Stack:** Rust `no_std` (kernel, `json_lite`, existing `agent_manifest` / `agent_registry`), Python 3 (`tools/nxdev.py`, optional PyYAML `safe_load`), QEMU harness (`tools/qemu_harness`).

**Spec:** `docs/superpowers/specs/2026-12-06-workflow-file-design.md` (read it first; section 13 holds the corrections that override earlier wording).

## Global Constraints

- `format` is exactly `nxworkflow/1`; unknown keys are refused; file at most 64 KiB (`SKILL_PACKAGE_MAX_BYTES`).
- `name`: skill-name alphabet, at most 24 characters (`agent_manifest::valid_name`); `publisher`: same alphabet; `version`: `MAJOR.MINOR.PATCH`, digits only.
- Inputs: string only, all required, at most 8, each referenced by a step, every `${x}` declared.
- `inject`: `on-match` or `never`; `always` refused. `tier` default `staged`.
- No YAML parsing in the kernel. No second registry. No file under `.agents/nexusai/` changes (KV seed must not go stale).
- `install` and `remove` refuse agent origin. `run` uses the skill executor and its existing tier gate, unchanged.
- Staged upload path: `/var/nxworkflows/incoming/<name>.json`.
- Publisher is always printed with the word `unverified`.
- Kernel rules from `AGENTS.md` apply: no `from_utf8_unchecked`, new operator write verbs go through `fs_acl`, dated why-comments, host tests run with `--target host-tuple`.
- This checkout is shared with other sessions and has unrelated uncommitted changes: `git add` only the files a task names; never `git add -A`.

## Review Focus

1. A tool that an installed workflow uses is later removed (`agent tool rm`): the device must refuse the removal or the workflow must fail cleanly at run time; the next boot's registry load must never be rejected as a whole. Test in Task 4.
2. A staged file that is truncated, not UTF-8, or over 64 KiB: install prints one refusal line with a code, changes nothing, and leaves the staged file for inspection. Test in Task 5.
3. A name that differs from a seed skill or tool only by `-` versus `_`: refused as taken. Test in Task 4.
4. Steps with a duplicate `id`, a `needs` naming an unknown or later step, or a cycle: refused at parse time on both host and device. Fixtures in Task 2.
5. Re-running `install` after a power cut between the registry write and the staged-file delete: succeeds as an upgrade of the same version, no duplicate. Test in Task 7 (boot 2).

---

### Task 1: Skill metadata keys

**Files:**
- Modify: `src/kernel/agent_manifest.rs` (`SkillPackage`, `parse_skill`)
- Modify: every `SkillPackage { .. }` literal (`tests/kernel_unit_tests.rs` near lines 46711, 46977, 47371)
- Test: `tests/real_modules.rs` (module that already tests `agent_manifest`)

**Interfaces:**
- Produces: three new public fields on `SkillPackage`: `version: String`, `publisher: String` (both empty when absent), `origin: SkillOrigin`; `pub enum SkillOrigin { Local, Workflow }` with `Local` the default. Frontmatter keys `version`, `publisher`, `origin`; the only accepted `origin` value is `workflow`, anything else is `ManifestError::BadType("origin")`.

- [ ] **Step 1: Write failing tests** `skill_metadata_defaults_when_absent` (existing net-check sample: `origin == SkillOrigin::Local`, `version.is_empty()`), `skill_metadata_parsed` (frontmatter with `version: 1.2.3`, `publisher: acme-medical`, `origin: workflow`), `skill_origin_other_value_refused` (`origin: seed` gives `BadType("origin")`).
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test real_modules skill_metadata` and see them fail to compile.
- [ ] **Step 3: Implement** the fields and parsing; update the struct literals elsewhere with the defaults.
- [ ] **Step 4: Run** the same command (PASS) and `cargo build --target aarch64-unknown-none` (compiles).
- [ ] **Step 5: Commit** `agent: skills carry optional version, publisher and origin`.

### Task 2: Workflow file parser (pure leaf)

**Files:**
- Create: `src/kernel/workflow_file.rs`
- Modify: `src/kernel/mod.rs` (declare the module), `tests/real_modules.rs` (mount it next to `agent_manifest`)
- Create: `tests/fixtures/workflow/accept/*.json` with a sibling `*.skill.md` (expected rendering), `tests/fixtures/workflow/refuse/*.json` with a sibling `*.code` (one line, the expected code)
- Test: `tests/real_modules.rs`

**Interfaces:**
- Consumes: `agent_manifest::{valid_name, ToolTier, Inject, ParamSpec, SKILL_PACKAGE_MAX_BYTES, parse_skill, SkillOrigin}`, `json_lite`.
- Produces:
  - `pub const FORMAT: &str = "nxworkflow/1";`
  - `pub struct WorkflowFile { pub name, version, publisher, description, guidance: String, pub examples, tags: Vec<String>, pub tier: ToolTier, pub inject: Inject, pub inputs: Vec<String>, pub steps: Vec<Step> }`, `pub struct Step { pub id: String, pub cmd: String, pub needs: Vec<String> }`
  - `pub enum WorkflowError` with `pub fn code(&self) -> &'static str`: `WF01` JSON syntax, `WF02` too large, `WF03` wrong or missing `format`, `WF04` missing key or wrong type, `WF05` unknown key, `WF06` bad `name`, `WF07` bad `version`, `WF08` bad `publisher`, `WF09` bad steps (empty, duplicate id, unknown or forward `needs`, cycle, empty `cmd`), `WF10` bad inputs (more than 8, not `string`, unused input, undeclared `${x}`), `WF11` text that cannot round-trip (multi-line `description`, `,` in a tag, code fence in `guidance`, a `"` at either end of an example), `WF12` bad `tier` or `inject` (including `always`).
  - `pub fn parse(json: &str) -> Result<WorkflowFile, WorkflowError>`
  - `impl WorkflowFile { pub fn step_tools(&self) -> impl Iterator<Item = &str> /* first word of each cmd */; pub fn to_skill_markdown(&self) -> String }`. The rendering writes `origin: workflow`, `version`, `publisher`, a computed `cost_tokens` that covers `guidance`, `examples` as a block list, inputs as required string `params`, and the steps as the fenced JSON taskgraph.

- [ ] **Step 1: Write the fixtures.** Accept: `minimal` (required keys, one step), `full` (the spec section 7 example), `two-inputs`. Refuse: one file per code `WF03`..`WF12`, plus `dup-id`, `forward-needs`, `cycle` (all `WF09`), `unused-input` and `undeclared-placeholder` (`WF10`), `inject-always` (`WF12`).
- [ ] **Step 2: Write failing tests** `workflow_fixtures_accept` (for each accept file: `parse` is `Ok`, `to_skill_markdown()` equals the sibling `.skill.md` byte for byte, and `parse_skill(name, &md)` is `Ok` with `origin == Workflow`, the same name, description, examples, tags, tier, inject and param names), `workflow_fixtures_refuse` (for each refuse file: `parse(..).unwrap_err().code()` equals the sibling `.code`), `workflow_oversize_is_wf02` (65537 bytes), `workflow_bad_json_is_wf01` (`"{"`).
- [ ] **Step 3: Run** `cargo test --locked --target host-tuple --test real_modules workflow_` and see FAIL.
- [ ] **Step 4: Implement** `workflow_file.rs`.
- [ ] **Step 5: Run** the tests (PASS), the bare-metal build, and `python3 tools/ci/check_dead_inline_tests.py`.
- [ ] **Step 6: Commit** `agent: workflow file parser (nxworkflow/1) rendering to a skill package`.

### Task 3: Host validator and converter

**Files:**
- Create: `tools/nxworkflow.py`
- Test: `tests/python/test_nxworkflow.py`

**Interfaces:**
- Produces: `class WorkflowError(Exception)` with `.code` (the same `WF01`..`WF12`); `load(path: pathlib.Path) -> dict` (JSON by suffix `.json`; `.yaml`/`.yml` through `yaml.safe_load`, raising `WorkflowError("WF01", ...)` with the text `PyYAML is not installed: pip install pyyaml, or write the file as JSON` when the import fails); `validate(doc: dict, stem: str | None = None, tools: set[str] | None = None) -> None` (kernel rules; when `stem` is given `name` must equal it, code `WF06`; when `tools` is given every step's first word must be in it, code `WF09`); `canonical_json(doc: dict) -> bytes` (keys in the spec's table order, UTF-8, trailing newline); `seed_tools(repo: pathlib.Path) -> set[str]` (stems of `.agents/nexusai/tools/*.json`); `starter(name: str, yaml_form: bool) -> str`.

- [ ] **Step 1: Write failing tests** `test_fixtures_accept` and `test_fixtures_refuse` over `tests/fixtures/workflow/` (same expectations as the Rust test, codes only), `test_yaml_equals_json` (the `full` fixture written as YAML converts to the same `canonical_json`; skipped when PyYAML is absent), `test_stem_mismatch_is_wf06`, `test_unknown_tool_is_wf09` (`tools={"status"}`), `test_starter_validates` (both forms).
- [ ] **Step 2: Run** `.venv/bin/python3 -m pytest tests/python/test_nxworkflow.py -q` and see FAIL.
- [ ] **Step 3: Implement** `tools/nxworkflow.py` with an SPDX header matching neighbouring tools.
- [ ] **Step 4: Run** the tests (PASS).
- [ ] **Step 5: Commit** `tools: nxworkflow host validator held to the kernel by shared fixtures`.

### Task 4: Registry install and remove

**Files:**
- Modify: `src/kernel/agent_registry.rs`
- Test: `tests/kernel_unit_tests.rs` (the module that already builds a `Registry` near line 46700)

**Interfaces:**
- Consumes: `workflow_file::{parse, WorkflowFile}`, `SkillOrigin`, existing `write_skill`, `remove_skill`, `WriteMode`.
- Produces:
  - `impl Registry { pub fn workflow_install_check(&self, w: &WorkflowFile) -> Result<bool /* true = upgrade */, &'static str>; pub fn tool_used_by_workflow(&self, tool: &str) -> Option<&str>; }`. Refusal strings: `"unknown tool"`, `"name taken"`.
  - `pub fn install_workflow(json: &str) -> Result<InstallOutcome, InstallError>` where `pub struct InstallOutcome { pub name, version, publisher: String, pub steps: usize, pub upgraded: bool }` and `pub enum InstallError { File(workflow_file::WorkflowError), Refused(&'static str) }`.
  - `pub fn remove_workflow(name: &str) -> Result<(), &'static str>` (`"not a workflow"` when the stored origin is not `Workflow`).
  - `pub fn workflow_lines(out: &mut String) -> usize` (one line per installed workflow: `name version publisher(unverified) steps=N`) and `pub fn skill_origin(name: &str) -> Option<SkillOrigin>`.
  - Existing `write_skill` and `remove_skill` gain a guard: they return `Err("installed workflow: use agent workflow")` when the stored skill's origin is `Workflow`, and `write_skill` returns `Err("origin is set by agent workflow install")` when the supplied markdown declares `origin`. `install_workflow`/`remove_workflow` use an internal path that skips the guard.
  - Existing `remove_tool` returns `Err("tool is used by an installed workflow")` when `tool_used_by_workflow` is `Some`.

- [ ] **Step 1: Write failing pure tests** on `Registry`: `workflow_check_accepts_new`, `workflow_check_unknown_tool`, `workflow_check_name_taken_by_tool`, `workflow_check_name_taken_by_seed_skill`, `workflow_check_name_taken_dash_underscore_fold` (workflow `net_check` against seed skill `net-check`), `workflow_check_upgrade_same_name` (returns `Ok(true)`), `tool_used_by_workflow_names_it`.
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests workflow_check` and see FAIL.
- [ ] **Step 3: Implement** the pure methods, then the locked wrappers and guards. The event-log line for install/remove carries name, version and publisher; the audit row stays the existing `agentic/skills` row.
- [ ] **Step 4: Run** the tests (PASS) and the bare-metal build.
- [ ] **Step 5: Commit** `agent: registry installs and removes workflow files as origin-tagged skills`.

### Task 5: Console verbs

**Files:**
- Modify: `src/kernel/cli.rs` (the `agent workflow` handler reached from the `second == b"workflow"` branch near line 10568; the action list near line 2908; `console_delegation_required_tier`; the `agent skill` handler's error printing)
- Test: covered by the QEMU scenario in Task 7; this task adds one host test where pure code exists.

**Interfaces:**
- Consumes: Task 4's functions; `script_origin_is_agent()`; `fs_acl::read_allowed`; the existing `agent skill run` entry point.
- Produces the console contract (exact lines the scenario greps):
  - `agent workflow install <path>` success: `agent: workflow installed <name> <version> publisher=<publisher> (unverified) steps=<n>`; an upgrade says `upgraded` instead of `installed`.
  - Refusals: `agent: workflow refused: <WFnn> <short reason>` or `agent: workflow refused: <registry reason>`; agent origin: `agent: workflow install is operator-only`; unreadable path: `agent: workflow file not found`.
  - `agent workflow remove <name>`: `agent: workflow removed <name>`; `agent: workflow remove is operator-only`; `agent: workflow refused: not a workflow`.
  - `agent workflow list`: existing output followed by `installed:` and Task 4's lines (or `installed: none`).
  - `agent workflow show <name>`: for an installed workflow, the metadata line then one `  <id>: <cmd> needs=<a,b>` line per step.
  - `agent workflow run <name> [k=v …]`: existing resolution first (console-saved YAML, compiled-in); if neither matches and the name is an installed workflow, hand `"<name> k=v…"` to the same function `agent skill run` uses.
  - `agent workflow create|update|modify|edit <name>` refuse an installed name with `agent: workflow refused: installed workflow, use agent workflow install`.
- Install reads at most 64 KiB + 1 byte, requires `fs_acl::read_allowed`, and deletes the staged file only after a successful install and only when it lies under `/var/nxworkflows/incoming/`.
- `install` and `remove` take the same delegation tier as `agent skill save` and `rm` in `console_delegation_required_tier`; `run` of an installed workflow takes the tier `agent skill run` has.

- [ ] **Step 1: Implement** the verbs with dated why-comments (2026-12-06, spec path).
- [ ] **Step 2: Add** `install` and `remove` to the workflow action list near line 2908 so they are not sent to chat.
- [ ] **Step 3: Run** `cargo build --target aarch64-unknown-none`, `cargo fmt --check`, and the blocking clippy line from `AGENTS.md`.
- [ ] **Step 4: Smoke** by hand under `make run`: `agent workflow list` prints `installed: none`.
- [ ] **Step 5: Commit** `cli: agent workflow install|remove, installed workflows in list|show|run`.

### Task 6: `nxdev workflow`

**Files:**
- Modify: `tools/nxdev.py`
- Test: `tests/python/test_nxdev.py`

**Interfaces:**
- Consumes: `tools/nxworkflow.py` (Task 3); the existing `SshClient`, `TransferPlan`, `push_plan`, and the function `nxdev exec` uses to run one console command.
- Produces subcommands: `workflow new <name> [--yaml] [--out DIR]`, `workflow check <file> [--device] [--emit]`, `workflow push <file>`, `workflow run <name> [k=v ...]`, `workflow list`, `workflow remove <name>`.
  - `check` offline uses `nxworkflow.seed_tools(repo)`; `--device` runs `agent tool list` and takes the first word of each listed line.
  - `push` = `load`, `validate(stem=<file stem before .workflow>)`, write `canonical_json` to a temp file named `<name>.json`, upload to `/var/nxworkflows/incoming/<name>.json`, run `agent workflow install /var/nxworkflows/incoming/<name>.json`, print the device answer, exit 1 unless the answer contains `workflow installed` or `workflow upgraded`.
  - Exit code 2 and one line `nxdev: <code> <message>` for a `WorkflowError`.

- [ ] **Step 1: Write failing tests** in the style already used in `test_nxdev.py` (fake client recording SFTP batches and exec lines): `test_workflow_push_uploads_short_name_and_installs`, `test_workflow_push_fails_on_refusal`, `test_workflow_check_reports_code`, `test_workflow_new_writes_valid_file`, `test_workflow_run_passes_params`.
- [ ] **Step 2: Run** `.venv/bin/python3 -m pytest tests/python/test_nxdev.py -q -k workflow` and see FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the tests (PASS).
- [ ] **Step 5: Commit** `nxdev: workflow new|check|push|run|list|remove`.

### Task 7: QEMU gate, example, documentation

**Files:**
- Create: `tools/qemu_harness/scenarios/workflow_deploy.py`, `examples/nxworkflows/ward-morning-check/ward-morning-check.workflow.yaml` and `.workflow.json`, `docs/development/workflows.md`
- Modify: `Makefile` (target `test-workflow-deploy`, modelled on `test-agent-plan-run`, same build with `fault-injection` added for `fault as-agent`; listed in `make help`; not added to `test-qemu-ci`), `docs/architecture/agent-skills-and-routing.md` (new section 3.3 and the audit table), `README.md`, `HANDBOOK.md`, `AGENTS.md`, `docs/development/feature-usage.md`

**Interfaces:**
- Consumes: the console contract in Task 5. The scenario places files on the device with the console `write` verb under `/var/nxworkflows/incoming/`, as other scenarios stage files.

- [ ] **Step 1: Write the scenario.** Boot 1: `agent workflow list` shows `installed: none`; install the example (expects `workflow installed ward-morning-check 1.0.0 publisher=acme-medical (unverified) steps=3`); the staged file is gone; `list` and `show` print it; `agent route "run the ward morning check"` names it; `agent workflow run ward-morning-check` runs three steps; a two-input fixture runs with `k=v`; refusals: unknown tool, name of a seed skill, `format` `nxworkflow/2` (`WF03`), a truncated file (`WF01`, staged file still present), `fault as-agent agent workflow install ...` (`operator-only`), `agent skill rm ward-morning-check` (refused), `agent tool rm status` (refused, used by a workflow); install again prints `upgraded`. Boot 2 (same disk): `list` still shows it; install again from a re-staged file prints `upgraded`; `agent workflow remove ward-morning-check`; `list` shows `installed: none`; `audit verify` passes.
- [ ] **Step 2: Run** `make test-workflow-deploy` and fix what it finds until it passes.
- [ ] **Step 3: Write the guide** `docs/development/workflows.md`: the file (both forms), every key with its rule, the six `nxdev` commands, the device verbs, the refusal codes, and the limits from spec section 12 in plain words (publisher is a label; a workflow can only use tools already on the device; QEMU and host tested, board untested). Update the other documents; keep `HANDBOOK.md` within its size budget.
- [ ] **Step 4: Run the whole gate once:** `cargo test --locked --target host-tuple --tests`, `make test-python`, `make lint-agentic`, `make test-agent-route`, `make test-agent-plan-run`, `make test-workflow-deploy`, `cargo fmt --check`, `python3 tools/ci/check_tree_hygiene.py`. Report pre-existing failures separately from new ones.
- [ ] **Step 5: Commit** `agent: test-workflow-deploy gate, example workflow and developer guide`.

### Task 8: VS Code extension and assistant skills (added 2026-12-06, owner request)

**Files:**
- Modify: `tools/vscode-nexusai/src/cli.js`, `src/extension.js`, `package.json` (commands `nexusai.workflow.new|check|deploy|run`, `jsonValidation` + `yamlValidation` for `*.workflow.json` / `*.workflow.yaml`), `README.md`
- Create: `tools/vscode-nexusai/schemas/workflow.schema.json` (generated by `python3 tools/nxworkflow.py --emit-schema`; a Python test fails when the committed file differs), `tools/vscode-nexusai/templates/workflow/`
- Create: `.agents/skills/nexusai-workflow/SKILL.md` and its Claude Code counterpart under `.claude/skills/nexusai-workflow/`, mirrored the same way `nexusai-os-dev` is; add one pointer paragraph to `.agents/skills/nexusai-os-dev/SKILL.md`
- Modify: `tools/nxdev.py` (`workflow new --assistant` also writes `AGENTS.md` and `CLAUDE.md` into the output directory)
- Test: `tools/vscode-nexusai/test/cli.test.js`, `test/integrations.test.js`, `test/manifest.test.js`, `tests/python/test_nxworkflow.py`

**Interfaces:**
- Consumes: Task 3 (`tools/nxworkflow.py`) and Task 6 (`nxdev workflow ...`). The JavaScript side shells out to them through the existing `runner.js`; it re-implements no rule.
- Produces CLI subcommands `nexusai-os new-workflow --name <name> [--yaml]`, `check-workflow --file <path>`, `push-workflow --file <path>` (device options as `nxdev`), `run-workflow --name <name> [k=v ...]`; `nxworkflow.json_schema() -> dict`.
- The skill tells the assistant: write the file from the documented keys only, run `check-workflow` after every edit, never invent tool names (list them with `nxdev workflow check --device` or from the seed), deploy only on the user's explicit confirmation of host and file, state that publisher is unverified and nothing is board-verified.

- [ ] **Step 1: Write failing tests**: `new-workflow` writes a file that `check-workflow` accepts; `check-workflow` on a `WF09` fixture exits non-zero and prints the code; `package.json` contributes the four commands and both validations; the integration test finds `nexusai-workflow` wherever it finds `nexusai-os-dev`; the Python schema-drift test.
- [ ] **Step 2: Run** `cd tools/vscode-nexusai && npm test` and see FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `npm ci && npm run verify` and the Python tests (PASS).
- [ ] **Step 5: Commit** `vscode: workflow commands, schema and the nexusai-workflow assistant skill`.
