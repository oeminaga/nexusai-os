# NXUI — declarative GUI language + engine (design, 2026-11-03)

Status: DRAFT, awaiting operator approval.
Supersedes the Python-skeleton form of `kernel::gui_templates` (2026-10-28):
templates become NXUI documents, not `MicroPython` source.

## 1. Goal

Operator request (2026-11-03): expand the GUI templates so they can be edited
and adjusted to the user's request; build a XAML/YAML/JSON-style language for
the GUI that helps construction and is connected to Python; a GUI *engine* is
the right shape. Scope chosen: more adjustable slots, templates editable as
data, more templates, and "tweak the last GUI" follow-ups.

Two problems this solves at once:

1. **Small-model reliability.** Today a GUI request is either one of 16 fixed
   Python skeletons or free Python synthesis, where the 1.5B drops a different
   `_gui` contract item on each repair (2026-10-29/30 board). A declarative
   document is validated structurally; there is no contract to forget.
2. **No-hardcoding rule.** The 16 skeletons are Rust literals in
   `gui_templates.rs` — the one remaining place GUI content is authored in Rust.

## 2. Syntax choice — measured, not guessed

Operator directive: "decide which requires the least token volume". The same
two UIs (a 3-field vitals form with Save/Cancel and a status line; a 4-button
menu) were encoded in each candidate and tokenized with the deployed Qwen2.5
tokenizer (`qwen2.5-0.5b-instruct-q4_0.gguf` vocab, 2026-11-03):

| syntax                                | tokens | vs JSON |
|---------------------------------------|-------:|--------:|
| JSON, nested objects                  |    141 |       — |
| JSON, compact `["type",{..},...]`     |    151 |    +7 % |
| YAML                                  |    155 |   +10 % |
| XAML/XML                              |    116 |   −18 % |
| indentation DSL, explicit ids         |     83 |   −41 % |
| **indentation DSL, ids from text**    | **67** | **−52 %** |

Decision: an **indentation DSL** (QML/Pug family — an established form, not a
bespoke trick). Fewer tokens means a shorter gate/synthesis prompt (smaller KV
prefix, faster cold warm under M=1 prefill) and fewer decode steps per GUI.

## 3. The language

```
window "Vitals" accent=green
  input "Pulse" kind=number
  input #temp "Temperature"
  select #unit "Unit" options="C,F"
  row
    button "Save" on=save
    button "Cancel" on=quit
  label #status
```

Grammar (line-oriented, UTF-8, LF):

```
doc     := line*
line    := INDENT node | INDENT '//' comment | blank
INDENT  := 2 spaces per level; a child is exactly one level deeper
node    := TYPE ('#' ID)? STRING? (KEY '=' VALUE)*
STRING  := '"' (any byte except '"', '\', control; '\"' and '\\' escapes) '"'
VALUE   := STRING | WORD          WORD := [A-Za-z0-9_.:/+-]+
ID      := [a-z][a-z0-9_]{0,23}
```

Rules:
- Exactly one root, `window`.
- `#id` is optional. When it is missing, the id is the slug of the STRING
  (`"Save"` → `save`). Ids must be unique; a duplicate is a validation error.
- The STRING is the widget's primary text (title, label, caption).
- `on=` names a handler. It defaults to the id for buttons, toggles and
  selects. A few handler names are built in actions (`quit`, `clear`,
  `save:<path>`, `append:<path>`), so the commonest apps need no Python.
- Theme tokens only (`accent=blue|green|red|amber|gray`, `size=s|m|l`). There
  are no raw colors, which keeps documents theme-safe and short.
- Template placeholders: `{{slot}}` may stand in for any STRING or VALUE.

Widget set (v1):
- Containers: `window`, `col` (the implicit layout of `window`), `row`,
  `grid cols=N`, `panel "Title"`, `scroll`.
- Leaves: `label`, `heading`, `input` (`kind=text|number|password`,
  `max=`), `textarea`, `button`, `toggle`, `check`, `select options=`,
  `list` (bound to a value or `src=<path>`), `progress`, `gauge`/`metric`
  (`unit=`, `min=`, `max=`, `warn=`), `table cols=`, `clock`, `timer`,
  `spacer`, `canvas` (a Python-drawn region; see §4).

Limits: 16 KiB of source, 128 nodes, depth 8, 64-byte STRINGs (512 bytes for
`textarea`). Every limit fails validation with a line-numbered reason.

## 4. Engine — "both" (operator answer)

One parser and validator, two renderers:

```
 .nxui text ──► ui_markup.rs (pure: parse + validate → node tree)
                    │
                    ▼
               ui_layout.rs (pure: measure + layout → rects)
                    │
        ┌───────────┴──────────────┐
        ▼                          ▼
  native runtime (Rust,       ui.py renderer (Python,
  primary): draw via wm.rs,   reference/fallback): draws
  focus/TAB/keys/clicks/      the same rects with _gui
  scroll; Python sees only    primitives; hosts `canvas`
  event tuples                widgets and custom widgets
```

- **Native runtime** (`kernel::ui_runtime`): owns widget state (input
  buffers, toggles, focus, scroll) in Rust and redraws dirty rects with the
  existing partial-redraw machinery. The GUI loop allocates nothing in
  MicroPython per frame, so it is outside the EC=0x25 GC-corruption class that
  got `gui.App` banned.
