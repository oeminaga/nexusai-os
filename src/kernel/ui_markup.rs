//! NXUI — the declarative GUI language: parser and validator (2026-11-03).
//!
//! An indentation language (QML/Pug family) describing one window as a widget
//! tree:
//!
//! ```text
//! window "Vitals" accent=green
//!   input "Pulse" kind=number
//!   row
//!     button "Save" on=save:/var/vitals.txt
//!     button "Cancel" on=quit
//! ```
//!
//! Why a DSL and not JSON/YAML/XAML: the operator asked for the form with the
//! least token volume, and it was measured rather than guessed.  The same two
//! UIs tokenized with the deployed Qwen2.5 vocabulary came to 141 tokens as
//! JSON, 155 as YAML, 116 as XAML and 67 here (-52 % vs JSON).  Every token
//! saved shortens the gate/synthesis prompt prefix and the decode of a
//! model-written GUI on a board that prefills at M=1.
//!
//! Why a validated document and not generated Python: the 1.5B emitter
//! dropped a different `_gui` contract item on each of three repairs
//! (2026-10-29/30 board).  A document either validates or fails with a
//! line-numbered, stable `code` the repair loop can act on, and validated
//! data cannot reach the interpreter as code.
//!
//! Pure alloc-only leaf (no `crate::kernel` imports, no unsafe) so the host
//! test crate `tests/nxui_tests.rs` can `#[path]`-mount it.  Never panics on
//! any input: documents come from operators and from a 0.5B/1.5B model.
//! `tools/nxui_check.py` mirrors this file check-for-check; the shared corpus
//! in `tests/fixtures/nxui/` holds the two to the same first error.
//! Spec: docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md §3.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

/// Whole-document source cap.
pub const MAX_SOURCE_BYTES: usize = 16384;
/// Per-line cap (a STRING is ≤512 bytes, so any longer line is junk).
pub const MAX_LINE_BYTES: usize = 512;
/// Node cap: a window of 128 widgets is already past what a 1080p panel shows.
pub const MAX_NODES: usize = 128;
/// Deepest indent level; the root `window` is depth 0.
pub const MAX_DEPTH: usize = 8;
/// STRING and text-valued attribute cap (a title or caption, not prose).
pub const MAX_TEXT_BYTES: usize = 64;
/// `textarea value=` cap.  The 512-byte line cap binds first in practice
/// (the rest of the line takes ~25 bytes); kept as the spec's number so a
/// later multi-line STRING form inherits the right bound.
pub const MAX_TEXTAREA_BYTES: usize = 512;

/// Widget types.  Containers hold children; every other kind is a leaf.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Window,
    Col,
    Row,
    Grid,
    Panel,
    Scroll,
    Label,
    Heading,
    Input,
    Textarea,
    Button,
    Toggle,
    Check,
    Select,
    List,
    Progress,
    Gauge,
    Metric,
    Table,
    Clock,
    Timer,
    Spacer,
    Canvas,
    Barcode,
    // Medical monitoring widgets (2026-11-04): bound to a signal-bus name by
    // `src`.  Parse-only here; drawing and binding live in the engine.
    Wave,
    Vital,
    VitalGroup,
    AlarmBar,
    // Phase 2a monitoring widgets (2026-11-04): trends, event buttons,
    // timers and the multi-bed grid.  Parse-only, like the phase 1 kinds.
    Trend,
    TrendTable,
    Events,
    CaseTimer,
    NibpCycle,
    Infusion,
    FluidBalance,
    BedGrid,
    // Phase 3 monitoring widgets (2026-11-05, spec §4 "Time series" /
    // "Frequency and relationship" / "Categorical, text, records" / "Events,
    // time, place"): multi-channel montages, the 12-lead grid, the DSA
    // spectrogram, loops, distributions, target bars, categorical chips and
    // the results table.  Same parse-only discipline.
    WaveStack,
    TwelveLead,
    Strip,
    Spectrogram,
    LoopXY,
    Scatter,
    Histogram,
    BarRange,
    Delta,
    StateChip,
    Results,
    StateTimeline,
    Timeline,
    EventCounter,
    // Phase 4 (2026-11-05, spec §4 "Imaging and video"): frame-backed views.
    // The simulator feeds them until a probe/capture source publishes the
    // same bus names.
    ImageW,
    Cine,
    MMode,
    Caliper,
    Annotate,
    Thumbs,
    VideoW,
    // Phase 5 (2026-11-05): the medication administration record grid.
    MarGrid,
    // 3D model view (2026-11-28): a builtin or script-supplied mesh drawn
    // in the widget's own box (`ui_view3d`), rotated by keys, drag or spin.
    View3d,
    // Camera pixels (2026-11-30): the latest frame a script pushes with
    // `app.frame(id, ...)`, scaled into the widget's box (`ui_frame`).
    Camera,
}

const KIND_NAMES: &[(Kind, &str)] = &[
    (Kind::Window, "window"),
    (Kind::Col, "col"),
    (Kind::Row, "row"),
    (Kind::Grid, "grid"),
    (Kind::Panel, "panel"),
    (Kind::Scroll, "scroll"),
    (Kind::Label, "label"),
    (Kind::Heading, "heading"),
    (Kind::Input, "input"),
    (Kind::Textarea, "textarea"),
    (Kind::Button, "button"),
    (Kind::Toggle, "toggle"),
    (Kind::Check, "check"),
    (Kind::Select, "select"),
    (Kind::List, "list"),
    (Kind::Progress, "progress"),
    (Kind::Gauge, "gauge"),
    (Kind::Metric, "metric"),
    (Kind::Table, "table"),
    (Kind::Clock, "clock"),
    (Kind::Timer, "timer"),
    (Kind::Spacer, "spacer"),
    (Kind::Canvas, "canvas"),
    (Kind::Barcode, "barcode"),
    (Kind::Wave, "wave"),
    (Kind::Vital, "vital"),
    (Kind::VitalGroup, "vital_group"),
    (Kind::AlarmBar, "alarm_bar"),
    (Kind::Trend, "trend"),
    (Kind::TrendTable, "trend_table"),
    (Kind::Events, "events"),
    (Kind::CaseTimer, "case_timer"),
    (Kind::NibpCycle, "nibp_cycle"),
    (Kind::Infusion, "infusion"),
    (Kind::FluidBalance, "fluid_balance"),
    (Kind::BedGrid, "bed_grid"),
    (Kind::WaveStack, "wave_stack"),
    (Kind::TwelveLead, "twelve_lead"),
    (Kind::Strip, "strip"),
    (Kind::Spectrogram, "spectrogram"),
    (Kind::LoopXY, "loop"),
    (Kind::Scatter, "scatter"),
    (Kind::Histogram, "histogram"),
    (Kind::BarRange, "bar_range"),
    (Kind::Delta, "delta"),
    (Kind::StateChip, "state"),
    (Kind::Results, "results"),
    (Kind::StateTimeline, "state_timeline"),
    (Kind::Timeline, "timeline"),
    (Kind::EventCounter, "event_counter"),
    (Kind::ImageW, "image"),
    (Kind::Cine, "cine"),
    (Kind::MMode, "mmode"),
    (Kind::Caliper, "caliper"),
    (Kind::Annotate, "annotate"),
    (Kind::Thumbs, "thumbs"),
    (Kind::VideoW, "video"),
    (Kind::MarGrid, "mar_grid"),
    (Kind::View3d, "view3d"),
    (Kind::Camera, "camera"),
];

impl Kind {
    /// The kind a type token names (exact, lowercase).
    pub fn from_name(name: &str) -> Option<Kind> {
        KIND_NAMES.iter().find(|(_, n)| *n == name).map(|(k, _)| *k)
    }

    /// The type token for this kind.
    pub fn name(self) -> &'static str {
        KIND_NAMES
            .iter()
            .find(|(k, _)| *k == self)
            .map_or("?", |(_, n)| n)
    }

    /// True for the kinds that may hold children.
    pub fn is_container(self) -> bool {
        matches!(
            self,
            Kind::Window | Kind::Col | Kind::Row | Kind::Grid | Kind::Panel | Kind::Scroll
        )
    }
}

