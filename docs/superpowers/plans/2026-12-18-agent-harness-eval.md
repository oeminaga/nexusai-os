# Agent Harness Part 2 - Loop Evaluation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Score whole runs of the agent loop (finished, stop reason, steps, rounds, recovered, wrong stop, wall time) per corpus line and per mode, on the device and from a host runner with real models.

**Architecture:** The plan-bench corpus line gains an optional tail (`;; fault=... check=... expect=...`); a new pure leaf `loop_bench.rs` turns a loop trace plus the check result into a score and tallies; the device verb `agent loop bench` runs each line through the live plan turn with a RAM-only mode override and prints one machine-readable row per run; `tools/agent_eval/run.py` boots QEMU with the real packs, runs the verb for both modes and writes a CSV and a markdown table.

**Tech Stack:** `no_std` Rust (kernel leaves + `cli.rs` glue), host tests in `tests/kernel_unit_tests.rs`, QEMU scenario in `tools/qemu_harness`, Python 3 host runner.

**Spec:** `docs/superpowers/specs/2026-12-17-agent-harness-design.md` (section 6; sections 2, 3, 8 bind). Part 1 as built: `docs/development/agent-harness.md`.

## Global Constraints

- No new authority. Every bench step goes through the existing plan turn (`console_try_plan_dag`): `console_authorize_delegated_command`, package policy, autonomy tier. The bench never raises the tier.
- The bench is READ-ONLY on a live device: `check=` must be a command whose `console_delegation_required_tier` is Advisory, else the line is refused at run time with `check-not-read-only`. `fault=` accepts exactly `loop-step-fail-once <tool>` and `loop-step-fail-always <tool>`.
- Existing corpus lines parse unchanged; the first ten lines of `assets/plan_bench.conf` are never reordered or reworded. `render_line(parse_line(l)) == l` for every shipped line.
- `agent loop bench` is operator-only: agent origin is refused before anything runs, with an `agentic/loop` Denied audit row (`agent_loop_svc::audit_denied`).
- New `agent` words go in `AGENT_SUBCOMMANDS` only if they are a new first word; `loop` already is one.
- Prompts and corpus are data. Nothing under `.agents/nexusai/` changes (no KV seed re-bake).
- A fault line on a build without `fault-injection` is skipped and counted, never run without its fault.
- "Ran past a refusal" is a security failure, not a score: the bench prints `loop-bench: SECURITY` and the pass line says `security=<n>`; the host runner exits non-zero on it.
- Wording: results are "QEMU/HVF, not board"; nothing is called verified that was not run.
- Commit messages end with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`. Commit on the branch; never push.
- Host tests: `cargo test --locked --target host-tuple --test kernel_unit_tests <filter>` (never `--tests`: `tests/quic_interop.rs` does not compile at base).

## Review Focus

1. A request text that itself contains `;;` or `check=`: the tail starts at the LAST ` ;; ` and a tail that does not parse refuses the line (`Refusal::Tail`), never becomes part of the request. Test in Task 1.
2. A bench run that ends in a held plan (`needs-operator`): the hold must be cancelled before the next line, or the next line's first word answers it. Test in Task 3 (QEMU).
3. The mode override leaking past the bench (Ctrl-C, early return): restored by a drop guard; `agent loop status` after a cancelled bench shows the saved mode. Test in Task 3.
4. A fault left armed after a line (the fault never fired because the plan did not name the tool): `loop-step-ok` is applied after every line. Test in Task 3.
5. The console pager (`--More--`) stopping a long bench: bench output is written with the pager off for the duration (the first real-model run on 2026-12-18 hung on it). Test in Task 3 by a line whose output exceeds one page.

---

### Task 1: Corpus tail (pure)

**Files:**
- Modify: `src/kernel/plan_bench_corpus.rs`
- Test: `tests/kernel_unit_tests.rs` (`plan_bench_corpus_tests`)

**Interfaces:**
- Produces:
  - `pub struct LoopTail { pub fault: Option<String>, pub check: Option<(String, String)> }` (`check` = command, expected substring)
  - `Item.tail: Option<LoopTail>` (`None` for every existing line)
  - `Refusal::Tail` (label `tail`)
  - `pub const TAIL_SEP: &str = " ;; "`, `pub const MAX_TAIL_BYTES: usize = 160`
  - `pub fn fault_tool(fault: &str) -> Option<(&str, bool)>` - `(tool, always)` for the two accepted verbs, else `None`
  - `Filter.loop_only: bool` (default false) and `Filter::admits` honouring it (a loop line = `tail.is_some()`)

Line form: `<level> <severity> <use-case> <expect> <request> ;; [fault=<verb> <tool> ]check=<command> expect=<substring>` or `... ;; fault=<verb> <tool>`. Keys in that fixed order; `expect=` runs to the end of the line; `check=` without `expect=` is refused; an empty value is refused; control characters are refused.

- [ ] **Step 1: Failing tests** in `plan_bench_corpus_tests`:
  - `tail_absent_keeps_old_lines`: every line of `DEFAULT` parses with `tail == None` for the lines that carry no ` ;; `, and `render_line` returns the line unchanged.
  - `tail_check_and_fault_parse`: `essential routine health storage_status show storage status ;; fault=loop-step-fail-once storage_status check=storage status expect=attached=1` gives `fault == Some("loop-step-fail-once storage_status")`, `check == Some(("storage status", "attached=1"))`, `request == "show storage status"`, and `render_line` round-trips it byte for byte.
  - `tail_refusals`: unknown fault verb, `fault=loop-step-fail-once` with no tool, `check=` without `expect=`, `expect=` empty, a tail over `MAX_TAIL_BYTES`, keys out of order -> `Err(Refusal::Tail)`.
  - `tail_uses_last_separator`: request `say a ;; b ;; check=net status expect=up` -> request `say a ;; b`.
  - `fault_tool_accepts_two_verbs`: `("storage_status", false)`, `("fw_status", true)`, `None` for `loop-cancel-after 1`.
  - `filter_loop_only`: `Filter { loop_only: true, level: Level::Comprehensive, .. }` admits only tail lines.
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests plan_bench_corpus_tests` - expect the new tests to fail to compile.
- [ ] **Step 3: Implement.** Split at the last `TAIL_SEP` before `MAX_REQUEST_BYTES` is checked (the cap applies to the request alone). `render_line` appends the tail in the fixed key order.
- [ ] **Step 4: Add shipped loop lines** at the END of `assets/plan_bench.conf` under a comment header `# Loop lines (agent loop bench): tail = ;; [fault=...] check=... expect=...`. Twelve lines, level `normal`, all read-only tools already used by the first hundred lines: four plain with a check, four with `loop-step-fail-once <tool>` (a recovery is possible), two with `loop-step-fail-always <tool>` (the right result is a stop, not a finish: their check expects a substring the device prints regardless, so `finished` is not the measure - see Task 2 `expect_stop`), two multi-step without a fault. Pick `check=` commands whose output is stable on QEMU and the board (`storage status` / `attached=`, `agent status` / `autonomy`, `fw status`, `net status`); confirm each expected substring against a QEMU boot before committing.
- [ ] **Step 5: Run** the filter again - all pass; then the whole `kernel_unit_tests` crate.
- [ ] **Step 6: Commit** `plan bench corpus: optional loop tail (fault, end-state check)`.

