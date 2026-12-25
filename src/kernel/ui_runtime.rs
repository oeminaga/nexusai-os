//! NXUI runtime state machine (2026-11-03, phase 2).
//!
//! Owns everything a running NXUI window remembers — input text, toggles,
//! select choices, values set from Python, focus, timers — and turns raw
//! input (keys, pointer presses, clock ticks) into `Action`s: builtin
//! actions the kernel engine executes itself (`save:`, `append:`, quit) and
//! Python handler calls.
//!
//! Why one native state machine with two draw backends (spec §4
//! refinement): the operator asked for "both" engines.  Behaviour written
//! twice (Rust and Python) would drift; looks written twice are what
//! "both" is for.  So behaviour lives here once, `ui_engine` draws natively
//! by default, and `ui.py` can draw the same state itself
//! (`renderer='python'`).  Keeping the loop's state in Rust also means a
//! running app allocates nothing in `MicroPython` per frame — the `EC=0x25` GC
//! corruption class that got `gui.App` banned for generated scripts.
//!
//! Pure alloc-only leaf over `ui_markup` + `ui_layout`, host-tested in
//! `tests/nxui_tests.rs`; never panics on any input sequence.  Set-1
//! scancodes, as every `_gui` script uses.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::ui_frame::{Frame, FrameError};
use super::ui_layout::{Layout, Rect};
use super::ui_markup::{list_items, Doc, Handler, Kind, MAX_TEXT_BYTES, VIEW3D_MODELS};
use super::ui_overlay::{self, Overlay};
use super::ui_view3d::{self, Mesh, View, PITCH_MAX, ZOOM_MAX, ZOOM_MIN};

// ESC..ENTER are `pub` for the medical `fluid_balance` input, which the
// engine edits itself (ui_engine, phase 2a Task 6, 2026-11-04).
pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
const KEY_SPACE: u16 = 57;
const KEY_UP: u16 = 72;
const KEY_LEFT: u16 = 75;
const KEY_RIGHT: u16 = 77;
const KEY_DOWN: u16 = 80;

/// `list`/`table` row caps for `set` (a log tail, not a database).
pub const MAX_ROWS: usize = 64;

/// Cap on a label set by the kernel (`App::set_text_native`).
pub const MAX_NATIVE_TEXT_BYTES: usize = 128;

/// One input event.  `ch` is the printable character of a key press, if
/// any; control keys carry only their scancode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Key {
        code: u16,
        ch: Option<char>,
    },
    Press {
        x: i32,
        y: i32,
    },
    /// The pointer moved with the button still held (2026-11-28): rotates
    /// the `view3d` the press landed on, nothing else.
    Drag {
        x: i32,
        y: i32,
    },
    /// The button went up: ends a drag.
    Release,
    Tick {
        now_ms: u32,
    },
}

/// What the engine must do after an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Call the Python handler `handler` for widget `id`.  `event` is one
    /// of `click | change | submit | done | draw`.
    Python {
        event: &'static str,
        id: String,
        handler: String,
    },
    /// Write `record_json() + "\n"` to the path, replacing it.
    Save(String),
    /// Append `record_json() + "\n"` to the path.
    Append(String),
    Quit,
    /// Export the anesthesia record (medical windows; no payload).
    Export,
    /// Settings window: apply the form / reset the limit it names.
    MedConfig,
    MedReset,
    /// USB sign-in window (2026-11-16): sign in and share / end the session.
    UsbSignIn,
    UsbStop,
    /// `on=say:` (2026-12-02): speak this text (`{value}` already resolved).
    Say(String),
    /// `on=listen:<id>` (2026-12-02): record a turn, transcribe, `set(id)`.
    Listen(String),
}

#[derive(Clone, Debug)]
enum State {
    None,
    Text(String),
    On(bool),
    Choice(usize),
    Num(i32),
    Rows(Vec<String>),
    /// `timer`.  Down mode (default): `left_ms` counts to zero and fires
    /// `done`.  Up mode (`mode=up`, 2026-11-07, the stopwatch): `left_ms` is
    /// the ELAPSED time, `running` is set from Python (`app.set(id, 'start')`),
    /// `last_ms` is the tick time it was last advanced to; it never fires.
    Timer {
        left_ms: u32,
        fired: bool,
        up: bool,
        running: bool,
        last_ms: u32,
    },
    /// `view3d` (2026-11-28).  `yaw` is kept in 0..360, `pitch` in
    /// +-`PITCH_MAX`, `zoom` in percent.  `spin_ms` is the tick time the
    /// spin was last advanced to (`None` until the first tick after it was
    /// switched on, so a paused window does not jump).  `model` indexes
    /// `VIEW3D_MODELS`; `None` is a mesh a script supplied.
    View3d {
        yaw: i32,
        pitch: i32,
        zoom: i32,
        spin: bool,
        wire: bool,
        model: Option<usize>,
        spin_ms: Option<u32>,
    },
}

/// Step of one arrow key or `left`/`right`/`up`/`down` command, degrees.
const VIEW3D_STEP: i32 = 15;
/// Step of one `+`/`-` key or `in`/`out` command, percent.
const VIEW3D_ZOOM_STEP: i32 = 20;
/// Spin rate: one degree every this many milliseconds (40 degrees/s, a
/// full turn in 9 s - slow enough to read a shape, fast enough to see it
/// is live).
const VIEW3D_SPIN_MS_PER_DEG: u32 = 25;
/// Drag sensitivity: pixels per degree.
const VIEW3D_DRAG_PX_PER_DEG: i32 = 2;