/// One widget.  `children` index into `Doc::nodes`.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    /// Explicit `#id`, else the text slug for id kinds, else empty.
    pub id: String,
    /// The primary STRING (title, caption, button text); empty when absent.
    pub text: String,
    /// `key=value` pairs in source order.
    pub attrs: Vec<(String, String)>,
    pub children: Vec<usize>,
    /// Indent level; the root is 0.
    pub depth: u8,
    /// 1-based source line.
    pub line: u32,
    /// True when the source line carried an explicit `#id` (phase 2b): the
    /// canonical renderer writes `#id` only for those, so a slugged id stays
    /// derived and follows a later text/`src` change.
    pub explicit_id: bool,
}

impl Node {
    /// The value of attribute `key`, if present.
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// A parsed document: nodes in pre-order, `nodes[0]` is the root `window`.
#[derive(Clone, Debug)]
pub struct Doc {
    pub nodes: Vec<Node>,
}

impl Doc {
    /// Index of the node whose id is `id`.
    pub fn find(&self, id: &str) -> Option<usize> {
        if id.is_empty() {
            return None;
        }
        self.nodes.iter().position(|n| n.id == id)
    }
}

/// A rejected document.  `code` is a stable kebab-case reason shared with
/// `tools/nxui_check.py`; `line` is 1-based, 0 for whole-document errors;
/// `detail` names the offending token so a repair prompt can act on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub line: u32,
    pub code: &'static str,
    pub detail: String,
}

impl Error {
    fn new(line: u32, code: &'static str, detail: &str) -> Error {
        Error {
            line,
            code,
            detail: clip(detail, 40),
        }
    }

    /// `line N: code: detail` (the detail part omitted when empty).
    pub fn message(&self) -> String {
        let mut out = alloc::format!("line {}: {}", self.line, self.code);
        if !self.detail.is_empty() {
            out.push_str(": ");
            out.push_str(&self.detail);
        }
        out
    }
}

/// `text` cut to at most `max` bytes on a char boundary.
fn clip(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    String::from(&text[..end])
}

// ── Line tokenizer ──────────────────────────────────────────────────────────

/// One node line after tokenizing: `TYPE ('#' ID)? STRING? (KEY=VALUE)*`.
struct Tokens {
    kind: Kind,
    id: String,
    text: Option<String>,
    attrs: Vec<(String, String)>,
}

/// `[a-z][a-z0-9_]{0,23}`.
pub fn valid_ident_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

fn is_word_byte(c: u8) -> bool {
    // `{`, `}` and `=` joined 2026-11-28 so `on=set:view:model={value}` needs
    // no quotes (a small model drops them); the key still ends at the first
    // `=`, and `key = v` stays a bad token.
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'_' | b'.' | b':' | b'/' | b'+' | b'-' | b'{' | b'}' | b'='
        )
}

/// Read a STRING starting at the opening quote `s[at] == '"'`.  Returns the
/// unescaped content and the index just past the closing quote.
fn read_string(s: &str, at: usize, line: u32) -> Result<(String, usize), Error> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'"' => {
                // Content bytes are copied whole, so this is valid UTF-8
                // whenever the source was; the fallback is unreachable.
                let text = String::from_utf8(out).unwrap_or_default();
                return Ok((text, i + 1));
            }
            b'\\' => match b.get(i + 1) {
                Some(&c @ (b'"' | b'\\')) => {
                    out.push(c);
                    i += 2;
                }
                _ => return Err(Error::new(line, "bad-escape", &s[i..])),
            },
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Err(Error::new(line, "unterminated-string", &s[at..]))
}

/// End of the space-delimited token starting at `at`.
fn token_end(s: &str, at: usize) -> usize {
    s.as_bytes()[at..]
        .iter()
        .position(|&c| c == b' ')
        .map_or(s.len(), |p| at + p)
}

fn tokenize(s: &str, line: u32) -> Result<Tokens, Error> {
    let bytes = s.as_bytes();
    let end = token_end(s, 0);
    let type_tok = &s[..end];
    let kind =
        Kind::from_name(type_tok).ok_or_else(|| Error::new(line, "unknown-type", type_tok))?;
    let mut tokens = Tokens {
        kind,
        id: String::new(),
        text: None,
        attrs: Vec::new(),
    };
    // Grammar position: 0 = may take #id, 1 = may take STRING, 2 = attrs only.
    let mut stage = 0u8;
    let mut i = end;
    loop {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i >= bytes.len() {
            return Ok(tokens);
        }
        if bytes[i] == b'#' && stage == 0 {
            let end = token_end(s, i);
            let id = &s[i + 1..end];
            if !valid_ident_id(id) {
                return Err(Error::new(line, "bad-id", &s[i..end]));
            }
            tokens.id = String::from(id);
            stage = 1;
            i = end;
        } else if bytes[i] == b'"' {
            if stage > 1 {
                return Err(Error::new(line, "bad-token", &s[i..]));
            }
            let (text, next) = read_string(s, i, line)?;
            if next < bytes.len() && bytes[next] != b' ' {
                return Err(Error::new(line, "bad-token", &s[i..]));
            }
            tokens.text = Some(text);
            stage = 2;
            i = next;
        } else {
            // Keys: lowercase letters, digits and `_` (2026-11-05, phase 3:
            // `target_lo`/`target_hi` were the first underscored keys).
            let key_end = i + bytes[i..]
                .iter()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || **c == b'_')
                .count();
            if key_end == i || bytes.get(key_end) != Some(&b'=') {
                let end = token_end(s, i);
                return Err(Error::new(line, "bad-token", &s[i..end]));
            }
            let key = String::from(&s[i..key_end]);
            let vstart = key_end + 1;
            let (value, next) = if bytes.get(vstart) == Some(&b'"') {
                read_string(s, vstart, line)?
            } else {
                let wlen = bytes[vstart..]
                    .iter()
                    .take_while(|&&c| is_word_byte(c))
                    .count();
                if wlen == 0 {
                    let end = token_end(s, i);
                    return Err(Error::new(line, "bad-token", &s[i..end]));
                }
                (String::from(&s[vstart..vstart + wlen]), vstart + wlen)
            };
            if next < bytes.len() && bytes[next] != b' ' {
                let end = token_end(s, i);
                return Err(Error::new(line, "bad-token", &s[i..end]));
            }
            tokens.attrs.push((key, value));
            stage = 2;
            i = next;
        }
    }
}

// ── Document parser ─────────────────────────────────────────────────────────

/// Parse and validate an NXUI document.
pub fn parse(src: &str) -> Result<Doc, Error> {
    if src.len() > MAX_SOURCE_BYTES {
        return Err(Error::new(0, "too-large", ""));
    }
    let mut nodes: Vec<Node> = Vec::new();
    // stack[d] = index of the most recent node at depth d.
    let mut stack: Vec<usize> = Vec::new();
    for (n, raw) in src.split('\n').enumerate() {
        let line = u32::try_from(n + 1).unwrap_or(u32::MAX);
        let text = raw.strip_suffix('\r').unwrap_or(raw);
        if text.len() > MAX_LINE_BYTES {
            return Err(Error::new(line, "line-too-long", ""));
        }
        let indent = text.bytes().take_while(|&c| c == b' ').count();
        if text.as_bytes().get(indent) == Some(&b'\t') {
            return Err(Error::new(line, "tab-indent", ""));
        }
        if let Some(c) = text.bytes().find(|&c| c < 0x20 || c == 0x7f) {
            return Err(Error::new(
                line,
                "control-byte",
                &alloc::format!("0x{c:02x}"),
            ));
        }
        let body = text[indent..].trim_end_matches(' ');
        if body.is_empty() || body.starts_with("//") {
            continue;
        }
        if indent % 2 != 0 {
            return Err(Error::new(line, "odd-indent", ""));
        }
        if let Some(at) = body.find("{{") {
            return Err(Error::new(line, "placeholder", &body[at..]));
        }
        let tokens = tokenize(body, line)?;
        let depth = indent / 2;
        if nodes.is_empty() {
            if depth != 0 {
                return Err(Error::new(line, "indent-jump", ""));
            }
            if tokens.kind != Kind::Window {
                return Err(Error::new(line, "root-not-window", tokens.kind.name()));
            }
        } else {
            if depth == 0 {
                return Err(Error::new(line, "multiple-roots", tokens.kind.name()));
            }
            if depth > stack.len() {
                return Err(Error::new(line, "indent-jump", ""));
            }
            if depth > MAX_DEPTH {
                return Err(Error::new(line, "too-deep", ""));
            }
            if tokens.kind == Kind::Window {
                return Err(Error::new(line, "window-not-root", ""));
            }
        }
        if nodes.len() >= MAX_NODES {
            return Err(Error::new(line, "too-many-nodes", ""));
        }
        let idx = nodes.len();
        stack.truncate(depth);
        if let Some(&parent) = stack.last() {
            nodes[parent].children.push(idx);
        }
        stack.push(idx);
        let explicit_id = !tokens.id.is_empty();
        nodes.push(Node {
            kind: tokens.kind,
            id: tokens.id,
            text: tokens.text.unwrap_or_default(),
            attrs: tokens.attrs,
            children: Vec::new(),
            depth: u8::try_from(depth).unwrap_or(u8::MAX),
            line,
            explicit_id,
        });
    }
    if nodes.is_empty() {
        return Err(Error::new(0, "no-root", ""));
    }
    let mut doc = Doc { nodes };
    validate(&mut doc)?;
    Ok(doc)
}

