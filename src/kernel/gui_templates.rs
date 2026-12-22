//! Parameterized GUI template engine (Phase 1, 2026-10-28).
//!
//! A registry of 24 known-good `MicroPython` GUI skeletons built on the
//! framework-free native `_gui` surface — the same idiom as
//! `kernel::cli::CONSOLE_GUI_NATIVE_TEXT_APP` (`pop_key` loop,
//! `advance_frame()` on None, ESC (1) exits, `_gui.begin_frame()` /
//! `_gui.end_frame()` around drawing, no `gui.App` widget framework — the
//! framework is the source of the recurring EC=0x25 GC corruption, see
//! `gui_generated_script_is_compatible`).  Each skeleton carries `{{slot}}`
//! placeholders; `render` substitutes operator- or LLM-supplied values after
//! per-slot validation, falling back to the slot default on any deviation —
//! an invalid value must never reach the interpreter (the port is built with
//! `MICROPY_ERROR_REPORTING_TERSE`, so a runtime failure surfaces as a
//! name-free, line-free error the repair loop cannot act on).
//!
//! Screen size (2026-11-04): `_gui.get_screen_size()` is (0, 0) outside a
//! window-manager session - every console launch, `python run` included -
//! so every skeleton falls back to the display mode (`screen_w`/`screen_h`,
//! the source `ui_engine::screen_size` uses).  At width 0 the field boxes
//! were `-184` px wide: clipped to the screen edge on draw, and unclickable
//! once the text templates got mouse hit-tests (test-barcode form check).
//!
//! Pointer and clicks (2026-11-04): the text-input templates (`text_logger`,
//! `echo_panel`, `text_editor`, form, badge) register hit-tests - click a field
//! to focus it, Save / Show / Show code / New buttons - like the counter and
//! calculator always did; the pointer itself is drawn natively for every
//! `_gui` script (`python.rs` automatic pointer), not by the skeletons.
//!
//! Kept as a **near-leaf module** (alloc-only; the only kernel references
//! are the pure `console_predicates` classifiers and the `json_lite`
//! parser) so host tests can `#[path]`-mount it — mirrors the design of
//! `kernel::console_predicates` (2026-10-25) and `kernel::json_lite`.
//!
//! Phase 1 ships the engine + host tests only; the `cli.rs` wiring
//! (dispatch before LLM synthesis, `parse_llm_params` on the planner's
//! structured answer) is Phase 2.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::console_predicates as cp;
use crate::kernel::json_lite;

/// Ordered (name, value) parameter set for one render.  Names are slot
/// names from the template's `slots`; unknown names are ignored by
/// `render` (but rejected by `parse_llm_params`, which is the strict path).
pub type Params = Vec<(Vec<u8>, Vec<u8>)>;

/// The 24 parameterized GUI templates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TemplateId {
    TextLogger,
    MenuDashboard,
    ConfirmDialog,
    ListViewer,
    Form,
    Counter,
    ClockPanel,
    StatusBoard,
    AlertBox,
    ProgressDemo,
    TextEditor,
    SettingsToggles,
    Stopwatch,
    SysinfoPanel,
    Calculator,
    EchoPanel,
    Badge,
    Checklist,
    Countdown,
    Poll,
    Selector,
    Keypad,
    /// 3D model in a window with turn / tilt / zoom controls (2026-11-28).
    Viewer3d,
    /// Two fields and a shape choice beside a live 3D preview (2026-11-28).
    Form3d,
    /// Reads Code 128 / EAN-13 / UPC-A from the camera (2026-11-30).
    Scanner,
    /// Live video with the real-time detection layers drawn over it
    /// (boxes, mask, generated text) and a settings screen (2026-12-09).
    VisionOverlay,
}

/// How a slot value is validated and rendered into the skeleton.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotKind {
    /// Python single-quoted string content: `\` and `'` are escaped; any
    /// control byte (incl. `\n` and ESC 0x1b — a raw ESC in a drawn string
    /// or a literal newline would break the template) rejects the value and
    /// the default is used instead.
    TextLine,
    /// Whole-file persistence target.  Must sit under the operator FS ACL
    /// rw roots (`/var/`, `/rec/`, `/sandbox/` — `fs_write_policy` 2026-10-20)
    /// and end in `.txt`; `..` traversal segments and control bytes reject.
    FsPath,
    /// ASCII digits, 1..=25 (mirrors `extract_repeat_count`'s bound).
    Count,
    /// ≤4 comma-separated labels, each validated as a `TextLine` against
    /// `max_len` per label.  Renders as a Python list literal
    /// (`['One', 'Two']`), so the placeholder must sit where an expression
    /// is expected.
    LabelList,
    /// ASCII digits, 100..=60000 milliseconds.
    IntervalMs,
    /// A `TextLine` that may also be empty (2026-11-04: a one-field badge).
    /// An empty value is a real answer ("no such field"), not a fallback to
    /// the default, so a task that names one field can blank the others.
    OptionalText,
    /// Text that sits inside an NXUI document string (2026-11-07, templates
    /// as NXUI data).  Same contract as `TextLine`, plus no triple quote (the
    /// document lives in a raw triple-quoted literal).  Rendered with the NXUI
    /// string escapes (backslash and double quote), not Python's.
    UiText,
    /// An interval in milliseconds (`IntervalMs` range) shown as whole
    /// seconds, rounded up, for an NXUI `timer seconds=`.  Read back as
    /// seconds x 1000, which renders to the same digits.
    Seconds,
}

/// One template slot.  `max_len` is the byte cap for `TextLine`, the path
/// cap for `FsPath`, and the per-label cap for `LabelList`; it is unused
/// for `Count`/`IntervalMs` (range-checked numerically).  `default` is
/// trusted — it bypasses validation (e.g. `TextEditor`'s empty initial
/// text) but still goes through the kind's renderer.
pub struct SlotSpec {
    pub name: &'static str,
    pub kind: SlotKind,
    pub max_len: usize,
    pub default: &'static [u8],
}

/// One registered template: identity, a one-line summary for the planner
/// prompt, the slot table, and the `MicroPython` skeleton with `{{slot}}`
/// placeholders.
pub struct TemplateSpec {
    pub id: TemplateId,
    pub name: &'static str,
    pub summary: &'static str,
    pub slots: &'static [SlotSpec],
    pub skeleton: &'static [u8],
}

impl TemplateId {
    /// Registry entry for this id.
    pub fn spec(self) -> &'static TemplateSpec {
        TEMPLATES
            .iter()
            .find(|t| t.id == self)
            .expect("TEMPLATES covers every TemplateId")
    }

    /// Look up a template by registry name (ASCII-case-insensitive), for
    /// the `template=<id>` line of `parse_llm_params`.
    pub fn from_name(name: &[u8]) -> Option<TemplateId> {
        TEMPLATES
            .iter()
            .find(|t| cp::equals_ascii_case(t.name.as_bytes(), name))
            .map(|t| t.id)
    }
}

// ── Validators ──────────────────────────────────────────────────────────────

/// `TextLine` contract: 1..=`max_len` bytes, no control bytes (0x00-0x1F,
/// 0x7F).  Non-ASCII UTF-8 (>= 0x80) passes — the console's arg sanitizer
/// has allowed non-ASCII UTF-8 since 2026-10-27.
fn valid_text_line(value: &[u8], max_len: usize) -> bool {
    !value.is_empty() && value.len() <= max_len && value.iter().all(|&b| b >= 0x20 && b != 0x7f)
}

/// `UiText` contract: a `TextLine` that also keeps a triple quote out, so the
/// value cannot end the raw triple-quoted NXUI literal it is rendered into.
fn valid_ui_text(value: &[u8], max_len: usize) -> bool {
    valid_text_line(value, max_len) && !value.windows(3).any(|w| w == b"'''")
}

/// Append `value` as NXUI string CONTENT (no surrounding quotes): `\` and `"`
/// escaped, the only two escapes the NXUI grammar has.  The document is in a
/// raw Python literal, so Python adds nothing on top.
fn append_ui_content(out: &mut Vec<u8>, value: &[u8]) {
    for &b in value {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            0x00..=0x1f | 0x7f => out.push(b' '),
            _ => out.push(b),
        }
    }
}

/// Inverse of `append_ui_content`, up to the first unescaped `until`.
fn read_ui_content(body: &[u8], until: &[u8]) -> Option<(Vec<u8>, usize)> {
    if until.is_empty() {
        return None;
    }
    let mut value = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        if body[i] == b'\\' {
            let escaped = *body.get(i + 1)?;
            if escaped != b'\\' && escaped != b'"' {
                return None;
            }
            value.push(escaped);
            i += 2;
        } else if body[i..].starts_with(until) {
            return Some((value, i));
        } else if body[i] == b'"' {
            return None;
        } else {
            value.push(body[i]);
            i += 1;
        }
    }
    None
}

/// `FsPath` contract: rooted at an rw ACL root, `.txt` suffix, at least one
/// name byte between root and suffix, no control bytes, no `..` segment
/// (the ACL gates by prefix; a `..` would let `/var/../etc/x.txt` escape
/// the rw roots it was checked against).
fn valid_fs_path(value: &[u8], max_len: usize) -> bool {
    let rooted = value.starts_with(b"/var/")
        || value.starts_with(b"/rec/")
        || value.starts_with(b"/sandbox/");
    rooted
        && value.ends_with(b".txt")
        && value.len() >= 10
        && value.len() <= max_len
        && value.iter().all(|&b| b >= 0x20 && b != 0x7f)
        && !value.windows(2).any(|w| w == b"..")
}

/// Strict ASCII unsigned parse; rejects empty, non-digit, and >6-digit
/// input (6 digits already exceeds every range here).
fn parse_ascii_uint(value: &[u8]) -> Option<usize> {
    if value.is_empty() || value.len() > 6 || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n = 0usize;
    for &d in value {
        n = n * 10 + usize::from(d - b'0');
    }
    Some(n)
}

fn valid_count(value: &[u8]) -> bool {
    matches!(parse_ascii_uint(value), Some(1..=25))
}

fn valid_interval_ms(value: &[u8]) -> bool {
    matches!(parse_ascii_uint(value), Some(100..=60000))
}

/// Split a `LabelList` value into its ≤4 trimmed labels, each a valid
/// `TextLine` of at most `max_len` bytes.  None on any violation (an empty
/// value splits into one empty label, which `valid_text_line` rejects).
fn split_labels(value: &[u8], max_len: usize) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for part in value.split(|&b| b == b',') {
        let label = cp::trim_spaces(part);
        if !valid_text_line(label, max_len) {
            return None;
        }
        out.push(label.to_vec());
        if out.len() > 4 {
            return None;
        }
    }
    Some(out)
}

