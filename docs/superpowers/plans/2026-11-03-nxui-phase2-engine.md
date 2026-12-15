# NXUI Phase 2 — Engine, Python Binding, QEMU Test — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A running NXUI app on the device. A Python script calls `ui.load(src)`, registers handlers and calls `app.run()`. The engine handles focus, typing, clicks and the built-in actions natively, and Python receives only handler events.

**Architecture:** "Both" engines (spec §4) is realized as **one native state machine with two draw backends**:
- `ui_runtime.rs` (pure, host-tested) owns widget state, focus, input handling and actions.
- `ui_engine.rs` (kernel glue) keeps the app handles, feeds input from the existing `_gui` key/mouse paths, executes `save:`/`append:` through the same gates as `_os.write_text`, and draws natively.
- With `renderer='python'`, the engine skips drawing and `ui.py` draws the dirty widgets itself with `_gui` primitives.

So the behaviour is one implementation, and the look is replaceable from Python. `canvas` widgets are always drawn by Python, in either mode.

**Tech Stack:** Rust `no_std` + alloc (host tests with std), MicroPython C port (`nexusai_mp.c`), MicroPython (`ui.py`), the Python QEMU harness with a standard QEMU `-qmp` socket for keyboard injection.

**Spec:** `docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md` (§4; this plan's Architecture paragraph refines §4's "two renderers" — Task 1 records the refinement in the spec).

## Global Constraints

- Branch `feat/nxui-engine` in worktree `/path/to/OS-nxui2`. Never edit `cli.rs`, `editor.rs`, `tests/kernel_unit_tests.rs`, `Makefile` hunks outside the new target, or `README.md` (another session holds uncommitted work there).
- In `src/kernel/python.rs`, the ONLY change allowed is `mod mp_ffi` → `pub(crate) mod mp_ffi`, so the engine can call the existing draw/input/fs FFIs from Rust.
- `ui_runtime.rs`: pure leaf like `ui_markup.rs` (alloc only; depends only on `super::ui_markup` / `super::ui_layout`); no panics on any input sequence; mounted in `tests/nxui_tests.rs`.
- `ui_engine.rs` and `ui_ffi.rs` are `#[cfg(feature = "micropython")]` and registered in `src/kernel/mod.rs`.
- Set-1 scancodes (as in every `_gui` script):

  | key | code | key | code |
  |---|---|---|---|
  | ESC | 1 | BACKSPACE | 14 |
  | TAB | 15 | ENTER | 28 |
  | SPACE | 57 | UP | 72 |
  | LEFT | 75 | RIGHT | 77 |
  | DOWN | 80 | | |

- The Python loop must not allocate per idle frame: `_gui.ui_poll` returns `None` (no allocation) when nothing happened.
- Host verification: `cargo test --locked --target aarch64-apple-darwin --features host-unit-tests --test nxui_tests`. Kernel check: `cargo check --target aarch64-unknown-none` (default features include `micropython`) and `--no-default-features`.
- Commit trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Typing past `max=` or into `kind=number`.** Extra characters are ignored and never panic. A number input accepts only `0-9 - .`. *Test (Task 1):* `input_caps_and_number_filter`.
2. **`set()` from Python with hostile values.** Control bytes, over-cap text, an unknown id, a select value not in `options` and an out-of-range progress all return an error string; none panic or corrupt state. *Test (Task 1):* `set_rejects_bad_values`.
3. **Click outside every widget, or on a disabled area.** No action, no focus change, no panic. *Test (Task 1):* `click_on_nothing_is_inert`.
4. **Save to a path the FS ACL denies.** The Python script must find out, rather than have the failure swallowed silently. `save:` failure is delivered to Python as an `('error', id, 'save-failed')` poll event, and `ui.py` raises it as `OSError` unless an `error` handler is registered. *Test (Task 3):* `test_save_failure_surfaces`.
5. **Script exits or crashes without `close()`.** Handles must not leak forever. The handle table has 4 slots, and `ui_load` evicts the oldest when full. `ui.py` closes in `finally`. *Test (Task 1, pure part):* `slot_table_evicts_oldest`. *Test (Task 3):* `test_close_on_exception`.

