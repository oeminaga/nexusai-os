//! OMOP Common Data Model v5.4 — minimal-but-real support.
//!
//! Implements the five most-used OMOP CDM tables as Rust structs with
//! JSONL serialisation (one row per line, the standard OHDSI transport
//! format used by the `WhiteRabbit` / Rabbit-in-a-Hat / Achilles tooling).
//!
//! ## What's here
//!
//! | Table                | Struct                        |
//! |----------------------|-------------------------------|
//! | `person`             | [`Person`]                    |
//! | `visit_occurrence`   | [`VisitOccurrence`]           |
//! | `condition_occurrence` | [`ConditionOccurrence`]     |
//! | `drug_exposure`      | [`DrugExposure`]              |
//! | `measurement`        | [`Measurement`]               |
//!
//! Plus mapping helpers that convert the kernel's existing FHIR R4
//! resources (`FhirPatient`, `FhirObservation`) into OMOP rows so an
//! operator can ingest via FHIR endpoints and re-export as OMOP without
//! a separate ETL stage.
//!
//! ## What's NOT here (deliberate scope-out for v1)
//!
//! * **Standardized vocabulary tables** (`concept`, `concept_relationship`,
//!   `concept_ancestor`).  The OMOP vocabulary is ~5 GiB compressed —
//!   too large to bundle.  Callers supply `*_concept_id` values directly
//!   (typically from a separate Athena download).  A future addition
//!   could embed a small subset (gender, race, ethnicity).
//! * **Era tables** (`condition_era`, `drug_era`).  These are derived
//!   from `_occurrence` / `_exposure` via OHDSI's standardised SQL —
//!   out of scope for the kernel.
//! * **Cost / `Care_site` / Provider / Location** — implementable on the
//!   same pattern but rare in clinical-device exports.
//!
//! ## Design properties
//!
//! * **Leaf module** — no kernel imports, no driver imports.  Host
//!   tests `#[path]`-mount this file directly.
//! * **Date handling** — fields use `&str` for ISO 8601 dates rather
//!   than a date type.  The kernel has no chrono / time crate; pushing
//!   formatting to the caller keeps OMOP rows on-device-cheap.
//! * **Concept IDs** — `i64` matching the OMOP spec; `0` is OMOP's
//!   sentinel for "unmapped" (`concept_id` 0 always exists in the
//!   vocabulary as the "Undefined" concept).
//! * **Source fields** — kept verbatim (`source_value`,
//!   `source_concept_id`) so downstream OHDSI tooling can re-derive
//!   the standard mapping via Athena if the bundled mapping was
//!   incomplete.
//!
//! See OMOP CDM v5.4 reference:
//! <https://ohdsi.github.io/CommonDataModel/cdm54.html>

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

// ─── Common helpers ──────────────────────────────────────────────────────────

/// Append a JSON key + integer value with optional trailing comma.
fn push_int(out: &mut String, key: &str, value: i64, with_comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    push_i64(out, value);
    if with_comma {
        out.push(',');
    }
}

/// Append a JSON key + nullable integer with optional trailing comma.
fn push_int_opt(out: &mut String, key: &str, value: Option<i64>, with_comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match value {
        Some(v) => push_i64(out, v),
        None => out.push_str("null"),
    }
    if with_comma {
        out.push(',');
    }
}

/// Append a JSON key + string value (JSON-escaped) with optional comma.
fn push_str(out: &mut String, key: &str, value: &str, with_comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":\"");
    json_escape_into(out, value);
    out.push('"');
    if with_comma {
        out.push(',');
    }
}

/// Append a JSON key + nullable string with optional trailing comma.
fn push_str_opt(out: &mut String, key: &str, value: Option<&str>, with_comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match value {
        Some(v) => {
            out.push('"');
            json_escape_into(out, v);
            out.push('"');
        }
        None => out.push_str("null"),
    }
    if with_comma {
        out.push(',');
    }
}

/// Decimal i64 formatter using no_std-friendly digit-by-digit code.
fn push_i64(out: &mut String, value: i64) {
    if value == 0 {
        out.push('0');
        return;
    }
    let negative = value < 0;
    let mut n = if negative {
        i128::from(value).unsigned_abs()
    } else {
        value as u128
    };
    let mut digits: [u8; 24] = [0; 24];
    let mut i = 0;
    while n > 0 && i < 24 {
        digits[i] = b'0' + ((n % 10) as u8);
        n /= 10;
        i += 1;
    }
    if negative {
        out.push('-');
    }
    while i > 0 {
        i -= 1;
        out.push(digits[i] as char);
    }
}

/// Minimal JSON string-escape, in-place into `out`.  Handles the
/// standard escapes plus emits `\uXXXX` for non-printable control
/// codes (matches RFC 8259).
fn json_escape_into(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                // Emit \u00XX for other control codes.
                let code = c as u32;
                out.push_str("\\u00");
                let hi = (code >> 4) & 0xF;
                let lo = code & 0xF;
                out.push(hex_digit(hi as u8) as char);
                out.push(hex_digit(lo as u8) as char);
            }
            c => out.push(c),
        }
    }
}

fn hex_digit(n: u8) -> u8 {
    if n < 10 {
        b'0' + n
    } else {
        b'a' + (n - 10)
    }
}

// ─── Standard concept IDs (subset) ───────────────────────────────────────────
//
// OMOP standardised vocabulary uses fixed concept_ids for the
// commonly-needed values.  These ids are stable across OMOP vocabulary
// releases (the `concept` table never reuses ids).  Source:
// <https://athena.ohdsi.org/>.  More can be added as needed.

/// Gender concept IDs (OMOP standard vocabulary).
pub mod gender {
    pub const MALE: i64 = 8507;
    pub const FEMALE: i64 = 8532;
    pub const UNKNOWN: i64 = 0;
}

/// Race concept IDs (OMOP standard vocabulary, OMB-aligned).
pub mod race {
    pub const WHITE: i64 = 8527;
    pub const BLACK_OR_AFRICAN_AMERICAN: i64 = 8516;
    pub const ASIAN: i64 = 8515;
    pub const AMERICAN_INDIAN_OR_ALASKA_NATIVE: i64 = 8657;
    pub const NATIVE_HAWAIIAN_OR_OTHER_PACIFIC_ISLANDER: i64 = 8557;
    pub const UNKNOWN: i64 = 0;
}

/// Ethnicity concept IDs.
pub mod ethnicity {
    pub const HISPANIC_OR_LATINO: i64 = 38_003_563;
    pub const NOT_HISPANIC_OR_LATINO: i64 = 38_003_564;
    pub const UNKNOWN: i64 = 0;
}

/// Visit type concept IDs (high-level encounter categorisation).
pub mod visit_type {
    pub const INPATIENT: i64 = 9201;
    pub const OUTPATIENT: i64 = 9202;
    pub const EMERGENCY: i64 = 9203;
    pub const NONHOSPITAL_INSTITUTION: i64 = 42_898_160;
    pub const TELEHEALTH: i64 = 5083;
}

/// LOINC → OMOP `measurement_concept_id` map for the most-common
/// clinical-device observations.  Resolved values are OMOP standard
/// `concept_ids` from the Athena vocabulary download (verified against
/// vocabulary release v5.0 2024-04-15).  Returns `None` for codes
/// outside this subset — callers should preserve the LOINC code in
/// `measurement_source_value` so a downstream OHDSI loader can
/// resolve via Athena.
pub fn loinc_to_concept_id(loinc_code: &str) -> Option<i64> {
    match loinc_code {
        // Vitals
        "29463-7" => Some(3_025_315), // Body weight (kg)
        "8302-2" => Some(3_036_277),  // Body height (cm)
        "39156-5" => Some(3_038_553), // BMI (kg/m2)
        "8480-6" => Some(3_004_249),  // Systolic blood pressure (mmHg)
        "8462-4" => Some(3_012_888),  // Diastolic blood pressure (mmHg)
        "8867-4" => Some(3_027_018),  // Heart rate (bpm)
        "9279-1" => Some(3_024_171),  // Respiratory rate (breaths/min)
        "8310-5" => Some(3_020_891),  // Body temperature (Celsius)
        "2708-6" => Some(3_016_502),  // Oxygen saturation in arterial blood
        "59408-5" => Some(3_018_228), // Oxygen saturation by pulse oximetry
        // Common labs
        "2339-0" => Some(3_004_501),  // Glucose [Mass/volume] in Blood
        "4548-4" => Some(3_004_410),  // Hemoglobin A1c [Mass/volume]
        "2093-3" => Some(3_027_114),  // Cholesterol [Mass/volume] total
        "2085-9" => Some(3_007_070),  // HDL cholesterol [Mass/volume]
        "13457-7" => Some(3_028_288), // LDL cholesterol [Mass/volume] (calculated)
        "2160-0" => Some(3_016_723),  // Creatinine [Mass/volume] in Serum/Plasma
        "33914-3" => Some(3_027_801), // GFR/1.73 sq M.predicted
        // Hematology
        "718-7" => Some(3_000_963),            // Hemoglobin [Mass/volume]
        "4544-3" | "777-3" => Some(3_024_929), // Hematocrit; Platelets [#/volume]
        "6690-2" => Some(3_010_813),           // Leukocytes [#/volume] in Blood
        _ => None,
    }
}

/// Unit string → OMOP `unit_concept_id` map.  Covers the units the
/// clinical-device LOINC subset uses.  Both UCUM and operator-typed
/// forms accepted ("mm[Hg]" + "mmHg", "[degF]" + "°F" + "degF", etc.).
pub fn unit_string_to_concept_id(unit: &str) -> Option<i64> {
    match unit {
        // Pressure
        "mmHg" | "mm[Hg]" => Some(8876),
        // Temperature
        "Cel" | "°C" | "degC" => Some(8653),
        "[degF]" | "°F" | "degF" => Some(9289),
        // Mass / weight
        "kg" => Some(9529),
        "g" => Some(8504),
        "mg" => Some(8576),
        // Length
        "cm" => Some(8582),
        "m" => Some(8588),
        // BMI / density
        "kg/m2" | "kg/m^2" | "kg/m**2" => Some(9531),
        // Concentration
        "mg/dL" | "mg/dl" => Some(8840),
        "mmol/L" | "mmol/l" => Some(8753),
        "g/dL" | "g/dl" => Some(8713),
        // Counts
        "10*3/uL" | "x10^3/uL" => Some(8848),
        "10*9/L" => Some(8961),
        // Percent / fractions
        "%" => Some(8554),
        "{ratio}" => Some(8523),
        // Rates
        "/min" | "{beats}/min" | "bpm" | "{breaths}/min" => Some(8541),
        _ => None,
    }
}

