//! Agent world model: live snapshot + `agent world` console verb (2026-12-02).
//!
//! Glue over the pure leaves `world_fact` / `world_sim`.  Plan
//! `docs/superpowers/plans/2026-12-01-agent-world-model.md` Task 4.
//!
//! * The vocabulary is read from the embedded agentic seed
//!   (`world/facts.json`), never a Rust literal.
//! * Read-only: no FS writes, no hardware access, no new locks.  Every
//!   status source used here is a plain read of cooperative single-core
//!   state (`net_state`, `FS`, `ENGINE` are `UnsafeCell` globals, autonomy
//!   is an atomic), so a snapshot can never wait on the LLM or the FS.
//! * A fact whose source is locked or was never read is `unknown` (spec:
//!   unknown is never a failure).  A header bus or a bed the device does not
//!   have is simply absent.
//! * PHI: no builder reads a vital-sign value; `vitals.*` facts can only be
//!   source symbols (the vocabulary loader refuses anything else, WF09).

use super::agent_control;
use super::agentic_seed;
use super::fs;
use super::llm_engine;
use super::net;
use super::net_route::ConfigSource;
use super::world_fact::{FactType, Snapshot, Value, Vocab};
use super::world_sim::{self, StepVerdict, ToolModel};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

pub const FACTS_PATH: &str = "world/facts.json";

pub const THRESHOLDS_PATH: &str = "world/thresholds.json";

/// This boot's tool outcomes (learned layer v1, plan Task 8).  RAM-only:
/// on-device evidence is capped and never persisted (`world_stats.rs`).
static DEVICE_COUNTS: spin::Mutex<Option<super::world_stats::DeviceCounts>> =
    spin::Mutex::new(None);

/// The shipped prior + threshold, or why not (`WS00 missing` when the image
/// carries none).
pub fn thresholds() -> Result<super::world_stats::Thresholds, &'static str> {
    let raw = agentic_seed::lookup(agentic_seed::SEED, THRESHOLDS_PATH).ok_or("WS00 missing")?;
    let text = core::str::from_utf8(raw).map_err(|_| "WS01 json")?;
    super::world_stats::Thresholds::parse(text)
}

/// One-line estimate for `tool`, e.g. `p_ok 0.94 n=212 ~3 ms`, plus
/// `-> ask` / `(insufficient data)`.  Empty when there is no prior.
pub fn estimate_text(th: &super::world_stats::Thresholds, tool: &str, arg: &str) -> String {
    use super::world_stats::Verdict;
    let est = {
        let guard = DEVICE_COUNTS.lock();
        let empty = super::world_stats::DeviceCounts::default();
        th.estimate(guard.as_ref().unwrap_or(&empty), tool, arg)
    };
    let Some(e) = est else {
        return String::new();
    };
    alloc::format!(
        "p_ok {}.{:03} n={} ~{} ms{}",
        e.p_ok_milli / 1000,
        e.p_ok_milli % 1000,
        e.n,
        e.dur_p50_ms,
        match e.verdict {
            Verdict::Act => "",
            Verdict::Ask => " -> ask",
            Verdict::Insufficient => " (insufficient data)",
        }
    )
}

/// `agent world enforce on|off` — RAM-only, default OFF (spec: advisory
/// until the bench shows no false refusals).
static ENFORCE: AtomicBool = AtomicBool::new(false);

pub fn enforce() -> bool {
    ENFORCE.load(Ordering::Acquire)
}

/// The shipped vocabulary, or the stable `WFxx` code it was refused with.
pub fn vocab() -> Result<Vocab, &'static str> {
    let raw = agentic_seed::lookup(agentic_seed::SEED, FACTS_PATH).ok_or("WF00 missing")?;
    let text = core::str::from_utf8(raw).map_err(|_| "WF01")?;
    Vocab::parse(text).map_err(|e| e.code())
}

fn sym(s: &str) -> Value {
    Value::Sym(String::from(s))
}