---

### Task 1: Pure runtime state machine (`ui_runtime.rs`)

**Files:**
- Create: `src/kernel/ui_runtime.rs`
- Modify: `src/kernel/mod.rs` (`pub mod ui_runtime;`)
- Test: `tests/nxui_tests.rs` (mount `ui_runtime.rs` at crate root next to the other two)
- Modify: the spec §4, adding the "one state machine, two draw backends" refinement (3–5 lines)

**Interfaces:**
- Consumes: `ui_markup::{parse, Doc, Kind, Handler, list_items}`, `ui_layout::{layout, Layout, Metrics, Rect}`
- Produces:
  - Input type:
    ```rust
    pub enum Input { Key { code: u16, ch: Option<char> }, Press { x: i32, y: i32 }, Tick { now_ms: u32 } }
    ```
  - Action type:
    ```rust
    pub enum Action { Python { event: &'static str, id: String, handler: String }, Save(String), Append(String), Quit }
    ```
    `event` is one of `click | change | submit | done | draw`.
  - `pub struct App` (fields private) with these methods:

    | method | returns |
    |---|---|
    | `App::new(doc: Doc, layout: Layout)` | `App` |
    | `feed(&mut self, input: Input)` | `Vec<Action>` |
    | `get(&self, id: &str)` | `Option<String>` |
    | `set(&mut self, id: &str, value: &str)` | `Result<(), &'static str>` |
    | `focus(&self)` | `Option<usize>` |
    | `take_dirty(&mut self)` | `Vec<usize>` |
    | `value_at(&self, idx: usize)` | `String` |
    | `rows_at(&self, idx: usize)` | `&[String]` |
    | `is_on(&self, idx: usize)` | `bool` |
    | `doc(&self)` | `&Doc` |
    | `layout(&self)` | `&Layout` |
    | `record_json(&self)` | `String` |

    `set` errors are `"no-such-id" | "read-only" | "bad-value"`.
  - Handle table:
    ```rust
    pub struct Slots<T> { /* 4 slots, generation-tagged */ }
    // insert(&mut self, T) -> u32
    // get_mut(&mut self, h: u32) -> Option<&mut T>
    // remove(&mut self, h: u32) -> Option<T>
    ```
    A handle encodes `slot | generation << 8`, so a stale handle never reaches a reused slot. A full table evicts the oldest entry.

Behaviour (all pinned by the tests below):

- **Focus.**
  - Focusable kinds: `input textarea button toggle check select list`.
  - Initial focus is the first focusable widget.
  - TAB or DOWN moves to the next focusable (wrapping); UP moves to the previous.
- **Typing.**
  - A printable `ch` is appended to the focused `input`/`textarea` while its byte length stays ≤ `max` (default 64 for input, 512 for textarea).
  - `kind=number` accepts only `0-9`, `-`, `.`.
  - BACKSPACE removes the last char (char-safe).
  - ENTER in a textarea inserts `\n`.
  - ENTER in an input fires its `on=` with event `submit` when it has one; otherwise it moves focus to the next widget.
- **Activation.** ENTER or SPACE on a focused button/toggle/check/select activates it, and so does a `Press` inside its rect.
  - A button fires its handler with event `click`.
  - A toggle/check flips, then fires `change`.
  - A select advances to the next option (wrapping); LEFT goes back. It then fires `change`.
- **Press.** Hit-test the deepest focusable widget whose rect contains the point. Focus it; activate it if it is one of the activatable kinds. A press on no widget does nothing.
- **ESC.** `Action::Quit`.
- **Handler resolution** goes through `Doc::handler`:

  | handler | result |
  |---|---|
  | `Quit` | `Action::Quit` |
  | `Clear` | reset inputs/textarea/toggle/check/select to their initial `value=` (or empty/off/first option), mark dirty, no Action |
  | `Save(p)` | `Action::Save(p)` |
  | `Append(p)` | `Action::Append(p)` |
  | `Python(h)` | `Action::Python { event, id, handler: h }` |
