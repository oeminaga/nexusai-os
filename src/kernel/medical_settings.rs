//! Per-device settings for the medical screens (pure leaf).
//!
//! Settings design 2026-11-06 (`docs/superpowers/specs/2026-11-06-medical-
//! settings-design.md`).  The option list is DATA (`settings_schema.json`),
//! validated here and by `tools/build_agentic_bundle.py`; this module owns the
//! value rules and the `settings.conf` text format.  The glue that holds the
//! global store, checks `ModifyConfig` and writes the file lives in
//! `medical_config.rs` - everything decidable without a kernel is here so the
//! console verb and the settings window cannot disagree.
//!
//! Safety rules enforced here, not in the callers:
//! * A limit override may only TIGHTEN the catalog (`WouldWiden` otherwise),
//!   with the same "least-severe tier" meaning `medical_policy` uses, and a
//!   `lo` must stay below the effective `hi`.  Overrides are merge inputs,
//!   never a rewrite of the catalog.
//! * A hand-edited `settings.conf` goes through the SAME `set` as an operator
//!   command: a widening limit, an unlisted enum value, an unknown key or an
//!   unknown scenario is dropped on load, never applied.  The file is bounded
//!   (8 KiB, 256 lines); duplicate keys: the first valid line wins.
//! * Only non-default values are stored, so the file stays minimal and a
//!   `reset` is exactly "remove the entry".

use super::json_lite::{self, Value};
use super::medical_catalog::{int, valid_id, Catalog, CatalogError, SignalKind};
use super::medical_policy::least_severe_part;
use super::medical_units::{exact_keys, UnitChoice};
use super::vitals_bus::valid_name;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const SCHEMA_MAX_BYTES: usize = 8192;
pub const CONF_MAX_BYTES: usize = 8192;
const CONF_MAX_LINES: usize = 256;
const KEY_MAX: usize = 64;
/// |value| bound for a limit, x10 (99 999.9): far outside any clinical limit,
/// well inside i32.
const LIMIT_X10_MAX: i32 = 999_999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Enum,
    Scenario,
    ScenarioOrEmpty,
    /// The `limit.<signal>[.<part>].<lo|hi>` family (one schema entry).
    Limit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySpec {
    pub key: String,
    pub kind: KeyKind,
    /// Enum keys only.
    pub values: Vec<String>,
    pub default: String,
    /// `units.<quantity>` keys only: the value meaning "no conversion".
    pub base: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Schema {
    keys: Vec<KeySpec>,
}

fn err<T>(code: &'static str, detail: impl Into<String>) -> Result<T, CatalogError> {
    Err(CatalogError {
        code,
        detail: detail.into(),
    })
}

fn token_ok(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=8).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn key_name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.split('.').all(valid_id)
}