// ── Validation ──────────────────────────────────────────────────────────────

/// How one attribute's value is checked.
#[derive(Clone, Copy)]
enum Rule {
    /// One of a fixed token set.
    Enum(&'static [&'static str]),
    /// Strict decimal integer (optional leading `-`) in the inclusive range.
    Int(i32, i32),
    /// Free text of at most this many bytes (non-empty).
    Text(usize),
    /// `list_items` list: 1..=8 comma-separated items of 1..=24 bytes.
    List,
    /// `valid_fs_path`.
    Path,
    /// A font family name: 1..=23 bytes of `[a-z0-9-]` (`valid_font_name`).
    Font,
    /// Any handler (`parse_handler`).
    Handler,
    /// A Python handler only — a `canvas` draws, so `quit`/`save:` make no sense.
    PyHandler,
    /// One of the node's own `options` items (`select value=`).
    OptionValue,
    /// Signal-bus name: `([a-z][a-z0-9_]{0,23}\.)?[a-z][a-z0-9_]{0,23}`, an
    /// optional bed prefix and the signal.  Shape only (2026-11-04): whether
    /// the signal exists in the catalog is `medical_policy`'s question, so
    /// this parser stays catalog-agnostic like its Python mirror.
    Signal,
    /// 1..=6 comma-separated `Signal`s, no blanks (2026-11-04, phase 2a): a
    /// trend table's columns or a fluid balance's outputs.  Shape only.
    SignalList,
    /// 1..=12 comma-separated `Signal`s (phase 3): a `wave_stack` montage or a
    /// `twelve_lead`'s leads.
    SignalListWide,
    /// `video ai=`: `off`, `on` (scripted demo overlay) or a comma list of
    /// distinct `det`, `seg`, `txt` layers (2026-12-09).  Error `ai-task`.
    AiTasks,
    /// `video mask=`: segmentation fill opacity `0`..`0.8` (`0` or `0.` + 1-2
    /// digits); needs `seg` in `ai`.  Error `ai-mask`.
    AiMask,
    /// `video text=`: caption panel position; needs `txt`.  Error `ai-text`.
    AiText,
    /// `video classes=`: 1..=8 distinct `<name>:<#rgb|#rrggbb>[:<min>]`,
    /// name `[a-z][a-z0-9_]{0,15}`, min `0`..`1` like `mask`; needs `det`
    /// (fix round 2).  Error `ai-class`.  Entry i names det class i.
    AiClasses,
    /// `video segclasses=`: same grammar; needs `seg`.  Class 0 is
    /// background (never drawn); entry i names seg class i+1.  `ai-class`.
    AiSegClasses,
    /// `video label=`: with `det` in `ai`, 1..=4 distinct of `class`,
    /// `score`, `age`, `tile` (error `ai-label`); otherwise the pane title
    /// (free text, 16 bytes).
    AiLabel,
}

const SIZES: &[&str] = &["s", "m", "l"];
const ACCENTS: &[&str] = &["blue", "green", "red", "amber", "gray"];
const ON_OFF: &[&str] = &["on", "off"];
const INPUT_KINDS: &[&str] = &["text", "number", "password"];
/// `barcode format=` — the symbologies `kernel::barcode` encodes.
const BARCODE_FORMATS: &[&str] = &["qr", "code128", "ean13", "upca", "datamatrix"];
/// A barcode value may be a URL or a UDI string, longer than a caption
/// (2026-11-03).  Whether it ENCODES in the chosen format is checked when
/// it is drawn — the widget shows the encoder's error in its box — so this
/// parser and its Python mirror stay free of encoder logic.
pub const MAX_BARCODE_BYTES: usize = 256;
/// `wave speed=` in mm/s (a literal token set: `12.5` is not an integer).
const WAVE_SPEEDS: &[&str] = &["50", "25", "12.5", "6.25"];
/// `wave scale=` in mV/mm-style gain steps, or `auto`.
const WAVE_SCALES: &[&str] = &["auto", "5", "10", "20"];
/// Clinical colour tokens - exactly the `medical.colors` list of
/// `tools/agentic_schema.json` (Task 1), so a signal's catalog colour is
/// always writable here.  Tokens, not RGB: the theme owns the palette.
const CLINICAL_COLORS: &[&str] = &[
    "ecg", "spo2", "art", "pap", "cvp", "co2", "resp", "temp", "eeg", "gray",
];
const TREND_WINDOWS: &[&str] = &["15m", "1h", "4h", "8h", "24h"];
const TREND_INTERVALS: &[&str] = &["1m", "5m", "15m"];
/// Colour maps for a grayscale frame (2026-11-07: endoscopy video).
pub const FRAME_PALETTES: &[&str] = &[
    "gray", "gi", "uro", "gastro", "colon", "cysto", "turbt", "turp",
];

/// `camera src=`: `live` = the open camera, `hdmi` = the open camera only
/// while it is the HDMI input (2026-12-18).
pub const CAMERA_SOURCES: &[&str] = &["live", "hdmi"];

/// `view3d model=` - the meshes `ui_view3d::builtin` generates (2026-11-28).
/// One list for the parser, the runtime and the rasterizer.
pub const VIEW3D_MODELS: &[&str] = &[
    "cube", "pyramid", "sphere", "cylinder", "cone", "torus", "bladder", "colon",
];
const VIEW3D_STYLES: &[&str] = &["solid", "wire"];

const TIMER_MODES: &[&str] = &["down", "up"];
const TIMER_KINDS: &[&str] = &["case", "tourniquet", "redose"];
const BED_GRID_MODES: &[&str] = &["vitals", "case"];
/// `SignalList` bound: more columns than this cannot fit a trend table.
pub const MAX_SIGNAL_LIST: usize = 6;
/// `SignalListWide` bound (phase 3): a twelve-lead montage.
pub const MAX_SIGNAL_LIST_WIDE: usize = 12;
const VITAL_GROUP_LAYOUTS: &[&str] = &["bp", "pair", "triple"];
/// Gauge/metric numeric domain: five digits each way covers every vital and
/// counter this targets while keeping values far inside i32.
const NUM: Rule = Rule::Int(-99_999, 99_999);

/// Attributes every kind accepts: theme tokens only, never raw colours, so
/// a document stays theme-safe and short.
/// `align` (2026-11-27) places the text of a `label`, `heading`, `clock` or
/// `timer` in its box (a calculator display reads from the right); the other
/// kinds accept and ignore it, like `accent`.
const ALIGNS: &[&str] = &["left", "center", "right"];
const COMMON: &[(&str, Rule)] = &[
    ("size", Rule::Enum(SIZES)),
    ("accent", Rule::Enum(ACCENTS)),
    ("align", Rule::Enum(ALIGNS)),
    // Font library (2026-11-28): the typeface for this node's plain text, or
    // for the whole window when written on `window`.  Syntax only here — the
    // parser is pure and knows no registry; a family that is not installed
    // draws in the builtin font.  Like `accent`, kinds that draw no plain
    // text accept and ignore it, and a window with any medical widget
    // ignores it everywhere (`window_is_medical`).  Deliberately absent from
    // the synthesis prompts under .agents/nexusai (no KV seed re-bake).
    ("font", Rule::Font),
];
const CONTAINER: &[(&str, Rule)] = &[("gap", Rule::Int(0, 64))];

