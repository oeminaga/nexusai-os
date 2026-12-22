//! Medical edit ops (2026-11-05, medical GUI phase 2b, Task 2).
//!
//! A clinician — or the on-device gate model — asks for a change in words
//! ("add cvp, drop bis, ECG lead V5"); `medical_intent` turns the words into
//! the deterministic op list this module parses and applies to a preset's
//! parsed `Doc`.  The result is rendered (`ui_markup::render`) and re-parsed,
//! so every attribute is validated by the real parser after the edit, never
//! by this op parser (spec section 7: "Attributes are validated by the
//! parser after the edit, not by the op parser").
//!
//! A failing op is skipped and reported, never applied silently; the
//! remaining ops still run (review focus 1).  Safety of the RESULT (limits,
//! required readings, alarm bar) is `medical_policy`'s job downstream, so an
//! op that would weaken safety applies here and is refused there.
//!
//! Pure alloc-only leaf; host-tested in `tests/medical_gui_tests.rs`.
#![allow(dead_code)]

use super::ui_markup::{self, Doc, Kind, Node};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Op list cap: more than this is a model rambling, not an edit.
pub const MAX_OPS: usize = 12;
/// One op line cap (bytes).
pub const MAX_OP_BYTES: usize = 120;

/// Where an `add`/`move` lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    After(String),
    Before(String),
    In(String),
    Top,
    Bottom,
    /// Kind-driven: a wave after the last wave, a vital-like after the last
    /// of the same kind, otherwise bottom of the window.
    Default,
}

/// One edit op.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Add {
        widget: Kind,
        src: String,
        place: Place,
        attrs: Vec<(String, String)>,
    },
    Remove {
        id: String,
    },
    Set {
        id: String,
        key: String,
        value: String,
    },
    Move {
        id: String,
        place: Place,
    },
    Size {
        id: String,
        size: String,
    },
}

/// A refused or unparseable op.  `op` is the 0-based op index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    pub op: usize,
    pub code: &'static str,
    pub detail: String,
}

impl OpError {
    fn new(op: usize, code: &'static str, detail: &str) -> OpError {
        OpError {
            op,
            code,
            detail: String::from(detail),
        }
    }
}

/// The widget kinds an op may add: the medical monitoring widgets.  Phase 3+
/// kinds join the list as their phases land.
fn medical_kind(name: &str) -> Option<Kind> {
    Some(match name {
        "wave" => Kind::Wave,
        "vital" => Kind::Vital,
        "vital_group" => Kind::VitalGroup,
        "alarm_bar" => Kind::AlarmBar,
        "trend" => Kind::Trend,
        "trend_table" => Kind::TrendTable,
        "events" => Kind::Events,
        "case_timer" => Kind::CaseTimer,
        "nibp_cycle" => Kind::NibpCycle,
        "infusion" => Kind::Infusion,
        "fluid_balance" => Kind::FluidBalance,
        "bed_grid" => Kind::BedGrid,
        _ => return None,
    })
}

/// True for tokens that may stand unquoted in an op line.
fn is_word(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'/' | b'+' | b'-')
        })
}

/// Split an op line into whitespace tokens, honouring `"quoted"` spans
/// anywhere in a token (so `label="CVP trend"` is one token whose quotes are
/// stripped; escapes `\"` and `\\`).  None on an unterminated quote.
fn op_tokens(line: &str) -> Option<Vec<String>> {
    let b = line.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut tok: Vec<u8> = Vec::new();
    let mut open = false; // a token has content
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b' ' => {
                if open {
                    out.push(String::from_utf8(core::mem::take(&mut tok)).unwrap_or_default());
                    open = false;
                }
                i += 1;
            }
            b'"' => {
                open = true;
                i += 1;
                let mut closed = false;
                while i < b.len() {
                    match b[i] {
                        b'"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        b'\\' if matches!(b.get(i + 1), Some(b'"') | Some(b'\\')) => {
                            tok.push(b[i + 1]);
                            i += 2;
                        }
                        c => {
                            tok.push(c);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    return None;
                }
            }
            c => {
                open = true;
                tok.push(c);
                i += 1;
            }
        }
    }
    if open {
        out.push(String::from_utf8(tok).unwrap_or_default());
    }
    Some(out)
}

/// `after X` / `before X` / `in X` at tokens[i..]; returns (place, consumed).
fn parse_place(tokens: &[String], i: usize) -> Option<(Place, usize)> {
    let kw = tokens.get(i)?;
    let target = tokens.get(i + 1)?;
    let place = match kw.as_str() {
        "after" => Place::After(target.clone()),
        "before" => Place::Before(target.clone()),
        "in" => Place::In(target.clone()),
        _ => return None,
    };
    Some((place, 2))
}