impl Schema {
    pub fn parse(json: &[u8]) -> Result<Schema, CatalogError> {
        if json.len() > SCHEMA_MAX_BYTES {
            return err("bad-json", "settings_schema.json too large");
        }
        let Ok(text) = core::str::from_utf8(json) else {
            return err("bad-json", "settings_schema.json is not UTF-8");
        };
        let Ok(v) = json_lite::parse(text) else {
            return err("bad-json", "settings_schema.json is not valid JSON");
        };
        exact_keys(&v, &["version", "keys"], "settings_schema.json")?;
        if v.get("version").and_then(int) != Some(1) {
            return err("bad-field", "settings_schema.json: version must be 1");
        }
        let Some(list) = v.get("keys").and_then(Value::as_arr) else {
            return err("bad-field", "settings_schema.json: keys must be a list");
        };
        if list.is_empty() || list.len() > KEY_MAX {
            return err(
                "bad-field",
                "settings_schema.json: keys must hold 1..64 entries",
            );
        }
        let mut keys: Vec<KeySpec> = Vec::new();
        for e in list {
            let Some(key) = e.get("key").and_then(Value::as_str) else {
                return err("bad-field", "key entry needs a string `key`");
            };
            if !key_name_ok(key) || keys.iter().any(|k| k.key == key) {
                return err("bad-field", alloc::format!("bad or duplicate key {key:?}"));
            }
            let kind = e.get("kind").and_then(Value::as_str);
            let spec = match kind {
                Some("enum") => {
                    let is_unit = key.starts_with("units.");
                    let mut want = alloc::vec!["key", "kind", "values", "default"];
                    if is_unit {
                        want.push("base");
                    }
                    exact_keys(e, &want, key)?;
                    let Some(vals) = e.get("values").and_then(Value::str_array) else {
                        return err("bad-field", alloc::format!("{key}: values must be strings"));
                    };
                    if vals.is_empty()
                        || vals.len() > 8
                        || !vals.iter().all(|s| token_ok(s))
                        || (0..vals.len()).any(|i| vals[..i].contains(&vals[i]))
                    {
                        return err(
                            "bad-field",
                            alloc::format!("{key}: values must be 1..8 distinct short tokens"),
                        );
                    }
                    let default = e.get("default").and_then(Value::as_str).unwrap_or("");
                    if !vals.iter().any(|s| s == default) {
                        return err(
                            "bad-field",
                            alloc::format!("{key}: default is not one of the values"),
                        );
                    }
                    let base = if is_unit {
                        let b = e.get("base").and_then(Value::as_str).unwrap_or("");
                        if !vals.iter().any(|s| s == b) {
                            return err(
                                "bad-field",
                                alloc::format!("{key}: base is not one of the values"),
                            );
                        }
                        Some(b.to_string())
                    } else {
                        None
                    };
                    KeySpec {
                        key: key.to_string(),
                        kind: KeyKind::Enum,
                        values: vals,
                        default: default.to_string(),
                        base,
                    }
                }
                Some(k @ ("scenario" | "scenario_or_empty")) => {
                    exact_keys(e, &["key", "kind", "default"], key)?;
                    let default = e.get("default").and_then(Value::as_str).unwrap_or("\0");
                    let empty_ok = k == "scenario_or_empty";
                    if !(default.is_empty() && empty_ok) && !valid_name(default) {
                        return err("bad-field", alloc::format!("{key}: bad default"));
                    }
                    KeySpec {
                        key: key.to_string(),
                        kind: if empty_ok {
                            KeyKind::ScenarioOrEmpty
                        } else {
                            KeyKind::Scenario
                        },
                        values: Vec::new(),
                        default: default.to_string(),
                        base: None,
                    }
                }
                Some("limit") => {
                    exact_keys(e, &["key", "kind"], key)?;
                    KeySpec {
                        key: key.to_string(),
                        kind: KeyKind::Limit,
                        values: Vec::new(),
                        default: String::new(),
                        base: None,
                    }
                }
                _ => {
                    return err(
                        "bad-field",
                        alloc::format!("{key}: kind must be enum|scenario|scenario_or_empty|limit"),
                    )
                }
            };
            keys.push(spec);
        }
        Ok(Schema { keys })
    }

    pub fn keys(&self) -> &[KeySpec] {
        &self.keys
    }

    pub fn spec(&self, key: &str) -> Option<&KeySpec> {
        self.keys.iter().find(|k| k.key == key)
    }

    fn has_limits(&self) -> bool {
        self.keys.iter().any(|k| k.kind == KeyKind::Limit)
    }
}

/// Why a `set` was refused.  `code()` is the stable console/GUI string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetError {
    UnknownKey,
    BadValue,
    WouldWiden,
    UnknownSignal,
    NoLimit,
}

impl SetError {
    pub fn code(self) -> &'static str {
        match self {
            SetError::UnknownKey => "unknown-key",
            SetError::BadValue => "bad-value",
            SetError::WouldWiden => "would-widen",
            SetError::UnknownSignal => "unknown-signal",
            SetError::NoLimit => "no-limit",
        }
    }
}

/// Plain decimal with at most one fractional digit -> x10.  No exponent, no
/// hex, no spaces, no empty/`-`-only/`92.` forms: the value is an alarm
/// threshold and must mean exactly one thing.
fn parse_x10(s: &str) -> Option<i32> {
    let b = s.as_bytes();
    let (neg, rest) = match b.first()? {
        b'-' => (true, &b[1..]),
        _ => (false, b),
    };
    let mut i = 0;
    let mut int_part: i32 = 0;
    while i < rest.len() && rest[i].is_ascii_digit() {
        int_part = int_part
            .checked_mul(10)?
            .checked_add(i32::from(rest[i] - b'0'))?;
        if int_part > LIMIT_X10_MAX / 10 {
            return None;
        }
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let mut frac = 0;
    if i < rest.len() {
        if rest[i] != b'.' || i + 2 != rest.len() || !rest[i + 1].is_ascii_digit() {
            return None;
        }
        frac = i32::from(rest[i + 1] - b'0');
    }
    let v = int_part * 10 + frac;
    Some(if neg { -v } else { v })
}

fn x10_text(v: i32) -> String {
    let a = v.unsigned_abs();
    let sign = if v < 0 { "-" } else { "" };
    if a.is_multiple_of(10) {
        alloc::format!("{sign}{}", a / 10)
    } else {
        alloc::format!("{sign}{}.{}", a / 10, a % 10)
    }
}

struct LimitKey<'a> {
    signal: &'a str,
    part: Option<&'a str>,
    hi: bool,
}

