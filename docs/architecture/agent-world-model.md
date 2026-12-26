# Agent world model

What the device knows about its own state, what each agent tool needs and
changes, and what is checked with that before and after a plan runs. It judges
the agent's steps. It does not judge patients, and nothing in the alarm path
reads it.

QEMU-tested only. No fact, row or estimate has been seen on a board. How it was
built and why: [notes](../development/world-model-notes.md).

## Parts

| Part | Where | Kind |
|---|---|---|
| Facts (vocabulary) | `.agents/nexusai/world/facts.json` | data |
| What a tool needs and changes | `preconditions` / `effects` in `.agents/nexusai/tools/*.json` | data |
| Success rates and the "ask" threshold | `.agents/nexusai/world/thresholds.json` | data, written by `tools/world_calibrate.py` |
| Vocabulary and snapshot | `src/kernel/world_fact.rs` | pure |
| Simulation of a plan | `src/kernel/world_sim.rs` | pure |
| Predicted against observed | `src/kernel/world_diff.rs` | pure |
| Success estimate | `src/kernel/world_stats.rs` | pure |
| Transition row | `src/kernel/world_features.rs` | pure |
| Fact sources, console verb, audit | `src/kernel/world_state.rs` | glue |

## What happens on a plan

1. A snapshot of the facts is taken. A fact whose source cannot be read at
   that moment is `unknown`.
2. The plan is simulated step by step. Each step is `ok`, `ok (relies on an
   eventual effect)`, `FAIL`, `unchecked` (it needs an unknown fact) or `no
   model` (an operator's own tool that declares nothing).
3. A step the autonomy level refuses is a `FAIL` too: `FAIL needs autonomy
   staged (now off)`. This is the tier table itself, not a prediction, so the
   operator reads it before the plan starts and not half-way through.
4. A step marked `irreversible`, or one that fails more often than it works,
   holds the plan until the operator types `yes`. The lines before the prompt
   name the tool; `world: hold: in full: <command>` shows what it will run. A
   `yes` that comes from the agent is refused.
5. After the run the declared effects are compared with a new snapshot. An
   effect that did not happen is a `drift`. An effect declared `eventually` is
   looked at again when its window (10 s) ends.

A plan in which every step is `ok` prints nothing.

`FAIL` is advice unless the operator turns `agent world enforce on` (kept in
RAM, off at boot). Then a plan with a `FAIL` is refused before its first step.
**The success estimate can only ask. It can never refuse a plan.**

## Declaring a tool

```json
"preconditions": ["llm.selected = true"],
"effects": [{"do": "set llm.slot(primary).loaded = true", "when": "eventually"}]
```

| Effect | Meaning |
|---|---|
| `set <fact> = <value>` | the fact has this value afterwards |
| `clear <fact>` | false afterwards (a fact that is not yes/no: unknown) |
| `incr <fact> <n>` | the count grows by n |
| `touch <fact>` | the tool may change it; unknown afterwards |
| `"effects": []` | the tool changes no tracked fact |

Every shipped tool states its effects; a host test refuses one that does not.
One exception is known: `vitals_sim` also changes the source of the bed named in
its argument, and an effect cannot depend on an argument.
`tools/world_sam_lint.py` compares the statements with logged runs: `WM07` = a
success contradicts a precondition or an effect, `WM08` = a success changed a
fact the tool does not name.

State a precondition only when the tool cannot work without it. If it depends
on the argument, leave it out: a wrong `FAIL` costs more trust than a missing
one.

## The success estimate

Counts per tool, smoothed as `(ok + 1) / (n + 2)`. Per kind of argument
(`none`, `number`, `path`, `word`, `text`) the counts start from the tool's own
rate `p`: `(ok + 2p) / (n + 2)`, so a kind seen only a few times stays close to
the tool. On the device this boot's outcomes are added, but never
weigh more than the shipped counts, and they are gone at the next boot.

Only steps that ran are counted. A refusal by the autonomy level, a failure a
precondition had predicted and a typed `agent workflow run` (it only queues) are
left out, on the host and on the device. `llm_verify` and `net_reach` are
excluded from the shipped file.
Before 2026-12-24 they were counted, and the shipped file said that `llm open`
almost never works, because the QEMU guest that produced the data has no model.

No trained model ships. LightGBM was the planned one; measured on steps that
ran, it gives no gain worth shipping a model for
(`docs/evidence/2026-12-24-agent-world-model-lightgbm.md`).

Changing the file: collect rows (`make world-corpus`), run
`tools/world_calibrate.py <logs> --write`, review the diff, ship it in a signed
image. The device never rewrites it.

## What is not checked

`agent skill run` and `agent workflow run` start a stored list of steps without
the plan check: no `FAIL` line, no hold for an irreversible step, no
`WORLD_CHECK` row. The autonomy level and the package policy still apply.
No shipped tool is irreversible.

## Records

- `WORLD_CHECK` audit rows (action 41), one per decision: `world/run`,
  `world/hold`, `world/confirm`, `world/cancel`, `world/refuse`,
  `world/drift`.
- A log row (`log show event`) names the tools and ends in the verdicts and the
  audit row's hash, `reason=kf-b904bc95`. One letter per step:
  `k` ok, `p` pending, `f` fail, `u` unchecked, `n` no model, `d` denied. Tools
  stand in run order. The name field holds 64 characters: a long plan loses its
  last names there, never a letter.
- `/var/log/world_transitions.log`: one row per tool run with the facts before
  and after. Two files of at most 32 MiB. `agent world log off` stops it until
  the next boot; `agent world export rows` prints it.

None of them holds an argument, a request, a file name or a measured value.
`vitals.source(<bed>)` says where a bed's values come from (`sim`, `sensor-unverified`,
`device`), never a value or a patient.