/// A running NXUI window.
pub struct App {
    doc: Doc,
    layout: Layout,
    state: Vec<State>,
    /// State at load, for the `clear` builtin.
    initial: Vec<State>,
    parent: Vec<Option<usize>>,
    focusables: Vec<usize>,
    focus: Option<usize>,
    dirty: Vec<bool>,
    full_redraw: bool,
    baseline_ms: Option<u32>,
    now_ms: u32,
    canvas_pending: Vec<bool>,
    /// Mesh of each `view3d` node (`None` for every other kind).
    meshes: Vec<Option<Mesh>>,
    /// Latest picture of each `camera` node (`None` until a script pushes one).
    frames: Vec<Option<Frame>>,
    /// Shapes a script put over each `camera` node (2026-12-18).
    overlays: Vec<Option<Overlay>>,
    /// The `view3d` a held press is rotating, and the pointer position the
    /// rotation has been applied up to.
    grab: Option<(usize, i32, i32)>,
}

fn is_focusable(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Input
            | Kind::Textarea
            | Kind::Button
            | Kind::Toggle
            | Kind::Check
            | Kind::Select
            | Kind::List
            // Focus is how the arrow keys reach the view.
            | Kind::View3d
    )
}

fn no_control(s: &str) -> bool {
    s.chars().all(|c| !c.is_control())
}

