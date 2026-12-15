# NXUI Phase 1 — Language Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A parser + validator (`ui_markup.rs`) and a layout engine (`ui_layout.rs`) for the NXUI indentation language, plus a host-side Python mirror linter (`tools/nxui_check.py`) held in lockstep by a shared fixture corpus.

**Architecture:** Two pure, alloc-only kernel leaf modules with no `crate::kernel` imports, mounted by a NEW host test crate `tests/nxui_tests.rs`. `tests/kernel_unit_tests.rs` carries another session's uncommitted work, so it is not touched. `parse` returns a flat pre-order node tree or a line-numbered `Error` with a stable kebab-case `code`. The Python mirror emits the same codes, and one fixture corpus drives both test suites.

**Tech Stack:** Rust 1.95 `no_std` + `alloc` (host tests with std), Python 3 stdlib (`unittest`).

**Spec:** `docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md` (§3 language, §4 layout pipeline, §7 phase 1)

## Global Constraints

- Work on branch `feat/nxui-language-core` in a worktree (superpowers:using-git-worktrees). Never edit `cli.rs`, `editor.rs` or `tests/kernel_unit_tests.rs`.
- Both modules: `use alloc::…` only, no `crate::kernel::*` imports, no `unsafe`, no panics on any input (no indexing that can go out of bounds and no `unwrap` on input-derived values).
- Register both in `src/kernel/mod.rs` next to `pub mod gui_templates;`, with `#![allow(dead_code)]` at the top of each module until phase 2 wires them.
- Limits (spec §3): source ≤ 16384 bytes, ≤ 128 nodes, depth ≤ 8 (root = depth 0, so indent level 8 is the deepest allowed), STRING ≤ 64 bytes except the `value=` of `textarea` (≤ 512), line ≤ 512 bytes.
- Indentation: exactly 2 spaces per level; LF lines, and a trailing `\r` is stripped.
- Comments follow the repo style: dense, explaining *why* (token measurement, EC=0x25 rationale), dated 2026-11-03.
- Verification command for Rust: `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test nxui_tests`
- Commit message trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`

## Error codes (shared Rust ⇄ Python contract)

`Error { line: u32, code: &'static str, detail: String }`; `line` is 1-based, 0 = whole document. `message()` = `"line {line}: {code}: {detail}"`.

| code | when |
|---|---|
| `too-large` | source > 16384 bytes (line 0) |
| `line-too-long` | a line > 512 bytes |
| `control-byte` | any byte < 0x20 except LF (after `\r` strip), or 0x7F, anywhere |
| `tab-indent` | a tab in leading whitespace |
| `odd-indent` | leading spaces not a multiple of 2 |
| `indent-jump` | a line more than one level deeper than the previous node |
| `no-root` | no nodes (line 0) |
| `root-not-window` | first node is not `window` |
| `multiple-roots` | a second node at indent 0 |
| `window-not-root` | `window` anywhere but the root |
| `too-many-nodes` | node 129 |
| `too-deep` | depth > 8 |
| `unknown-type` | first token not a known widget type (detail = the token) |
| `bad-id` | `#` not followed by `[a-z][a-z0-9_]{0,23}` |
| `bad-token` | anything that is not `#id`, one STRING, or `key=VALUE` (incl. a second STRING) |
| `unterminated-string` | missing closing `"` |
| `bad-escape` | `\` followed by anything but `"` or `\` |
| `placeholder` | an unfilled `{{` anywhere in a node line |
| `text-too-long` | STRING or attr value over its cap |
| `unknown-attr` / `duplicate-attr` / `missing-attr` / `bad-value` | per the attribute table |
| `leaf-has-children` | a child under a non-container |
| `needs-id` | an id-kind with no `#id` and an empty text slug |
| `duplicate-id` | two nodes resolving to the same id (line = the second) |
| `bad-handler` | `on=` value outside the handler grammar |
| `bad-path` | `save:`/`append:`/`src=` path fails the FsPath rule |

## Widget and attribute table

Kinds (name = token): containers `window col row grid panel scroll`; leaves `label heading input textarea button toggle check select list progress gauge metric table clock timer spacer canvas`.

`size` (`s|m|l`) and `accent` (`blue|green|red|amber|gray`) are allowed on every kind. `gap` (`0..=64`) is allowed on containers. Everything else:

| kind | attrs (bounds inclusive) | required |
|---|---|---|
| input | `kind=text\|number\|password`, `max=1..512`, `value`(≤64), `on` | — |
| textarea | `max=1..512`, `rows=1..20`, `value`(≤512), `on` | — |
| button, toggle, check | `on`; toggle/check also `value=on\|off` | — |
| select | `options`=list, `value` ∈ options, `on` | `options` |
| table | `cols`=list, `rows=1..20` | `cols` |
| list | `src`=FsPath, `rows=1..20`, `on` | — |
| progress | `value=0..100` | — |
| gauge, metric | `unit`(≤8), `min`,`max`,`warn`,`value` ints `-99999..99999`; `min<max` when both | — |
| grid | `cols=1..8` | `cols` |
| clock | `interval=100..60000` | — |
| timer | `seconds=1..86400`, `on` | — |
| canvas | `h=16..1080`, `on` (Python ident only, not a builtin) | `h` |

- **list** values: comma-separated, 1..=8 items, each trimmed to 1..=24 bytes.
- **FsPath**: starts with `/var/`, `/rec/` or `/sandbox/`; ends `.txt`; length 10..=64; no `..`; no control bytes. This is the same rule as `gui_templates::valid_fs_path`.
- **Handler grammar**: `quit` | `clear` | `save:<FsPath>` | `append:<FsPath>` | `[a-z_][a-z0-9_]{0,23}` (Python).
- **Default `on`** (when absent): the node's id, for `button toggle check select`.
- **Id kinds** (get an id from the text slug when there is no `#id`): `input textarea button toggle check select list progress gauge metric table timer canvas`. Other kinds have an id only from an explicit `#id`.
- **Slug**: ASCII lowercase; each run of non-`[a-z0-9]` bytes (incl. non-ASCII) → one `_`; trim `_` at both ends; truncate to 24 and re-trim; a leading digit gets an `n` prefix (then truncate to 24). Empty → no id.

---

### Task 1: Line parser and tree (`ui_markup.rs` structure)

**Files:**
- Create: `src/kernel/ui_markup.rs`
- Create: `tests/nxui_tests.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod ui_markup;`)
- Modify: `Cargo.toml` (new `[[test]] name = "nxui_tests"`, `path = "tests/nxui_tests.rs"`, `harness = true`, `required-features = ["host-unit-tests"]`, after `hid_digitizer_tests`)