/// True when `value` passes `kind`'s validator against `max_len`.
pub fn validate_value(kind: SlotKind, max_len: usize, value: &[u8]) -> bool {
    match kind {
        SlotKind::TextLine => valid_text_line(value, max_len),
        SlotKind::FsPath => valid_fs_path(value, max_len),
        SlotKind::Count => valid_count(value),
        SlotKind::LabelList => split_labels(value, max_len).is_some(),
        SlotKind::IntervalMs => valid_interval_ms(value),
        SlotKind::OptionalText => value.is_empty() || valid_text_line(value, max_len),
        SlotKind::UiText => valid_ui_text(value, max_len),
        SlotKind::Seconds => valid_interval_ms(value),
    }
}

// ── Rendering ───────────────────────────────────────────────────────────────

/// Append `value` as Python single-quoted string CONTENT (no surrounding
/// quotes): `\` and `'` escaped.  Validators keep control bytes out; a
/// stray one is blanked to a space rather than emitted raw (defence in
/// depth — a raw control byte inside the literal would corrupt the
/// template's Python).
fn append_py_sq_content(out: &mut Vec<u8>, value: &[u8]) {
    for &b in value {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\'' => out.extend_from_slice(b"\\'"),
            0x00..=0x1f | 0x7f => out.push(b' '),
            _ => out.push(b),
        }
    }
}

/// Render one slot's effective value (param when present and valid,
/// otherwise the trusted default) into its skeleton form.
fn slot_value_bytes(slot: &SlotSpec, params: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let raw = params
        .iter()
        .find(|(name, _)| name.as_slice() == slot.name.as_bytes())
        .map(|(_, value)| value.as_slice());
    let value = match raw {
        Some(v) if validate_value(slot.kind, slot.max_len, v) => v,
        _ => slot.default,
    };
    let mut out = Vec::new();
    match slot.kind {
        SlotKind::LabelList => {
            // The default is authored to pass its own validator; the
            // unwrap_or_else arm is unreachable in practice but keeps the
            // kernel panic-free if a skeleton edit ever breaks that.
            let labels =
                split_labels(value, slot.max_len).unwrap_or_else(|| alloc::vec![b"Info".to_vec()]);
            out.push(b'[');
            for (i, label) in labels.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b", ");
                }
                out.push(b'\'');
                append_py_sq_content(&mut out, label);
                out.push(b'\'');
            }
            out.push(b']');
        }
        // Numeric kinds substitute the bare digits (validator-passed).
        SlotKind::Count | SlotKind::IntervalMs => out.extend_from_slice(value),
        SlotKind::Seconds => {
            let ms = parse_ascii_uint(value).unwrap_or(1000);
            out.extend_from_slice(alloc::format!("{}", ms.div_ceil(1000)).as_bytes());
        }
        SlotKind::UiText => append_ui_content(&mut out, value),
        SlotKind::TextLine | SlotKind::OptionalText | SlotKind::FsPath => {
            append_py_sq_content(&mut out, value);
        }
    }
    out
}

/// Substitute every `{{slot}}` placeholder in the template's skeleton.
/// Unknown placeholders (a skeleton defect, not operator input) render as
/// empty rather than leaking `{{…}}` into generated Python, where the
/// terely-reporting runtime would turn it into an undebuggable failure.
pub fn render(id: TemplateId, params: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let spec = id.spec();
    let mut out = Vec::with_capacity(spec.skeleton.len() + 64);
    let mut rest = spec.skeleton;
    while let Some(open) = rest.windows(2).position(|w| w == b"{{") {
        out.extend_from_slice(&rest[..open]);
        let inner = open + 2;
        if let Some(close) = rest[inner..].windows(2).position(|w| w == b"}}") {
            let name = &rest[inner..inner + close];
            if let Some(slot) = spec.slots.iter().find(|s| s.name.as_bytes() == name) {
                out.extend_from_slice(&slot_value_bytes(slot, params));
            }
            rest = &rest[inner + close + 2..];
        } else {
            out.extend_from_slice(&rest[open..]);
            rest = &[];
            break;
        }
    }
    out.extend_from_slice(rest);
    out
}

/// Render with every slot at its default.
pub fn render_default(id: TemplateId) -> Vec<u8> {
    render(id, &[])
}

/// One slot's default as it is written into the skeleton, or `None` for a
/// name the template does not have.  Host tooling uses this (2026-12-08, the
/// editor's New App command): `assets/gui_templates/defaults.json` holds these
/// texts so a developer project starts from the same bytes `render_default`
/// produces, without a second renderer on the host.  A host test pins the
/// file to this function.
#[must_use]
pub fn default_slot_text(id: TemplateId, name: &str) -> Option<Vec<u8>> {
    id.spec()
        .slots
        .iter()
        .find(|slot| slot.name == name)
        .map(|slot| slot_value_bytes(slot, &[]))
}

// ── Refine menu ─────────────────────────────────────────────────────────────

/// What the operator can do with a GUI the session just built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefineChoice {
    Done,
    Reopen,
    Describe,
    Retry,
    Style,
    SwitchStyle,
}

/// The Refine picker's rows, in order (2026-11-28).  `Done` is always first:
/// it is where the cursor starts and what `1` picks on the serial console.
///
/// Only rows that can change something are offered.  A window rendered from
/// a builtin template is deterministic, so building it again gives the same
/// window, and nothing on that path reads a style request: `Retry` and
/// `Style` used to be listed there and did nothing visible.  They stay for
/// a script the model wrote, where a new attempt and a style request both
/// reach the author.  `Reopen` runs the saved script as it is (no rebuild),
/// so a closed window is one key away instead of a whole new build.
#[must_use]
pub fn refine_menu(
    template_built: bool,
    can_reopen: bool,
    firewall: bool,
) -> Vec<(RefineChoice, &'static str)> {
    let mut rows = Vec::new();
    rows.push((RefineChoice::Done, "Done - keep it"));
    if can_reopen {
        rows.push((RefineChoice::Reopen, "Open it again"));
    }
    rows.push((RefineChoice::Describe, "Change something (describe it)"));
    if !template_built {
        rows.push((RefineChoice::Retry, "Write it again (new attempt)"));
        rows.push((RefineChoice::Style, "Change the look..."));
    }
    if firewall {
        rows.push((RefineChoice::SwitchStyle, "Switch to the other style"));
    }
    rows
}

/// Collect the task's quoted spans (both quote styles; trimmed; 1..=64
/// bytes with at least one alphanumeric; unterminated quotes skipped —
/// same tolerance as `py_names::task_input_prompt_text`'s apostrophe
/// handling).  Capped at 8 spans.
fn quoted_spans(task: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < task.len() && out.len() < 8 {
        let Some(rel) = task[at..].iter().position(|&b| b == b'"' || b == b'\'') else {
            break;
        };
        let open = at + rel;
        let quote = task[open];
        let mut end = open + 1;
        while end < task.len() && task[end] != quote && task[end] != b'\n' {
            end += 1;
        }
        if end >= task.len() || task[end] != quote {
            at = open + 1;
            continue;
        }
        let content = cp::trim_spaces(&task[open + 1..end]);
        if !content.is_empty()
            && content.len() <= 64
            && content.iter().any(u8::is_ascii_alphanumeric)
        {
            out.push(content.to_vec());
        }
        at = end + 1;
    }
    out
}

/// First whitespace-delimited token that is a valid `FsPath`, if any.
/// Only TRAILING punctuation is stripped ("save to /var/x.txt.") — leading
/// punctuation must stay, because the leading `/` is what roots the path
/// (`trim_ascii_punctuation` would eat it and never match).
fn extract_fs_path(task: &[u8]) -> Option<Vec<u8>> {
    for token in task.split(|&b| b == b' ' || b == b'\t' || b == b'\n' || b == b'\r') {
        let mut end = token.len();
        while end > 0 && token[end - 1].is_ascii_punctuation() {
            end -= 1;
        }
        let token = &token[..end];
        if valid_fs_path(token, 96) {
            return Some(token.to_vec());
        }
    }
    None
}

/// All maximal ASCII digit runs in the task, capped at 8.
fn digit_runs(task: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < task.len() && out.len() < 8 {
        if task[i].is_ascii_digit() {
            let start = i;
            while i < task.len() && task[i].is_ascii_digit() {
                i += 1;
            }
            out.push(&task[start..i]);
        } else {
            i += 1;
        }
    }
    out
}

/// Keyword routing.  First hit wins; order is specificity — `text_editor`
/// is checked before `list_viewer` so "edit a text file" does not land on
/// the viewer, and `sysinfo_panel` before `status_board` so "system info"
/// is not claimed by the generic "status" needle.  Word-boundary needles
/// for the short/generic words (`form`, `status`) — the same
/// "ip" in "script" false-positive class that motivated
/// `contains_word_ascii_case` (2026-10-18).
fn route(task: &[u8]) -> TemplateId {
    route_keyword(task).unwrap_or(TemplateId::TextLogger)
}

