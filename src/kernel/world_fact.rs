//! Agent world model: fact vocabulary + bounded snapshot (2026-12-02).
//!
//! Pure leaf: `alloc` + `json_lite`; the host test crate
//! `tests/world_model_tests.rs` mounts it.  Spec
//! `docs/superpowers/specs/2026-12-01-agent-world-model-design.md`, plan
//! `docs/superpowers/plans/2026-12-01-agent-world-model.md` Task 1.
//!
//! The vocabulary is DATA (`.agents/nexusai/world/facts.json`), never Rust
//! literals (AGENTS.md: prompts/tools/knowledge are data).  This module only
//! parses, validates and renders.
//!
//! PHI rule: a fact value is a bool, a symbol from a closed set, a count, or
//! a short `text` the vocabulary declares.  Vitals appear only as SOURCE
//! facts (`vitals.source(bed1,spo2)=sensor-unverified`), never as numbers —
//! the vocabulary may not declare a `count` or `text` fact under `vitals.`
//! (refused at load, `WF09`).
//!
//! Canonical form: one `key=value` per line, sorted by key — the same text
//! the planner prompt, `agent world show` and the audit hash use.

use super::json_lite::{self, Value as Json};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Hard ceilings; `facts.json` `limits` may only lower them.
pub const MAX_FACTS: usize = 256;
pub const MAX_KEY_BYTES: usize = 48;
pub const MAX_VALUE_BYTES: usize = 32;

/// Stable refusal codes (`WF01`..).  Wire/log contract: never renumber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VocabError {
    BadJson,
    BadVersion,
    BadLimits,
    BadFact(usize),
    BadKey(usize),
    BadType(usize),
    BadEnum(usize),
    Duplicate(usize),
    VitalsNotSource(usize),
    TooMany,
}

impl VocabError {
    pub fn code(self) -> &'static str {
        match self {
            VocabError::BadJson => "WF01",
            VocabError::BadVersion => "WF02",
            VocabError::BadLimits => "WF03",
            VocabError::BadFact(_) => "WF04",
            VocabError::BadKey(_) => "WF05",
            VocabError::BadType(_) => "WF06",
            VocabError::BadEnum(_) => "WF07",
            VocabError::Duplicate(_) => "WF08",
            VocabError::VitalsNotSource(_) => "WF09",
            VocabError::TooMany => "WF10",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactType {
    Bool,
    Enum(Vec<String>),
    Count,
    Text,
}

/// One vocabulary entry.  `prefix` / `suffix` split a parameterised key
/// `prefix(*)suffix`; an unparameterised key has `param == None` and the
/// whole name in `prefix`.
#[derive(Clone, Debug)]
pub struct FactDef {
    pub prefix: String,
    pub suffix: String,
    /// `None` = no parameter; `Some(empty)` = any parameter matching
    /// [`param_ok`]; `Some(list)` = closed set.
    pub param: Option<Vec<String>>,
    pub ty: FactType,
    pub desc: String,
}

#[derive(Clone, Debug)]
pub struct Vocab {
    pub defs: Vec<FactDef>,
    pub max_facts: usize,
    pub key_bytes: usize,
    pub value_bytes: usize,
    /// Window for `eventually` effects (plan Task 5).
    pub eventual_window_ms: u32,
    /// Planner prompt header line for the World section (plan Task 10);
    /// data, so the wording is editable like every other prompt text.
    /// Empty = the section is never rendered.
    pub prompt_header: String,
}

/// A fact value.  `Unknown` = status source busy (`try_lock` failed),
/// feature compiled out, or no builder yet — never a failure by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Bool(bool),
    Sym(String),
    Count(u32),
    Text(String),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetError {
    NoSuchFact,
    WrongType,
    NotInEnum,
    BadParam,
    TooLong,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub key: String,
    pub value: Value,
}

/// Bounded, key-sorted snapshot.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    facts: Vec<Fact>,
    truncated: bool,
}

/// Lower-case identifier: `[a-z0-9_]`, starts with a letter.
fn ident_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Dotted name of identifiers.
fn dotted_ok(s: &str) -> bool {
    !s.is_empty() && s.split('.').all(ident_ok)
}

/// A parameter value: `[a-z0-9_,-]`, 1..=24 bytes (bed ids, signal ids,
/// bus names).  No spaces, `=`, `(`, `)` — keeps the canonical form
/// unambiguous.
pub fn param_ok(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && s.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b',' || c == b'-'
        })
}

