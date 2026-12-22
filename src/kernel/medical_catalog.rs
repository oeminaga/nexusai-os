//! Medical signal catalog parser (2026-11-04, medical GUI phase 1, Task 2).
//!
//! Parses `.agents/nexusai/medical/signals.json` (data, never Rust literals -
//! AGENTS.md) into typed signals.  Pure leaf: `alloc` + `json_lite` only, so
//! the host test crate `tests/medical_gui_tests.rs` mounts the REAL module.
//!
//! Mirrors `_validate_medical`/`_validate_signal` in
//! `tools/build_agentic_bundle.py` check for check: the host packer rejects a
//! bad file at image build, this parser rejects it again on device (a file
//! can also arrive through the audited registry write path), and the error
//! codes are the stable contract between the two.
//!
//! Fixed point: every numeric value, range bound and limit is stored x10
//! (`36.8` -> `368`, round half away from zero) so the signal bus and the
//! simulator stay integer-only; `digits` says how the value prints.  The
//! JSON reader (`json_lite`) carries numbers as f32, which is exact enough
//! for one decimal on clinical magnitudes (|v| < 100000).
//!
//! Every shipped limit is a placeholder awaiting clinical sign-off, so an
//! entry without `"placeholder": true` is rejected (IEC 62304 / ISO 14971:
//! no unreviewed alarm limits may look authoritative).
#![allow(dead_code)]

use super::json_lite::{self, Value};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Colour tokens the packer allows (`colors` in the agentic schema).
const COLORS: [&str; 10] = [
    "ecg", "spo2", "art", "pap", "cvp", "co2", "resp", "temp", "eeg", "gray",
];

/// Quiet-period default when an entry has no `stale_ms`: a value older than
/// this renders `---` + `NO SIGNAL`, never the last number.
pub const DEFAULT_STALE_MS: u32 = 3000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalKind {
    Numeric,
    Group,
    Wave,
    /// Categorical (phase 3, 2026-11-05): a numeric code on the bus plus a
    /// `map` of code → label (`vent_mode`, `sleep_stage`, posture, `pump_state`).
    State,
    /// A point-of-care style results table (phase 3): rows of
    /// (analyte, value, flag), published whole.  Never live — each row
    /// carries its sample time in the value cell when relevant.
    Table,
    /// A grayscale frame (phase 4): ultrasound B-mode, a photo, a DICOM
    /// still.  The bus holds the latest frame plus a small cine ring.
    Frame,
}

/// Ordered low < med < high (the alarm bar sorts by it, 2026-11-04 Task 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Prio {
    Low,
    Med,
    High,
}

/// One alarm limit, values x10.  `part` (controller ruling 3, 2026-11-04)
/// names the group member it applies to (nibp `sys` vs `map`); `None` for
/// numeric signals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limit {
    pub lo: Option<i32>,
    pub hi: Option<i32>,
    pub prio: Prio,
    pub part: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub id: String,
    pub kind: SignalKind,
    pub unit: String,
    pub label: String,
    pub color: String,
    /// Waves only (0 otherwise).
    pub rate_hz: u16,
    /// Display range x10 (waves; (0, 0) when absent).
    pub range: (i32, i32),
    /// Numeric signals only (0 otherwise).
    pub digits: u8,
    /// Group signals only.
    pub parts: Vec<String>,
    /// State signals only: code → label map (`{"0": "VC", "1": "PC"}`).
    pub map: Vec<(i32, String)>,
    pub stale_ms: u32,
    /// Intermittent measurements only (NIBP): seconds between automatic
    /// readings, 0 = none given (2026-11-04, phase 2a Task 4: the cycle is
    /// catalog data, not a literal in the simulator).
    pub cycle_s: u32,
    /// Display-unit class (`pressure`, `co2`, `temperature`, `glucose`) or
    /// `None` = never converted.  The conversion table is data
    /// (`units.json`, `medical_units.rs`); the catalog stores only the tag
    /// and `Units::parse` checks it against the signal's base unit
    /// (settings design 2026-11-06).
    pub quantity: Option<String>,
    pub limits: Vec<Limit>,
    pub placeholder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogError {
    pub code: &'static str,
    pub detail: String,
}

/// The clinical sign-off record of a catalog (who reviewed what, when).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signoff {
    pub signer: String,
    pub date: String,
    pub scope: String,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub signals: Vec<Signal>,
    pub signoff: Option<Signoff>,
}

