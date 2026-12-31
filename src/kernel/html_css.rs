//! Stylesheets of an HTML page: child of `html_page.rs` (2026-12-29).
//!
//! Read: type, class, id and `*` selectors with descendant and child
//! combinators, `@media` for screens with widths, and the properties below.
//! A rule or value this file does not know is left out, as the standard asks,
//! and nothing here loads or runs anything.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use super::tree::{self, Body, Name, Tree};
use super::{attr, push, DocError, Work, MAX_RULES};

// ── Values ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
    Auto,
    Px(f32),
    /// Of the width of the block around it, or of the font size.
    Pct(f32),
    Em(f32),
    Rem(f32),
}

impl Len {
    /// In pixels; `None` = auto.
    pub fn px(self, whole: i32, font: i32) -> Option<i32> {
        let v = match self {
            Self::Auto => return None,
            Self::Px(v) => v,
            Self::Pct(v) => v * whole as f32 / 100.0,
            Self::Em(v) => v * font as f32,
            Self::Rem(v) => v * ROOT_FONT as f32,
        };
        Some(round(v.clamp(-LARGEST, LARGEST)))
    }
}

/// `rem` is always this: the size of `html` is not looked at for it.
pub const ROOT_FONT: i32 = 16;
/// No length of a page may be larger; keeps every sum inside `i32`.
const LARGEST: f32 = 100_000.0;
const LARGEST_FONT: i32 = 200;