/// Symbol / text value: printable ASCII, no `=`, no whitespace.
fn sym_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_graphic() && c != b'=')
}

fn split_key_pattern(pat: &str) -> Option<(String, String, bool)> {
    match pat.find("(*)") {
        None => dotted_ok(pat).then(|| (pat.to_string(), String::new(), false)),
        Some(i) => {
            let (pre, rest) = (&pat[..i], &pat[i + 3..]);
            let suf_ok = rest.is_empty() || (rest.starts_with('.') && dotted_ok(&rest[1..]));
            (dotted_ok(pre) && suf_ok).then(|| (pre.to_string(), rest.to_string(), true))
        }
    }
}

impl Vocab {
    pub fn parse(json: &str) -> Result<Vocab, VocabError> {
        let root = json_lite::parse(json).map_err(|_| VocabError::BadJson)?;
        if root.get("version").and_then(Json::as_f32) != Some(1.0) {
            return Err(VocabError::BadVersion);
        }
        let lim = |k: &str, ceil: usize| -> Result<usize, VocabError> {
            match root.get("limits").and_then(|l| l.get(k)) {
                None => Ok(ceil),
                Some(v) => {
                    let n = v.as_f32().ok_or(VocabError::BadLimits)?;
                    if n < 1.0 || n > ceil as f32 || n != (n as u32) as f32 {
                        return Err(VocabError::BadLimits);
                    }
                    Ok(n as usize)
                }
            }
        };
        let max_facts = lim("max_facts", MAX_FACTS)?;
        let key_bytes = lim("key_bytes", MAX_KEY_BYTES)?;
        let value_bytes = lim("value_bytes", MAX_VALUE_BYTES)?;
        let eventual_window_ms = match root.get("eventual_window_ms") {
            None => 10_000,
            Some(v) => {
                let n = v.as_f32().ok_or(VocabError::BadLimits)?;
                if !(1.0..=600_000.0).contains(&n) || n != (n as u32) as f32 {
                    return Err(VocabError::BadLimits);
                }
                n as u32
            }
        };
        let prompt_header = match root.get("prompt_header") {
            None => String::new(),
            Some(h) => {
                let h = h.as_str().ok_or(VocabError::BadFact(usize::MAX))?;
                if h.len() > 160 || h.contains('\n') {
                    return Err(VocabError::BadFact(usize::MAX));
                }
                h.to_string()
            }
        };
        let arr = root
            .get("facts")
            .and_then(Json::as_arr)
            .ok_or(VocabError::BadJson)?;
        if arr.len() > max_facts {
            return Err(VocabError::TooMany);
        }
        let mut defs: Vec<FactDef> = Vec::with_capacity(arr.len());
        for (i, f) in arr.iter().enumerate() {
            let pat = f
                .get("key")
                .and_then(Json::as_str)
                .ok_or(VocabError::BadFact(i))?;
            if pat.len() > key_bytes {
                return Err(VocabError::BadKey(i));
            }
            let (prefix, suffix, has_param) =
                split_key_pattern(pat).ok_or(VocabError::BadKey(i))?;
            let param = if has_param {
                match f.get("params") {
                    None => Some(Vec::new()),
                    Some(p) => {
                        let list = p.str_array().ok_or(VocabError::BadKey(i))?;
                        if list.is_empty() || !list.iter().all(|s| param_ok(s)) {
                            return Err(VocabError::BadKey(i));
                        }
                        Some(list)
                    }
                }
            } else {
                if f.get("params").is_some() {
                    return Err(VocabError::BadKey(i));
                }
                None
            };
            let ty = match f.get("type").and_then(Json::as_str) {
                Some("bool") => FactType::Bool,
                Some("count") => FactType::Count,
                Some("text") => FactType::Text,
                Some("enum") => {
                    let vals = f
                        .get("values")
                        .and_then(Json::str_array)
                        .ok_or(VocabError::BadEnum(i))?;
                    let mut seen: Vec<&str> = Vec::new();
                    for v in &vals {
                        if !sym_ok(v, value_bytes) || v == "unknown" || seen.contains(&v.as_str()) {
                            return Err(VocabError::BadEnum(i));
                        }
                        seen.push(v);
                    }
                    if vals.len() < 2 {
                        return Err(VocabError::BadEnum(i));
                    }
                    FactType::Enum(vals)
                }
                _ => return Err(VocabError::BadType(i)),
            };
            if (prefix == "vitals" || prefix.starts_with("vitals."))
                && matches!(ty, FactType::Count | FactType::Text)
            {
                return Err(VocabError::VitalsNotSource(i));
            }
            let desc = f
                .get("desc")
                .and_then(Json::as_str)
                .filter(|d| !d.is_empty())
                .ok_or(VocabError::BadFact(i))?
                .to_string();
            if defs
                .iter()
                .any(|d| d.prefix == prefix && d.suffix == suffix)
            {
                return Err(VocabError::Duplicate(i));
            }
            defs.push(FactDef {
                prefix,
                suffix,
                param,
                ty,
                desc,
            });
        }
        Ok(Vocab {
            defs,
            max_facts,
            key_bytes,
            value_bytes,
            eventual_window_ms,
            prompt_header,
        })
    }