**Interfaces:**
- Produces:
  - `pub enum Kind { Window, Col, Row, Grid, Panel, Scroll, Label, Heading, Input, Textarea, Button, Toggle, Check, Select, List, Progress, Gauge, Metric, Table, Clock, Timer, Spacer, Canvas }`, plus `Kind::from_name(&str) -> Option<Kind>`, `Kind::name(self) -> &'static str` and `Kind::is_container(self) -> bool`
  - `pub struct Node { pub kind: Kind, pub id: String, pub text: String, pub attrs: Vec<(String, String)>, pub children: Vec<usize>, pub depth: u8, pub line: u32 }` and `Node::attr(&self, key: &str) -> Option<&str>`
  - `pub struct Doc { pub nodes: Vec<Node> }`, pre-order with `nodes[0]` = root, and `Doc::find(&self, id: &str) -> Option<usize>`
  - `pub struct Error { pub line: u32, pub code: &'static str, pub detail: String }` and `Error::message(&self) -> String`
  - `pub fn parse(src: &str) -> Result<Doc, Error>`

- [ ] **Step 1: Write failing tests** in `tests/nxui_tests.rs`. Crate root: `extern crate alloc;` and `#[allow(dead_code)] #[path = "../src/kernel/ui_markup.rs"] mod ui_markup;`. Add `fn code(src: &str) -> (u32, &'static str)` that unwraps the error.
  - `parses_tree_shape`: for `"window \"Vitals\"\n  input \"Pulse\"\n  row\n    button \"Save\"\n    button \"Cancel\"\n"`, nodes are kinds `[Window, Input, Row, Button, Button]`, `nodes[0].text == "Vitals"`, `nodes[0].children == [1, 2]`, `nodes[2].children == [3, 4]`, `nodes[3].line == 4`.
  - `string_escapes_and_attrs`: `window "a \"q\" \\ b" size=l` gives text `a "q" \ b` and `attr("size") == Some("l")`. `key="two words"` gives the value `two words`.
  - `comments_blank_lines_and_crlf_are_ignored`: a `// note` line, a blank line and `\r\n` endings parse like the plain document.
  - `structural_errors` asserts one `(line, code)` per row: `""`→`(0,"no-root")`; `"label"`→`(1,"root-not-window")`; `"window\nwindow"`→`(2,"multiple-roots")`; `"window\n\tlabel"`→`(2,"tab-indent")`; `"window\n   label"`→`(2,"odd-indent")`; `"window\n    label"`→`(2,"indent-jump")`; `"window\n  buton"`→`(2,"unknown-type")`; `"window\n  input #Bad"`→`(2,"bad-id")`; `"window \"a\" \"b\""`→`(1,"bad-token")`; `"window \"abc"`→`(1,"unterminated-string")`; `"window \"a\\nb\""`→`(1,"bad-escape")`; `"window \"{{title}}\""`→`(1,"placeholder")`; `"window\n  row\n    window"`→`(3,"window-not-root")`; a 16385-byte source→`(0,"too-large")`; a 513-byte line→`(1,"line-too-long")`; a `0x07` byte→`"control-byte"`.
  - `limits`: 128 nodes OK and 129 → `too-many-nodes`; a chain of `col` at depth 8 OK and depth 9 → `too-deep`.
  - `never_panics_on_garbage`: feed every prefix of a 300-byte mixed corpus (quotes, `#`, `=`, `{`, UTF-8 `é`, spaces) to `parse` and only assert that it returns.