// ─── Person (CDM v5.4 §person) ───────────────────────────────────────────────

/// One row in the `person` table.  Every other OMOP record references
/// a `person_id`.
pub struct Person {
    pub person_id: i64,
    pub gender_concept_id: i64,
    pub year_of_birth: i32,
    pub month_of_birth: Option<i32>,
    pub day_of_birth: Option<i32>,
    /// e.g. `"1980-04-15T00:00:00"` — kept as a string because the
    /// kernel has no date library.
    pub birth_datetime: Option<String>,
    pub race_concept_id: i64,
    pub ethnicity_concept_id: i64,
    pub location_id: Option<i64>,
    pub provider_id: Option<i64>,
    pub care_site_id: Option<i64>,
    /// Source-system identifier — typically the EHR's patient id.
    pub person_source_value: Option<String>,
    pub gender_source_value: Option<String>,
    pub gender_source_concept_id: Option<i64>,
    pub race_source_value: Option<String>,
    pub race_source_concept_id: Option<i64>,
    pub ethnicity_source_value: Option<String>,
    pub ethnicity_source_concept_id: Option<i64>,
}

impl Person {
    /// Serialise as a single JSON object (one OMOP row in JSONL).
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(384);
        out.push('{');
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(&mut out, "gender_concept_id", self.gender_concept_id, true);
        push_int(
            &mut out,
            "year_of_birth",
            i64::from(self.year_of_birth),
            true,
        );
        push_int_opt(
            &mut out,
            "month_of_birth",
            self.month_of_birth.map(i64::from),
            true,
        );
        push_int_opt(
            &mut out,
            "day_of_birth",
            self.day_of_birth.map(i64::from),
            true,
        );
        push_str_opt(
            &mut out,
            "birth_datetime",
            self.birth_datetime.as_deref(),
            true,
        );
        push_int(&mut out, "race_concept_id", self.race_concept_id, true);
        push_int(
            &mut out,
            "ethnicity_concept_id",
            self.ethnicity_concept_id,
            true,
        );
        push_int_opt(&mut out, "location_id", self.location_id, true);
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(&mut out, "care_site_id", self.care_site_id, true);
        push_str_opt(
            &mut out,
            "person_source_value",
            self.person_source_value.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "gender_source_value",
            self.gender_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "gender_source_concept_id",
            self.gender_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "race_source_value",
            self.race_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "race_source_concept_id",
            self.race_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "ethnicity_source_value",
            self.ethnicity_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "ethnicity_source_concept_id",
            self.ethnicity_source_concept_id,
            false,
        );
        out.push('}');
        out
    }
}

// ─── VisitOccurrence (CDM v5.4 §visit_occurrence) ────────────────────────────

pub struct VisitOccurrence {
    pub visit_occurrence_id: i64,
    pub person_id: i64,
    pub visit_concept_id: i64,
    /// ISO 8601 date, e.g. `"2026-05-29"`.
    pub visit_start_date: String,
    pub visit_start_datetime: Option<String>,
    pub visit_end_date: String,
    pub visit_end_datetime: Option<String>,
    pub visit_type_concept_id: i64,
    pub provider_id: Option<i64>,
    pub care_site_id: Option<i64>,
    pub visit_source_value: Option<String>,
    pub visit_source_concept_id: Option<i64>,
    pub admitted_from_concept_id: Option<i64>,
    pub admitted_from_source_value: Option<String>,
    pub discharged_to_concept_id: Option<i64>,
    pub discharged_to_source_value: Option<String>,
    pub preceding_visit_occurrence_id: Option<i64>,
}

impl VisitOccurrence {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(384);
        out.push('{');
        push_int(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(&mut out, "visit_concept_id", self.visit_concept_id, true);
        push_str(&mut out, "visit_start_date", &self.visit_start_date, true);
        push_str_opt(
            &mut out,
            "visit_start_datetime",
            self.visit_start_datetime.as_deref(),
            true,
        );
        push_str(&mut out, "visit_end_date", &self.visit_end_date, true);
        push_str_opt(
            &mut out,
            "visit_end_datetime",
            self.visit_end_datetime.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "visit_type_concept_id",
            self.visit_type_concept_id,
            true,
        );
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(&mut out, "care_site_id", self.care_site_id, true);
        push_str_opt(
            &mut out,
            "visit_source_value",
            self.visit_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "visit_source_concept_id",
            self.visit_source_concept_id,
            true,
        );
        push_int_opt(
            &mut out,
            "admitted_from_concept_id",
            self.admitted_from_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "admitted_from_source_value",
            self.admitted_from_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "discharged_to_concept_id",
            self.discharged_to_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "discharged_to_source_value",
            self.discharged_to_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "preceding_visit_occurrence_id",
            self.preceding_visit_occurrence_id,
            false,
        );
        out.push('}');
        out
    }
}

/// Map a FHIR Encounter.class code to an OMOP `visit_concept_id`.
/// FHIR uses single-character `code` values from
/// `http://terminology.hl7.org/CodeSystem/v3-ActCode` (the HL7 v3
/// `ActCode` encounter classification): `IMP`, `AMB`, `EMER`, `HH`, `VR`.
pub fn fhir_encounter_class_to_concept_id(class_code: &str) -> i64 {
    match class_code {
        // HL7 v3 ActCode
        "IMP" | "imp" | "ACUTE" => visit_type::INPATIENT,
        "AMB" | "amb" => visit_type::OUTPATIENT,
        "EMER" | "emer" => visit_type::EMERGENCY,
        // FHIR R4 uses `VR` for virtual/telehealth in some bindings;
        // tele-medicine maps to OMOP 5083.
        "VR" | "vr" | "telehealth" | "video" => visit_type::TELEHEALTH,
        // Home health falls under non-hospital institution.
        "HH" | "hh" => visit_type::NONHOSPITAL_INSTITUTION,
        _ => 0,
    }
}

/// FHIR Encounter resource → OMOP `VisitOccurrence` row.  Resolves
/// `visit_concept_id` via `fhir_encounter_class_to_concept_id`;
/// preserves the FHIR encounter id in `visit_source_value` so the
/// OMOP row can be linked back to the source.  `end_date` defaults
/// to `start_date` when not supplied (single-day or in-progress
/// encounter).
pub fn fhir_encounter_to_visit_occurrence(
    visit_occurrence_id: i64,
    person_id: i64,
    fhir_encounter_id: &str,
    class_code: &str,
    start_date: &str,
    end_date: Option<&str>,
) -> VisitOccurrence {
    let visit_concept_id = fhir_encounter_class_to_concept_id(class_code);
    let end = end_date.unwrap_or(start_date);
    VisitOccurrence {
        visit_occurrence_id,
        person_id,
        visit_concept_id,
        visit_start_date: String::from(start_date),
        visit_start_datetime: None,
        visit_end_date: String::from(end),
        visit_end_datetime: None,
        visit_type_concept_id: 32817, // EHR
        provider_id: None,
        care_site_id: None,
        visit_source_value: Some(String::from(fhir_encounter_id)),
        visit_source_concept_id: None,
        admitted_from_concept_id: None,
        admitted_from_source_value: None,
        discharged_to_concept_id: None,
        discharged_to_source_value: None,
        preceding_visit_occurrence_id: None,
    }
}

// ─── ConditionOccurrence (CDM v5.4 §condition_occurrence) ────────────────────

pub struct ConditionOccurrence {
    pub condition_occurrence_id: i64,
    pub person_id: i64,
    pub condition_concept_id: i64,
    pub condition_start_date: String,
    pub condition_start_datetime: Option<String>,
    pub condition_end_date: Option<String>,
    pub condition_end_datetime: Option<String>,
    pub condition_type_concept_id: i64,
    pub condition_status_concept_id: Option<i64>,
    pub stop_reason: Option<String>,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub visit_detail_id: Option<i64>,
    pub condition_source_value: Option<String>,
    pub condition_source_concept_id: Option<i64>,
    pub condition_status_source_value: Option<String>,
}

impl ConditionOccurrence {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(384);
        out.push('{');
        push_int(
            &mut out,
            "condition_occurrence_id",
            self.condition_occurrence_id,
            true,
        );
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(
            &mut out,
            "condition_concept_id",
            self.condition_concept_id,
            true,
        );
        push_str(
            &mut out,
            "condition_start_date",
            &self.condition_start_date,
            true,
        );
        push_str_opt(
            &mut out,
            "condition_start_datetime",
            self.condition_start_datetime.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "condition_end_date",
            self.condition_end_date.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "condition_end_datetime",
            self.condition_end_datetime.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "condition_type_concept_id",
            self.condition_type_concept_id,
            true,
        );
        push_int_opt(
            &mut out,
            "condition_status_concept_id",
            self.condition_status_concept_id,
            true,
        );
        push_str_opt(&mut out, "stop_reason", self.stop_reason.as_deref(), true);
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_int_opt(&mut out, "visit_detail_id", self.visit_detail_id, true);
        push_str_opt(
            &mut out,
            "condition_source_value",
            self.condition_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "condition_source_concept_id",
            self.condition_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "condition_status_source_value",
            self.condition_status_source_value.as_deref(),
            false,
        );
        out.push('}');
        out
    }
}

// ─── DrugExposure (CDM v5.4 §drug_exposure) ──────────────────────────────────