fn round(v: f32) -> i32 {
    (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    None,
    Block,
    Inline,
    InlineBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Valign {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum White {
    Normal,
    NoWrap,
    /// `pre` and `pre-wrap`: long lines are wrapped, for a page that scrolls
    /// down only would lose them.
    Pre,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    Alpha(bool),
    Roman(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Times(f32),
    Px(i32),
}

/// Top, right, bottom, left.
pub type Sides<T> = [T; 4];

#[derive(Clone, Copy, Debug)]
pub struct Style {
    // Inherited.
    pub color: u32,
    pub size: i32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: Align,
    pub line: LineHeight,
    pub white: White,
    pub mark: Mark,
    pub collapse: bool,
    pub spacing: i32,
    /// Number of the link it is part of, from 1.
    pub link: u32,
    // Its own.
    pub display: Display,
    /// 0xAARRGGBB; alpha 0 = none.
    pub back: u32,
    pub margin: Sides<Len>,
    pub padding: Sides<Len>,
    pub border: Sides<u8>,
    pub edge: Sides<Option<u32>>,
    pub width: Len,
    pub max_width: Len,
    pub height: Len,
    pub border_box: bool,
    pub valign: Valign,
    /// The inline element whose background and border lie behind this text.
    pub deco: u32,
}

impl Style {
    pub const FIRST: Self = Self {
        color: 0xFF00_0000,
        size: ROOT_FONT,
        bold: false,
        italic: false,
        mono: false,
        underline: false,
        strike: false,
        align: Align::Left,
        line: LineHeight::Normal,
        white: White::Normal,
        mark: Mark::Disc,
        collapse: false,
        spacing: 2,
        link: 0,
        display: Display::Inline,
        back: 0,
        margin: [Len::Px(0.0); 4],
        padding: [Len::Px(0.0); 4],
        border: [0; 4],
        edge: [None; 4],
        width: Len::Auto,
        max_width: Len::Auto,
        height: Len::Auto,
        border_box: false,
        valign: Valign::Middle,
        deco: u32::MAX,
    };

    /// What an element starts with: the inherited half of its parent.
    fn inside(parent: &Self) -> Self {
        let own = Self::FIRST;
        Self {
            display: own.display,
            back: own.back,
            margin: own.margin,
            padding: own.padding,
            border: own.border,
            edge: own.edge,
            width: own.width,
            max_width: own.max_width,
            height: own.height,
            border_box: own.border_box,
            valign: own.valign,
            ..*parent
        }
    }

    /// For a screen where one pixel of the page is `by` pixels.
    pub fn enlarge(&mut self, by: i32) {
        let f = by as f32;
        let up = |l: &mut Len| match l {
            Len::Px(v) => *v *= f,
            Len::Rem(v) => *v *= f,
            _ => {}
        };
        self.margin.iter_mut().for_each(up);
        self.padding.iter_mut().for_each(up);
        up(&mut self.width);
        up(&mut self.max_width);
        up(&mut self.height);
        for b in &mut self.border {
            *b = b.saturating_mul(by as u8);
        }
        self.size = (self.size * by).min(LARGEST_FONT);
        self.spacing *= by;
        if let LineHeight::Px(n) = &mut self.line {
            *n *= by;
        }
    }

    pub fn line_height(&self) -> i32 {
        let n = match self.line {
            LineHeight::Normal => self.size * 5 / 4,
            LineHeight::Times(t) => round(t * self.size as f32),
            LineHeight::Px(n) => n,
        };
        n.clamp(1, 2000)
    }
}

/// One declaration, ready to be applied.
#[derive(Clone, Copy, Debug)]
enum Set {
    Color(Option<u32>),
    Back(u32),
    Size(Len),
    Bold(bool),
    Italic(bool),
    Mono(bool),
    Deco(bool, bool),
    Align(Align),
    Valign(Valign),
    Line(LineHeight),
    LineLen(Len),
    White(White),
    Mark(Mark),
    Display(Display),
    Margin(u8, Len),
    Padding(u8, Len),
    Border(u8, u8),
    Edge(u8, Option<u32>),
    Width(Len),
    MaxWidth(Len),
    Height(Len),
    BorderBox(bool),
    Collapse(bool),
    Spacing(i32),
}

impl Set {
    fn apply(self, s: &mut Style, parent: &Style) {
        match self {
            Self::Color(c) => s.color = c.unwrap_or(parent.color),
            Self::Back(c) => s.back = c,
            Self::Size(l) => {
                let n = l.px(parent.size, parent.size).unwrap_or(parent.size);
                s.size = n.clamp(6, LARGEST_FONT);
            }
            Self::Bold(b) => s.bold = b,
            Self::Italic(b) => s.italic = b,
            Self::Mono(b) => s.mono = b,
            Self::Deco(u, t) => (s.underline, s.strike) = (u, t),
            Self::Align(a) => s.align = a,
            Self::Valign(v) => s.valign = v,
            Self::Line(l) => s.line = l,
            Self::LineLen(l) => {
                s.line = l
                    .px(s.size, s.size)
                    .map_or(LineHeight::Normal, LineHeight::Px);
            }
            Self::White(w) => s.white = w,
            Self::Mark(m) => s.mark = m,
            Self::Display(d) => s.display = d,
            Self::Margin(i, l) => s.margin[usize::from(i)] = l,
            Self::Padding(i, l) => s.padding[usize::from(i)] = l,
            Self::Border(i, w) => s.border[usize::from(i)] = w,
            Self::Edge(i, c) => s.edge[usize::from(i)] = c,
            Self::Width(l) => s.width = l,
            Self::MaxWidth(l) => s.max_width = l,
            Self::Height(l) => s.height = l,
            Self::BorderBox(b) => s.border_box = b,
            Self::Collapse(b) => s.collapse = b,
            Self::Spacing(n) => s.spacing = n,
        }
    }

    /// The font size comes before what is measured in it.
    fn first(self) -> bool {
        matches!(self, Self::Size(_))
    }
}

fn function<'a>(v: &'a str, name: &str) -> Option<&'a str> {
    let head = v.get(..name.len())?;
    let rest = v[name.len()..].strip_prefix('(')?.strip_suffix(')')?;
    head.eq_ignore_ascii_case(name).then_some(rest)
}

/// 0xAARRGGBB
pub fn color(v: &str) -> Option<u32> {
    let v = v.trim();
    if let Some(h) = v.strip_prefix('#') {
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u32::from_str_radix(h, 16).ok()?;
        let wide = |n: u32| (0..4).fold(0, |out, i| out | ((n >> (4 * i)) & 15) * 17 << (8 * i));
        return match h.len() {
            3 => Some(0xFF00_0000 | wide(n)),
            4 => Some(wide(n).rotate_right(8)),
            6 => Some(0xFF00_0000 | n),
            8 => Some(n.rotate_right(8)),
            _ => None,
        };
    }
    if let Some(args) = function(v, "rgb").or_else(|| function(v, "rgba")) {
        let mut out = [0, 0, 0, 255];
        let parts = args
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty());
        let mut n = 0;
        for (i, p) in parts.enumerate() {
            let (num, pct) = p.strip_suffix('%').map_or((p, false), |p| (p, true));
            let num: f32 = num.parse().ok()?;
            let whole = if i == 3 || pct { 255.0 } else { 1.0 };
            let num = num * whole / if pct { 100.0 } else { 1.0 };
            *out.get_mut(i)? = round(num.clamp(0.0, 255.0)) as u32;
            n = i + 1;
        }
        return (n >= 3).then_some(out[3] << 24 | out[0] << 16 | out[1] << 8 | out[2]);
    }
    if v.eq_ignore_ascii_case("transparent") {
        return Some(0);
    }
    if v.len() > 20 {
        return None;
    }
    let low = v.to_ascii_lowercase();
    COLORS
        .iter()
        .find(|(n, _)| *n == low)
        .map(|(_, c)| 0xFF00_0000 | c)
}

fn length(v: &str) -> Option<Len> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("auto") {
        return Some(Len::Auto);
    }
    let n = v
        .bytes()
        .position(|b| !(b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+')))
        .unwrap_or(v.len());
    let (num, unit) = v.split_at(n);
    let num: f32 = num.parse().ok().filter(|n: &f32| n.is_finite())?;
    let is = |u: &str| unit.eq_ignore_ascii_case(u);
    Some(if is("px") || (unit.is_empty() && num == 0.0) {
        Len::Px(num)
    } else if is("em") {
        Len::Em(num)
    } else if is("rem") {
        Len::Rem(num)
    } else if is("%") {
        Len::Pct(num)
    } else if is("pt") {
        Len::Px(num * 4.0 / 3.0)
    } else {
        return None;
    })
}

fn border_width(v: &str) -> Option<u8> {
    if let Some(n) = [("thin", 1), ("medium", 3), ("thick", 5)]
        .iter()
        .find_map(|(w, n)| v.eq_ignore_ascii_case(w).then_some(*n))
    {
        return Some(n);
    }
    let px = length(v)?.px(0, ROOT_FONT)?;
    u8::try_from(px.clamp(0, 100)).ok()
}

/// Some(false) = no border.
fn border_style(v: &str) -> Option<bool> {
    let is = |w: &[&str]| w.iter().any(|w| v.eq_ignore_ascii_case(w));
    if is(&["none", "hidden"]) {
        return Some(false);
    }
    let drawn = [
        "solid", "dashed", "dotted", "double", "groove", "ridge", "inset", "outset",
    ];
    is(&drawn).then_some(true)
}

/// Words of a value; what is in brackets stays together.
fn words(v: &str) -> impl Iterator<Item = &str> {
    let mut rest = v.trim();
    core::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut deep = 0u32;
        let end = rest
            .char_indices()
            .find(|(_, c)| {
                match c {
                    '(' => deep += 1,
                    ')' => deep = deep.saturating_sub(1),
                    _ => {}
                }
                deep == 0 && c.is_ascii_whitespace()
            })
            .map_or(rest.len(), |(i, _)| i);
        let (w, more) = rest.split_at(end);
        rest = more.trim_start();
        Some(w)
    })
}

