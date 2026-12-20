//! NXUI layout engine (2026-11-03): a validated `ui_markup::Doc` plus a
//! screen size and glyph metrics in, one rectangle per node out.
//!
//! Deterministic integer arithmetic only, so both renderers (the native Rust
//! runtime and the `ui.py` reference renderer, spec §4) place every widget on
//! the same pixel, and host tests can pin exact rectangles.  The glyph cell
//! is a parameter, not a constant: the runtime passes the real font metrics
//! of the active display profile.
//!
//! Model: the window's children stack top-down as a column inside a 16 px
//! margin under an optional title bar; `row` splits its width equally (the
//! last child takes the integer remainder so the row is exactly as wide as
//! its parent); `grid` does the same per column and wraps row-major; `panel`
//! adds a caption header and 8 px of inner padding; `scroll` is a viewport
//! whose children keep content coordinates (the runtime applies the offset).
//! Children are top-aligned at their own preferred heights.
//!
//! Pure alloc-only leaf like `ui_markup`; never panics (depth is bounded by
//! `ui_markup::MAX_DEPTH`, and every width/height is clamped at 0, so a 0×0
//! or negative screen lays out without arithmetic surprises).
//! Spec: docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md §4.

#![allow(dead_code)]

use alloc::vec;
use alloc::vec::Vec;

use super::ui_markup::{list_items, Doc, Kind, Node};

/// Outer margin inside the window, and around a scroll viewport's bottom.
pub const PAD: i32 = 16;
/// Default spacing between siblings when a container has no `gap=`.
pub const DEFAULT_GAP: i32 = 8;
/// Inner padding of a `panel`.
pub const PANEL_PAD: i32 = 8;
/// Widest content column of an ordinary (non-monitoring) window (design
/// review 2026-11-27).  Rows split their width equally, so on a 1080p or 4K
/// panel a two-button row used to give ~940 px buttons and a form's inputs
/// ran edge to edge.  1248 = the column of the 1280-wide reference screen
/// (78 default-scale glyphs), so every layout pinned at 1280 is unchanged
/// and the 64-byte text cap and the 66-character USB passphrase line still
/// fit on one line.  A monitoring window, and a window that asks with
/// `size=l`, keep the whole screen.
pub const MAX_CONTENT_W: i32 = 1248;

/// Left edge and width of the content column of `doc` on a `screen_w` wide
/// screen: `PAD` in from both edges, capped at `MAX_CONTENT_W` and centred
/// for an ordinary window.  The engine draws the window title at the same
/// left edge.
pub fn content_span(doc: &Doc, screen_w: i32) -> (i32, i32) {
    let sw = screen_w.max(0);
    let full = (sw - 2 * PAD).max(0);
    let wide = has_monitoring(doc)
        || doc
            .nodes
            .first()
            .is_some_and(|root| root.attr("size") == Some("l"));
    if wide || full <= MAX_CONTENT_W {
        (PAD, full)
    } else {
        ((sw - MAX_CONTENT_W) / 2, MAX_CONTENT_W)
    }
}
/// The camera that takes the whole screen (`camera full=on`, 2026-12-18):
/// the first such node, and only in a window that is NOT a monitoring
/// screen - a monitoring window keeps its alarm bar and its footer, so
/// `full=` is ignored there.  With one, `layout` gives that node the whole
/// screen and every other node an empty box (not drawn, not clickable);
/// ESC still closes the window.
pub fn full_camera(doc: &Doc) -> Option<usize> {
    if has_monitoring(doc) {
        return None;
    }
    doc.nodes
        .iter()
        .position(|n| n.kind == Kind::Camera && n.attr("full") == Some("on"))
}
/// Height of the fixed monitoring footer band (`NOT FOR PRIMARY MONITORING ·
/// SECONDARY DISPLAY`, 2026-11-04 medical GUI Ruling 1).  Reserved here, in
/// the pure layout, so no document can place a widget over it and the host
/// tests see the same reservation the engine draws into.
pub const FOOTER_H: i32 = 28;
/// The footer's fixed text, and the tags a demonstration / simulation adds
/// (moved here from `ui_engine` 2026-11-27 so the chrome placement and its
/// host tests measure the very strings the engine draws).
pub const FOOTER_TEXT: &str = "NOT FOR PRIMARY MONITORING \u{b7} SECONDARY DISPLAY";
/// Demo mode (Task 10): sits between the fixed text and `SIMULATED`, so a
/// demonstration can never be mistaken for a live patient.
pub const FOOTER_DEMO: &str = " \u{b7} DEMO";
pub const FOOTER_SIM: &str = " \u{b7} SIMULATED";
/// An operator-connected sensor feeds a shown bed (2026-11-30): its readings
/// are display only and nobody verified the source.
pub const FOOTER_UNVERIFIED: &str = " \u{b7} UNVERIFIED SOURCE";