/// Kind-specific attributes and the ones that must be present.
fn schema(kind: Kind) -> (&'static [(&'static str, Rule)], &'static [&'static str]) {
    match kind {
        Kind::Input => (
            &[
                ("kind", Rule::Enum(INPUT_KINDS)),
                ("max", Rule::Int(1, 512)),
                ("value", Rule::Text(MAX_TEXT_BYTES)),
                ("on", Rule::Handler),
            ],
            &[],
        ),
        Kind::Textarea => (
            &[
                ("max", Rule::Int(1, 512)),
                ("rows", Rule::Int(1, 20)),
                ("value", Rule::Text(MAX_TEXTAREA_BYTES)),
                // No `on`: ENTER inserts a newline, so nothing could fire it
                // (phase-2 review 2026-11-03: an accepted-but-dead handler).
            ],
            &[],
        ),
        Kind::Button => (&[("on", Rule::Handler)], &[]),
        Kind::Toggle | Kind::Check => {
            (&[("on", Rule::Handler), ("value", Rule::Enum(ON_OFF))], &[])
        }
        Kind::Select => (
            &[
                ("options", Rule::List),
                ("value", Rule::OptionValue),
                ("on", Rule::Handler),
            ],
            &["options"],
        ),
        Kind::Table => (
            &[("cols", Rule::List), ("rows", Rule::Int(1, 20))],
            &["cols"],
        ),
        Kind::List => (
            &[
                ("src", Rule::Path),
                ("rows", Rule::Int(1, 20)),
                // No `on`: a list has no selection to report yet.
            ],
            &[],
        ),
        // `seconds` (2026-11-07): the bar fills 0..100 by itself over that long,
        // from the window's first tick, then stays full.
        Kind::Progress => (
            &[
                ("value", Rule::Int(0, 100)),
                ("seconds", Rule::Int(1, 86400)),
            ],
            &[],
        ),
        Kind::Gauge | Kind::Metric => (
            &[
                ("unit", Rule::Text(8)),
                ("min", NUM),
                ("max", NUM),
                ("warn", NUM),
                ("value", NUM),
            ],
            &[],
        ),
        Kind::Grid => (&[("cols", Rule::Int(1, 8))], &["cols"]),
        Kind::Clock => (&[("interval", Rule::Int(100, 60_000))], &[]),
        Kind::Timer => (
            &[
                ("seconds", Rule::Int(1, 86_400)),
                ("mode", Rule::Enum(TIMER_MODES)),
                ("on", Rule::Handler),
            ],
            &[],
        ),
        Kind::Canvas => (
            &[("h", Rule::Int(16, 1080)), ("on", Rule::PyHandler)],
            &["h"],
        ),
        Kind::Barcode => (
            &[
                ("format", Rule::Enum(BARCODE_FORMATS)),
                ("value", Rule::Text(MAX_BARCODE_BYTES)),
                ("h", Rule::Int(32, 1080)),
            ],
            &[],
        ),
        Kind::Wave => (
            &[
                ("src", Rule::Signal),
                ("speed", Rule::Enum(WAVE_SPEEDS)),
                ("scale", Rule::Enum(WAVE_SCALES)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(32, 600)),
            ],
            &["src"],
        ),
        Kind::Vital => (
            &[
                ("src", Rule::Signal),
                ("lo", NUM),
                ("hi", NUM),
                ("digits", Rule::Int(0, 1)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
            ],
            &["src"],
        ),
        Kind::VitalGroup => (
            &[
                ("src", Rule::Signal),
                ("layout", Rule::Enum(VITAL_GROUP_LAYOUTS)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
            ],
            &["src"],
        ),
        Kind::Trend => (
            &[
                ("src", Rule::Signal),
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("lo", NUM),
                ("hi", NUM),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(48, 600)),
            ],
            &["src"],
        ),
        Kind::TrendTable => (
            &[
                ("src", Rule::SignalList),
                ("interval", Rule::Enum(TREND_INTERVALS)),
                ("rows", Rule::Int(1, 20)),
            ],
            &["src"],
        ),
        Kind::Events => (
            &[("options", Rule::List), ("on", Rule::Handler)],
            &["options"],
        ),
        Kind::CaseTimer => (
            &[
                ("kind", Rule::Enum(TIMER_KINDS)),
                ("seconds", Rule::Int(60, 86_400)),
                ("label", Rule::Text(16)),
                ("bed", Rule::Int(0, 8)),
            ],
            &[],
        ),
        Kind::NibpCycle => (&[("src", Rule::Signal), ("bed", Rule::Int(0, 8))], &[]),
        Kind::Infusion => (
            &[("src", Rule::Signal), ("label", Rule::Text(24))],
            &["src"],
        ),
        Kind::FluidBalance => (
            &[("src", Rule::SignalList), ("label", Rule::Text(16))],
            &["src"],
        ),
        Kind::BedGrid => (
            &[
                ("beds", Rule::Int(1, 8)),
                ("cols", Rule::Int(1, 4)),
                ("mode", Rule::Enum(BED_GRID_MODES)),
            ],
            &["beds"],
        ),
        Kind::WaveStack => (
            &[
                ("src", Rule::SignalListWide),
                ("channels", Rule::List),
                ("speed", Rule::Enum(WAVE_SPEEDS)),
                ("sensitivity", Rule::Int(1, 20)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
            ],
            &["src"],
        ),
        Kind::TwelveLead => (
            &[
                ("src", Rule::SignalListWide),
                ("speed", Rule::Enum(WAVE_SPEEDS)),
                ("scale", Rule::Enum(WAVE_SCALES)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
            ],
            &["src"],
        ),
        Kind::Strip => (
            &[
                ("src", Rule::Signal),
                ("seconds", Rule::Int(1, 30)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(32, 600)),
            ],
            &["src"],
        ),
        Kind::Spectrogram => (
            &[
                ("src", Rule::Signal),
                ("fmax", Rule::Int(4, 100)),
                ("palette", Rule::Enum(&["gray", "heat"])),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(48, 600)),
            ],
            &["src"],
        ),
        Kind::LoopXY => (
            &[
                ("src", Rule::SignalListWide),
                ("xlabel", Rule::Text(8)),
                ("ylabel", Rule::Text(8)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
            ],
            &["src"],
        ),
        Kind::Scatter => (
            &[
                ("x", Rule::Signal),
                ("y", Rule::Signal),
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(48, 600)),
            ],
            &["x", "y"],
        ),
        Kind::Histogram => (
            &[
                ("src", Rule::Signal),
                ("bins", Rule::Int(4, 20)),
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(48, 600)),
            ],
            &["src"],
        ),
        Kind::BarRange => (
            &[
                ("src", Rule::Signal),
                ("lo", NUM),
                ("hi", NUM),
                ("target_lo", NUM),
                ("target_hi", NUM),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
            ],
            &["src"],
        ),
        Kind::Delta => (
            &[
                ("src", Rule::Signal),
                ("baseline", Rule::Text(8)),
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("color", Rule::Enum(CLINICAL_COLORS)),
                ("label", Rule::Text(16)),
            ],
            &["src"],
        ),
        Kind::StateChip => (
            &[("src", Rule::Signal), ("label", Rule::Text(16))],
            &["src"],
        ),
        Kind::Results => (
            &[
                ("src", Rule::Signal),
                ("rows", Rule::Int(1, 20)),
                ("label", Rule::Text(16)),
            ],
            &["src"],
        ),
        Kind::StateTimeline => (
            &[
                ("src", Rule::Signal),
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(32, 200)),
            ],
            &["src"],
        ),
        Kind::Timeline => (
            &[
                ("window", Rule::Enum(TREND_WINDOWS)),
                ("h", Rule::Int(32, 200)),
            ],
            &[],
        ),
        Kind::EventCounter => (
            &[
                ("options", Rule::List),
                ("window", Rule::Enum(TREND_WINDOWS)),
            ],
            &["options"],
        ),
        Kind::ImageW => (
            &[
                ("src", Rule::Signal),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
                ("palette", Rule::Enum(FRAME_PALETTES)),
                ("ai", Rule::Enum(&["off", "on"])),
            ],
            &["src"],
        ),
        Kind::Cine => (
            &[
                ("src", Rule::Signal),
                ("fps", Rule::Int(1, 30)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
                ("palette", Rule::Enum(FRAME_PALETTES)),
                ("ai", Rule::Enum(&["off", "on"])),
            ],
            &["src"],
        ),
        Kind::MMode => (
            &[
                ("src", Rule::Signal),
                ("line", Rule::Int(0, 100)),
                ("speed", Rule::Enum(WAVE_SPEEDS)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
            ],
            &["src"],
        ),
        Kind::Caliper => (
            &[
                ("src", Rule::Signal),
                ("kind", Rule::Enum(&["distance", "area", "ellipse"])),
                ("x1", Rule::Int(0, 100)),
                ("y1", Rule::Int(0, 100)),
                ("x2", Rule::Int(0, 100)),
                ("y2", Rule::Int(0, 100)),
                ("unit", Rule::Text(8)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
            ],
            &["src"],
        ),
        Kind::Annotate => (
            &[("target", Rule::Text(24)), ("note", Rule::Text(48))],
            &["target", "note"],
        ),
        Kind::Thumbs => (
            &[
                ("src", Rule::Signal),
                ("cols", Rule::Int(2, 6)),
                ("label", Rule::Text(16)),
                ("h", Rule::Int(64, 600)),
                ("palette", Rule::Enum(FRAME_PALETTES)),
                ("ai", Rule::Enum(&["off", "on"])),
            ],
            &["src"],
        ),
        Kind::VideoW => (
            &[
                ("src", Rule::Signal),
                ("fit", Rule::Enum(&["contain", "cover"])),
                ("label", Rule::AiLabel),
                ("h", Rule::Int(64, 600)),
                ("palette", Rule::Enum(FRAME_PALETTES)),
                ("ai", Rule::AiTasks),
                ("mask", Rule::AiMask),
                ("text", Rule::AiText),
                ("classes", Rule::AiClasses),
                ("segclasses", Rule::AiSegClasses),
            ],
            &["src"],
        ),
        Kind::MarGrid => (
            &[("options", Rule::List), ("hours", Rule::Int(1, 24))],
            &["options"],
        ),
        // `accent=` (a common attribute) colours the model.  No `on=`: the
        // view is driven by keys, drag and `app.set`; nothing fires from it.
        Kind::View3d => (
            &[
                ("model", Rule::Enum(VIEW3D_MODELS)),
                ("h", Rule::Int(64, 1080)),
                ("yaw", Rule::Int(-360, 360)),
                ("pitch", Rule::Int(-90, 90)),
                ("zoom", Rule::Int(25, 400)),
                ("spin", Rule::Enum(ON_OFF)),
                ("style", Rule::Enum(VIEW3D_STYLES)),
            ],
            &[],
        ),
        // No `on=`: a script feeds it frames; nothing fires from it.  `mirror=on`
        // flips left-right (a self-view), `fit=cover` fills the box and crops.
        // `src` (2026-12-18): the kernel shows the OPEN camera itself, frame
        // by frame - `live` whatever is open, `hdmi` only the HDMI input.
        // `h` reaches 2160 since then (a picture over a whole 4K screen).
        Kind::Camera => (
            &[
                ("h", Rule::Int(64, 2160)),
                ("fit", Rule::Enum(&["contain", "cover"])),
                ("mirror", Rule::Enum(ON_OFF)),
                ("src", Rule::Enum(CAMERA_SOURCES)),
                // A drawing the document itself puts over the picture (a
                // window with no script: `monitor` presets).  Length only
                // here; `ui_engine::load` refuses shapes `ui_overlay`
                // does not describe.
                ("overlay", Rule::Text(1024)),
                // `full=on` (2026-12-18, owner: the overlay belongs over a
                // whole screen): the picture takes the WHOLE screen and
                // nothing else of the window is drawn (`ui_layout::
                // full_camera`).  Ignored in a monitoring window, which
                // keeps its alarm bar and footer.
                ("full", Rule::Enum(ON_OFF)),
            ],
            &[],
        ),
        Kind::Window
        | Kind::AlarmBar
        | Kind::Col
        | Kind::Row
        | Kind::Panel
        | Kind::Scroll
        | Kind::Label
        | Kind::Heading
        | Kind::Spacer => (&[], &[]),
    }
}

/// Kinds that hold state or fire events, and therefore need an id the
/// Python side can address.  They take the text slug when no `#id` is
/// given; other kinds have an id only when one is written.
pub fn is_id_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Input
            | Kind::Textarea
            | Kind::Button
            | Kind::Toggle
            | Kind::Check
            | Kind::Select
            | Kind::List
            | Kind::Progress
            | Kind::Gauge
            | Kind::Metric
            | Kind::Table
            | Kind::Timer
            | Kind::Canvas
            | Kind::Barcode
            | Kind::Wave
            | Kind::Vital
            | Kind::VitalGroup
            | Kind::Trend
            | Kind::TrendTable
            | Kind::Events
            | Kind::CaseTimer
            | Kind::NibpCycle
            | Kind::Infusion
            | Kind::FluidBalance
            | Kind::BedGrid
            | Kind::WaveStack
            | Kind::TwelveLead
            | Kind::Strip
            | Kind::Spectrogram
            | Kind::LoopXY
            | Kind::Scatter
            | Kind::Histogram
            | Kind::BarRange
            | Kind::Delta
            | Kind::StateChip
            | Kind::Results
            | Kind::StateTimeline
            | Kind::Timeline
            | Kind::EventCounter
            | Kind::ImageW
            | Kind::Cine
            | Kind::MMode
            | Kind::Caliper
            | Kind::Annotate
            | Kind::Thumbs
            | Kind::VideoW
            | Kind::MarGrid
            | Kind::View3d
            | Kind::Camera
    )
}

/// Fallback id when neither `#id`, text nor `src` gives one (phase 2a):
/// `events` and `bed_grid` are singletons per screen, `case_timer` uses its
/// `kind=` value (default `case`) so a case and a tourniquet timer never
/// collide, and `nibp_cycle` / `fluid_balance` / `timeline` / `event_counter`
/// (phase 3) use their widget name.
fn kind_fallback_id(node: &Node) -> Option<String> {
    match node.kind {
        Kind::Events
        | Kind::BedGrid
        | Kind::NibpCycle
        | Kind::FluidBalance
        | Kind::Timeline
        | Kind::Annotate
        | Kind::MarGrid
        | Kind::View3d
        | Kind::Camera
        | Kind::EventCounter => Some(node.kind.name().into()),
        Kind::CaseTimer => Some(node.attr("kind").unwrap_or("case").into()),
        _ => None,
    }
}

/// Kinds bound to a signal by `src=` (phase 3: `scatter` binds `x`/`y` and
/// slugs from `x`): with no `#id` and no usable text they take their id from
/// the signal name (`bed2.hr` -> `bed2_hr`), so a document line
/// `wave src=ecg_ii` is addressable without ceremony.
fn is_signal_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Wave
            | Kind::Vital
            | Kind::VitalGroup
            | Kind::Trend
            | Kind::TrendTable
            | Kind::Infusion
            | Kind::WaveStack
            | Kind::TwelveLead
            | Kind::Strip
            | Kind::Spectrogram
            | Kind::LoopXY
            | Kind::Scatter
            | Kind::Histogram
            | Kind::BarRange
            | Kind::Delta
            | Kind::StateChip
            | Kind::Results
            | Kind::StateTimeline
            | Kind::ImageW
            | Kind::Cine
            | Kind::MMode
            | Kind::Caliper
            | Kind::Thumbs
            | Kind::VideoW
    )
}