/// Keyword routing without the default: `None` means no template claims
/// the task by name.  `match_request_confident` uses the distinction —
/// `route`'s `text_logger` fallback is right for the deterministic
/// last-resort path but would swallow every novel GUI request (a game, a
/// plot) if it ran ahead of the model.
fn route_keyword(task: &[u8]) -> Option<TemplateId> {
    // The operator named the template (2026-12-06, the clarify answer:
    // "... Use the calculator template").  Their word outranks every needle.
    if let Some(id) = named_template(task) {
        return Some(id);
    }
    // READING a code with the camera (2026-11-30 board: "check in and barcode
    // reader").  Ahead of the badge rule below, which DRAWS a code.
    if task_wants_barcode_scan(task) {
        return Some(TemplateId::Scanner);
    }
    // Real-time detection overlay (2026-12-09): a camera / video picture AND
    // a detection-style verb.  Both halves are required: "camera app" alone
    // or "detect" alone ("detect when the door opens") stays where it was.
    if task_wants_vision_overlay(task) {
        return Some(TemplateId::VisionOverlay);
    }
    // A code of what was typed (2026-11-04 board visitor badge).  A code with
    // no input ("show a qr code of the url") is not a form: the model's.
    if task_wants_barcode(task)
        && cp::prompt_has_any(task, &[b"field", b"name", b"enter", b"input", b"type"])
    {
        return Some(TemplateId::Badge);
    }
    // 3D windows (2026-11-28, the NXUI `view3d` widget).  Ahead of "form",
    // "view"/"show" and "selector", which would otherwise claim the same
    // sentence.  "3d" alone is not enough: "a 3d game" names no template and
    // stays the model's, so the task must also name something to look at.
    if cp::prompt_has_any(
        task,
        &[b"3d", b"3-d", b"three-d", b"three d", b"three-dimensional"],
    ) {
        if cp::contains_word_ascii_case(task, b"form")
            || cp::prompt_has_any(task, &[b"field", b"register", b"registration", b"check in"])
        {
            return Some(TemplateId::Form3d);
        }
        if cp::prompt_has_any(
            task,
            &[
                b"view",
                b"model",
                b"show",
                b"display",
                b"rotat",
                b"spin",
                b"shape",
                b"object",
                b"preview",
                b"canvas",
                b"window",
                b"cube",
                b"pyramid",
                b"sphere",
                b"cylinder",
                b"cone",
                b"torus",
                b"bladder",
                b"colon",
            ],
        ) {
            return Some(TemplateId::Viewer3d);
        }
    }
    // Calculator first (2026-10-29): board "write a script where the gui is a
    // calculator" had no template, so the 1.5B emitter free-synthesized and
    // dropped a different `_gui` contract item on each of 3 repairs.
    // "calculat" stem (2026-12-06 board: "gui where to do calculation" got
    // text_logger from the keyword fallback, the gate prefix being uncached):
    // calculator, calculation, calculate, calculating.
    if cp::contains_ascii_case(task, b"calculat") || cp::contains_word_ascii_case(task, b"calc") {
        return Some(TemplateId::Calculator);
    }
    // The 2026-11-27 windows: each is named by a word no older template
    // claims, and they sit ahead of the broad needles below ("timer" is the
    // stopwatch's, "status" the status board's, "form" the form's).
    if cp::prompt_has_any(task, &[b"checklist", b"check list", b"to-do", b"todo"]) {
        return Some(TemplateId::Checklist);
    }
    if cp::prompt_has_any(task, &[b"countdown", b"count down"]) {
        return Some(TemplateId::Countdown);
    }
    if cp::contains_word_ascii_case(task, b"poll")
        || cp::prompt_has_any(task, &[b"vote", b"voting", b"survey", b"tally"])
    {
        return Some(TemplateId::Poll);
    }
    if cp::prompt_has_any(
        task,
        &[
            b"dropdown",
            b"drop-down",
            b"drop down",
            b"picker",
            b"selector",
        ],
    ) {
        return Some(TemplateId::Selector);
    }
    if cp::prompt_has_any(
        task,
        &[b"keypad", b"key pad", b"numpad", b"number pad", b"pin pad"],
    ) {
        return Some(TemplateId::Keypad);
    }
    if cp::prompt_has_any(task, &[b"menu", b"dashboard"]) {
        return Some(TemplateId::MenuDashboard);
    }
    if cp::contains_ascii_case(task, b"confirm") || cp::contains_ascii_case(task, b"are you sure") {
        return Some(TemplateId::ConfirmDialog);
    }
    if cp::prompt_has_any(task, &[b"editor", b"edit text"]) {
        return Some(TemplateId::TextEditor);
    }
    if (cp::contains_ascii_case(task, b"view") || cp::contains_ascii_case(task, b"show"))
        && cp::prompt_has_any(task, &[b"file", b"log"])
    {
        return Some(TemplateId::ListViewer);
    }
    if cp::contains_word_ascii_case(task, b"form") {
        return Some(TemplateId::Form);
    }
    // Check-in / registration intake (2026-11-24 board DigiCyst): "gui takes
    // visitor information for check in" hit no keyword and fell to the
    // text_logger default - one anonymous line, no named fields, nothing a
    // reception desk could use.  Intake wording is a form (named fields,
    // saved); a code of what was typed is still badge's (the barcode check
    // above runs first).  Bare "visitor" is NOT a needle: "visitor names
    // saved to a file" wants the appending text_logger, not an overwriting
    // form.
    if cp::prompt_has_any(
        task,
        &[
            b"check in",
            b"check-in",
            b"checkin",
            b"registration",
            b"register",
        ],
    ) {
        return Some(TemplateId::Form);
    }
    if cp::contains_ascii_case(task, b"counter") {
        return Some(TemplateId::Counter);
    }
    if cp::contains_ascii_case(task, b"clock") {
        return Some(TemplateId::ClockPanel);
    }
    if cp::contains_ascii_case(task, b"sysinfo") || cp::contains_ascii_case(task, b"system info") {
        return Some(TemplateId::SysinfoPanel);
    }
    if cp::contains_word_ascii_case(task, b"status") {
        return Some(TemplateId::StatusBoard);
    }
    if cp::prompt_has_any(task, &[b"alert", b"message"]) {
        return Some(TemplateId::AlertBox);
    }
    if cp::contains_ascii_case(task, b"progress") {
        return Some(TemplateId::ProgressDemo);
    }
    if cp::prompt_has_any(task, &[b"settings", b"toggles"]) {
        return Some(TemplateId::SettingsToggles);
    }
    if cp::prompt_has_any(task, &[b"stopwatch", b"timer"]) {
        return Some(TemplateId::Stopwatch);
    }
    // Text input echoed back on screen (2026-10-30 board: "the gui takes
    // inputs text and print on the screen" got text_logger, which writes a
    // file nobody asked for).  After every named template, before the
    // file-saving default; any save/file/log wording keeps text_logger.
    if cp::prompt_has_any(task, &[b"print", b"echo", b"on the screen"])
        && !cp::prompt_has_any(task, &[b"save", b"file", b"log", b"store", b"/var/"])
    {
        return Some(TemplateId::EchoPanel);
    }
    None
}

/// Match an operator task description to a template and extract heuristic
/// parameters from the query text (ASCII-case-insensitive throughout):
/// `"quoted text"` spans fill the `TextLine` slots in declaration order
/// (title first), a `/var|/rec|/sandbox/…​.txt` token fills the `FsPath`
/// slot, digit runs fill the `Count`/`IntervalMs` slots.
///
/// Guard semantics mirror the deterministic-template dispatch in `cli.rs`:
/// a request that explicitly names the console/terminal as the medium
/// (`console_predicates::task_explicitly_console` — the 2026-10-18 board
/// incident where a terminal echo-script request launched the GUI text
/// app) is never claimed, and every template requires GUI intent
/// (`console_predicates::task_requests_gui`).  `text_logger` is the
/// GUI-intent fallback when no keyword routes elsewhere — it is the
/// existing default GUI app (`CONSOLE_GUI_NATIVE_TEXT_APP`).
pub fn match_request(task: &[u8]) -> Option<(TemplateId, Params)> {
    if cp::task_explicitly_console(task) || !cp::task_requests_gui(task) {
        return None;
    }
    // 2026-11-30 board: "gui check in and barcode reader" got a plain `form`
    // here because this last-resort path never ran `template_fits` (only the
    // confident and gate paths did).  A task no template can do is the
    // model's, or an honest refusal, never a look-alike that cannot do it.
    let routed = route(task);
    // Only the barcode half of `template_fits`: the text_logger fallback for
    // other novel tasks (a game) is the pinned last-resort behaviour.
    if !template_fits_barcode(routed, task) {
        return None;
    }
    let (id, mut params) = build_match(routed, task);
    finish_params(id, task, &mut params);
    Some((id, params))
}

/// "<name> template" anywhere in the task, the name as registered or with
/// spaces for underscores.
fn named_template(task: &[u8]) -> Option<TemplateId> {
    TEMPLATES.iter().find_map(|spec| {
        let plain = alloc::format!("{} template", spec.name);
        let spaced = plain.replace('_', " ");
        (cp::contains_ascii_case(task, plain.as_bytes())
            || cp::contains_ascii_case(task, spaced.as_bytes()))
        .then_some(spec.id)
    })
}

/// A GUI request nothing but the `text_logger` last resort would claim: no
/// keyword names a template and it is not plainly a typed-text app.  With no
/// model to decide (gate and synthesis prefixes both uncached) the console
/// ASKS instead of guessing (2026-12-06 board: "gui where to do calculation"
/// silently opened a text logger; owner: "it should ask if this is not
/// clear").
#[must_use]
pub fn request_is_unclear(task: &[u8]) -> bool {
    route_keyword(task).is_none()
        && match_request(task).is_some()
        && match_request_confident(task).is_none()
}

/// The names the clarify question offers, numbered: "1 `text_logger`, 2 ...".
#[must_use]
pub fn clarify_names() -> alloc::string::String {
    let mut out = alloc::string::String::new();
    for (i, spec) in TEMPLATES.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&alloc::format!("{} {}", i + 1, spec.name));
    }
    out
}

/// The template a clarify answer picks by number or by name, if any.
#[must_use]
pub fn clarify_pick(answer: &[u8]) -> Option<TemplateId> {
    let text = core::str::from_utf8(answer).ok()?.trim();
    if let Ok(n) = text.parse::<usize>() {
        return TEMPLATES.get(n.checked_sub(1)?).map(|s| s.id);
    }
    let wanted = text.replace(' ', "_");
    TEMPLATES
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&wanted))
        .map(|s| s.id)
}

/// Fold a clarify answer into the request for the rebuild: a picked template
/// is named so `route_keyword` takes it, any other text refines the request
/// (and is asked about again when it is still unclear).
#[must_use]
pub fn clarify_fold(request: &[u8], answer: &[u8]) -> Vec<u8> {
    let mut out = request.to_vec();
    match clarify_pick(answer) {
        Some(id) => {
            out.extend_from_slice(b". Use the ");
            out.extend_from_slice(id.spec().name.as_bytes());
            out.extend_from_slice(b" template");
        }
        None => {
            out.extend_from_slice(b". ");
            out.extend_from_slice(answer.trim_ascii());
        }
    }
    out
}

/// Template names for a held question's hint, comma-separated.
#[must_use]
pub fn names_line() -> alloc::string::String {
    let mut out = alloc::string::String::new();
    for (i, spec) in TEMPLATES.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(spec.name);
    }
    out
}

/// The template a non-GUI request's keywords point at, if any ("count the
/// people at the door" -> counter): what a no-route question offers.
#[must_use]
pub fn related_template(request: &[u8]) -> Option<&'static TemplateSpec> {
    route_keyword(request).map(TemplateId::spec)
}

/// A held question answered with a template NAME (2026-12-08: the console's
/// questions connect to the GUI templates): the GUI request that builds it.
/// The original words ride along so slot values are read from them, unless
/// the original named no task.  A number is never a template here: numbers
/// pick from the question's own list.  `None` = the reply names no template.
#[must_use]
pub fn held_template_request(original: &[u8], reply: &[u8]) -> Option<Vec<u8>> {
    let reply = reply.trim_ascii();
    if reply.is_empty() || reply.iter().all(u8::is_ascii_digit) {
        return None;
    }
    clarify_pick(reply)?;
    let mut base = b"gui app".to_vec();
    if !cp::script_request_names_no_task(original) && !original.trim_ascii().is_empty() {
        base.extend_from_slice(b" for ");
        base.extend_from_slice(original.trim_ascii());
    }
    Some(clarify_fold(&base, reply))
}

/// Largest script handed to the code model as a starting point.  The cached
/// GUI system prefix is about 1,970 tokens of the 4,096-token window
/// (2026-12-05), which leaves about 2,100 for the task, the script and the
/// reply; the reply is the script again plus the change.  2,400 bytes is
/// about 800 tokens in and under 1,100 out.  `counter`, `stopwatch`,
/// `text_logger` and `echo_panel` fit; `scanner` does not and is written
/// from scratch instead.  Size is not the only test: `customize_base` also
/// refuses a skeleton whose document is a `_DOC` variable (`calculator`,
/// `countdown`, `form`), whatever its size.
pub const CUSTOMIZE_BASE_MAX: usize = 2400;

