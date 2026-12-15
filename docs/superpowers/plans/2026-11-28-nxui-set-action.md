# NXUI `set:` Action Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let an NXUI widget drive another widget from the document (`on=set:<target>:<text>`), so model-written GUI scripts need no Python wiring, and measure the effect on Qwen 1.5B and the MoE.

**Architecture:** One new `Handler::Set` variant in the pure parser (`ui_markup.rs`), executed inside the pure runtime's `fire()` through the existing `App::set` (same shape as `Handler::Clear`: done in place, no `Action`). The Python host mirror and the fixtures follow the kernel; the synthesis prompt gets one rule line.

**Tech Stack:** Rust `no_std` kernel leaves + host tests (`tests/nxui_tests.rs`), Python mirror `tools/nxui_check.py`, prompt data under `.agents/nexusai/`, host eval `tools/local_synth_eval`.

**Spec:** `docs/superpowers/specs/2026-11-28-nxui-set-action-design.md`

## Global Constraints

- Work in the root checkout `/path/to/nexusai-os` on `main`. `ui_runtime.rs`, `ui_engine.rs`, `nxui_script.rs`, `gui_templates.rs`, `ui.py`, both docs and `tests/nxui_tests.rs` already hold another session's uncommitted hunks. Do not revert, reformat or "fix" them. **No commits in this plan**; the owner decides the commit at the end.
- One action, one target, one text. No expressions, no chains: a `set:` never fires the target's own handler.
- `{value}` is the only placeholder.
- Prompt wording lives in `.agents/nexusai/prompts/synthesis/`, never in Rust.
- Error codes are wire for the repair prompt and the Python mirror; use exactly: `bad-set`, `set-target`, `set-value`.
- Host tests run with `cargo test --locked --target host-tuple --test nxui_tests`.
- Template-first routing is unchanged.

## Review Focus

- `on=set:view:model={value}` where the text itself contains `:` or `=` → text is everything after the second `:`, unchanged. (Task 2 test)
- A `set:` whose target rejects the text at run time (e.g. `set:gauge1:abc`) → nothing changes, no panic, window stays usable. (Task 3 test)
- A toggle driving a toggle that itself has `on=set:` → the second action does not fire. (Task 3 test)
- `{value}` appearing twice, or text that is only `{value}` with an empty input → both replaced; empty result is passed through to `set`, whose error is dropped. (Task 3 test)
- The model writes `@app.on('left')` for a button that already has `on=set:` → the script checker names it so the repair prompt can delete it. (Task 4 test)

---

### Task 1: Baseline measurement (before any prompt change)

**Files:**
- Modify: `tools/local_synth_eval/run.py` (`TASKS`, line ~40)
- Create: `docs/evidence/2026-11-28-nxui-set-action-eval.md`

**Interfaces:**
- Produces: three new `TASKS` entries named `viewer3d`, `counter_display`, `select_label` (GUI flag `True`), reused in Task 5.

- [ ] **Step 1:** Add the three tasks to `TASKS`, same tuple shape as the neighbours:
  - `viewer3d`: "create a gui that shows a 3d cube with buttons to turn it left and right and a toggle for wireframe"
  - `counter_display`: "create a gui with a big label and three buttons Low, Medium and High that show the chosen level in the label"
  - `select_label`: "create a gui with a dropdown of colors red, green and blue and a label that shows the chosen color"
- [ ] **Step 2:** `python3 tools/local_synth_eval/run.py --selfcheck` → passes.
- [ ] **Step 3:** Baseline, Qwen 1.5B: `python3 tools/local_synth_eval/run.py --loop --json <scratchpad>/base-qwen.json`. Record pass count and per-task result.
- [ ] **Step 4:** Baseline, MoE: same with `--model <OLMoE GGUF>` (the F16/Q4 GGUF fetched by `make download-olmoe`; find its path in the Makefile) → `<scratchpad>/base-moe.json`. If llama-cpp cannot load it or the file is absent, record that and continue; do not download multi-GiB files without asking the owner.
- [ ] **Step 5:** Write both tables to the evidence file under "Before".

### Task 2: Parser, validation, host mirror, fixtures

**Files:**
- Modify: `src/kernel/ui_markup.rs` (`Handler` at ~1148, `parse_handler` at ~1178, the document-level pass that owns `dup-id`)
- Modify: `tools/nxui_check.py` (`parse_handler` at ~450 and its document-level checks)
- Create: `tests/fixtures/nxui/valid/set_action.nxui`, `tests/fixtures/nxui/invalid/set_unknown_target.nxui`, `set_self_target.nxui`, `set_empty_text.nxui`, `set_value_on_button.nxui`
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Produces: `Handler::Set { target: &'a str, text: &'a str }` (enum stays `Copy`).

