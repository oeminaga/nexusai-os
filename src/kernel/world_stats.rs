//! Agent world model, learned layer v1: calibrated per-tool success (2026-12-02).
//!
//! Pure leaf: `alloc` + `json_lite`; host tests in `tests/world_model_tests.rs`.
//! Plan Task 8.  The shipped prior and the "ask" threshold come from
//! `.agents/nexusai/world/thresholds.json`, written on the host by
//! `tools/world_calibrate.py` (risk-controlled threshold, Learn-then-Test
//! style) and shipped inside the image, so they change only with a signed
//! image / OTA.  NOTHING here is a Rust literal.
//!
//! On the device, this boot's own outcomes are added to the shipped counts,
//! but their weight is CAPPED at the shipped sample size: the device can
//! move an estimate at most half-way from what was validated, never replace
//! it (regulatory rationale in the spec: no continuously-learning device has
//! been authorized; on-device change stays bounded and reviewable).  The
//! counts are RAM-only and reset at boot.
//!
//! The estimate ranks and asks; it never refuses (only a symbolic FAIL can).
//! Integer arithmetic throughout (milli-probabilities), so host and device
//! agree exactly.

use super::json_lite::{self, Value as Json};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prior {
    pub ok: u32,
    pub n: u32,
    pub dur_p50_ms: u32,
    pub dur_p90_ms: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Thresholds {
    pub min_n: u32,
    pub ask_below_milli: u32,
    pub tools: Vec<(String, Prior)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Act,
    Ask,
    Insufficient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    pub p_ok_milli: u32,
    /// Effective sample size (shipped + capped device evidence).
    pub n: u32,
    pub dur_p50_ms: u32,
    pub dur_p90_ms: u32,
    pub verdict: Verdict,
}

/// This boot's outcomes per tool: (tool, ok, n).
#[derive(Clone, Debug, Default)]
pub struct DeviceCounts {
    rows: Vec<(String, u32, u32)>,
}

impl DeviceCounts {
    pub fn record(&mut self, tool: &str, ok: bool) {
        match self.rows.iter_mut().find(|(t, _, _)| t == tool) {
            Some((_, o, n)) => {
                *o = o.saturating_add(u32::from(ok));
                *n = n.saturating_add(1);
            }
            None => self.rows.push((tool.to_string(), u32::from(ok), 1)),
        }
    }

    pub fn get(&self, tool: &str) -> (u32, u32) {
        self.rows
            .iter()
            .find(|(t, _, _)| t == tool)
            .map_or((0, 0), |(_, o, n)| (*o, *n))
    }
}

fn num(v: Option<&Json>) -> Result<u32, &'static str> {
    let x = v.and_then(Json::as_f32).ok_or("WS02 field")?;
    if !(0.0..=4.0e9).contains(&x) || x != (x as u32) as f32 {
        return Err("WS02 field");
    }
    Ok(x as u32)
}

impl Thresholds {
    /// Stable codes: `WS01` JSON/version, `WS02` bad field, `WS03` bad prior.
    pub fn parse(text: &str) -> Result<Thresholds, &'static str> {
        let root = json_lite::parse(text).map_err(|_| "WS01 json")?;
        if root.get("version").and_then(Json::as_f32) != Some(1.0) {
            return Err("WS01 version");
        }
        let min_n = num(root.get("min_n"))?;
        let ask_below_milli = num(root.get("ask_below_milli"))?;
        if ask_below_milli > 1010 {
            return Err("WS02 field");
        }
        let mut tools = Vec::new();
        for (name, t) in root
            .get("tools")
            .and_then(Json::as_obj)
            .ok_or("WS02 field")?
        {
            let p = Prior {
                ok: num(t.get("ok"))?,
                n: num(t.get("n"))?,
                dur_p50_ms: num(t.get("dur_p50_ms"))?,
                dur_p90_ms: num(t.get("dur_p90_ms"))?,
            };
            if p.ok > p.n || p.dur_p50_ms > p.dur_p90_ms {
                return Err("WS03 prior");
            }
            tools.push((name.clone(), p));
        }
        Ok(Thresholds {
            min_n,
            ask_below_milli,
            tools,
        })
    }

    pub fn prior(&self, tool: &str) -> Option<Prior> {
        self.tools.iter().find(|(t, _)| t == tool).map(|(_, p)| *p)
    }

    /// Estimate for `tool`; `None` when the tool has no shipped prior.
    pub fn estimate(&self, dev: &DeviceCounts, tool: &str) -> Option<Estimate> {
        let p = self.prior(tool)?;
        let (dok, dn) = dev.get(tool);
        // Cap device evidence at the shipped sample size (scale ok alike).
        let n_eff = dn.min(p.n);
        let ok_eff = if dn == 0 {
            0
        } else {
            (u64::from(dok) * u64::from(n_eff) / u64::from(dn)) as u32
        };
        let n = p.n + n_eff;
        let ok = p.ok + ok_eff;
        let p_ok_milli = ((u64::from(ok) + 1) * 1000 / (u64::from(n) + 2)) as u32;
        let verdict = if p.n < self.min_n {
            Verdict::Insufficient
        } else if p_ok_milli < self.ask_below_milli {
            Verdict::Ask
        } else {
            Verdict::Act
        };
        Some(Estimate {
            p_ok_milli,
            n,
            dur_p50_ms: p.dur_p50_ms,
            dur_p90_ms: p.dur_p90_ms,
            verdict,
        })
    }
}