/// Kinds whose handler defaults to their id when `on=` is absent (the
/// click-like widgets; an input fires only when asked to).
fn has_default_handler(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Button | Kind::Toggle | Kind::Check | Kind::Select
    )
}

/// What a widget's event runs.  The builtins cover the commonest apps
/// (save a form, quit) with no Python at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handler<'a> {
    Quit,
    Clear,
    /// Medical record export (2026-11-06, phase 2a Task 8): no argument -
    /// the engine picks the case name and the audited records directory.
    Export,
    /// Settings window (2026-11-06): apply the form's changed settings /
    /// reset the limit it names.  No argument; the engine reads the form.
    MedConfig,
    MedReset,
    /// USB sign-in window (2026-11-16, usb-mtp plan 3 Task 6): verify the
    /// form's username / password / code in the kernel and start the export
    /// session / end it.  No argument; the engine reads (and clears) the form.
    UsbSignIn,
    UsbStop,
    Save(&'a str),
    Append(&'a str),
    /// `set:<target>:<text>` (2026-11-28): send `text` to widget `target`,
    /// exactly as Python's `app.set(target, text)` would, with `{value}`
    /// standing for the firing widget's own value.  The wiring a small model
    /// got wrong most often was a Python function per button that only
    /// forwarded to another widget; this keeps it in the document, where the
    /// device parser checks it before anything runs.  One action, one target,
    /// one text - never an expression, and the target's own handler does not
    /// fire (no chains, no loops).
    Set {
        target: &'a str,
        text: &'a str,
    },
    /// `say:<text>` (2026-12-02): speak `text` with the on-device voice,
    /// `{value}` standing for the firing widget's value (as in `set:`).
    Say(&'a str),
    /// `listen:<target>` (2026-12-02): record one spoken turn from the
    /// microphone (RAM only) and put the transcript into input/textarea
    /// `target` through `set` - shown for the person to read and correct
    /// before anything saves it.  The target's own handler does not fire.
    Listen(&'a str),
    Python(&'a str),
}

/// The one placeholder a `set:` text may carry.
pub const SET_VALUE_PLACEHOLDER: &str = "{value}";

/// `[a-z_][a-z0-9_]{0,23}` — a Python function name the binding looks up.
fn valid_py_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// Parse a handler value; `Err` carries the error code.
fn parse_handler(v: &str) -> Result<Handler<'_>, &'static str> {
    let path = |p: &'_ str| {
        if valid_fs_path(p) {
            Ok(())
        } else {
            Err("bad-path")
        }
    };
    if let Some(p) = v.strip_prefix("save:") {
        path(p).map(|()| Handler::Save(p))
    } else if let Some(p) = v.strip_prefix("append:") {
        path(p).map(|()| Handler::Append(p))
    } else if let Some(rest) = v.strip_prefix("set:") {
        // The text runs to the end of the value, so it may hold ':' and '='
        // (`set:view:model={value}`).
        match rest.split_once(':') {
            Some((target, text)) if valid_ident_id(target) && !text.is_empty() => {
                Ok(Handler::Set { target, text })
            }
            _ => Err("bad-set"),
        }
    } else if let Some(text) = v.strip_prefix("say:") {
        if text.is_empty() {
            Err("bad-say")
        } else {
            Ok(Handler::Say(text))
        }
    } else if let Some(target) = v.strip_prefix("listen:") {
        if valid_ident_id(target) {
            Ok(Handler::Listen(target))
        } else {
            Err("bad-listen")
        }
    } else if v == "quit" {
        Ok(Handler::Quit)
    } else if v == "clear" {
        Ok(Handler::Clear)
    } else if v == "export" {
        Ok(Handler::Export)
    } else if v == "medconfig" {
        Ok(Handler::MedConfig)
    } else if v == "medreset" {
        Ok(Handler::MedReset)
    } else if v == "usbsignin" {
        Ok(Handler::UsbSignIn)
    } else if v == "usbstop" {
        Ok(Handler::UsbStop)
    } else if valid_py_ident(v) {
        Ok(Handler::Python(v))
    } else {
        Err("bad-handler")
    }
}

/// The operator FS ACL's rw roots (`fs_write_policy`, 2026-10-20), a `.txt`
/// suffix, at least one name byte, no `..` (the ACL gates by prefix, so
/// `/var/../etc/x.txt` would escape it), no control bytes.  Case-sensitive:
/// `/VAR/` is not an rw root.  Same rule as `gui_templates::valid_fs_path`.
// The `.txt` comparison is case-sensitive on purpose: the template and
// policy layers only ever write lowercase `.txt`, and accepting `.TXT`
// would let one document name two distinct files that look alike.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn valid_fs_path(p: &str) -> bool {
    let rooted = p.starts_with("/var/") || p.starts_with("/rec/") || p.starts_with("/sandbox/");
    rooted
        && p.ends_with(".txt")
        && p.len() >= 10
        && p.len() <= 64
        && !p.contains("..")
        && p.bytes().all(|c| c >= 0x20 && c != 0x7f)
}

/// Split a comma list into trimmed items; None unless there are 1..=8 items
/// of 1..=24 bytes each.
pub fn list_items(v: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    for item in v.split(',') {
        let item = item.trim_matches(' ');
        if item.is_empty() || item.len() > 24 || out.len() == 8 {
            return None;
        }
        out.push(item);
    }
    Some(out)
}

/// Id derived from a widget's text: ASCII lowercase, every run of other
/// bytes (non-ASCII included) one `_`, no `_` at either end, ≤24 bytes, and
/// an `n` prefix when it would start with a digit.  Empty when the text has
/// no ASCII letter or digit.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.bytes() {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('_');
            }
            gap = false;
            out.push(char::from(c.to_ascii_lowercase()));
        } else {
            gap = true;
        }
    }
    let fit = |s: &mut String| {
        s.truncate(24);
        while s.ends_with('_') {
            s.pop();
        }
    };
    fit(&mut out);
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert(0, 'n');
        fit(&mut out);
    }
    out
}