fn parse_signoff(v: &Value) -> Result<Signoff, CatalogError> {
    let bad = |d: &str| err("bad-signoff", d.to_string());
    let Some(o) = v.as_obj() else {
        return bad("signoff must be an object");
    };
    if o.len() != 3 {
        return bad("signoff must be exactly {signer, date, scope}");
    }
    let text = |k: &str, max: usize| {
        v.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
            .map(ToString::to_string)
    };
    let (Some(signer), Some(date), Some(scope)) =
        (text("signer", 80), text("date", 10), text("scope", 200))
    else {
        return bad("signoff signer/date/scope must be short non-empty text");
    };
    let b = date.as_bytes();
    let shape = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        });
    if !shape {
        return bad("signoff date must be YYYY-MM-DD");
    }
    Ok(Signoff {
        signer,
        date,
        scope,
    })
}

fn err<T>(code: &'static str, detail: impl Into<String>) -> Result<T, CatalogError> {
    Err(CatalogError {
        code,
        detail: detail.into(),
    })
}

/// `^[a-z][a-z0-9_]{0,23}$` (the packer's `signal_id_pattern`).
pub(crate) fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Decimal JSON number -> x10 fixed point, half away from zero.  The cast
/// truncates toward zero, so adding +-0.5 first gives the rounding.
fn fx10(x: f32) -> i32 {
    let s = x * 10.0;
    (if s >= 0.0 { s + 0.5 } else { s - 0.5 }) as i32
}

fn num(v: &Value) -> Option<f32> {
    match v {
        Value::Num(n) => Some(*n),
        _ => None,
    }
}

/// A JSON number that is a whole number (Python `int(x) == x`).
pub(crate) fn int(v: &Value) -> Option<i64> {
    let n = num(v)?;
    let t = n as i64;
    (t as f32 == n).then_some(t)
}

impl Catalog {
    pub fn parse(json: &[u8]) -> Result<Catalog, CatalogError> {
        let text = core::str::from_utf8(json).map_err(|_| CatalogError {
            code: "bad-json",
            detail: "not UTF-8".to_string(),
        })?;
        let doc = json_lite::parse(text).map_err(|e| CatalogError {
            code: "bad-json",
            detail: alloc::format!("{e:?}"),
        })?;
        let signoff = match doc.as_obj() {
            Some(o) if o.len() == 2 && doc.get("signoff").is_none() => None,
            Some(o) if o.len() == 3 && doc.get("signoff").is_some() => {
                Some(parse_signoff(doc.get("signoff").unwrap_or(&doc))?)
            }
            _ => {
                return err(
                    "bad-json",
                    "must be {\"version\": 1, \"signals\": [...]} plus an optional \"signoff\"",
                )
            }
        };
        if doc.get("version").and_then(int) != Some(1) {
            return err("bad-json", "version must be 1");
        }
        let list = match doc.get("signals").and_then(Value::as_arr) {
            Some(l) => l,
            None => return err("bad-json", "signals must be a list"),
        };
        let mut signals: Vec<Signal> = Vec::with_capacity(list.len());
        for v in list {
            let s = parse_signal(v)?;
            if !s.placeholder && signoff.is_none() {
                return err(
                    "unsigned-limits",
                    alloc::format!("{}: reviewed limits need a catalog signoff record", s.id),
                );
            }
            if signals.iter().any(|o| o.id == s.id) {
                return err(
                    "duplicate-id",
                    alloc::format!("duplicate signal id {:?}", s.id),
                );
            }
            signals.push(s);
        }
        Ok(Catalog { signals, signoff })
    }

    pub fn get(&self, id: &str) -> Option<&Signal> {
        self.signals.iter().find(|s| s.id == id)
    }
}