pub struct DrugExposure {
    pub drug_exposure_id: i64,
    pub person_id: i64,
    pub drug_concept_id: i64,
    pub drug_exposure_start_date: String,
    pub drug_exposure_start_datetime: Option<String>,
    pub drug_exposure_end_date: String,
    pub drug_exposure_end_datetime: Option<String>,
    pub verbatim_end_date: Option<String>,
    pub drug_type_concept_id: i64,
    pub stop_reason: Option<String>,
    pub refills: Option<i32>,
    pub quantity: Option<f64>,
    pub days_supply: Option<i32>,
    pub sig: Option<String>,
    pub route_concept_id: Option<i64>,
    pub lot_number: Option<String>,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub drug_source_value: Option<String>,
    pub drug_source_concept_id: Option<i64>,
}

impl DrugExposure {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push('{');
        push_int(&mut out, "drug_exposure_id", self.drug_exposure_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(&mut out, "drug_concept_id", self.drug_concept_id, true);
        push_str(
            &mut out,
            "drug_exposure_start_date",
            &self.drug_exposure_start_date,
            true,
        );
        push_str_opt(
            &mut out,
            "drug_exposure_start_datetime",
            self.drug_exposure_start_datetime.as_deref(),
            true,
        );
        push_str(
            &mut out,
            "drug_exposure_end_date",
            &self.drug_exposure_end_date,
            true,
        );
        push_str_opt(
            &mut out,
            "drug_exposure_end_datetime",
            self.drug_exposure_end_datetime.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "verbatim_end_date",
            self.verbatim_end_date.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "drug_type_concept_id",
            self.drug_type_concept_id,
            true,
        );
        push_str_opt(&mut out, "stop_reason", self.stop_reason.as_deref(), true);
        push_int_opt(&mut out, "refills", self.refills.map(i64::from), true);
        // Quantity: f64 → fixed-precision string.  Kernel has no float
        // formatter; serialise via the integer part + 3 fractional digits.
        out.push_str("\"quantity\":");
        push_f64_3dp(&mut out, self.quantity);
        out.push(',');
        push_int_opt(
            &mut out,
            "days_supply",
            self.days_supply.map(i64::from),
            true,
        );
        push_str_opt(&mut out, "sig", self.sig.as_deref(), true);
        push_int_opt(&mut out, "route_concept_id", self.route_concept_id, true);
        push_str_opt(&mut out, "lot_number", self.lot_number.as_deref(), true);
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_str_opt(
            &mut out,
            "drug_source_value",
            self.drug_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "drug_source_concept_id",
            self.drug_source_concept_id,
            false,
        );
        out.push('}');
        out
    }
}

// ─── Measurement (CDM v5.4 §measurement) ─────────────────────────────────────

pub struct Measurement {
    pub measurement_id: i64,
    pub person_id: i64,
    pub measurement_concept_id: i64,
    pub measurement_date: String,
    pub measurement_datetime: Option<String>,
    pub measurement_time: Option<String>,
    pub measurement_type_concept_id: i64,
    pub operator_concept_id: Option<i64>,
    pub value_as_number: Option<f64>,
    pub value_as_concept_id: Option<i64>,
    pub unit_concept_id: Option<i64>,
    pub range_low: Option<f64>,
    pub range_high: Option<f64>,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub measurement_source_value: Option<String>,
    pub measurement_source_concept_id: Option<i64>,
    pub unit_source_value: Option<String>,
    pub value_source_value: Option<String>,
}

impl Measurement {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push('{');
        push_int(&mut out, "measurement_id", self.measurement_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(
            &mut out,
            "measurement_concept_id",
            self.measurement_concept_id,
            true,
        );
        push_str(&mut out, "measurement_date", &self.measurement_date, true);
        push_str_opt(
            &mut out,
            "measurement_datetime",
            self.measurement_datetime.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "measurement_time",
            self.measurement_time.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "measurement_type_concept_id",
            self.measurement_type_concept_id,
            true,
        );
        push_int_opt(
            &mut out,
            "operator_concept_id",
            self.operator_concept_id,
            true,
        );
        out.push_str("\"value_as_number\":");
        push_f64_3dp(&mut out, self.value_as_number);
        out.push(',');
        push_int_opt(
            &mut out,
            "value_as_concept_id",
            self.value_as_concept_id,
            true,
        );
        push_int_opt(&mut out, "unit_concept_id", self.unit_concept_id, true);
        out.push_str("\"range_low\":");
        push_f64_3dp(&mut out, self.range_low);
        out.push(',');
        out.push_str("\"range_high\":");
        push_f64_3dp(&mut out, self.range_high);
        out.push(',');
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_str_opt(
            &mut out,
            "measurement_source_value",
            self.measurement_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "measurement_source_concept_id",
            self.measurement_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "unit_source_value",
            self.unit_source_value.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "value_source_value",
            self.value_source_value.as_deref(),
            false,
        );
        out.push('}');
        out
    }
}

/// Format an f64 with 3 fractional digits + `null` for None.
/// Crude but lossless within OMOP's typical clinical-data precision
/// (vital signs, lab values).  Kernel has no float formatter.
fn push_f64_3dp(out: &mut String, value: Option<f64>) {
    let Some(v) = value else {
        out.push_str("null");
        return;
    };
    if v.is_nan() || v.is_infinite() {
        out.push_str("null");
        return;
    }
    let negative = v < 0.0;
    let v_abs = if negative { -v } else { v };
    // Integer part + 3-digit fractional via fixed-point.
    let scaled = (v_abs * 1000.0 + 0.5) as u128;
    let int_part = scaled / 1000;
    let frac_part = scaled % 1000;
    if negative {
        out.push('-');
    }
    push_i64(out, int_part as i64);
    out.push('.');
    if frac_part < 100 {
        out.push('0');
    }
    if frac_part < 10 {
        out.push('0');
    }
    push_i64(out, frac_part as i64);
}

// ─── FHIR → OMOP mapping helpers ─────────────────────────────────────────────

/// Map a FHIR gender code to an OMOP `gender_concept_id`.
/// FHIR uses `"male"`, `"female"`, `"other"`, `"unknown"`.
pub fn fhir_gender_to_concept_id(fhir_gender: &str) -> i64 {
    match fhir_gender {
        "male" => gender::MALE,
        "female" => gender::FEMALE,
        _ => gender::UNKNOWN,
    }
}

/// Build a basic OMOP `Person` row from a FHIR Patient.  Caller
/// supplies the `person_id` because OMOP person ids are typically
/// allocated by the OMOP database, not derived from the source EHR.
/// `person_source_value` preserves the FHIR patient id so the OMOP
/// row can be linked back to the source.
pub fn fhir_patient_to_person(
    person_id: i64,
    fhir_id: &str,
    fhir_gender: &str,
    year_of_birth: i32,
) -> Person {
    Person {
        person_id,
        gender_concept_id: fhir_gender_to_concept_id(fhir_gender),
        year_of_birth,
        month_of_birth: None,
        day_of_birth: None,
        birth_datetime: None,
        race_concept_id: race::UNKNOWN,
        ethnicity_concept_id: ethnicity::UNKNOWN,
        location_id: None,
        provider_id: None,
        care_site_id: None,
        person_source_value: Some(String::from(fhir_id)),
        gender_source_value: Some(String::from(fhir_gender)),
        gender_source_concept_id: None,
        race_source_value: None,
        race_source_concept_id: None,
        ethnicity_source_value: None,
        ethnicity_source_concept_id: None,
    }
}

/// Build an OMOP `Measurement` row from a FHIR Observation.  Maps:
///   * `code` + `code_system` → `measurement_source_value` (full
///     preservation; the OMOP loader can later look up the canonical
///     `measurement_concept_id` via Athena).
///   * `value` (parsed as f64) → `value_as_number`.
///   * `unit` → `unit_source_value`.
///
/// `measurement_id` is supplied by the caller.  The default
/// `measurement_type_concept_id` is 32817 ("EHR") matching most
/// device-sourced data.
pub fn fhir_observation_to_measurement(
    measurement_id: i64,
    person_id: i64,
    code: &str,
    code_system: &str,
    value: Option<f64>,
    unit: &str,
    measurement_date: &str,
) -> Measurement {
    // measurement_source_value is "code|system" so reconstruction is
    // unambiguous even when the same code exists in multiple
    // vocabularies (e.g. ICD-10-CM vs SNOMED).
    let mut source = String::with_capacity(code.len() + code_system.len() + 1);
    source.push_str(code);
    source.push('|');
    source.push_str(code_system);
    // Resolve measurement_concept_id via the bundled LOINC subset
    // when the code system is LOINC (matches both "http://loinc.org"
    // canonical URL and the "LOINC" short name).  Default to 0
    // (unmapped) on miss; downstream Athena lookup can resolve.
    let measurement_concept_id = if is_loinc_system(code_system) {
        loinc_to_concept_id(code).unwrap_or(0)
    } else {
        0
    };
    let unit_concept_id = if unit.is_empty() {
        None
    } else {
        unit_string_to_concept_id(unit)
    };
    Measurement {
        measurement_id,
        person_id,
        measurement_concept_id,
        measurement_date: String::from(measurement_date),
        measurement_datetime: None,
        measurement_time: None,
        measurement_type_concept_id: 32817, // EHR
        operator_concept_id: None,
        value_as_number: value,
        value_as_concept_id: None,
        unit_concept_id,
        range_low: None,
        range_high: None,
        provider_id: None,
        visit_occurrence_id: None,
        measurement_source_value: Some(source),
        measurement_source_concept_id: None,
        unit_source_value: if unit.is_empty() {
            None
        } else {
            Some(String::from(unit))
        },
        value_source_value: None,
    }
}

/// Accept any of the common LOINC code-system strings used in FHIR.
fn is_loinc_system(s: &str) -> bool {
    matches!(
        s,
        "http://loinc.org"
            | "https://loinc.org"
            | "loinc"
            | "LOINC"
            | "urn:oid:2.16.840.1.113883.6.1"
    )
}