/// One to four values, as `margin` and `padding` take them.
fn sides<T: Copy>(v: &str, one: impl Fn(&str) -> Option<T>) -> Option<Sides<T>> {
    let mut got: [Option<T>; 4] = [None; 4];
    for (i, w) in words(v).enumerate() {
        *got.get_mut(i)? = Some(one(w)?);
    }
    let top = got[0]?;
    let right = got[1].unwrap_or(top);
    Some([top, right, got[2].unwrap_or(top), got[3].unwrap_or(right)])
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// The declarations `name: value` stands for, handed to `out`.
#[allow(clippy::too_many_lines)] // one arm for each property
fn declare(name: &str, v: &str, out: &mut dyn FnMut(Set)) {
    let is = |w: &str| v.eq_ignore_ascii_case(w);
    match name {
        "color" => {
            if is("inherit") || is("currentcolor") {
                out(Set::Color(None));
            } else if let Some(c) = color(v) {
                // Text nobody could see is a mistake or a trick.
                out(Set::Color(Some(c)));
            }
        }
        "background-color" => {
            if let Some(c) = color(v) {
                out(Set::Back(c));
            }
        }
        "background" => {
            if is("none") {
                out(Set::Back(0));
            } else if let Some(c) = words(v).find_map(color) {
                out(Set::Back(c));
            }
        }
        "font-size" => {
            if let Some(l) = font_size(v) {
                out(Set::Size(l));
            }
        }
        "font-weight" => {
            let n: Option<u32> = v.parse().ok();
            if is("bold") || is("bolder") || n.is_some_and(|n| n >= 600) {
                out(Set::Bold(true));
            } else if is("normal") || is("lighter") || n.is_some() {
                out(Set::Bold(false));
            }
        }
        "font-style" => out(Set::Italic(is("italic") || is("oblique"))),
        "font-family" => out(Set::Mono(monospace(v))),
        "font" => {
            // Style and weight, size[/line], family.
            let mut left = v;
            for w in words(v) {
                left = left[left.find(w).unwrap_or(0) + w.len()..].trim_start();
                let (size, line) = w.split_once('/').map_or((w, None), |(a, b)| (a, Some(b)));
                if let Some(l) = font_size(size) {
                    out(Set::Size(l));
                    if let Some(line) = line {
                        declare("line-height", line, out);
                    }
                    out(Set::Mono(monospace(left)));
                    break;
                }
                match w {
                    "italic" | "oblique" => out(Set::Italic(true)),
                    "bold" => out(Set::Bold(true)),
                    _ => {}
                }
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let has = |w: &str| words(v).any(|x| x.eq_ignore_ascii_case(w));
            out(Set::Deco(has("underline"), has("line-through")));
        }
        "text-align" => {
            if is("center") || is("-webkit-center") {
                out(Set::Align(Align::Center));
            } else if is("right") || is("end") {
                out(Set::Align(Align::Right));
            } else if is("left") || is("start") || is("justify") {
                out(Set::Align(Align::Left));
            }
        }
        "vertical-align" => {
            if is("top") || is("baseline") {
                out(Set::Valign(Valign::Top));
            } else if is("middle") {
                out(Set::Valign(Valign::Middle));
            } else if is("bottom") {
                out(Set::Valign(Valign::Bottom));
            }
        }
        "line-height" => {
            if is("normal") {
                out(Set::Line(LineHeight::Normal));
            } else if let Some(n) = v.parse().ok().filter(|n: &f32| *n >= 0.0) {
                out(Set::Line(LineHeight::Times(n.min(100.0))));
            } else if let Some(l) = length(v) {
                out(Set::LineLen(l));
            }
        }
        "white-space" => {
            if is("normal") || is("pre-line") {
                out(Set::White(White::Normal));
            } else if is("nowrap") {
                out(Set::White(White::NoWrap));
            } else if is("pre") || is("pre-wrap") || is("break-spaces") {
                out(Set::White(White::Pre));
            }
        }
        "list-style" | "list-style-type" => {
            if let Some(m) = words(v).find_map(list_mark) {
                out(Set::Mark(m));
            }
        }
        "display" => {
            let d = if is("none") {
                Display::None
            } else if is("inline") || is("contents") {
                Display::Inline
            } else if v
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("inline-"))
            {
                Display::InlineBlock
            } else {
                Display::Block
            };
            out(Set::Display(d));
        }
        "width" => {
            if let Some(l) = length(v) {
                out(Set::Width(l));
            }
        }
        "max-width" => {
            if is("none") {
                out(Set::MaxWidth(Len::Auto));
            } else if let Some(l) = length(v) {
                out(Set::MaxWidth(l));
            }
        }
        "height" => {
            if let Some(l) = length(v) {
                out(Set::Height(l));
            }
        }
        "box-sizing" => out(Set::BorderBox(is("border-box"))),
        "border-collapse" => out(Set::Collapse(is("collapse"))),
        "border-spacing" => {
            let first = words(v).next().and_then(length);
            if let Some(n) = first.and_then(|l| l.px(0, ROOT_FONT)) {
                out(Set::Spacing(n.clamp(0, 100)));
            }
        }
        "margin" => {
            for (i, l) in (0..4).zip(sides(v, length).into_iter().flatten()) {
                out(Set::Margin(i, l));
            }
        }
        "padding" => {
            for (i, l) in (0..4).zip(sides(v, length).into_iter().flatten()) {
                out(Set::Padding(i, l));
            }
        }
        "border-width" => {
            for (i, w) in (0..4).zip(sides(v, border_width).into_iter().flatten()) {
                out(Set::Border(i, w));
            }
        }
        "border-style" => {
            for (i, drawn) in (0..4).zip(sides(v, border_style).into_iter().flatten()) {
                if !drawn {
                    out(Set::Border(i, 0));
                }
            }
        }
        "border-color" => {
            for (i, c) in (0..4).zip(sides(v, color).into_iter().flatten()) {
                out(Set::Edge(i, Some(c)));
            }
        }
        "border" => (0..4).for_each(|i| border(i, v, out)),
        _ => {
            // `margin-left`, `border-top-color` and the like.
            let mut parts = name.splitn(3, '-');
            let (what, side) = (parts.next(), parts.next().unwrap_or(""));
            let Some(i) = SIDES.iter().position(|s| *s == side) else {
                return;
            };
            let i = i as u8;
            match (what, parts.next()) {
                (Some("margin"), None) => {
                    if let Some(l) = length(v) {
                        out(Set::Margin(i, l));
                    }
                }
                (Some("padding"), None) => {
                    if let Some(l) = length(v) {
                        out(Set::Padding(i, l));
                    }
                }
                (Some("border"), None) => border(i, v, out),
                (Some("border"), Some("width")) => {
                    if let Some(w) = border_width(v) {
                        out(Set::Border(i, w));
                    }
                }
                (Some("border"), Some("color")) => {
                    if let Some(c) = color(v) {
                        out(Set::Edge(i, Some(c)));
                    }
                }
                (Some("border"), Some("style")) if border_style(v) == Some(false) => {
                    out(Set::Border(i, 0));
                }
                _ => {}
            }
        }
    }
}

fn border(i: u8, v: &str, out: &mut dyn FnMut(Set)) {
    let (mut wide, mut drawn, mut edge) = (None, None, None);
    for w in words(v) {
        if let Some(d) = border_style(w) {
            drawn = Some(d);
        } else if let Some(n) = border_width(w) {
            wide = Some(n);
        } else if let Some(c) = color(w) {
            edge = Some(c);
        } else {
            return;
        }
    }
    let wide = if drawn == Some(true) {
        wide.unwrap_or(3)
    } else {
        0
    };
    out(Set::Border(i, wide));
    out(Set::Edge(i, edge));
}

fn font_size(v: &str) -> Option<Len> {
    let named = [
        ("xx-small", 9.0),
        ("x-small", 10.0),
        ("small", 13.0),
        ("medium", 16.0),
        ("large", 18.0),
        ("x-large", 24.0),
        ("xx-large", 32.0),
    ];
    if let Some((_, n)) = named.iter().find(|(w, _)| v.eq_ignore_ascii_case(w)) {
        return Some(Len::Px(*n));
    }
    if v.eq_ignore_ascii_case("smaller") {
        return Some(Len::Em(0.83));
    }
    if v.eq_ignore_ascii_case("larger") {
        return Some(Len::Em(1.2));
    }
    length(v).filter(|l| *l != Len::Auto)
}

fn monospace(v: &str) -> bool {
    let first = v.split(',').next().unwrap_or("").to_ascii_lowercase();
    ["mono", "courier", "consolas", "menlo", "monaco"]
        .iter()
        .any(|w| first.contains(w))
}

fn list_mark(v: &str) -> Option<Mark> {
    let all = [
        ("none", Mark::None),
        ("disc", Mark::Disc),
        ("circle", Mark::Circle),
        ("square", Mark::Square),
        ("decimal", Mark::Decimal),
        ("lower-alpha", Mark::Alpha(false)),
        ("lower-latin", Mark::Alpha(false)),
        ("upper-alpha", Mark::Alpha(true)),
        ("upper-latin", Mark::Alpha(true)),
        ("lower-roman", Mark::Roman(false)),
        ("upper-roman", Mark::Roman(true)),
    ];
    all.iter()
        .find(|(w, _)| v.eq_ignore_ascii_case(w))
        .map(|(_, m)| *m)
}

// ── Rules ───────────────────────────────────────────────────────────────────

#[derive(Default, Debug)]
struct Compound {
    /// `None` = any.
    name: Option<Name>,
    id: Option<String>,
    classes: Vec<String>,
}

#[derive(Debug)]
struct Rule {
    /// From the left; the flag: right inside the one before it.
    parts: Vec<(Compound, bool)>,
    weight: u32,
    media: u32,
    /// Range in `Sheets::sets`.
    sets: (u32, u32),
}

/// The widths of the window for which a rule counts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Media {
    from: i32,
    to: i32,
}

