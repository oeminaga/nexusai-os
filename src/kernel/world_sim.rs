//! Agent world model: STRIPS-style plan simulation (2026-12-02).
//!
//! Pure leaf over `world_fact`; host tests in `tests/world_model_tests.rs`.
//! Plan `docs/superpowers/plans/2026-12-01-agent-world-model.md` Task 2.
//!
//! A tool's model is a list of preconditions and effects (manifest DATA,
//! Task 3).  `simulate` walks plan steps in DAG order over a copy of the
//! snapshot, the plan-validation pattern VAL uses for PDDL plans:
//!
//! * a precondition on a KNOWN fact that is false  -> `Fail`
//! * a precondition that reads `unknown`           -> `Unchecked` (never a
//!   failure: the status source was busy or absent)
//! * a step whose tool declares nothing            -> `NoModel`
//! * a precondition met only through an earlier step's `eventually` effect
//!   -> `OkPending` (satisfied for simulation; Task 5 checks it in time)
//!
//! After a `Fail`, the step's effect keys become `unknown`: the real step
//! will probably not do what it declares, so later steps get `Unchecked`
//! rather than a confident verdict built on a guess.
//!
//! `applicable` is the preemptive-shield view (Alshiekh et al. 2018): which
//! tools may run in a given state.  Verdicts are advisory unless the
//! operator turns enforcement on; only `Fail` may ever block.