/// `limit.<signal>[.<part>].<lo|hi>`; anything else under `limit.` is an
/// unknown key.
fn parse_limit_key(key: &str) -> Option<LimitKey<'_>> {
    let rest = key.strip_prefix("limit.")?;
    let comps: Vec<&str> = rest.split('.').collect();
    let (bound, head) = comps.split_last()?;
    let hi = match *bound {
        "lo" => false,
        "hi" => true,
        _ => return None,
    };
    match head {
        [s] => Some(LimitKey {
            signal: s,
            part: None,
            hi,
        }),
        [s, p] => Some(LimitKey {
            signal: s,
            part: Some(p),
            hi,
        }),
        _ => None,
    }
}

/// Non-default values only, sorted by key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    entries: Vec<(String, String)>,
}

impl Settings {
    pub fn new() -> Settings {
        Settings::default()
    }

    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    fn find(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn store(&mut self, key: &str, value: Option<String>) {
        self.entries.retain(|(k, _)| k != key);
        if let Some(v) = value {
            self.entries.push((key.to_string(), v));
            self.entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }

    pub fn is_default(&self, key: &str) -> bool {
        self.find(key).is_none()
    }

    /// The value of `key` (the default when unset; `""` for an unset limit or
    /// an unknown key).
    pub fn get(&self, key: &str, schema: &Schema) -> String {
        if let Some(v) = self.find(key) {
            return v.to_string();
        }
        schema
            .spec(key)
            .map(|s| s.default.clone())
            .unwrap_or_default()
    }

    /// Validate and apply one setting.  On error nothing changes.
    pub fn set(
        &mut self,
        key: &str,
        value: &str,
        schema: &Schema,
        cat: &Catalog,
        scenario_exists: &dyn Fn(&str) -> bool,
    ) -> Result<(), SetError> {
        if key.starts_with("limit.") {
            return self.set_limit(key, value, schema, cat);
        }
        let spec = schema.spec(key).ok_or(SetError::UnknownKey)?;
        match spec.kind {
            KeyKind::Enum => {
                if !spec.values.iter().any(|v| v == value) {
                    return Err(SetError::BadValue);
                }
            }
            KeyKind::Scenario | KeyKind::ScenarioOrEmpty => {
                let empty_ok = spec.kind == KeyKind::ScenarioOrEmpty && value.is_empty();
                if !empty_ok
                    && !(valid_name(value) && (value == spec.default || scenario_exists(value)))
                {
                    return Err(SetError::BadValue);
                }
            }
            KeyKind::Limit => return Err(SetError::UnknownKey),
        }
        self.store(key, (value != spec.default).then(|| value.to_string()));
        Ok(())
    }

    fn set_limit(
        &mut self,
        key: &str,
        value: &str,
        schema: &Schema,
        cat: &Catalog,
    ) -> Result<(), SetError> {
        if !schema.has_limits() {
            return Err(SetError::UnknownKey);
        }
        let lk = parse_limit_key(key).ok_or(SetError::UnknownKey)?;
        let sig = cat.get(lk.signal).ok_or(SetError::UnknownSignal)?;
        match (sig.kind, lk.part) {
            (SignalKind::Group, Some(p)) if !sig.parts.iter().any(|x| x == p) => {
                return Err(SetError::UnknownKey)
            }
            (SignalKind::Group, None) => return Err(SetError::NoLimit),
            (SignalKind::Group, Some(_)) => {}
            (_, Some(_)) => return Err(SetError::UnknownKey),
            (_, None) => {}
        }
        let (base_lo, base_hi) = least_severe_part(sig, lk.part);
        let base = if lk.hi { base_hi } else { base_lo }.ok_or(SetError::NoLimit)?;
        let v = parse_x10(value).ok_or(SetError::BadValue)?;
        if (lk.hi && v > base) || (!lk.hi && v < base) {
            return Err(SetError::WouldWiden);
        }
        // The other bound as it will stand: the operator's override, else the
        // catalog's.  `lo` must stay below `hi`.
        let (cur_lo, cur_hi) = self.limit_override(lk.signal, lk.part);
        let eff_lo = cur_lo.or(base_lo);
        let eff_hi = cur_hi.or(base_hi);
        if lk.hi {
            if eff_lo.is_some_and(|l| v <= l) {
                return Err(SetError::BadValue);
            }
        } else if eff_hi.is_some_and(|h| v >= h) {
            return Err(SetError::BadValue);
        }
        self.store(key, (v != base).then(|| x10_text(v)));
        Ok(())
    }

    /// Remove one key (returns 1 if it was set) or every key (returns how many).
    pub fn reset(&mut self, key: Option<&str>) -> usize {
        match key {
            None => {
                let n = self.entries.len();
                self.entries.clear();
                n
            }
            Some(k) => {
                let before = self.entries.len();
                self.entries.retain(|(e, _)| e != k);
                before - self.entries.len()
            }
        }
    }

    /// The operator's override for one signal/part, x10 catalog units.
    pub fn limit_override(&self, signal: &str, part: Option<&str>) -> (Option<i32>, Option<i32>) {
        let get = |bound: &str| {
            let k = match part {
                Some(p) => alloc::format!("limit.{signal}.{p}.{bound}"),
                None => alloc::format!("limit.{signal}.{bound}"),
            };
            self.find(&k).and_then(parse_x10)
        };
        (get("lo"), get("hi"))
    }

    /// `units.<quantity>` picks that differ from the key's base value.
    pub fn unit_choice(&self, schema: &Schema) -> UnitChoice {
        let mut c = UnitChoice::base();
        for spec in schema.keys().iter().filter(|k| k.key.starts_with("units.")) {
            let v = self.get(&spec.key, schema);
            if spec.base.as_deref() != Some(v.as_str()) {
                c = c.with(&spec.key["units.".len()..], &v);
            }
        }
        c
    }

    pub fn render_conf(&self) -> String {
        let mut out =
            String::from("# NexusAI medical settings - edit with `medical config set|reset`\n");
        for (k, v) in &self.entries {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
        out
    }

    /// Load `settings.conf`: every line goes through `set`, so a hand edit can
    /// never do what the console would refuse.  Bad, unknown, duplicate or
    /// over-long input is dropped.
    pub fn parse_conf(
        text: &str,
        schema: &Schema,
        cat: &Catalog,
        scenario_exists: &dyn Fn(&str) -> bool,
    ) -> Settings {
        let mut end = text.len().min(CONF_MAX_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let mut s = Settings::new();
        let mut seen: Vec<String> = Vec::new();
        for line in text[..end].lines().take(CONF_MAX_LINES) {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            if k.len() > KEY_MAX || seen.iter().any(|x| x == k) {
                continue;
            }
            if s.set(k, v, schema, cat, scenario_exists).is_ok() {
                seen.push(k.to_string());
            }
        }
        s
    }
}

/// The display options a window reads once when it loads (settings design
/// 2026-11-06).  Units are separate (`DisplayUnits`); these change how things
/// are drawn, never what a value means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayOpts {
    /// `Some(5000)` when the operator forced 50 mm/s.  `None` (the default,
    /// `display.ecg_speed=25`) leaves every template's own speed alone:
    /// presets set their speeds explicitly, and a default that overrode them
    /// would change behaviour for everyone who never touched the setting.
    pub ecg_speed_force_x100: Option<u16>,
    /// Window of `trend` widgets whose document gives no `window=`.
    pub trend_window: String,
    /// Every vital uses the large-value scale list, as `size=l` does.
    pub text_large: bool,
    /// Medical colour tokens at full brightness.
    pub high_contrast: bool,
}

impl Default for DisplayOpts {
    fn default() -> DisplayOpts {
        DisplayOpts {
            ecg_speed_force_x100: None,
            trend_window: String::from("1h"),
            text_large: false,
            high_contrast: false,
        }
    }
}

impl DisplayOpts {
    /// A `trend`'s window: the document's `window=` when it gives one, the
    /// operator's default only when it does not.
    pub fn window<'a>(&'a self, doc_attr: Option<&'a str>) -> &'a str {
        doc_attr.unwrap_or(&self.trend_window)
    }

    pub fn from_settings(s: &Settings, schema: &Schema) -> DisplayOpts {
        let get = |k: &str| s.get(k, schema);
        let window = get("display.trend_window");
        DisplayOpts {
            ecg_speed_force_x100: (get("display.ecg_speed") == "50").then_some(5000),
            trend_window: if ["15m", "1h", "4h", "8h", "24h"].contains(&window.as_str()) {
                window
            } else {
                String::from("1h")
            },
            text_large: get("display.text") == "large",
            high_contrast: get("display.contrast") == "high",
        }
    }
}

/// One parsed `medical config ...` command line (what follows `config`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigCmd<'a> {
    Show,
    Set {
        key: &'a str,
        value: &'a str,
    },
    /// `None` = every key.
    Reset(Option<&'a str>),
    Usage,
}

/// Exactly `show` | `set <key> <value>` | `reset [<key>]`.  A value has no
/// spaces (a scenario name, an enum token or a number), so extra tokens are a
/// typo and an error, never silently dropped.  Verbs are lower case.
pub fn parse_config_args(args: &str) -> ConfigCmd<'_> {
    let mut t = args.split_whitespace();
    match (t.next(), t.next(), t.next(), t.next()) {
        (None, ..) | (Some("show"), None, ..) => ConfigCmd::Show,
        (Some("set"), Some(key), Some(value), None) => ConfigCmd::Set { key, value },
        (Some("reset"), None, ..) => ConfigCmd::Reset(None),
        (Some("reset"), Some(key), None, None) => ConfigCmd::Reset(Some(key)),
        _ => ConfigCmd::Usage,
    }
}

/// One plain sentence for a refusal code (`SetError::code()` or `denied`);
/// empty for a storage fault, where the caller prints the code alone.
pub fn config_error_detail(code: &str) -> &'static str {
    match code {
        "denied" => "changing settings needs the ModifyConfig permission",
        "unknown-key" => "no such setting (list them with: medical config show)",
        "bad-value" => "that value is not allowed for this setting",
        "would-widen" => "alarm limits can only be tightened, never widened",
        "unknown-signal" => "no such signal in the catalog",
        "no-limit" => "the catalog has no limit on that side to tighten",
        _ => "",
    }
}

// ── settings window (pure half) ─────────────────────────────────────────────
//
// The window is a plain NXUI form (`medical_settings.nxui`): one widget per
// schema key whose id is the key with `.` -> `_`, plus a limit editor
// (`limit_signal` text, `limit_bound` lo|hi, `limit_value` text), a `#status`
// label and Save / Reset buttons.  Everything below is decidable without a
// window, so the rules the engine action applies are host-tested.

/// NXUI ids are `[a-z][a-z0-9_]*`, so a key's widget id replaces the dots.
pub fn widget_id(key: &str) -> String {
    key.replace('.', "_")
}

/// The flat `{"id":"value",...}` object `App::record_json` produces.
pub fn parse_record(json: &str) -> Vec<(String, String)> {
    let Ok(v) = json_lite::parse(json) else {
        return Vec::new();
    };
    v.as_obj()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// `(widget id, value)` for EVERY non-limit setting, defaults included: the
/// values a freshly opened window is pre-set to.  A `select` starts at its
/// first option, which is not always the default (`display.trend_window`
/// defaults to `1h` but lists `15m` first), so pre-setting only the non-default
/// keys made an untouched Save "change" the rest (found in QEMU, 2026-11-06).
/// With every key pre-set, an untouched window equals the current settings and
/// Save changes nothing.  Limits are edited one at a time and never pre-filled.
pub fn window_init_pairs(s: &Settings, schema: &Schema) -> Vec<(String, String)> {
    schema
        .keys()
        .iter()
        .filter(|k| k.kind != KeyKind::Limit)
        .map(|k| (widget_id(&k.key), s.get(&k.key, schema)))
        .collect()
}

/// The limit key the form names (`limit.<signal>.<lo|hi>`); the bound
/// defaults to `lo`.  `None` when no signal was typed.
pub fn form_limit_key(record: &[(String, String)]) -> Option<String> {
    let get = |id: &str| record.iter().find(|(k, _)| k == id).map(|(_, v)| v.trim());
    let signal = get("limit_signal").filter(|s| !s.is_empty())?;
    let bound = if get("limit_bound") == Some("hi") {
        "hi"
    } else {
        "lo"
    };
    Some(alloc::format!("limit.{signal}.{bound}"))
}

/// The settings a submitted form changes: only the keys whose widget differs
/// from the CURRENT value (an untouched form changes nothing), in schema
/// order, then the limit edit if both its signal and value were typed.  An
/// empty `sim.scenario` means "leave it"; an empty `demo.scenario` clears it.
pub fn form_changes(
    record: &[(String, String)],
    s: &Settings,
    schema: &Schema,
) -> Vec<(String, String)> {
    let get = |id: &str| record.iter().find(|(k, _)| k == id).map(|(_, v)| v.trim());
    let mut out: Vec<(String, String)> = Vec::new();
    for spec in schema.keys() {
        if spec.kind == KeyKind::Limit {
            continue;
        }
        let Some(v) = get(&widget_id(&spec.key)) else {
            continue;
        };
        if spec.kind == KeyKind::Scenario && v.is_empty() {
            continue;
        }
        if v != s.get(&spec.key, schema) {
            out.push((spec.key.clone(), v.to_string()));
        }
    }
    if let (Some(key), Some(v)) = (form_limit_key(record), get("limit_value")) {
        if !v.is_empty() {
            out.push((key, v.to_string()));
        }
    }
    out
}

/// Apply every change to a COPY: all or nothing.  On the first refusal the
/// failing key and reason come back and the original is untouched, so a
/// rejected Save changes neither memory nor the file (Review Focus 4).
pub fn apply_all(
    s: &Settings,
    changes: &[(String, String)],
    schema: &Schema,
    cat: &Catalog,
    scenario_exists: &dyn Fn(&str) -> bool,
) -> Result<Settings, (String, SetError)> {
    let mut next = s.clone();
    for (k, v) in changes {
        next.set(k, v, schema, cat, scenario_exists)
            .map_err(|e| (k.clone(), e))?;
    }
    Ok(next)
}

/// A refusal as the one-line `#status` text.  `App::set` refuses a label over
/// 64 bytes or with control characters, so this is cut to 64 and cleaned; the
/// code always comes first so a truncation loses only the explanation.
pub fn window_error(key: &str, code: &str) -> String {
    let key: String = key
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    let detail = config_error_detail(code);
    let mut m = if detail.is_empty() {
        alloc::format!("{key}: {code}")
    } else {
        alloc::format!("{key}: {code} - {detail}")
    };
    let mut end = m.len().min(64);
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    m.truncate(end);
    m
}

/// Scenario for `vitals sim start` typed without a name: the per-device
/// `sim.scenario` setting (final review 2026-11-06: it was stored, never read).
#[must_use]
pub fn sim_scenario_choice(arg: &str, setting: &str) -> String {
    if arg.is_empty() { setting } else { arg }.to_string()
}

/// Scenario `monitor … demo` runs: the per-device `demo.scenario` when set,
/// else the preset manifest's own.
#[must_use]
pub fn demo_scenario_choice(setting: &str, manifest: &str) -> String {
    if setting.is_empty() {
        manifest
    } else {
        setting
    }
    .to_string()
}

/// The one directory a settings window may load from (kernel-seeded, `ro` in
/// the operator ACL).  A `/var/medical/presets` manifest claiming
/// `"family":"settings"`, or an edited copy, would run an arbitrary document
/// under the opener's `ModifyConfig` authority (final review 2026-11-06).
pub const SETTINGS_PRESET_DIR: &str = "/etc/agentic/medical/presets";

/// May a preset with `family: settings` open as the settings window?
#[must_use]
pub fn settings_window_allowed(dir: &str, has_changes: bool) -> bool {
    dir == SETTINGS_PRESET_DIR && !has_changes
}

/// Audit detail of a form Save: `key:old->new` per changed key, so the row
/// says what was replaced (final review 2026-11-06; the docs promise it).
#[must_use]
pub fn audit_detail(pairs: &[(String, String)], s: &Settings, schema: &Schema) -> String {
    pairs
        .iter()
        .map(|(k, v)| alloc::format!("{k}:{}->{v}", s.get(k, schema)))
        .collect::<Vec<_>>()
        .join(",")
}

/// Audit target of a form Save: the changed keys, cut to 120 bytes.
#[must_use]
pub fn audit_target(pairs: &[(String, String)]) -> String {
    let mut t = pairs
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut end = t.len().min(120);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t.truncate(end);
    t
}