/// True when the document binds any medical widget: such a window is a
/// monitoring screen and always gets the footer (spec §4 widget rules).
pub fn has_monitoring(doc: &Doc) -> bool {
    doc.nodes.iter().any(|n| {
        matches!(
            n.kind,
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
                // Phase 3 (2026-11-05): every new monitoring widget forces the
                // footer, same rule as the phase-1/2a kinds.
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
                // Phase 4 (2026-11-05): imaging/video widgets.
                | Kind::ImageW
                | Kind::Cine
                | Kind::MMode
                | Kind::Caliper
                | Kind::Annotate
                | Kind::Thumbs
                | Kind::VideoW
                | Kind::MarGrid
        )
    })
}

/// The footer band of a `screen_w` x `screen_h` monitoring window.
pub fn footer_rect(screen_w: i32, screen_h: i32) -> Rect {
    let (w, h) = (screen_w.max(0), screen_h.max(0));
    Rect {
        x: 0,
        y: (h - FOOTER_H).max(0),
        w,
        h: FOOTER_H.min(h),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Glyph cell at text scale 1.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub char_w: i32,
    pub char_h: i32,
}

/// `rects[i]` belongs to `doc.nodes[i]`.  `overflow` is true when anything
/// outside a scroll viewport extends past the bottom of the screen — the
/// linter and the synthesis repair loop report it, the runtime clips.
#[derive(Clone, Debug)]
pub struct Layout {
    pub rects: Vec<Rect>,
    pub overflow: bool,
}

/// Text scale for a node: `size=s|m|l` → 1|2|3, default 2.
fn scale(node: &Node) -> i32 {
    match node.attr("size") {
        Some("s") => 1,
        Some("l") => 3,
        _ => 2,
    }
}

/// Integer attribute (validated by `parse`), else `default`.
fn int_attr(node: &Node, key: &str, default: i32) -> i32 {
    node.attr(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Ctx<'a> {
    doc: &'a Doc,
    m: Metrics,
    screen_h: i32,
    rects: Vec<Rect>,
    overflow: bool,
}

impl Ctx<'_> {
    /// Line height at scale `s`.
    fn line(&self, s: i32) -> i32 {
        self.m.char_h * s + 8
    }

    /// Preferred height of a leaf.
    fn leaf_height(&self, node: &Node) -> i32 {
        let s = scale(node);
        let l = self.line(s);
        let cap = if node.text.is_empty() { 0 } else { l };
        let big = self.m.char_h * (s + 1) + 8;
        match node.kind {
            Kind::Heading => big,
            Kind::Input | Kind::Select => cap + l + 8,
            Kind::Textarea => cap + int_attr(node, "rows", 4) * l + 8,
            Kind::Button => l + 16,
            Kind::Toggle | Kind::Check => l + 8,
            Kind::Progress => cap + 20,
            Kind::Gauge | Kind::Metric => cap + big,
            Kind::List => int_attr(node, "rows", 6) * l,
            Kind::Table => (int_attr(node, "rows", 6) + 1) * l,
            // Scale 3 unless the document sets `size=` (2026-11-27: the
            // alert countdown must not be larger than the alert's message).
            Kind::Clock | Kind::Timer => {
                let cs = if node.attr("size").is_some() { s } else { 3 };
                self.m.char_h * cs + 16
            }
            Kind::Spacer => match node.attr("size") {
                Some("s") => 8,
                Some("l") => 32,
                _ => 16,
            },
            Kind::Canvas => int_attr(node, "h", 16),
            Kind::Barcode => cap + int_attr(node, "h", 160),
            Kind::View3d | Kind::Camera => cap + int_attr(node, "h", 240),
            // Medical widgets (2026-11-04): fixed heights so a monitoring
            // screen's rows do not shift when a value changes digits.  The
            // wave's own `h` is the whole box; its `label` is drawn inside.
            Kind::Wave => int_attr(node, "h", 96),
            Kind::Vital => {
                if node.attr("size") == Some("l") {
                    180
                } else {
                    120
                }
            }
            Kind::VitalGroup => 120,
            Kind::AlarmBar => 40,
            // Phase 2a (2026-11-04): fixed heights, same reason as above.
            Kind::Trend => int_attr(node, "h", 120),
            Kind::TrendTable => 40 * (int_attr(node, "rows", 8) + 1),
            Kind::Events => 56,
            Kind::CaseTimer | Kind::NibpCycle => 80,
            Kind::Infusion => 56,
            Kind::FluidBalance => 120,
            Kind::BedGrid => {
                let beds = int_attr(node, "beds", 1).max(1);
                let cols = int_attr(node, "cols", 4).max(1);
                140 * ((beds + cols - 1) / cols)
            }
            // Phase 3 (2026-11-05): fixed heights, same no-shift rule.  The
            // multi-trace kinds default taller; the scalar/chip kinds shorter.
            Kind::WaveStack => int_attr(
                node,
                "h",
                48 * {
                    // channels: `src` list length, at least 1
                    node.attr("src")
                        .map_or(2, |s| s.split(',').count().max(1) as i32)
                },
            ),
            Kind::TwelveLead => int_attr(node, "h", 260),
            Kind::Strip => int_attr(node, "h", 96),
            Kind::Spectrogram => int_attr(node, "h", 160),
            Kind::LoopXY => int_attr(node, "h", 200),
            Kind::Scatter => int_attr(node, "h", 160),
            Kind::Histogram => int_attr(node, "h", 120),
            Kind::BarRange => 56,
            Kind::Delta => 64,
            Kind::StateChip => 48,
            Kind::Results => (int_attr(node, "rows", 8) + 1) * 20,
            Kind::StateTimeline => int_attr(node, "h", 64),
            Kind::Timeline => int_attr(node, "h", 64),
            Kind::EventCounter => 48,
            // Phase 4: frames default to a 4:3-ish box.
            Kind::ImageW | Kind::Cine | Kind::VideoW | Kind::Caliper => int_attr(node, "h", 240),
            Kind::MMode => int_attr(node, "h", 160),
            Kind::Thumbs => int_attr(node, "h", 180),
            Kind::Annotate => 0,
            // Phase 5: rows = drugs, so the grid scales with the MAR.
            Kind::MarGrid => {
                40 + 28
                    * node
                        .attr("options")
                        .and_then(|v| list_items(v))
                        .map_or(3, |o| o.len() as i32)
            }
            // Label, and containers (never asked: they are placed by `place`).
            _ => l,
        }
    }

    fn set(&mut self, idx: usize, rect: Rect, in_scroll: bool) {
        let r = Rect {
            w: rect.w.max(0),
            h: rect.h.max(0),
            ..rect
        };
        if !in_scroll && r.y + r.h > self.screen_h {
            self.overflow = true;
        }
        if let Some(slot) = self.rects.get_mut(idx) {
            *slot = r;
        }
    }

    /// Lay out node `idx` with its top-left at (x, y) and width `w`;
    /// returns its height.
    fn place(&mut self, idx: usize, x: i32, y: i32, w: i32, in_scroll: bool) -> i32 {
        let doc = self.doc;
        let node = &doc.nodes[idx];
        let gap = int_attr(node, "gap", DEFAULT_GAP);
        let kids = node.children.as_slice();
        let h = match node.kind {
            Kind::Col | Kind::Window => self.stack(kids, x, y, w, gap, in_scroll),
            Kind::Row => self.columns(kids, x, y, w, gap, kids.len().max(1), in_scroll),
            Kind::Grid => {
                let cols = usize::try_from(int_attr(node, "cols", 1))
                    .unwrap_or(1)
                    .max(1);
                self.columns(kids, x, y, w, gap, cols, in_scroll)
            }
            Kind::Panel => {
                let header = if node.text.is_empty() {
                    0
                } else {
                    self.line(scale(node))
                };
                let inner = self.stack(
                    kids,
                    x + PANEL_PAD,
                    y + header + PANEL_PAD,
                    w - 2 * PANEL_PAD,
                    gap,
                    in_scroll,
                );
                header + PANEL_PAD + inner + PANEL_PAD
            }
            Kind::Scroll => {
                let content = self.stack(kids, x, y, w, gap, true);
                let room = self.screen_h - PAD - y;
                content.min(room).max(self.line(scale(node)))
            }
            // A label is as tall as its wrapped text (one line when it fits,
            // which is every label that fitted before 2026-11-27).
            Kind::Label if !node.text.is_empty() && w >= self.m.char_w * scale(node) => {
                let s = scale(node);
                let lines = i32::try_from(wrap_text(&node.text, w, s, self.m).len())
                    .unwrap_or(1)
                    .max(1);
                self.m.char_h * s * lines + 8
            }
            _ => self.leaf_height(node),
        };
        self.set(idx, Rect { x, y, w, h }, in_scroll);
        h
    }

    /// Children top-down, full width, `gap` apart; returns the total height.
    fn stack(&mut self, kids: &[usize], x: i32, y: i32, w: i32, gap: i32, in_scroll: bool) -> i32 {
        let mut cy = y;
        for (i, &kid) in kids.iter().enumerate() {
            if i > 0 {
                cy += gap;
            }
            cy += self.place(kid, x, cy, w, in_scroll);
        }
        cy - y
    }

    /// Children in `cols` equal columns, wrapping row-major; the last column
    /// takes the integer remainder.  A `row` is the one-line case
    /// (`cols` = child count).  Returns the total height.
    #[allow(clippy::too_many_arguments)]
    fn columns(
        &mut self,
        kids: &[usize],
        x: i32,
        y: i32,
        w: i32,
        gap: i32,
        cols: usize,
        in_scroll: bool,
    ) -> i32 {
        let ncols = i32::try_from(cols).unwrap_or(1);
        let cw = (w - gap * (ncols - 1)) / ncols;
        let mut cy = y;
        for (r, chunk) in kids.chunks(cols).enumerate() {
            if r > 0 {
                cy += gap;
            }
            let mut row_h = 0;
            for (col, &kid) in chunk.iter().enumerate() {
                let col = i32::try_from(col).unwrap_or(0);
                let cx = x + col * (cw + gap);
                let width = if col == ncols - 1 {
                    w - (ncols - 1) * (cw + gap)
                } else {
                    cw
                };
                row_h = row_h.max(self.place(kid, cx, cy, width, in_scroll));
            }
            cy += row_h;
        }
        cy - y
    }
}

/// Leaf kinds that may take spare screen height (2026-11-07): the data
/// widgets whose drawing scales with their box.  The alarm bar, labels,
/// buttons, spacers, timers and other one-line widgets keep their height.
fn is_flex_leaf(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Wave
            | Kind::Vital
            | Kind::VitalGroup
            | Kind::Trend
            | Kind::WaveStack
            | Kind::TwelveLead
            | Kind::Strip
            | Kind::Spectrogram
            | Kind::LoopXY
            | Kind::Scatter
            | Kind::Histogram
            | Kind::ImageW
            | Kind::Cine
            | Kind::MMode
            | Kind::VideoW
            | Kind::Thumbs
            | Kind::BedGrid
    )
}