- **Tick.**
  - The first Tick sets the time baseline.
  - A `clock` is dirty when its displayed second changes; it shows uptime as `H:MM:SS`.
  - A `timer` counts down from `seconds`. It fires `done` exactly once at 0, and `value_at` shows `M:SS`.
- **Canvas.** Every canvas emits `Action::Python { event: "draw", .. }` on the first `feed` call after `new`, and again after `set(canvas_id, …)` (any value; it means "redraw me").
- **`record_json`.** One JSON object of `id → string` for value-bearing widgets with ids (`input`, `textarea`, `toggle`/`check` → `"on"`/`"off"`, `select` → option text), in document order. Escape `"` `\` and `\n` (`\\n`); other control characters never enter state.
- **`get`.**
  - `input`/`textarea` → its text.
  - `label`/`heading`/`button` → its text.
  - `toggle`/`check` → `on`/`off`.
  - `select` → the current option.
  - `progress`/`gauge`/`metric` → its integer value.
  - `timer` → remaining seconds.
  - `list` → its rows joined with `\n`.
- **`set`** uses the same domains as the markup validators.
  - Text is ≤ 64 bytes with no control bytes, except textarea (≤ `max`, `\n` allowed).
  - `list` takes rows separated by `\n` (≤ 64 rows of ≤ 64 bytes each). `table` takes the same, with cells separated by `,`.
  - `progress` takes `0..=100`; `gauge`/`metric` take `-99999..=99999`.
  - A `select` value must be one of its options.
  - An unknown id gives `no-such-id`. Setting a container gives `read-only`.
- **Dirty tracking.** `new` marks `[0]` (a full draw). Every state change marks that node, and a focus change marks both the old and the new node. `take_dirty` returns them sorted, deduplicated, and clears the set.

- [ ] **Step 1: Write the failing tests** in `tests/nxui_tests.rs`. Helper: `fn app(src: &str) -> App` (parse + layout at 1280×720 with `Metrics { char_w: 8, char_h: 16 }`).
  - `focus_cycles_over_focusables`
  - `typing_backspace_and_enter`
  - `input_caps_and_number_filter`
  - `button_click_by_key_and_press`
  - `toggle_and_select_change`
  - `builtin_actions` (Quit, Clear resets, Save/Append carry paths)
  - `escape_quits`
  - `click_on_nothing_is_inert`
  - `record_json_escapes_and_orders` (pin the exact string for `input "Pulse"` = `7"2`, a textarea with `a\nb`, a toggle `on`: `{"pulse":"7\"2","notes":"a\nb","wifi":"on"}` with the textarea newline escaped as `\n` in JSON)
  - `get_set_roundtrip`
  - `set_rejects_bad_values`
  - `dirty_tracking`
  - `clock_and_timer_ticks` (timer `seconds=2` fires `done` once at ≥ 2000 ms after the baseline Tick, never twice)
  - `canvas_emits_draw`
  - `slot_table_evicts_oldest` (5 inserts into a 4-slot table: the first handle is now `None`, and a stale handle after `remove`+`insert` into the same slot is `None`)
  - `never_panics_on_random_input` (seeded LCG, 10k random `Input`s over the vitals and showcase fixtures)
- [ ] **Step 2: Run; expect a compile failure** (`ui_runtime` not found).
- [ ] **Step 3: Implement `ui_runtime.rs`.** Keep per-node state in `Vec<State>`, parallel to `doc.nodes`, with `enum State { None, Text(String), On(bool), Choice(usize), Num(i32), Rows(Vec<String>), Timer { left_ms: u32, fired: bool } }`. Initial values come from the `value=` attrs.
- [ ] **Step 4: Run; expect all PASS**, plus the 25 phase-1 tests.
- [ ] **Step 5: Commit** `feat(nxui): pure runtime state machine — focus, input, actions, get/set`.

### Task 2: Kernel engine glue + `_gui.ui_*` natives

**Files:**
- Create: `src/kernel/ui_engine.rs` (cfg micropython): handle table `static ENGINES: spin::Mutex<Slots<Engine>>`; load, poll, draw, close
- Create: `src/kernel/ui_ffi.rs` (cfg micropython): `#[no_mangle] extern "C"` entry points
- Modify: `src/kernel/mod.rs`; `src/kernel/python.rs` (only `pub(crate) mod mp_ffi`)
- Modify: `micropython_port/nexusai_mp.c` (externs, wrappers, rows in the `_gui` globals table), `micropython_port/qstrdefsport.h` (if the port lists qstrs there)