/// Build the live snapshot.  Facts the vocabulary does not declare are
/// skipped (`set` refuses them), so the builders and the data can move
/// independently.
pub fn snapshot(v: &Vocab) -> Snapshot {
    let mut s = Snapshot::new();
    // Every unparameterised fact starts unknown; builders overwrite.
    for d in &v.defs {
        if d.param.is_none() {
            let _ = s.set(v, &d.prefix, Value::Unknown);
        }
    }
    let mut put = |k: &str, val: Value| {
        let _ = s.set(v, k, val);
    };

    put(
        "net.link",
        sym(if net::link_is_up() { "up" } else { "down" }),
    );
    put(
        "net.addr",
        match net::ipv4_config_source() {
            ConfigSource::Dhcp => sym("dhcp"),
            ConfigSource::Static | ConfigSource::BuildDefault | ConfigSource::QemuFallback => {
                sym("static")
            }
            ConfigSource::None => sym("none"),
            // Self-assigned 169.254/16: neither leased nor configured.
            ConfigSource::LinkLocal => Value::Unknown,
        },
    );

    let mounted = !matches!(
        fs::mount_outcome(),
        fs::MountOutcome::NotAttempted | fs::MountOutcome::Degraded(_)
    );
    put("fs.mounted", Value::Bool(mounted));
    if mounted {
        let (_, _, used, total) = fs::capacity_summary();
        let free_mb = total.saturating_sub(used) / (1024 * 1024);
        put(
            "fs.free_mb",
            Value::Count(u32::try_from(free_mb).unwrap_or(u32::MAX)),
        );
    }

    put(
        "fs.recordings",
        if mounted {
            Value::Bool(matches!(
                fs::stat_path("/rec"),
                Ok((fs::NodeType::Directory, _))
            ))
        } else {
            Value::Unknown
        },
    );
    put("storage.sd", Value::Bool(cfg!(feature = "blk-tf-sdmmc")));
    put(
        "net.time_synced",
        Value::Bool(super::wallclock::quality() == super::time_policy::TimeQuality::Ntp),
    );

    put(
        "llm.selected",
        // A model opened by its path is loaded without being selected.
        Value::Bool(
            super::llm_runtime::selected_model_entry().is_some() || llm_engine::is_loaded(),
        ),
    );
    put(
        "llm.slot(moe).loaded",
        Value::Bool(llm_engine::live_model_is_moe()),
    );
    put(
        "llm.remote.active",
        match super::llm_remote::configured_if_known() {
            Some(c) => Value::Bool(c && super::llm_runtime::priority().allows_remote()),
            None => Value::Unknown,
        },
    );
    put(
        "rag.chunks",
        Value::Count(u32::try_from(super::rag::chunk_count()).unwrap_or(u32::MAX)),
    );

    #[cfg(feature = "usb-mtp")]
    put(
        "usb.share",
        sym(if !super::usb_export::sharing_enabled() {
            "off"
        } else if super::usb_export::gadget_running() {
            "serving"
        } else {
            "ready"
        }),
    );
    #[cfg(not(feature = "usb-mtp"))]
    put("usb.share", sym("off"));
    for (name, on) in super::hw_bus::try_enabled().unwrap_or_default() {
        put(&alloc::format!("bus({name}).enabled"), Value::Bool(on));
    }
    if let Some(s) = super::sensor_svc::world_source() {
        put("sensor.source", sym(s));
    }
    if let Some((beds, recorded)) = super::vitals::try_sources() {
        use super::vitals_bus::Origin;
        for (i, from) in beds {
            let key = if i == 0 {
                String::from("vitals.source(local)")
            } else {
                alloc::format!("vitals.source(bed{i})")
            };
            put(
                &key,
                sym(match from {
                    None => "none",
                    Some(Origin::Sim) => "sim",
                    Some(Origin::Sensor) => "sensor-unverified",
                    Some(Origin::Device) => "device",
                }),
            );
        }
        put("vitals.recorded", Value::Bool(recorded));
    }
    #[cfg(feature = "safety-link")]
    put(
        "safety.link",
        sym(if super::safety_link_svc::device_active() {
            "up"
        } else {
            "down"
        }),
    );
    #[cfg(not(feature = "safety-link"))]
    put("safety.link", sym("absent"));
    put(
        "camera.capturing",
        Value::Bool(crate::drivers::camera::info().is_some()),
    );
    put("agent.enabled", Value::Bool(agent_control::is_enabled()));
    put(
        "agent.worker",
        sym(if agent_control::worker_busy() {
            "busy"
        } else {
            "idle"
        }),
    );
    put(
        "firewall.lockdown",
        Value::Bool(agent_control::lockdown_active()),
    );

    put(
        "llm.slot(primary).loaded",
        Value::Bool(llm_engine::is_loaded()),
    );
    put(
        "llm.slot(planner).loaded",
        Value::Bool(llm_engine::planner_model_loaded()),
    );
    put(
        "llm.slot(coder).loaded",
        Value::Bool(llm_engine::coder_model_loaded()),
    );

    put(
        "agent.autonomy",
        sym(agent_control::current_autonomy_label()),
    );
    s
}

/// A registered tool's world model; `None` when the tool declares nothing
/// or its declaration no longer fits the vocabulary (logged by the caller
/// as `NoModel`, never a refusal).
pub fn tool_model(v: &Vocab, tool: &str) -> Result<Option<ToolModel>, &'static str> {
    let t = super::agent_registry::find_tool(tool).ok_or("no such tool")?;
    tool_model_of(v, &t)
}

/// [`tool_model`] for a manifest the caller already holds.  Callers that run
/// INSIDE `agent_registry::with` (the planner prompt assembly) must use this:
/// `find_tool` takes the same spin lock again and never returns (QEMU
/// 2026-12-04: `llm planner open` spun at 100% CPU in the plan-prefix warm
/// once tool manifests declared preconditions).
pub fn tool_model_of(
    v: &Vocab,
    t: &super::agent_manifest::ToolManifest,
) -> Result<Option<ToolModel>, &'static str> {
    if !t.world.declared && t.world.preconditions.is_empty() {
        return Ok(None);
    }
    let pre: Vec<&str> = t.world.preconditions.iter().map(String::as_str).collect();
    let eff: Vec<(&str, bool)> = t
        .world
        .effects
        .iter()
        .map(|(e, w)| (e.as_str(), *w))
        .collect();
    world_sim::tool_model(v, &pre, &eff)
        .map(Some)
        .map_err(|e| e.code())
}