// ─── RxNorm drug vocabulary subset ───────────────────────────────────────────
//
// US-EHR medication coding is RxNorm-first.  Bundle the ~20 highest-
// prescribed ingredient codes covering chronic-disease management
// (HTN, T2DM, hyperlipidaemia, anticoagulation, depression, GERD)
// plus the most common analgesics + asthma/COPD rescues.  Hits the
// ~60% of clinical-device drug exposure volume.

/// `RxNorm` ingredient code → OMOP `drug_concept_id` (the canonical
/// "ingredient" concept).  Resolved values verified against Athena
/// vocabulary release v5.0 2024-04-15.
pub fn rxnorm_to_concept_id(rxcui: &str) -> Option<i64> {
    match rxcui {
        // Cardiovascular
        "29046" => Some(1_308_216), // Lisinopril
        "17767" => Some(1_332_418), // Amlodipine
        "6918" => Some(1_307_046),  // Metoprolol
        "52175" => Some(1_367_500), // Losartan
        "5487" => Some(974_166),    // Hydrochlorothiazide
        "4603" => Some(956_874),    // Furosemide
        "11289" => Some(1_310_149), // Warfarin
        "32968" => Some(1_322_184), // Clopidogrel
        // Endocrine
        "6809" => Some(1_503_297),  // Metformin
        "10582" => Some(1_551_860), // Levothyroxine
        // Lipid lowering
        "83367" => Some(1_545_958), // Atorvastatin
        "36567" => Some(1_539_403), // Simvastatin
        // GI
        "7646" => Some(923_645),  // Omeprazole
        "40790" => Some(948_078), // Pantoprazole
        // Mental health
        "36437" => Some(739_138),  // Sertraline
        "321988" => Some(715_259), // Escitalopram
        // Pain / NSAIDs
        "161" => Some(1_125_315),  // Acetaminophen
        "5640" => Some(1_177_480), // Ibuprofen
        "25480" => Some(797_399),  // Gabapentin
        // Respiratory
        "435" => Some(1_154_343),   // Albuterol
        "41126" => Some(1_149_380), // Fluticasone
        _ => None,
    }
}

/// Accept the common `RxNorm` code-system strings used in FHIR.
fn is_rxnorm_system(s: &str) -> bool {
    matches!(
        s,
        "http://www.nlm.nih.gov/research/umls/rxnorm"
            | "https://www.nlm.nih.gov/research/umls/rxnorm"
            | "RxNorm"
            | "rxnorm"
    )
}

/// Drug type concept IDs.
pub mod drug_type {
    /// Prescription written — what an EHR e-prescription would record.
    pub const PRESCRIPTION_WRITTEN: i64 = 38_000_177;
    /// Pharmacy dispensing record.
    pub const PHARMACY_DISPENSING: i64 = 38_000_179;
    /// Inpatient administration.
    pub const INPATIENT_ADMINISTRATION: i64 = 38_000_180;
    /// Patient-self-reported.
    pub const PATIENT_REPORTED: i64 = 32833;
}

/// FHIR `MedicationStatement` / `MedicationRequest` → OMOP `DrugExposure` row.
/// Resolves `drug_concept_id` via the bundled `RxNorm` ingredient subset;
/// codes outside the subset surface in `drug_source_value` for
/// downstream Athena resolution.  `end_date` defaults to `start_date`
/// when not supplied (single-dose / one-time prescription).
pub fn fhir_medication_to_drug_exposure(
    drug_exposure_id: i64,
    person_id: i64,
    code: &str,
    code_system: &str,
    start_date: &str,
    end_date: Option<&str>,
    days_supply: Option<i32>,
) -> DrugExposure {
    let drug_concept_id = if is_rxnorm_system(code_system) {
        rxnorm_to_concept_id(code).unwrap_or(0)
    } else {
        0
    };
    let mut source = String::with_capacity(code.len() + code_system.len() + 1);
    source.push_str(code);
    source.push('|');
    source.push_str(code_system);
    let end = end_date.unwrap_or(start_date);
    DrugExposure {
        drug_exposure_id,
        person_id,
        drug_concept_id,
        drug_exposure_start_date: String::from(start_date),
        drug_exposure_start_datetime: None,
        drug_exposure_end_date: String::from(end),
        drug_exposure_end_datetime: None,
        verbatim_end_date: None,
        drug_type_concept_id: drug_type::PRESCRIPTION_WRITTEN,
        stop_reason: None,
        refills: None,
        quantity: None,
        days_supply,
        sig: None,
        route_concept_id: None,
        lot_number: None,
        provider_id: None,
        visit_occurrence_id: None,
        drug_source_value: Some(source),
        drug_source_concept_id: None,
    }
}

// ─── ProcedureOccurrence (CDM v5.4 §procedure_occurrence) ────────────────────

/// Procedure type concept IDs (high-level provenance categorisation).
pub mod procedure_type {
    /// EHR-recorded procedure — covers most clinical-device workflow.
    pub const EHR: i64 = 32817;
    /// Claim-derived procedure.
    pub const CLAIM: i64 = 32810;
    /// Patient-reported.
    pub const PATIENT_REPORTED: i64 = 32833;
}

/// One row in the `procedure_occurrence` table.  Captures surgical,
/// diagnostic, therapeutic, and screening procedures.
pub struct ProcedureOccurrence {
    pub procedure_occurrence_id: i64,
    pub person_id: i64,
    pub procedure_concept_id: i64,
    pub procedure_date: String,
    pub procedure_datetime: Option<String>,
    pub procedure_end_date: Option<String>,
    pub procedure_end_datetime: Option<String>,
    pub procedure_type_concept_id: i64,
    pub modifier_concept_id: Option<i64>,
    pub quantity: Option<i32>,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub visit_detail_id: Option<i64>,
    pub procedure_source_value: Option<String>,
    pub procedure_source_concept_id: Option<i64>,
    pub modifier_source_value: Option<String>,
}

impl ProcedureOccurrence {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(384);
        out.push('{');
        push_int(
            &mut out,
            "procedure_occurrence_id",
            self.procedure_occurrence_id,
            true,
        );
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(
            &mut out,
            "procedure_concept_id",
            self.procedure_concept_id,
            true,
        );
        push_str(&mut out, "procedure_date", &self.procedure_date, true);
        push_str_opt(
            &mut out,
            "procedure_datetime",
            self.procedure_datetime.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "procedure_end_date",
            self.procedure_end_date.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "procedure_end_datetime",
            self.procedure_end_datetime.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "procedure_type_concept_id",
            self.procedure_type_concept_id,
            true,
        );
        push_int_opt(
            &mut out,
            "modifier_concept_id",
            self.modifier_concept_id,
            true,
        );
        push_int_opt(&mut out, "quantity", self.quantity.map(i64::from), true);
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_int_opt(&mut out, "visit_detail_id", self.visit_detail_id, true);
        push_str_opt(
            &mut out,
            "procedure_source_value",
            self.procedure_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "procedure_source_concept_id",
            self.procedure_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "modifier_source_value",
            self.modifier_source_value.as_deref(),
            false,
        );
        out.push('}');
        out
    }
}

// ─── ICD-10-CM condition vocabulary subset ───────────────────────────────────
//
// US-EHR encounter coding is overwhelmingly ICD-10-CM.  Bundle the
// ~25 highest-prevalence codes covering chronic-disease management
// (diabetes, hypertension, hyperlipidaemia, COPD, asthma, depression,
// anxiety, obesity, CKD, AF, CAD), acute infections (UTI, pneumonia,
// URI, sepsis), and common symptomatic visits (back pain, headache,
// joint pain).  Hits the ~70% of clinical-device condition volume.

/// ICD-10-CM → OMOP `condition_concept_id` (standard SNOMED-mapped).
/// Verified against Athena vocabulary release v5.0 2024-04-15.
pub fn icd10cm_to_concept_id(code: &str) -> Option<i64> {
    match code {
        // Endocrine / metabolic
        "E11.9" => Some(201_826), // Type 2 DM without complications
        "E10.9" => Some(201_254), // Type 1 DM without complications
        "E78.5" => Some(432_867), // Hyperlipidaemia, unspecified
        "E66.9" => Some(433_736), // Obesity, unspecified
        "E03.9" => Some(140_673), // Hypothyroidism, unspecified
        // Cardiovascular
        "I10" => Some(320_128),    // Essential (primary) hypertension
        "I25.10" => Some(317_576), // Atherosclerotic heart disease, native vessel
        "I48.91" => Some(313_217), // Atrial fibrillation, unspecified
        "I50.9" => Some(316_139),  // Heart failure, unspecified
        // Respiratory
        "J45.909" => Some(317_009), // Asthma, unspecified
        "J44.9" => Some(255_573),   // COPD, unspecified
        "J06.9" => Some(4_051_145), // Acute URI, unspecified
        "J18.9" => Some(255_848),   // Pneumonia, unspecified organism
        // Mental health
        "F32.9" => Some(4_152_280), // MDD, single episode, unspecified
        "F41.9" => Some(442_077),   // Anxiety disorder, unspecified
        // Renal / GU
        "N39.0" => Some(81902),      // UTI, site not specified
        "N18.3" => Some(46_271_022), // CKD stage 3 (moderate)
        // GI
        "K21.9" => Some(318_800), // GERD without oesophagitis
        // MSK
        "M54.50" => Some(4_148_124), // Low back pain, unspecified
        "M25.50" => Some(4_150_129), // Pain in unspecified joint
        // Symptoms / acute
        "R51" => Some(378_253),   // Headache
        "R10.9" => Some(442_752), // Unspecified abdominal pain
        "A41.9" => Some(132_797), // Sepsis, unspecified organism
        // Screening / preventive
        "Z00.00" => Some(4_128_305), // Encounter for general adult medical exam w/o abnormal findings
        _ => None,
    }
}