/// The script the code model starts from when the gate said no template does
/// ALL the task asks but a keyword names the closest one ("calculator with a
/// history list"): that template, rendered with the task's own values.
/// Editing a working window is a far smaller job for a 1.5B model than
/// writing one (2026-12-06, owner: "our code model should be able to
/// customize the code and gui to meet request needs").
#[must_use]
pub fn customize_base(task: &[u8]) -> Option<(TemplateId, Vec<u8>)> {
    if cp::task_explicitly_console(task) || !cp::task_requests_gui(task) {
        return None;
    }
    let (id, mut params) = build_match(route_keyword(task)?, task);
    finish_params(id, task, &mut params);
    let body = render(id, &params);
    // The window must be an inline literal: a skeleton that assembles its
    // document in a variable (`calculator`, `countdown`) cannot pass the
    // model-script review after the edit, which reads the document before
    // the script runs.
    let inline = [&b".load(r'''"[..], b".load('''"]
        .iter()
        .any(|needle| cp::contains_ascii_case(&body, needle));
    (inline && body.len() <= CUSTOMIZE_BASE_MAX).then_some((id, body))
}

/// Like `match_request`, but only claims tasks a template genuinely fits:
/// a keyword routed it, or it is plainly a typed-text app (the
/// `text_logger` default).  Anything else (a game, a chart, ...) returns
/// `None` so the model gets to write code instead of being pre-empted by
/// the GUI-intent fallback.  2026-10-30: dispatched ahead of local
/// synthesis — the 1.5B emitter dropped a different `_gui` contract item on
/// each of three repairs for a request a template serves in zero decode steps.
pub fn match_request_confident(task: &[u8]) -> Option<(TemplateId, Params)> {
    if cp::task_explicitly_console(task) || !cp::task_requests_gui(task) {
        return None;
    }
    let id = match route_keyword(task) {
        Some(id) => id,
        None if cp::prompt_has_any(
            task,
            // "note" (2026-11-04 host eval): "gui that takes notes and saves
            // them to a file" is the gate prompt's own text_logger example, but
            // a ruled-out text_editor pick left it with no keyword route.
            &[
                b"input", b"type", b"typed", b"text", b"enter", b"name", b"note",
            ],
        ) =>
        {
            TemplateId::TextLogger
        }
        None => return None,
    };
    if !template_fits(id, task) {
        return None;
    }
    let (id, mut params) = build_match(id, task);
    finish_params(id, task, &mut params);
    Some((id, params))
}

/// Barcode/QR wording (2026-11-04 board: "2x text fields to capture first
/// name and last name ... then generate barcode on gui" got `text_logger` via
/// the "text"/"name" fallback - one line of text, no barcode).  Only `badge`
/// draws a code, so such a task is `badge`'s or the model's (NXUI `barcode`
/// widget), never another template's.
fn task_wants_barcode(task: &[u8]) -> bool {
    cp::prompt_has_any(
        task,
        &[
            b"barcode",
            b"bar code",
            b"qr code",
            b"qr-code",
            b"qrcode",
            b"data matrix",
            b"datamatrix",
            b"code128",
            b"code 128",
        ],
    ) || cp::contains_word_ascii_case(task, b"qr")
}

/// READING a code (2026-11-30 board: "check in and barcode reader"): a
/// camera/scanner task, the opposite of `badge`, which only draws a code of
/// typed text.  Only `scanner` reads codes (Code 128, EAN/UPC, QR).
fn task_wants_barcode_scan(task: &[u8]) -> bool {
    (task_wants_barcode(task) || cp::prompt_has_any(task, &[b"upc", b"ean"]))
        && cp::prompt_has_any(
            task,
            &[
                b"reader",
                b"scanner",
                b"scan ",
                b"scans",
                b"scanning",
                b"decode",
                b"read the",
                b"reads ",
                b"picture",
                b"photo",
                b"camera",
                b"webcam",
            ],
        )
}

/// A live picture with detection layers: names a camera / video / scope feed
/// and asks to detect, segment or describe what is in it.
fn task_wants_vision_overlay(task: &[u8]) -> bool {
    cp::prompt_has_any(
        task,
        &[
            b"camera",
            b"webcam",
            b"video",
            b"endoscop",
            b"scope feed",
            b"live feed",
            b"hdmi",
        ],
    ) && cp::prompt_has_any(
        task,
        &[
            b"detect",
            b"detection",
            b"bounding box",
            b"segment",
            b"overlay",
            b"describe",
            b"caption",
        ],
    )
}

/// The barcode half of `template_fits`.
fn template_fits_barcode(id: TemplateId, task: &[u8]) -> bool {
    (!task_wants_barcode_scan(task) || id == TemplateId::Scanner)
        && (!task_wants_barcode(task) || matches!(id, TemplateId::Badge | TemplateId::Scanner))
}

/// Output no skeleton draws at all: every template is text, buttons and
/// bars, so a chart, plot or game is the model's (NXUI `canvas`).
fn task_wants_drawing(task: &[u8]) -> bool {
    [&b"chart"[..], b"plot", b"game"]
        .iter()
        .any(|w| cp::contains_word_ascii_case(task, w))
}

/// Can template `id` do everything the task names?  Checked on every route,
/// the gate's included: a form that cannot show the barcode is still not what
/// was asked.
fn template_fits(id: TemplateId, task: &[u8]) -> bool {
    !task_wants_drawing(task)
        && template_fits_barcode(id, task)
        && (!task_wants_file_save(task) || id.spec().slots.iter().any(|s| s.name == "save_path"))
}

/// The task asks for what was entered to be kept in a file (2026-11-04 board:
/// "... generate barcode afterward. it should also save the inputs in a text
/// file" ran a badge that saved nothing and still closed `success`).  Both a
/// keeping verb and a file are needed: "buttons save and cancel" is a menu.
fn task_wants_file_save(task: &[u8]) -> bool {
    cp::prompt_has_any(
        task,
        &[b"save", b"store", b"persist", b"write to", b"record"],
    ) && cp::prompt_has_any(task, &[b"file", b".txt", b"/var/", b"/rec/", b"/sandbox/"])
}

/// The synthesis gate's routing for a GUI task (2026-11-02,
/// operator directive: "we need llm gate decides").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateRoute {
    /// Render this builtin template.
    Template(TemplateId),
    /// A patient-monitoring screen (2026-11-05, medical GUI phase 2b): NOT a
    /// `TEMPLATES` entry — it is never rendered as a Python skeleton.  The
    /// caller hands it to the medical preset pipeline (`monitor` verb's
    /// route/customise flow) with the gate's `preset` + `changes` params.
    Monitor,
    /// No template fits: the model writes the script.
    Model,
}

/// Interpret the gate's `gui_template` token.  `None` (unknown name, junk)
/// is an abstention: the caller falls back to `match_request_confident`.
pub fn gate_route(token: &[u8]) -> Option<GateRoute> {
    if token == b"none" {
        return Some(GateRoute::Model);
    }
    if token == b"monitor" {
        return Some(GateRoute::Monitor);
    }
    TemplateId::from_name(token).map(GateRoute::Template)
}

/// Bind a gate-chosen template to its params, under the same guards as
/// `match_request`: the gate picks among templates, but it cannot turn an
/// explicit console request into a GUI app.
///
/// Values the task states literally (quoted text, a path, a number) come
/// first and `render` takes the first valid entry per slot, so the operator's
/// own words beat the gate's reading of them (the 2026-10-24/25 corroboration
/// rule: task text is ground truth).  `gate_params` fills what the heuristics
/// cannot see; a slot neither knows keeps its default.
pub fn match_gate_choice(
    id: TemplateId,
    task: &[u8],
    gate_params: Params,
) -> Option<(TemplateId, Params)> {
    if cp::task_explicitly_console(task) || !cp::task_requests_gui(task) {
        return None;
    }
    let (id, mut params) = build_match(id, task);
    params.extend(gate_params);
    finish_params(id, task, &mut params);
    Some((id, params))
}

/// A gate-chosen template the task itself rules out.  `list_viewer` only shows
/// a file that already exists, so without a path in the task it cannot be what
/// was asked: the real 0.5B picks it for "gui takes text ... save into a file"
/// and invents a path to view.  Corroboration rule again (task text is ground
/// truth), and the same shape as `describe`'s `no->yes`.
///
/// `text_editor` (2026-11-03 board): the 0.5B picks it for "gui takes text
/// inputs as full name and print them on the screen. save also in a file" -
/// "text" + "file" reads as an editor to it - and the operator gets a blank
/// multi-line notepad that shows nothing back until ESC.  Without editing
/// wording in the task it is not what was asked; the keyword route lands on
/// `text_logger`, which shows each entry on screen and appends it to the file.
fn task_rules_out(id: TemplateId, task: &[u8]) -> bool {
    match id {
        TemplateId::ListViewer => extract_fs_path(task).is_none(),
        TemplateId::TextEditor => !cp::prompt_has_any(
            task,
            &[
                b"edit",
                b"notepad",
                b"multi-line",
                b"multiline",
                b"multiple lines",
            ],
        ),
        _ => false,
    }
}

/// A gate `title` that names the app it ruled out ("Text Editor" for a
/// `text_editor` pick) describes the wrong app; the template that actually
/// renders keeps its own default instead.  Any other title is the gate's
/// reading of the task and stays ("Text Input" on a ruled-out `list_viewer`).
fn drop_rejected_title(rejected: TemplateId, params: &mut Params) {
    let Some(kind) = rejected.spec().name.rsplit('_').next() else {
        return;
    };
    params.retain(|(name, value)| {
        name.as_slice() != b"title" || !cp::contains_ascii_case(value, kind.as_bytes())
    });
}

/// The full GUI routing decision (2026-11-02): the gate's template and slots
/// when it chose one the task does not rule out; keyword routing when the gate
/// abstained or its choice was ruled out (still using whatever slots the gate
/// wrote, read against the template that actually renders); None when the gate
/// hands the task to the model or the task is not a GUI request.
pub fn resolve_gate_route(
    route: Option<GateRoute>,
    task: &[u8],
    gate_params: &[u8],
) -> Option<(TemplateId, Params)> {
    let (chosen, rejected) = match route {
        Some(GateRoute::Model) => return None,
        // `Monitor` has no TemplateId: callers (cli's synthesis dispatch)
        // intercept it before this fn and hand it to the medical pipeline.
        // Reaching here means a missed intercept — abstain to the keyword
        // fallback rather than misrendering it as a template.
        Some(GateRoute::Monitor) => return None,
        Some(GateRoute::Template(id)) if !task_rules_out(id, task) && template_fits(id, task) => {
            (id, None)
        }
        Some(GateRoute::Template(id)) => (match_request_confident(task)?.0, Some(id)),
        None => (match_request_confident(task)?.0, None),
    };
    let mut slots = parse_gate_params(chosen, gate_params);
    if let Some(rejected) = rejected {
        drop_rejected_title(rejected, &mut slots);
    }
    match_gate_choice(chosen, task, slots)
}