    /// Resolve a concrete key (`llm.slot(primary).loaded`) to its definition.
    pub fn lookup(&self, key: &str) -> Option<&FactDef> {
        self.lookup_param(key).map(|(d, _)| d)
    }

    fn lookup_param<'k>(&self, key: &'k str) -> Option<(&FactDef, Option<&'k str>)> {
        for d in &self.defs {
            match &d.param {
                None => {
                    if key == d.prefix {
                        return Some((d, None));
                    }
                }
                Some(list) => {
                    let Some(rest) = key
                        .strip_prefix(d.prefix.as_str())
                        .and_then(|r| r.strip_prefix('('))
                    else {
                        continue;
                    };
                    let Some(close) = rest.find(')') else {
                        continue;
                    };
                    if &rest[close + 1..] != d.suffix.as_str() {
                        continue;
                    }
                    let p = &rest[..close];
                    if !param_ok(p) || (!list.is_empty() && !list.iter().any(|x| x == p)) {
                        return None;
                    }
                    return Some((d, Some(p)));
                }
            }
        }
        None
    }

    /// Type-check a value against the key's definition.
    pub fn check(&self, key: &str, value: &Value) -> Result<(), SetError> {
        if key.len() > self.key_bytes {
            return Err(SetError::TooLong);
        }
        let Some((def, _)) = self.lookup_param(key) else {
            // Distinguish a bad parameter on a known pattern from no fact.
            return Err(
                if self.defs.iter().any(|d| {
                    d.param.is_some() && key.starts_with(d.prefix.as_str()) && key.contains('(')
                }) {
                    SetError::BadParam
                } else {
                    SetError::NoSuchFact
                },
            );
        };
        match (&def.ty, value) {
            (_, Value::Unknown) => Ok(()),
            (FactType::Bool, Value::Bool(_)) | (FactType::Count, Value::Count(_)) => Ok(()),
            (FactType::Enum(vals), Value::Sym(s)) => {
                if vals.iter().any(|v| v == s) {
                    Ok(())
                } else {
                    Err(SetError::NotInEnum)
                }
            }
            (FactType::Text, Value::Text(s)) => {
                if sym_ok(s, self.value_bytes) && s != "unknown" {
                    Ok(())
                } else {
                    Err(SetError::TooLong)
                }
            }
            _ => Err(SetError::WrongType),
        }
    }

    /// Parse a canonical value string for `key` (`true`, `up`, `42`,
    /// `unknown`).
    pub fn parse_value(&self, key: &str, s: &str) -> Result<Value, SetError> {
        let def = self.lookup(key).ok_or(SetError::NoSuchFact)?;
        if s == "unknown" {
            return Ok(Value::Unknown);
        }
        let v = match &def.ty {
            FactType::Bool => match s {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err(SetError::WrongType),
            },
            FactType::Count => Value::Count(s.parse::<u32>().map_err(|_| SetError::WrongType)?),
            FactType::Enum(_) => Value::Sym(s.to_string()),
            FactType::Text => Value::Text(s.to_string()),
        };
        self.check(key, &v)?;
        Ok(v)
    }
}

