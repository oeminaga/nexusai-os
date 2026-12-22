//! Agent world model: transition rows + fixed feature layout (2026-12-02).
//!
//! Pure leaf over `world_fact`; host tests in `tests/world_model_tests.rs`,
//! host mirror `tools/world_features.py`, held together by
//! `tests/fixtures/world/features/`.  Plan Task 6 (the dataset for the
//! learned layer and the `NexusWM` training track).
//!
//! ## Transition row (one text line, `W1`)
//!
//! ```text
//! W1 ms=<boot ms> tool=<name> arg=<class> src=<typed|plan> out=<ok|fail|prefail|denied> dur=<ms> | k=v k=v ... | k=v ...
//! ```
//!
//! The first block is the full snapshot before the command, the second only
//! the facts whose value changed after it (lossless given the first).
//! Never stored: the argument TEXT (only its class, [`arg_class`]), `text`
//! facts, anything not in the vocabulary.  Facts are bools, closed symbols
//! and counts only (PHI rule, spec "Safety and privacy").
//!
//! ## Feature layout (shared with the host trainer)
//!
//! In vocabulary order; a parameterised fact expands over its CLOSED
//! parameter list (open parameters such as `bus(*)` are not featurised in
//! v1):
//!
//! | type  | dims                               |
//! |-------|------------------------------------|
//! | bool  | `is_true`, `is_unknown`            |
//! | enum  | one-hot per value, `is_unknown`    |
//! | count | `squash(n)`, `is_unknown`          |
//! | text  | none                               |
//!
//! `squash(n)` = piecewise-linear `log2(1 + n)` (exact at powers of two),
//! integer-defined so the kernel and Python agree bit-for-bit.

use super::world_fact::{FactType, Snapshot, Value, Vocab};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

pub const ROW_TAG: &str = "W1";

/// Argument class: what kind of argument a command had, never what it said.
pub fn arg_class(arg: &str) -> &'static str {
    let a = arg.trim();
    if a.is_empty() {
        "none"
    } else if a
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        "number"
    } else if a.starts_with('/') && !a.contains(char::is_whitespace) {
        "path"
    } else if !a.contains(char::is_whitespace) {
        "word"
    } else {
        "text"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Fail,
    /// Failed while the world check had flagged a known-false precondition.
    PreFail,
    /// Refused before it ran: the autonomy tier does not allow the command
    /// (plan / agent path).  Depends on `agent.autonomy`, so it is learnable.
    Denied,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Fail => "fail",
            Outcome::PreFail => "prefail",
            Outcome::Denied => "denied",
        }
    }
}

fn loggable(v: &Value) -> bool {
    !matches!(v, Value::Text(_))
}

/// Format one transition row.  `tool` must be a registry name (identifier
/// charset), `arg` is the raw argument (only its class is written).
#[allow(clippy::too_many_arguments)]
pub fn format_row(
    ms: u64,
    tool: &str,
    arg: &str,
    plan: bool,
    out: Outcome,
    dur_ms: u32,
    pre: &Snapshot,
    post: &Snapshot,
) -> String {
    let mut s = format!(
        "{ROW_TAG} ms={ms} tool={tool} arg={} src={} out={} dur={dur_ms} |",
        arg_class(arg),
        if plan { "plan" } else { "typed" },
        out.label()
    );
    for f in pre.facts().iter().filter(|f| loggable(&f.value)) {
        s.push(' ');
        s.push_str(&f.key);
        s.push('=');
        f.value.render(&mut s);
    }
    s.push_str(" |");
    for f in post.facts().iter().filter(|f| loggable(&f.value)) {
        if pre.get(&f.key) != Some(&f.value) {
            s.push(' ');
            s.push_str(&f.key);
            s.push('=');
            f.value.render(&mut s);
        }
    }
    s
}

/// Dimension names, in layout order (`<fact>:<slot>`).
pub fn layout(v: &Vocab) -> Vec<String> {
    let mut names = Vec::new();
    for_each_key(v, |key, ty| {
        match ty {
            FactType::Bool => {
                names.push(format!("{key}:true"));
            }
            FactType::Enum(vals) => {
                for val in vals {
                    names.push(format!("{key}:{val}"));
                }
            }
            FactType::Count => names.push(format!("{key}:log2p1")),
            FactType::Text => return,
        }
        names.push(format!("{key}:unknown"));
    });
    names
}

fn for_each_key(v: &Vocab, mut f: impl FnMut(&str, &FactType)) {
    for d in &v.defs {
        match &d.param {
            None => f(&d.prefix, &d.ty),
            Some(list) => {
                for p in list {
                    let key = format!("{}({p}){}", d.prefix, d.suffix);
                    f(&key, &d.ty);
                }
            }
        }
    }
}

/// Piecewise-linear `log2(1 + n)`: exact at powers of two, linear between.
pub fn squash(n: u32) -> f32 {
    let v = u64::from(n) + 1;
    let e = 63 - v.leading_zeros(); // floor(log2 v)
    let base = 1u64 << e;
    e as f32 + (v - base) as f32 / base as f32
}

/// Encode `snap` into `out` (cleared first) following [`layout`].  A fact
/// absent from the snapshot encodes as unknown.
pub fn encode(v: &Vocab, snap: &Snapshot, out: &mut Vec<f32>) {
    out.clear();
    for_each_key(v, |key, ty| {
        let val = snap.get(key).cloned().unwrap_or(Value::Unknown);
        let unknown = matches!(val, Value::Unknown);
        match ty {
            FactType::Bool => out.push(f32::from(u8::from(val == Value::Bool(true)))),
            FactType::Enum(vals) => {
                for e in vals {
                    out.push(f32::from(u8::from(matches!(&val, Value::Sym(s) if s == e))));
                }
            }
            FactType::Count => out.push(match val {
                Value::Count(n) => squash(n),
                _ => 0.0,
            }),
            FactType::Text => return,
        }
        out.push(f32::from(u8::from(unknown)));
    });
}

/// Fixture form of an encoding: one `name value` line per dimension, value
/// printed with 6 decimals (what the Python mirror compares against).
pub fn render_encoding(v: &Vocab, snap: &Snapshot) -> String {
    let names = layout(v);
    let mut vec = Vec::new();
    encode(v, snap, &mut vec);
    let mut s = String::new();
    for (n, x) in names.iter().zip(vec.iter()) {
        let _ = writeln!(s, "{n} {x:.6}");
    }
    s
}