## Medical device behaviour

A recorder of its own shows how the OS behaves while medical devices connect,
send and go silent. It is off at boot. The operator switches it on for a
measurement, and a restart ends it.

| Command | Effect |
|---|---|
| `agent world devices` | On or off, rows written and lost |
| `agent world devices on` / `off` | Start / stop (operator only, audited `world/devices`) |
| `agent world devices export` | Print the rows (operator only) |

Once a second it looks at the bedside sensor, the source of each bed's values,
the safety link, the HL7, DICOM and 11073 listeners (state, open connections,
items received), the camera, the network link, the longest pause of the service
loop, the heap and the free space. It writes a row when a state changes, and at
least every 60 s. The list is `assets/world/device_facts.json`.

Rows go to `/var/log/world_devices.log` (two files of at most 8 MiB). They hold
states and counts: no measured value, patient, message, peer name or clock time.
Counts over time still show how busy a ward was, so treat an exported log as
confidential.

On the host:

```bash
python3 tools/device_model.py build  export.txt --out model.json
python3 tools/device_model.py report model.json
python3 tools/device_model.py check  model.json new-export.txt
```

`check` exits 1 when the new log shows a change or a state the model has not
seen, or a pause more than twice its longest. Nothing on the device reads this
model.

Limits:
- A connection shorter than a second can fall between two looks. Its items are
  still counted, its `connected` state may be missing.
- An HL7 message a script took is not counted.
- FHIR clients, USB and Bluetooth devices are not recorded.
- Up to 10 s of rows are lost at a power cut.

## Console

`agent world [show|facts|check <tool>...|run <request>|enforce [on|off]|log [on|off]|prompt [on|off]|export [rows]|devices [on|off|export]]`

`enforce`, `log`, `prompt` and `devices` can be changed by the operator only.

## Tests

`cargo test --target host-tuple --test world_model_tests`, `make
test-agent-world`, `make test-agent-world-run`, `make lint-world-sam`, and the
agent-origin `yes` in `make test-agent-loop`. Device rows: `make
test-world-devices` (emulated sensor), `make test-world-devices-medical` (HL7,
DICOM and 11073 clients over mTLS), `tests/python/test_device_model.py`.