/// The autonomy rule for one step: `Some(level it needs)` when the current
/// level will refuse it.
pub type Gate = Option<&'static str>;

fn verdict_line(
    out: &mut String,
    i: usize,
    tool: &str,
    m: Option<&ToolModel>,
    v: &StepVerdict,
    gate: Gate,
) {
    let _ = write!(out, "  step {} {tool}: ", i + 1);
    match v {
        StepVerdict::Ok => out.push_str("ok"),
        StepVerdict::OkPending => out.push_str("ok (relies on an eventual effect)"),
        StepVerdict::NoModel => out.push_str("no model"),
        StepVerdict::Denied => {
            let _ = write!(
                out,
                "FAIL needs autonomy {} (now {})",
                gate.unwrap_or("full"),
                agent_control::current_autonomy_label()
            );
        }
        StepVerdict::Unchecked { cond } | StepVerdict::Fail { cond, .. } => {
            let c = m.and_then(|m| m.pre.get(*cond));
            let (head, tail) = if matches!(v, StepVerdict::Fail { .. }) {
                ("FAIL needs ", "")
            } else {
                ("unchecked ", " (fact unknown)")
            };
            out.push_str(head);
            if let Some(c) = c {
                out.push_str(&c.key);
                out.push_str(match c.op {
                    world_sim::Op::Eq => " = ",
                    world_sim::Op::Ne => " != ",
                    world_sim::Op::Ge => " >= ",
                });
                c.value.render(out);
            }
            if let StepVerdict::Fail { now, .. } = v {
                out.push_str(" (now ");
                now.render(out);
                out.push(')');
            }
            out.push_str(tail);
        }
    }
}

/// `agent world facts`: the vocabulary, one line per fact.
fn list_facts(v: &Vocab, out: &mut dyn FnMut(&str)) {
    for d in &v.defs {
        let ty = match &d.ty {
            FactType::Bool => "bool",
            FactType::Count => "count",
            FactType::Text => "text",
            FactType::Enum(_) => "enum",
        };
        let key = if d.param.is_some() {
            alloc::format!("{}(*){}", d.prefix, d.suffix)
        } else {
            d.prefix.clone()
        };
        out(&alloc::format!("  {key:<28} {ty:<5} {}", d.desc));
    }
}

/// `agent world [show|check <tool>...|enforce [on|off]|facts]`.
///
/// `gate` answers the autonomy rule for a tool as a plan step.
pub fn cli(args: &str, gate: &dyn Fn(&str) -> Gate, out: &mut dyn FnMut(&str)) {
    let mut it = args.split_whitespace();
    let verb = it.next().unwrap_or("show");
    let v = match vocab() {
        Ok(v) => v,
        Err(code) => {
            out(&alloc::format!("world: vocabulary unavailable ({code})"));
            return;
        }
    };
    // The checks watch the agent, so the agent may not switch them.
    if matches!(verb, "enforce" | "log" | "prompt" | "devices")
        && args.split_whitespace().nth(1).is_some()
        && super::python::script_origin_is_agent()
    {
        out("world: denied: only the operator can change this");
        return;
    }
    match verb {
        "show" => {
            let s = snapshot(&v);
            let mut text = String::new();
            s.canonical(&mut text);
            for line in text.lines() {
                out(line);
            }
            out(&alloc::format!(
                "world: {} facts, enforce {}",
                s.len(),
                if enforce() { "on" } else { "off" }
            ));
        }
        "facts" => list_facts(&v, out),
        "check" => {
            let tools: Vec<&str> = it.collect();
            if tools.is_empty() {
                out("world: usage agent world check <tool> [<tool> ...]");
                return;
            }
            let mut models: Vec<Option<ToolModel>> = Vec::with_capacity(tools.len());
            for t in &tools {
                match tool_model(&v, t) {
                    Ok(m) => models.push(m),
                    Err(e) => {
                        out(&alloc::format!("world: {t}: {e}"));
                        return;
                    }
                }
            }
            let snap = snapshot(&v);
            let refs: Vec<Option<&ToolModel>> = models.iter().map(Option::as_ref).collect();
            let gates: Vec<Gate> = tools.iter().map(|t| gate(t)).collect();
            let denied: Vec<bool> = gates.iter().map(Option::is_some).collect();
            let verdicts = world_sim::simulate_gated(&snap, &v, &refs, &denied);
            let mut fails = 0;
            let th = thresholds().ok();
            for (i, vd) in verdicts.iter().enumerate() {
                let mut line = String::new();
                verdict_line(&mut line, i, tools[i], refs[i], vd, gates[i]);
                if let Some(th) = &th {
                    let est = estimate_text(th, tools[i], "");
                    if !est.is_empty() {
                        line.push_str("; ");
                        line.push_str(&est);
                    }
                }
                out(&line);
                fails += usize::from(vd.blocks_when_enforced());
            }
            out(&alloc::format!(
                "world: {} step(s), {fails} fail; enforce {}{}",
                verdicts.len(),
                if enforce() { "on" } else { "off" },
                if fails > 0 && enforce() {
                    " -> this plan would be refused"
                } else {
                    ""
                }
            ));
        }
        "enforce" => match it.next() {
            Some("on") => {
                ENFORCE.store(true, Ordering::Release);
                out("world: enforce on (RAM only; a plan with a FAIL step is refused)");
            }
            Some("off") => {
                ENFORCE.store(false, Ordering::Release);
                out("world: enforce off (verdicts are advisory)");
            }
            None => out(if enforce() {
                "world: enforce on"
            } else {
                "world: enforce off"
            }),
            Some(_) => out("world: usage agent world enforce [on|off]"),
        },
        "log" | "export" | "devices" => log_cli(verb, it.next(), out),
        "prompt" => prompt_cli(it.next(), out),
        _ => out(
            "world: usage agent world [show|facts|check <tool>...|run <request>|enforce [on|off]|log [on|off]|export|devices [on|off|export]]",
        ),
    }
}