- [ ] **Step 2: Run, expect a compile failure** (`ui_markup` not found): use the Rust verification command from Global Constraints.
- [ ] **Step 3: Implement `parse`** as a single forward pass. Keep a stack of `(node index, depth)` to attach each node to its parent. Tokenize each line by hand, byte-wise (no regex), into `#id`, at most one STRING, and `key=VALUE` (where VALUE is a STRING or a WORD `[A-Za-z0-9_.:/+-]+`). In this task, attrs are stored unvalidated and `id` is only the explicit `#id`.
- [ ] **Step 4: Run tests; expect PASS.**
- [ ] **Step 5: Commit** `feat(nxui): line parser and node tree for the NXUI GUI language`.

### Task 2: Schema validation, ids and handlers (`ui_markup.rs` semantics)

**Files:**
- Modify: `src/kernel/ui_markup.rs`
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Consumes: Task 1's `Doc`, `Node`, `Kind`, `Error`, `parse`
- Produces:
  - `parse` now also validates (it calls `fn validate(doc: &mut Doc) -> Result<(), Error>` before returning)
  - `pub enum Handler<'a> { Quit, Clear, Save(&'a str), Append(&'a str), Python(&'a str) }` and `Doc::handler(&self, idx: usize) -> Option<Handler<'_>>`, with the default `on` applied
  - `pub fn slug(text: &str) -> String`
  - `pub fn valid_fs_path(p: &str) -> bool`
  - `pub fn list_items(v: &str) -> Option<Vec<&str>>`

