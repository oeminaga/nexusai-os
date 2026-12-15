//! Sensor profiles (2026-12-01, sensor sources): what the wizard may tell the
//! operator about a specific sensor PRODUCT - above all its wiring.
//!
//! A profile is DATA written by the product's vendor, validated by the same
//! rules here, in `tools/nxss_check.py --profile` (held to this module by
//! `tests/fixtures/sensor_profile/`) and in the image build, and REVIEWED
//! and signed by the device owner before it counts.  The kernel authors none
//! of it, and the on-device model never writes wiring text (AGENTS.md: data,
//! not Rust literals; ISO 14971 - a wrong pin on a clinical device).
//!
//! File: one JSON array of objects,
//! `{"id", "label", "vendor", "model", "steps": [..], "review": {"signer",
//! "date"}}`.  `vendor` and `model` are what the sensor sends in its
//! description; they tie a profile to a product.  `review` is `{}` or has
//! both fields; only a reviewed profile's steps are shown as instructions.
//!
//! Pure leaf: `alloc` + `json_lite`; the host test crate mounts it.
#![allow(dead_code)]

use super::json_lite::{self, Value};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const MAX_PROFILES: usize = 64;
pub const MAX_STEPS: usize = 8;
pub const MAX_STEP_LEN: usize = 200;
pub const MAX_ID: usize = 24;
pub const MAX_FIELD: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub label: String,
    pub vendor: String,
    pub model: String,
    pub steps: Vec<String>,
    /// Signed off by the device owner.  Only then are the steps instructions.
    pub reviewed: bool,
    pub signer: String,
    pub date: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileError {
    pub code: &'static str,
    /// Which entry (0-based) or `usize::MAX` for the file as a whole.
    pub index: usize,
}

fn err(code: &'static str, index: usize) -> ProfileError {
    ProfileError { code, index }
}

fn printable(s: &str) -> bool {
    s.bytes().all(|b| (0x20..0x7F).contains(&b))
}

fn short(v: &Value, key: &str, max: usize) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= max && printable(s))
        .map(ToString::to_string)
}

fn date_ok(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// Parse and validate a whole profile file.  One bad entry rejects the file:
/// a half-trusted list is worse than none.
pub fn parse(json: &str) -> Result<Vec<Profile>, ProfileError> {
    let root = json_lite::parse(json).map_err(|_| err("bad-json", usize::MAX))?;
    let arr = root
        .as_arr()
        .ok_or_else(|| err("not-an-array", usize::MAX))?;
    if arr.len() > MAX_PROFILES {
        return Err(err("too-many", usize::MAX));
    }
    let mut out: Vec<Profile> = Vec::with_capacity(arr.len());
    for (i, v) in arr.iter().enumerate() {
        if v.as_obj().is_none() {
            return Err(err("not-an-object", i));
        }
        let id = short(v, "id", MAX_ID).ok_or_else(|| err("bad-id", i))?;
        if !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(err("bad-id", i));
        }
        if out.iter().any(|p| p.id == id) {
            return Err(err("duplicate-id", i));
        }
        let label = short(v, "label", 60).ok_or_else(|| err("bad-label", i))?;
        // What the sensor sends in its description: no comma (text form).
        let vendor = short(v, "vendor", MAX_FIELD).ok_or_else(|| err("bad-vendor", i))?;
        let model = short(v, "model", MAX_FIELD).ok_or_else(|| err("bad-model", i))?;
        if vendor.contains(',') || model.contains(',') {
            return Err(err("comma-in-name", i));
        }
        if out.iter().any(|p| p.vendor == vendor && p.model == model) {
            return Err(err("duplicate-product", i));
        }
        let steps_v = v
            .get("steps")
            .and_then(Value::as_arr)
            .ok_or_else(|| err("bad-steps", i))?;
        if steps_v.is_empty() || steps_v.len() > MAX_STEPS {
            return Err(err("bad-steps", i));
        }
        let mut steps = Vec::with_capacity(steps_v.len());
        for s in steps_v {
            let t = s
                .as_str()
                .filter(|t| !t.is_empty() && t.len() <= MAX_STEP_LEN && printable(t))
                .ok_or_else(|| err("bad-step", i))?;
            steps.push(t.to_string());
        }
        let review = v.get("review").ok_or_else(|| err("bad-review", i))?;
        let obj = review.as_obj().ok_or_else(|| err("bad-review", i))?;
        let (signer, date, reviewed) = match obj.len() {
            0 => (String::new(), String::new(), false),
            2 => {
                let signer = short(review, "signer", 80).ok_or_else(|| err("bad-review", i))?;
                let date = short(review, "date", 10).ok_or_else(|| err("bad-review", i))?;
                if !date_ok(&date) {
                    return Err(err("bad-review", i));
                }
                (signer, date, true)
            }
            _ => return Err(err("bad-review", i)),
        };
        out.push(Profile {
            id,
            label,
            vendor,
            model,
            steps,
            reviewed,
            signer,
            date,
        });
    }
    Ok(out)
}

/// The profile for a product as the sensor describes itself.
pub fn find<'a>(profiles: &'a [Profile], vendor: &str, model: &str) -> Option<&'a Profile> {
    profiles
        .iter()
        .find(|p| p.vendor == vendor && p.model == model)
}