/// State captured before a plan runs, for the post-run comparison.
pub struct PreRun {
    vocab: Vocab,
    snap: Snapshot,
    tools: Vec<String>,
    models: Vec<Option<ToolModel>>,
    order: Vec<usize>,
}

/// Outcome of the pre-run check.
pub enum PreRunVerdict {
    /// No vocabulary or no step declares anything: nothing to check.
    Skip,
    /// Advisory (or nothing failed): run the plan, compare afterwards.
    Run(PreRun),
    /// `enforce on` and at least one step FAILs: refuse before any step runs.
    Refuse,
    /// Hold the plan for the operator's typed `yes` (Task 9): a step is
    /// `irreversible`, or the calibrated layer says `ask`.  The reasons are
    /// already printed.
    Confirm(PreRun),
    /// As `Confirm`, but no world model is available (vocabulary missing):
    /// an irreversible step is still held.
    ConfirmBare,
}

/// The one line that asks the operator to confirm a held plan, for the
/// reasons of [`pre_run`] and of the agent loop.  `cli.rs` prints it, last:
/// it knows the commands that will run and whether anybody reads them.
pub const CONFIRM_PROMPT: &str = "world: type yes to run this plan; anything else cancels it";

/// Simulate a plan before it runs (plan Task 5).  `steps` are the step
/// commands BEFORE tool-name rendering (first word = tool name); `order` is
/// the DAG's execution order.  Prints one line per step that is not plainly
/// `ok`, then a summary; prints nothing when every step is.
///
/// `gates[i]` is the autonomy rule for step `i` (the caller owns the tier
/// table).  A refused step is a known-false precondition like any other: it
/// is said before the plan starts, and `enforce on` refuses the plan.
///
/// Task 9: a plan with an `irreversible` step, or a step the calibrated
/// layer marks `ask`, returns `Confirm` unless `confirmed` (the operator
/// already typed `yes` for this very plan).  The learned layer only ever
/// asks; refusing stays with a symbolic FAIL under `enforce on`.
///
/// `loop_holds`: the agent loop will hold this plan for reasons of its own,
/// so the record must say `hold`, not `run`.
pub fn pre_run(
    steps: &[&str],
    order: &[u32],
    gates: &[Gate],
    confirmed: bool,
    loop_holds: bool,
    out: &mut dyn FnMut(&str),
) -> PreRunVerdict {
    use super::world_stats::Verdict;
    let tools: Vec<String> = steps
        .iter()
        .map(|c| String::from(c.split_whitespace().next().unwrap_or("")))
        .collect();
    // The irreversible gate is manifest data, not world-model data: it must
    // hold even when the vocabulary is missing or refused (fail closed;
    // security review 2026-12-02).
    let Ok(v) = vocab() else {
        let held: Vec<(usize, &String)> = tools
            .iter()
            .enumerate()
            .filter(|(_, t)| super::agent_registry::find_tool(t).is_some_and(|m| m.irreversible))
            .collect();
        if held.is_empty() || confirmed {
            return PreRunVerdict::Skip;
        }
        for (i, t) in held {
            out(&alloc::format!("  step {} {t}: irreversible", i + 1));
        }
        record(Decision::Hold, &tools, "", None);
        return PreRunVerdict::ConfirmBare;
    };
    let models: Vec<Option<ToolModel>> = tools
        .iter()
        .map(|t| tool_model(&v, t).ok().flatten())
        .collect();
    // Why each step would need the operator (empty = no reason).
    let th = thresholds().ok();
    let mut expected_milli: u64 = 1000;
    let mut with_data = 0usize;
    let reasons: Vec<String> = tools
        .iter()
        .zip(steps)
        .map(|(t, step)| {
            let arg = step.trim().strip_prefix(t.as_str()).unwrap_or("");
            let irreversible = super::agent_registry::find_tool(t).is_some_and(|m| m.irreversible);
            let est = th.as_ref().and_then(|th| {
                let guard = DEVICE_COUNTS.lock();
                let empty = super::world_stats::DeviceCounts::default();
                th.estimate(
                    guard.as_ref().unwrap_or(&empty),
                    t,
                    super::world_features::arg_class(arg),
                )
            });
            if let Some(e) = est {
                if e.verdict != Verdict::Insufficient {
                    expected_milli = expected_milli * u64::from(e.p_ok_milli) / 1000;
                    with_data += 1;
                }
            }
            match (irreversible, est.map(|e| (e.verdict, e.p_ok_milli))) {
                (true, _) => String::from("irreversible"),
                (false, Some((Verdict::Ask, p))) => {
                    alloc::format!("likely to fail (p_ok {}.{:03})", p / 1000, p % 1000)
                }
                _ => String::new(),
            }
        })
        .collect();
    let needs_confirm = reasons.iter().any(|r| !r.is_empty());
    let any_denied = gates.iter().any(Option::is_some);
    if models.iter().all(Option::is_none) && !needs_confirm && !any_denied {
        return PreRunVerdict::Skip;
    }
    let order: Vec<usize> = order
        .iter()
        .map(|&i| i as usize)
        .filter(|&i| i < tools.len())
        .collect();
    let snap = snapshot(&v);
    let refs: Vec<Option<&ToolModel>> = order.iter().map(|&i| models[i].as_ref()).collect();
    let denied: Vec<bool> = order
        .iter()
        .map(|&i| gates.get(i).copied().flatten().is_some())
        .collect();
    let verdicts = world_sim::simulate_gated(&snap, &v, &refs, &denied);
    let letters: String = verdicts.iter().map(StepVerdict::letter).collect();
    // The rows name the tools in run order, as the letters are.
    let ran: Vec<String> = order.iter().map(|&i| tools[i].clone()).collect();
    let mut fails = 0usize;
    let mut said = false;
    for (pos, vd) in verdicts.iter().enumerate() {
        fails += usize::from(vd.blocks_when_enforced());
        if matches!(vd, StepVerdict::Ok | StepVerdict::NoModel) {
            continue;
        }
        let i = order[pos];
        let mut line = String::new();
        let gate = gates.get(i).copied().flatten();
        verdict_line(&mut line, i, &tools[i], refs[pos], vd, gate);
        out(&line);
        said = true;
    }
    let refuse = fails > 0 && enforce();
    // Every shipped tool declares its model now, so a plan with nothing to
    // report stays silent: the check must not add two lines to each turn.
    if said || needs_confirm {
        out(&alloc::format!(
            "world: plan check {} step(s), {fails} fail{}",
            verdicts.len(),
            if refuse {
                "; enforce on -> refused"
            } else if fails > 0 {
                " (advisory; agent world enforce on refuses)"
            } else {
                ""
            }
        ));
    }
    if refuse {
        record(Decision::Refuse, &ran, &letters, Some(&snap));
        return PreRunVerdict::Refuse;
    }
    if with_data > 0 && (said || needs_confirm) {
        out(&alloc::format!(
            "world: expected plan success {}.{:03} ({with_data} of {} step(s) with data)",
            expected_milli / 1000,
            expected_milli % 1000,
            tools.len()
        ));
    }
    let hold = needs_confirm && !confirmed;
    record(
        if hold || loop_holds {
            Decision::Hold
        } else {
            Decision::Run
        },
        &ran,
        &letters,
        Some(&snap),
    );
    let pre = PreRun {
        vocab: v,
        snap,
        tools,
        models,
        order,
    };
    if hold {
        for (i, r) in reasons.iter().enumerate() {
            if !r.is_empty() {
                out(&alloc::format!("  step {} {}: {r}", i + 1, pre.tools[i]));
            }
        }
        return PreRunVerdict::Confirm(pre);
    }
    PreRunVerdict::Run(pre)
}