**Interfaces:**
- Consumes: Task 1's `App`, `Input`, `Action`, `Slots`. Existing FFIs, called as Rust functions through `mp_ffi`:
  - `nexusai_gui_pop_key` (keeps the generated-GUI autostop ESC)
  - `nexusai_gui_key_char`
  - `nexusai_gui_mouse_state`
  - `nexusai_gui_monotonic_ms`
  - `nexusai_gui_begin_frame` / `end_frame`
  - `nexusai_gui_clear`, `fill_rect`, `draw_text`, `draw_button`, `draw_check`, `draw_progress`, `draw_metric_card`, `draw_sunken`, `get_theme_color`
  - `nexusai_fs_write_file`

  Plus `fs::read_file_path`, `fs_acl::read_allowed`, and `font::{CHAR_W, CHAR_H}`.
- Produces — Python surface (all in `_gui`):

  | call | returns / raises |
  |---|---|
  | `ui_load(src: str, native_draw: bool = True)` | `int` handle; raises `ValueError(Error.message())` |
  | `ui_poll(h)` | `None`, or `(event: str, id: str, handler: str)`. Events: `click`/`change`/`submit`/`done`/`draw`, or `('quit','','')`, or `('error', id, 'save-failed'\|'append-failed')` |
  | `ui_get(h, id)` | `str` or `None` |
  | `ui_set(h, id, value)` | `None`; raises `ValueError(code)` |
  | `ui_close(h)` | `None` |
  | `ui_dirty(h)` | `tuple[int, ...]` (only meaningful when `native_draw=False`) |
  | `ui_node(h, idx)` | `(kind, id, text, x, y, w, h, value, focused, on)` or `None` |

  A bad or stale handle raises `ValueError('bad-handle')`.

Engine rules:

- **`load`.**
  - Parse, then lay out at `get_screen_size()` with `Metrics { char_w: CHAR_W, char_h: CHAR_H }`.
  - Pre-load `list src=` rows from the file: only when `fs_acl::read_allowed`, at most 16 KiB, the last `rows` lines.
  - Then `Slots::insert`.
- **`poll`.** One call does all of the following:
  1. Pop at most one key and convert it to `Input::Key` (with `ch` from `key_char` on press; releases are dropped).
  2. Read the mouse; a button-0 *press edge* becomes `Input::Press`.
  3. Feed a `Tick` with `monotonic_ms`.
  4. Queue every returned Action.
  5. Execute `Save`/`Append` immediately (see the next item). A failure queues an `error` event.
  6. If `native_draw`, draw the dirty widgets between `begin_frame`/`end_frame`. Node 0 dirty means clear the screen and draw everything.
  7. Return the first queued Python/quit/error event, or `None`.
- **Save/append.** `save:` writes `record_json() + "\n"`, replacing the file. `append:` reads the existing file (≤ 64 KiB; absent counts as empty) and writes old + record. Both go through `nexusai_fs_write_file`, so the sandbox capability, the traversal check, the FS ACL and the audit rows are exactly those of `_os.write_text`.
- **Native drawing per kind** (theme colours via `get_theme_color`):

  | kind | drawn as |
  |---|---|
  | window | clear + title text at scale 3 |
  | label | text |
  | heading | text at `scale+1` |
  | input / textarea | caption + sunken box + value (+ a `_` caret when focused) |
  | button | `draw_button`, pressed = focused |
  | toggle / check | `draw_check` |
  | select | caption + box with `< option >` |
  | progress | `draw_progress` |
  | gauge / metric | `draw_metric_card`, value + unit |
  | list | its rows |
  | table | header + rows, cells split on `,` |
  | clock / timer | `value_at` text at scale 3 |
  | panel | sunken frame + caption |
  | canvas | not drawn natively |

  A focused widget gets an accent outline. `scroll` clips its children to the viewport (no interactive scrolling in v1 — ruling recorded in the ledger).