/// Read the gate's `params` object (`synth_gate::gui_params_object`) against
/// the chosen template's slots (2026-11-02, operator: the gate should select
/// the template AND fill its params; board "visitor registry" transcript).
///
/// Lenient per slot, unlike the all-or-nothing `parse_llm_params`: the route
/// is already decided and a 0.5B that gets one slot wrong must not cost the
/// others, so an unknown slot or a value failing its validator is dropped and
/// that slot keeps its default.  The validators are the security boundary
/// either way - nothing here reaches Python unchecked.  A JSON array is
/// accepted for a `LabelList` slot because that is how a weak model naturally
/// writes a list.
pub fn parse_gate_params(id: TemplateId, object: &[u8]) -> Params {
    let spec = id.spec();
    let mut params: Params = Vec::new();
    let Some(value) = core::str::from_utf8(object)
        .ok()
        .and_then(|text| json_lite::parse(text).ok())
    else {
        return params;
    };
    for (key, val) in value.as_obj().unwrap_or(&[]) {
        let Some(slot) = spec.slots.iter().find(|s| s.name == key.as_str()) else {
            continue;
        };
        let bytes = match (slot.kind, val.str_array()) {
            (SlotKind::LabelList, Some(items)) => Some(items.join(",").into_bytes()),
            _ => json_slot_value(slot, val),
        };
        if let Some(bytes) = bytes.filter(|b| validate_value(slot.kind, slot.max_len, b)) {
            params.push((slot.name.as_bytes().to_vec(), bytes));
        }
    }
    // Badge too (2026-11-04 board): a gate whose text_logger pick was ruled
    // out wrote the one field as `"label":"Full Name"`.
    if matches!(id, TemplateId::Form | TemplateId::Badge) {
        assign_form_field_list(spec, &value, &mut params);
    }
    params
}

/// Hand a `form` reply's field LIST out to `field1..3`.  The real 0.5B writes
/// the three fields as `"labels":"Name, Age, Room"` or `"fields":[...]` about
/// as often as `field1..3` (2026-11-02 host sample, 9 form tasks), and dropping
/// those left a "Patient Information" form asking for First name / Last name /
/// Note.  Explicit `fieldN` values keep their slots.  The skeleton has exactly
/// three fields, so a longer list keeps the first three; `describe_params`
/// shows the operator what the form really asks for.
fn assign_form_field_list(spec: &TemplateSpec, value: &json_lite::Value, params: &mut Params) {
    let Some(list) = value
        .get("labels")
        .or_else(|| value.get("fields"))
        .or_else(|| value.get("label"))
    else {
        return;
    };
    let items: Vec<Vec<u8>> = match (list.as_str(), list.str_array()) {
        (Some(text), _) => text
            .as_bytes()
            .split(|&b| b == b',')
            .map(<[u8]>::to_vec)
            .collect(),
        (None, Some(items)) => items.into_iter().map(String::into_bytes).collect(),
        (None, None) => return,
    };
    let mut items = items.iter().filter_map(|item| {
        let item = cp::trim_spaces(item);
        // "Pulse, and Temperature" splits into "and Temperature".
        let item = match item.get(..4) {
            Some(head) if cp::equals_ascii_case(head, b"and ") => cp::trim_spaces(&item[4..]),
            _ => item,
        };
        // The model lists the template's own slot names too ("save_path").
        let is_slot_name = spec.slots.iter().any(|s| s.name.as_bytes() == item);
        (!is_slot_name).then_some(item)
    });
    for slot in spec.slots.iter().filter(|s| s.name.starts_with("field")) {
        if params
            .iter()
            .any(|(name, _)| name.as_slice() == slot.name.as_bytes())
        {
            continue;
        }
        let Some(item) = items.find(|item| validate_value(slot.kind, slot.max_len, item)) else {
            return;
        };
        params.push((slot.name.as_bytes().to_vec(), item.to_vec()));
    }
}

/// One-line `slot=value` rendering of what a template will actually use, with
/// slots that fell back marked `(default)`.  Values are validated, so they
/// carry no control bytes and are safe on the serial console.
pub fn describe_params(id: TemplateId, params: &[(Vec<u8>, Vec<u8>)]) -> String {
    let mut out = String::new();
    for slot in id.spec().slots {
        let given = params.iter().find(|(name, value)| {
            name.as_slice() == slot.name.as_bytes()
                && validate_value(slot.kind, slot.max_len, value)
        });
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(slot.name);
        out.push('=');
        let value = given.map_or(slot.default, |(_, value)| value.as_slice());
        out.push_str(&String::from_utf8_lossy(value));
        if given.is_none() {
            out.push_str(" (default)");
        }
    }
    out
}

/// Trust-by-recomputation for the gated runner: the name of the template
/// whose render reproduces `body` byte-for-byte from the slot values read
/// back out of it.  `render` re-validates every value (an invalid one falls
/// back to the default, and the comparison then fails), so a trusted body is
/// exactly a skeleton plus validated slots - which is the property that
/// matters, and which holds wherever the values came from.  Since 2026-11-02
/// they may come from the gate, so they can no longer be re-derived from the
/// task text.  The security scan still runs on the body at the call site.
pub fn trusted_render_name(task: &[u8], body: &[u8]) -> Option<&'static str> {
    if cp::task_explicitly_console(task) || !cp::task_requests_gui(task) {
        return None;
    }
    TEMPLATES.iter().find_map(|spec| {
        let params = recover_params(spec, body)?;
        (body == render(spec.id, &params)).then_some(spec.name)
    })
}

/// Read one Python single-quoted string content from the start of `body`,
/// undoing `append_py_sq_content`, up to the first unescaped occurrence of
/// `until`.  Returns (value, bytes consumed).
fn read_sq_content(body: &[u8], until: &[u8]) -> Option<(Vec<u8>, usize)> {
    if until.is_empty() {
        return None;
    }
    let mut value = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        if body[i] == b'\\' {
            let escaped = *body.get(i + 1)?;
            if escaped != b'\\' && escaped != b'\'' {
                return None;
            }
            value.push(escaped);
            i += 2;
        } else if body[i..].starts_with(until) {
            return Some((value, i));
        } else if body[i] == b'\'' {
            return None;
        } else {
            value.push(body[i]);
            i += 1;
        }
    }
    None
}

/// Inverse of `slot_value_bytes`: read one rendered slot value from the start
/// of `body`.  `next` is the skeleton literal that follows the placeholder.
fn read_slot_value(kind: SlotKind, body: &[u8], next: &[u8]) -> Option<(Vec<u8>, usize)> {
    match kind {
        SlotKind::TextLine | SlotKind::OptionalText | SlotKind::FsPath => {
            read_sq_content(body, next)
        }
        SlotKind::Count | SlotKind::IntervalMs => {
            let n = body.iter().take_while(|b| b.is_ascii_digit()).count();
            Some((body[..n].to_vec(), n))
        }
        SlotKind::Seconds => {
            let n = body.iter().take_while(|b| b.is_ascii_digit()).count();
            let secs = parse_ascii_uint(&body[..n])?;
            Some((alloc::format!("{}", secs * 1000).into_bytes(), n))
        }
        SlotKind::UiText => read_ui_content(body, next),
        SlotKind::LabelList => {
            let mut at = 1usize;
            let mut joined = Vec::new();
            if body.first() != Some(&b'[') {
                return None;
            }
            loop {
                if body.get(at) != Some(&b'\'') {
                    return None;
                }
                at += 1;
                let (label, used) = read_sq_content(&body[at..], b"'")?;
                joined.extend_from_slice(&label);
                at += used + 1;
                if body[at..].starts_with(b", ") {
                    joined.push(b',');
                    at += 2;
                } else if body.get(at) == Some(&b']') {
                    return Some((joined, at + 1));
                } else {
                    return None;
                }
            }
        }
    }
}

/// Walk `spec`'s skeleton over `body`, collecting the slot values that sit in
/// its placeholders.  None as soon as a literal differs.  Same placeholder
/// scan as `render`; the caller's byte comparison against a fresh render is
/// the actual check, so this only has to fail closed.
fn recover_params(spec: &TemplateSpec, body: &[u8]) -> Option<Params> {
    let mut params: Params = Vec::new();
    let mut rest = spec.skeleton;
    let mut at = 0usize;
    while let Some(open) = rest.windows(2).position(|w| w == b"{{") {
        if !body[at..].starts_with(&rest[..open]) {
            return None;
        }
        at += open;
        let inner = open + 2;
        let close = rest[inner..].windows(2).position(|w| w == b"}}")?;
        let name = &rest[inner..inner + close];
        rest = &rest[inner + close + 2..];
        if let Some(slot) = spec.slots.iter().find(|s| s.name.as_bytes() == name) {
            let next_end = rest
                .windows(2)
                .position(|w| w == b"{{")
                .unwrap_or(rest.len());
            let (value, used) = read_slot_value(slot.kind, &body[at..], &rest[..next_end])?;
            at += used;
            if !params.iter().any(|(n, _)| n.as_slice() == name) {
                params.push((name.to_vec(), value));
            }
        }
    }
    (&body[at..] == rest).then_some(params)
}

fn build_match(id: TemplateId, task: &[u8]) -> (TemplateId, Params) {
    let spec = id.spec();
    let mut params: Params = Vec::new();

    // Quoted spans → TextLine slots in declaration order.
    let mut quotes = quoted_spans(task).into_iter();
    for slot in spec.slots.iter().filter(|s| {
        matches!(
            s.kind,
            SlotKind::TextLine | SlotKind::OptionalText | SlotKind::UiText
        )
    }) {
        let Some(q) = quotes.next() else { break };
        if valid_text_line(&q, slot.max_len) {
            params.push((slot.name.as_bytes().to_vec(), q));
        }
    }

    // FsPath slot ← first valid path token in the task.
    if let Some(slot) = spec.slots.iter().find(|s| s.kind == SlotKind::FsPath) {
        if let Some(path) = extract_fs_path(task) {
            if valid_fs_path(&path, slot.max_len) {
                params.push((slot.name.as_bytes().to_vec(), path));
            }
        }
    }

    // Numeric slots ← digit runs (first run inside each slot's range).
    let digits = digit_runs(task);
    for slot in spec.slots {
        let ok = match slot.kind {
            SlotKind::Count => digits.iter().find(|d| valid_count(d)),
            SlotKind::IntervalMs | SlotKind::Seconds => {
                digits.iter().find(|d| valid_interval_ms(d))
            }
            _ => None,
        };
        if let Some(d) = ok {
            params.push((slot.name.as_bytes().to_vec(), d.to_vec()));
        }
    }
    if id == TemplateId::Badge {
        badge_task_params(task, &mut params);
    }
    if id == TemplateId::EchoPanel {
        if let Some(label) = task_input_label(task) {
            params.push((b"label".to_vec(), label));
        }
    }
    // A shape the task names is the one shown first ("3d viewer of a torus").
    if matches!(id, TemplateId::Viewer3d | TemplateId::Form3d) {
        if let Some(model) = VIEW3D_MODEL_WORDS
            .iter()
            .find(|m| cp::contains_word_ascii_case(task, m))
        {
            params.retain(|(n, _)| n.as_slice() != b"model");
            params.push((b"model".to_vec(), model.to_vec()));
        }
    }
    (id, params)
}