- [ ] **Step 1: Write failing tests.**
  - `slug_rules`: `"Save"`→`"save"`, `"Blood  Pressure!"`→`"blood_pressure"`, `"2nd dose"`→`"n2nd_dose"`, `"Größe"`→`"gr_e"`, `"!!!"`→`""`, and a 40-char input yields a slug of ≤ 24 bytes with no trailing `_`.
  - `ids_from_text_and_uniqueness`: in `window\n  input "Pulse"\n  button "Save"\n  label "Save"`, `find("pulse")` is `Some(1)` and `find("save")` is `Some(2)`; the label has an empty id (labels are not id kinds). `button "Save"` twice gives `(3,"duplicate-id")`. `button "!!"` gives `(2,"needs-id")`, and `button #ok "!!"` is OK.
  - `handlers`: `button "Save" on=save:/var/v.txt` gives `Save("/var/v.txt")`; `button "Go"` gives `Python("go")`; `on=quit` gives `Quit`; `on=save:/etc/x.txt` gives `bad-path`; `on=Bad-Name` gives `bad-handler`; `canvas #c h=100 on=quit` gives `bad-handler`; a label has no handler (`None`).
  - `attribute_table`: one valid and one invalid case per row of the plan's attribute table. Examples: `grid` without `cols` gives `missing-attr`; `grid cols=9` gives `bad-value`; `select #u options="C,F" value=K` gives `bad-value`; `options` with 9 items gives `bad-value`; `gauge #g min=5 max=5` gives `bad-value`; `input "a" colour=red` gives `unknown-attr`; `input "a" max=4 max=5` gives `duplicate-attr`; `accent=pink` gives `bad-value`; a 65-byte STRING gives `text-too-long`; a 512-byte textarea `value` is OK and 513 bytes gives `text-too-long`; `list #l src=/var/../etc/a.txt` gives `bad-path`.
  - `leaf_children_rejected`: `window\n  button "a"\n    label "b"` gives `(3,"leaf-has-children")`.
- [ ] **Step 2: Run; expect failures** on the new tests only.
- [ ] **Step 3: Implement** `validate` with a per-kind `&[(&str, AttrRule)]` table, where `enum AttrRule { Enum(&'static [&'static str]), Int(i32, i32), Text(usize), List, Path, Handler, PyHandler }`, plus a `required` list per kind. Order of checks per node: children → attrs → id → handler. Detail strings name the offending key/value so a model repair prompt can act on them.
- [ ] **Step 4: Run all `nxui_tests`; expect PASS.**
- [ ] **Step 5: Commit** `feat(nxui): schema validation, text-slug ids and handler grammar`.

### Task 3: Layout engine (`ui_layout.rs`)

**Files:**
- Create: `src/kernel/ui_layout.rs` (imports `super::ui_markup::{Doc, Kind}`; in the test crate, mount it as a child module or re-export so `super::ui_markup` resolves)
- Modify: `src/kernel/mod.rs` (`pub mod ui_layout;`)
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Consumes: `Doc`, `Node`, `Kind`, `Node::attr`
- Produces:
  - `pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }`
  - `pub struct Metrics { pub char_w: i32, pub char_h: i32 }` (glyph cell at text scale 1; phase 2 passes the real font)
  - `pub struct Layout { pub rects: Vec<Rect>, pub overflow: bool }`, where `rects[i]` belongs to `doc.nodes[i]`
  - `pub fn layout(doc: &Doc, screen_w: i32, screen_h: i32, m: Metrics) -> Layout`

Rules (all integer arithmetic). Notation:
- `s` = text scale (`size` s=1, m=2 (default), l=3)
- `L(s) = char_h*s + 8` (line height)
- `PAD = 16`; `gap` = the container's `gap` attr, else 8
- `cap` = `L(s)` when the leaf has text, else 0 (its caption)

Window:
- The window rect is the whole screen.
- Title bar `T` = `char_h*3 + 16` when the window has text, else 0.
- Children stack as a `col` inside `(PAD, T+PAD, W-2*PAD)`.