/// Parse one op line.  `Err(code)` for a bad line.
fn parse_op(line: &str) -> Result<Op, &'static str> {
    let tokens = op_tokens(line).ok_or("bad-op")?;
    let verb = tokens.first().map_or("", String::as_str);
    match verb {
        "add" => {
            let widget =
                medical_kind(tokens.get(1).map_or("", String::as_str)).ok_or("bad-widget")?;
            let mut i = 2;
            // `src` is syntactically optional: kinds that require it
            // (everything but `alarm_bar`) fail the re-parse, which is the
            // validation layer the spec assigns the check to.
            let mut src = String::new();
            if let Some(t) = tokens.get(i) {
                if !t.contains('=') && !matches!(t.as_str(), "after" | "before" | "in") {
                    src = t.clone();
                    i += 1;
                }
            }
            let mut place = Place::Default;
            if let Some((p, n)) = parse_place(&tokens, i) {
                let _ = n;
                place = p;
                i += 2;
            }
            let mut attrs = Vec::new();
            for t in &tokens[i..] {
                let (k, v) = t.split_once('=').ok_or("bad-op")?;
                if k.is_empty() || !k.bytes().all(|c| c.is_ascii_lowercase()) {
                    return Err("bad-op");
                }
                attrs.push((String::from(k), String::from(v)));
            }
            if !src.is_empty() {
                attrs.insert(0, (String::from("src"), src.clone()));
            }
            Ok(Op::Add {
                widget,
                src,
                place,
                attrs,
            })
        }
        "remove" => {
            let id = tokens.get(1).ok_or("bad-op")?.clone();
            if tokens.len() != 2 {
                return Err("bad-op");
            }
            Ok(Op::Remove { id })
        }
        "set" => {
            let id = tokens.get(1).ok_or("bad-op")?.clone();
            let kv = tokens.get(2).ok_or("bad-op")?;
            let (key, value) = kv.split_once('=').ok_or("bad-op")?;
            if key.is_empty() || value.is_empty() || tokens.len() != 3 {
                return Err("bad-op");
            }
            Ok(Op::Set {
                id,
                key: String::from(key),
                value: String::from(value),
            })
        }
        "move" => {
            let id = tokens.get(1).ok_or("bad-op")?.clone();
            let rest = &tokens[2..];
            let place = match rest {
                [w] if w == "top" => Place::Top,
                [w] if w == "bottom" => Place::Bottom,
                [w, t] if w == "before" => Place::Before(t.clone()),
                [w, t] if w == "after" => Place::After(t.clone()),
                _ => return Err("bad-op"),
            };
            Ok(Op::Move { id, place })
        }
        "size" => {
            let id = tokens.get(1).ok_or("bad-op")?.clone();
            let size = tokens.get(2).ok_or("bad-op")?.clone();
            if tokens.len() != 3 || !matches!(size.as_str(), "s" | "m" | "l") {
                return Err("bad-op");
            }
            Ok(Op::Size { id, size })
        }
        _ => Err("bad-op"),
    }
}

/// Parse an op list (one op per line).  Bad lines are reported with their
/// op index and skipped; more than `MAX_OPS` ops is one `too-many-ops`
/// error and the tail is dropped.
pub fn parse_ops(text: &str) -> (Vec<Op>, Vec<OpError>) {
    let mut ops = Vec::new();
    let mut errs = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let idx = ops.len();
        if line.len() > MAX_OP_BYTES {
            errs.push(OpError::new(idx, "bad-op", "line too long"));
            continue;
        }
        match parse_op(line) {
            Ok(op) => {
                if ops.len() >= MAX_OPS {
                    errs.push(OpError::new(idx, "too-many-ops", "12 ops max"));
                    break;
                }
                ops.push(op);
            }
            Err(code) => errs.push(OpError::new(idx, code, line)),
        }
    }
    (ops, errs)
}

/// Canonical one-line form of an op, for the console report and the audit
/// trail.
pub fn op_text(op: &Op) -> String {
    let place = |p: &Place| -> String {
        match p {
            Place::After(t) => format!(" after {t}"),
            Place::Before(t) => format!(" before {t}"),
            Place::In(t) => format!(" in {t}"),
            Place::Top => String::from(" top"),
            Place::Bottom => String::from(" bottom"),
            Place::Default => String::new(),
        }
    };
    match op {
        Op::Add {
            widget,
            src,
            place: p,
            attrs,
        } => {
            let mut out = format!("add {}", widget.name());
            if !src.is_empty() {
                out.push(' ');
                out.push_str(src);
            }
            out.push_str(&place(p));
            for (k, v) in attrs.iter().skip(usize::from(!src.is_empty())) {
                out.push(' ');
                out.push_str(k);
                out.push('=');
                if is_word(v) {
                    out.push_str(v);
                } else {
                    out.push('"');
                    out.push_str(v);
                    out.push('"');
                }
            }
            out
        }
        Op::Remove { id } => format!("remove {id}"),
        Op::Set { id, key, value } => format!("set {id} {key}={value}"),
        Op::Move { id, place: p } => format!("move {id}{}", place(p)),
        Op::Size { id, size } => format!("size {id} {size}"),
    }
}