fn parse_signal(v: &Value) -> Result<Signal, CatalogError> {
    let obj = match v.as_obj() {
        Some(o) => o,
        None => return err("bad-json", "signal entry must be an object"),
    };
    let id = match v.get("id").and_then(Value::as_str) {
        Some(s) if valid_id(s) => s.to_string(),
        _ => return err("bad-id", "signal id must match ^[a-z][a-z0-9_]{0,23}$"),
    };
    let kind = match v.get("kind").and_then(Value::as_str) {
        Some("numeric") => SignalKind::Numeric,
        Some("group") => SignalKind::Group,
        Some("wave") => SignalKind::Wave,
        Some("state") => SignalKind::State,
        Some("table") => SignalKind::Table,
        Some("frame") => SignalKind::Frame,
        _ => {
            return err(
                "bad-kind",
                alloc::format!("{id}: kind must be numeric|group|wave|state|table|frame"),
            )
        }
    };
    // unit may be "" (BIS is a dimensionless index); label may not.
    let unit = match v.get("unit").and_then(Value::as_str) {
        Some(s) => s.to_string(),
        None => return err("bad-field", alloc::format!("{id}: unit must be a string")),
    };
    let label = match v.get("label").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return err(
                "bad-field",
                alloc::format!("{id}: label must be a non-empty string"),
            )
        }
    };
    let color = match v.get("color").and_then(Value::as_str) {
        Some(s) if COLORS.contains(&s) => s.to_string(),
        _ => return err("bad-color", alloc::format!("{id}: unknown colour token")),
    };
    let Some(placeholder) = v.get("placeholder").and_then(Value::as_bool) else {
        return err(
            "not-placeholder",
            alloc::format!("{id}: placeholder must be true (unreviewed) or false (signed off)"),
        );
    };
    let mut rate_hz = 0u16;
    let mut range = (0i32, 0i32);
    let mut digits = 0u8;
    let mut parts: Vec<String> = Vec::new();
    let mut map: Vec<(i32, String)> = Vec::new();
    let mut allowed: Vec<&str> = alloc::vec![
        "id",
        "kind",
        "unit",
        "label",
        "color",
        "placeholder",
        "stale_ms",
        "limits"
    ];
    match kind {
        SignalKind::Wave => {
            allowed.extend(["rate_hz", "range", "quantity"]);
            match v.get("rate_hz").and_then(int) {
                Some(r) if (1..=4000).contains(&r) => rate_hz = r as u16,
                _ => {
                    return err(
                        "missing-rate",
                        alloc::format!("{id}: wave requires integer rate_hz in 1..4000"),
                    )
                }
            }
            if let Some(r) = v.get("range") {
                let ok = match r.as_arr() {
                    Some([a, b]) => match (num(a), num(b)) {
                        (Some(a), Some(b)) if a < b => {
                            range = (fx10(a), fx10(b));
                            true
                        }
                        _ => false,
                    },
                    _ => false,
                };
                if !ok {
                    return err(
                        "bad-range",
                        alloc::format!("{id}: range must be [lo, hi] with lo < hi"),
                    );
                }
            }
        }
        SignalKind::Group => {
            allowed.extend(["parts", "cycle_s", "quantity"]);
            let ok = match v.get("parts").and_then(Value::as_arr) {
                Some(l) if !l.is_empty() => {
                    let mut good = true;
                    for p in l {
                        match p.as_str() {
                            Some(s) if valid_id(s) && !parts.iter().any(|x| x == s) => {
                                parts.push(s.to_string())
                            }
                            _ => good = false,
                        }
                    }
                    good
                }
                _ => false,
            };
            if !ok {
                return err(
                    "missing-parts",
                    alloc::format!("{id}: group requires parts (unique non-empty list of names)"),
                );
            }
        }
        SignalKind::Numeric => {
            allowed.extend(["digits", "cycle_s", "quantity"]);
            if let Some(d) = v.get("digits") {
                match int(d) {
                    // x10 fixed point holds one decimal; a second digit
                    // would print an invented trailing zero (final review
                    // E3, 2026-11-04).  Same cap as the schema and NXUI.
                    Some(d) if (0..=1).contains(&d) => digits = d as u8,
                    _ => {
                        return err(
                            "bad-digits",
                            alloc::format!("{id}: digits must be an integer in 0..1"),
                        )
                    }
                }
            }
        }
        SignalKind::State => {
            allowed.push("map");
            let Some(m) = v.get("map").and_then(Value::as_obj) else {
                return err(
                    "bad-map",
                    alloc::format!("{id}: state requires a map of code -> label"),
                );
            };
            for (code, label) in m {
                let Some(c) = code.parse::<i32>().ok().filter(|c| (0..=99).contains(c)) else {
                    return err(
                        "bad-map",
                        alloc::format!("{id}: map keys must be integer codes 0..99"),
                    );
                };
                let Some(l) = label.as_str().filter(|l| !l.is_empty() && l.len() <= 16) else {
                    return err(
                        "bad-map",
                        alloc::format!("{id}: map labels must be 1..16 chars"),
                    );
                };
                map.push((c, l.to_string()));
            }
            if map.is_empty() {
                return err("bad-map", alloc::format!("{id}: map must not be empty"));
            }
        }
        SignalKind::Table | SignalKind::Frame => {}
    }
    if let Some((k, _)) = obj.iter().find(|(k, _)| !allowed.contains(&k.as_str())) {
        return err(
            "bad-field",
            alloc::format!("{id}: unknown or misplaced key {k:?}"),
        );
    }
    let stale_ms = match v.get("stale_ms") {
        None => DEFAULT_STALE_MS,
        Some(s) => match int(s) {
            Some(n) if n > 0 && n <= i64::from(u32::MAX) => n as u32,
            _ => {
                return err(
                    "bad-stale",
                    alloc::format!("{id}: stale_ms must be a positive integer"),
                )
            }
        },
    };
    let quantity = match v.get("quantity") {
        None => None,
        Some(q) => match q.as_str() {
            Some(name) if valid_id(name) => Some(name.to_string()),
            _ => {
                return err(
                    "bad-quantity",
                    alloc::format!("{id}: quantity must be an identifier"),
                )
            }
        },
    };
    let cycle_s = match v.get("cycle_s") {
        None => 0,
        Some(c) => match int(c) {
            Some(n) if (1..=86_400).contains(&n) => n as u32,
            _ => {
                return err(
                    "bad-cycle",
                    alloc::format!("{id}: cycle_s must be an integer in 1..86400"),
                )
            }
        },
    };
    let mut limits = Vec::new();
    if let Some(l) = v.get("limits") {
        let list = match l.as_arr() {
            Some(l) => l,
            None => return err("bad-limit", alloc::format!("{id}: limits must be a list")),
        };
        for lim in list {
            limits.push(parse_limit(&id, lim, kind, &parts)?);
        }
    }
    Ok(Signal {
        id,
        kind,
        unit,
        label,
        color,
        rate_hz,
        range,
        digits,
        parts,
        map,
        stale_ms,
        cycle_s,
        quantity,
        limits,
        placeholder,
    })
}