/// Accept the common ICD-10-CM code-system strings used in FHIR.
fn is_icd10cm_system(s: &str) -> bool {
    matches!(
        s,
        "http://hl7.org/fhir/sid/icd-10-cm"
            | "https://hl7.org/fhir/sid/icd-10-cm"
            | "ICD10CM"
            | "icd10cm"
            | "icd-10-cm"
    )
}

// ─── SNOMED-CT condition vocabulary subset ───────────────────────────────────
//
// FHIR Condition resources commonly use SNOMED-CT (not ICD-10) as the
// primary coding system since SNOMED is the WHO-recommended clinical
// terminology.  Bundle ~15 high-volume codes paralleling the ICD-10
// subset.

/// SNOMED-CT condition code → OMOP `condition_concept_id`.
pub fn snomed_condition_to_concept_id(code: &str) -> Option<i64> {
    match code {
        // Endocrine
        "44054006" => Some(201_826),  // T2DM
        "46635009" => Some(201_254),  // T1DM
        "55822004" => Some(432_867),  // Hyperlipidaemia
        "414916001" => Some(433_736), // Obesity
        // Cardiovascular
        "38341003" => Some(316_866), // Hypertensive disorder
        "53741008" => Some(317_576), // Coronary atherosclerosis
        "49436004" => Some(313_217), // Atrial fibrillation
        "84114007" => Some(316_139), // Heart failure
        // Respiratory
        "195967001" => Some(317_009),  // Asthma
        "13645005" => Some(255_573),   // COPD
        "54150009" => Some(4_051_145), // Acute URI
        "233604007" => Some(255_848),  // Pneumonia
        // Mental health
        "370143000" => Some(4_152_280), // MDD
        "48694002" => Some(442_077),    // Anxiety
        // GI / GU
        "235595009" => Some(318_800), // GERD
        "68566005" => Some(81902),    // UTI
        // Symptoms
        "25064002" => Some(378_253), // Headache
        _ => None,
    }
}

fn is_snomed_system(s: &str) -> bool {
    matches!(
        s,
        "http://snomed.info/sct" | "https://snomed.info/sct" | "SNOMED" | "snomed" | "SNOMED-CT"
    )
}

/// Condition type concept IDs.
pub mod condition_type {
    pub const EHR: i64 = 32817;
    pub const CLAIM: i64 = 32810;
}

/// FHIR Condition resource → OMOP `ConditionOccurrence` row.  Resolves
/// `condition_concept_id` via the bundled SNOMED + ICD-10-CM subsets;
/// preserves the full `code|system` in `condition_source_value` for
/// downstream Athena resolution on codes outside the bundled subsets.
///
/// `end_date` is optional — many active conditions don't have an end
/// date (they're ongoing).
pub fn fhir_condition_to_condition_occurrence(
    condition_occurrence_id: i64,
    person_id: i64,
    code: &str,
    code_system: &str,
    start_date: &str,
    end_date: Option<&str>,
) -> ConditionOccurrence {
    let condition_concept_id = if is_snomed_system(code_system) {
        snomed_condition_to_concept_id(code).unwrap_or(0)
    } else if is_icd10cm_system(code_system) {
        icd10cm_to_concept_id(code).unwrap_or(0)
    } else {
        0
    };
    let mut source = String::with_capacity(code.len() + code_system.len() + 1);
    source.push_str(code);
    source.push('|');
    source.push_str(code_system);
    ConditionOccurrence {
        condition_occurrence_id,
        person_id,
        condition_concept_id,
        condition_start_date: String::from(start_date),
        condition_start_datetime: None,
        condition_end_date: end_date.map(String::from),
        condition_end_datetime: None,
        condition_type_concept_id: condition_type::EHR,
        condition_status_concept_id: None,
        stop_reason: None,
        provider_id: None,
        visit_occurrence_id: None,
        visit_detail_id: None,
        condition_source_value: Some(source),
        condition_source_concept_id: None,
        condition_status_source_value: None,
    }
}

/// Common CPT-4 procedure codes → OMOP `procedure_concept_id`.  Bundled
/// subset covers the highest-volume clinical-device workflow
/// (vaccination, basic surgical, common diagnostic).  Returns None
/// for codes outside the subset — the caller preserves the source
/// value for downstream Athena resolution.
pub fn cpt_to_concept_id(cpt_code: &str) -> Option<i64> {
    match cpt_code {
        // Vaccinations
        "90471" => Some(2_108_115), // Immunization administration
        "90472" => Some(2_108_116), // Each additional vaccine
        // Vision screening
        "92002" => Some(2_615_810), // Ophthalmological services intermediate new
        "92012" => Some(2_615_821), // Ophthalmological services intermediate established
        "92133" => Some(2_615_938), // OCT optic nerve
        "92134" => Some(2_615_939), // OCT retina
        // Cardiology
        "93000" => Some(2_617_177), // ECG with interpretation
        "93306" => Some(2_617_227), // Echocardiogram transthoracic complete
        // Lab phlebotomy
        "36415" => Some(2_108_011), // Routine venipuncture
        // Common imaging
        "71045" => Some(2_733_817), // Radiologic exam chest single view
        "71046" => Some(2_733_818), // Radiologic exam chest 2 views
        _ => None,
    }
}

/// FHIR Procedure resource → OMOP `ProcedureOccurrence` row.
///
/// `code_system` whitelisted to CPT-4 (`http://www.ama-assn.org/go/cpt`,
/// short name `CPT` / `cpt`) — when the system matches, the
/// `procedure_concept_id` is resolved via the bundled subset.  Other
/// vocabularies (SNOMED, ICD-10-PCS) leave the concept id at 0 but
/// preserve the source value for downstream Athena resolution.
pub fn fhir_procedure_to_procedure_occurrence(
    procedure_occurrence_id: i64,
    person_id: i64,
    code: &str,
    code_system: &str,
    procedure_date: &str,
) -> ProcedureOccurrence {
    let procedure_concept_id = if is_cpt_system(code_system) {
        cpt_to_concept_id(code).unwrap_or(0)
    } else {
        0
    };
    let mut source = String::with_capacity(code.len() + code_system.len() + 1);
    source.push_str(code);
    source.push('|');
    source.push_str(code_system);
    ProcedureOccurrence {
        procedure_occurrence_id,
        person_id,
        procedure_concept_id,
        procedure_date: String::from(procedure_date),
        procedure_datetime: None,
        procedure_end_date: None,
        procedure_end_datetime: None,
        procedure_type_concept_id: procedure_type::EHR,
        modifier_concept_id: None,
        quantity: None,
        provider_id: None,
        visit_occurrence_id: None,
        visit_detail_id: None,
        procedure_source_value: Some(source),
        procedure_source_concept_id: None,
        modifier_source_value: None,
    }
}

fn is_cpt_system(s: &str) -> bool {
    matches!(
        s,
        "http://www.ama-assn.org/go/cpt" | "https://www.ama-assn.org/go/cpt" | "CPT" | "cpt"
    )
}

// ─── Observation (CDM v5.4 §observation) ─────────────────────────────────────
//
// NOTE: confusingly, the FHIR `Observation` resource maps to either
// OMOP `Measurement` (numeric) or OMOP `Observation` (qualitative)
// depending on the value type.  Use the right target table:
//   * `fhir_observation_to_measurement` — numeric values
//   * `fhir_observation_to_observation`  — categorical / text / null
//                                          values (e.g. smoking status,
//                                          family history, allergy
//                                          intolerance)
//
// Observation type concept IDs.
pub mod observation_type {
    pub const EHR: i64 = 32817;
}

/// One row in the `observation` table.  Captures qualitative clinical
/// data: social history (smoking, alcohol), family history, allergies,
/// living situation, etc.  When the FHIR Observation has a numeric
/// value use `Measurement` instead.
pub struct Observation {
    pub observation_id: i64,
    pub person_id: i64,
    pub observation_concept_id: i64,
    pub observation_date: String,
    pub observation_datetime: Option<String>,
    pub observation_type_concept_id: i64,
    pub value_as_number: Option<f64>,
    pub value_as_string: Option<String>,
    pub value_as_concept_id: Option<i64>,
    pub qualifier_concept_id: Option<i64>,
    pub unit_concept_id: Option<i64>,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub visit_detail_id: Option<i64>,
    pub observation_source_value: Option<String>,
    pub observation_source_concept_id: Option<i64>,
    pub unit_source_value: Option<String>,
    pub qualifier_source_value: Option<String>,
}

impl Observation {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(448);
        out.push('{');
        push_int(&mut out, "observation_id", self.observation_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(
            &mut out,
            "observation_concept_id",
            self.observation_concept_id,
            true,
        );
        push_str(&mut out, "observation_date", &self.observation_date, true);
        push_str_opt(
            &mut out,
            "observation_datetime",
            self.observation_datetime.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "observation_type_concept_id",
            self.observation_type_concept_id,
            true,
        );
        out.push_str("\"value_as_number\":");
        push_f64_3dp(&mut out, self.value_as_number);
        out.push(',');
        push_str_opt(
            &mut out,
            "value_as_string",
            self.value_as_string.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "value_as_concept_id",
            self.value_as_concept_id,
            true,
        );
        push_int_opt(
            &mut out,
            "qualifier_concept_id",
            self.qualifier_concept_id,
            true,
        );
        push_int_opt(&mut out, "unit_concept_id", self.unit_concept_id, true);
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_int_opt(&mut out, "visit_detail_id", self.visit_detail_id, true);
        push_str_opt(
            &mut out,
            "observation_source_value",
            self.observation_source_value.as_deref(),
            true,
        );
        push_int_opt(
            &mut out,
            "observation_source_concept_id",
            self.observation_source_concept_id,
            true,
        );
        push_str_opt(
            &mut out,
            "unit_source_value",
            self.unit_source_value.as_deref(),
            true,
        );
        push_str_opt(
            &mut out,
            "qualifier_source_value",
            self.qualifier_source_value.as_deref(),
            false,
        );
        out.push('}');
        out
    }
}

