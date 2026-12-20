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
//! * A fact with no builder yet reads `unknown` (spec: unknown is never a
//!   failure).  Parameterised facts without a builder (`bus(*)`,
//!   `vitals.source(*)`) are simply absent.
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
/// on-device evidence is capped and never persisted (world_stats.rs).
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
pub fn estimate_text(th: &super::world_stats::Thresholds, tool: &str) -> String {
    use super::world_stats::Verdict;
    let est = {
        let guard = DEVICE_COUNTS.lock();
        let empty = super::world_stats::DeviceCounts::default();
        th.estimate(guard.as_ref().unwrap_or(&empty), tool)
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
    if t.world.preconditions.is_empty() && t.world.effects.is_empty() {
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

fn verdict_line(out: &mut String, i: usize, tool: &str, m: Option<&ToolModel>, v: &StepVerdict) {
    let _ = write!(out, "  step {} {tool}: ", i + 1);
    match v {
        StepVerdict::Ok => out.push_str("ok"),
        StepVerdict::OkPending => out.push_str("ok (relies on an eventual effect)"),
        StepVerdict::NoModel => out.push_str("no model"),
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

/// `agent world [show|check <tool>...|enforce [on|off]|facts]`.
pub fn cli(args: &str, out: &mut dyn FnMut(&str)) {
    let mut it = args.split_whitespace();
    let verb = it.next().unwrap_or("show");
    let v = match vocab() {
        Ok(v) => v,
        Err(code) => {
            out(&alloc::format!("world: vocabulary unavailable ({code})"));
            return;
        }
    };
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
        "facts" => {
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
            let verdicts = world_sim::simulate(&snap, &v, &refs);
            let mut fails = 0;
            let th = thresholds().ok();
            for (i, vd) in verdicts.iter().enumerate() {
                let mut line = String::new();
                verdict_line(&mut line, i, tools[i], refs[i], vd);
                if let Some(th) = &th {
                    let est = estimate_text(th, tools[i]);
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
        "log" | "export" => log_cli(verb, it.next(), out),
        "prompt" => prompt_cli(it.next(), out),
        _ => out(
            "world: usage agent world [show|facts|check <tool>...|run <request>|enforce [on|off]|log [on|off]|export]",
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

/// The one line that asks the operator to confirm a held plan.  Shared
/// (2026-12-17) with the agent loop's own hold in `cli.rs`, which prints its
/// reasons before it so the prompt stays the last line.
pub const CONFIRM_PROMPT: &str = "world: type yes to run this plan; anything else cancels it";

/// Simulate a plan before it runs (plan Task 5).  `steps` are the step
/// commands BEFORE tool-name rendering (first word = tool name); `order` is
/// the DAG's execution order.  Prints one line per step that is not plainly
/// `ok`, then a summary; prints nothing when no step declares a model.
///
/// Task 9: a plan with an `irreversible` step, or a step the calibrated
/// layer marks `ask`, returns `Confirm` unless `confirmed` (the operator
/// already typed `yes` for this very plan).  The learned layer only ever
/// asks; refusing stays with a symbolic FAIL under `enforce on`.
pub fn pre_run(
    steps: &[&str],
    order: &[u32],
    confirmed: bool,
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
        out(CONFIRM_PROMPT);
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
        .map(|t| {
            let irreversible = super::agent_registry::find_tool(t).is_some_and(|m| m.irreversible);
            let est = th.as_ref().and_then(|th| {
                let guard = DEVICE_COUNTS.lock();
                let empty = super::world_stats::DeviceCounts::default();
                th.estimate(guard.as_ref().unwrap_or(&empty), t)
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
    if models.iter().all(Option::is_none) && !needs_confirm {
        return PreRunVerdict::Skip;
    }
    let order: Vec<usize> = order
        .iter()
        .map(|&i| i as usize)
        .filter(|&i| i < tools.len())
        .collect();
    let snap = snapshot(&v);
    let refs: Vec<Option<&ToolModel>> = order.iter().map(|&i| models[i].as_ref()).collect();
    let verdicts = world_sim::simulate(&snap, &v, &refs);
    let mut fails = 0usize;
    for (pos, vd) in verdicts.iter().enumerate() {
        fails += usize::from(vd.blocks_when_enforced());
        if matches!(vd, StepVerdict::Ok | StepVerdict::NoModel) {
            continue;
        }
        let i = order[pos];
        let mut line = String::new();
        verdict_line(&mut line, i, &tools[i], refs[pos], vd);
        out(&line);
    }
    let refuse = fails > 0 && enforce();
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
    if refuse {
        return PreRunVerdict::Refuse;
    }
    if with_data > 0 {
        out(&alloc::format!(
            "world: expected plan success {}.{:03} ({with_data} of {} step(s) with data)",
            expected_milli / 1000,
            expected_milli % 1000,
            tools.len()
        ));
    }
    let pre = PreRun {
        vocab: v,
        snap,
        tools,
        models,
        order,
    };
    if needs_confirm && !confirmed {
        for (i, r) in reasons.iter().enumerate() {
            if !r.is_empty() {
                out(&alloc::format!("  step {} {}: {r}", i + 1, pre.tools[i]));
            }
        }
        out(CONFIRM_PROMPT);
        return PreRunVerdict::Confirm(pre);
    }
    PreRunVerdict::Run(pre)
}

/// Compare the run's declared effects with a fresh snapshot.  `succeeded[i]`
/// is step i's outcome.  Returns the drift count (journaled by the caller).
pub fn post_run(pre: &PreRun, succeeded: &[bool], out: &mut dyn FnMut(&str)) -> usize {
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
    r.drift.len()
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
                if best.map_or(true, |(b, _, _)| len > b) {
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
        DEVICE_COUNTS
            .lock()
            .get_or_insert_with(Default::default)
            .record(&e.tool, false);
        let post = e.pre.clone();
        log_write(e, post, super::world_features::Outcome::Denied, 0);
    }
}

pub fn log_end(e: LogEntry, failed: bool) {
    use super::world_features::Outcome;
    let end = now_ms();
    let post = snapshot(&e.vocab);
    DEVICE_COUNTS
        .lock()
        .get_or_insert_with(Default::default)
        .record(&e.tool, !failed);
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

/// Print every row of both generations, oldest first.  `cat` stops at its
/// buffer cap; this streams 4 KiB chunks and splits on newlines, so a host
/// (`tools/world_corpus/run.py`) can collect the whole log over the console.
fn export_rows(out: &mut dyn FnMut(&str)) -> usize {
    let mut rows = 0usize;
    let mut buf = [0u8; 4096];
    for path in [LOG_PREV_PATH, LOG_PATH] {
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
                    if line.starts_with(super::world_features::ROW_TAG) {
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

/// `agent world log [on|off]` and `agent world export [rows]`.
fn log_cli(verb: &str, arg: Option<&str>, out: &mut dyn FnMut(&str)) {
    match (verb, arg) {
        ("export", Some("rows")) => {
            let n = export_rows(out);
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