fn parse_limit(
    id: &str,
    lim: &Value,
    kind: SignalKind,
    parts: &[String],
) -> Result<Limit, CatalogError> {
    let obj = match lim.as_obj() {
        Some(o) => o,
        None => {
            return err(
                "bad-limit",
                alloc::format!("{id}: limit entries take only lo, hi, prio, part"),
            )
        }
    };
    if obj
        .iter()
        .any(|(k, _)| !matches!(k.as_str(), "lo" | "hi" | "prio" | "part"))
    {
        return err(
            "bad-limit",
            alloc::format!("{id}: limit entries take only lo, hi, prio, part"),
        );
    }
    let prio = match lim.get("prio").and_then(Value::as_str) {
        Some("low") => Prio::Low,
        Some("med") => Prio::Med,
        Some("high") => Prio::High,
        _ => {
            return err(
                "bad-limit",
                alloc::format!("{id}: limit prio must be low|med|high"),
            )
        }
    };
    let (lo, hi) = (lim.get("lo"), lim.get("hi"));
    if lo.is_none() && hi.is_none() {
        return err(
            "bad-limit",
            alloc::format!("{id}: limit needs lo and/or hi"),
        );
    }
    let conv = |v: Option<&Value>| -> Result<Option<(f32, i32)>, CatalogError> {
        match v {
            None => Ok(None),
            Some(v) => match num(v) {
                Some(n) => Ok(Some((n, fx10(n)))),
                None => err(
                    "bad-limit",
                    alloc::format!("{id}: limit lo/hi must be numbers"),
                ),
            },
        }
    };
    let (lo, hi) = (conv(lo)?, conv(hi)?);
    if let (Some((a, _)), Some((b, _))) = (lo, hi) {
        if a > b {
            return err("bad-limit", alloc::format!("{id}: limit lo exceeds hi"));
        }
    }
    // A limit nothing displays is refused, not silently ignored (final
    // review I7, 2026-11-04): a wave has no single value to compare, a state
    // is categorical, a table is not a scalar, and a group only checks
    // per-part limits (`vitals_bus::violation` matches the member's part), so
    // a part-less group limit would never alarm.
    if kind != SignalKind::Numeric && kind != SignalKind::Group {
        return err(
            "bad-limit",
            alloc::format!("{id}: only numeric/group signals carry limits"),
        );
    }
    if kind == SignalKind::Group && lim.get("part").is_none() {
        return err(
            "bad-part",
            alloc::format!("{id}: a group limit must name one of the group's parts"),
        );
    }
    // `part` (group signals only): which member the limit applies to.
    let part = match lim.get("part") {
        None => None,
        Some(p) => match p.as_str() {
            Some(s) if kind == SignalKind::Group && parts.iter().any(|x| x == s) => {
                Some(s.to_string())
            }
            _ => {
                return err(
                    "bad-part",
                    alloc::format!("{id}: limit part must name one of the group's parts"),
                )
            }
        },
    };
    Ok(Limit {
        lo: lo.map(|x| x.1),
        hi: hi.map(|x| x.1),
        prio,
        part,
    })
}