const ALWAYS: Media = Media {
    from: 0,
    to: i32::MAX,
};

/// All rules of a page, in order: the built-in ones first.
#[derive(Default)]
pub struct Sheets {
    rules: Vec<Rule>,
    sets: Vec<(Set, bool)>,
    media: Vec<Media>,
    /// Rules before this one are built in.
    builtin: usize,
    pub cut: bool,
}

/// Parts of one selector.
const MAX_PARTS: usize = 16;
/// Classes of one element that count.
const MAX_CLASSES: usize = 64;
/// Bytes of a class or id: longer ones match nothing.
const MAX_NAME: usize = 128;

/// `screen and (min-width: 600px), print` -> the widths of what fits.
fn media(list: &str) -> Option<Media> {
    list.split(',').find_map(|q| {
        let mut m = ALWAYS;
        let low = q.to_ascii_lowercase();
        for (i, part) in low.split(" and ").map(str::trim).enumerate() {
            let part = part.strip_prefix("only ").unwrap_or(part).trim();
            if let Some(f) = part.strip_prefix('(').and_then(|p| p.strip_suffix(')')) {
                let (name, v) = f.split_once(':')?;
                let px = length(v)?.px(0, ROOT_FONT)?;
                match name.trim() {
                    "min-width" => m.from = m.from.max(px),
                    "max-width" => m.to = m.to.min(px),
                    _ => return None,
                }
            } else if !(i == 0 && matches!(part, "screen" | "all" | "")) {
                return None;
            }
        }
        Some(m)
    })
}

