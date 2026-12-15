//! Display-unit tables for the medical screens (pure leaf).
//!
//! Settings design 2026-11-06 (`docs/superpowers/specs/2026-11-06-medical-
//! settings-design.md`): unit choices are PER-DEVICE, not per-document, so an
//! AI edit or a template can never silently change what a number means.
//! Conversion therefore happens ONLY at the display boundary: the bus, the
//! simulator, the catalog, the trend store, the policy and a document's
//! `lo`/`hi` all stay in catalog (base) units, so a unit switch can never move
//! an alarm threshold - only the text.  There is deliberately no
//! "to canonical" direction: nothing accepts a display-unit number.
//!
//! The table is data (`units.json`, validated by `tools/build_agentic_bundle.py`
//! and again here): integer rational factors, no floats, so the host tests and
//! the aarch64 kernel round identically.  `out_x10 = round_half_away(in_x10 *
//! num / den) + add_x10`, all in `i64`.
//!
//! A signal's `quantity` tag (catalog data) says which table applies; a signal
//! with no tag (bpm, %, cmH2O, mL, ...) never converts whatever the choice.

use super::json_lite::{self, Value};
use super::medical_catalog::{int, valid_id, Catalog, CatalogError, Signal};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// `units.json` size cap (the shipped file is ~1 KiB).
pub const UNITS_MAX_BYTES: usize = 8192;

/// One alternative display unit of a quantity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alt {
    /// What is printed next to the number (`kPa`, `°F`, `mmol/L`; <= 8 bytes).
    pub label: String,
    pub num: i64,
    pub den: i64,
    /// Offset in the TARGET unit, x10 (°F: +32.0 -> 320).
    pub add_x10: i32,
    /// Decimals shown after conversion (0..=1: values are x10 fixed point).
    pub digits: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quantity {
    pub name: String,
    /// The catalog unit the quantity's signals are stored in.
    pub base: String,
    /// `(alt key, alt)`, e.g. `("kpa", ...)`.
    pub alts: Vec<(String, Alt)>,
}

#[derive(Clone, Debug, Default)]
pub struct Units {
    pub quantities: Vec<Quantity>,
}

fn err<T>(code: &'static str, detail: impl Into<String>) -> Result<T, CatalogError> {
    Err(CatalogError {
        code,
        detail: detail.into(),
    })
}

/// Exactly these keys, no others (a typo'd key must not be silently ignored
/// in a table that decides what a clinical number means).
pub(crate) fn exact_keys(v: &Value, keys: &[&str], what: &str) -> Result<(), CatalogError> {
    let Some(obj) = v.as_obj() else {
        return err("bad-field", alloc::format!("{what}: must be an object"));
    };
    for (k, _) in obj {
        if !keys.contains(&k.as_str()) {
            return err("bad-field", alloc::format!("{what}: unknown key {k:?}"));
        }
    }
    for k in keys {
        if v.get(k).is_none() {
            return err("bad-field", alloc::format!("{what}: missing key {k:?}"));
        }
    }
    Ok(())
}

fn bounded_int(v: Option<&Value>, lo: i64, hi: i64, what: &str) -> Result<i64, CatalogError> {
    match v.and_then(int) {
        Some(n) if (lo..=hi).contains(&n) => Ok(n),
        _ => err(
            "bad-field",
            alloc::format!("{what}: must be an integer in {lo}..{hi}"),
        ),
    }
}

fn parse_alt(key: &str, v: &Value, q: &str) -> Result<Alt, CatalogError> {
    let what = alloc::format!("{q}.{key}");
    exact_keys(v, &["label", "num", "den", "add_x10", "digits"], &what)?;
    let label = match v.get("label").and_then(Value::as_str) {
        Some(s) if !s.is_empty() && s.len() <= 8 => s.to_string(),
        _ => {
            return err(
                "bad-field",
                alloc::format!("{what}: label must be 1..8 bytes"),
            )
        }
    };
    // f32 JSON numbers are exact for integers up to 2^24; 10^6 keeps the
    // factors well inside that and the products inside i64.
    let num = bounded_int(v.get("num"), 1, 1_000_000, &alloc::format!("{what}.num"))?;
    let den = bounded_int(v.get("den"), 1, 1_000_000, &alloc::format!("{what}.den"))?;
    let add = bounded_int(
        v.get("add_x10"),
        -100_000,
        100_000,
        &alloc::format!("{what}.add_x10"),
    )?;
    let digits = bounded_int(v.get("digits"), 0, 1, &alloc::format!("{what}.digits"))?;
    Ok(Alt {
        label,
        num,
        den,
        add_x10: add as i32,
        digits: digits as u8,
    })
}