/// Split `extra` px across `weights` in proportion; the last non-zero weight
/// takes the integer remainder so the shares always add up to `extra`.
fn distribute(extra: i32, weights: &[i32]) -> Vec<i32> {
    let total: i64 = weights.iter().map(|&w| i64::from(w.max(0))).sum();
    let mut out = vec![0; weights.len()];
    if total <= 0 || extra <= 0 {
        return out;
    }
    let mut given = 0;
    let last = weights.iter().rposition(|&w| w > 0).unwrap_or(0);
    for (i, &w) in weights.iter().enumerate() {
        if i == last {
            out[i] = extra - given;
        } else if w > 0 {
            out[i] = i32::try_from(i64::from(extra) * i64::from(w) / total).unwrap_or(0);
            given += out[i];
        }
    }
    out
}

impl Ctx<'_> {
    /// How much of node `idx`'s height may grow: the sum of its stretchable
    /// leaves (a row counts its tallest column, a grid its rows).
    fn flex_weight(&self, idx: usize) -> i32 {
        let node = &self.doc.nodes[idx];
        let kids = node.children.as_slice();
        match node.kind {
            Kind::Col | Kind::Window | Kind::Panel => {
                kids.iter().map(|&k| self.flex_weight(k)).sum()
            }
            Kind::Row => kids.iter().map(|&k| self.flex_weight(k)).max().unwrap_or(0),
            Kind::Grid => {
                let cols = self.grid_cols(node);
                kids.chunks(cols)
                    .map(|c| c.iter().map(|&k| self.flex_weight(k)).max().unwrap_or(0))
                    .sum()
            }
            k if is_flex_leaf(k) => self.rects[idx].h,
            _ => 0,
        }
    }

    fn grid_cols(&self, node: &Node) -> usize {
        match node.kind {
            Kind::Row => node.children.len().max(1),
            _ => usize::try_from(int_attr(node, "cols", 1))
                .unwrap_or(1)
                .max(1),
        }
    }

    /// Move node `idx` to `y` and make it `extra` px taller, handing the
    /// extra to its stretchable children; everything below shifts.
    fn grow(&mut self, idx: usize, y: i32, extra: i32) {
        let doc = self.doc;
        let node = &doc.nodes[idx];
        let kids = node.children.as_slice();
        let gap = int_attr(node, "gap", DEFAULT_GAP);
        let r = self.rects[idx];
        let extra = if self.flex_weight(idx) > 0 { extra } else { 0 };
        self.rects[idx] = Rect {
            y,
            h: r.h + extra,
            ..r
        };
        match node.kind {
            Kind::Col | Kind::Window | Kind::Panel => {
                let header = if node.kind == Kind::Panel {
                    let h = if node.text.is_empty() {
                        0
                    } else {
                        self.line(scale(node))
                    };
                    h + PANEL_PAD
                } else {
                    0
                };
                self.grow_stack(kids, y + header, gap, extra);
            }
            Kind::Row | Kind::Grid => {
                let cols = self.grid_cols(node);
                let rows: Vec<&[usize]> = kids.chunks(cols).collect();
                let weights: Vec<i32> = rows
                    .iter()
                    .map(|c| c.iter().map(|&k| self.flex_weight(k)).max().unwrap_or(0))
                    .collect();
                let shares = distribute(extra, &weights);
                let mut cy = y;
                for (row, share) in rows.iter().zip(shares) {
                    let row_h = row.iter().map(|&k| self.rects[k].h).max().unwrap_or(0);
                    for &k in *row {
                        let own = self.rects[k].h;
                        let e = if self.flex_weight(k) > 0 {
                            row_h + share - own
                        } else {
                            0
                        };
                        self.grow(k, cy, e);
                    }
                    cy += row_h + share + gap;
                }
            }
            _ => {}
        }
    }

    /// Children top-down from `y`, `gap` apart, sharing `extra` px.
    fn grow_stack(&mut self, kids: &[usize], y: i32, gap: i32, extra: i32) {
        let weights: Vec<i32> = kids.iter().map(|&k| self.flex_weight(k)).collect();
        let shares = distribute(extra, &weights);
        let mut cy = y;
        for (&k, share) in kids.iter().zip(shares) {
            let h = self.rects[k].h;
            self.grow(k, cy, share);
            cy += h + share + gap;
        }
    }
}