/// For the `media` attribute: is the sheet for screens at all?  Widths in it
/// are taken as fitting.
pub fn media_fits_screen(list: &str) -> bool {
    media(list).is_some()
}

/// Without comments.
fn bare(css: &str) -> Result<String, DocError> {
    let mut out = String::new();
    out.try_reserve(css.len()).map_err(|_| DocError::NoMemory)?;
    let mut rest = css;
    while let Some((before, after)) = rest.split_once("/*") {
        out.push_str(before);
        out.push(' ');
        rest = after.split_once("*/").map_or("", |(_, r)| r);
    }
    out.push_str(rest);
    Ok(out)
}

/// Position of the first of `stop` outside quotes and brackets.
fn find(s: &str, stop: &[u8]) -> Option<usize> {
    let (mut quote, mut round) = (0u8, 0u32);
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if quote != 0 {
            // A line end closes a string somebody forgot to close.
            if b == quote || b == b'\n' {
                quote = 0;
            }
        } else if matches!(b, b'"' | b'\'') {
            quote = b;
        } else if stop.contains(&b) && (round == 0 || matches!(b, b'{' | b'}')) {
            return Some(i);
        } else if b == b'(' {
            round += 1;
        } else if b == b')' {
            round = round.saturating_sub(1);
        }
    }
    None
}

/// What follows the block that starts at `s` (behind its `{`).
fn after_block(mut s: &str) -> &str {
    let mut deep = 1;
    while let Some(i) = find(s, b"{}") {
        deep = if s.as_bytes()[i] == b'{' {
            deep + 1
        } else {
            deep - 1
        };
        s = &s[i + 1..];
        if deep == 0 {
            return s;
        }
    }
    ""
}

impl Sheets {
    pub fn builtin() -> Result<Self, DocError> {
        let mut s = Self::default();
        s.add(include_str!("../../assets/html/default.css"), &mut || false)?;
        s.builtin = s.rules.len();
        Ok(s)
    }

    /// Add the rules of a sheet behind the others.
    pub fn add(&mut self, css: &str, tick: &mut dyn FnMut() -> bool) -> Result<(), DocError> {
        let css = bare(css)?;
        let mut rest = css.as_str();
        push(&mut self.media, ALWAYS)?;
        let mut open: Vec<u32> = Vec::new();
        push(&mut open, self.media.len() as u32 - 1)?;
        let mut n = 0u32;
        loop {
            n += 1;
            if n.is_multiple_of(256) && tick() {
                return Err(DocError::Cancelled);
            }
            rest = rest.trim_start();
            for mark in ["<!--", "-->", ";"] {
                rest = rest.strip_prefix(mark).unwrap_or(rest);
            }
            if rest.is_empty() {
                return Ok(());
            }
            if let Some(r) = rest.strip_prefix('}') {
                if open.len() > 1 {
                    open.pop();
                }
                rest = r;
                continue;
            }
            let at_rule = rest.starts_with('@');
            let stop: &[u8] = if at_rule { b"{;}" } else { b"{}" };
            let Some(i) = find(rest, stop) else {
                return Ok(());
            };
            let (head, tail) = rest.split_at(i);
            if !tail.starts_with('{') {
                // `;` ends the at-rule; a stray `}` is looked at next.
                rest = tail.strip_prefix(';').unwrap_or(tail);
                continue;
            }
            let body = &tail[1..];
            if at_rule {
                let around = open.last().map_or(ALWAYS, |m| self.media[*m as usize]);
                let widths = head
                    .get(..6)
                    .filter(|h| h.eq_ignore_ascii_case("@media"))
                    .and_then(|_| media(head[6..].trim()));
                match widths.filter(|_| open.len() < 8) {
                    Some(m) => {
                        let both = Media {
                            from: m.from.max(around.from),
                            to: m.to.min(around.to),
                        };
                        push(&mut self.media, both)?;
                        push(&mut open, self.media.len() as u32 - 1)?;
                        rest = body;
                    }
                    None => rest = after_block(body),
                }
                continue;
            }
            let end = find(body, b"{}").unwrap_or(body.len());
            let nested = body[end..].starts_with('{');
            // In a rule with rules inside, what stands before them counts.
            let own = if nested {
                &body[..body[..end].rfind(';').unwrap_or(0)]
            } else {
                &body[..end]
            };
            self.rule(head, own, *open.last().unwrap_or(&0))?;
            rest = if nested {
                after_block(body)
            } else {
                body.get(end + 1..).unwrap_or("")
            };
        }
    }