/// The `view3d` builtin models, as task words.  Kept equal to
/// `ui_markup::VIEW3D_MODELS` by a host test; this module stays a near-leaf
/// and does not import the parser.
pub const VIEW3D_MODEL_WORDS: &[&[u8]] = &[
    b"cube",
    b"pyramid",
    b"sphere",
    b"cylinder",
    b"cone",
    b"torus",
    b"bladder",
    b"colon",
];

/// Words in front of "input" that say nothing about WHAT is typed ("takes
/// user input", "text input"): the input keeps its generic label.
const INPUT_LABEL_GENERIC: &[&[u8]] = &[
    b"text",
    b"user",
    b"keyboard",
    b"line",
    b"string",
    b"typed",
    b"some",
    b"any",
    b"my",
    b"your",
    b"single",
    b"one",
];

/// Verbs that introduce the input ("TAKES full name input"); they end the
/// name the same way a `FIELD_NAME_STOP` word does.
const INPUT_LABEL_VERBS: &[&[u8]] = &[
    b"takes", b"take", b"taking", b"gets", b"get", b"reads", b"read", b"accepts", b"accept",
    b"asks", b"ask", b"wants", b"needs", b"has", b"have", b"and", b",",
];

/// What the task calls the typed value, from the noun phrase right in front
/// of "input": "takes full name input" -> "Full name".  One to three words;
/// a generic word or a longer run is prose, not a name, and yields nothing.
fn task_input_label(task: &[u8]) -> Option<Vec<u8>> {
    let words = task_words(task);
    let at = words
        .iter()
        .position(|w| w.as_slice() == b"input" || w.as_slice() == b"inputs")?;
    let mut name: Vec<&[u8]> = Vec::new();
    for word in words[..at].iter().rev().map(Vec::as_slice) {
        if FIELD_NAME_STOP.contains(&word) || INPUT_LABEL_VERBS.contains(&word) {
            break;
        }
        if INPUT_LABEL_GENERIC.contains(&word) || name.len() == 3 {
            return None;
        }
        name.push(word);
    }
    if name.is_empty() {
        return None;
    }
    name.reverse();
    let mut label = name.join(&b' ');
    label[0] = label[0].to_ascii_uppercase();
    validate_value(SlotKind::UiText, 24, &label).then_some(label)
}

/// The words of `task`, lower-cased, with surrounding punctuation trimmed;
/// a trailing comma is kept as a separate "," word because it ends a name in
/// a field list ("fields name, room and bed").
fn task_words(task: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for raw in task.split(u8::is_ascii_whitespace) {
        let comma = raw.last() == Some(&b',');
        let word = cp::trim_ascii_punctuation(raw);
        if !word.is_empty() {
            out.push(word.to_ascii_lowercase());
        }
        if comma {
            out.push(b",".to_vec());
        }
    }
    out
}

/// Words that end a field name in the task: verbs of what the app does next,
/// articles and prepositions ("one field full name AND GENERATE barcode",
/// "fields TO capture ...").  A name is a short noun phrase, so anything
/// else in the run is part of it.
const FIELD_NAME_STOP: &[&[u8]] = &[
    b"a",
    b"an",
    b"the",
    b"then",
    b"to",
    b"that",
    b"which",
    b"with",
    b"where",
    b"who",
    b"on",
    b"in",
    b"into",
    b"of",
    b"it",
    b"its",
    b"is",
    b"are",
    b"as",
    b"by",
    b"from",
    b"for",
    b"generate",
    b"generates",
    b"generated",
    b"generating",
    b"create",
    b"creates",
    b"make",
    b"makes",
    b"save",
    b"saves",
    b"saved",
    b"saving",
    b"store",
    b"stores",
    b"stored",
    b"show",
    b"shows",
    b"display",
    b"displays",
    b"print",
    b"prints",
    b"afterward",
    b"afterwards",
    b"after",
    b"before",
    b"barcode",
    b"barcodes",
    b"qr",
    b"code",
    b"gui",
    b"app",
    b"window",
    b"file",
    b"button",
    b"buttons",
];

/// How many fields the task asks for, from the word in front of
/// "field(s)": "one field", "a single text field", "2x text fields".
fn task_field_count(words: &[Vec<u8>], at: usize) -> Option<usize> {
    let before = |back: usize| at.checked_sub(back).map(|i| words[i].as_slice());
    let mut word = before(1)?;
    if matches!(word, b"text" | b"input" | b"entry") {
        word = before(2)?;
    }
    match word {
        b"one" | b"single" | b"1" | b"1x" => Some(1),
        b"two" | b"2" | b"2x" => Some(2),
        b"three" | b"3" | b"3x" => Some(3),
        _ => None,
    }
}

/// The field names the task gives right after "field(s)" (2026-11-04 board:
/// "takes in one field full name and generate barcode" rendered the
/// template's First name / Last name defaults).  Capped at three names of at
/// most three words each; a longer run is prose, not a name, and yields
/// nothing.  Returns (count stated in front of the word, names).
fn task_field_names(task: &[u8]) -> (Option<usize>, Vec<Vec<u8>>) {
    let words = task_words(task);
    let Some(at) = words
        .iter()
        .position(|w| w.as_slice() == b"field" || w.as_slice() == b"fields")
    else {
        return (None, Vec::new());
    };
    let count = task_field_count(&words, at);
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<&[u8]> = Vec::new();
    let mut rest = words[at + 1..].iter().map(Vec::as_slice).peekable();
    // "field called X", "field named X", "field: X".
    if let Some(&(b"called" | b"named" | b"labelled" | b"labeled")) = rest.peek() {
        rest.next();
    }
    let finish = |current: &mut Vec<&[u8]>, names: &mut Vec<Vec<u8>>| -> bool {
        if current.is_empty() {
            return true;
        }
        if current.len() > 3 {
            return false;
        }
        let mut name = current.join(&b' ');
        name[0] = name[0].to_ascii_uppercase();
        current.clear();
        names.push(name);
        true
    };
    while let Some(word) = rest.next() {
        let ends_name = word == b"and" || word == b",";
        if ends_name || FIELD_NAME_STOP.contains(&word) {
            if !finish(&mut current, &mut names) {
                return (count, Vec::new());
            }
            // "and" continues the list only into another name.
            let next_is_name = rest
                .peek()
                .is_some_and(|n| *n != b"and" && *n != b"," && !FIELD_NAME_STOP.contains(n));
            if !ends_name || !next_is_name || names.len() >= 3 {
                break;
            }
            continue;
        }
        current.push(word);
    }
    if !finish(&mut current, &mut names) {
        return (count, Vec::new());
    }
    if let Some(n) = count {
        names.truncate(n);
    }
    (count, names)
}

/// The symbology the task names: "qr" for a QR code, "datamatrix", and
/// "code128" for a plain barcode - a barcode is a 1D code to the operator
/// (2026-11-04 board: "generate barcode" drew a QR code).
fn task_symbology(task: &[u8]) -> Option<&'static [u8]> {
    if cp::contains_word_ascii_case(task, b"qr")
        || cp::prompt_has_any(task, &[b"qrcode", b"qr-code"])
    {
        Some(b"qr")
    } else if cp::prompt_has_any(task, &[b"data matrix", b"datamatrix"]) {
        Some(b"datamatrix")
    } else if cp::prompt_has_any(task, &[b"barcode", b"bar code", b"code128", b"code 128"]) {
        Some(b"code128")
    } else {
        None
    }
}

/// Badge values stated by the task: its field names, blanks past the stated
/// field count ("one field" means no second field, whatever the gate wrote),
/// and the symbology.  Pushed ahead of the gate's values, so they win.
fn badge_task_params(task: &[u8], params: &mut Params) {
    let (count, names) = task_field_names(task);
    let fields = ["field1", "field2", "field3"];
    for (slot, name) in fields.iter().zip(&names) {
        if validate_value(SlotKind::OptionalText, 24, name) {
            params.push((slot.as_bytes().to_vec(), name.clone()));
        }
    }
    if let Some(n) = count {
        for slot in fields.iter().skip(n.max(names.len())) {
            params.push((slot.as_bytes().to_vec(), Vec::new()));
        }
    }
    if let Some(sym) = task_symbology(task) {
        params.push((b"symbology".to_vec(), sym.to_vec()));
    }
}

/// Last step of every badge match, after the gate's values: once any field
/// is named, the ones nobody named are left out rather than shown with the
/// template's First name / Last name defaults ("one field full name" is one
/// field).  A task that only blanked fields ("a single field") gets "Name".
/// A task that asks for a file but names none gets `/var/<first field>.txt`
/// (2026-11-04 QEMU: with no gate to suggest a path the empty default meant
/// the requested save silently never happened).
fn finish_params(id: TemplateId, task: &[u8], params: &mut Params) {
    if id == TemplateId::TextLogger {
        finish_text_logger(task, params);
    }
    if id != TemplateId::Badge {
        return;
    }
    finish_badge_fields(params);
    let has_path = params
        .iter()
        .any(|(n, v)| n.as_slice() == b"save_path" && validate_value(SlotKind::FsPath, 64, v));
    if !has_path && task_wants_file_save(task) {
        let first = params
            .iter()
            .find(|(n, v)| n.as_slice() == b"field1" && validate_value(SlotKind::TextLine, 24, v))
            .map_or(&b"badge"[..], |(_, v)| v.as_slice());
        params.push((b"save_path".to_vec(), default_save_path(first)));
    }
}

/// Verbs that introduce what a typed-text app collects ("gui TAKES visitor
/// and add into a file").
const SUBJECT_VERBS: &[&[u8]] = &[
    b"takes",
    b"take",
    b"taking",
    b"gets",
    b"reads",
    b"accepts",
    b"accept",
    b"collects",
    b"collect",
    b"records",
    b"record",
    b"logs",
];

/// Words that are no subject: the typed thing is still anonymous.
const SUBJECT_GENERIC: &[&[u8]] = &[
    b"input",
    b"inputs",
    b"it",
    b"them",
    b"data",
    b"something",
    b"anything",
    b"entry",
    b"entries",
    b"lines",
    b"words",
    b"keys",
];

/// What the task says the app collects, from the noun phrase right after a
/// `SUBJECT_VERBS` word: "gui takes visitor and add into a file" ->
/// "Visitor".  One to three words; a generic word or a longer run is prose,
/// not a name, and yields nothing.
fn task_subject(task: &[u8]) -> Option<Vec<u8>> {
    let words = task_words(task);
    let at = words
        .iter()
        .position(|w| SUBJECT_VERBS.contains(&w.as_slice()))?;
    let mut name: Vec<&[u8]> = Vec::new();
    for word in words[at + 1..].iter().map(Vec::as_slice) {
        if name.is_empty() && matches!(word, b"a" | b"an" | b"the" | b"each" | b"every" | b"new") {
            continue;
        }
        if word == b"and" || word == b"," || FIELD_NAME_STOP.contains(&word) {
            break;
        }
        if INPUT_LABEL_GENERIC.contains(&word) || SUBJECT_GENERIC.contains(&word) || name.len() == 3
        {
            return None;
        }
        name.push(word);
    }
    if name.is_empty() {
        return None;
    }
    let mut subject = name.join(&b' ');
    subject[0] = subject[0].to_ascii_uppercase();
    validate_value(SlotKind::UiText, 24, &subject).then_some(subject)
}