// ── Tree surgery on Doc ─────────────────────────────────────────────────────

/// End index (exclusive) of the subtree rooted at `idx` in pre-order.
fn subtree_end(doc: &Doc, idx: usize) -> usize {
    let depth = doc.nodes[idx].depth;
    let mut end = idx + 1;
    while end < doc.nodes.len() && doc.nodes[end].depth > depth {
        end += 1;
    }
    end
}

/// The parent of `idx` (the container holding it), if any.
fn parent_of(doc: &Doc, idx: usize) -> Option<usize> {
    let depth = doc.nodes[idx].depth;
    if depth == 0 {
        return None;
    }
    let mut i = idx;
    while i > 0 {
        i -= 1;
        if doc.nodes[i].depth == depth - 1 {
            return Some(i);
        }
    }
    None
}

/// Remove `idx` and its subtree; remap every `children` index.
fn remove_subtree(doc: &mut Doc, idx: usize) {
    let end = subtree_end(doc, idx);
    let n = end - idx;
    doc.nodes.drain(idx..end);
    for node in &mut doc.nodes {
        node.children.retain(|&c| c < idx || c >= end);
        for c in &mut node.children {
            if *c >= end {
                *c -= n;
            }
        }
    }
}

/// Insert `node` at position `pos` (pre-order) under `parent`, remapping
/// every `children` index at or after `pos`.  `after_child` is the parent's
/// child (pre-insert index) the new node follows; None = first/only child.
fn insert_node(doc: &mut Doc, pos: usize, parent: usize, node: Node, after_child: Option<usize>) {
    for n in &mut doc.nodes {
        for c in &mut n.children {
            if *c >= pos {
                *c += 1;
            }
        }
    }
    doc.nodes.insert(pos, node);
    let slot = match after_child {
        Some(c) => {
            let shifted = if c >= pos { c + 1 } else { c };
            doc.nodes[parent]
                .children
                .iter()
                .position(|&x| x == shifted)
                .map_or(doc.nodes[parent].children.len(), |p| p + 1)
        }
        None => 0,
    };
    let len = doc.nodes[parent].children.len();
    doc.nodes[parent].children.insert(slot.min(len), pos);
}

/// Resolve a placement to (insert position, parent index, depth).
/// `after_child` is the child index (pre-insert) the new node follows.
fn resolve_place(
    doc: &Doc,
    place: &Place,
    kind: Kind,
) -> Result<(usize, usize, u8, Option<usize>), OpError> {
    match place {
        Place::After(id) => {
            let t = doc
                .find(id)
                .ok_or_else(|| OpError::new(0, "bad-place", id))?;
            let parent = parent_of(doc, t).ok_or_else(|| OpError::new(0, "bad-place", id))?;
            Ok((subtree_end(doc, t), parent, doc.nodes[t].depth, Some(t)))
        }
        Place::Before(id) => {
            let t = doc
                .find(id)
                .ok_or_else(|| OpError::new(0, "bad-place", id))?;
            let parent = parent_of(doc, t).ok_or_else(|| OpError::new(0, "bad-place", id))?;
            let prev = doc.nodes[parent]
                .children
                .iter()
                .take_while(|&&c| c != t)
                .last()
                .copied();
            Ok((t, parent, doc.nodes[t].depth, prev))
        }
        Place::In(id) => {
            let t = doc
                .find(id)
                .ok_or_else(|| OpError::new(0, "bad-place", id))?;
            if !doc.nodes[t].kind.is_container() {
                return Err(OpError::new(0, "bad-place", id));
            }
            let last = doc.nodes[t].children.last().copied();
            let pos = last.map_or(t + 1, |c| subtree_end(doc, c));
            Ok((pos, t, doc.nodes[t].depth + 1, last))
        }
        Place::Top => Ok((1, 0, 1, None)),
        Place::Bottom => Ok((doc.nodes.len(), 0, 1, doc.nodes[0].children.last().copied())),
        Place::Default => {
            // A wave after the last wave, a vital-like after the last of its
            // own kind; otherwise bottom of the window (spec section 7).
            let last_same = doc.nodes.iter().rposition(|n| n.kind == kind);
            match last_same {
                Some(t) => {
                    let parent = parent_of(doc, t).unwrap_or(0);
                    Ok((subtree_end(doc, t), parent, doc.nodes[t].depth, Some(t)))
                }
                None => Ok((doc.nodes.len(), 0, 1, doc.nodes[0].children.last().copied())),
            }
        }
    }
}