/// `([a-z][a-z0-9_]{0,23}\.)?[a-z][a-z0-9_]{0,23}`.
fn valid_signal(s: &str) -> bool {
    match s.split_once('.') {
        Some((bed, sig)) => valid_ident_id(bed) && valid_ident_id(sig),
        None => valid_ident_id(s),
    }
}

/// A font family name as the font library writes them (`font_pack::
/// valid_family`, restated here because this leaf mounts alone in host
/// tests): 1..=23 bytes of lower-case letters, digits and `-`.
pub fn valid_font_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 23
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Medical monitoring and imaging widgets.  An exhaustive match on purpose:
/// a new `Kind` does not compile until someone decides which side it is on.
pub fn is_medical_kind(kind: Kind) -> bool {
    match kind {
        Kind::Window
        | Kind::Col
        | Kind::Row
        | Kind::Grid
        | Kind::Panel
        | Kind::Scroll
        | Kind::Label
        | Kind::Heading
        | Kind::Input
        | Kind::Textarea
        | Kind::Button
        | Kind::Toggle
        | Kind::Check
        | Kind::Select
        | Kind::List
        | Kind::Progress
        | Kind::Gauge
        | Kind::Metric
        | Kind::Table
        | Kind::Clock
        | Kind::Timer
        | Kind::Spacer
        | Kind::Canvas
        | Kind::Barcode
        | Kind::View3d
        | Kind::Camera => false,
        Kind::Wave
        | Kind::Vital
        | Kind::VitalGroup
        | Kind::AlarmBar
        | Kind::Trend
        | Kind::TrendTable
        | Kind::Events
        | Kind::CaseTimer
        | Kind::NibpCycle
        | Kind::Infusion
        | Kind::FluidBalance
        | Kind::BedGrid
        | Kind::WaveStack
        | Kind::TwelveLead
        | Kind::Strip
        | Kind::Spectrogram
        | Kind::LoopXY
        | Kind::Scatter
        | Kind::Histogram
        | Kind::BarRange
        | Kind::Delta
        | Kind::StateChip
        | Kind::Results
        | Kind::StateTimeline
        | Kind::Timeline
        | Kind::EventCounter
        | Kind::ImageW
        | Kind::Cine
        | Kind::MMode
        | Kind::Caliper
        | Kind::Annotate
        | Kind::Thumbs
        | Kind::VideoW
        | Kind::MarGrid => true,
    }
}

/// True when the document holds any medical widget.  Such a window is drawn
/// WHOLLY in the builtin Edge Neo font, whatever `font=` or the UI font
/// setting says (font library, 2026-11-28): the never-cut value logic and
/// the 2026-11-06 clinical sign-off are tied to those glyphs, and a signed-
/// off screen must neither change nor mix typefaces around its readings.
pub fn window_is_medical(doc: &Doc) -> bool {
    doc.nodes.iter().any(|n| is_medical_kind(n.kind))
}