// ── Persistence status chrome (degraded final review I-1, 2026-11-27) ─────
//
// While storage is OFF every NXUI window shows the persistence indicator, and
// a monitoring window also its alarm-limit label (I-4).  The first cut drew
// the indicator at a fixed spot: on a 640 px monitor it pushed the footer's
// `DEMO · SIMULATED` tag off the screen (a simulated monitor could then pass
// for a live patient), it ran over titles longer than ~17 characters, and on
// an untitled document it sat in the content band where widgets painted over
// it.  The rules, decided here so host tests can check every tier:
//
// - the monitoring footer text is placed at its WORST-case width (with DEMO
//   and SIMULATED, so a later flip never changes the layout) and is never cut
//   or covered: the labels share its row only when they fit beside it, the
//   indicator shortened first (`NOT SAVED`); else right of the monitor's
//   title when they fit there (the content keeps its height); else they move
//   to a second footer row (a third when even that row cannot take both);
// - any other document: in the title row right of the title when both fit,
//   else in a status band reserved under the title (or at the top of an
//   untitled document) — the content moves down by the band, nothing draws
//   into it;
// - widths are display widths (`unicode_width`: a CJK title cell is two);
// - no status (a healthy device): nothing changes — same rectangles as
//   `layout`, zero extra work.