/// Compare the run's declared effects with a fresh snapshot.  `succeeded[i]`
/// is step i's outcome.  Returns the drift count (journaled by the caller),
/// or `None` when no effect could be checked.  An `eventually` effect that is
/// not there yet is looked at again by [`tick`] until its window ends.
pub fn post_run(pre: &PreRun, succeeded: &[bool], out: &mut dyn FnMut(&str)) -> Option<usize> {
    let observed = snapshot(&pre.vocab);
    let refs: Vec<Option<&ToolModel>> = pre.models.iter().map(Option::as_ref).collect();
    let r = super::world_diff::compare(
        &pre.snap, &observed, &pre.vocab, &pre.order, &refs, succeeded,
    );
    let mut line = |tag: &str, m: &super::world_diff::Mismatch| {
        let mut s = alloc::format!(
            "  {tag} step {} {}: expected {}=",
            m.step + 1,
            pre.tools[m.step],
            m.key
        );
        m.expected.render(&mut s);
        s.push_str(", now ");
        m.observed.render(&mut s);
        out(&s);
    };
    for m in &r.drift {
        line("drift", m);
    }
    for m in &r.pending {
        line("pending", m);
    }
    if r.checked > 0 {
        out(&alloc::format!(
            "world: after run {} effect(s) checked, {} drift, {} pending",
            r.checked,
            r.drift.len(),
            r.pending.len()
        ));
    }
    if !r.drift.is_empty() {
        record(Decision::Drift, &pre.tools, "", Some(&observed));
    }
    // A fact this plan wrote says nothing any more about an earlier plan.
    {
        let mut waiting = WAITING.lock();
        if let Some(w) = waiting.as_mut() {
            w.effects.retain(|(_, key, _)| {
                !pre.models.iter().enumerate().any(|(i, m)| {
                    succeeded.get(i).copied().unwrap_or(false)
                        && m.as_ref()
                            .is_some_and(|m| m.eff.iter().any(|e| e.key == *key))
                })
            });
        }
    }
    if !r.pending.is_empty() {
        *WAITING.lock() = Some(Waiting {
            deadline_ms: now_ms() + u64::from(pre.vocab.eventual_window_ms),
            effects: r
                .pending
                .iter()
                .map(|m| (pre.tools[m.step].clone(), m.key.clone(), m.expected.clone()))
                .collect(),
        });
    }
    (r.checked > 0).then_some(r.drift.len())
}