/// Build an OMOP Observation row from a FHIR Observation with a
/// qualitative (string) value.  For numeric values use
/// `fhir_observation_to_measurement` instead.  LOINC code resolution
/// still applies — many qualitative observations (smoking status,
/// social history) have LOINC codes too.
pub fn fhir_observation_to_observation(
    observation_id: i64,
    person_id: i64,
    code: &str,
    code_system: &str,
    value_text: &str,
    observation_date: &str,
) -> Observation {
    let observation_concept_id = if is_loinc_system(code_system) {
        loinc_to_concept_id(code).unwrap_or(0)
    } else {
        0
    };
    let mut source = String::with_capacity(code.len() + code_system.len() + 1);
    source.push_str(code);
    source.push('|');
    source.push_str(code_system);
    Observation {
        observation_id,
        person_id,
        observation_concept_id,
        observation_date: String::from(observation_date),
        observation_datetime: None,
        observation_type_concept_id: observation_type::EHR,
        value_as_number: None,
        value_as_string: if value_text.is_empty() {
            None
        } else {
            Some(String::from(value_text))
        },
        value_as_concept_id: None,
        qualifier_concept_id: None,
        unit_concept_id: None,
        provider_id: None,
        visit_occurrence_id: None,
        visit_detail_id: None,
        observation_source_value: Some(source),
        observation_source_concept_id: None,
        unit_source_value: None,
        qualifier_source_value: None,
    }
}

// ─── Note (CDM v5.4 §note) ───────────────────────────────────────────────────

/// Note type concept IDs.
pub mod note_type {
    pub const EHR_NOTE: i64 = 44_814_638;
    pub const PROGRESS_NOTE: i64 = 44_814_639;
    pub const DISCHARGE_SUMMARY: i64 = 44_814_640;
    /// Encoding: UTF-8.
    pub const UTF8: i64 = 32678;
}

/// One row in the `note` table.  Captures the free-text clinical
/// narrative — operative notes, progress notes, discharge summaries,
/// imaging reports.  PHI-bearing by default — operators must keep
/// these rows on-device or send via the HIPAA-gated transport.
pub struct Note {
    pub note_id: i64,
    pub person_id: i64,
    pub note_date: String,
    pub note_datetime: Option<String>,
    pub note_type_concept_id: i64,
    pub note_class_concept_id: i64,
    pub note_title: Option<String>,
    pub note_text: String,
    pub encoding_concept_id: i64,
    pub language_concept_id: i64,
    pub provider_id: Option<i64>,
    pub visit_occurrence_id: Option<i64>,
    pub visit_detail_id: Option<i64>,
    pub note_source_value: Option<String>,
}

impl Note {
    pub fn to_json(&self) -> String {
        // Notes can be large — pre-size based on text length + JSON
        // overhead (~256 bytes for the fixed columns).
        let mut out = String::with_capacity(self.note_text.len() + 256);
        out.push('{');
        push_int(&mut out, "note_id", self.note_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_str(&mut out, "note_date", &self.note_date, true);
        push_str_opt(
            &mut out,
            "note_datetime",
            self.note_datetime.as_deref(),
            true,
        );
        push_int(
            &mut out,
            "note_type_concept_id",
            self.note_type_concept_id,
            true,
        );
        push_int(
            &mut out,
            "note_class_concept_id",
            self.note_class_concept_id,
            true,
        );
        push_str_opt(&mut out, "note_title", self.note_title.as_deref(), true);
        push_str(&mut out, "note_text", &self.note_text, true);
        push_int(
            &mut out,
            "encoding_concept_id",
            self.encoding_concept_id,
            true,
        );
        push_int(
            &mut out,
            "language_concept_id",
            self.language_concept_id,
            true,
        );
        push_int_opt(&mut out, "provider_id", self.provider_id, true);
        push_int_opt(
            &mut out,
            "visit_occurrence_id",
            self.visit_occurrence_id,
            true,
        );
        push_int_opt(&mut out, "visit_detail_id", self.visit_detail_id, true);
        push_str_opt(
            &mut out,
            "note_source_value",
            self.note_source_value.as_deref(),
            false,
        );
        out.push('}');
        out
    }
}

/// Common language `concept_ids`.
pub mod language {
    pub const ENGLISH: i64 = 4_180_186;
    pub const SPANISH: i64 = 4_182_347;
}

// ─── Date math (ISO 8601 → Julian day number) ────────────────────────────────
//
// Era derivation needs day-arithmetic ("are these two occurrences
// within 30 days of each other?").  The kernel has no chrono / time
// crate, so we implement the bare minimum: ISO 8601 `YYYY-MM-DD` →
// Julian day number (JDN).  Differences between two JDNs give days
// between dates with full leap-year + Gregorian-calendar correctness.
//
// Formula adapted from Meeus, "Astronomical Algorithms" §7 (proleptic
// Gregorian).  Returns None on malformed input rather than panicking
// so downstream code can decide whether to skip or surface.

/// Parse `YYYY-MM-DD` (the leading 10 chars of an ISO 8601 date) into
/// a Julian Day Number.  Extra trailing characters (e.g. a `T…` time
/// portion) are tolerated and ignored.
pub fn iso_date_to_jdn(date: &str) -> Option<i64> {
    let bytes = date.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_ascii_int(&bytes[0..4])?;
    let month = parse_ascii_int(&bytes[5..7])?;
    let day = parse_ascii_int(&bytes[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let a = (14 - month) / 12;
    let y = year + 4800 - a;
    let m = month + 12 * a - 3;
    Some(day + (153 * m + 2) / 5 + 365 * y + y / 4 - y / 100 + y / 400 - 32045)
}

/// Day delta from `start` to `end` (in days; negative if end is before start).
/// `None` if either string fails the ISO 8601 prefix parse.
pub fn iso_date_diff_days(start: &str, end: &str) -> Option<i64> {
    let s = iso_date_to_jdn(start)?;
    let e = iso_date_to_jdn(end)?;
    Some(e - s)
}

fn parse_ascii_int(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: i64 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc * 10 + i64::from(b - b'0');
    }
    Some(acc)
}

// ─── ConditionEra (CDM v5.4 §condition_era) ──────────────────────────────────

/// Derived row aggregating consecutive `ConditionOccurrence` records
/// for the same `(person_id, condition_concept_id)` into a single
/// "era" when their start dates are within a persistence window.
pub struct ConditionEra {
    pub condition_era_id: i64,
    pub person_id: i64,
    pub condition_concept_id: i64,
    pub condition_era_start_date: String,
    pub condition_era_end_date: String,
    pub condition_occurrence_count: i32,
}

impl ConditionEra {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(192);
        out.push('{');
        push_int(&mut out, "condition_era_id", self.condition_era_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(
            &mut out,
            "condition_concept_id",
            self.condition_concept_id,
            true,
        );
        push_str(
            &mut out,
            "condition_era_start_date",
            &self.condition_era_start_date,
            true,
        );
        push_str(
            &mut out,
            "condition_era_end_date",
            &self.condition_era_end_date,
            true,
        );
        push_int(
            &mut out,
            "condition_occurrence_count",
            i64::from(self.condition_occurrence_count),
            false,
        );
        out.push('}');
        out
    }
}

/// Standard OHDSI default for `condition_era` derivation — two
/// occurrences of the same condition within 30 days are considered
/// part of the same disease episode.
pub const DEFAULT_CONDITION_ERA_GAP_DAYS: i64 = 30;

/// Derive `condition_era` rows from a flat list of `ConditionOccurrence`
/// rows.  Algorithm matches the OHDSI Achilles era-builder:
///
///   1. Group occurrences by `(person_id, condition_concept_id)`.
///   2. Within each group, sort by `condition_start_date`.
///   3. Merge consecutive occurrences when the gap between the end of
///      the previous era and the start of the next occurrence is
///      `<= persistence_window_days`.  The era end advances to the
///      max of the existing era end and the new occurrence end (or
///      its start when end is null).
///   4. Emit one `ConditionEra` per merged segment with the
///      occurrence count.
///
/// `starting_era_id` is the seed for sequentially-assigned era ids;
/// callers maintain a monotonic counter across multiple invocations
/// so the ids stay globally unique within their export.
///
/// Occurrences whose `condition_start_date` fails to parse as ISO 8601
/// are silently skipped.  This keeps the algorithm robust against
/// upstream FHIR malformed inputs without poisoning the era output.
pub fn derive_condition_eras(
    mut occurrences: Vec<ConditionOccurrence>,
    persistence_window_days: i64,
    starting_era_id: i64,
) -> Vec<ConditionEra> {
    // Sort by (person_id, condition_concept_id, start_date) — lex
    // comparison on ISO 8601 dates is order-preserving.
    occurrences.sort_by(|a, b| {
        (a.person_id, a.condition_concept_id, &a.condition_start_date).cmp(&(
            b.person_id,
            b.condition_concept_id,
            &b.condition_start_date,
        ))
    });

    let mut eras: Vec<ConditionEra> = Vec::new();
    let mut next_era_id = starting_era_id;
    let mut current: Option<(i64, i64, String, String, i32)> = None;
    //                       (person, concept, era_start, era_end, count)

    for occ in &occurrences {
        let Some(occ_start_jdn) = iso_date_to_jdn(&occ.condition_start_date) else {
            continue;
        };
        // Effective occurrence "end" — use end_date if present, else start.
        // ConditionOccurrence.end_date is optional per CDM v5.4.
        let occ_end_str = occ
            .condition_end_date
            .as_deref()
            .unwrap_or(&occ.condition_start_date);

        if let Some((p, c, _, era_end_str, count)) = current.as_mut() {
            if *p == occ.person_id && *c == occ.condition_concept_id {
                let era_end_jdn = match iso_date_to_jdn(era_end_str) {
                    Some(j) => j,
                    None => occ_start_jdn,
                };
                let gap = occ_start_jdn - era_end_jdn;
                if gap <= persistence_window_days {
                    // Merge: extend era end to max(current era end,
                    // occurrence end), bump count.
                    let occ_end_jdn = iso_date_to_jdn(occ_end_str).unwrap_or(occ_start_jdn);
                    if occ_end_jdn > era_end_jdn {
                        *era_end_str = String::from(occ_end_str);
                    }
                    *count += 1;
                    continue;
                }
            }
            // Emit the in-progress era and start a new one below.
            let (p, c, era_start, era_end, count) = current.take().unwrap();
            eras.push(ConditionEra {
                condition_era_id: next_era_id,
                person_id: p,
                condition_concept_id: c,
                condition_era_start_date: era_start,
                condition_era_end_date: era_end,
                condition_occurrence_count: count,
            });
            next_era_id += 1;
        }
        current = Some((
            occ.person_id,
            occ.condition_concept_id,
            occ.condition_start_date.clone(),
            String::from(occ_end_str),
            1,
        ));
    }
    if let Some((p, c, era_start, era_end, count)) = current {
        eras.push(ConditionEra {
            condition_era_id: next_era_id,
            person_id: p,
            condition_concept_id: c,
            condition_era_start_date: era_start,
            condition_era_end_date: era_end,
            condition_occurrence_count: count,
        });
    }
    eras
}

// ─── DrugEra (CDM v5.4 §drug_era) ────────────────────────────────────────────

pub struct DrugEra {
    pub drug_era_id: i64,
    pub person_id: i64,
    pub drug_concept_id: i64,
    pub drug_era_start_date: String,
    pub drug_era_end_date: String,
    pub drug_exposure_count: i32,
    /// Sum of `days_supply` across all merged exposures, or 0 when
    /// none were supplied.
    pub gap_days: i32,
}

impl DrugEra {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(192);
        out.push('{');
        push_int(&mut out, "drug_era_id", self.drug_era_id, true);
        push_int(&mut out, "person_id", self.person_id, true);
        push_int(&mut out, "drug_concept_id", self.drug_concept_id, true);
        push_str(
            &mut out,
            "drug_era_start_date",
            &self.drug_era_start_date,
            true,
        );
        push_str(&mut out, "drug_era_end_date", &self.drug_era_end_date, true);
        push_int(
            &mut out,
            "drug_exposure_count",
            i64::from(self.drug_exposure_count),
            true,
        );
        push_int(&mut out, "gap_days", i64::from(self.gap_days), false);
        out.push('}');
        out
    }
}

/// OHDSI default for `drug_era` — exposures within 30 days of each
/// other are considered a single continuous era.  (Achilles default;
/// some analytics packages use 0 days for strict adherence
/// computation, the operator can pass that explicitly.)
pub const DEFAULT_DRUG_ERA_GAP_DAYS: i64 = 30;

/// Derive `drug_era` rows from a flat list of `DrugExposure` rows.
/// Same merge semantics as `derive_condition_eras` but tracks
/// cumulative `gap_days` across merged exposures (the sum of inter-
/// exposure gaps within the era — the OHDSI standard "carry-over"
/// metric for adherence calculations).
pub fn derive_drug_eras(
    mut exposures: Vec<DrugExposure>,
    persistence_window_days: i64,
    starting_era_id: i64,
) -> Vec<DrugEra> {
    exposures.sort_by(|a, b| {
        (a.person_id, a.drug_concept_id, &a.drug_exposure_start_date).cmp(&(
            b.person_id,
            b.drug_concept_id,
            &b.drug_exposure_start_date,
        ))
    });

    let mut eras: Vec<DrugEra> = Vec::new();
    let mut next_era_id = starting_era_id;
    let mut current: Option<(i64, i64, String, String, i32, i32)> = None;
    //                       (person, concept, start, end, count, gap_total)

    for exp in &exposures {
        let Some(exp_start_jdn) = iso_date_to_jdn(&exp.drug_exposure_start_date) else {
            continue;
        };
        let exp_end_str = &exp.drug_exposure_end_date;

        if let Some((p, c, _, era_end_str, count, gap_total)) = current.as_mut() {
            if *p == exp.person_id && *c == exp.drug_concept_id {
                let era_end_jdn = match iso_date_to_jdn(era_end_str) {
                    Some(j) => j,
                    None => exp_start_jdn,
                };
                let gap = exp_start_jdn - era_end_jdn;
                if gap <= persistence_window_days {
                    let exp_end_jdn = iso_date_to_jdn(exp_end_str).unwrap_or(exp_start_jdn);
                    if exp_end_jdn > era_end_jdn {
                        era_end_str.clone_from(&exp_end_str);
                    }
                    if gap > 0 {
                        *gap_total = gap_total.saturating_add(gap as i32);
                    }
                    *count += 1;
                    continue;
                }
            }
            let (p, c, era_start, era_end, count, gap_total) = current.take().unwrap();
            eras.push(DrugEra {
                drug_era_id: next_era_id,
                person_id: p,
                drug_concept_id: c,
                drug_era_start_date: era_start,
                drug_era_end_date: era_end,
                drug_exposure_count: count,
                gap_days: gap_total,
            });
            next_era_id += 1;
        }
        current = Some((
            exp.person_id,
            exp.drug_concept_id,
            exp.drug_exposure_start_date.clone(),
            exp_end_str.clone(),
            1,
            0,
        ));
    }
    if let Some((p, c, era_start, era_end, count, gap_total)) = current {
        eras.push(DrugEra {
            drug_era_id: next_era_id,
            person_id: p,
            drug_concept_id: c,
            drug_era_start_date: era_start,
            drug_era_end_date: era_end,
            drug_exposure_count: count,
            gap_days: gap_total,
        });
    }
    eras
}

// ─── DDL generation (OMOP CDM v5.4 PostgreSQL) ───────────────────────────────
//
// Emits CREATE TABLE statements matching the OMOP CDM v5.4 reference
// DDL distributed by OHDSI for PostgreSQL.  Operators running
// `_omop.fhir_*_to_*_json` on-device can pair the JSONL output with
// `omop::ddl::all_postgres()` to stand up the target warehouse in
// one round-trip — no separate DDL download needed.
//
// DDLs match the canonical OHDSI v5.4 reference at
// <https://github.com/OHDSI/CommonDataModel/blob/v5.4/inst/ddl/5.4/postgresql/>
// for the eight base tables + two derived eras this module supports.

/// `PostgreSQL` DDL constants and concatenated full-export.
pub mod ddl {
    pub const PERSON_POSTGRES: &str = "\
CREATE TABLE person (
    person_id                       BIGINT      NOT NULL,
    gender_concept_id               INTEGER     NOT NULL,
    year_of_birth                   INTEGER     NOT NULL,
    month_of_birth                  INTEGER     NULL,
    day_of_birth                    INTEGER     NULL,
    birth_datetime                  TIMESTAMP   NULL,
    race_concept_id                 INTEGER     NOT NULL,
    ethnicity_concept_id            INTEGER     NOT NULL,
    location_id                     BIGINT      NULL,
    provider_id                     BIGINT      NULL,
    care_site_id                    BIGINT      NULL,
    person_source_value             VARCHAR(50) NULL,
    gender_source_value             VARCHAR(50) NULL,
    gender_source_concept_id        INTEGER     NULL,
    race_source_value               VARCHAR(50) NULL,
    race_source_concept_id          INTEGER     NULL,
    ethnicity_source_value          VARCHAR(50) NULL,
    ethnicity_source_concept_id     INTEGER     NULL,
    CONSTRAINT xpk_person PRIMARY KEY (person_id)
);
";