Containers:
- **col**: stacks its children top-down with `gap` between them; each child spans the full width.
- **row**: with `n` children, each child is `(w - gap*(n-1))/n` wide and the last one also takes the remainder. Children are top-aligned at their own heights; the row's height is the tallest child.
- **grid**: same width split using `cols`; children fill row-major; each grid row is as tall as its tallest cell, with `gap` between grid rows.
- **panel**: a header of `L(s)` when it has text, then 8 px inner padding on all sides, then its children as a col.
- **scroll**: its rect is the viewport, `h = min(content height, screen_h - PAD - y)`, with a minimum of `L(s)`. Children are laid out as a col in content coordinates starting at the viewport's top; the runtime applies the scroll offset.

Leaf heights:

| leaf | height |
|---|---|
| label | `L(s)` |
| heading | `char_h*(s+1) + 8` |
| input, select | `cap + L(s) + 8` |
| textarea | `cap + rows*L(s) + 8` (rows default 4) |
| button | `L(s) + 16` |
| toggle, check | `L(s) + 8` |
| progress | `cap + 20` |
| gauge, metric | `cap + char_h*(s+1) + 8` |
| list | `rows*L(s)` (rows default 6) |
| table | `(rows+1)*L(s)` (rows default 6) |
| clock, timer | `char_h*3 + 16` |
| spacer | 8 / 16 / 32 for size s / m / l |
| canvas | `h` |

`overflow` = any rect outside a scroll's subtree has `y + h > screen_h`.

- [ ] **Step 1: Write failing tests** with `Metrics { char_w: 8, char_h: 8 }` on a 1280×720 screen.
  - `vitals_layout_is_pinned`: for the Task 1 tree document, `rects[0] == Rect{0,0,1280,720}`, `rects[1] == Rect{16,56,1248,56}`, `rects[2] == Rect{16,120,1248,40}`, `rects[3] == Rect{16,120,620,40}` and `rects[4] == Rect{644,120,620,40}`; `overflow` is false.
  - `row_remainder_goes_to_last_child`: three buttons in a row of width 1248 with `gap=0` get widths `[416,416,416]`. With width 1250 (screen 1282) they get `[416,416,418]`.
  - `grid_wraps_row_major`: `grid cols=2` holding 3 buttons puts child 3 at the first column's x, on the second grid row (`y` = first row y + 40 + 8).
  - `overflow_flagged_but_not_inside_scroll`: 20 buttons directly in the window give `overflow == true`. The same 20 inside a `scroll` give `overflow == false`, and the scroll rect's bottom ≤ `720 - 16`.
  - `tiny_screen_never_panics`: `layout` on a 1×1 screen and on a 0×0 screen returns, and widths are clamped to ≥ 0.
- [ ] **Step 2: Run; expect a compile failure.**
- [ ] **Step 3: Implement** `layout` as a recursive descent over the children indices, bounded by depth 8 (guaranteed by `parse`). Clamp every width and height at 0 with `max(0)`.
- [ ] **Step 4: Run; expect PASS.**
- [ ] **Step 5: Commit** `feat(nxui): deterministic layout engine for NXUI documents`.

### Task 4: Python mirror linter + shared fixture corpus + language doc

**Files:**
- Create: `tests/fixtures/nxui/valid/*.nxui` (at least 6: vitals form, menu, grid keypad, scroll list, panel with metrics, every-widget showcase)
- Create: `tests/fixtures/nxui/invalid/*.nxui`, one per error code in the plan's table (except `too-large`/`line-too-long`/`control-byte`, which the generators below cover), each starting with `// expect: <line> <code>`
- Create: `tools/nxui_check.py` (stdlib; `check(src: str) -> tuple[int, str, str] | None` returning `(line, code, detail)`; CLI `nxui_check.py FILE...` exits 2 printing `path: line N: code: detail`, and exits 0 when everything is clean)
- Create: `tests/python/test_nxui_check.py` (`unittest`) and add it to `HOST_ONLY_TESTS` in `tests/python/run_python_tests.sh`
- Create: `docs/gui/nxui.md`: the language reference for authors (grammar, widget/attr table, handlers, ids, limits, error codes, the token measurement table from spec §2). Link it from `AGENTS.md` under "Graphics/GL" with one line naming `ui_markup.rs`/`ui_layout.rs`.
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Consumes: `parse`, `Error.line`/`Error.code` from Tasks 1–2
- Produces: `tools/nxui_check.py::check`, which phase 3's `build_agentic_bundle.py` will call on `.agents/nexusai/gui_templates/*.nxui`