/// `eventually` effects of the last plan that had not happened when it ended.
struct Waiting {
    deadline_ms: u64,
    /// (tool, fact, expected value)
    effects: Vec<(String, String, Value)>,
}

static WAITING: spin::Mutex<Option<Waiting>> = spin::Mutex::new(None);

/// Look again at the effects [`post_run`] left pending; from the console's
/// idle tick.  Effects that arrived are dropped, and what is still missing
/// when the window (`eventual_window_ms`) ends is a drift.  Returns the
/// lines to note then.  One load of an uncontended lock when nothing waits.
pub fn tick() -> Vec<String> {
    let Some(mut guard) = WAITING.try_lock() else {
        return Vec::new();
    };
    let Some(deadline) = guard.as_ref().map(|w| w.deadline_ms) else {
        return Vec::new();
    };
    if now_ms() < deadline {
        return Vec::new();
    }
    let Some(w) = guard.take() else {
        return Vec::new();
    };
    drop(guard);
    let Ok(v) = vocab() else {
        return Vec::new();
    };
    let snap = snapshot(&v);
    let missing: Vec<&(String, String, Value)> = w
        .effects
        .iter()
        .filter(|(_, k, want)| match snap.get(k) {
            None | Some(Value::Unknown) => false,
            Some(now) => now != want,
        })
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let tools: Vec<String> = missing.iter().map(|(t, _, _)| t.clone()).collect();
    record(Decision::Drift, &tools, "", Some(&snap));
    missing
        .iter()
        .map(|(t, k, want)| {
            let mut s = alloc::format!("world: drift {t}: {k}=");
            want.render(&mut s);
            s.push_str(" did not happen in time");
            s
        })
        .collect()
}

// ---- Audit (spec "Safety and privacy"; UCF LOG-008) ----

/// What was decided about a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Checked and started.
    Run,
    /// Held for the operator's typed `yes`.
    Hold,
    /// The operator typed `yes`.
    Confirm,
    /// The operator typed anything else.
    Cancel,
    /// Refused before any step ran, or an agent-origin `yes`.
    Refuse,
    /// A declared effect did not happen.
    Drift,
}

/// One audit row and one structured log row per decision.  The log row names
/// the registered tools and carries one letter per verdict (`k` ok, `p`
/// pending, `f` fail, `u` unchecked, `n` no model, `d` denied) plus the hash
/// the audit row holds, so the two can be matched.  Never an argument, the
/// request or a fact's value; a name the registry does not hold is model
/// text and is written as `?`.
fn record(d: Decision, tools: &[String], verdicts: &str, snap: Option<&Snapshot>) {
    use super::audit::{audit_log, AuditAction, AuditResult};
    use super::logging::LogOutcome;
    let (resource, result, outcome) = match d {
        Decision::Run => ("world/run", AuditResult::Success, LogOutcome::Success),
        Decision::Hold => ("world/hold", AuditResult::Denied, LogOutcome::Info),
        Decision::Confirm => ("world/confirm", AuditResult::Success, LogOutcome::Success),
        Decision::Cancel => ("world/cancel", AuditResult::Denied, LogOutcome::Info),
        Decision::Refuse => ("world/refuse", AuditResult::Denied, LogOutcome::Denied),
        Decision::Drift => ("world/drift", AuditResult::Failure, LogOutcome::Failure),
    };
    let mut names = String::new();
    for t in tools {
        if !names.is_empty() {
            names.push(':');
        }
        names.push_str(if super::agent_registry::find_tool(t).is_some() {
            t
        } else {
            "?"
        });
    }
    let mut body = alloc::format!("{names};{verdicts};");
    if let Some(s) = snap {
        s.canonical(&mut body);
    }
    let h = super::crypto::sha256(body.as_bytes());
    let hash = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
    audit_log(0, AuditAction::WorldCheck, resource, result, hash);
    super::logging::log_event(super::logging::LogEvent {
        tick: crate::arch::aarch64::counter_value(),
        category: super::logging::LogCategory::Audit,
        actor: "agent",
        action: resource,
        target: &names,
        outcome,
        reason: &alloc::format!(
            "{}-{hash:08x}",
            if verdicts.is_empty() {
                "none"
            } else {
                verdicts
            }
        ),
    });
}

/// The operator's answer to a held plan (`cli.rs` owns the plan itself).
pub fn record_answer(d: Decision, steps: &[&str]) {
    let tools: Vec<String> = steps
        .iter()
        .map(|c| String::from(c.split_whitespace().next().unwrap_or("")))
        .collect();
    record(d, &tools, "", None);
}