    fn declarations(&mut self, body: &str) -> Result<(u32, u32), DocError> {
        let from = self.sets.len() as u32;
        declarations(body, &mut self.sets)?;
        Ok((from, self.sets.len() as u32))
    }

    fn rule(&mut self, head: &str, body: &str, media: u32) -> Result<(), DocError> {
        let mut sets = None;
        for one in head.split(',') {
            let Some((parts, weight)) = selector(one.trim()) else {
                continue;
            };
            if self.rules.len() >= MAX_RULES {
                self.cut = true;
                return Ok(());
            }
            let sets = match sets {
                Some(s) => s,
                None => *sets.insert(self.declarations(body)?),
            };
            push(
                &mut self.rules,
                Rule {
                    parts,
                    weight,
                    media,
                    sets,
                },
            )?;
        }
        Ok(())
    }
}

fn declarations(mut body: &str, out: &mut Vec<(Set, bool)>) -> Result<(), DocError> {
    let mut full = false;
    while !body.is_empty() {
        let end = find(body, b";").unwrap_or(body.len());
        let one = &body[..end];
        body = body.get(end + 1..).unwrap_or("");
        let Some((name, v)) = one.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let v = v.trim();
        let (v, important) = match v.rsplit_once('!') {
            Some((v, w)) if w.trim().eq_ignore_ascii_case("important") => (v.trim(), true),
            _ => (v, false),
        };
        declare(&name, v, &mut |s| {
            full |= push(out, (s, important)).is_err();
        });
    }
    if full {
        return Err(DocError::NoMemory);
    }
    Ok(())
}

fn ident(s: &str) -> (&str, &str) {
    let end = s
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_')))
        .unwrap_or(s.len());
    s.split_at(end)
}

/// `None` for one with something this file does not know.
fn selector(s: &str) -> Option<(Vec<(Compound, bool)>, u32)> {
    let mut parts: Vec<(Compound, bool)> = Vec::new();
    // One part can name as many ids as fit into a sheet.
    let mut weight = 0u32;
    let mut rest = s;
    let mut child = false;
    while !rest.is_empty() {
        let mut c = Compound::default();
        let from = rest;
        while let Some(first) = rest.chars().next() {
            match first {
                '*' => rest = &rest[1..],
                '.' | '#' => {
                    let (name, more) = ident(&rest[1..]);
                    if name.is_empty() || name.len() > MAX_NAME {
                        return None;
                    }
                    if first == '#' {
                        c.id = Some(name.into());
                        weight = weight.saturating_add(1 << 16);
                    } else {
                        if c.classes.len() >= MAX_PARTS {
                            return None;
                        }
                        c.classes.push(name.into());
                        weight = weight.saturating_add(1 << 8);
                    }
                    rest = more;
                }
                ':' => {
                    let (name, more) = ident(&rest[1..]);
                    match name {
                        "link" => c.name = Some(Name::new("a")),
                        "root" => c.name = Some(Name::new("html")),
                        _ => return None,
                    }
                    weight = weight.saturating_add(1 << 8);
                    rest = more;
                }
                _ => {
                    let (name, more) = ident(rest);
                    if name.is_empty() {
                        break;
                    }
                    // One that is too long for `Name` matches nothing here.
                    c.name = Some(Name::new(name)).filter(|n| !n.as_str().is_empty());
                    c.name?;
                    weight = weight.saturating_add(1);
                    rest = more;
                }
            }
        }
        if rest.len() == from.len() || parts.len() >= MAX_PARTS {
            return None;
        }
        parts.push((c, child));
        let next = rest.trim_start();
        child = next.starts_with('>');
        rest = if child { next[1..].trim_start() } else { next };
        if child && rest.is_empty() {
            return None;
        }
    }
    (!parts.is_empty()).then_some((parts, weight))
}

// ── Cascade ─────────────────────────────────────────────────────────────────

/// An element as the selectors see it.
struct Seen<'a> {
    name: Name,
    id: &'a str,
    /// Sorted, each once.
    classes: Vec<&'a str>,
}

impl Compound {
    fn fits(&self, e: &Seen<'_>, work: &mut Work<'_>) -> Result<bool, DocError> {
        let fits =
            self.name.is_none_or(|n| n == e.name) && self.id.as_deref().is_none_or(|i| i == e.id);
        work.pay(
            1 + if fits {
                self.classes.len() as u64 * 4
            } else {
                0
            },
        )?;
        let has = |c: &String| e.classes.binary_search(&c.as_str()).is_ok();
        Ok(fits && self.classes.iter().all(has))
    }

