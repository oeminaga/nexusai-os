# NXUI `set:` action: widget-to-widget wiring without Python

Date: 2026-11-28. Status: design, awaiting approval. Size: small change.

## Intent

GUI scripts are written by the local model (Qwen 1.5B, or the MoE when its
code is better). The model is fairly reliable at the NXUI document and
unreliable at the Python that follows it. Much of that Python only forwards
one widget's event to another widget. The `viewer3d` script is the example:
27 lines of document, then 30 lines of handlers that all end in
`app.set('view', ...)`.

Moving that wiring into the document gives the model less to write and gives
the device checker more to validate before anything runs.

## Goals

- A button, select, toggle, check or input can send text to another widget
  from the document alone.
- A viewer-style window needs no Python beyond `import ui`, `ui.load(...)`,
  `app.run()`.
- The gain is measured, not assumed: same requests, before and after, on
  Qwen 1.5B and on the MoE.

## Non-goals

- Grammar-constrained decoding (separate project).
- Expressions, conditions, several actions per widget, or chained actions.
- Changing template-first routing: a matching template still wins. (My call;
  the owner did not answer this.)

## Anti-goal

`on=` must not become a small programming language. One action, one target,
one piece of text.

## Approaches considered

1. **Declarative `set:` action in the document** (chosen by the owner). Small,
   checkable by the existing parser, removes the Python the model gets wrong.
2. Grammar-constrained NXUI decode. Strongest guarantee, larger work, and it
   pays off most once (1) has removed the Python. Follows later.
3. Model edits the nearest template. Helps "Describe a change" only; no help
   for requests far from every template.

## Design

### Syntax

```
on=set:<target-id>:<text>
```

- `<target-id>` is the id of another widget in the same document.
- `<text>` is what `app.set(target, text)` would receive. It runs to the end
  of the attribute value, so it may contain `:` and `=`. No spaces (attribute
  rule today); quote the value when the text needs one: `on="set:msg:Hello there"`.
- `{value}` inside `<text>` is replaced by the firing widget's current value
  (select option, toggle/check `on`/`off`, input text). It is the only
  placeholder.

```
button #left "<"        on=set:view:left
button "Reset"          on=set:view:reset
select #model "Model" options="cube,pyramid,sphere" on=set:view:model={value}
toggle #spin "Spin" value=on on=set:view:spin={value}
toggle #wire "Wireframe"     on=set:view:wire={value}
```

### view3d commands

So that toggles need no two-way mapping, `view3d` also accepts
`spin=on|off` and `wire=on|off` next to today's `spin`/`stop`/`wire`/`solid`.

### Behaviour

- Fires on the same event that would call the Python handler today.
- The effect is exactly `app.set(target, text)`; the target redraws as it
  does for a Python `set`.
- Setting the target does NOT fire the target's own handler. No chains, no
  loops.
- A widget with `on=set:` has no Python handler; `app.on(id)` for it is
  flagged by the script checker as never called.

### Validation (stable error codes, device parser and host mirror)

- unknown target id
- target is the widget itself
- empty text
- `{value}` on a widget that holds no value (a plain button)

### Where it lands

- `src/kernel/ui_markup.rs`: `Handler::Set { target, text }`, parse + rules.
- `src/kernel/ui_runtime.rs`: resolve `{value}`, apply through the existing
  set path (pure, host-tested).
- `src/kernel/ui_engine.rs`: both handler→action tables.
- `src/kernel/ui_view3d.rs` / runtime: `spin=`/`wire=` commands.
- `src/kernel/nxui_script.rs`: accept `set:`; flag dead `app.on` handlers.
- `tools/nxui_check.py` + `tests/fixtures/nxui/{valid,invalid}`: mirror.
- `.agents/nexusai/prompts/synthesis/gui_api.md`, `gui_example.md`: one rule
  line and one example. KV seed re-bake follows (`make gen-kv-seed-mac`).
- `assets/gui_templates/viewer3d.py`, `form3d.py`: use it (proof that it
  covers a real case).
- `docs/gui/nxui.md`, `docs/python_api/ui.md`.

### Tests and measurement

- Host: `tests/nxui_tests.rs` (parse, each error, `{value}` per widget kind,
  no handler re-fire).
- QEMU: `GUI_TEMPLATES_ONLY=viewer3d,form3d make test-gui-templates`.
- Model: `tools/local_synth_eval` on a fixed request list that includes
  wiring cases (viewer, a display driven by buttons, a label driven by a
  select), run before and after, Qwen 1.5B and MoE. Report passes per model.

## Left to the builder

Error code names, the exact prompt wording (kept as short as the current
rule line), and the wiring cases added to the eval list.

## Constraints

- `ui_runtime.rs`, `ui_engine.rs`, `nxui_script.rs` and both templates carry
  another session's uncommitted work (form save fixes). Build on top of it;
  commit only this change's hunks.
- Prompt wording is data under `.agents/nexusai/`, never a Rust literal.
- Board untested until the next flash.