/// Apply the ops in order.  A failing op is skipped and reported; the rest
/// still apply.  The doc is left consistent (pre-order + children), ready
/// for `ui_markup::render`.
pub fn apply(doc: &mut Doc, ops: &[Op]) -> Vec<OpError> {
    let mut errs = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let mut fix = |mut e: OpError| {
            e.op = i;
            errs.push(e);
        };
        match op {
            Op::Add {
                widget,
                src,
                place,
                attrs,
            } => {
                let mut node = Node {
                    kind: *widget,
                    id: String::new(),
                    text: String::new(),
                    attrs: attrs.clone(),
                    children: Vec::new(),
                    depth: 0,
                    line: 0,
                    explicit_id: false,
                };
                // Predict the derived id for the duplicate check.
                if ui_markup::is_id_kind(*widget) {
                    if let Some(id) = ui_markup::derive_id(&node) {
                        if doc.find(&id).is_some() {
                            fix(OpError::new(i, "duplicate-id", &id));
                            continue;
                        }
                        node.id = id;
                    }
                }
                let _ = src;
                match resolve_place(doc, place, *widget) {
                    Ok((pos, parent, depth, after)) => {
                        node.depth = depth;
                        insert_node(doc, pos, parent, node, after);
                    }
                    Err(e) => fix(e),
                }
            }
            Op::Remove { id } => match doc.find(id) {
                Some(idx) if idx != 0 => remove_subtree(doc, idx),
                _ => fix(OpError::new(i, "no-such-id", id)),
            },
            Op::Set { id, key, value } => match doc.find(id) {
                Some(idx) => {
                    {
                        let node = &mut doc.nodes[idx];
                        match node.attrs.iter_mut().find(|(k, _)| k == key) {
                            Some((_, v)) => *v = value.clone(),
                            None => node.attrs.push((key.clone(), value.clone())),
                        }
                    }
                    // A `src` change re-derives a slug id (never an explicit
                    // one) so `set ecg_ii src=ecg_v5` renames the widget.
                    if key == "src"
                        && !doc.nodes[idx].explicit_id
                        && ui_markup::is_id_kind(doc.nodes[idx].kind)
                    {
                        if let Some(new_id) = ui_markup::derive_id(&doc.nodes[idx]) {
                            let taken = doc
                                .nodes
                                .iter()
                                .enumerate()
                                .any(|(j, n)| j != idx && n.id == new_id);
                            if !taken {
                                doc.nodes[idx].id = new_id;
                            }
                        }
                    }
                }
                None => fix(OpError::new(i, "no-such-id", id)),
            },
            Op::Move { id, place } => {
                let idx = match doc.find(id) {
                    Some(idx) if idx != 0 => idx,
                    _ => {
                        fix(OpError::new(i, "no-such-id", id));
                        continue;
                    }
                };
                // A move relative to itself or its own subtree is nonsense.
                let inside = |target: &str| {
                    doc.find(target)
                        .is_some_and(|t| t >= idx && t < subtree_end(doc, idx))
                };
                let self_ref = match place {
                    Place::After(t) | Place::Before(t) | Place::In(t) => inside(t),
                    _ => false,
                };
                if self_ref {
                    fix(OpError::new(i, "bad-place", id));
                    continue;
                }
                // Resolve against the current doc, then remove and insert.
                // The sibling anchor is REcomputed after the cut: an anchor
                // that was the moved node itself (`move x before y` where x
                // directly precedes y) must not follow the node into the
                // gap (2026-11-05 review).
                let resolved = resolve_place(doc, place, doc.nodes[idx].kind);
                let node = doc.nodes[idx].clone();
                match resolved {
                    Ok((mut pos, parent, depth, _)) => {
                        let end = subtree_end(doc, idx);
                        let n = end - idx;
                        if pos > idx {
                            pos -= n;
                        }
                        let parent = if parent >= end { parent - n } else { parent };
                        remove_subtree(doc, idx);
                        let after = doc.nodes[parent]
                            .children
                            .iter()
                            .copied()
                            .filter(|&c| c < pos)
                            .last();
                        let mut node = node;
                        node.depth = depth;
                        insert_node(doc, pos, parent, node, after);
                    }
                    Err(e) => fix(e),
                }
            }
            Op::Size { id, size } => match doc.find(id) {
                Some(idx) => {
                    let node = &mut doc.nodes[idx];
                    match node.attrs.iter_mut().find(|(k, _)| k == "size") {
                        Some((_, v)) => *v = size.clone(),
                        None => node.attrs.push((String::from("size"), size.clone())),
                    }
                }
                None => fix(OpError::new(i, "no-such-id", id)),
            },
        }
    }
    errs
}