/// Last step of a `text_logger` match, after the gate's values (2026-12-05
/// board `DigiCyst`: with no cached gate prefix, "gui takes visitor and add
/// into a file" rendered the anonymous "Text Log" window writing
/// `/var/text_log.txt`).  The subject the task names fills the title, hint
/// and file name nobody else gave; quoted text, a path in the task and the
/// gate's values all still win, and a task with no subject keeps the defaults.
fn finish_text_logger(task: &[u8], params: &mut Params) {
    let Some(subject) = task_subject(task) else {
        return;
    };
    let has = |params: &Params, slot: &[u8], kind: SlotKind, max: usize| {
        params
            .iter()
            .any(|(n, v)| n.as_slice() == slot && validate_value(kind, max, v))
    };
    if !has(params, b"title", SlotKind::UiText, 40) {
        params.push((b"title".to_vec(), subject.clone()));
    }
    if !has(params, b"hint", SlotKind::UiText, 60) {
        let mut hint = b"Type the ".to_vec();
        hint.extend(subject.iter().map(u8::to_ascii_lowercase));
        hint.extend_from_slice(b". ENTER saves, ESC quits.");
        params.push((b"hint".to_vec(), hint));
    }
    if !has(params, b"save_path", SlotKind::FsPath, 64) {
        params.push((b"save_path".to_vec(), default_save_path(&subject)));
    }
}

/// `/var/<slug>.txt` from a field label: ASCII alphanumerics lower-cased,
/// every other run one `_` ("Full name" -> `/var/full_name.txt`); "entries"
/// when nothing usable is left.
fn default_save_path(label: &[u8]) -> Vec<u8> {
    let mut slug = Vec::new();
    for &b in label {
        if b.is_ascii_alphanumeric() {
            slug.push(b.to_ascii_lowercase());
        } else if slug.last().is_some_and(|&c| c != b'_') {
            slug.push(b'_');
        }
    }
    while slug.last() == Some(&b'_') {
        slug.pop();
    }
    slug.truncate(40);
    if slug.is_empty() {
        slug.extend_from_slice(b"entries");
    }
    let mut path = b"/var/".to_vec();
    path.extend_from_slice(&slug);
    path.extend_from_slice(b".txt");
    path
}

fn finish_badge_fields(params: &mut Params) {
    let fields = [&b"field1"[..], b"field2", b"field3"];
    let first_valid = |params: &Params, slot: &[u8]| -> Option<Vec<u8>> {
        params
            .iter()
            .find(|(n, v)| n.as_slice() == slot && validate_value(SlotKind::OptionalText, 24, v))
            .map(|(_, v)| v.clone())
    };
    let values: Vec<Option<Vec<u8>>> = fields.iter().map(|f| first_valid(params, f)).collect();
    if values.iter().all(Option::is_none) {
        return;
    }
    let any_named = values.iter().flatten().any(|v| !v.is_empty());
    for (slot, value) in fields.iter().zip(&values) {
        if value.is_none() {
            let fill: &[u8] = if !any_named && *slot == b"field1" {
                b"Name"
            } else {
                b""
            };
            params.push((slot.to_vec(), fill.to_vec()));
        }
    }
    if !any_named && values[0].as_deref() == Some(&b""[..]) {
        params.retain(|(n, _)| n.as_slice() != b"field1");
        params.push((b"field1".to_vec(), b"Name".to_vec()));
    }
}

// ── Planner-response parsing ────────────────────────────────────────────────

/// Parse the planner's structured template answer:
///
/// ```text
/// template=<id>
/// {"slot": "value", ...}
/// ```
///
/// First non-empty line is the template id, second non-empty line a FLAT
/// JSON object (string or integral-number values only, no nesting — parsed
/// with the existing `json_lite` strict RFC 8259 parser rather than a
/// hand-rolled one).  Strict by contract: unknown template id, unknown
/// slot name, malformed JSON, a nested/bool/null value, a number for a
/// non-numeric slot, or a value that fails its slot validator all yield
/// None — a partially trusted planner answer must never reach the
/// interpreter.  Lines after the JSON object are ignored (the planner may
/// append a rationale).
pub fn parse_llm_params(response: &[u8]) -> Option<(TemplateId, Params)> {
    let mut lines = response.split(|&b| b == b'\n').filter_map(|line| {
        let line = cp::trim_spaces(line.strip_suffix(b"\r").unwrap_or(line));
        (!line.is_empty()).then_some(line)
    });
    let id_line = lines.next()?;
    let name = cp::trim_spaces(id_line.strip_prefix(b"template=")?);
    let id = TemplateId::from_name(name)?;
    let json_line = lines.next()?;
    let text = core::str::from_utf8(json_line).ok()?;
    let value = json_lite::parse(text).ok()?;
    let obj = value.as_obj()?;
    let spec = id.spec();
    let mut params: Params = Vec::new();
    for (key, val) in obj {
        let slot = spec.slots.iter().find(|s| s.name == key.as_str())?;
        let bytes = json_slot_value(slot, val)?;
        if !validate_value(slot.kind, slot.max_len, &bytes) {
            return None;
        }
        params.push((slot.name.as_bytes().to_vec(), bytes));
    }
    Some((id, params))
}

/// A JSON value as raw slot bytes (not yet validated): a string, or an
/// integral number for a numeric slot.
// float_cmp / cast_precision_loss / cast_possible_truncation: the f32
// integrality check below is exact by construction — both numeric ranges
// (1..=25, 100..=60000) are far inside f32's exact-integer domain (2^24),
// so the i64 round-trip neither truncates nor loses precision.
#[allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
fn json_slot_value(slot: &SlotSpec, val: &json_lite::Value) -> Option<Vec<u8>> {
    match val {
        json_lite::Value::Str(s) => Some(s.as_bytes().to_vec()),
        // Numbers are accepted only for the numeric slots and must be
        // integral (f32 represents every value in both ranges exactly;
        // no_std core has no `fract`, so integrality is the exact
        // round-trip through i64).
        json_lite::Value::Num(n)
            if matches!(slot.kind, SlotKind::Count | SlotKind::IntervalMs)
                && *n >= 0.0
                && *n == (*n as i64) as f32 =>
        {
            Some(alloc::format!("{}", *n as i64).into_bytes())
        }
        _ => None,
    }
}

// ── Skeletons ───────────────────────────────────────────────────────────────
// Every skeleton follows the CONSOLE_GUI_NATIVE_TEXT_APP idiom: `_W, _H`
// from `_gui.get_screen_size()`, the shared palette consts, a `_draw()` fn,
// and a `while _run:` loop over `_gui.pop_key()` with `_gui.advance_frame()`
// on None and ESC (scancode 1) exiting; ENTER = 28, BACKSPACE = 14, TAB =
// 15, UP/DOWN = 72/80 (set-1 scancodes).  `_gui.monotonic_ms()` wraps at
// 2^30, so elapsed-time math is taken mod 1073741824.  Skeletons contain no
// `"` or `#` bytes so the raw-string literals below stay unambiguous.

/// `form`'s field loop plus a code of the entered values, drawn by the
/// native encoder (`_gui.draw_barcode`, `kernel::barcode`) - always dark on
/// light, whole pixels per module, so a scanner reads it off the panel.  The
/// payload is the non-empty values joined by spaces ("Ada Lovelace").
/// `symbology` picks QR / Code 128 / Data Matrix (anything else draws QR);
/// Code 128 gets a wide strip, the 2D codes a square.  A file is written
/// only when the task asked for one (`save_path` set; the `echo_panel` lesson,
/// 2026-10-30): each shown entry is appended as `Field: value; ...`, so the
/// N-next-entry loop keeps a log (2026-11-04 board: "... save the inputs in
/// a text file").
// ── Registry ────────────────────────────────────────────────────────────────