impl Units {
    /// Parse and cross-check against the catalog: every signal's `quantity`
    /// must exist here (`bad-quantity`) and the signal's catalog unit must be
    /// that quantity's base (`unit-mismatch`) - otherwise a factor would be
    /// applied to a number that is not in the unit the factor assumes.
    pub fn parse(json: &[u8], cat: &Catalog) -> Result<Units, CatalogError> {
        if json.len() > UNITS_MAX_BYTES {
            return err("bad-json", "units.json too large");
        }
        let text = match core::str::from_utf8(json) {
            Ok(t) => t,
            Err(_) => return err("bad-json", "units.json is not UTF-8"),
        };
        let v = match json_lite::parse(text) {
            Ok(v) => v,
            Err(_) => return err("bad-json", "units.json is not valid JSON"),
        };
        exact_keys(&v, &["version", "quantities"], "units.json")?;
        if v.get("version").and_then(int) != Some(1) {
            return err("bad-field", "units.json: version must be 1");
        }
        let Some(qs) = v.get("quantities").and_then(Value::as_obj) else {
            return err("bad-field", "units.json: quantities must be an object");
        };
        if qs.is_empty() {
            return err("bad-field", "units.json: quantities is empty");
        }
        let mut quantities: Vec<Quantity> = Vec::new();
        for (name, qv) in qs {
            if !valid_id(name) || quantities.iter().any(|q| &q.name == name) {
                return err(
                    "bad-field",
                    alloc::format!("quantity {name:?}: bad or duplicate name"),
                );
            }
            exact_keys(qv, &["base", "alts"], name)?;
            let base = match qv.get("base").and_then(Value::as_str) {
                Some(b) if !b.is_empty() => b.to_string(),
                _ => return err("bad-field", alloc::format!("{name}: base must be a string")),
            };
            let Some(alts_obj) = qv.get("alts").and_then(Value::as_obj) else {
                return err(
                    "bad-field",
                    alloc::format!("{name}: alts must be an object"),
                );
            };
            if alts_obj.is_empty() || alts_obj.len() > 4 {
                return err(
                    "bad-field",
                    alloc::format!("{name}: alts must hold 1..4 units"),
                );
            }
            let mut alts: Vec<(String, Alt)> = Vec::new();
            for (key, av) in alts_obj {
                if !valid_id(key) || alts.iter().any(|(k, _)| k == key) {
                    return err(
                        "bad-field",
                        alloc::format!("{name}: bad or duplicate alt {key:?}"),
                    );
                }
                alts.push((key.clone(), parse_alt(key, av, name)?));
            }
            quantities.push(Quantity {
                name: name.clone(),
                base,
                alts,
            });
        }
        let units = Units { quantities };
        for s in &cat.signals {
            let Some(q) = s.quantity.as_deref() else {
                continue;
            };
            let Some(quantity) = units.quantity(q) else {
                return err(
                    "bad-quantity",
                    alloc::format!("{}: quantity {q:?} is not in units.json", s.id),
                );
            };
            if s.unit != quantity.base {
                return err(
                    "unit-mismatch",
                    alloc::format!(
                        "{}: unit {:?} is not the base {:?} of quantity {q:?}",
                        s.id,
                        s.unit,
                        quantity.base
                    ),
                );
            }
        }
        Ok(units)
    }

    pub fn quantity(&self, name: &str) -> Option<&Quantity> {
        self.quantities.iter().find(|q| q.name == name)
    }
}

/// The operator's unit picks: quantity -> alt key.  A quantity with no pick
/// (or a pick the table does not know) shows in its base unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitChoice {
    picks: Vec<(String, String)>,
}

impl UnitChoice {
    pub fn base() -> UnitChoice {
        UnitChoice::default()
    }

    pub fn with(mut self, quantity: &str, alt: &str) -> UnitChoice {
        self.picks.retain(|(q, _)| q != quantity);
        self.picks.push((quantity.to_string(), alt.to_string()));
        self
    }