- [ ] **Step 1: Failing tests** in `tests/nxui_tests.rs` (use the file's existing parse helper):

```rust
#[test]
fn set_action_parses_target_and_text() {
    let doc = parse_ok("window \"V\"\n  view3d #view h=200\n  select #model \"Model\" options=\"cube,torus\" on=set:view:model={value}\n  button #left \"<\" on=set:view:left\n");
    let i = doc.find("model").unwrap();
    assert_eq!(doc.handler(i), Some(Handler::Set { target: "view", text: "model={value}" }));
    let b = doc.find("left").unwrap();
    assert_eq!(doc.handler(b), Some(Handler::Set { target: "view", text: "left" }));
}

#[test]
fn set_action_errors() {
    assert_eq!(parse_err_code("window \"V\"\n  button #a \"A\" on=set:nope:x\n"), "set-target");
    assert_eq!(parse_err_code("window \"V\"\n  button #a \"A\" on=set:a:x\n"), "set-target");
    assert_eq!(parse_err_code("window \"V\"\n  label #l \"x\"\n  button #a \"A\" on=set:l:\n"), "bad-set");
    assert_eq!(parse_err_code("window \"V\"\n  label #l \"x\"\n  button #a \"A\" on=set::x\n"), "bad-set");
    assert_eq!(parse_err_code("window \"V\"\n  label #l \"x\"\n  button #a \"A\" on=set:l:{value}\n"), "set-value");
}
```

  (`parse_ok` / `parse_err_code` stand for whatever helpers the file already uses; reuse them, add none.)
- [ ] **Step 2:** Run → FAIL (no `Handler::Set`).
- [ ] **Step 3:** In `parse_handler`: a `set:` prefix splits once more on the first `:`; target must match the existing id rule and text must be non-empty, else `bad-set`. Check `set:` before the Python-ident fallback.
- [ ] **Step 4:** In the document-level pass (after all ids are known): target must exist and differ from the widget's own id → `set-target`; `{value}` in text on a `Kind::Button` → `set-value`. Report at the widget's line. A forward reference (target defined later in the document) is valid.
- [ ] **Step 5:** Fix every exhaustive `match` on `Handler` the compiler now flags outside Task 3's files by treating `Set` like `Clear`. (`ui_runtime::fire` and `ui_engine::press_action` get their real arm in Task 3; a `None` arm is enough here.)
- [ ] **Step 6:** Mirror both rules in `tools/nxui_check.py` (`parse_handler` returns `("set", "<target>:<text>")`; same three codes).
- [ ] **Step 7:** Add the fixtures (valid: the viewer document from the spec; each invalid file carries the expected code the way its neighbours do).
- [ ] **Step 8:** Run `cargo test --locked --target host-tuple --test nxui_tests` and the mirror's fixture check (the command the existing fixture test or `make` target uses for `nxui_check.py`) → PASS, including `fixture_corpus_matches_expectations` and `render_round_trips_every_valid_fixture`.

### Task 3: Runtime behaviour and view3d commands

**Files:**
- Modify: `src/kernel/ui_runtime.rs` (`fire` at ~389, `view3d_command` at ~645)
- Modify: `src/kernel/ui_engine.rs` (`press_action` at ~4116)
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Consumes: `Handler::Set { target, text }`; `App::set(&mut self, id: &str, value: &str) -> Result<(), &'static str>`; `App::value_at(&self, idx: usize) -> String`.
- Produces: `view3d` commands `spin=on`, `spin=off`, `wire=on`, `wire=off`.

- [ ] **Step 1: Failing tests** (drive with the file's existing click/key helpers and `app.get`):
  - `set_action_button_updates_label`: `button "Low" on=set:out:Low` + `label #out "-"`; click → `app.get("out") == Some("Low")`, `feed` returned no `Action`.
  - `set_action_value_placeholder`: select with `on=set:out:{value}` → after choosing `green`, label is `green`; toggle with `on=set:out:t={value}` → `t=on` then `t=off`; `on=set:out:{value}/{value}` on a select → `green/green`.
  - `set_action_does_not_chain`: toggle `#a on=set:b:on`, toggle `#b on=set:out:fired`, label `#out "-"` → toggling `a` turns `b` on and `out` stays `-`.
  - `set_action_bad_runtime_value_is_ignored`: `button on=set:g:abc` targeting a `gauge #g` → click returns no action, gauge value unchanged, a second click still works.
  - `view3d_spin_wire_value_commands`: `app.set("view","spin=off")`, `"spin=on"`, `"wire=on"`, `"wire=off"` each `Ok` and change the state `app.view3d(idx)` reports; `"spin=maybe"` → `Err("bad-value")`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** `fire`: for `Set`, copy target and text out of the doc borrow, replace every `{value}` with `self.value_at(idx)`, call `self.set(&target, &text)`, drop the `Result`, return `None`. No other handler runs.
- [ ] **Step 4:** `view3d_command`: map the four new commands onto the existing `spin`/`stop`/`wire`/`solid` arms.
- [ ] **Step 5:** `press_action`: `Handler::Set { .. } => None` with a comment matching the `Clear` note (the runtime executes it for its own widgets).
- [ ] **Step 6:** Check `ui_engine::set` (~778): if it does work beyond `App::set` that a view3d/label/list target needs for a redraw, make sure the runtime path marks the target dirty the same way; add a test if a gap is found.
- [ ] **Step 7:** Run the test crate → PASS.

### Task 4: Script checker, templates, prompt, docs

**Files:**
- Modify: `src/kernel/nxui_script.rs` (`wiring_problem` at ~285)
- Modify: `assets/gui_templates/viewer3d.py`, `assets/gui_templates/form3d.py`
- Modify: `.agents/nexusai/prompts/synthesis/gui_api.md` (lines 32–35), `gui_example.md` only if a one-line swap fits
- Modify: `docs/gui/nxui.md` (handler table at line 55), `docs/python_api/ui.md`
- Test: `tests/nxui_tests.rs` (or the crate that already tests `nxui_script`), `tools/qemu_harness/scenarios/gui_templates.py`

- [ ] **Step 1: Failing test** `set_widget_with_python_handler_is_named`: a script whose document has `button #left "<" on=set:view:left` and whose Python has `@app.on('left')` → `wiring_problem` text contains `'left'` and `on=set:` and tells the model to delete the function.
- [ ] **Step 2:** Implement in `wiring_problem`: collect ids of `Handler::Set` widgets; a defined `app.on` name equal to one of them is reported. Also add `on=set:<id>:<text>` to the existing "add it, or give that widget …" hint.
- [ ] **Step 3:** Rewrite `viewer3d.py` to the spec's document: every button/select/toggle uses `on=set:view:…`; the Python that remains is the `_M` model-slot validation, `app.set('model', _M)`, `app.set('view', 'model=' + _M)` and `app.run()`. Keep the header comment. In `form3d.py` replace only handlers that are pure `app.set(<id>, <constant or own value>)`; leave the other session's hunks alone.
- [ ] **Step 4:** Prompt, `gui_api.md`: extend the `on=` line with `set:<id>:<text>` ("send text to another widget, `{value}` = this widget's value, no Python needed") and change the view3d line's hint from `app.set('view', cmd)` to `button "<" on=set:view:left`, listing `spin=on|off`, `wire=on|off`. Net growth ≤ 2 lines (the README's budget warning: added prompt text costs script budget).
- [ ] **Step 5:** `python3 tools/local_synth_eval/run.py --selfcheck` and `make lint-agentic` → pass.
- [ ] **Step 6:** Docs: add the `set:<id>:<text>` row and a short "Wiring without Python" example to `docs/gui/nxui.md`; one paragraph in `docs/python_api/ui.md`; the two view3d commands where the command list is documented.
- [ ] **Step 7:** Host tests: `cargo test --locked --target host-tuple --tests` → PASS (the 6 known-red tests in memory `main-has-4-failing-planner-prompt-tests` aside; list any other failure).
- [ ] **Step 8:** QEMU: `GUI_TEMPLATES_ONLY=viewer3d,form3d make test-gui-templates` → PASS. If the scenario clicks a viewer button, assert the view changed; if it does not, add one click on `<` and one toggle of Wireframe.

### Task 5: After-measurement and report

**Files:**
- Modify: `docs/evidence/2026-11-28-nxui-set-action-eval.md`
- Modify: `AGENTS.md` (NXUI paragraph: one sentence on `on=set:`)

- [ ] **Step 1:** Re-run Task 1 Steps 3–4 unchanged → `after-qwen.json`, `after-moe.json`.
- [ ] **Step 2:** Evidence file "After": per-task before/after for each model, how many passing scripts used `on=set:`, and the line count of the Python part before/after for the three wiring tasks. State plainly if the result is flat or worse.
- [ ] **Step 3:** If after < before on any model for the non-wiring tasks, stop and report to the owner before touching the prompt again (one re-wording attempt at most, re-measured with `--loop`).
- [ ] **Step 4:** Report to the owner: results, the list of this plan's files/hunks for the commit, and the two follow-ups: KV seed re-bake (`make gen-kv-seed-mac`, ~25 min; the image build refuses the stale seed) and board verification.