/// The 16 templates, in `match_request` presentation order.  `text_logger`
/// is first because it is the default GUI fallback (and the byte-exact
/// `CONSOLE_GUI_NATIVE_TEXT_APP`).
pub static TEMPLATES: &[TemplateSpec] = &[
    TemplateSpec {
        id: TemplateId::TextLogger,
        name: "text_logger",
        summary: "Single-line text input (NXUI); ENTER or Save appends the line to a file, ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Text Log",
            },
            SlotSpec {
                name: "hint",
                kind: SlotKind::UiText,
                max_len: 60,
                default: b"Type text. ENTER saves, ESC quits.",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/text_log.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/text_logger.py"),
    },
    TemplateSpec {
        id: TemplateId::MenuDashboard,
        name: "menu_dashboard",
        summary:
            "Title plus up to 4 buttons (NXUI); a click or Enter selects and shows a message line.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Menu",
            },
            SlotSpec {
                name: "labels",
                kind: SlotKind::LabelList,
                max_len: 24,
                default: b"One,Two,Three",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/menu_dashboard.py"),
    },
    TemplateSpec {
        id: TemplateId::ConfirmDialog,
        name: "confirm_dialog",
        summary: "Message with OK/Cancel buttons (NXUI); prints the result on screen.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Confirm",
            },
            SlotSpec {
                name: "message",
                kind: SlotKind::UiText,
                max_len: 80,
                default: b"Are you sure?",
            },
            // Button captions (2026-11-27): a dialog can name the action
            // ("Delete" / "Keep") instead of a bare OK / Cancel.  The ids
            // stay `ok` / `cancel`, so the handlers do not depend on them.
            SlotSpec {
                name: "ok_label",
                kind: SlotKind::UiText,
                max_len: 24,
                default: b"OK",
            },
            SlotSpec {
                name: "cancel_label",
                kind: SlotKind::UiText,
                max_len: 24,
                default: b"Cancel",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/confirm_dialog.py"),
    },
    TemplateSpec {
        id: TemplateId::ListViewer,
        name: "list_viewer",
        summary: "Shows the newest lines of a text file that fit (NXUI list), ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Log Viewer",
            },
            SlotSpec {
                name: "path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/input_log.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/list_viewer.py"),
    },
    TemplateSpec {
        id: TemplateId::Form,
        name: "form",
        summary: "Three named fields (NXUI); TAB moves between them, Save writes all three.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Registration",
            },
            SlotSpec {
                name: "field1",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"First name",
            },
            SlotSpec {
                name: "field2",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"Last name",
            },
            SlotSpec {
                name: "field3",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"Note",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/form.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/form.py"),
    },
    TemplateSpec {
        id: TemplateId::Counter,
        name: "counter",
        summary: "Labelled count with +/- buttons (NXUI); Save persists it to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Counter",
            },
            SlotSpec {
                name: "label",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Count",
            },
            SlotSpec {
                name: "start",
                kind: SlotKind::Count,
                max_len: 0,
                default: b"1",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/counter.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/counter.py"),
    },
    TemplateSpec {
        id: TemplateId::ClockPanel,
        name: "clock_panel",
        summary: "Uptime clock (NXUI clock widget, h:m:s), refreshed every interval ms.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Clock",
            },
            SlotSpec {
                name: "interval",
                kind: SlotKind::IntervalMs,
                max_len: 0,
                default: b"1000",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/clock_panel.py"),
    },
    TemplateSpec {
        id: TemplateId::StatusBoard,
        name: "status_board",
        summary: "Up to 4 static label rows (NXUI) with a live clock ticking every interval ms.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Status",
            },
            SlotSpec {
                name: "rows",
                kind: SlotKind::LabelList,
                max_len: 40,
                default: b"State: OK,Mode: P",
            },
            SlotSpec {
                name: "interval",
                kind: SlotKind::IntervalMs,
                max_len: 0,
                default: b"1000",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/status_board.py"),
    },
    TemplateSpec {
        id: TemplateId::AlertBox,
        name: "alert_box",
        summary: "Message window (NXUI) with an OK button; ESC, OK or the interval timeout closes it.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Alert",
            },
            SlotSpec {
                name: "message",
                kind: SlotKind::UiText,
                max_len: 80,
                default: b"Something happened.",
            },
            SlotSpec {
                name: "interval",
                kind: SlotKind::Seconds,
                max_len: 0,
                default: b"5000",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/alert_box.py"),
    },
    TemplateSpec {
        id: TemplateId::ProgressDemo,
        name: "progress_demo",
        summary: "Progress bar (NXUI) that fills by itself over the duration; ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Progress",
            },
            SlotSpec {
                name: "label",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Working",
            },
            SlotSpec {
                name: "duration",
                kind: SlotKind::Seconds,
                max_len: 0,
                default: b"5000",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/progress_demo.py"),
    },
    TemplateSpec {
        id: TemplateId::TextEditor,
        name: "text_editor",
        summary: "Multi-line text edit (NXUI textarea); Save writes it to a file, ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Editor",
            },
            // The default is the empty document — defaults are trusted and
            // bypass the non-empty TextLine validation (see SlotSpec).
            SlotSpec {
                name: "text",
                kind: SlotKind::TextLine,
                max_len: 80,
                default: b"",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/notes.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/text_editor.py"),
    },
    TemplateSpec {
        id: TemplateId::SettingsToggles,
        name: "settings_toggles",
        summary: "Up to 4 on/off toggles (NXUI); every flip persists to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Settings",
            },
            SlotSpec {
                name: "labels",
                kind: SlotKind::LabelList,
                max_len: 24,
                default: b"Wi-Fi,Audio,Logging",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/settings.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/settings_toggles.py"),
    },
    TemplateSpec {
        id: TemplateId::Stopwatch,
        name: "stopwatch",
        summary: "Stopwatch (NXUI timer mode=up) with Start/Stop/Reset buttons, ESC quits.",
        slots: &[SlotSpec {
            name: "title",
            kind: SlotKind::UiText,
            max_len: 40,
            default: b"Stopwatch",
        }],
        skeleton: include_bytes!("../../assets/gui_templates/stopwatch.py"),
    },
    TemplateSpec {
        id: TemplateId::SysinfoPanel,
        name: "sysinfo_panel",
        summary: "Screen size, output count and a live uptime clock (NXUI), refreshed every interval ms.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"System Info",
            },
            SlotSpec {
                name: "interval",
                kind: SlotKind::IntervalMs,
                max_len: 0,
                default: b"1000",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/sysinfo_panel.py"),
    },
    TemplateSpec {
        id: TemplateId::Calculator,
        name: "calculator",
        summary: "Four-function calculator (NXUI buttons); C clears, < deletes a digit.",
        slots: &[SlotSpec {
            name: "title",
            kind: SlotKind::TextLine,
            max_len: 40,
            default: b"Calculator",
        }],
        skeleton: include_bytes!("../../assets/gui_templates/calculator.py"),
    },
    TemplateSpec {
        id: TemplateId::EchoPanel,
        name: "echo_panel",
        summary: "Single-line text input (NXUI); ENTER or Show prints the line on screen (no file), ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Echo",
            },
            SlotSpec {
                name: "hint",
                kind: SlotKind::UiText,
                max_len: 60,
                default: b"Type text. ENTER shows it, ESC quits.",
            },
            // What the single input is called (2026-11-20 board: "takes full
            // name input" showed a field labelled "Text").  Last, so quoted
            // spans still fill title then hint.
            SlotSpec {
                name: "label",
                kind: SlotKind::UiText,
                max_len: 24,
                default: b"Text",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/echo_panel.py"),
    },
    // 2026-11-04 board: "2x text fields to capture first name and last name
    // for new visitor and then generate barcode on gui" - no template drew a
    // barcode, and the 1.5B never wrote the NXUI `barcode` widget in six
    // prompt variants (host eval), so the request needs a skeleton.  field3
    // defaults empty and an empty field is not shown, so two-field badges
    // (the common case) need no third value.
    TemplateSpec {
        id: TemplateId::Badge,
        name: "badge",
        summary: "One to three named fields (NXUI); ENTER or Show code makes a QR code or barcode of the entered values and, with save_path, appends them to a file; New starts the next entry, ESC quits.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Badge",
            },
            SlotSpec {
                name: "field1",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"First name",
            },
            // field2/field3 may be blank (2026-11-04: a one-field badge);
            // `finish_params` blanks the ones nobody named.
            SlotSpec {
                name: "field2",
                kind: SlotKind::OptionalText,
                max_len: 24,
                default: b"Last name",
            },
            SlotSpec {
                name: "field3",
                kind: SlotKind::OptionalText,
                max_len: 24,
                default: b"",
            },
            SlotSpec {
                name: "symbology",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"qr",
            },
            // Empty default = no file; only a path under the rw ACL roots
            // turns saving on.
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/badge.py"),
    },
    // 2026-11-30 board: "build a gui for check in and barcode reader" got a
    // plain form - nothing could READ a code.  `barcode_scan.rs` now does
    // and `qr_read.rs` do; this window feeds them camera frames.
    // Data Matrix cannot be read yet.
    TemplateSpec {
        id: TemplateId::Scanner,
        name: "scanner",
        summary: "Reads a Code 128, EAN-13/UPC-A or QR code from the camera (live picture in the window) and, with save_path, appends each new code to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Barcode scanner",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/scans.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/scanner.py"),
    },
    // Real-time detection M1 (2026-12-09): the `video` widget's AI layers.
    // The window only READS the service (`detect on` stays a local-console
    // operator action); its settings screen changes the window's own overlay
    // attributes, kept in `save_path`.  Not in the gate/synthesis prompts
    // (no KV seed re-bake): reached by keywords or by name.
    TemplateSpec {
        id: TemplateId::VisionOverlay,
        name: "vision_overlay",
        summary: "Live video with detection boxes, segmentation mask and generated text drawn over it; a settings screen picks layers, classes and colours.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"Vision overlay",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/vision_overlay.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/vision_overlay.py"),
    },
    // Five more windows (2026-11-27), all NXUI data like the rest: a
    // checklist, a countdown, a tally of votes, a drop-down choice and an
    // on-screen number pad for a panel with no keyboard.
    TemplateSpec {
        id: TemplateId::Checklist,
        name: "checklist",
        summary: "Up to 4 check boxes with a done count (NXUI); every tick persists to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Checklist",
            },
            SlotSpec {
                name: "labels",
                kind: SlotKind::LabelList,
                max_len: 24,
                default: b"First,Second,Third",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/checklist.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/checklist.py"),
    },
    TemplateSpec {
        id: TemplateId::Countdown,
        name: "countdown",
        summary: "Countdown of 1 to 25 minutes (NXUI timer) that says when the time is up.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Countdown",
            },
            SlotSpec {
                name: "label",
                kind: SlotKind::TextLine,
                max_len: 60,
                default: b"Time left",
            },
            SlotSpec {
                name: "minutes",
                kind: SlotKind::Count,
                max_len: 0,
                default: b"5",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/countdown.py"),
    },
    TemplateSpec {
        id: TemplateId::Poll,
        name: "poll",
        summary: "A question with up to 4 answer buttons and a running tally (NXUI), saved to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Poll",
            },
            SlotSpec {
                name: "question",
                kind: SlotKind::TextLine,
                max_len: 60,
                default: b"What do you choose?",
            },
            SlotSpec {
                name: "labels",
                kind: SlotKind::LabelList,
                max_len: 24,
                default: b"Yes,No",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/poll.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/poll.py"),
    },
    TemplateSpec {
        id: TemplateId::Selector,
        name: "selector",
        summary: "A drop-down choice from up to 4 options (NXUI select), saved to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Choose",
            },
            SlotSpec {
                name: "label",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Option",
            },
            SlotSpec {
                name: "labels",
                kind: SlotKind::LabelList,
                max_len: 24,
                default: b"Low,Medium,High",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/choice.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/selector.py"),
    },
    TemplateSpec {
        id: TemplateId::Keypad,
        name: "keypad",
        summary: "On-screen number pad (NXUI) for a panel with no keyboard; OK appends the number to a file.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Keypad",
            },
            SlotSpec {
                name: "label",
                kind: SlotKind::TextLine,
                max_len: 40,
                default: b"Number",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/numbers.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/keypad.py"),
    },
    // 3D windows (2026-11-28): the `view3d` widget with its controls, and a
    // form with a live preview beside the fields.  `model` is checked by the
    // skeleton itself (an unknown name shows the cube), so a planner's free
    // text can never reach the document.
    TemplateSpec {
        id: TemplateId::Viewer3d,
        name: "viewer3d",
        summary: "3D model viewer (NXUI view3d): turn, tilt, zoom, spin, wireframe, model choice.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"3D Viewer",
            },
            SlotSpec {
                name: "model",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"cube",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/viewer3d.py"),
    },
    TemplateSpec {
        id: TemplateId::Form3d,
        name: "form3d",
        summary: "Two named fields and a shape choice beside a live 3D preview; Save appends a line.",
        slots: &[
            SlotSpec {
                name: "title",
                kind: SlotKind::UiText,
                max_len: 40,
                default: b"3D Form",
            },
            SlotSpec {
                name: "field1",
                kind: SlotKind::UiText,
                max_len: 24,
                default: b"Name",
            },
            SlotSpec {
                name: "field2",
                kind: SlotKind::UiText,
                max_len: 24,
                default: b"Note",
            },
            SlotSpec {
                name: "model",
                kind: SlotKind::TextLine,
                max_len: 24,
                default: b"cube",
            },
            SlotSpec {
                name: "save_path",
                kind: SlotKind::FsPath,
                max_len: 64,
                default: b"/var/form3d.txt",
            },
        ],
        skeleton: include_bytes!("../../assets/gui_templates/form3d.py"),
    },
];