    pub fn pick(&self, quantity: &str) -> Option<&str> {
        self.picks
            .iter()
            .find(|(q, _)| q == quantity)
            .map(|(_, a)| a.as_str())
    }
}

impl Default for UnitView {
    /// No unit, no decimals, no conversion: what an unbound widget shows.
    fn default() -> UnitView {
        UnitView::identity("", 0)
    }
}

/// One signal's resolved display unit: the label, the decimals and the
/// conversion travel together, so a formatter can never print a converted
/// value with the base label (or the reverse).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitView {
    label: String,
    digits: u8,
    alt: Option<Alt>,
}

impl UnitView {
    pub fn identity(unit: &str, digits: u8) -> UnitView {
        UnitView {
            label: unit.to_string(),
            digits,
            alt: None,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// True when the value is converted; the formatters that produce a
    /// self-contained string (alarm text, bed tiles, ranges) then print the
    /// unit label, so a converted number is never shown unlabelled.  Base-unit
    /// text stays byte-identical to what it was before settings existed.
    pub fn is_converted(&self) -> bool {
        self.alt.is_some()
    }

    /// A document's `digits=` applies to the base unit only: a converted
    /// view keeps the unit's own decimals (kPa needs its one decimal).
    pub fn with_doc_digits(mut self, digits: u8) -> UnitView {
        if self.alt.is_none() {
            self.digits = digits;
        }
        self
    }

    pub fn digits(&self) -> u8 {
        self.digits
    }

    /// A DIFFERENCE of two values (the `delta` widget): scaled but not offset.
    /// A 1.0 C rise is a 1.8 F rise, not 33.8 F - converting a difference
    /// with the absolute-value rule would add the +32 twice.
    pub fn convert_delta(&self, d_x10: i32) -> i32 {
        match &self.alt {
            None => d_x10,
            Some(a) => {
                let mut z = a.clone();
                z.add_x10 = 0;
                UnitView {
                    label: String::new(),
                    digits: self.digits,
                    alt: Some(z),
                }
                .convert(d_x10)
            }
        }
    }

    /// Catalog-unit x10 value -> display-unit x10 value (half away from
    /// zero; saturating at the i32 range).
    pub fn convert(&self, v_x10: i32) -> i32 {
        let Some(a) = &self.alt else {
            return v_x10;
        };
        let n = i64::from(v_x10) * a.num;
        let half = a.den / 2;
        let q = if n >= 0 {
            (n + half) / a.den
        } else {
            -((-n + half) / a.den)
        };
        let out = q + i64::from(a.add_x10);
        i32::try_from(out).unwrap_or(if out < 0 { i32::MIN } else { i32::MAX })
    }
}

/// Resolve the display unit of `sig` under `choice`.
pub fn view_for(sig: &Signal, units: &Units, choice: &UnitChoice) -> UnitView {
    if let Some(q) = sig.quantity.as_deref() {
        if let (Some(key), Some(quantity)) = (choice.pick(q), units.quantity(q)) {
            if let Some((_, alt)) = quantity.alts.iter().find(|(k, _)| k == key) {
                return UnitView {
                    label: alt.label.clone(),
                    digits: alt.digits,
                    alt: Some(alt.clone()),
                };
            }
        }
    }
    UnitView::identity(&sig.unit, sig.digits)
}

/// The unit table plus the operator's picks: everything needed to resolve any
/// signal's `UnitView`.  `Default` is the identity (empty table), which is also
/// the fail-safe when `units.json` cannot be loaded: show base units, never
/// guess a conversion.
#[derive(Clone, Debug, Default)]
pub struct DisplayUnits {
    units: Units,
    choice: UnitChoice,
}

impl DisplayUnits {
    pub fn new(units: Units, choice: UnitChoice) -> DisplayUnits {
        DisplayUnits { units, choice }
    }

    pub fn view(&self, sig: &Signal) -> UnitView {
        view_for(sig, &self.units, &self.choice)
    }

    /// `(quantity, unit label in use)` in table order - the unit line of an
    /// exported record.
    pub fn quantities(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.units.quantities.iter().map(|q| {
            let label = self
                .choice
                .pick(&q.name)
                .and_then(|k| q.alts.iter().find(|(a, _)| a == k))
                .map_or(q.base.as_str(), |(_, alt)| alt.label.as_str());
            (q.name.as_str(), label)
        })
    }
}