- [ ] **Step 1: Make the kernel compile with stubs.** Add the modules, the `pub(crate)` change, and C externs/wrappers with table rows. Run `cargo check --target aarch64-unknown-none` and `--no-default-features`; expected clean.
- [ ] **Step 2: Implement `ui_engine.rs`/`ui_ffi.rs` fully.** String outputs go through caller-provided buffers; the C side builds the Python objects. Mutex discipline: never hold `ENGINES` across a call back into Python.
- [ ] **Step 3: Run** `cargo check` (both feature sets), `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`, `make build-with-micropython DISPLAY_FEATURES=display-virtio-gpu`. Expected: all clean, the image links, and there are no new pedantic warnings in the new files (the ratchet).
- [ ] **Step 4: Commit** `feat(nxui): kernel engine and _gui.ui_* natives`.

(Task 4's QEMU scenario is this task's behavioural test; the pure logic underneath is already covered by Task 1.)

### Task 3: `ui.py` binding + Python draw backend + docs

**Files:**
- Create: `micropython_port/ui.py`
- Modify: `micropython_port/gen_headers.py` (`('ui.py', 'ui_src')`) and `micropython_port/nexusai_mp.c` (`#include "ui_src.h"` and the `ui` lexer line next to `grpc`)
- Create: `tests/python/test_ui_binding.py` (runs under the unix MicroPython from `run_python_tests.sh`; installs a fake `_gui` in `sys.modules` before `import ui`)
- Create: `docs/python_api/ui.md`; add a row to `docs/python_api/README.md`; add a "Python binding" section to `docs/gui/nxui.md`

**Interfaces:**
- Consumes: Task 2's `_gui.ui_*` surface
- Produces:
  - Module functions: `ui.load(src: str, renderer: str = 'native') -> App`, `ui.load_file(path: str, renderer='native') -> App`
  - `App` methods:
    - `on(name)` — a decorator; an event's `handler` name selects the function
    - `get(id) -> str | None`
    - `set(id, value) -> None`
    - `close()`
    - `run() -> None`
  - `Event(app, kind, id)` with attributes `.app`, `.kind`, `.id`
  - `renderer='python'`: `App.draw_widget(node)` draws one `ui_node` tuple with `_gui` primitives. A subclass may override it to restyle any widget.
  - `run()` behaviour:
    - It loops on `ui_poll`. On `None` it draws the dirty nodes (python renderer only) and calls `_gui.advance_frame()`.
    - `quit` ends the loop.
    - `draw` calls the handler with `Event`; the handler draws inside `app.rect(id)` (`App.rect(id) -> (x, y, w, h)`).
    - `error` calls the handler named `error` if registered; otherwise it raises `OSError(id + ': ' + handler)`.
    - The handle is closed in `finally`.
  - An unknown handler name is ignored (a builtin-only document needs no Python).

- [ ] **Step 1: Write the failing tests** in `tests/python/test_ui_binding.py`, against a scripted fake `_gui` whose `ui_poll` pops from a list:
  - `test_handler_dispatch_and_quit`
  - `test_unknown_handler_ignored`
  - `test_save_failure_surfaces` (an `error` event without a handler raises `OSError`; with one, it is called)
  - `test_close_on_exception` (a handler raises, so `ui_close` was called)
  - `test_python_renderer_draws_dirty` (renderer='python': `ui_dirty` returns `(1,)` and `draw_widget` was called once with the `ui_node(h,1)` tuple)
  - `test_canvas_draw_event` (a `draw` event calls the handler, and `app.rect('plot')` returns the node rect)
  - `test_load_error_is_valueerror`

  Run with `bash tests/python/run_python_tests.sh -f test_ui_binding.py`; expect FAIL (no `ui` module).