- [ ] **Step 1: Write the corpus and failing tests.**
  - Rust `fixture_corpus_matches_expectations`: walk `tests/fixtures/nxui/{valid,invalid}` with `std::fs` (path from `env!("CARGO_MANIFEST_DIR")`). Every valid file must parse. Every invalid file must fail with exactly the `(line, code)` from its `// expect:` header. `// expect:` is an ordinary comment to the parser.
  - Python `test_corpus_parity`: the same walk and assertions against `check`.
  - Python `test_generated_limit_cases`: 16385 bytes → `(0,"too-large")`, a 513-byte line → `(1,"line-too-long")`, `0x07` → `control-byte`, 129 nodes → `too-many-nodes`.
  - Python `test_cli_exit_codes`: the valid dir exits 0; one invalid file exits 2 and stdout contains `: line `.
- [ ] **Step 2: Run both; expect failures.** `python3 tests/python/test_nxui_check.py` (module missing) and the Rust command (corpus files missing until written).
- [ ] **Step 3: Implement `tools/nxui_check.py`** as a line-for-line mirror of `parse`+`validate`, with the same check order (so the first error reported matches), the same tables and the same slug. Its module docstring names `src/kernel/ui_markup.rs` as the authority and the corpus as the parity gate.
- [ ] **Step 4: Run both suites; expect PASS.**
- [ ] **Step 5: Run the repo gates** for touched code: `cargo fmt --check`; `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`; `cargo clippy --target <host> --features host-unit-tests --test nxui_tests -- -D clippy::correctness`; `python3 tools/ci/check_dead_inline_tests.py`; `python3 tools/ci/check_tree_hygiene.py`. Expected: no new findings.
- [ ] **Step 6: Commit** `feat(nxui): python mirror linter, shared fixture corpus and language reference`.

## Review Focus

1. **Non-ASCII text.** `label "Größe"`, CJK or emoji STRINGs must parse; byte caps must count UTF-8 bytes. Expected: they parse, the slug degrades to `_`, and nothing slices mid-codepoint. *Test:* add `non_ascii_text_parses_and_caps_count_bytes` to Task 2. A 64-byte STRING made of 2-byte chars is OK, 66 bytes gives `text-too-long`, and slicing for `detail` must use `char`-safe truncation.
2. **Trailing whitespace and spaces around `=`.** A model-written `button "Save" ` or `key = value` should give a clean result, not a crash. Expected: trailing spaces are ignored and spaced `=` gives `bad-token`. *Test:* add `trailing_space_ok_spaced_equals_rejected` to Task 1.
3. **Dedent several levels at once.** A grandchild followed by a root-child (`window\n  row\n    button "a"\n  label "b"`) must re-parent correctly. *Test:* add `multi_level_dedent_reparents` to Task 1, asserting `nodes[0].children == [1, 3]`.
4. **Rust/Python first-error divergence.** A document with two errors must report the same first one in both. *Fixture (Task 4):* `invalid/two_errors.nxui`, with an `unknown-attr` on line 2 and a `duplicate-id` on line 3, expecting line 2.
5. **Handler path traversal and case.** `on=save:/VAR/x.txt` and `on=save:/var/x.TXT` must be rejected (the ACL roots are case-sensitive). *Test:* add both to Task 2's `handlers` as `bad-path`.