/// What the chrome must show while storage is OFF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// The indicator (`STORAGE OFF - NOT SAVED`).
    pub full: &'static str,
    /// Its short form (`NOT SAVED`).
    pub short: &'static str,
    /// Monitoring windows: the alarm-limit label (`ALARM LIMITS: DEFAULTS`).
    pub alarm: Option<&'static str>,
}

/// Where the engine draws the chrome (scale-1 text; each rect is exactly the
/// text's display width by one glyph row).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chrome {
    /// Monitoring footer band (one or more `FOOTER_H` rows).
    pub footer: Option<Rect>,
    /// The footer's fixed text, at its worst-case width.
    pub footer_text: Option<Rect>,
    /// Status labels: the indicator, then the alarm-limit label.
    pub labels: Vec<(&'static str, Rect)>,
    /// Height of the status band above the content (0 without one).
    pub band_h: i32,
}

/// Indices a Python renderer must repaint when the monitoring footer is dirty
/// (review N-1, 2026-11-27): the footer node (`node_count`, one past the last
/// document node) first - `ui.py` fills the whole footer band with it - then,
/// after it so they paint on top, the synthetic status nodes (`node_count + 1
/// + k`) whose rect lies in that band.  Without them a SIMULATED flip on a
/// degraded device erased `NOT SAVED` / `ALARM LIMITS: DEFAULTS` until the
/// next full frame.
pub fn footer_dirty_nodes(node_count: usize, chrome: &Chrome) -> Vec<usize> {
    let mut out = vec![node_count];
    if let Some(f) = chrome.footer {
        for (k, (_, r)) in chrome.labels.iter().enumerate() {
            if r.x < f.x + f.w && f.x < r.x + r.w && r.y < f.y + f.h && f.y < r.y + r.h {
                out.push(node_count + 1 + k);
            }
        }
    }
    out
}