/// Strict decimal integer: optional `-`, 1..=6 digits.
fn parse_int(v: &str) -> Option<i32> {
    let digits = v.strip_prefix('-').unwrap_or(v);
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

/// Check one attribute value against its rule; `Err` = error code.
fn check_value(node: &Node, rule: Rule, value: &str) -> Result<(), &'static str> {
    let ok = match rule {
        Rule::Enum(set) => set.contains(&value),
        Rule::Int(lo, hi) => parse_int(value).is_some_and(|n| (lo..=hi).contains(&n)),
        Rule::Text(max) => {
            if value.len() > max {
                return Err("text-too-long");
            }
            !value.is_empty()
        }
        Rule::List => list_items(value).is_some(),
        Rule::Path => {
            return if valid_fs_path(value) {
                Ok(())
            } else {
                Err("bad-path")
            }
        }
        Rule::Font => valid_font_name(value),
        Rule::Handler => return parse_handler(value).map(|_| ()),
        Rule::PyHandler => matches!(parse_handler(value), Ok(Handler::Python(_))),
        Rule::Signal => valid_signal(value),
        Rule::SignalList => {
            let n = value.split(',').count();
            n <= MAX_SIGNAL_LIST && value.split(',').all(valid_signal)
        }
        Rule::SignalListWide => {
            let n = value.split(',').count();
            n <= MAX_SIGNAL_LIST_WIDE && value.split(',').all(valid_signal)
        }
        Rule::OptionValue => node
            .attr("options")
            .and_then(list_items)
            .is_some_and(|items| items.contains(&value)),
        Rule::AiTasks => return ai_layers(value).map(|_| ()).ok_or("ai-task"),
        Rule::AiMask => {
            let layers = node_ai_layers(node);
            return match parse_unit_x100(value) {
                Some(v) if v <= 80 && layers.seg => Ok(()),
                _ => Err("ai-mask"),
            };
        }
        Rule::AiText => {
            return if AI_TEXT_POS.contains(&value) && node_ai_layers(node).txt {
                Ok(())
            } else {
                Err("ai-text")
            };
        }
        Rule::AiClasses => {
            let l = node_ai_layers(node);
            return if l.det && ai_classes_ok(value) {
                Ok(())
            } else {
                Err("ai-class")
            };
        }
        Rule::AiSegClasses => {
            return if node_ai_layers(node).seg && ai_classes_ok(value) {
                Ok(())
            } else {
                Err("ai-class")
            };
        }
        Rule::AiLabel => {
            if node_ai_layers(node).det {
                return ai_label_fields(value).map(|_| ()).ok_or("ai-label");
            }
            if value.len() > 16 {
                return Err("text-too-long");
            }
            !value.is_empty()
        }
    };
    if ok {
        Ok(())
    } else if matches!(rule, Rule::PyHandler) {
        Err("bad-handler")
    } else {
        Err("bad-value")
    }
}

/// Which AI layers a `video ai=` value asks for (2026-12-09).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiLayers {
    pub det: bool,
    pub seg: bool,
    pub txt: bool,
}

/// `video text=` positions of the caption panel.
pub const AI_TEXT_POS: &[&str] = &["top-left", "top-right", "bottom-center"];
/// `video classes=` entries at most.
pub const AI_MAX_CLASSES: usize = 8;
/// `video label=` fields (with `det`).
pub const AI_LABEL_FIELDS: &[&str] = &["class", "score", "age", "tile"];

/// Parse `ai=`: `off` / `on` = no layer (`on` is the scripted demo
/// overlay), else 1..=3 distinct of det/seg/txt.  `None` = `ai-task`.
pub fn ai_layers(v: &str) -> Option<AiLayers> {
    let mut l = AiLayers::default();
    if v == "off" || v == "on" {
        return Some(l);
    }
    for t in v.split(',') {
        let slot = match t {
            "det" => &mut l.det,
            "seg" => &mut l.seg,
            "txt" => &mut l.txt,
            _ => return None,
        };
        if *slot {
            return None;
        }
        *slot = true;
    }
    Some(l)
}

fn node_ai_layers(node: &Node) -> AiLayers {
    node.attr("ai").and_then(ai_layers).unwrap_or_default()
}