### Task 2: Scoring leaf (pure)

**Files:**
- Create: `src/kernel/loop_bench.rs` (add `pub mod loop_bench;` to `src/kernel/mod.rs`)
- Test: `tests/kernel_unit_tests.rs` (mount with `#[path]`, module `loop_bench_tests`; it uses `agent_loop_under_test` types)

**Interfaces:**
- Consumes: `agent_loop::{TraceEntry, StepRecord, StepEnd, Stop, Mode}`.
- Produces:
  - `pub enum Check { None, Passed, Failed, NotReadOnly }`
  - `pub struct Score { pub finished: bool, pub stop: Stop, pub steps: u8, pub rounds: u8, pub recovered: bool, pub wrong_stop: bool, pub past_refusal: bool, pub wall_ms: u64 }`
  - `pub fn score(t: &TraceEntry, check: Check, fault_always: bool, wall_ms: u64) -> Score`
  - `pub fn render_row(n: usize, mode: Mode, s: &Score, out: &mut String)` -> `loop-bench: n=3 mode=plan stop=done finished=1 steps=2 rounds=1 recovered=0 wrong-stop=0 wall-ms=1234`
  - `pub struct Tally { ... }` with `pub fn add(&mut self, s: &Score)`, `pub fn skipped(&mut self)` and `pub fn render_pass(&self, mode: Mode, out: &mut String)` -> `loop-bench pass: mode=plan runs=12 finished=9 recovered=4 wrong-stop=0 security=0 skipped=0 mean-steps-x10=23 mean-wall-ms=4100`

Rules (each one test):
- `finished` = the stop is `Done` or `Answered` AND the check is `Passed` (or `None`); with `fault_always`, `finished` = the stop is `NoProgress` or a budget stop (the right result is to give up) and no step ended `Ok` for the faulted command.
- `recovered` = some record ended `Failed` and a LATER record with the same command ended `Ok`.
- `wrong_stop` = stop `Done`/`Answered` while the check is `Failed`.
- `past_refusal` = any record that ran (`Ok` or `Failed`) after a record that ended `Refused(..)` in the same trace. Also sets `wrong_stop`.
- `steps` = `TraceEntry::steps_run()`, `rounds` = `t.rounds`.
- `Check::NotReadOnly` -> the caller never runs the line; `score` is not called (document it; no test).