- [ ] **Step 2: Implement `ui.py`.**
  - Its docstring shows the vitals example end to end.
  - No allocation in the idle path: reuse one bound-method lookup and do not build tuples.
  - The python renderer's `draw_widget` covers the same kinds as the native table in Task 2, using `_gui.draw_text`/`fill_rect`/`draw_button`/`draw_check`/`draw_progress`.
- [ ] **Step 3: Run the test; expect PASS.** Also run the whole `run_python_tests.sh` and record any pre-existing failures by name.
- [ ] **Step 4: Write the docs.** `docs/python_api/ui.md` gets every function, `App` method, event kind and renderer, with the vitals example.
- [ ] **Step 5: Commit** `feat(nxui): ui.py binding, python draw backend and API docs`.

### Task 4: QEMU end-to-end scenario + `make test-nxui`

**Files:**
- Create: `tools/qemu_harness/scenarios/nxui.py`
- Create: `tools/qemu_harness/qmp.py`, a minimal QMP client (stdlib `socket` + `json`): `connect(path)`, `capabilities()`, `key(qcode, down)`, `type_text(s)`, `tap(qcode)`
- Modify: `Makefile`, adding ONLY a new `test-nxui:` target modelled exactly on `test-open-builtin` (same seed/env lines, `build-with-micropython DISPLAY_FEATURES=display-virtio-gpu`, `run_scenario.py nxui`, log `$(STATE_DIR)/nxui-serial.log`), with a `##` help comment
- Modify: `AGENTS.md` (add `make test-nxui` to the QEMU test list)

**Interfaces:**
- Consumes: Task 3's `ui` module; `harness.qemu_virt_argv(kernel, cpu_args=…, mem=…, extra=[…])`; `QemuConsole.boot/run/send_line`

Scenario:
1. QEMU extras: `-device virtio-gpu-pci -device virtio-keyboard-pci -device virtio-mouse-pci -qmp unix:<tmpdir>/qmp.sock,server=on,wait=off`.
2. Write `/var/nxui_vitals.nxui` and `/var/nxui_app.py` with `python -c open(...).write(...)`. The document (`chr(10)` newlines) is:
   ```
   window "Vitals"
     input "Pulse" kind=number
     input #temp "Temperature"
     row
       button "Save" on=append:/var/nxui_vitals.txt
       button "Ping"
   ```
   The script:
   ```python
   import ui
   app = ui.load_file('/var/nxui_vitals.nxui')
   @app.on('ping')
   def p(e):
       print('NXUI-PING ' + app.get('pulse'))
   print('NXUI-READY')
   app.run()
   print('NXUI-DONE')
   ```
3. `send_line("python -c exec(open('/var/nxui_app.py').read())")`, then wait for `NXUI-READY`.
4. Type over QMP: `7 2 TAB 3 7 TAB RET TAB RET ESC`. Focus order is pulse → temp → Save → Ping, so this appends the record, pings, and quits.
5. Wait for `NXUI-DONE` and the prompt. Then `python -c print(open('/var/nxui_vitals.txt').read())`.

Assertions:
- the serial log has `NXUI-PING 72`
- the file holds exactly `{"pulse":"72","temp":"37"}`
- no `Traceback`

- [ ] **Step 1: Write the scenario and the QMP client.** Run `make test-nxui`; expected: it runs, and fails only if Tasks 1–3 have a defect. On failure, use superpowers:systematic-debugging with the serial log.
- [ ] **Step 2: Run `make test-nxui` until PASS**, and read the serial log tail.
- [ ] **Step 3: Run `make test-open-builtin`** to show that the neighbouring behaviour is unchanged.
- [ ] **Step 4: Commit** `test(nxui): QEMU end-to-end — typed form appends a record and fires a Python handler`.