impl Value {
    pub fn render(&self, out: &mut String) {
        use core::fmt::Write;
        match self {
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Sym(s) | Value::Text(s) => out.push_str(s),
            Value::Count(n) => {
                let _ = write!(out, "{n}");
            }
            Value::Unknown => out.push_str("unknown"),
        }
    }
}

/// Reserved key marking a truncated snapshot.  Not in the vocabulary.
pub const TRUNCATED_KEY: &str = "world.truncated";

impl Snapshot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.facts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.facts
            .binary_search_by(|f| f.key.as_str().cmp(key))
            .ok()
            .map(|i| &self.facts[i].value)
    }

    /// Insert or replace.  Validated against the vocabulary; past
    /// `vocab.max_facts` the fact is dropped and the snapshot marked
    /// truncated (Ok — truncation is reported, not an error).
    pub fn set(&mut self, vocab: &Vocab, key: &str, value: Value) -> Result<(), SetError> {
        vocab.check(key, &value)?;
        match self.facts.binary_search_by(|f| f.key.as_str().cmp(key)) {
            Ok(i) => self.facts[i].value = value,
            Err(i) => {
                if self.facts.len() >= vocab.max_facts {
                    self.truncated = true;
                    return Ok(());
                }
                self.facts.insert(
                    i,
                    Fact {
                        key: key.to_string(),
                        value,
                    },
                );
            }
        }
        Ok(())
    }

    /// One `key=value` per line, sorted; `world.truncated=true` appended
    /// (sorted in) when truncated.
    pub fn canonical(&self, out: &mut String) {
        let mut trunc_done = !self.truncated;
        for f in &self.facts {
            if !trunc_done && f.key.as_str() > TRUNCATED_KEY {
                out.push_str(TRUNCATED_KEY);
                out.push_str("=true\n");
                trunc_done = true;
            }
            out.push_str(&f.key);
            out.push('=');
            f.value.render(out);
            out.push('\n');
        }
        if !trunc_done {
            out.push_str(TRUNCATED_KEY);
            out.push_str("=true\n");
        }
    }

    /// Inverse of [`Snapshot::canonical`].  Strict: unknown keys, bad
    /// values, unsorted or duplicate lines are refused.
    pub fn parse_canonical(vocab: &Vocab, text: &str) -> Result<Snapshot, SetError> {
        let mut s = Snapshot::new();
        let mut last: Option<&str> = None;
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let (k, v) = line.split_once('=').ok_or(SetError::WrongType)?;
            if let Some(p) = last {
                if k <= p {
                    return Err(SetError::WrongType);
                }
            }
            last = Some(k);
            if k == TRUNCATED_KEY {
                if v != "true" {
                    return Err(SetError::WrongType);
                }
                s.truncated = true;
                continue;
            }
            let val = vocab.parse_value(k, v)?;
            if s.facts.len() >= vocab.max_facts {
                return Err(SetError::TooLong);
            }
            s.facts.push(Fact {
                key: k.to_string(),
                value: val,
            });
        }
        Ok(s)
    }
}
