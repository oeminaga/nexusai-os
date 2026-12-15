# NXUI `on=set:` — local model eval, before and after

Date: 2026-11-28. Host only (`tools/local_synth_eval/run.py --loop --ctx 3072`, llama.cpp Q4_0, greedy, 3-attempt repair loop). No board run.
Models: Qwen2.5-1.5B-Instruct Q4_0 and OLMoE-1B-7B-0924-Instruct Q4_0. llama.cpp numerics differ from the kernel's, so counts are indicative.

**Result: no measurable gain.** The language feature works (host tests, QEMU templates); teaching it to the models through the prompt did not raise the pass count.

- Before: prompt at HEAD 804bee17 (no `set:`).
- Run 1: `set:` explained in prose on the `on=` line and the view3d line (+282 bytes).
- Run 2: `set:` as copyable widget lines (+337 bytes vs before), `set-target` repair hint added, eval gate mirrors the kernel hints.

A PASS means the script passed the gates, not that it is the right app: the baseline `visitor` PASS calls `ev.get(...)`, which does not exist, and draws no barcode.

## Qwen 1.5B

| task | before | run 1 | run 2 | run 2 wrote `on=set:` | run 2 last problem |
|---|---|---|---|---|---|
| notes | pass | pass | pass |  |  |
| counter | fail | fail | fail | yes | gate: NXUI document invalid: line 4: bad-token: on=set:count:(value |
| todo | pass | pass | fail | yes | gate: NXUI document invalid: line 4: bad-token: on=set:todo:"New |
| clock | fail | fail | fail |  | gate: NXUI document invalid: line 2: bad-token: #id="ms" |
| fw | fail | fail | fail |  | gate: NXUI document invalid: line 2: bad-token: value=_firewall.is_enabled() |
| status | pass | pass | pass |  |  |
| network | pass | pass | pass |  |  |
| vitals | fail | fail | fail | yes | gate: NXUI document invalid: line 13: bad-token: ({value} |
| visitor | pass | fail | pass |  |  |
| viewer3d | fail | fail | fail |  | gate: 'Wireframe' calls Python handler 'wireframe' but the script has no @app.on('wirefram |
| counter_display | fail | fail | fail | yes | gate: NXUI document invalid: line 4: bad-token: on=set:level:"low" |
| select_label | fail | fail | fail | yes | gate: NXUI document invalid: line 3: set-target: out (on=set:<id>:<text> needs another wid |
| squares | pass | pass | pass |  |  |
| ip | pass | pass | pass |  |  |

Total: 7/14 before, 6/14 run 1, 6/14 run 2. Wiring tasks (viewer3d, counter_display, select_label): 0/3 in every run.

## OLMoE

| task | before | run 1 | run 2 | run 2 wrote `on=set:` | run 2 last problem |
|---|---|---|---|---|---|
| notes | fail | fail | fail |  | gate: NXUI document invalid: line 1: unknown-type: import |
| counter | fail | fail | fail |  | gate: load the window inline as `app = ui.load('''<NXUI document>''')` |
| todo | fail | fail | fail |  | gate: NXUI document invalid: line 1: unknown-type: ` |
| clock | fail | fail | fail |  | gate: load the window inline as `app = ui.load('''<NXUI document>''')` |
| fw | fail | fail | fail | yes | gate: load the window inline as `app = ui.load('''<NXUI document>''')` |
| status | fail | pass | fail |  | SyntaxError: line 1: unterminated string literal (detected at line 1) |
| network | fail | fail | fail |  | gate: NXUI document invalid: line 2: unknown-attr: rows |
| vitals | fail | fail | fail | yes | gate: load the window inline as `app = ui.load('''<NXUI document>''')` |
| visitor | fail | fail | fail |  | gate: module `qrcode` does not exist on this device; draw it with the NXUI `barcode` widge |
| viewer3d | fail | fail | fail |  | gate: load the window inline as `app = ui.load('''<NXUI document>''')` |
| counter_display | fail | fail | fail |  | gate: handler 'refresh' is never called (widgets call: none) |
| select_label | fail | fail | fail |  | gate: NXUI document invalid: line 2: unknown-type: dropdown |
| squares | pass | pass | pass |  |  |
| ip | pass | pass | pass |  |  |

Total: 2/14 before, 3/14 run 1, 2/14 run 2. Wiring tasks (viewer3d, counter_display, select_label): 0/3 in every run.

## What the failures show

- Both models pick `on=set:` up from the prompt (Qwen used it in 5 of 12 GUI tasks in run 2), so the form is learnable.
- Qwen's wiring failures in run 2 are near misses a mechanical pass could repair: quotes inside the text (`on=set:level:"low"`), a target id copied from the prompt (`out`) with no such widget, a leftover `@app.on('set:<id>:<text>')` function.
- It also over-applies the form where it does not belong (`todo`, `counter`, `vitals`), which cost `todo` in run 2.
- OLMoE mostly fails before NXUI matters: prose around the code, markdown fences, invented widget types. It is not a better code writer than Qwen 1.5B on this prompt (2/14 vs 6-7/14).
- One-task swings (visitor, todo, status) between runs are the noise floor of this 14-task list.

## Outcome

Owner decision 2026-11-28: keep the language feature, revert the prompt to the "before" text. The templates use `on=set:`; the models are not told about it. The three wiring tasks stay in the eval list.

## Not done

- No third wording (the plan allowed one re-wording).
- No `normalize` repair of the near misses, no grammar-constrained decode.