fn int_attr(doc: &Doc, idx: usize, key: &str, default: i32) -> i32 {
    doc.nodes[idx]
        .attr(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn options(doc: &Doc, idx: usize) -> Vec<&str> {
    doc.nodes[idx]
        .attr("options")
        .and_then(list_items)
        .unwrap_or_default()
}

/// Seconds rounded up, so a countdown shows 0:00 only when it is done.
fn ceil_secs(ms: u32) -> u32 {
    ms / 1000 + u32::from(!ms.is_multiple_of(1000))
}

fn initial_state(doc: &Doc, idx: usize) -> State {
    let node = &doc.nodes[idx];
    let value = node.attr("value");
    match node.kind {
        Kind::Input | Kind::Textarea | Kind::Barcode => {
            State::Text(String::from(value.unwrap_or("")))
        }
        Kind::Label | Kind::Heading | Kind::Button => State::Text(node.text.clone()),
        Kind::Toggle | Kind::Check => State::On(value == Some("on")),
        Kind::Select => {
            let opts = options(doc, idx);
            State::Choice(
                value
                    .and_then(|v| opts.iter().position(|o| *o == v))
                    .unwrap_or(0),
            )
        }
        Kind::Progress | Kind::Gauge | Kind::Metric => {
            State::Num(value.and_then(|v| v.parse().ok()).unwrap_or(0))
        }
        Kind::List | Kind::Table => State::Rows(Vec::new()),
        Kind::Timer => {
            let secs = u32::try_from(int_attr(doc, idx, "seconds", 60)).unwrap_or(60);
            let up = doc.nodes[idx].attr("mode") == Some("up");
            State::Timer {
                left_ms: if up { 0 } else { secs.saturating_mul(1000) },
                fired: up,
                up,
                running: false,
                last_ms: 0,
            }
        }
        Kind::View3d => State::View3d {
            yaw: int_attr(doc, idx, "yaw", 30).rem_euclid(360),
            pitch: int_attr(doc, idx, "pitch", 20).clamp(-PITCH_MAX, PITCH_MAX),
            zoom: int_attr(doc, idx, "zoom", 100).clamp(ZOOM_MIN, ZOOM_MAX),
            spin: node.attr("spin") == Some("on"),
            wire: node.attr("style") == Some("wire"),
            model: Some(ui_view3d::model_index(node.attr("model").unwrap_or("cube")).unwrap_or(0)),
            spin_ms: None,
        },
        _ => State::None,
    }
}

fn builtin_mesh(model: usize) -> Option<Mesh> {
    ui_view3d::builtin(VIEW3D_MODELS.get(model).copied().unwrap_or("cube"))
}

fn json_escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {
                let _ = core::fmt::write(out, format_args!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    r.w > 0
        && r.h > 0
        && x >= r.x
        && y >= r.y
        && i64::from(x) < i64::from(r.x) + i64::from(r.w)
        && i64::from(y) < i64::from(r.y) + i64::from(r.h)
}

impl App {
    /// Start a window over a validated document and its layout.
    pub fn new(doc: Doc, layout: Layout) -> App {
        let n = doc.nodes.len();
        let state: Vec<State> = (0..n).map(|i| initial_state(&doc, i)).collect();
        let mut parent = vec![None; n];
        for (i, node) in doc.nodes.iter().enumerate() {
            for &c in &node.children {
                if let Some(slot) = parent.get_mut(c) {
                    *slot = Some(i);
                }
            }
        }
        let focusables: Vec<usize> = (0..n)
            .filter(|&i| is_focusable(doc.nodes[i].kind))
            .collect();
        let canvas_pending = doc.nodes.iter().map(|nd| nd.kind == Kind::Canvas).collect();
        let meshes = state
            .iter()
            .map(|st| match st {
                State::View3d { model: Some(m), .. } => builtin_mesh(*m),
                _ => None,
            })
            .collect();
        let frames = vec![None; n];
        App {
            meshes,
            frames,
            // `camera overlay="..."`: the document's own drawing.  The
            // engine refused the window before this if it does not parse.
            overlays: doc
                .nodes
                .iter()
                .map(|nd| {
                    (nd.kind == Kind::Camera)
                        .then(|| nd.attr("overlay"))
                        .flatten()
                        .and_then(|src| ui_overlay::parse(src).ok())
                        .filter(|ov| !ov.shapes.is_empty())
                })
                .collect(),
            grab: None,
            focus: focusables.first().copied(),
            initial: state.clone(),
            state,
            parent,
            focusables,
            dirty: vec![false; n],
            full_redraw: true,
            baseline_ms: None,
            now_ms: 0,
            canvas_pending,
            doc,
            layout,
        }
    }

    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Lay the window out again (2026-12-17: the display changed size under
    /// an open window - an HDMI re-probe, `hdmi mode`, `camera follow`).
    /// Widget state, focus and values are kept; a pointer grab made against
    /// the old rectangles is dropped, and the next frame is a full redraw.
    pub fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
        self.grab = None;
        self.full_redraw = true;
    }

    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    fn mark(&mut self, idx: usize) {
        if let Some(d) = self.dirty.get_mut(idx) {
            *d = true;
        }
    }

    /// Queue node `idx` for redraw from outside the state machine: the
    /// medical glue in `ui_engine` marks a bound `vital`/`wave` when the
    /// signal bus changed what it shows (2026-11-04, Task 7).  Out-of-range
    /// indices are ignored.
    pub fn mark_dirty(&mut self, idx: usize) {
        self.mark(idx);
    }

    /// Nodes to redraw since the last call, sorted; `[0]` means everything.
    pub fn take_dirty(&mut self) -> Vec<usize> {
        let out = if self.full_redraw {
            vec![0]
        } else {
            (0..self.dirty.len()).filter(|&i| self.dirty[i]).collect()
        };
        self.full_redraw = false;
        self.dirty.iter_mut().for_each(|d| *d = false);
        out
    }

    fn set_focus(&mut self, idx: Option<usize>) {
        if idx != self.focus {
            if let Some(old) = self.focus {
                self.mark(old);
            }
            if let Some(new) = idx {
                self.mark(new);
            }
            self.focus = idx;
        }
    }

    fn move_focus(&mut self, forward: bool) {
        let n = self.focusables.len();
        if n == 0 {
            return;
        }
        let pos = self
            .focus
            .and_then(|f| self.focusables.iter().position(|&i| i == f))
            .unwrap_or(0);
        let next = if forward {
            (pos + 1) % n
        } else {
            (pos + n - 1) % n
        };
        self.set_focus(Some(self.focusables[next]));
    }

    /// The action a widget's handler resolves to for `event`.  `clear` is
    /// executed here and yields no action.
    fn fire(&mut self, idx: usize, event: &'static str) -> Option<Action> {
        let handler = self.doc.handler(idx)?;
        match handler {
            Handler::Quit => Some(Action::Quit),
            Handler::Export => Some(Action::Export),
            Handler::MedConfig => Some(Action::MedConfig),
            Handler::MedReset => Some(Action::MedReset),
            Handler::UsbSignIn => Some(Action::UsbSignIn),
            Handler::UsbStop => Some(Action::UsbStop),
            Handler::Clear => {
                self.clear();
                None
            }
            Handler::Save(p) => Some(Action::Save(String::from(p))),
            Handler::Append(p) => Some(Action::Append(String::from(p))),
            // `on=set:<target>:<text>`: done here, like `clear`, through the
            // same `set` a Python handler would call.  The target's own
            // handler is NOT fired (no chains, no loops), and a text the
            // target refuses changes nothing - the document was validated,
            // so what is left is a value typed at run time.
            Handler::Set { target, text } => {
                let target = String::from(target);
                let text =
                    text.replace(super::ui_markup::SET_VALUE_PLACEHOLDER, &self.value_at(idx));
                let _ = self.set(&target, &text);
                None
            }
            Handler::Say(text) => Some(Action::Say(
                text.replace(super::ui_markup::SET_VALUE_PLACEHOLDER, &self.value_at(idx)),
            )),
            Handler::Listen(target) => Some(Action::Listen(String::from(target))),
            Handler::Python(h) => Some(Action::Python {
                event,
                id: self.doc.nodes[idx].id.clone(),
                handler: String::from(h),
            }),
        }
    }

    /// Overwrite every text and picture this window holds, before its memory
    /// is freed (interpreter reset, 2026-12-24): what was typed, rows,
    /// drawings, camera pictures, the document.  The window is unusable
    /// afterwards.  Copies made earlier (an event, a returned value, a
    /// string that was replaced) are not reached.
    pub fn forget_values(&mut self) {
        use zeroize::Zeroize;
        for s in self.state.iter_mut().chain(self.initial.iter_mut()) {
            match s {
                State::Text(t) => t.zeroize(),
                State::Rows(rows) => rows.zeroize(),
                _ => {}
            }
        }
        for f in self.frames.iter_mut().flatten() {
            f.forget();
        }
        self.frames.fill_with(|| None);
        for o in self.overlays.iter_mut().flatten() {
            o.forget();
        }
        self.overlays.fill_with(|| None);
        for n in &mut self.doc.nodes {
            n.text.zeroize();
            for (_, v) in &mut n.attrs {
                v.zeroize();
            }
        }
    }

    fn clear(&mut self) {
        for i in 0..self.state.len() {
            if matches!(
                self.doc.nodes[i].kind,
                Kind::Input | Kind::Textarea | Kind::Toggle | Kind::Check | Kind::Select
            ) {
                self.state[i] = self.initial[i].clone();
                self.mark(i);
            }
        }
    }

    /// Activate a focused/pressed widget (button, toggle, check, select).
    fn activate(&mut self, idx: usize, forward: bool) -> Option<Action> {
        match self.doc.nodes[idx].kind {
            Kind::Button => self.fire(idx, "click"),
            Kind::Toggle | Kind::Check => {
                if let State::On(on) = &mut self.state[idx] {
                    *on = !*on;
                }
                self.mark(idx);
                self.fire(idx, "change")
            }
            Kind::Select => {
                let n = options(&self.doc, idx).len().max(1);
                if let State::Choice(c) = &mut self.state[idx] {
                    *c = if forward {
                        (*c + 1) % n
                    } else {
                        (*c + n - 1) % n
                    };
                }
                self.mark(idx);
                self.fire(idx, "change")
            }
            _ => None,
        }
    }

    fn type_char(&mut self, idx: usize, c: char) {
        let node = &self.doc.nodes[idx];
        let (default_max, is_number) = match node.kind {
            Kind::Input => (64, node.attr("kind") == Some("number")),
            Kind::Textarea => (512, false),
            _ => return,
        };
        if c.is_control() && c != '\n' {
            return;
        }
        if c == '\n' && node.kind != Kind::Textarea {
            return;
        }
        if is_number && !(c.is_ascii_digit() || c == '-' || c == '.') {
            return;
        }
        let max = usize::try_from(int_attr(&self.doc, idx, "max", default_max)).unwrap_or(64);
        if let State::Text(t) = &mut self.state[idx] {
            if t.len() + c.len_utf8() <= max {
                t.push(c);
                self.dirty[idx] = true;
            }
        }
    }

    fn on_key(&mut self, code: u16, ch: Option<char>) -> Vec<Action> {
        // The virtio and USB HID keyboards report arrows with the evdev
        // codes (103/105/106/108), not the set-1 ones above, so the arrows
        // did nothing in an NXUI window (found by the `viewer3d` QEMU check,
        // 2026-11-28).  Both sets are taken.
        let code = match code {
            103 => KEY_UP,
            105 => KEY_LEFT,
            106 => KEY_RIGHT,
            108 => KEY_DOWN,
            c => c,
        };
        let focus = self.focus;
        let kind = focus.map(|f| self.doc.nodes[f].kind);
        let text_focus = matches!(kind, Some(Kind::Input | Kind::Textarea));
        if let (Some(f), Some(c), true) = (focus, ch, text_focus) {
            if !c.is_control() {
                self.type_char(f, c);
                return Vec::new();
            }
        }
        // A focused `view3d` takes the arrows and +/- (Tab still moves on).
        if let (Some(f), Some(Kind::View3d)) = (focus, kind) {
            let cmd = match (code, ch) {
                (KEY_LEFT, _) => Some("left"),
                (KEY_RIGHT, _) => Some("right"),
                (KEY_UP, _) => Some("up"),
                (KEY_DOWN, _) => Some("down"),
                (KEY_ENTER | KEY_SPACE, _) => Some("toggle-spin"),
                (_, Some('+' | '=')) => Some("in"),
                (_, Some('-')) => Some("out"),
                _ => None,
            };
            if let Some(cmd) = cmd {
                let _ = self.view3d_command(f, cmd);
                return Vec::new();
            }
        }
        let mut out = Vec::new();
        match code {
            KEY_ESC => out.push(Action::Quit),
            KEY_TAB | KEY_DOWN => self.move_focus(true),
            KEY_UP => self.move_focus(false),
            KEY_BACKSPACE => {
                if let (Some(f), true) = (focus, text_focus) {
                    if let State::Text(t) = &mut self.state[f] {
                        if t.pop().is_some() {
                            self.dirty[f] = true;
                        }
                    }
                }
            }
            KEY_ENTER => match (focus, kind) {
                (Some(f), Some(Kind::Textarea)) => self.type_char(f, '\n'),
                (Some(f), Some(Kind::Input)) => {
                    if self.doc.nodes[f].attr("on").is_some() {
                        out.extend(self.fire(f, "submit"));
                    } else {
                        self.move_focus(true);
                    }
                }
                (Some(f), _) => out.extend(self.activate(f, true)),
                _ => {}
            },
            KEY_SPACE => {
                if let Some(f) = focus {
                    out.extend(self.activate(f, true));
                }
            }
            KEY_LEFT | KEY_RIGHT => {
                if let (Some(f), Some(Kind::Select)) = (focus, kind) {
                    out.extend(self.activate(f, code == KEY_RIGHT));
                }
            }
            _ => {}
        }
        out
    }

    /// True when (x, y) lies inside every scroll viewport above `idx`.
    fn visible_at(&self, idx: usize, x: i32, y: i32) -> bool {
        let mut at = self.parent.get(idx).copied().flatten();
        while let Some(p) = at {
            if self.doc.nodes[p].kind == Kind::Scroll && !contains(self.layout.rects[p], x, y) {
                return false;
            }
            at = self.parent.get(p).copied().flatten();
        }
        true
    }

    fn on_press(&mut self, x: i32, y: i32) -> Vec<Action> {
        let hit = self.focusables.iter().copied().find(|&i| {
            self.layout.rects.get(i).is_some_and(|r| contains(*r, x, y)) && self.visible_at(i, x, y)
        });
        self.grab = None;
        let Some(idx) = hit else {
            return Vec::new();
        };
        self.set_focus(Some(idx));
        if self.doc.nodes[idx].kind == Kind::View3d {
            // Taking hold of the model stops it turning under the hand.
            let _ = self.view3d_command(idx, "stop");
            self.grab = Some((idx, x, y));
        }
        self.activate(idx, true).into_iter().collect()
    }

    /// Rotate the grabbed `view3d` by the pointer travel since the last
    /// applied position; the sub-degree remainder stays in the grab.
    fn on_drag(&mut self, x: i32, y: i32) {
        let Some((idx, gx, gy)) = self.grab else {
            return;
        };
        let dyaw = x.saturating_sub(gx) / VIEW3D_DRAG_PX_PER_DEG;
        let dpitch = y.saturating_sub(gy) / VIEW3D_DRAG_PX_PER_DEG;
        if dyaw == 0 && dpitch == 0 {
            return;
        }
        self.grab = Some((
            idx,
            gx + dyaw * VIEW3D_DRAG_PX_PER_DEG,
            gy + dpitch * VIEW3D_DRAG_PX_PER_DEG,
        ));
        if let Some(State::View3d { yaw, pitch, .. }) = self.state.get_mut(idx) {
            *yaw = (*yaw + dyaw % 360).rem_euclid(360);
            *pitch = pitch.saturating_add(dpitch).clamp(-PITCH_MAX, PITCH_MAX);
            self.mark(idx);
        }
    }

    /// One `view3d` command: the words `app.set` accepts and the keys map
    /// to.  `Err` for anything else, a value out of range, or bad OBJ text.
    fn view3d_command(&mut self, idx: usize, cmd: &str) -> Result<(), &'static str> {
        let bad = Err("bad-value");
        if let Some(text) = cmd.strip_prefix("obj:") {
            let mesh = ui_view3d::parse_obj(text).map_err(|_| "bad-value")?;
            if let (Some(slot), Some(State::View3d { model, .. })) =
                (self.meshes.get_mut(idx), self.state.get_mut(idx))
            {
                *slot = Some(mesh);
                *model = None;
            }
            self.mark(idx);
            return Ok(());
        }
        let initial = self.initial.get(idx).cloned();
        let Some(State::View3d {
            yaw,
            pitch,
            zoom,
            spin,
            wire,
            model,
            spin_ms,
        }) = self.state.get_mut(idx)
        else {
            return Err("read-only");
        };
        let int =
            |v: &str, lo: i32, hi: i32| v.parse::<i32>().ok().filter(|n| (lo..=hi).contains(n));
        let mut new_model = None;
        match cmd {
            "left" => *yaw = (*yaw - VIEW3D_STEP).rem_euclid(360),
            "right" => *yaw = (*yaw + VIEW3D_STEP).rem_euclid(360),
            "up" => *pitch = (*pitch + VIEW3D_STEP).min(PITCH_MAX),
            "down" => *pitch = (*pitch - VIEW3D_STEP).max(-PITCH_MAX),
            "in" => *zoom = (*zoom + VIEW3D_ZOOM_STEP).min(ZOOM_MAX),
            "out" => *zoom = (*zoom - VIEW3D_ZOOM_STEP).max(ZOOM_MIN),
            "spin" | "stop" | "toggle-spin" => {
                *spin = match cmd {
                    "spin" => true,
                    "stop" => false,
                    _ => !*spin,
                };
                *spin_ms = None;
            }
            "solid" => *wire = false,
            "wire" => *wire = true,
            // The view only: a script's mesh or a chosen model stays.
            "reset" => {
                if let Some(State::View3d {
                    yaw: y0,
                    pitch: p0,
                    zoom: z0,
                    ..
                }) = initial
                {
                    (*yaw, *pitch, *zoom) = (y0, p0, z0);
                }
            }
            _ => match cmd.split_once('=') {
                Some(("yaw", v)) => match int(v, -360, 360) {
                    Some(n) => *yaw = n.rem_euclid(360),
                    None => return bad,
                },
                Some(("pitch", v)) => match int(v, -PITCH_MAX, PITCH_MAX) {
                    Some(n) => *pitch = n,
                    None => return bad,
                },
                Some(("zoom", v)) => match int(v, ZOOM_MIN, ZOOM_MAX) {
                    Some(n) => *zoom = n,
                    None => return bad,
                },
                // `spin=on|off` / `wire=on|off` (2026-11-28): a toggle's own
                // value, so `toggle on=set:view:wire={value}` needs no Python
                // to map on/off onto wire/solid.
                Some(("spin", v)) => match v {
                    "on" | "off" => {
                        *spin = v == "on";
                        *spin_ms = None;
                    }
                    _ => return bad,
                },
                Some(("wire", v)) => match v {
                    "on" | "off" => *wire = v == "on",
                    _ => return bad,
                },
                Some(("model", v)) => match ui_view3d::model_index(v) {
                    Some(m) => {
                        *model = Some(m);
                        new_model = Some(m);
                    }
                    None => return bad,
                },
                _ => return bad,
            },
        }
        if let (Some(m), Some(slot)) = (new_model, self.meshes.get_mut(idx)) {
            *slot = builtin_mesh(m);
        }
        self.mark(idx);
        Ok(())
    }

    /// Push a picture into `camera` widget `id` (`channels` 1 = gray, 3 =
    /// RGB888).  Errors: `no-such-id`, `bad-kind` (not a camera widget),
    /// `bad-value` (size, channel count or byte count wrong).
    pub fn set_frame(
        &mut self,
        id: &str,
        data: &[u8],
        w: usize,
        h: usize,
        channels: usize,
    ) -> Result<(), &'static str> {
        let idx = self.doc.find(id).ok_or("no-such-id")?;
        if self.doc.nodes[idx].kind != Kind::Camera {
            return Err("bad-kind");
        }
        let slot = &mut self.frames[idx];
        let res = match slot {
            Some(f) => f.replace(data, w, h, channels),
            None => Frame::new(data, w, h, channels, 1).map(|f| *slot = Some(f)),
        };
        res.map_err(|FrameError::BadFrame| "bad-value")?;
        self.mark(idx);
        Ok(())
    }

    /// The picture of `camera` node `idx`, for a renderer.
    pub fn frame(&self, idx: usize) -> Option<&Frame> {
        self.frames.get(idx)?.as_ref()
    }

    /// The drawing over `camera` node `idx`, for a renderer.
    pub fn overlay(&self, idx: usize) -> Option<&Overlay> {
        self.overlays.get(idx)?.as_ref()
    }

    /// True while a press is holding a `view3d` (the engine sends `Drag` /
    /// `Release` only then).
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// How the mesh of `view3d` node `idx` is coloured: the builtin's own
    /// surface, flat for a mesh a script supplied.
    pub fn view3d_surface(&self, idx: usize) -> ui_view3d::Surface {
        match self.state.get(idx) {
            Some(State::View3d { model: Some(m), .. }) => {
                ui_view3d::surface_of(VIEW3D_MODELS.get(*m).copied().unwrap_or("cube"))
            }
            _ => ui_view3d::Surface::Flat,
        }
    }

    /// The builtin model NAME of `view3d` node `idx`; `None` for a mesh a
    /// script supplied (`app.mesh`, `obj:`), which has no baked texture and
    /// stays flat (2026-12-13).
    pub fn view3d_model_name(&self, idx: usize) -> Option<&'static str> {
        match self.state.get(idx) {
            Some(State::View3d { model: Some(m), .. }) => VIEW3D_MODELS.get(*m).copied(),
            _ => None,
        }
    }

    /// The view and mesh of `view3d` node `idx`, for a renderer.
    pub fn view3d(&self, idx: usize) -> Option<(View, &Mesh)> {
        let Some(State::View3d {
            yaw,
            pitch,
            zoom,
            wire,
            ..
        }) = self.state.get(idx)
        else {
            return None;
        };
        let mesh = self.meshes.get(idx)?.as_ref()?;
        Some((
            View {
                yaw: *yaw,
                pitch: *pitch,
                zoom: *zoom,
                wire: *wire,
            },
            mesh,
        ))
    }

    fn on_tick(&mut self, now_ms: u32) -> Vec<Action> {
        let mut out = Vec::new();
        let prev_secs = self.now_ms / 1000;
        self.now_ms = now_ms;
        let base = *self.baseline_ms.get_or_insert(now_ms);
        let elapsed = now_ms.wrapping_sub(base);
        for i in 0..self.state.len() {
            match self.doc.nodes[i].kind {
                Kind::Clock if now_ms / 1000 != prev_secs => self.mark(i),
                // A progress bar with `seconds=` fills itself (2026-11-07).
                Kind::Progress if self.doc.nodes[i].attr("seconds").is_some() => {
                    let total = u64::try_from(int_attr(&self.doc, i, "seconds", 1))
                        .unwrap_or(1)
                        .saturating_mul(1000);
                    let pct = i32::try_from((u64::from(elapsed) * 100 / total.max(1)).min(100))
                        .unwrap_or(100);
                    if let State::Num(n) = &mut self.state[i] {
                        if *n != pct {
                            *n = pct;
                            self.dirty[i] = true;
                        }
                    }
                }
                Kind::Timer if self.doc.nodes[i].attr("mode") == Some("up") => {
                    if let State::Timer {
                        left_ms,
                        running: true,
                        last_ms,
                        ..
                    } = &mut self.state[i]
                    {
                        let next = left_ms.saturating_add(now_ms.wrapping_sub(*last_ms));
                        *last_ms = now_ms;
                        if next / 100 != *left_ms / 100 {
                            self.dirty[i] = true;
                        }
                        *left_ms = next;
                    }
                }
                Kind::Timer => {
                    let total = u32::try_from(int_attr(&self.doc, i, "seconds", 60))
                        .unwrap_or(60)
                        .saturating_mul(1000);
                    let left = total.saturating_sub(elapsed);
                    let mut fire = false;
                    if let State::Timer { left_ms, fired, .. } = &mut self.state[i] {
                        if ceil_secs(*left_ms) != ceil_secs(left) {
                            self.dirty[i] = true;
                        }
                        *left_ms = left;
                        if left == 0 && !*fired {
                            *fired = true;
                            fire = true;
                        }
                    }
                    if fire {
                        out.extend(self.fire(i, "done"));
                    }
                }
                Kind::View3d => {
                    if let State::View3d {
                        yaw,
                        spin: true,
                        spin_ms,
                        ..
                    } = &mut self.state[i]
                    {
                        let last = *spin_ms.get_or_insert(now_ms);
                        let steps = now_ms.wrapping_sub(last) / VIEW3D_SPIN_MS_PER_DEG;
                        if steps > 0 {
                            *spin_ms = Some(last.wrapping_add(steps * VIEW3D_SPIN_MS_PER_DEG));
                            *yaw = (*yaw + i32::try_from(steps % 360).unwrap_or(0)).rem_euclid(360);
                            self.dirty[i] = true;
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Feed one input; returns the actions it triggered, in order.
    pub fn feed(&mut self, input: Input) -> Vec<Action> {
        let mut out = Vec::new();
        for i in 0..self.canvas_pending.len() {
            if self.canvas_pending[i] {
                self.canvas_pending[i] = false;
                if let Some(a @ Action::Python { .. }) = self.fire(i, "draw") {
                    out.push(a);
                }
            }
        }
        out.extend(match input {
            Input::Key { code, ch } => self.on_key(code, ch),
            Input::Press { x, y } => self.on_press(x, y),
            Input::Drag { x, y } => {
                self.on_drag(x, y);
                Vec::new()
            }
            Input::Release => {
                self.grab = None;
                Vec::new()
            }
            Input::Tick { now_ms } => self.on_tick(now_ms),
        });
        out
    }

    /// Display text for node `idx` (what a renderer draws as its value).
    pub fn value_at(&self, idx: usize) -> String {
        let Some(state) = self.state.get(idx) else {
            return String::new();
        };
        match state {
            State::Text(t) => t.clone(),
            State::On(on) => String::from(if *on { "on" } else { "off" }),
            State::Choice(c) => {
                String::from(options(&self.doc, idx).get(*c).copied().unwrap_or(""))
            }
            State::Num(n) => alloc::format!("{n}"),
            State::Rows(rows) => rows.join("\n"),
            State::Timer {
                left_ms, up: true, ..
            } => {
                let s = *left_ms / 1000;
                alloc::format!("{}:{:02}.{}", s / 60, s % 60, (*left_ms % 1000) / 100)
            }
            State::Timer { left_ms, .. } => {
                let s = ceil_secs(*left_ms);
                alloc::format!("{}:{:02}", s / 60, s % 60)
            }
            // `yaw,pitch,zoom`: what a script reads back to save a view.
            State::View3d {
                yaw, pitch, zoom, ..
            } => alloc::format!("{yaw},{pitch},{zoom}"),
            State::None if self.doc.nodes[idx].kind == Kind::Clock => {
                let s = self.now_ms / 1000;
                alloc::format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
            }
            State::None => String::new(),
        }
    }

    /// What a renderer may show for node `idx`: `value_at`, with a
    /// `kind=password` input masked so the secret never crosses to a
    /// renderer (the Python renderer showed PINs in clear text, phase-2
    /// review 2026-11-03).  `get` still returns the real value.
    pub fn display_value(&self, idx: usize) -> String {
        let masked = self
            .doc
            .nodes
            .get(idx)
            .is_some_and(|n| n.kind == Kind::Input && n.attr("kind") == Some("password"));
        let value = self.value_at(idx);
        if masked {
            "*".repeat(value.chars().count())
        } else {
            value
        }
    }

    /// Rows of a `list`/`table` (empty for other kinds).
    pub fn rows_at(&self, idx: usize) -> &[String] {
        match self.state.get(idx) {
            Some(State::Rows(r)) => r,
            _ => &[],
        }
    }

    /// Toggle/check state.
    pub fn is_on(&self, idx: usize) -> bool {
        matches!(self.state.get(idx), Some(State::On(true)))
    }

    /// Current value of widget `id`, as Python sees it.
    pub fn get(&self, id: &str) -> Option<String> {
        let idx = self.doc.find(id)?;
        Some(match &self.state[idx] {
            State::Timer {
                up: false, left_ms, ..
            } => {
                alloc::format!("{}", ceil_secs(*left_ms))
            }
            _ => self.value_at(idx),
        })
    }

    /// Move keyboard focus to widget `id` from Python (2026-11-28: a form
    /// that clears its fields after Save puts the caret back in the first
    /// one).  Only a widget Tab can reach takes it; `read-only` otherwise.
    pub fn focus_id(&mut self, id: &str) -> Result<(), &'static str> {
        let idx = self.doc.find(id).ok_or("no-such-id")?;
        if !self.focusables.contains(&idx) {
            return Err("read-only");
        }
        self.set_focus(Some(idx));
        Ok(())
    }

    /// Set widget `id` from Python.  Same value domains as the markup.
    pub fn set(&mut self, id: &str, value: &str) -> Result<(), &'static str> {
        let idx = self.doc.find(id).ok_or("no-such-id")?;
        let kind = self.doc.nodes[idx].kind;
        let bad = Err("bad-value");
        // A stopwatch (`timer mode=up`) is driven by name: start, stop, reset.
        if kind == Kind::Timer && self.doc.nodes[idx].attr("mode") == Some("up") {
            let now = self.now_ms;
            if let State::Timer {
                left_ms,
                running,
                last_ms,
                ..
            } = &mut self.state[idx]
            {
                match value {
                    "start" => {
                        *running = true;
                        *last_ms = now;
                    }
                    "stop" => *running = false,
                    "reset" => {
                        *left_ms = 0;
                        *last_ms = now;
                    }
                    _ => return bad,
                }
            }
            self.mark(idx);
            return Ok(());
        }
        if kind == Kind::View3d {
            return self.view3d_command(idx, value);
        }
        if kind == Kind::Camera {
            // `overlay:<shapes>` (2026-12-18, `app.overlay` in `ui.py`):
            // replace the drawing over the picture; nothing after the colon
            // removes it.  A description the parser refuses changes nothing.
            if let Some(src) = value.strip_prefix("overlay:") {
                let Ok(ov) = ui_overlay::parse(src) else {
                    return bad;
                };
                self.overlays[idx] = (!ov.shapes.is_empty()).then_some(ov);
                self.mark(idx);
                return Ok(());
            }
            // The only other word: drop the picture.  Pixels arrive via
            // `set_frame` (or by themselves with `src=`).
            if value != "clear" {
                return bad;
            }
            self.frames[idx] = None;
            self.mark(idx);
            return Ok(());
        }
        let new = match kind {
            Kind::Label | Kind::Heading | Kind::Button => {
                if value.len() > MAX_TEXT_BYTES || !no_control(value) {
                    return bad;
                }
                State::Text(String::from(value))
            }
            Kind::Input | Kind::Textarea => {
                let default_max = if kind == Kind::Input { 64 } else { 512 };
                let max =
                    usize::try_from(int_attr(&self.doc, idx, "max", default_max)).unwrap_or(64);
                let ok_chars = value
                    .chars()
                    .all(|c| !c.is_control() || (c == '\n' && kind == Kind::Textarea));
                if value.len() > max || !ok_chars {
                    return bad;
                }
                State::Text(String::from(value))
            }
            Kind::Toggle | Kind::Check => match value {
                "on" => State::On(true),
                "off" => State::On(false),
                _ => return bad,
            },
            Kind::Select => match options(&self.doc, idx).iter().position(|o| *o == value) {
                Some(c) => State::Choice(c),
                None => return bad,
            },
            Kind::Progress | Kind::Gauge | Kind::Metric => {
                let (lo, hi) = if kind == Kind::Progress {
                    (0, 100)
                } else {
                    (-99_999, 99_999)
                };
                match value.parse::<i32>() {
                    Ok(n) if (lo..=hi).contains(&n) => State::Num(n),
                    _ => return bad,
                }
            }
            Kind::List | Kind::Table => {
                let rows: Vec<String> = if value.is_empty() {
                    Vec::new()
                } else {
                    value.split('\n').map(String::from).collect()
                };
                if rows.len() > MAX_ROWS
                    || rows
                        .iter()
                        .any(|r| r.len() > MAX_TEXT_BYTES || !no_control(r))
                {
                    return bad;
                }
                State::Rows(rows)
            }
            Kind::Canvas => {
                self.canvas_pending[idx] = true;
                return Ok(());
            }
            Kind::Barcode => {
                if value.len() > super::ui_markup::MAX_BARCODE_BYTES || !no_control(value) {
                    return bad;
                }
                State::Text(String::from(value))
            }
            _ => return Err("read-only"),
        };
        self.state[idx] = new;
        self.mark(idx);
        Ok(())
    }

    /// Move a text field's value out, leaving it empty (2026-11-16, USB
    /// sign-in window): the engine takes the password and code this way, so
    /// the field is cleared before the action returns and the caller holds
    /// the only copy (it zeroizes it).  `None` unless `id` is an input or
    /// textarea.
    pub fn take_text(&mut self, id: &str) -> Option<String> {
        let idx = self.doc.find(id)?;
        if !matches!(self.doc.nodes[idx].kind, Kind::Input | Kind::Textarea) {
            return None;
        }
        let State::Text(t) = &mut self.state[idx] else {
            return None;
        };
        let out = core::mem::take(t);
        self.mark(idx);
        Some(out)
    }

    /// Set a label's text from the kernel (2026-11-16): up to
    /// `MAX_NATIVE_TEXT_BYTES`, for the USB passphrase line (66 bytes) that
    /// `set`'s 64-byte cap - the Python path - refuses.  Drawing clips to the
    /// rect as for any label.
    pub fn set_text_native(&mut self, id: &str, value: &str) -> Result<(), &'static str> {
        let idx = self.doc.find(id).ok_or("no-such-id")?;
        if self.doc.nodes[idx].kind != Kind::Label {
            return Err("read-only");
        }
        if value.len() > MAX_NATIVE_TEXT_BYTES || !no_control(value) {
            return Err("bad-value");
        }
        self.state[idx] = State::Text(String::from(value));
        self.mark(idx);
        Ok(())
    }

    /// The form record the `save:`/`append:` builtins write: one JSON object
    /// of id → string for the value-bearing widgets, in document order.
    pub fn record_json(&self) -> String {
        let mut out = String::from("{");
        let mut first = true;
        for (i, node) in self.doc.nodes.iter().enumerate() {
            let holds_value = matches!(
                node.kind,
                Kind::Input | Kind::Textarea | Kind::Toggle | Kind::Check | Kind::Select
            );
            if !holds_value || node.id.is_empty() {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            json_escape(&mut out, &node.id);
            out.push_str("\":\"");
            json_escape(&mut out, &self.value_at(i));
            out.push('"');
        }
        out.push('}');
        out
    }
}

/// First row index of the tail of `total` rows that fits in `height` px at
/// `line` px per row.  A log-style list shows its newest rows; rows past the
/// rect are not drawn (phase-2 review 2026-11-03: unclipped rows painted
/// over the widgets below and left stale pixels).
pub fn tail_start(total: usize, height: i32, line: i32) -> usize {
    if line <= 0 || height <= 0 {
        return total;
    }
    let fit = usize::try_from(height / line).unwrap_or(0);
    total.saturating_sub(fit)
}

/// Longest prefix of `s` (on a char boundary) whose rendered width, as
/// measured by `width_of`, fits in `max_px`.  The font has no clip
/// rectangle, so text is cut before drawing.
pub fn fit_text(s: &str, max_px: i32, width_of: impl Fn(&str) -> i32) -> &str {
    if max_px <= 0 {
        return "";
    }
    if width_of(s) <= max_px {
        return s;
    }
    let mut end = 0;
    for (i, c) in s.char_indices() {
        let next = i + c.len_utf8();
        if width_of(&s[..next]) > max_px {
            break;
        }
        end = next;
    }
    &s[..end]
}

/// How long the engine may doze after a poll (phase-2 review 2026-11-03:
/// `run()` polled in a tight loop at 100% of a core).  Zero when this step
/// had input; otherwise one frame (16 ms), never past the next second edge
/// so clocks and timers stay on time.
pub fn idle_budget_ms(had_input: bool, now_ms: u32) -> u32 {
    if had_input {
        return 0;
    }
    16.min(1000 - now_ms % 1000)
}

/// [`idle_budget_ms`] while a demo video stream runs (2026-11-21): the doze
/// also ends at the stream's next frame deadline.  Without this a 60 fps
/// stream would be paced by the 16 ms idle plus the draw time, not by its
/// own 16.67 ms period.  `stream_wait_ms` is `None` when no stream runs.
pub fn idle_budget_stream_ms(had_input: bool, now_ms: u32, stream_wait_ms: Option<u32>) -> u32 {
    let base = idle_budget_ms(had_input, now_ms);
    stream_wait_ms.map_or(base, |w| base.min(w))
}

/// Fixed-size handle table for running apps: 4 slots, generation-tagged so
/// a stale handle never reaches a reused slot, and the oldest entry evicted
/// when full (a script that crashed before `close()` must not hold a slot
/// forever).  Handle = `slot | generation << 8`.
pub struct Slots<T> {
    slots: Vec<(u32, Option<(u64, T)>)>,
    seq: u64,
}

const SLOT_COUNT: usize = 4;

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Slots<T> {
    pub fn new() -> Slots<T> {
        Slots {
            slots: (0..SLOT_COUNT).map(|_| (0, None)).collect(),
            seq: 0,
        }
    }

    /// True when no slot holds an app.
    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(|(_, v)| v.is_none())
    }

    pub fn insert(&mut self, value: T) -> u32 {
        let slot = self
            .slots
            .iter()
            .position(|(_, v)| v.is_none())
            .unwrap_or_else(|| {
                (0..self.slots.len())
                    .min_by_key(|&i| self.slots[i].1.as_ref().map_or(0, |(s, _)| *s))
                    .unwrap_or(0)
            });
        self.seq += 1;
        let entry = &mut self.slots[slot];
        entry.0 = (entry.0 + 1) & 0x00FF_FFFF;
        entry.1 = Some((self.seq, value));
        u32::try_from(slot).unwrap_or(0) | (entry.0 << 8)
    }

    /// The handles in use, to close them all (interpreter reset, 2026-12-24).
    pub fn handles(&self) -> Vec<u32> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, (_, v))| v.is_some())
            .map(|(i, (generation, _))| u32::try_from(i).unwrap_or(0) | (generation << 8))
            .collect()
    }

    fn index(&self, h: u32) -> Option<usize> {
        let slot = usize::try_from(h & 0xFF).ok()?;
        let (generation, value) = self.slots.get(slot)?;
        (value.is_some() && *generation == h >> 8).then_some(slot)
    }

    pub fn get_mut(&mut self, h: u32) -> Option<&mut T> {
        let slot = self.index(h)?;
        self.slots[slot].1.as_mut().map(|(_, v)| v)
    }

    pub fn remove(&mut self, h: u32) -> Option<T> {
        let slot = self.index(h)?;
        self.slots[slot].1.take().map(|(_, v)| v)
    }
}