// ---- Transition log (plan Task 6): the dataset for the learned layer ----

/// Current log generation and the one before it.  Directly in `/var/log`
/// with the other kernel logs; each generation is capped, so the pair holds
/// at most `2 * LOG_ROTATE_BYTES` (~100k rows).
pub const LOG_PATH: &str = "/var/log/world_transitions.log";
pub const LOG_PREV_PATH: &str = "/var/log/world_transitions.1.log";
const LOG_ROTATE_BYTES: u64 = 32 * 1024 * 1024;

/// `agent world log on|off` — RAM-only, default ON (rows hold no PHI: facts
/// are bools/symbols/counts and arguments are logged as a class only).
static LOG_ON: AtomicBool = AtomicBool::new(true);

fn now_ms() -> u64 {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let t = crate::arch::aarch64::counter_value();
    (t / freq).saturating_mul(1000) + (t % freq).saturating_mul(1000) / freq
}

/// The registry tool a console command line runs, and its argument text.
/// Longest template prefix wins; a template without `{arg}` must match
/// exactly.
pub fn command_tool(cmd: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    super::agent_registry::with(|r| {
        let mut best: Option<(usize, &str, &str)> = None;
        for t in &r.tools {
            let tpl = t.cli_template.as_str();
            let hit = match tpl.find("{arg}") {
                None => (cmd == tpl).then_some((tpl.len(), "")),
                Some(i) => {
                    let prefix = &tpl[..i];
                    (!prefix.trim().is_empty() && cmd.starts_with(prefix))
                        .then(|| (prefix.len(), &cmd[prefix.len()..]))
                }
            };
            if let Some((len, arg)) = hit {
                if best.is_none_or(|(b, _, _)| len > b) {
                    best = Some((len, t.name.as_str(), arg));
                }
            }
        }
        best.map(|(_, name, arg)| (String::from(name), String::from(arg)))
    })
    .flatten()
}

/// Captured before a tool command runs.
pub struct LogEntry {
    vocab: Vocab,
    tool: String,
    arg: String,
    plan: bool,
    pre: Snapshot,
    start_ms: u64,
    pre_fail: bool,
}

/// `None` (nothing to do) unless logging is on, the vocabulary loads and the
/// command maps to a registry tool.
///
/// `plan`: the command runs as a plan step or nested inside another command
/// (tier-gated path), not typed at the prompt; logged as `src=plan|typed`
/// because the two paths have different outcome rules (counterfactual
/// assessment 2026-12-03: without it ~23 % of rows looked non-monotonic in
/// autonomy).
pub fn log_begin(cmd: &str, plan: bool) -> Option<LogEntry> {
    if !LOG_ON.load(Ordering::Acquire) {
        return None;
    }
    let (tool, arg) = command_tool(cmd)?;
    let vocab = vocab().ok()?;
    let pre = snapshot(&vocab);
    let pre_fail = match tool_model(&vocab, &tool) {
        Ok(Some(m)) => world_sim::simulate(&pre, &vocab, &[Some(&m)])[0].blocks_when_enforced(),
        _ => false,
    };
    Some(LogEntry {
        vocab,
        tool,
        arg,
        plan,
        pre,
        start_ms: now_ms(),
        pre_fail,
    })
}

/// Append the row.  FS errors are swallowed: the log is best-effort and must
/// never fail the command it describes.
/// A tool command refused by the autonomy tier before it ran (plan / agent
/// path): one `denied` row, nothing changed.  Without it the log could not
/// show that outcomes depend on `agent.autonomy` (2026-12-02).
pub fn log_denied(cmd: &str) {
    if let Some(e) = log_begin(cmd, true) {
        let post = e.pre.clone();
        log_write(e, post, super::world_features::Outcome::Denied, 0);
    }
}

pub fn log_end(e: LogEntry, failed: bool) {
    use super::world_features::Outcome;
    let end = now_ms();
    let post = snapshot(&e.vocab);
    // A failure the symbolic check had predicted says nothing about the tool.
    if !(failed && e.pre_fail) && super::world_stats::is_evidence(&e.tool, e.plan) {
        DEVICE_COUNTS
            .lock()
            .get_or_insert_with(Default::default)
            .record(&e.tool, super::world_features::arg_class(&e.arg), !failed);
    }
    let out = match (failed, e.pre_fail) {
        (false, _) => Outcome::Ok,
        (true, true) => Outcome::PreFail,
        (true, false) => Outcome::Fail,
    };
    let dur = u32::try_from(end.saturating_sub(e.start_ms)).unwrap_or(u32::MAX);
    log_write(e, post, out, dur);
}

fn log_write(e: LogEntry, post: Snapshot, out: super::world_features::Outcome, dur: u32) {
    let mut row = super::world_features::format_row(
        e.start_ms, &e.tool, &e.arg, e.plan, out, dur, &e.pre, &post,
    );
    row.push('\n');
    if matches!(fs::stat_path(LOG_PATH), Ok((_, size)) if size >= LOG_ROTATE_BYTES) {
        let _ = fs::delete_path(LOG_PREV_PATH);
        let _ = fs::rename_path(LOG_PATH, LOG_PREV_PATH);
    }
    if fs::resolve_path(LOG_PATH).ok().flatten().is_none() {
        let _ = fs::create_file_path(LOG_PATH, b"");
    }
    let _ = fs::append_file_path(LOG_PATH, row.as_bytes());
}