- **Python renderer** (`micropython_port/ui.py`): it consumes the native
  parser's output through `_gui.ui_parse`, so there is no second parser to
  drift. It is the fallback when a document needs custom drawing (`canvas`)
  and the reference used for differential tests.
- **Python binding** (the same `ui.py`), identical for both renderers:

  ```python
  import ui
  app = ui.load(open('/var/vitals.nxui').read())   # or ui.load_template('form', title='Vitals')
  @app.on('save')
  def save(ev):
      app.set('status', 'Saved ' + app.get('pulse'))
  app.run()            # native renderer unless ui.load(..., renderer='python')
  ```

  Natives: `_gui.ui_load(src) -> handle`, `ui_poll(h) -> (event, id) | None`,
  `ui_get(h, id)`, `ui_set(h, id, value)`, `ui_close(h)`, `ui_parse(src)`.

**Refinement (phase 2, 2026-11-03):** "two renderers" means one behaviour
and two looks. `ui_runtime.rs` is the single state machine (focus, input,
actions, get/set). `ui_engine.rs` draws it natively by default. With
`ui.load(..., renderer='python')`, `ui.py` draws the same state with `_gui`
primitives (`App.draw_widget` can be overridden to restyle). Behaviour
written twice would drift, so only the drawing exists twice.

## 5. Templates as data

- `.agents/nexusai/gui_templates/<name>.nxui`, with SKILL.md-style
  frontmatter (the existing `frontmatter.rs` YAML subset) holding `summary`,
  `keywords` (routing), `requires` (e.g. `fs_path`), and `slots` (name, kind,
  max, default). The body is NXUI with `{{slot}}` placeholders. An optional
  `<name>.py` holds handlers for templates that need logic (calculator,
  stopwatch).
- Seeded to `/etc/agentic/gui_templates/` like tools and skills: seed markers,
  operator edits kept, tombstones on removal. New verbs are
  `agent gui list|show|add|rm`, each audited as an `agentic/*` CONFIG_CHANGE
  (SOC 2 CC8.1, ISO 27001 A.8.32).
- The gate's `{{gui_templates}}` catalog is rendered from this registry. The
  hand-maintained `gui_templates.md` and its pin test go away.
- Adjustability: each template exposes more slots (accent, size, up to 8
  rows/buttons/fields, counter min/max/step, units, thresholds). A slot's
  `kind` reuses today's validators (`TextLine`, `FsPath`, `Count`,
  `LabelList`, `IntervalMs`) plus `Choice` (a theme token) and `Number`.
- New templates (all data): checklist/todo, vitals/gauge readout, countdown
  timer, log tail, chooser/radio list, PIN keypad, table view.
- Trust: validated NXUI is data, not code. Templates without a `.py` need no
  trust-by-recomputation at all. With a `.py`, the handlers come from the
  audited registry, and the console security scan still runs on them.

## 6. LLM path and "tweak the last GUI"

- The gate keeps choosing `template` vs `none`. On `none`, the model now
  writes **NXUI** (plus optional handlers) instead of a full Python script.
  Decoding can be grammar-constrained the way `plan_grammar` constrains the
  planner: the token mask allows only valid widget types, keys and indentation.
  Validation is the safety boundary. A document that fails validation goes to
  the repair loop with a line-numbered reason the model can act on.
- Each GUI the console renders is kept as `/var/gui/last.nxui` (the `/var` rw
  ACL root). A follow-up such as "make the title Vitals and add a Reset
  button" re-renders the same template with only the changed slots. For a
  model-written document, the model sees the previous document and returns
  the edited one.

## 7. Rollout (each phase shippable)

1. **Language core** — `ui_markup.rs` and `ui_layout.rs` (pure leaves, host
   tests in `tests/kernel_unit_tests.rs`), plus a `tools/nxui_check.py` linter
   that `build_agentic_bundle.py` uses to validate seeded documents.
2. **Engines** — native runtime and `_gui.ui_*` natives, `ui.py` binding and
   Python renderer, `docs/python_api/ui.md`, and a QEMU scenario
   (`make test-nxui`) that drives a form via injected keys and checks the
   saved file.
3. **Templates to data** — port the 16 to `.nxui` (+ `.py` where needed),
   the registry loader, `agent gui ...` verbs, and catalog rendering. Keeps
   the routing behavior that `gui_templates_tests` pins today. The
   `text_logger` ≡ `CONSOLE_GUI_NATIVE_TEXT_APP` invariant is retired with
   the operator's sign-off, because the console default app becomes the
   rendered `text_logger` template.
4. **Expansion** — extra slots, the new templates, NXUI emission in the
   synthesis/gate prompts (grammar-constrained), and `/var/gui/last.nxui`
   tweaks.

Phases 3–4 change the gate/synthesis prompts, so re-run `make gen-kv-seed-mac`
afterwards; the image build refuses a stale seed.

## 8. Non-goals (v1)

Animations beyond progress/timer ticks, multi-window documents, data binding
expressions (`{{a + b}}`), and loading remote documents.

## 9. Coordination

`cli.rs`, `editor.rs` and `tests/kernel_unit_tests.rs` carry another
session's uncommitted work (2026-11-03). Phases 1–2 add new files and touch
`cli.rs` only at the GUI dispatch points. Work happens on a branch in a
worktree, and only this work's hunks are committed.