/// Display width in pixels of `s` at text scale `scale`.
pub fn text_px(s: &str, scale: i32, m: Metrics) -> i32 {
    i32::try_from(super::unicode_width::str_width(s))
        .unwrap_or(i32::MAX / 4)
        .saturating_mul(m.char_w)
        .saturating_mul(scale.max(1))
}

/// Height of the title row (0 for an untitled document).
fn title_height(doc: &Doc, m: Metrics) -> i32 {
    match doc.nodes.first() {
        Some(root) if !root.text.is_empty() => m.char_h * 3 + 16,
        _ => 0,
    }
}

/// Lay `texts` out left to right, `PAD` apart, from `x` on glyph row `y`.
fn place_row(texts: &[&'static str], x: i32, y: i32, m: Metrics) -> Vec<(&'static str, Rect)> {
    let mut out = Vec::new();
    let mut cx = x;
    for &t in texts {
        let w = text_px(t, 1, m);
        out.push((
            t,
            Rect {
                x: cx,
                y,
                w,
                h: m.char_h,
            },
        ));
        cx += w + PAD;
    }
    out
}

/// `s` broken into lines no wider than `max_w` px at `scale` (2026-11-27:
/// a label used to be one clipped line, so a confirm or alert message longer
/// than the window lost its end).  Breaks at spaces; a word wider than the
/// line is cut at a character boundary.  Always at least one line.  Pure and
/// shared: the layout sizes a label with it and the engine draws with it.
pub fn wrap_text(s: &str, max_w: i32, scale: i32, m: Metrics) -> Vec<&str> {
    wrap_text_by(s, max_w, |t| text_px(t, scale, m))
}

/// `wrap_text` with the caller's width function (font library final review,
/// 2026-11-28).  The layout reserves a label's box in 8-px cells; when the
/// engine draws it in a font pack whose text is WIDER, breaking by cells and
/// then cutting each line to the box dropped words in the middle of the
/// paragraph.  The engine re-wraps with the widths it will actually draw.
pub fn wrap_text_by(s: &str, max_w: i32, width: impl Fn(&str) -> i32) -> Vec<&str> {
    let fits = |t: &str| width(t) <= max_w;
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        if fits(rest) {
            out.push(rest);
            break;
        }
        let mut cut = 0;
        for (i, c) in rest.char_indices() {
            let end = i + c.len_utf8();
            if !fits(&rest[..end]) {
                break;
            }
            cut = end;
        }
        if cut == 0 {
            // Not even one glyph fits: take one anyway, to make progress.
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let end = if rest[cut..].starts_with(' ') {
            cut
        } else {
            match rest[..cut].rfind(' ') {
                Some(sp) if sp > 0 => sp,
                _ => cut,
            }
        };
        out.push(&rest[..end]);
        rest = rest[end..].trim_start_matches(' ');
    }
    if out.is_empty() {
        out.push(s);
    }
    out
}

/// Width of `texts` laid out by `place_row`.
fn row_px(texts: &[&'static str], m: Metrics) -> i32 {
    let n = i32::try_from(texts.len()).unwrap_or(0);
    texts.iter().map(|t| text_px(t, 1, m)).sum::<i32>() + PAD * (n - 1).max(0)
}

/// The chrome of `doc` on a `screen_w` x `screen_h` screen; `footer_worst`
/// is the monitoring footer's longest text (ignored for other documents).
pub fn chrome(
    doc: &Doc,
    screen_w: i32,
    screen_h: i32,
    m: Metrics,
    footer_worst: &str,
    status: Option<Status>,
) -> Chrome {
    let (sw, sh) = (screen_w.max(0), screen_h.max(0));
    let mut out = Chrome::default();
    if has_monitoring(doc) {
        let text_w = text_px(footer_worst, 1, m);
        let mut rows: Vec<Vec<&'static str>> = Vec::new();
        if let Some(st) = status {
            let with = |ind: &'static str| -> Vec<&'static str> {
                let mut v = alloc::vec![ind];
                v.extend(st.alarm);
                v
            };
            let beside = |v: &[&'static str]| PAD + text_w + PAD + row_px(v, m) + PAD <= sw;
            let alone = |v: &[&'static str]| PAD + row_px(v, m) + PAD <= sw;
            // Right of a monitor's title when they fit there: the footer
            // stays one row, so the content keeps its height (at 640x480 two
            // shipped presets would overflow under a second footer row).
            let title_fit = |v: &[&'static str]| -> bool {
                doc.nodes.first().is_some_and(|root| {
                    !root.text.is_empty()
                        && PAD + text_px(&root.text, 3, m) + 2 * PAD + row_px(v, m) + PAD <= sw
                })
            };
            if beside(&with(st.full)) {
                rows.push(with(st.full));
            } else if beside(&with(st.short)) {
                rows.push(with(st.short));
            } else if let Some(v) = [with(st.full), with(st.short)]
                .into_iter()
                .find(|v| title_fit(v))
            {
                rows.push(Vec::new());
                out.labels = place_row(&v, sw - PAD - row_px(&v, m), 8 + m.char_h, m);
            } else {
                rows.push(Vec::new());
                let ind = if alone(&[st.full]) { st.full } else { st.short };
                if alone(&with(ind)) {
                    rows.push(with(ind));
                } else {
                    rows.push(alloc::vec![ind]);
                    rows.extend(st.alarm.map(|a| alloc::vec![a]));
                }
            }
        } else {
            rows.push(Vec::new());
        }
        let row_count = i32::try_from(rows.len()).unwrap_or(1);
        let band_h = (FOOTER_H * row_count).min(sh);
        // Rows count from the top of the (possibly taller) band.
        let top = (sh - band_h).max(0);
        let y_of = |row: i32| top + row * FOOTER_H + (FOOTER_H - m.char_h) / 2;
        out.footer = Some(Rect {
            x: 0,
            y: top,
            w: sw,
            h: band_h,
        });
        out.footer_text = Some(Rect {
            x: PAD,
            y: y_of(0),
            w: text_w,
            h: m.char_h,
        });
        for (row, texts) in rows.iter().enumerate() {
            let row = i32::try_from(row).unwrap_or(0);
            if texts.is_empty() {
                continue;
            }
            let x = if row == 0 {
                sw - PAD - row_px(texts, m)
            } else {
                PAD
            };
            out.labels.extend(place_row(texts, x, y_of(row), m));
        }
        return out;
    }
    let Some(st) = status else {
        return out;
    };
    let title_h = title_height(doc, m);
    let full_w = text_px(st.full, 1, m);
    if let Some(root) = doc.nodes.first().filter(|r| !r.text.is_empty()) {
        let title_w = text_px(&root.text, 3, m);
        if PAD + title_w + 2 * PAD + full_w + PAD <= sw {
            out.labels = place_row(&[st.full], sw - PAD - full_w, 8 + m.char_h, m);
            return out;
        }
    }
    let ind = if PAD + full_w + PAD <= sw {
        st.full
    } else {
        st.short
    };
    out.band_h = m.char_h + 8;
    out.labels = place_row(&[ind], sw - PAD - text_px(ind, 1, m), title_h + 4, m);
    out
}

/// Lay out a validated document on a `screen_w` × `screen_h` screen.
pub fn layout(doc: &Doc, screen_w: i32, screen_h: i32, m: Metrics) -> Layout {
    layout_impl(doc, screen_w, screen_h, m, false, &Chrome::default())
}

/// `layout`, then a monitoring window's spare height goes to its data widgets
/// (2026-11-07).  This is what gets drawn; the natural `layout` stays the
/// measure for fit checks and the per-widget default heights.
pub fn layout_filled(doc: &Doc, screen_w: i32, screen_h: i32, m: Metrics) -> Layout {
    layout_impl(doc, screen_w, screen_h, m, true, &Chrome::default())
}

/// `layout_filled` (or `layout` when `fill` is false) around the status
/// chrome: the content starts under the status band and a monitoring window
/// stops above its (possibly taller) footer.  `status = None` gives exactly
/// `layout_filled` / `layout` and an empty-label chrome.
pub fn layout_with_status(
    doc: &Doc,
    screen_w: i32,
    screen_h: i32,
    m: Metrics,
    fill: bool,
    footer_worst: &str,
    status: Option<Status>,
) -> (Layout, Chrome) {
    let c = chrome(doc, screen_w, screen_h, m, footer_worst, status);
    (layout_impl(doc, screen_w, screen_h, m, fill, &c), c)
}

fn layout_impl(
    doc: &Doc,
    screen_w: i32,
    screen_h: i32,
    m: Metrics,
    fill: bool,
    chrome: &Chrome,
) -> Layout {
    let (sw, sh) = (screen_w.max(0), screen_h.max(0));
    // A monitoring window lays out above its footer band: overflow and the
    // scroll viewport's room are measured against the shortened screen.
    let footer_h = chrome.footer.map_or(FOOTER_H, |f| f.h);
    let content_h = if has_monitoring(doc) {
        (sh - footer_h).max(0)
    } else {
        sh
    };
    let mut ctx = Ctx {
        doc,
        m,
        screen_h: content_h,
        rects: vec![Rect::default(); doc.nodes.len()],
        overflow: false,
    };
    let Some(root) = doc.nodes.first() else {
        return Layout {
            rects: ctx.rects,
            overflow: false,
        };
    };
    // The status band (I-1, 0 on a healthy device) sits under the title
    // row; the content starts below both.
    let title = if root.text.is_empty() {
        0
    } else {
        m.char_h * 3 + 16
    } + chrome.band_h;
    let gap = int_attr(root, "gap", DEFAULT_GAP);
    let (cx, cw) = content_span(doc, sw);
    let used = ctx.stack(&root.children, cx, title + PAD, cw, gap, false);
    // Fill the screen (2026-11-07): a monitoring window with spare height
    // hands it to its data widgets in proportion to their size, so the same
    // template fills a 1280x800 QEMU window and a 1080p panel.  The height
    // depends only on the screen, so rows still never shift when a value
    // changes.  A window with a scroll viewport already fills its room.
    let spare = content_h - PAD - (title + PAD + used);
    let has_scroll = doc.nodes.iter().any(|n| n.kind == Kind::Scroll);
    if fill && has_monitoring(doc) && !has_scroll && !ctx.overflow && spare > 0 {
        ctx.grow_stack(&root.children, title + PAD, gap, spare);
    }
    let screen = Rect {
        x: 0,
        y: 0,
        w: sw,
        h: sh,
    };
    // `camera full=on`: the picture is the screen; nothing else has a box.
    if let Some(cam) = full_camera(doc) {
        for r in &mut ctx.rects {
            *r = Rect::default();
        }
        ctx.rects[cam] = screen;
        ctx.overflow = false;
    }
    if let Some(r) = ctx.rects.first_mut() {
        *r = screen;
    }
    Layout {
        rects: ctx.rects,
        overflow: ctx.overflow,
    }
}