    fn key(&self) -> String {
        let mut k = String::new();
        if let Some(i) = &self.id {
            k.push('#');
            k.push_str(i);
        } else if let Some(c) = self.classes.first() {
            k.push('.');
            k.push_str(c);
        } else if let Some(n) = &self.name {
            k.push_str(n.as_str());
        }
        k
    }
}

/// Does the rule fit the last element of `path`?  Position `i` of the bit sets
/// is an element of the path, which is at most `MAX_DEPTH` + 1 long.
fn fits(rule: &Rule, path: &[Seen<'_>], work: &mut Work<'_>) -> Result<bool, DocError> {
    let (Some((last, _)), Some(me)) = (rule.parts.last(), path.last()) else {
        return Ok(false);
    };
    if !last.fits(me, work)? {
        return Ok(false);
    }
    if rule.parts.len() == 1 {
        return Ok(true);
    }
    let mut before = 0u128;
    for (j, (c, child)) in rule.parts.iter().enumerate() {
        let mut now = 0u128;
        for (i, e) in path.iter().enumerate() {
            let allowed = if j == 0 {
                true
            } else if *child {
                i > 0 && before >> (i - 1) & 1 == 1
            } else {
                before & ((1u128 << i) - 1) != 0
            };
            if allowed && c.fits(e, work)? {
                now |= 1 << i;
            }
        }
        if now == 0 {
            return Ok(false);
        }
        before = now;
    }
    Ok(before >> (path.len() - 1) & 1 == 1)
}

fn number(v: &str) -> Option<Len> {
    let v = v.trim();
    if v.ends_with('%') {
        return length(v);
    }
    v.trim_end_matches("px")
        .parse()
        .ok()
        .filter(|n: &f32| n.is_finite() && *n >= 0.0)
        .map(Len::Px)
}

/// Formatting by attributes, as old pages have it.
fn attributes(name: &str, attrs: &str, out: &mut dyn FnMut(Set)) {
    if attrs.is_empty() {
        return;
    }
    let get = |n: &str| attr(attrs, n);
    let sized = matches!(name, "table" | "td" | "th" | "img" | "hr" | "input");
    if let Some(l) = get("width").filter(|_| sized).and_then(number) {
        out(Set::Width(l));
    }
    if let Some(l) = get("height").filter(|_| name == "img").and_then(number) {
        out(Set::Height(l));
    }
    if let Some(c) = get("bgcolor").and_then(color) {
        out(Set::Back(c));
    }
    if let Some(a) = get("align") {
        if name == "table" {
            if a.eq_ignore_ascii_case("center") {
                out(Set::Margin(1, Len::Auto));
                out(Set::Margin(3, Len::Auto));
            }
        } else if name != "img" {
            declare("text-align", a, out);
        }
    }
    if let Some(v) = get("valign") {
        declare("vertical-align", v, out);
    }
    match name {
        "font" => {
            if let Some(c) = get("color") {
                declare("color", c, out);
            }
            let sizes = [10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0];
            let n: Option<usize> = get("size").and_then(|s| s.parse().ok());
            if let Some(px) = n.and_then(|n| sizes.get(n.wrapping_sub(1))) {
                out(Set::Size(Len::Px(*px)));
            }
        }
        "body" => {
            if let Some(c) = get("text") {
                declare("color", c, out);
            }
        }
        "ol" | "li" | "ul" => {
            let m = match get("type") {
                Some("1") => Some(Mark::Decimal),
                Some("a") => Some(Mark::Alpha(false)),
                Some("A") => Some(Mark::Alpha(true)),
                Some("i") => Some(Mark::Roman(false)),
                Some("I") => Some(Mark::Roman(true)),
                Some(w) => list_mark(w),
                None => None,
            };
            if let Some(m) = m {
                out(Set::Mark(m));
            }
        }
        "table" => {
            let wide = get("border").map(|b| b.trim().parse().unwrap_or(1u8));
            if let Some(w) = wide.filter(|w| *w > 0) {
                (0..4).for_each(|i| out(Set::Border(i, w.min(20))));
            }
            if let Some(Len::Px(n)) = get("cellspacing").and_then(number) {
                out(Set::Spacing(n.min(100.0) as i32));
            }
        }
        _ => {}
    }
}

/// The styles of all nodes for a window `width` wide.  `link` gives the
/// number of the link an element starts, 0 = none.
pub fn cascade(
    tree: &Tree,
    page: &str,
    sheets: &Sheets,
    width: i32,
    link: &[u32],
    work: &mut Work<'_>,
) -> Result<Vec<Style>, DocError> {
    let mut index: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for (i, r) in (0u32..).zip(&sheets.rules) {
        let m = sheets.media[r.media as usize];
        if let Some((c, _)) = r.parts.last().filter(|_| (m.from..=m.to).contains(&width)) {
            push(index.entry(c.key()).or_default(), i)?;
        }
    }
    let mut out: Vec<Style> = Vec::new();
    out.try_reserve_exact(tree.nodes.len())
        .map_err(|_| DocError::NoMemory)?;
    // The elements around the current one, with their ends.
    let mut path: Vec<Seen<'_>> = Vec::new();
    let mut ends: Vec<u32> = Vec::new();
    let mut hits: Vec<(u32, u32)> = Vec::new();
    let mut own: Vec<(Set, bool)> = Vec::new();
    // Border and padding `<table>` attributes give to its cells.
    let mut cells: Vec<(u32, u8, Option<Len>)> = Vec::new();
    for (i, node) in (0u32..).zip(&tree.nodes) {
        work.pay(1)?;
        while ends.last().is_some_and(|e| *e <= i) {
            ends.pop();
            path.pop();
        }
        while cells.last().is_some_and(|c| c.0 <= i) {
            cells.pop();
        }
        let parent = out.get(node.parent as usize).copied();
        let parent = parent.unwrap_or(Style::FIRST);
        let Body::Element(name, attrs) = node.body else {
            out.push(Style::inside(&parent));
            continue;
        };
        let attrs = tree::text(page, attrs);
        let all = attr(attrs, "class").unwrap_or("").split_ascii_whitespace();
        let mut classes: Vec<&str> = all
            .filter(|c| c.len() <= MAX_NAME)
            .take(MAX_CLASSES)
            .collect();
        classes.sort_unstable();
        classes.dedup();
        path.push(Seen {
            name,
            id: attr(attrs, "id")
                .filter(|i| i.len() <= MAX_NAME)
                .unwrap_or(""),
            classes,
        });
        ends.push(node.end);
        let me = path.last().ok_or(DocError::Damaged)?;
        hits.clear();
        let mut collect = |key: &str, work: &mut Work<'_>| -> Result<(), DocError> {
            for r in index.get(key).into_iter().flatten() {
                let rule = &sheets.rules[*r as usize];
                if fits(rule, &path, work)? {
                    // It is gone through eight times below.
                    let sets = u64::from(rule.sets.1 - rule.sets.0);
                    work.pay(1 + sets * 8)?;
                    let author = u32::from(*r as usize >= sheets.builtin) << 31;
                    push(&mut hits, (author | rule.weight.min(1 << 30), *r))?;
                }
            }
            Ok(())
        };
        collect("", work)?;
        collect(me.name.as_str(), work)?;
        let mut key = String::new();
        for (mark, w) in core::iter::once(("#", me.id))
            .chain(me.classes.iter().map(|c| (".", *c)))
            .filter(|(_, w)| !w.is_empty())
        {
            key.clear();
            key.push_str(mark);
            key.push_str(w);
            collect(&key, work)?;
        }
        hits.sort_unstable();
        hits.dedup();
        own.clear();
        if let Some(s) = attr(attrs, "style") {
            let mut plain = super::room(s.len())?;
            super::plain(s, true, &mut plain);
            declarations(&plain, &mut own)?;
        }

        let mut s = Style::inside(&parent);
        let n = name.as_str();
        let split = hits.partition_point(|(w, _)| w >> 31 == 0);
        let sets = |r: &(u32, u32)| {
            let (a, b) = sheets.rules[r.1 as usize].sets;
            sheets.sets[a as usize..b as usize].iter()
        };
        for sizes in [true, false] {
            let mut put = |set: Set| {
                if set.first() == sizes {
                    set.apply(&mut s, &parent);
                }
            };
            hits[..split].iter().flat_map(sets).for_each(|x| put(x.0));
            if tree::is_cell(n) {
                if let Some((_, border, pad)) = cells.last() {
                    (0..4).for_each(|i| put(Set::Border(i, *border)));
                    if let Some(p) = pad {
                        (0..4).for_each(|i| put(Set::Padding(i, *p)));
                    }
                }
            }
            attributes(n, attrs, &mut put);
            for wanted in [false, true] {
                let theirs = hits[split..].iter().flat_map(sets).chain(&own);
                theirs.filter(|x| x.1 == wanted).for_each(|x| put(x.0));
            }
        }
        // Lines under text go on to what is inside, whatever that says.
        if s.display == Display::Inline {
            s.underline |= parent.underline;
            s.strike |= parent.strike;
        }
        if attr(attrs, "hidden").is_some()
            || (n == "input"
                && attr(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")))
        {
            s.display = Display::None;
        }
        let number = link.get(i as usize).copied().unwrap_or(0);
        if number != 0 {
            s.link = number;
            let author = hits[split..].iter().flat_map(sets).chain(&own);
            let (mut colored, mut lined) = (false, false);
            for (set, _) in author {
                colored |= matches!(set, Set::Color(_));
                lined |= matches!(set, Set::Deco(..));
            }
            if !colored {
                s.color = 0xFF1A_4FB4;
            }
            if !lined {
                s.underline = true;
            }
        }
        if n == "table" {
            let border = u8::from(attr(attrs, "border").is_some_and(|b| b.trim() != "0"));
            let pad = attr(attrs, "cellpadding").and_then(self::number);
            push(&mut cells, (node.end, border, pad))?;
        }
        let drawn =
            s.back >> 24 != 0 || s.border != [0; 4] || s.padding.iter().any(|p| *p != Len::Px(0.0));
        s.deco = match s.display {
            _ if tree::is_cell(n) => u32::MAX,
            Display::Inline if drawn => i,
            Display::Inline => parent.deco,
            _ => u32::MAX,
        };
        out.push(s);
    }
    Ok(out)
}

const COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];