use super::world_fact::{SetError, Snapshot, Value, Vocab};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Ge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cond {
    pub key: String,
    pub op: Op,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectKind {
    Set(Value),
    /// bool -> false; any other type -> unknown.
    Clear,
    /// count += n (saturating); unknown stays unknown.
    Incr(u32),
    /// The step may change the fact, depending on its argument or on what it
    /// finds: unknown afterwards.
    Touch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Now,
    Eventually,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effect {
    pub key: String,
    pub kind: EffectKind,
    pub when: When,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolModel {
    pub pre: Vec<Cond>,
    pub eff: Vec<Effect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepVerdict {
    Ok,
    OkPending,
    Fail {
        cond: usize,
        now: Value,
    },
    Unchecked {
        cond: usize,
    },
    NoModel,
    /// The autonomy level does not allow the step (2026-12-24).  This is the
    /// tier rule itself, not an estimate.
    Denied,
}

impl StepVerdict {
    pub fn blocks_when_enforced(&self) -> bool {
        matches!(self, StepVerdict::Fail { .. } | StepVerdict::Denied)
    }

    /// One letter per verdict for the log row of a check.
    pub fn letter(&self) -> char {
        match self {
            StepVerdict::Ok => 'k',
            StepVerdict::OkPending => 'p',
            StepVerdict::Fail { .. } => 'f',
            StepVerdict::Unchecked { .. } => 'u',
            StepVerdict::NoModel => 'n',
            StepVerdict::Denied => 'd',
        }
    }
}

/// Condition text: `<key> <op> <value>` with op `=`, `!=` or `>=`
/// (`>=` only on count facts).  Validated against the vocabulary.
pub fn parse_cond(vocab: &Vocab, s: &str) -> Result<Cond, SetError> {
    let mut it = s.split_whitespace();
    let (Some(k), Some(o), Some(v), None) = (it.next(), it.next(), it.next(), it.next()) else {
        return Err(SetError::WrongType);
    };
    let op = match o {
        "=" => Op::Eq,
        "!=" => Op::Ne,
        ">=" => Op::Ge,
        _ => return Err(SetError::WrongType),
    };
    if v == "unknown" {
        return Err(SetError::WrongType);
    }
    let value = vocab.parse_value(k, v)?;
    if op == Op::Ge && !matches!(value, Value::Count(_)) {
        return Err(SetError::WrongType);
    }
    Ok(Cond {
        key: k.to_string(),
        op,
        value,
    })
}

/// Effect text: `set <key> = <value>`, `clear <key>`, `incr <key> <n>`,
/// `touch <key>`;
/// `when` is passed separately (manifest field).
pub fn parse_effect(vocab: &Vocab, s: &str, when: When) -> Result<Effect, SetError> {
    let mut it = s.split_whitespace();
    let verb = it.next().ok_or(SetError::WrongType)?;
    let key = it.next().ok_or(SetError::WrongType)?;
    vocab.lookup(key).ok_or(SetError::NoSuchFact)?;
    let rest: Vec<&str> = it.collect();
    let kind = match (verb, rest.as_slice()) {
        ("set", ["=", v]) if *v != "unknown" => EffectKind::Set(vocab.parse_value(key, v)?),
        ("clear", []) => EffectKind::Clear,
        ("touch", []) => EffectKind::Touch,
        ("incr", [n]) => {
            let n: u32 = n.parse().map_err(|_| SetError::WrongType)?;
            vocab.check(key, &Value::Count(0))?;
            EffectKind::Incr(n)
        }
        _ => return Err(SetError::WrongType),
    };
    Ok(Effect {
        key: key.to_string(),
        kind,
        when,
    })
}

enum Truth {
    True,
    False,
    Unknown,
}

fn truth_of(c: &Cond, v: Option<&Value>) -> Truth {
    match v {
        None | Some(Value::Unknown) => Truth::Unknown,
        Some(v) => {
            let t = match c.op {
                Op::Eq => *v == c.value,
                Op::Ne => *v != c.value,
                Op::Ge => match (v, &c.value) {
                    (Value::Count(a), Value::Count(b)) => a >= b,
                    _ => return Truth::Unknown,
                },
            };
            if t {
                Truth::True
            } else {
                Truth::False
            }
        }
    }
}

/// Apply one effect to `snap` (shared with `world_diff`).
pub fn apply(snap: &mut Snapshot, vocab: &Vocab, e: &Effect) {
    let new = match &e.kind {
        EffectKind::Set(v) => v.clone(),
        EffectKind::Clear => match vocab.check(&e.key, &Value::Bool(false)) {
            Ok(()) => Value::Bool(false),
            Err(_) => Value::Unknown,
        },
        EffectKind::Incr(n) => match snap.get(&e.key) {
            Some(Value::Count(c)) => Value::Count(c.saturating_add(*n)),
            _ => Value::Unknown,
        },
        EffectKind::Touch => Value::Unknown,
    };
    // Validated at parse time; a full snapshot only marks truncation.
    let _ = snap.set(vocab, &e.key, new);
}

/// Judge one step against `snap` without changing it.
fn judge(snap: &Snapshot, pending: &[String], m: &ToolModel) -> StepVerdict {
    let mut unchecked = None;
    let mut relies_pending = false;
    for (i, c) in m.pre.iter().enumerate() {
        match truth_of(c, snap.get(&c.key)) {
            Truth::True => {
                if pending.contains(&c.key) {
                    relies_pending = true;
                }
            }
            Truth::False => {
                return StepVerdict::Fail {
                    cond: i,
                    now: snap.get(&c.key).cloned().unwrap_or(Value::Unknown),
                }
            }
            Truth::Unknown => {
                if unchecked.is_none() {
                    unchecked = Some(i);
                }
            }
        }
    }
    match (unchecked, relies_pending) {
        (Some(cond), _) => StepVerdict::Unchecked { cond },
        (None, true) => StepVerdict::OkPending,
        (None, false) => StepVerdict::Ok,
    }
}

/// Simulate `steps` (DAG order; `None` = tool without a model) from `snap`.
pub fn simulate(snap: &Snapshot, vocab: &Vocab, steps: &[Option<&ToolModel>]) -> Vec<StepVerdict> {
    simulate_gated(snap, vocab, steps, &[])
}

/// [`simulate`] with the autonomy rule: `denied[i]` = step `i` will be
/// refused before it runs.  Such a step changes nothing, so later steps are
/// judged against the state without its effects.
pub fn simulate_gated(
    snap: &Snapshot,
    vocab: &Vocab,
    steps: &[Option<&ToolModel>],
    denied: &[bool],
) -> Vec<StepVerdict> {
    let mut s = snap.clone();
    let mut pending: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        if denied.get(i) == Some(&true) {
            out.push(StepVerdict::Denied);
            continue;
        }
        let Some(m) = step else {
            out.push(StepVerdict::NoModel);
            continue;
        };
        let v = judge(&s, &pending, m);
        let failed = matches!(v, StepVerdict::Fail { .. });
        for e in &m.eff {
            if failed {
                let _ = s.set(vocab, &e.key, Value::Unknown);
                pending.retain(|k| *k != e.key);
                continue;
            }
            apply(&mut s, vocab, e);
            pending.retain(|k| *k != e.key);
            if e.when == When::Eventually {
                pending.push(e.key.clone());
            }
        }
        out.push(v);
    }
    out
}

/// Preemptive shield: for each tool, may it run in `snap`?  `Unchecked` and
/// `NoModel` are allowed (only a known-false precondition forbids).
pub fn applicable(snap: &Snapshot, tools: &[Option<&ToolModel>]) -> Vec<bool> {
    tools
        .iter()
        .map(|t| match t {
            None => true,
            Some(m) => !judge(snap, &[], m).blocks_when_enforced(),
        })
        .collect()
}

/// Stable codes for a tool model that does not fit the vocabulary
/// (`WM01`..; `WM07` is reserved for the offline SAM consistency lint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WmError {
    /// Precondition syntax or value type wrong.
    BadCond(usize),
    /// Precondition or effect names a fact the vocabulary lacks.
    UnknownFact(usize),
    /// Effect syntax or value type wrong.
    BadEffect(usize),
    /// More than `MAX_ENTRIES` preconditions or effects.
    TooMany,
    /// Two effects on one fact (order would be ambiguous).
    DupEffect(usize),
}

impl WmError {
    pub fn code(self) -> &'static str {
        match self {
            WmError::BadCond(_) => "WM01",
            WmError::UnknownFact(_) => "WM02",
            WmError::BadEffect(_) => "WM03",
            WmError::TooMany => "WM04",
            WmError::DupEffect(_) => "WM05",
        }
    }
}

/// Mirrors `agent_manifest::WORLD_MAX_ENTRIES`.
pub const MAX_ENTRIES: usize = 8;

/// Build a tool's model from its manifest text.  Unknown facts are
/// reported as `WM02` (distinct from a syntax error) so a vocabulary that
/// lags a manifest is easy to spot.
pub fn tool_model(vocab: &Vocab, pre: &[&str], eff: &[(&str, bool)]) -> Result<ToolModel, WmError> {
    if pre.len() > MAX_ENTRIES || eff.len() > MAX_ENTRIES {
        return Err(WmError::TooMany);
    }
    let mut m = ToolModel::default();
    for (i, c) in pre.iter().enumerate() {
        m.pre.push(parse_cond(vocab, c).map_err(|e| match e {
            SetError::NoSuchFact | SetError::BadParam => WmError::UnknownFact(i),
            _ => WmError::BadCond(i),
        })?);
    }
    for (i, (e, eventually)) in eff.iter().enumerate() {
        let when = if *eventually {
            When::Eventually
        } else {
            When::Now
        };
        let parsed = parse_effect(vocab, e, when).map_err(|err| match err {
            SetError::NoSuchFact | SetError::BadParam => WmError::UnknownFact(i),
            _ => WmError::BadEffect(i),
        })?;
        if m.eff.iter().any(|x| x.key == parsed.key) {
            return Err(WmError::DupEffect(i));
        }
        m.eff.push(parsed);
    }
    Ok(m)
}
