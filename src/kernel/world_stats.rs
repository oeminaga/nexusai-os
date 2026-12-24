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
    pub args: Vec<ArgPrior>,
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

/// Counts for one tool with one kind of argument (`world_features::arg_class`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgPrior {
    pub tool: String,
    pub arg: String,
    pub ok: u32,
    pub n: u32,
}

/// Whether a run says how well a plan step with this tool works.  A typed
/// `agent workflow run` only queues a job, a plan step runs it, so the typed
/// one says nothing (`tools/world_calibrate.py is_evidence`, same rule).
pub fn is_evidence(tool: &str, plan: bool) -> bool {
    plan || !tool.starts_with("agent_workflow_")
}

/// Rows the tool's own rate counts for in an argument class's estimate.
const TOOL_WEIGHT: u32 = 2;

/// This boot's outcomes per tool and argument class: (tool, arg, ok, n).
#[derive(Clone, Debug, Default)]
pub struct DeviceCounts {
    rows: Vec<(String, String, u32, u32)>,
}

impl DeviceCounts {
    /// Only a step that ran and that no declared precondition ruled out
    /// belongs here: a refusal is the tier rule's, a false precondition the
    /// symbolic layer's, and neither says how reliable the tool is.
    pub fn record(&mut self, tool: &str, arg: &str, ok: bool) {
        match self
            .rows
            .iter_mut()
            .find(|(t, a, _, _)| t == tool && a == arg)
        {
            Some((_, _, o, n)) => {
                *o = o.saturating_add(u32::from(ok));
                *n = n.saturating_add(1);
            }
            None => self
                .rows
                .push((tool.to_string(), arg.to_string(), u32::from(ok), 1)),
        }
    }

    /// (ok, n) for `tool`, over every argument class or just `arg`.
    pub fn get(&self, tool: &str, arg: Option<&str>) -> (u32, u32) {
        self.rows
            .iter()
            .filter(|(t, a, _, _)| t == tool && arg.is_none_or(|x| x == a))
            .fold((0, 0), |(ok, n), (_, _, o, m)| {
                (ok.saturating_add(*o), n.saturating_add(*m))
            })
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
        let mut args = Vec::new();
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
            if let Some(cells) = t.get("args") {
                for (arg, c) in cells.as_obj().ok_or("WS02 field")? {
                    let c = ArgPrior {
                        tool: name.clone(),
                        arg: arg.clone(),
                        ok: num(c.get("ok"))?,
                        n: num(c.get("n"))?,
                    };
                    if c.ok > c.n || c.n > p.n {
                        return Err("WS03 prior");
                    }
                    args.push(c);
                }
            }
            tools.push((name.clone(), p));
        }
        Ok(Thresholds {
            min_n,
            ask_below_milli,
            tools,
            args,
        })
    }

    pub fn prior(&self, tool: &str) -> Option<Prior> {
        self.tools.iter().find(|(t, _)| t == tool).map(|(_, p)| *p)
    }

    /// Estimate for `tool` called with an argument of class `arg`; `None`
    /// when the tool has no shipped prior.
    ///
    /// The tool's rate is `(ok + 1) / (n + 2)`.  The class's rate is
    /// `(ok + 2 * tool rate) / (n + 2)`: with no rows of its own it is the
    /// tool's, and each row moves it towards what that kind of argument did.
    pub fn estimate(&self, dev: &DeviceCounts, tool: &str, arg: &str) -> Option<Estimate> {
        let p = self.prior(tool)?;
        // Device evidence never weighs more than the shipped rows (ok is
        // scaled alike), at either level.
        let with_dev = |ok: u32, n: u32, (dok, dn): (u32, u32)| {
            let add = dn.min(n);
            let add_ok = if dn == 0 {
                0
            } else {
                (u64::from(dok) * u64::from(add) / u64::from(dn)) as u32
            };
            (ok + add_ok, n + add)
        };
        let (ok, mut n) = with_dev(p.ok, p.n, dev.get(tool, None));
        let mut p_ok_milli = ((u64::from(ok) + 1) * 1000 / (u64::from(n) + 2)) as u32;
        if let Some(c) = self.args.iter().find(|c| c.tool == tool && c.arg == arg) {
            let (cok, cn) = with_dev(c.ok, c.n, dev.get(tool, Some(arg)));
            p_ok_milli = ((u64::from(cok) * 1000 + u64::from(TOOL_WEIGHT * p_ok_milli))
                / u64::from(cn + TOOL_WEIGHT)) as u32;
            n = cn;
        }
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