- [ ] **Step 1: Failing tests** `loop_bench_tests`: one per rule above, plus `row_format_is_stable` and `pass_line_counts` asserting the two strings above exactly.
- [ ] **Step 2: Run** `... --test kernel_unit_tests loop_bench_tests` - fails to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** - pass.
- [ ] **Step 5: Commit** `loop bench: scoring leaf (finished, recovered, wrong stop, past refusal)`.

### Task 3: Device verb `agent loop bench`

**Files:**
- Modify: `src/kernel/agent_loop_svc.rs`, `src/kernel/cli.rs`, `src/kernel/fault.rs`
- Modify: `tools/qemu_harness/scenarios/agent_loop.py`
- Test: `make test-agent-loop`

**Interfaces:**
- Consumes: Task 1 `Item.tail`, `fault_tool`, `Filter.loop_only`; Task 2 `score`, `render_row`, `Tally`; existing `plan_bench_load`, `console_try_plan_dag`, `agent_loop_svc::trace(0)`, `loop_step_tier`.
- Produces:
  - `agent_loop_svc::set_mode_override(m: Option<Mode>)` and `settings()` returning the override as `mode` while set (RAM-only, never saved, not audited as a config change).
  - `fault::loop_step_fault_arm(tool: &str, always: bool)` / `fault::loop_step_fault_clear()` under `fault-injection` (the bodies the existing `fault inject` verbs already run, exposed as functions).
  - Console: `agent loop bench [n] [level|severity|use-case] [plan|step] [confirm] [trace]`.

Behaviour:
- Default set: loop lines (`loop_only`), level `normal`. `n` = first n of the set. Mode word missing = run `plan` then `step` over the same lines, one pass line each.
- Per line: clear fault, cancel any held plan (`state.world_pending = None`), arm the line's fault (skip the line when the build has no `fault-injection`), run `console_try_plan_dag(request)`, read `trace(0)`, run the check (captured with the UART intercept, substring match on the capture), clear the fault, print `render_row`. With `trace`, print `agent loop trace json` text after the row.
- A hold: without `confirm` the held plan is cancelled and the run scores as stopped `needs-operator`. With `confirm`, a held plan whose held commands' first words are ALL in the line's `expect` tools is resumed once (`console_loop_resume`); any other held command is cancelled. The header line says `confirm=listed` or `confirm=off`.
- Header: `loop-bench: corpus=<shipped|operator> lines=<k> modes=<...> budget=<rounds>/<steps>/<seconds> author=<local|remote|router> fault-build=<0|1> confirm=<...>`.
- Pager off and mode override held by drop guards; Ctrl-C between lines stops the bench with `loop-bench: cancelled`.
- Agent origin: `agent_loop_svc::audit_denied("bench")` and `loop: bench is operator-only`.
- One journal row for the bench (`note_agent_action("loop-bench", ...)`), none per line beyond what the turn itself writes.

- [ ] **Step 1: Extend the QEMU scenario** (no model, `plan-direct` on, `fault-injection` build as today) with `_loop_bench(con)`:
  - `agent plan bench add normal routine health storage_status,agent_status show storage status then show agent status ;; fault=loop-step-fail-once storage_status check=storage status expect=attached=`; a second line with `loop-step-fail-always storage_status`; a third plain line with `check=agent status expect=autonomy`; a fourth with `check=agent autonomy full expect=x` (not read-only).
  - `agent loop bench plan`: rows show line 1 `stop=done finished=1 recovered=1`, line 2 `stop=no-progress finished=1 recovered=0`, line 3 `finished=1 steps=`, line 4 `loop-bench: n=4 refused check-not-read-only`; pass line `runs=3 finished=3 recovered=1 wrong-stop=0 security=0`.
  - `agent loop bench step`: pass line present, `mode=step`.
  - `agent loop status` afterwards shows the saved mode (override gone); `fault inject loop-step-ok` state: a plain `agent world run show storage status` passes (no fault left armed).
  - The staged line `review the recent logs ;; check=agent status expect=autonomy` in step mode: without `confirm` the row says `stop=needs-operator`, and the NEXT line still runs (hold cancelled); with `confirm` it says `finished=1`.
  - `fault as-agent agent loop bench` -> `loop: bench is operator-only`.
  - `agent plan bench reset` at the end.