/// Print every row tagged `tag` of the given log generations, oldest first.  `cat` stops at its
/// buffer cap; this streams 4 KiB chunks and splits on newlines, so a host
/// (`tools/world_corpus/run.py`) can collect the whole log over the console.
pub fn export_rows(paths: &[&str], tag: &str, out: &mut dyn FnMut(&str)) -> usize {
    let mut rows = 0usize;
    let mut buf = [0u8; 4096];
    for &path in paths {
        let mut off = 0usize;
        let mut carry: Vec<u8> = Vec::new();
        while let Ok(n) = fs::read_file_chunk_path(path, off, &mut buf) {
            if n == 0 {
                break;
            }
            off += n;
            carry.extend_from_slice(&buf[..n]);
            while let Some(nl) = carry.iter().position(|&b| b == b'\n') {
                if let Ok(line) = core::str::from_utf8(&carry[..nl]) {
                    if line.starts_with(tag) {
                        out(line);
                        rows += 1;
                    }
                }
                carry.drain(..=nl);
            }
        }
    }
    rows
}

/// `agent world log [on|off]`, `agent world export [rows]` and the device
/// recorder's verb.
fn log_cli(verb: &str, arg: Option<&str>, out: &mut dyn FnMut(&str)) {
    match (verb, arg) {
        ("devices", _) => super::world_device_svc::cli(arg, out),
        ("export", Some("rows")) => {
            let n = export_rows(
                &[LOG_PREV_PATH, LOG_PATH],
                super::world_features::ROW_TAG,
                out,
            );
            out(&alloc::format!("world: exported {n} rows"));
        }
        ("log", Some("on")) => {
            LOG_ON.store(true, Ordering::Release);
            out("world: transition log on");
        }
        ("log", Some("off")) => {
            LOG_ON.store(false, Ordering::Release);
            out("world: transition log off (RAM only; on again at boot)");
        }
        _ => {
            let size = |p: &str| match fs::stat_path(p) {
                Ok((_, n)) => n,
                Err(_) => 0,
            };
            out(&alloc::format!(
                "world: transition log {} — {LOG_PATH} {} B, {LOG_PREV_PATH} {} B (rows: W1, tools/world_features.py parses them)",
                if LOG_ON.load(Ordering::Acquire) { "on" } else { "off" },
                size(LOG_PATH),
                size(LOG_PREV_PATH),
            ));
        }
    }
}

// ---- Planner prompt block (plan Task 10) ----

/// Facts in the planner prompt at most (spec: the block must not grow
/// with the device).
pub const PROMPT_MAX_FACTS: usize = 24;

/// `agent world prompt on|off` — RAM-only, default ON; the bench A/B switch.
static PROMPT_ON: AtomicBool = AtomicBool::new(true);

/// The World section: the vocabulary's `prompt_header` line, then
/// `key=value` lines for the facts the given (listed) tools' preconditions
/// read, in canonical order.  Empty when no listed tool declares a
/// precondition, the switch is off, or the vocabulary is unavailable.
/// Facts only: no PHI by construction.
///
/// `reg` is the registry the caller has already locked (`agent_registry::with`):
/// looking tools up through `find_tool` here would deadlock on that lock.
pub fn prompt_block<'a>(
    reg: &super::agent_registry::Registry,
    tools: impl Iterator<Item = &'a str>,
) -> String {
    if !PROMPT_ON.load(Ordering::Acquire) {
        return String::new();
    }
    let Ok(v) = vocab() else {
        return String::new();
    };
    let mut keys: Vec<String> = Vec::new();
    for t in tools {
        let Some(manifest) = reg.find(t) else {
            continue;
        };
        if let Ok(Some(m)) = tool_model_of(&v, manifest) {
            for c in &m.pre {
                if !keys.contains(&c.key) {
                    keys.push(c.key.clone());
                }
            }
        }
    }
    if keys.is_empty() || v.prompt_header.is_empty() {
        return String::new();
    }
    let snap = snapshot(&v);
    let mut out = v.prompt_header.clone();
    for f in snap
        .facts()
        .iter()
        .filter(|f| keys.contains(&f.key))
        .take(PROMPT_MAX_FACTS)
    {
        out.push('\n');
        out.push_str(&f.key);
        out.push('=');
        f.value.render(&mut out);
    }
    out
}

fn prompt_cli(arg: Option<&str>, out: &mut dyn FnMut(&str)) {
    match arg {
        Some("on") => PROMPT_ON.store(true, Ordering::Release),
        Some("off") => PROMPT_ON.store(false, Ordering::Release),
        None => {}
        Some(_) => {
            out("world: usage agent world prompt [on|off]");
            return;
        }
    }
    out(if PROMPT_ON.load(Ordering::Acquire) {
        "world: planner prompt facts on"
    } else {
        "world: planner prompt facts off (RAM only)"
    });
}