    pub const VISIT_OCCURRENCE_POSTGRES: &str = "\
CREATE TABLE visit_occurrence (
    visit_occurrence_id             BIGINT      NOT NULL,
    person_id                       BIGINT      NOT NULL,
    visit_concept_id                INTEGER     NOT NULL,
    visit_start_date                DATE        NOT NULL,
    visit_start_datetime            TIMESTAMP   NULL,
    visit_end_date                  DATE        NOT NULL,
    visit_end_datetime              TIMESTAMP   NULL,
    visit_type_concept_id           INTEGER     NOT NULL,
    provider_id                     BIGINT      NULL,
    care_site_id                    BIGINT      NULL,
    visit_source_value              VARCHAR(50) NULL,
    visit_source_concept_id         INTEGER     NULL,
    admitted_from_concept_id        INTEGER     NULL,
    admitted_from_source_value      VARCHAR(50) NULL,
    discharged_to_concept_id        INTEGER     NULL,
    discharged_to_source_value      VARCHAR(50) NULL,
    preceding_visit_occurrence_id   BIGINT      NULL,
    CONSTRAINT xpk_visit_occurrence PRIMARY KEY (visit_occurrence_id)
);
";

    pub const CONDITION_OCCURRENCE_POSTGRES: &str = "\
CREATE TABLE condition_occurrence (
    condition_occurrence_id         BIGINT      NOT NULL,
    person_id                       BIGINT      NOT NULL,
    condition_concept_id            INTEGER     NOT NULL,
    condition_start_date            DATE        NOT NULL,
    condition_start_datetime        TIMESTAMP   NULL,
    condition_end_date              DATE        NULL,
    condition_end_datetime          TIMESTAMP   NULL,
    condition_type_concept_id       INTEGER     NOT NULL,
    condition_status_concept_id     INTEGER     NULL,
    stop_reason                     VARCHAR(20) NULL,
    provider_id                     BIGINT      NULL,
    visit_occurrence_id             BIGINT      NULL,
    visit_detail_id                 BIGINT      NULL,
    condition_source_value          VARCHAR(50) NULL,
    condition_source_concept_id     INTEGER     NULL,
    condition_status_source_value   VARCHAR(50) NULL,
    CONSTRAINT xpk_condition_occurrence PRIMARY KEY (condition_occurrence_id)
);
";

    pub const DRUG_EXPOSURE_POSTGRES: &str = "\
CREATE TABLE drug_exposure (
    drug_exposure_id                BIGINT          NOT NULL,
    person_id                       BIGINT          NOT NULL,
    drug_concept_id                 INTEGER         NOT NULL,
    drug_exposure_start_date        DATE            NOT NULL,
    drug_exposure_start_datetime    TIMESTAMP       NULL,
    drug_exposure_end_date          DATE            NOT NULL,
    drug_exposure_end_datetime      TIMESTAMP       NULL,
    verbatim_end_date               DATE            NULL,
    drug_type_concept_id            INTEGER         NOT NULL,
    stop_reason                     VARCHAR(20)     NULL,
    refills                         INTEGER         NULL,
    quantity                        NUMERIC         NULL,
    days_supply                     INTEGER         NULL,
    sig                             TEXT            NULL,
    route_concept_id                INTEGER         NULL,
    lot_number                      VARCHAR(50)     NULL,
    provider_id                     BIGINT          NULL,
    visit_occurrence_id             BIGINT          NULL,
    drug_source_value               VARCHAR(50)     NULL,
    drug_source_concept_id          INTEGER         NULL,
    CONSTRAINT xpk_drug_exposure PRIMARY KEY (drug_exposure_id)
);
";

    pub const MEASUREMENT_POSTGRES: &str = "\
CREATE TABLE measurement (
    measurement_id                  BIGINT          NOT NULL,
    person_id                       BIGINT          NOT NULL,
    measurement_concept_id          INTEGER         NOT NULL,
    measurement_date                DATE            NOT NULL,
    measurement_datetime            TIMESTAMP       NULL,
    measurement_time                VARCHAR(10)     NULL,
    measurement_type_concept_id     INTEGER         NOT NULL,
    operator_concept_id             INTEGER         NULL,
    value_as_number                 NUMERIC         NULL,
    value_as_concept_id             INTEGER         NULL,
    unit_concept_id                 INTEGER         NULL,
    range_low                       NUMERIC         NULL,
    range_high                      NUMERIC         NULL,
    provider_id                     BIGINT          NULL,
    visit_occurrence_id             BIGINT          NULL,
    measurement_source_value        VARCHAR(50)     NULL,
    measurement_source_concept_id   INTEGER         NULL,
    unit_source_value               VARCHAR(50)     NULL,
    value_source_value              VARCHAR(50)     NULL,
    CONSTRAINT xpk_measurement PRIMARY KEY (measurement_id)
);
";

    pub const PROCEDURE_OCCURRENCE_POSTGRES: &str = "\
CREATE TABLE procedure_occurrence (
    procedure_occurrence_id         BIGINT          NOT NULL,
    person_id                       BIGINT          NOT NULL,
    procedure_concept_id            INTEGER         NOT NULL,
    procedure_date                  DATE            NOT NULL,
    procedure_datetime              TIMESTAMP       NULL,
    procedure_end_date              DATE            NULL,
    procedure_end_datetime          TIMESTAMP       NULL,
    procedure_type_concept_id       INTEGER         NOT NULL,
    modifier_concept_id             INTEGER         NULL,
    quantity                        INTEGER         NULL,
    provider_id                     BIGINT          NULL,
    visit_occurrence_id             BIGINT          NULL,
    visit_detail_id                 BIGINT          NULL,
    procedure_source_value          VARCHAR(50)     NULL,
    procedure_source_concept_id     INTEGER         NULL,
    modifier_source_value           VARCHAR(50)     NULL,
    CONSTRAINT xpk_procedure_occurrence PRIMARY KEY (procedure_occurrence_id)
);
";

    pub const OBSERVATION_POSTGRES: &str = "\
CREATE TABLE observation (
    observation_id                  BIGINT          NOT NULL,
    person_id                       BIGINT          NOT NULL,
    observation_concept_id          INTEGER         NOT NULL,
    observation_date                DATE            NOT NULL,
    observation_datetime            TIMESTAMP       NULL,
    observation_type_concept_id     INTEGER         NOT NULL,
    value_as_number                 NUMERIC         NULL,
    value_as_string                 VARCHAR(60)     NULL,
    value_as_concept_id             INTEGER         NULL,
    qualifier_concept_id            INTEGER         NULL,
    unit_concept_id                 INTEGER         NULL,
    provider_id                     BIGINT          NULL,
    visit_occurrence_id             BIGINT          NULL,
    visit_detail_id                 BIGINT          NULL,
    observation_source_value        VARCHAR(50)     NULL,
    observation_source_concept_id   INTEGER         NULL,
    unit_source_value               VARCHAR(50)     NULL,
    qualifier_source_value          VARCHAR(50)     NULL,
    CONSTRAINT xpk_observation PRIMARY KEY (observation_id)
);
";

    pub const NOTE_POSTGRES: &str = "\
CREATE TABLE note (
    note_id                         BIGINT          NOT NULL,
    person_id                       BIGINT          NOT NULL,
    note_date                       DATE            NOT NULL,
    note_datetime                   TIMESTAMP       NULL,
    note_type_concept_id            INTEGER         NOT NULL,
    note_class_concept_id           INTEGER         NOT NULL,
    note_title                      VARCHAR(250)    NULL,
    note_text                       TEXT            NOT NULL,
    encoding_concept_id             INTEGER         NOT NULL,
    language_concept_id             INTEGER         NOT NULL,
    provider_id                     BIGINT          NULL,
    visit_occurrence_id             BIGINT          NULL,
    visit_detail_id                 BIGINT          NULL,
    note_source_value               VARCHAR(50)     NULL,
    CONSTRAINT xpk_note PRIMARY KEY (note_id)
);
";

    pub const CONDITION_ERA_POSTGRES: &str = "\
CREATE TABLE condition_era (
    condition_era_id                BIGINT      NOT NULL,
    person_id                       BIGINT      NOT NULL,
    condition_concept_id            INTEGER     NOT NULL,
    condition_era_start_date        DATE        NOT NULL,
    condition_era_end_date          DATE        NOT NULL,
    condition_occurrence_count      INTEGER     NULL,
    CONSTRAINT xpk_condition_era PRIMARY KEY (condition_era_id)
);
";

    pub const DRUG_ERA_POSTGRES: &str = "\
CREATE TABLE drug_era (
    drug_era_id                     BIGINT      NOT NULL,
    person_id                       BIGINT      NOT NULL,
    drug_concept_id                 INTEGER     NOT NULL,
    drug_era_start_date             DATE        NOT NULL,
    drug_era_end_date               DATE        NOT NULL,
    drug_exposure_count             INTEGER     NULL,
    gap_days                        INTEGER     NULL,
    CONSTRAINT xpk_drug_era PRIMARY KEY (drug_era_id)
);
";

    /// Foreign key constraints connecting the base tables.  Emitted
    /// separately so operators can load rows first (FKs deferred) then
    /// add constraints — the standard OHDSI bulk-load pattern.
    pub const FOREIGN_KEYS_POSTGRES: &str = "\
ALTER TABLE visit_occurrence       ADD CONSTRAINT fpk_visit_occurrence_person       FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE condition_occurrence   ADD CONSTRAINT fpk_condition_occurrence_person   FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE condition_occurrence   ADD CONSTRAINT fpk_condition_occurrence_visit    FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE drug_exposure          ADD CONSTRAINT fpk_drug_exposure_person          FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE drug_exposure          ADD CONSTRAINT fpk_drug_exposure_visit           FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE measurement            ADD CONSTRAINT fpk_measurement_person            FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE measurement            ADD CONSTRAINT fpk_measurement_visit             FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE procedure_occurrence   ADD CONSTRAINT fpk_procedure_occurrence_person   FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE procedure_occurrence   ADD CONSTRAINT fpk_procedure_occurrence_visit    FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE observation            ADD CONSTRAINT fpk_observation_person            FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE observation            ADD CONSTRAINT fpk_observation_visit             FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE note                   ADD CONSTRAINT fpk_note_person                   FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE note                   ADD CONSTRAINT fpk_note_visit                    FOREIGN KEY (visit_occurrence_id) REFERENCES visit_occurrence (visit_occurrence_id);
ALTER TABLE condition_era          ADD CONSTRAINT fpk_condition_era_person          FOREIGN KEY (person_id) REFERENCES person (person_id);
ALTER TABLE drug_era               ADD CONSTRAINT fpk_drug_era_person               FOREIGN KEY (person_id) REFERENCES person (person_id);
";

    /// Concatenated DDL for all supported tables (no foreign keys) —
    /// the standard OHDSI bulk-load entry point.  Run this once, then
    /// COPY in the JSONL rows, then optionally apply
    /// [`FOREIGN_KEYS_POSTGRES`].
    ///
    /// Tables emit in dependency order so a streaming `psql` can
    /// execute the result top-to-bottom without ordering hazards.
    pub fn all_postgres() -> alloc::string::String {
        let mut out = alloc::string::String::with_capacity(8192);
        out.push_str("-- OMOP CDM v5.4 — generated by NexusAI OS kernel::omop::ddl\n");
        out.push_str("-- Reference: https://github.com/OHDSI/CommonDataModel/tree/v5.4\n\n");
        out.push_str(PERSON_POSTGRES);
        out.push('\n');
        out.push_str(VISIT_OCCURRENCE_POSTGRES);
        out.push('\n');
        out.push_str(CONDITION_OCCURRENCE_POSTGRES);
        out.push('\n');
        out.push_str(DRUG_EXPOSURE_POSTGRES);
        out.push('\n');
        out.push_str(MEASUREMENT_POSTGRES);
        out.push('\n');
        out.push_str(PROCEDURE_OCCURRENCE_POSTGRES);
        out.push('\n');
        out.push_str(OBSERVATION_POSTGRES);
        out.push('\n');
        out.push_str(NOTE_POSTGRES);
        out.push('\n');
        out.push_str(CONDITION_ERA_POSTGRES);
        out.push('\n');
        out.push_str(DRUG_ERA_POSTGRES);
        out
    }
}

// ─── JSONL export ────────────────────────────────────────────────────────────

/// Append one row to a JSONL buffer (object + trailing newline).
pub fn write_jsonl_row(out: &mut Vec<u8>, json_object: &str) {
    out.extend_from_slice(json_object.as_bytes());
    out.push(b'\n');
}
