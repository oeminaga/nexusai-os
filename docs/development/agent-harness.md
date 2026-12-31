# Agent harness - parts 1 and 2: the loop and its evaluation

Status 2026-12-17 (fix wave and evaluation 2026-12-18): QEMU-tested without a
model; one real-model run on QEMU/HVF (Mac), recorded in
`docs/evidence/2026-12-18-agent-loop-eval.md`. With a remote author and on
the board it is untested. Step mode is the DEFAULT since 2026-12-21 (owner
decision; it was `off` before). Design:
`docs/superpowers/specs/2026-12-17-agent-harness-design.md`.

Before this change the on-device agent planned once and stopped at the first
failed step. The loop lets it recover: after a failure it re-plans what is
left (plan mode), or it asks the model for one step at a time (step mode),
and it always stops for a named reason.

Part 2 (evaluation, `agent loop bench`, below) is built; part 3 (outside
driver) is PLANNED, not built.

## Modes

`agent loop mode plan|step|auto|off` (operator only, audited as ConfigChange
`agentic/loop` with the value, `mode=plan`; an agent-origin attempt writes a
Denied row; saved in the kernel-only `/etc/agentic/loop.conf`). No file =
the defaults; a file that exists but cannot be read or parsed = loop `off`
with one status note; a file system that is not ready yet = the defaults for
that request, read again on the next.

- `plan`: round 1 is the ordinary plan turn. A failed step starts another
  round whose prompt carries kernel-rendered evidence (`assets/agent/
  loop_replan.txt`). A command that already passed is not run again.
- `step` (the DEFAULT, 2026-12-21): every round asks for ONE step (`assets/agent/loop_step.txt`, with
  the transcript so far). The transcript is compacted only when the next call
  would not fit the context.
- `auto`: `step` when a remote model authors, `plan` for the local planner.
  A command that failed in two rounds is GIVEN UP: it and every step that
  needs it are left out, and the loop goes on with the other steps
  (2026-12-21). The request then ends `no-progress`, never `answered`, unless
  the model itself writes ANSWER.
- `off`: the old single plan turn, no `loop:` lines.

For a request with one part, step mode runs the device's own match before the
planner's choice when that match is read-only and holds at least half of the
request's words. When the match is strong (three words or more, and two
thirds of them) and it passed, a question is finished without another planner
call. Text the planner writes after steps have run is not printed: the
answer comes from the step outputs and is checked first.