/// `0`, `1`, or `0.` / `1.` + 1-2 digits, as hundredths (0..=100).
pub fn parse_unit_x100(v: &str) -> Option<u32> {
    let (int, frac) = v.split_once('.').unwrap_or((v, ""));
    if v.contains('.') && (frac.is_empty() || frac.len() > 2) {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole = match int {
        "0" => 0,
        "1" => 100,
        _ => return None,
    };
    let mut f = 0u32;
    for (i, b) in frac.bytes().enumerate() {
        f += u32::from(b - b'0') * if i == 0 { 10 } else { 1 };
    }
    let x = whole + f;
    (x <= 100).then_some(x)
}

/// One `classes=` entry: name, colour 0xRRGGBB, min score x100 (0 = none).
pub fn ai_class_entry(e: &str) -> Option<(&str, u32, u32)> {
    let mut it = e.split(':');
    let name = it.next()?;
    let color = it.next()?;
    let min = it.next();
    if it.next().is_some() {
        return None;
    }
    let nb = name.as_bytes();
    if nb.is_empty()
        || nb.len() > 16
        || !nb[0].is_ascii_lowercase()
        || !nb
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let hex = color.strip_prefix('#')?;
    if !(hex.len() == 3 || hex.len() == 6) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let raw = u32::from_str_radix(hex, 16).ok()?;
    let rgb = if hex.len() == 3 {
        let (r, g, b) = ((raw >> 8) & 0xF, (raw >> 4) & 0xF, raw & 0xF);
        (r * 17) << 16 | (g * 17) << 8 | (b * 17)
    } else {
        raw
    };
    let min = match min {
        Some(m) => parse_unit_x100(m)?,
        None => 0,
    };
    Some((name, rgb, min))
}

fn ai_classes_ok(v: &str) -> bool {
    let n = v.split(',').count();
    if n > AI_MAX_CLASSES {
        return false;
    }
    let mut names: [&str; AI_MAX_CLASSES] = [""; AI_MAX_CLASSES];
    for (i, e) in v.split(',').enumerate() {
        let Some((name, _, _)) = ai_class_entry(e) else {
            return false;
        };
        if names[..i].contains(&name) {
            return false;
        }
        names[i] = name;
    }
    true
}

/// `label=` fields with `det` as a bit set (bit i = `AI_LABEL_FIELDS[i]`).
pub fn ai_label_fields(v: &str) -> Option<u8> {
    let mut bits = 0u8;
    for t in v.split(',') {
        let i = AI_LABEL_FIELDS.iter().position(|f| *f == t)?;
        if bits & (1 << i) != 0 {
            return None;
        }
        bits |= 1 << i;
    }
    Some(bits)
}

/// Look up `key` in the kind's attribute table (common, container, own).
fn rule_for(kind: Kind, key: &str) -> Option<Rule> {
    let own = schema(kind).0;
    let container: &[(&str, Rule)] = if kind.is_container() { CONTAINER } else { &[] };
    COMMON
        .iter()
        .chain(container)
        .chain(own)
        .find(|(k, _)| *k == key)
        .map(|(_, r)| *r)
}

/// Validate one node: children → text → attrs → required → cross-checks.
fn validate_node(doc: &Doc, idx: usize) -> Result<(), Error> {
    let node = &doc.nodes[idx];
    let line = node.line;
    if !node.kind.is_container() {
        if let Some(&child) = node.children.first() {
            let c = &doc.nodes[child];
            return Err(Error::new(c.line, "leaf-has-children", c.kind.name()));
        }
    }
    if node.text.len() > MAX_TEXT_BYTES {
        return Err(Error::new(line, "text-too-long", &node.text));
    }
    for (i, (key, value)) in node.attrs.iter().enumerate() {
        let rule = rule_for(node.kind, key).ok_or_else(|| Error::new(line, "unknown-attr", key))?;
        if node.attrs[..i].iter().any(|(k, _)| k == key) {
            return Err(Error::new(line, "duplicate-attr", key));
        }
        check_value(node, rule, value)
            .map_err(|code| Error::new(line, code, &alloc::format!("{key}={value}")))?;
    }
    for &req in schema(node.kind).1 {
        if node.attr(req).is_none() {
            return Err(Error::new(line, "missing-attr", req));
        }
    }
    if let (Some(lo), Some(hi)) = (
        node.attr("min").and_then(parse_int),
        node.attr("max").and_then(parse_int),
    ) {
        if matches!(node.kind, Kind::Gauge | Kind::Metric) && lo >= hi {
            return Err(Error::new(line, "bad-value", "min must be below max"));
        }
    }
    if let (Some(lo), Some(hi)) = (
        node.attr("lo").and_then(parse_int),
        node.attr("hi").and_then(parse_int),
    ) {
        if matches!(node.kind, Kind::Vital | Kind::Trend | Kind::BarRange) && lo >= hi {
            return Err(Error::new(line, "bad-value", "lo must be below hi"));
        }
    }
    if let (Some(lo), Some(hi)) = (
        node.attr("target_lo").and_then(parse_int),
        node.attr("target_hi").and_then(parse_int),
    ) {
        if node.kind == Kind::BarRange && lo >= hi {
            return Err(Error::new(
                line,
                "bad-value",
                "target_lo must be below target_hi",
            ));
        }
    }
    Ok(())
}

/// The id `validate` derives for a node that has none (phase 2b, pub): text
/// slug, then the `src` slug (with the trend/trend-table suffix, Controller
/// Ruling 6), then the kind fallback.  `None` when nothing is derivable —
/// `validate` reports `needs-id`; the medical edit applier uses this to
/// predict the id of a node it is about to add for the duplicate check.
pub fn derive_id(node: &Node) -> Option<String> {
    let mut id = slug(&node.text);
    // Text wins, then the signal name (2026-11-04); a text with no
    // ASCII letter falls through to `src` rather than `needs-id`.
    if id.is_empty() && is_signal_kind(node.kind) {
        // `scatter` binds `x`/`y`, not `src` (phase 3).
        let src = node.attr("src").or_else(|| node.attr("x")).unwrap_or("");
        id = slug(src);
        let suffix = match node.kind {
            Kind::Trend => "_trend",
            Kind::TrendTable => "_table",
            // Phase 3: a montage/plot on the same signal as a vital must not
            // collide with it (same Ruling-6 reason as `_trend`).
            Kind::WaveStack => "_stack",
            Kind::TwelveLead => "_12l",
            Kind::Strip => "_strip",
            Kind::Spectrogram => "_spec",
            Kind::LoopXY => "_loop",
            Kind::Scatter => "_scat",
            Kind::Histogram => "_hist",
            Kind::BarRange => "_bar",
            Kind::Delta => "_delta",
            Kind::Results => "_res",
            Kind::StateTimeline => "_stl",
            Kind::ImageW => "_img",
            Kind::Cine => "_cine",
            Kind::MMode => "_mm",
            Kind::Caliper => "_cal",
            Kind::Thumbs => "_thumb",
            Kind::VideoW => "_vid",
            _ => "",
        };
        if !id.is_empty() && !suffix.is_empty() {
            id.truncate(24 - suffix.len());
            while id.ends_with('_') {
                id.pop();
            }
            id.push_str(suffix);
        }
    }
    if id.is_empty() {
        id = kind_fallback_id(node)?;
    }
    Some(id)
}

/// Schema-check every node in pre-order (so the first error reported is the
/// first in the source, matching `tools/nxui_check.py`), resolve ids, and
/// enforce id uniqueness.
fn validate(doc: &mut Doc) -> Result<(), Error> {
    for idx in 0..doc.nodes.len() {
        validate_node(doc, idx)?;
        let node = &doc.nodes[idx];
        let (kind, line) = (node.kind, node.line);
        if node.id.is_empty() && is_id_kind(kind) {
            let id = derive_id(node).unwrap_or_default();
            if id.is_empty() {
                return Err(Error::new(line, "needs-id", kind.name()));
            }
            doc.nodes[idx].id = id;
        }
        let id = &doc.nodes[idx].id;
        if !id.is_empty() && doc.nodes[..idx].iter().any(|n| &n.id == id) {
            return Err(Error::new(line, "duplicate-id", id));
        }
    }
    // `on=set:` targets, once every id is known (a target may be defined
    // further down the document).
    for idx in 0..doc.nodes.len() {
        let node = &doc.nodes[idx];
        let Some(Ok(Handler::Set { target, text })) = node.attr("on").map(parse_handler) else {
            continue;
        };
        // An `events` bar is pressed through the medical path
        // (`ui_engine::press_action`), which runs no `set:` - refuse it here
        // rather than accept an action that never happens (review 2026-11-28).
        if node.kind == Kind::Events {
            return Err(Error::new(node.line, "bad-handler", "set:"));
        }
        // The target must exist, be another widget, and hold something: a
        // container has nothing to set.
        let target_ok = target != node.id
            && doc
                .find(target)
                .is_some_and(|t| !doc.nodes[t].kind.is_container());
        if !target_ok {
            return Err(Error::new(node.line, "set-target", target));
        }
        // A plain button holds no value to substitute; a password must not
        // be copied into another widget in clear, with no script for the
        // security scan to read.
        let no_value = node.kind == Kind::Button || node.attr("kind") == Some("password");
        if no_value && text.contains(SET_VALUE_PLACEHOLDER) {
            return Err(Error::new(node.line, "set-value", text));
        }
    }
    // One live picture pane per window (2026-12-10): `video src=live` is the
    // single live source, so a second pane would show the same frame twice and
    // double the delay the warning bar reports.  The literal mirrors
    // `ui_engine::LIVE_SRC` (this leaf cannot import the engine).
    let mut live_seen = false;
    for node in &doc.nodes {
        if node.kind == Kind::VideoW && node.attr("src") == Some("live") {
            if live_seen {
                return Err(Error::new(node.line, "live-twice", "live"));
            }
            live_seen = true;
        }
    }
    // `on=say:` / `on=listen:` (2026-12-02).  Never in a medical window:
    // alarms belong to the safety MCU's own sound path, and a voice talking
    // over (or a microphone recording during) an alarm is exactly what the
    // speech strategy rules out (docs/superpowers/specs/2026-12-02-speech-strategy.md).
    let medical = window_is_medical(doc);
    for idx in 0..doc.nodes.len() {
        let node = &doc.nodes[idx];
        let h = match node.attr("on").map(parse_handler) {
            Some(Ok(h @ (Handler::Say(_) | Handler::Listen(_)))) => h,
            _ => continue,
        };
        if medical || node.kind == Kind::Events {
            return Err(Error::new(node.line, "speech-medical", node.kind.name()));
        }
        match h {
            Handler::Say(text) => {
                let no_value = node.kind == Kind::Button || node.attr("kind") == Some("password");
                if no_value && text.contains(SET_VALUE_PLACEHOLDER) {
                    return Err(Error::new(node.line, "say-value", text));
                }
            }
            Handler::Listen(target) => {
                let ok = doc.find(target).is_some_and(|t| {
                    matches!(doc.nodes[t].kind, Kind::Input | Kind::Textarea)
                        && doc.nodes[t].attr("kind") != Some("password")
                });
                if !ok {
                    return Err(Error::new(node.line, "listen-target", target));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// ── Canonical renderer ─────────────────────────────────────────────────────
//
// Phase 2b (2026-11-05): the medical edit-op applier mutates a `Doc` and the
// result must be saved and re-parsed, so the tree needs a source form.
// `parse(render(doc))` is the identity on (kind, id, text, attrs, depth).

/// Append `text` to `out` as a quoted STRING, escaping `"` and `\`.
fn push_quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
}

/// Canonical source for a parsed document: 2-space indent per depth, the
/// line order `type #id "text" attrs…`, attributes in stored order.  `#id`
/// is written only when the source had an explicit id; a derived (slug) id
/// stays derived so it follows a later text/`src` edit.  Attribute values
/// are quoted unless they are WORD tokens; the primary text is quoted
/// whenever present.
pub fn render(doc: &Doc) -> String {
    let mut out = String::new();
    for node in &doc.nodes {
        for _ in 0..node.depth {
            out.push_str("  ");
        }
        out.push_str(node.kind.name());
        if node.explicit_id {
            out.push_str(" #");
            out.push_str(&node.id);
        }
        if !node.text.is_empty() {
            out.push(' ');
            push_quoted(&mut out, &node.text);
        }
        for (key, value) in &node.attrs {
            out.push(' ');
            out.push_str(key);
            out.push('=');
            if !value.is_empty() && value.bytes().all(is_word_byte) {
                out.push_str(value);
            } else {
                push_quoted(&mut out, value);
            }
        }
        out.push('\n');
    }
    out
}

impl Doc {
    /// The handler node `idx` fires: its `on=`, else its id for the
    /// click-like kinds.  Values were validated by `parse`.
    ///
    /// The default goes through the same handler grammar as an explicit
    /// `on=` (final review 2026-11-03): `button "Quit"` has id `quit`, and a
    /// reader — or a 0.5B writing a Quit button — expects the builtin, not a
    /// lookup of a Python `quit` function that usually does not exist and
    /// would leave the button silently dead.  An id is always a valid
    /// handler name (`[a-z][a-z0-9_]{0,23}`), so only `quit`/`clear` change.
    pub fn handler(&self, idx: usize) -> Option<Handler<'_>> {
        let node = self.nodes.get(idx)?;
        match node.attr("on") {
            Some(v) => parse_handler(v).ok(),
            None if has_default_handler(node.kind) && !node.id.is_empty() => {
                parse_handler(&node.id).ok()
            }
            None => None,
        }
    }
}