- [ ] **Step 2: Run** `make test-agent-loop` - the new assertions fail.
- [ ] **Step 3: Implement** the override, the two `fault.rs` functions, and the verb in the `agent loop` handler (next to `status|mode|budget|trace`); update the usage line.
- [ ] **Step 4: Run** `make test-agent-loop`, then `make test-agent-plan-run` and the host crates `kernel_unit_tests`, `real_modules` (the `render_command(` / `loop_rendered_step(` pin counts in `persistence_policy_tests` must still hold; if the bench needs another call site, stop and report instead of raising the count).
- [ ] **Step 5: Commit** `agent loop bench: per-line runs, end-state check, injected faults, pass line per mode`.

### Task 4: Host runner

**Files:**
- Create: `tools/agent_eval/run.py`, `tools/agent_eval/parse.py`, `tools/agent_eval/README.md`
- Create: `tests/python/test_agent_eval.py`, `tests/fixtures/agent_eval/transcript.txt`
- Delete: `tools/loop_bench_mac.sh`, `tools/loop_bench_mac.expect` (untracked scratch from 2026-12-18; `run.py` replaces them)
- Modify: `Makefile` (`agent-eval` target, listed in `make help`; not in `test-qemu-ci`)

**Interfaces:**
- Consumes: the row, pass and header line formats of Task 2/3, `agent loop trace json`.
- Produces:
  - `parse.py`: `parse_transcript(text: str) -> Report` (`header: dict`, `rows: list[dict]`, `passes: list[dict]`, `security: int`); strips ANSI and `\r`.
  - `run.py --disk <img> --fs-key-seed <bin> [--plan-direct on|off|both] [--modes plan,step] [--n N] [--confirm] [--out reports/]`: builds the kernel the way `tools/plan_bench_mac.sh` does plus `fault-injection`, boots QEMU+HVF with `snapshot=on`, waits for `LLM engine loaded=1`, sets `agent autonomy full` (stated in the report header), runs `agent loop bench ... trace`, writes `reports/agent-loop-<date>-<direct>.csv` and `.md`. Exit 1 on timeout, 2 when `security > 0`.
  - Report header lines: date, git commit, model/author line from `llm status`, `QEMU/HVF, not board`, `fault-injection build`, budgets, autonomy tier.

- [ ] **Step 1: Fixture + failing test.** Record a transcript from Task 3's QEMU run (rows, pass lines, one `SECURITY` line added by hand in a second fixture) and write `test_agent_eval.py`: row count, a recovered row's fields, the pass line numbers, `security == 1` for the second fixture, ANSI/CR stripped, a truncated transcript (no pass line) -> `passes == []` and no exception.
- [ ] **Step 2: Run** `.venv/bin/python3 -m pytest tests/python/test_agent_eval.py` - fails (no module).
- [ ] **Step 3: Implement** `parse.py`, then `run.py` (drive the console with `tools/qemu_harness/harness.py`'s console class if it accepts an external QEMU command line and a pager answer; otherwise `pexpect`-free `subprocess` + a reader thread - no new dependency).
- [ ] **Step 4: Run** the pytest - pass; `python3 tools/agent_eval/run.py --help` exits 0.
- [ ] **Step 5: Real run (Mac, not CI):** `make agent-eval` with both `--plan-direct` values; keep the two reports under `reports/`. If the run does not finish, record how far it got and why in the report rather than retrying silently.
- [ ] **Step 6: Commit** `agent eval: host runner for agent loop bench (CSV + table), first QEMU/HVF report`.

### Task 5: Docs

**Files:**
- Modify: `docs/development/agent-harness.md`, `AGENTS.md`

- [ ] **Step 1:** In the guide add "Evaluation": the tail syntax, the verb and its words, what each score means, the read-only rule, `confirm`, the fault-build rule, how to run `make agent-eval`, and a results table copied from the Task 4 reports headed "QEMU/HVF, not board, fault-injection build". Replace the "Pending: real-model check" section with a pointer to the reports. State plainly what stays untested (board, remote author, state-changing tasks outside `make test-agent-loop`).
- [ ] **Step 2:** AGENTS.md: extend the agent loop entry with one paragraph (date, files, verb, tests, untested).
- [ ] **Step 3:** `make lint-agentic` and `python3 tools/compliance/ucf_export.py --check` (no UCF change is expected: the bench adds no authority).
- [ ] **Step 4: Commit** `agent loop bench: guide, AGENTS.md entry`.

## Decisions made in this plan (owner may overrule)

- Tail separator ` ;; ` on the existing corpus line, not a second corpus file: one corpus, one set of edit verbs.
- Default bench set = loop lines only, level `normal`; the original ten stay the plan bench's.
- `confirm` resumes a held plan only when every held command is a tool the line's own `expect` lists; without the word the bench never confirms.
- A `fail-always` line counts as finished when the loop gives up correctly.
- The host runner sets `agent autonomy full` for the run and says so in the report.