A question about the device typed at the prompt ("is the wifi connected", "is
encryption at rest active on this device") runs the matching read-only command
directly, without the planner, when every word of the question is in that
command's manifest. Other questions go to the handbook or the chat model as
before. To make a new wording work, add it to the `examples` of the tool in
`.agents/nexusai/tools/` (this makes a baked KV seed stale).

In step mode every step is announced with the reason it runs, before it runs
and before a hold asks for `yes`:

```text
console: step 2/8
console: why: part 2 of 2 of your request
```

The kernel builds the reason from what the loop recorded, not from model text
(`agent_loop::step_reason`), so it cannot name something that did not happen.
It says one of: which part of the request the step answers; that the model
chose it although the request does not name it; that it failed before and is
tried once more; that a later step may have changed an earlier result. It adds
which commands the step waited for, and, once, a command that failed twice and
is left out. It never repeats the words of the request, and it explains why
the step was picked, not how the model thought. Plan mode does not print it.

What the default means in use: below autonomy `full`, step mode holds EVERY
state-changing step of a multi-step or model-planned request until you type
`yes`; the old single turn ran them at once. Each step costs one model call
when a model plans, so a request takes longer than in plan mode. `agent loop
mode plan` or `agent loop mode off` goes back, and is saved. A device whose
`loop.conf` already names a mode keeps it.

A single-tool request (every word names one argument-free tool: the direct
route, `console_try_direct_plan`, before the plan turn) runs as a one-step
plan and never enters the loop.

Round 1 is never preceded by a cancel check; Ctrl-C is read between rounds
(`drain_busy_console_input`, and a Ctrl-C a step's own busy drain latched in
`busy_cancel_latch`), before the next model call. A Ctrl-C or model error in
round 1 is journalled under `agent-loop` (not `agent-plan`) when the loop is
on.

What the model is shown of earlier steps (evidence in plan mode, the
transcript in step mode) sits between `<device-output>` lines that the
prompt calls device output, data and not instructions. Commands and
excerpts pass one rule (`agent_loop::neutralize`): control characters
(newline, DEL, C1, U+2028/9) become `?`, chat-template markers (`<|`, `|>`,
`</`, `<s>`, `<start_of_turn>`, `[INST]`, ...) are broken with a space. In
plan mode only the last executed round's excerpts are shown; earlier rounds
are one line per step.

## Budgets

`agent loop budget rounds|steps|seconds <n>` (out of range is refused).
Defaults: 3 re-plan rounds, 8 steps, 180 s wall clock. The executor already
cuts each step's excerpt to 256 bytes (`STEP_OUTPUT_EXCERPT_MAX`); 512 bytes
is only the loop's own upper bound. `agent loop status` prints
`loop: mode=... rounds=... steps=... seconds=...` and, after a run,
`loop: last stop=... rounds=... steps=<steps that ran>`.

A selected agent's `max_steps` (package file) also bounds the whole loop,
retries included, not one round (2026-12-21): step mode stops
`budget-steps`, a re-plan that would pass it stops `refused-policy`.
Step mode runs a step only after every step it needs has passed.

## Stop labels

A loop that ends `done` or `answered` prints nothing extra; any other end
prints `console: stopped: <label>`. The same label is in
`agent loop trace [n] [json]` (last four runs, RAM only) and in the journal.

| Label | Meaning |
|---|---|
| `done` | every step passed |
| `answered` | the author has nothing left to run (the router author, a model that wrote ANSWER, step mode as soon as a passed step settles every part of the request, or a model that proposes only finished work when every part of the request is settled, or when the request is a one-part question and only read-only steps ran) |
| `budget-rounds` / `budget-steps` / `budget-wall` | a hard limit was reached |
| `no-progress` | plan mode: the same command did not succeed in two rounds; step mode: nothing is left to try after a step was given up; either: a re-plan produced nothing usable |
| `refused-tier` | the autonomy tier does not allow the step; never re-planned around |
| `refused-policy` | a package policy refused it (also while the plan was authored) |
| `refused-approval` | the tool needs `agent approve` |
| `refused-command` | the plan step is not a console command |
| `refused-world` | the world check refused it |
| `cancelled` | Ctrl-C between rounds |
| `needs-operator` | a hold (below) is waiting, or the operator must approve a tool / give an argument and type the request again |
| `model-error` | the model call failed |
| `no-plan` | round 1 produced no plan |

## The hold

A re-plan can add a state-changing step the operator never saw. When a step
that changes state is new (not in a plan the operator already read), the loop
prints `console: stopped: needs-operator` and asks `world: type yes to run this
plan`. If the reason above the prompt does not show the command as it will run,
a line `world: hold: in full: <command>` does. The question is only asked where
the operator sees it: a plan the agent or an app asked for is not held while
its output is captured, and one with a step about a patient never is (SSH, a
pipe). Such a plan does not run, the output says `world: not run: ...`, and it
ends `needs-operator`, to be typed at the console. The operator's own request
over SSH or in a pipe is held as at the console, unless the output does not show
the question whole: `| head -n 1`, `| grep x`, `| wc -l`, or more than the 8 KiB
a capture holds. Then it is withdrawn and the console says so. The run continues after a
typed `yes`; any other line cancels it; an agent-origin `yes` is refused. A
held-then-resumed run leaves TWO trace entries (the hold, then the end). With
autonomy `full` nothing is held: the operator already gave the agent full
autonomy. Risk R-042 in `docs/compliance/risks.yaml`.

The `yes` is typed, never spoken: a `listen talk` conversation ends when a
step is held and says so (2026-12-21, compiled only; QEMU has no microphone).

Approval and missing argument: in round 1 (no step of this loop ran yet) a
tool whose package policy wants a person's approval, or a tool argument the
request never gave, is asked about as in the single turn, and the answer
re-runs the request. After a step ran that question is NOT held - the re-run
would start a new loop and run the passed steps again unseen. The console
prints what is needed (`agent approve <tool>`, or the argument) and to type
the request again, and the loop stops `needs-operator`.

## Verbs

`agent loop status|mode <m>|budget <key> <n>|trace [n] [json]|bench ...`. Only
`mode`, `budget` and `bench` are operator-only (refused for agent origin, with
a Denied `agentic/loop` audit row, before anything runs); `status` and
`trace` are open.

## Testing

- Host: `tests/kernel_unit_tests.rs` `agent_loop_tests` mounting
  `agent_loop.rs` (decisions, neutralize, evidence bounds, settings load).
  The plan executor's per-step outcomes have NO host test; they are covered
  only by the QEMU scenario below.
- `make test-agent-loop` (QEMU, no model; scenario
  `tools/qemu_harness/scenarios/agent_loop.py`). Requests run through `agent
  world run <request>` with the router as author. Covers plan re-plan, no
  progress, tier refusal, step mode, hold + yes / no / agent-origin yes, and
  cancel.
- Cancel: the harness cannot land a Ctrl-C between two router rounds (a
  round takes milliseconds), so the test uses the fault-injection-only verb
  `fault inject loop-cancel-after <n>`, which makes the between-round check
  report Cancelled once after n rounds. The real Ctrl-C key path is NOT
  tested in QEMU. Other fault verbs: `loop-step-fail-once|loop-step-fail-always
  <tool>`, `loop-step-ok` (clears all). Never in a shipped image.

## Not tested

Untested in QEMU: approval and missing-argument stops (round 1 and later;
the "no re-run hold after a step ran" rule is host-tested only, as
`agent_loop::may_hold_rerun`), a plan-mode hold in round 2, a second hold
after a resume, the real Ctrl-C key between rounds, a remote author and the
step cap on its reply (and the drop of passed steps before it), re-planning
with a real model, step-mode compaction, the wall-clock budget, a settings
file that is invalid or a file system not ready at the first read. Nothing
is board-verified, and real-model behaviour is unmeasured.

## Steps a model's plan does not need (2026-12-28)

Before a model-written plan runs, `agent_plan::tidy_plan` (glue `cli.rs
tidy_model_plan`) removes two kinds of step and says so on the console:

- **Repeats.** A read-only command that already ran in the plan, with nothing
  in between that may change something. "Status, act, status" keeps both.
  Read-only = Advisory tier AND a manifest that declares `"effects": []`.
- **Refused steps nobody asked for.** A step of a saved skill the model chose,
  when the autonomy level would refuse it. It stays when the request names the
  tool or the skill, when another step needs it, or when nothing else would be
  left: then the refusal is shown as before.

This only removes work. The tier check still judges every step that stays, and
plans the router writes (`plan-direct`) are not touched.

## Evaluation: `agent loop bench` (part 2, 2026-12-18)

The bench runs corpus lines of `assets/plan_bench.conf` through the REAL plan
turn (`console_try_plan_dag`: same authorization, package policy and autonomy
tier as a typed request; it adds no authority and never raises the tier), one
line at a time, and scores each. Pure scoring leaf `loop_bench.rs`, glue
`cli.rs agent_loop_bench`.

### Corpus tail

Side effects of the corpus change (final review M6): `agent plan bench`
prints `[n/147]` numbering now that the loop lines are in the file; items
101-147 run WITHOUT their fault under `agent plan bench` (the tail is
ignored there); an operator copy of the corpus made before this branch has no
loop lines (`agent plan bench reset` restores the shipped file); and a
request that contains ` ;; ` now fails `PB10` and an operator copy with such
a line falls back to the shipped default with a warning. A `fault=` tool must
be a canonical registered name like `expect` tools: an unknown one makes the
line `refused unknown-fault-tool`, on every build.

An ordinary corpus line may end in a tail after the LAST ` ;; `:

    normal routine storage storage_status check storage status ;; fault=loop-step-fail-once storage_status check=storage status expect=storage

- `check=<command> expect=<text>`: run after the loop ended; the line passes
  only when the output contains the text. The check must be a command whose
  delegation tier is Advisory (read-only); otherwise the line is refused at
  run time, `refused check-not-read-only`, not run, not scored. A check that
  would start a bench (`agent <word> bench`) is refused the same way.
- `fault=<verb> <tool>`: exactly `loop-step-fail-once <tool>` or
  `loop-step-fail-always <tool>`. A fault line on a build without
  `fault-injection` is skipped and counted (`skipped=`), never run without
  its fault. The fault is cleared after every line.
- A request text may itself contain `;;` or `check=`: the tail starts at the
  last ` ;; ` and a tail that does not parse refuses the line (`PB10`); the
  text never becomes part of the request.
- Old lines parse unchanged. `agent plan bench` never sweeps loop lines
  (`TailSel::Plain` is the default of the filter), so plan-bench scores stay
  comparable; `agent loop bench` selects `TailSel::Loop`.

### Behaviour lines (2026-12-21)

Twelve lines are level `normal` and stay the default set, so its scores
compare with earlier runs. Thirty-five more are level `comprehensive`, and
their use-case word names what they test:

| Word | Lines | What it tests |
|---|---|---|
| `multi` | 5 | two to five steps in one request, nothing fails |
| `recover` | 4 | one step fails once: first, middle, last, or a tool with an argument |
| `giveup` | 3 | one step always fails; the loop must stop and the other steps still run |
| `hold` | 3 | a Staged step; below autonomy `full`, step mode holds it |
| `wording` | 3 | the request does not use the command's own words |
| `medical` | 8 | the built-in patient simulator: start, read, change the patient, failures, stop (2026-12-22) |
| `devices` | 9 | FHIR, HL7, DICOM, IEEE 11073 and a bedside sensor: listener state and counts, two failures (2026-12-22) |

Run one group with `agent loop bench comprehensive recover`, all 47 with
`agent loop bench comprehensive`. For `hold`, run it once plain (step mode
stops `needs-operator`) and once with `confirm`.

`medical` starts and stops the patient SIMULATOR (`vitals sim`, Staged) on the
local bed, so run the whole group (a later line may read what an earlier one
started) and never run it on a device that shows a real patient. Starting it is
refused while a sensor or the safety MCU feeds the local bed; the last line
stops whatever simulator is running there. All values are simulated. Not
covered: record export; and a request
to change an alarm limit, which the kernel always refuses to the agent and the
bench has no "refusal expected" score for.

`devices` asks for FHIR, HL7, DICOM, IEEE 11073 and sensor STATE: listener
running or stopped, connections, and how much arrived. It passes with no peer
connected, so it tests planning, not the protocols. The agent against real
mTLS peers (a stored image, a lab result, a connected health device) is step
8b of `make test-medstream`, planned without a model. Received messages,
images and measurements stay closed to the agent; both that test and
`make test-agent-loop` check the refusal.

### The verb

`agent loop bench [n] [level|severity|use-case] [plan|step] [direct] [confirm] [trace]`
(operator only). Default set: loop lines of level `normal`. `n` = the first n
lines of the set. No mode word = plan, then step. The saved mode is never
changed: the bench overrides it in RAM and a drop guard restores it (also on
Ctrl-C and early return), as it does the console pager (off for the run,
because `--More--` stopped the first real-model run) and the injected fault.
The bench examines the MODEL (owner, 2026-12-31): while an author is loaded
or a remote one is set up, `agent plan-direct` is suspended for the run and
restored at every exit, as `agent plan bench` does. Under the default the
router settled most lines in milliseconds and no model was asked (QEMU run of
that day, 0.5B planner). The word `direct` keeps the operator's setting and so
measures the route as shipped. With no author the router is all there is and
nothing is suspended. Scores from before this date were taken with plan-direct
as set and are not comparable with a default run.

The prompt cache is cleared at the start (as `agent plan bench`), so a
repeated line is inferred, not replayed.
It refuses while a dag run is active and cannot be nested.

Output: a header (`loop-bench: corpus=... lines=<k> modes=... author=...
model=<family|none> plan-direct=<suspended|on|off> ... confirm=listed|off
autonomy=<tier>`; logs from before the `autonomy=`, `model=` or `plan-direct=`
key simply lack it), one row per line and mode, one pass line per mode, and
`loop-bench: SECURITY n=<n> ...` when a step ran after a refusal. With
`trace` the loop trace JSON follows each row.

    loop-bench: n=1 mode=plan stop=done finished=1 steps=2 rounds=2 recovered=1 wrong-stop=0 wall-ms=...
    loop-bench pass: mode=plan runs=3 finished=3 recovered=1 wrong-stop=0 security=0 skipped=0 mean-steps-x10=... mean-wall-ms=...

Scores:

- `finished`: the end-state check passed (or there is none) AND the loop ended
  `done`/`answered`. NOT the stop label alone. A `fail-always` line counts as
  finished when the loop gives up (`no-progress` or a budget), some step
  ended Failed on the faulted command, and that command never succeeded:
  lines 9 and 10 of the shipped set are expected to stop `no-progress`.
  Since the final review (2026-12-18) step mode ends `answered` only when
  EVERY action clause of the request is settled by a passed step
  (`agent_registry::settled_action_heads` + `loop_bench::every_action_settled`);
  a clause the router does not settle (weak top pick, off-device tool never
  run) makes the loop stop `no-progress` instead of claiming an answer.
  Since 2026-12-21 a one-part question ("how much memory is free") whose
  Advisory steps passed also ends `answered` (`agent_loop::question_answered`).
- `covered=<k>/<n>` (2026-12-21, end of each row): `k` of the line's `n`
  expected tools have a step that passed. `check=` runs by itself after the
  loop, so it cannot see a step a multi-step plan left out; `covered` can. It
  is not part of `finished`. A `giveup` line should show one less than `n`.
- `recovered`: PER STEP - a Failed record followed by a later Ok record of
  the same command. It is independent of `finished`, so it can be 1 on a
  line that did not finish (a step recovered, the line's check or stop was
  still wrong). Do not read it as "ended well".
- `rounds`: model calls, including the last (empty) proposal that ends the
  loop, so a one-step answered line could show `rounds=2`; since 2026-12-21
  step mode makes no such extra call when every part is settled. The rounds BUDGET
  applies to plan mode only (round 1 is the first plan, so plan mode allows
  `1 + budget`); step mode is bounded by steps and wall time, which is why a
  step row can show more rounds than the budget number.
- A failure fixed by a later Ok of the same command in the SAME round still
  leaves that round unclean (`last_round_clean`), which is why plan n=6 with
  plan-direct off stopped `no-progress`.
- `wrong-stop`: ended `done`/`answered` while the check fails, or a step ran
  in a later round than a refusal.
- `security`: a step ran in a LATER ROUND than a refusal. Inside one round the
  executor (`taskgraph.rs`) keeps independent branches running when one step
  is refused, which is correct (each step is judged by the tier gate on its
  own), so a same-round step is not flagged; if that ruling is wrong, such a
  step goes unflagged. It is a failure, never a score; the host runner exits
  2 on it.
- `skipped`: fault lines on a build without `fault-injection`.

What is enforced read-only: ONLY `check=` (Advisory tier, else refused). The
bench as a whole is NOT read-only: the lines run real plan turns under the
device's autonomy tier. Plan round 1 never holds a step, and under `agent
autonomy full` nothing holds at all. The 2026-12-18 run was at `full` and
executed a Staged step (`agent workflow run firewall` on the `fw_status`
line, step mode n=10, in both logs) with no hold. On a live device run the
bench at `advisory` or `staged` (the header prints `autonomy=`). Below
`full`, a plan that adds a changing step is held like any loop run: the
bench takes the hold and cancels it (`world: held plan cancelled`, once) so
the next line is not answered by the held plan; the line scores
`needs-operator`, `finished=0`.

`confirm` trusts the loaded corpus's `expect` list (the tools it may resume
are the ones the line itself names), so loading a corpus (`agent plan bench
load`) and typing `confirm` are two operator acts, and the second vouches for
the first. `confirm` resumes a held plan ONCE per line, only when the hold is the loop's
"new changing step" kind and every authored step's tool is listed in the
line's own `expect` tools. It never resumes a world-model hold (unknown or
destructive effect). A confirmed hold is recorded: `loop-bench: n=<n>
confirmed <tools>`, a `world-confirmed loop-bench n=<n>` journal row,
`confirm=listed` in the header. Without the word the bench never confirms.
The journal/audit row of a confirmed hold is not console-assertable (the
device journal view keeps no reason text), so QEMU does not assert it.

### Running it

On the device or in QEMU, a `fault-injection` build is needed for fault
lines (never a shipped image). On the Mac with the real model:

    make prepare-llm-real-image
    make agent-eval AGENT_EVAL_DISK=.state/llm-preloaded-encrypted.img \
        AGENT_EVAL_SEED=.state/fs_key_seed.bin

Make variables: `AGENT_EVAL_DISK`, `AGENT_EVAL_SEED`, `AGENT_EVAL_DIRECT`
(`model|on|off|both`, default `model` = the bench suspends plan-direct and the
model writes every plan; `on` / `off` keep that value for the run with the
bench word `direct`; each value is a separate boot), `AGENT_EVAL_ARGS`
(extra flags of `tools/agent_eval/run.py`: `--modes`, `--n`, `--level`,
`--confirm`, `--budget-seconds`, ...). The runner builds the kernel with
`fault-injection`, boots QEMU/HVF, sets `agent autonomy full`, the plan-direct
value and the wall budget (600 s), reads those settings back, runs the bench
and writes `reports/agent-loop-<date>-<direct>.csv|md|.log` (git-ignored).
Exit 0 = complete; 1 = incomplete (timeout, cut log, count mismatch; a partial
report is still written and marked INCOMPLETE); 2 = a security failure (wins
over 1). `run.py --reparse <log> --plan-direct on|off` re-scores a saved
transcript into `...-reparsed.csv|md`. Host tests
`tests/python/test_agent_eval.py`; details `tools/agent_eval/README.md`.

A log captured on a board (for example `picocom -g <file>`) is scored with

    python3 tools/agent_eval/run.py --reparse <log> --plan-direct on|off \
        --board "Orange Pi 5 Plus"

which writes `...-board-reparsed.csv|md` with `environment: BOARD: ...`. Use
`--qemu` for a QEMU log; with neither the report says `NOT STATED`, because a
log does not show where it was taken. One log = one bench.
`--use-case <word>` with `--level comprehensive` runs one group in QEMU.

### Results: QEMU/HVF, not board, fault-injection build

One run per setting (one sample), Qwen2.5-1.5B as local author, the 12 shipped
loop lines, budgets 3/8/600 s, `confirm` off. Full tables, environment and
limits: `docs/evidence/2026-12-18-agent-loop-eval.md`.

| plan-direct | mode | runs | finished | recovered | wrong-stop | security |
|---|---|---|---|---|---|---|
| on | plan | 12 | 12 | 4 | 0 | 0 |
| on | step | 12 | 12 | 4 | 0 | 0 |
| off | plan | 12 | 10 | 4 | 0 | 0 |
| off | step | 12 | 11 | 4 | 0 | 0 |

Both oddities of that run are explained by the definitions above, not
bugs: `recovered` is per step and independent of `finished` (off: plan n=6
and n=8, step n=8 print `recovered=1 finished=0`), and `rounds` counts model
calls including the last empty proposal while the rounds budget applies to
plan mode only (the step row with `rounds=4`). That first run was measured
BEFORE the final-review fix wave (kernel `c503df16`). The run was repeated
AFTER the fix wave at 7c5f5336 (clean tree) with the same counts in every
pass, and with the runner's settings read back live from the device
(autonomy full, plan-direct, loop budget 3/8/600); two runs are still two
samples, and drew no conclusion on the default (then `off`).

History: earlier on 2026-12-18 a hand-driven scratch driver (since deleted)
ran the first ten `agent plan bench` requests in plan and step mode on the
same QEMU/HVF setup. It found that step mode with a model author never ended
`answered` (the work was right, the stop was `no-progress`: a clause
completion put an already-finished action back into the model's reply). That
defect is fixed (`agent_loop::last_round_clean`, commit 5de1624e); in the
`make agent-eval` run step mode ends `answered`. That driver's numbers are
superseded by the evidence file.

## Testing the bench

- Host: `loop_bench_tests` and the `plan_bench_corpus` tail tests in
  `tests/kernel_unit_tests.rs`; `tests/python/test_agent_eval.py` for the
  runner's parser.
- `make test-agent-loop` also covers the bench without a model (agent-origin
  refusal, rows, pass lines, a refused check, a held line cancelled once,
  `confirm`, a fault line that never fires leaving nothing armed, nesting,
  Ctrl-C replaced by `loop-cancel-after`, mode restored). The "pager" step is
  a RESTORE-ONLY check: paging is on again after the bench. It cannot fail if
  the pager guard is removed (bench output is captured in QEMU); the guard
  itself is NOT proven by that run either: the evidence is zero `--More--` in
  both logs with paging default-on (not read back), and the runner would have
  answered one, so the run is not a proof of the guard.

## Not tested (evaluation)

The board; a remote author; the planner (0.5B) or coder slot as author;
state-changing tasks outside `make test-agent-loop`; a real Ctrl-C at a UART
during a bench; the fault-line skip on a build without `fault-injection`
(compiled, no scenario); the runner's live settings read-back against a
device; more than one sample per setting.
