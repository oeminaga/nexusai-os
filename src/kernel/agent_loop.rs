//! Agent loop decisions (2026-12-17) - pure leaf, host-tested.
//!
//! The on-device agent used to plan once and stop at the first failed step.
//! The loop lets it re-plan after a failure (plan mode) or take one step per
//! model call (step mode, for a remote author).  This file holds only the
//! DECISIONS: which mode, which budget, when to stop, which proposed steps
//! still need to run.  No kernel imports: the glue in `cli.rs` runs steps,
//! reads the clock and maps its own tier/refusal types onto these.
//! Spec `docs/superpowers/specs/2026-12-17-agent-harness-design.md` 5.2.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

/// Loop mode as the operator sets it; `Auto` is resolved by the author.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plan,
    Step,
    Auto,
    Off,
}

/// Auto = step mode when a remote model authors (one decision per call
/// suits a strong model), plan mode for the small local planner.
#[must_use]
pub fn resolve(mode: Mode, remote_author: bool) -> Mode {
    match mode {
        Mode::Auto if remote_author => Mode::Step,
        Mode::Auto => Mode::Plan,
        m => m,
    }
}

/// Hard limits of one loop run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub rounds: u8,
    pub steps: u8,
    pub wall_s: u16,
    pub obs_bytes: u16,
}

impl Budget {
    pub const DEFAULT: Budget = Budget {
        rounds: 3,
        steps: 8,
        wall_s: 180,
        obs_bytes: 512,
    };
}

/// Mirror of the `agent_manifest` autonomy tier (the glue maps it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Advisory,
    Staged,
    Full,
}

/// Why a step was refused rather than run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Tier,
    Policy,
    NeedsApproval,
    NotACommand,
    World,
}

/// How one step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepEnd {
    Ok,
    Failed,
    Unchecked,
    Refused(Refusal),
    Skipped,
}

/// One executed (or skipped) step, kept for the next model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecord {
    pub cmd: String,
    pub tier: Tier,
    pub end: StepEnd,
    pub excerpt: String,
    pub round: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetKind {
    Rounds,
    Steps,
    Wall,
}

/// Why the loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Done,
    Answered,
    Budget(BudgetKind),
    NoProgress,
    Refused(Refusal),
    Cancelled,
    NeedsOperator,
    ModelError,
    NoPlan,
}

impl Stop {
    /// Stable console / audit label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Stop::Done => "done",
            Stop::Answered => "answered",
            Stop::Budget(BudgetKind::Rounds) => "budget-rounds",
            Stop::Budget(BudgetKind::Steps) => "budget-steps",
            Stop::Budget(BudgetKind::Wall) => "budget-wall",
            Stop::NoProgress => "no-progress",
            Stop::Refused(Refusal::Tier) => "refused-tier",
            Stop::Refused(Refusal::Policy) => "refused-policy",
            Stop::Refused(Refusal::NeedsApproval) => "refused-approval",
            Stop::Refused(Refusal::NotACommand) => "refused-command",
            Stop::Refused(Refusal::World) => "refused-world",
            Stop::Cancelled => "cancelled",
            Stop::NeedsOperator => "needs-operator",
            Stop::ModelError => "model-error",
            Stop::NoPlan => "no-plan",
        }
    }
}

/// State of one loop run.  `mode` is already resolved (Plan or Step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopState {
    pub request: String,
    pub mode: Mode,
    pub budget: Budget,
    pub round: u8,
    pub records: Vec<StepRecord>,
    pub seen: Vec<String>,
    pub elapsed_ms: u64,
}

impl LoopState {
    #[must_use]
    pub fn new(request: &str, mode: Mode, budget: Budget) -> Self {
        LoopState {
            request: String::from(request),
            mode,
            budget,
            round: 0,
            records: Vec::new(),
            seen: Vec::new(),
            elapsed_ms: 0,
        }
    }

    /// Steps that really ran (a skipped one costs no budget).
    #[must_use]
    pub fn steps_run(&self) -> u8 {
        count_run(&self.records)
    }
}

fn count_run(records: &[StepRecord]) -> u8 {
    let n = records.iter().filter(|r| r.end != StepEnd::Skipped).count();
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// May a question whose answer RE-RUNS the whole request (a policy
/// approval, a missing tool argument) be held now?  Only before any step of
/// this loop ran.  Fix 2026-12-18 (final review, item 1): the held `y` /
/// answer goes through `handle_console_chat`, which starts a NEW loop at
/// round 1 - steps that already passed (state-changing ones included) would
/// run again without the operator seeing them.  Later the loop stops
/// `needs-operator` and tells the operator what to do instead.
#[must_use]
pub fn may_hold_rerun(st: &LoopState) -> bool {
    st.round <= 1 && st.records.is_empty()
}

/// Indices of `proposed` still to run: a command (exact string) that
/// already ended `Ok` is not run again.
#[must_use]
pub fn remaining(records: &[StepRecord], proposed: &[&str]) -> Vec<usize> {
    proposed
        .iter()
        .enumerate()
        .filter(|(_, p)| !records.iter().any(|r| r.end == StepEnd::Ok && r.cmd == **p))
        .map(|(i, _)| i)
        .collect()
}

fn is_failure(e: StepEnd) -> bool {
    matches!(e, StepEnd::Failed | StepEnd::Unchecked)
}

/// Did `cmd` fail in two different rounds and never pass?  Step mode gives
/// such a command up (2026-12-21) instead of ending the whole loop on it:
/// a retry that changed nothing is not progress, but the request's other
/// steps may still be able to run.
fn given_up(records: &[StepRecord], cmd: &str) -> bool {
    let mut first = None;
    let mut twice = false;
    for r in records.iter().filter(|r| r.cmd == cmd) {
        if r.end == StepEnd::Ok {
            return false;
        }
        if is_failure(r.end) {
            twice |= first.is_some_and(|f| f != r.round);
            first.get_or_insert(r.round);
        }
    }
    twice
}

/// Was any command of this loop given up?  Then the request was not carried
/// out whole, and the loop never ends `answered` by itself.
#[must_use]
pub fn gave_up(records: &[StepRecord]) -> bool {
    records.iter().any(|r| given_up(records, &r.cmd))
}

/// Which of `n` steps does step `i` wait for, directly or through others?
fn needed_by(needs: &[&[u32]], n: usize, i: usize) -> Vec<bool> {
    let mut out = alloc::vec![false; n];
    let mut todo = alloc::vec![i];
    while let Some(k) = todo.pop() {
        for &d in needs.get(k).copied().unwrap_or(&[]) {
            let d = d as usize;
            if d < n && !out[d] {
                out[d] = true;
                todo.push(d);
            }
        }
    }
    out
}

/// Step mode's [`remaining`]: only the steps that are READY.  A command that
/// was given up is left out, and so is a step whose needs have not all
/// passed (`needs[i]` = indices of `proposed` that step `i` depends on), so
/// a step listed before the one it needs waits for it and a step behind a
/// given-up one never runs (security review 2026-12-21: the first listed
/// step was taken and its unmet edge dropped).  An index outside the plan
/// is an unmet need.
#[must_use]
pub fn step_remaining(records: &[StepRecord], proposed: &[&str], needs: &[&[u32]]) -> Vec<usize> {
    let met = |done: &[bool], i: usize| {
        needs.get(i).is_none_or(|n| {
            n.iter()
                .all(|&d| done.get(d as usize).copied().unwrap_or(false))
        })
    };
    // Replay the passes in the order they happened: each one is credited to
    // ONE step with that command whose needs had passed by then.  So in
    // "check, change, check, commit" the first check never stands in for the
    // second, whichever way round the plan lists them (security review
    // 2026-12-21).
    let n = proposed.len();
    // The newest run of `cmd` within `recs`, whichever step it was for,
    // passed (true when it never ran: then `done` says what is missing).
    let newest_ok = |recs: &[StepRecord], cmd: &str| {
        recs.iter()
            .rev()
            .find(|r| r.cmd == cmd && (r.end == StepEnd::Ok || is_failure(r.end)))
            .is_none_or(|r| r.end == StepEnd::Ok)
    };
    // Did a command step `i` waits for stand failed after `recs`?  Its own
    // command is left out: that failure is the one being tried again.
    let behind_failure = |recs: &[StepRecord], i: usize| {
        let before = needed_by(needs, n, i);
        (0..n).any(|k| before[k] && proposed[k] != proposed[i] && !newest_ok(recs, proposed[k]))
    };
    let mut done = alloc::vec![false; n];
    let mut read_only = alloc::vec![false; n];
    // Made already, but before its needs had passed: not run again.
    let mut made = alloc::vec![false; n];
    // Made while something it waits for stood failed: a later pass of that
    // never makes it good (security review of 4a4c6110, 2026-12-21).
    let mut unsafe_made = alloc::vec![false; n];
    // Index of the record that did the step, to compare the order.
    let mut at = alloc::vec![0usize; n];
    for (t, r) in records.iter().enumerate() {
        let ran = r.end == StepEnd::Ok || is_failure(r.end);
        if !ran {
            continue;
        }
        let changing = r.tier != Tier::Advisory;
        // A step not made yet comes first, so two passes of a change listed
        // twice cover both.
        let open = |i: &usize| {
            !done[*i]
                && r.cmd == proposed[*i]
                && met(&done, *i)
                && !behind_failure(&records[..t], *i)
        };
        let step = (0..n)
            .find(|i| open(i) && !made[*i])
            .or_else(|| (0..n).find(open));
        if r.end == StepEnd::Ok {
            if let Some(i) = step {
                done[i] = true;
                read_only[i] = !changing;
                at[i] = t;
            } else if changing {
                if let Some(i) = (0..n).find(|&i| !done[i] && !made[i] && r.cmd == proposed[i]) {
                    made[i] = true;
                    unsafe_made[i] = behind_failure(&records[..t], i);
                    at[i] = t;
                }
            }
        } else if !changing {
            // The newest result counts: a check that fails now takes back
            // its earlier pass.
            for k in 0..n {
                if read_only[k] && proposed[k] == r.cmd {
                    done[k] = false;
                }
            }
        }
        // Anything that may have changed the device (a failed change too)
        // makes an earlier read-only result stale where another step relies
        // on it, so that one is read again - unless the change is itself a
        // step that waited for that result.
        if changing {
            let before = step.map(|i| needed_by(needs, n, i));
            for k in 0..n {
                let relied_on = needs.iter().any(|d| d.iter().any(|&d| d as usize == k));
                let own = before.as_ref().is_some_and(|b| b[k]);
                if read_only[k] && relied_on && !own {
                    done[k] = false;
                }
            }
        }
    }
    // A change already made counts for the steps behind it only once its
    // own needs have passed; one pass per step covers the longest chain.
    // Not when a change it waits for came after it: it was made without
    // that change, so the steps behind it stay blocked.
    for _ in 0..n {
        for i in 0..n {
            let too_early = || {
                let before = needed_by(needs, n, i);
                (0..n).any(|k| before[k] && !read_only[k] && at[k] > at[i])
            };
            if made[i] && !unsafe_made[i] && !done[i] && met(&done, i) && !too_early() {
                done[i] = true;
            }
        }
    }
    // Ready = everything it waits for, through the whole chain, holds NOW:
    // a check behind a finished step can have become stale since, and a
    // command that passed and then failed opens no gate, however often the
    // plan lists it.
    let ready = |i: usize| {
        let before = needed_by(needs, n, i);
        met(&done, i) && (0..n).all(|k| !before[k] || done[k]) && !behind_failure(records, i)
    };
    // Whatever the order was: a change never passes more often than the plan
    // lists it.
    let used_up = |cmd: &str| {
        let passes = records
            .iter()
            .filter(|r| r.cmd == cmd && r.end == StepEnd::Ok && r.tier != Tier::Advisory)
            .count();
        passes >= proposed.iter().filter(|p| **p == cmd).count()
    };
    (0..n)
        .filter(|&i| {
            !done[i]
                && !made[i]
                && !given_up(records, proposed[i])
                && !used_up(proposed[i])
                && ready(i)
        })
        .collect()
}

fn has_head(cmd: &str, head: &str) -> bool {
    cmd.strip_prefix(head)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Step mode: put the step the router matched to a one-part request
/// (`agent_registry::request_match`) before the model's, unless that command
/// already ran.  `ready` = [`step_remaining`], so a step still waiting for
/// another is never pulled forward.  The caller passes a read-only match
/// only.
pub fn match_first(ready: &mut [usize], proposed: &[&str], records: &[StepRecord], head: &str) {
    if records.iter().any(|r| has_head(&r.cmd, head)) {
        return;
    }
    if let Some(at) = ready.iter().position(|&i| has_head(proposed[i], head)) {
        ready[..=at].rotate_right(1);
    }
}

/// Is a one-part question answered because its strongly matched command
/// passed?  Asking the author again only added steps nobody asked for.
#[must_use]
pub fn match_answered(request: &str, records: &[StepRecord], head: &str) -> bool {
    question_answered(request, 1, records)
        && records
            .iter()
            .any(|r| r.end == StepEnd::Ok && has_head(&r.cmd, head))
}

/// Why step `i` of `proposed` runs now, in one line (owner request
/// 2026-12-22).  Built from the loop's own records, never from model text,
/// so it cannot claim something that did not happen.  `asked` = the request's
/// action clauses as `agent_registry::settled_action_heads` settles them;
/// `by_model` = a model authored this round.  The request's words are left
/// out (they may carry PHI): a part is named by its number.
#[must_use]
pub fn step_reason(
    records: &[StepRecord],
    proposed: &[&str],
    needs: &[&[u32]],
    i: usize,
    asked: &[Option<String>],
    by_model: bool,
) -> String {
    let Some(&cmd) = proposed.get(i) else {
        return String::new();
    };
    let ran = |r: &&StepRecord| r.end == StepEnd::Ok || is_failure(r.end);
    let part = asked.iter().position(|h| {
        h.as_deref()
            .and_then(|h| cmd.strip_prefix(h))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    });
    let mut out = String::new();
    let newest = records.iter().rposition(|r| r.cmd == cmd && ran(&r));
    match newest.map(|t| (t, records[t].end)) {
        Some((_, StepEnd::Ok)) => {
            let changed = newest.is_some_and(|t| {
                records[t + 1..]
                    .iter()
                    .any(|r| ran(&r) && r.tier != Tier::Advisory)
            });
            out.push_str(if changed {
                "it passed before, but a later step may have changed the result"
            } else {
                "the plan lists it more than once"
            });
        }
        Some(_) => out.push_str("it failed before, trying it once more"),
        None => match part {
            Some(_) if asked.len() == 1 => out.push_str("you asked for it"),
            Some(p) => {
                let _ = write!(out, "part {} of {} of your request", p + 1, asked.len());
            }
            None if by_model => {
                out.push_str("chosen by the model, your request does not name it directly");
            }
            None => out.push_str("best match for your request"),
        },
    }
    // The commands it waited for (they passed, or it would not be ready).
    let mut waited: Vec<&str> = Vec::new();
    for &d in needs.get(i).copied().unwrap_or(&[]) {
        if let Some(&c) = proposed.get(d as usize) {
            if c != cmd && !waited.contains(&c) {
                waited.push(c);
            }
        }
    }
    if !waited.is_empty() {
        out.push_str("; it waited for ");
        for (k, c) in waited.iter().enumerate() {
            if k > 0 {
                out.push_str(", ");
            }
            neutralize(c, &mut out);
        }
        out.push_str(", done now");
    }
    // Said once, by the step right after the second failure.
    if let Some(last) = records.iter().rfind(ran) {
        if last.cmd != cmd && given_up(records, &last.cmd) {
            out.push_str("; ");
            neutralize(&last.cmd, &mut out);
            out.push_str(" failed twice and is left out");
        }
    }
    out
}

/// The loop's step budget under a selected agent's `max_steps`: the limit
/// covers the WHOLE loop (security review 2026-12-21; the executor checks
/// one round's plan, and a step-mode round is always one step).
#[must_use]
pub fn limit_steps(mut budget: Budget, agent_max: Option<usize>) -> Budget {
    if let Some(max) = agent_max {
        budget.steps = budget.steps.min(u8::try_from(max).unwrap_or(u8::MAX));
    }
    budget
}

/// First words that open a question about the device's state.  Left out on
/// purpose: `can` / `could` / `will` / `would` (polite commands), `do` and
/// `have` (imperatives too), `when` (opens a condition).
const QUESTION_LEADS: [&str; 9] = [
    "how", "what", "which", "who", "where", "why", "is", "are", "does",
];

/// Has a one-part question been answered by read-only steps (2026-12-21)?
/// The router settles a clause only when a tool holds every word of it, so
/// "how much memory is free right now" ran `mem`, then ended `no-progress`
/// when the model proposed `mem` again.  A question asks for output, and the
/// output is on the screen.  A command ("delete all logs") and a request of
/// more than one part keep the strict rule
/// (`loop_bench::every_action_settled`), and so does a loop that ran
/// anything but Advisory steps.
#[must_use]
pub fn question_answered(request: &str, clauses: usize, records: &[StepRecord]) -> bool {
    let text = request.trim();
    let body = text.trim_end_matches(['?', '.', '!', ' ']);
    let lead = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("");
    clauses <= 1
        && QUESTION_LEADS.iter().any(|q| lead.eq_ignore_ascii_case(q))
        // A second sentence may be a command: "is the log full? delete it".
        && !body.contains(['?', '!', '\n'])
        && !body.contains(". ")
        && records.iter().any(|r| r.end == StepEnd::Ok)
        && records.iter().all(|r| r.tier == Tier::Advisory)
        && !gave_up(records)
}

/// Decision after each executed round, rules in this order.  The rounds
/// limit is plan-mode only (round 1 is the first plan, so the loop allows
/// `1 + budget.rounds`); steps and wall apply to both modes.
#[must_use]
pub fn after_round(st: &LoopState) -> Option<Stop> {
    let this = || st.records.iter().filter(|r| r.round == st.round);
    if let Some(StepEnd::Refused(r)) = this()
        .map(|r| r.end)
        .find(|e| matches!(e, StepEnd::Refused(_)))
    {
        return Some(Stop::Refused(r));
    }
    let plan = st.mode == Mode::Plan;
    if plan && this().all(|r| r.end == StepEnd::Ok) {
        return Some(Stop::Done);
    }
    // The same command failing in two different rounds: a retry that
    // changed nothing is not progress.  Plan mode only (2026-12-21): a plan
    // round has run every other step already, step mode has not - it gives
    // the command up and goes on ([`step_remaining`]).
    for (i, a) in st.records.iter().enumerate() {
        if plan
            && is_failure(a.end)
            && st.records[i + 1..]
                .iter()
                .any(|b| b.cmd == a.cmd && is_failure(b.end) && b.round != a.round)
        {
            return Some(Stop::NoProgress);
        }
    }
    if plan && st.round > st.budget.rounds {
        return Some(Stop::Budget(BudgetKind::Rounds));
    }
    if st.steps_run() >= st.budget.steps {
        return Some(Stop::Budget(BudgetKind::Steps));
    }
    if st.elapsed_ms >= u64::from(st.budget.wall_s) * 1000 {
        return Some(Stop::Budget(BudgetKind::Wall));
    }
    None
}

/// Decision after the model proposed something: `kept` = steps left to
/// run after `remaining`, `answered` = the model gave a final answer.
///
/// Contract: called BEFORE the proposed round runs, and the glue has
/// usually already counted that round (`st.round` = the round being
/// authored, which has no records yet).  A plan-mode answer is therefore
/// judged on the last round that EXECUTED steps (the highest `round` in
/// `records`), never on `st.round`: an answer after a failed round is
/// `Answered` (the request was not carried out whole), only an answer
/// after an all-ok round (or before any step ran) is `Done`.  Fix
/// 2026-12-18: comparing with `st.round` always saw the empty new round
/// and turned every such answer into `Done`.
#[must_use]
pub fn after_proposal(st: &LoopState, kept: usize, answered: bool) -> Option<Stop> {
    if answered {
        let last_run = st.records.iter().map(|r| r.round).max();
        let failed_last = st
            .records
            .iter()
            .any(|r| Some(r.round) == last_run && r.end != StepEnd::Ok);
        return Some(if st.mode == Mode::Plan && !failed_last {
            Stop::Done
        } else {
            Stop::Answered
        });
    }
    if kept == 0 {
        return Some(Stop::NoProgress);
    }
    None
}

/// True when the last round that executed steps had no failure (and when
/// no step ran at all).  The glue uses it for a MODEL author that proposes
/// only commands that already passed: with every action of the request
/// done (the clause completion found nothing to add either) that is the
/// end of the work, not a stalled loop.  Real-model run 2026-12-18
/// (QEMU/HVF, 1.5B): step mode did the right steps in 10 of 10 requests
/// and then stopped `no-progress`, because the model re-proposes a done
/// step instead of writing ANSWER.
#[must_use]
pub fn last_round_clean(st: &LoopState) -> bool {
    let last_run = st.records.iter().map(|r| r.round).max();
    !st.records
        .iter()
        .any(|r| Some(r.round) == last_run && r.end != StepEnd::Ok)
}

// ── Confirmation, evidence, transcript, settings, trace (2026-12-17, task 2) ─

/// Why the operator should be asked before this round runs.  Plan mode's
/// first round is the operator's own request and never asks; afterwards a
/// changing (non-Advisory) command not seen before is a step the operator
/// has not read yet.  `full_tier` = the operator already gave the agent
/// full autonomy, so nothing is asked.  Every proposed command is
/// remembered only when it needs no approval (plan round 1, Advisory, or
/// `full_tier`): a command that produced a reason is NOT marked here, the
/// glue calls `mark_seen` after the operator's `yes`, so a declined step
/// is asked about again (fix 2026-12-17).
pub fn confirm_reasons(
    st: &mut LoopState,
    proposed: &[(&str, Tier)],
    full_tier: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let first_plan = st.mode == Mode::Plan && st.round == 1;
    for (cmd, tier) in proposed {
        // One `yes` covers one run (security review 2026-12-21): a changing
        // command that already passed is asked about again.
        let ran = *tier != Tier::Advisory
            && st
                .records
                .iter()
                .any(|r| r.end == StepEnd::Ok && r.cmd == *cmd);
        let known = !ran && st.seen.iter().any(|s| s == cmd);
        if !first_plan && !full_tier && !known && *tier != Tier::Advisory {
            out.push(alloc::format!("new changing step: {cmd}"));
        }
        if !known && !ran && (first_plan || full_tier || *tier == Tier::Advisory) {
            st.seen.push(String::from(*cmd));
        }
    }
    out
}

/// Remember commands the operator approved or the loop ran.
pub fn mark_seen(st: &mut LoopState, cmds: &[&str]) {
    for c in cmds {
        if !st.seen.iter().any(|s| s == c) {
            st.seen.push(String::from(*c));
        }
    }
}

/// Stable one-word outcome (trace lines, evidence, the console's re-plan line).
#[must_use]
pub fn end_word(e: StepEnd) -> &'static str {
    match e {
        StepEnd::Ok => "ok",
        StepEnd::Failed => "failed",
        StepEnd::Unchecked => "unchecked",
        StepEnd::Refused(_) => "refused",
        StepEnd::Skipped => "skipped",
    }
}

/// Chat-template markers that must never reach a model prompt whole
/// (2026-12-18, final review item 2).  Each is broken by a space after its
/// FIRST char, so the tokenizer cannot see a special token.  `<|` / `|>`
/// cover the `<|im_start|>` / `<|endoftext|>` family, `</` covers `</s>`
/// and the closing fence of the loop prompts' device-output block (an
/// excerpt must not be able to close the block early).
const MARKERS: [&str; 10] = [
    "<|",
    "|>",
    "</",
    "<s>",
    "<start_of_turn>",
    "<end_of_turn>",
    "[INST]",
    "[/INST]",
    "<bos>",
    "<eos>",
];

/// THE one rule for text the loop hands on (evidence, transcript, trace
/// lines, the `world: hold:` line), 2026-12-18 final review item 2: every
/// `char::is_control` char (C0 incl. newline, DEL, C1) and U+2028 / U+2029
/// become `?` - an excerpt cannot add a line of its own (a forged `ok rm
/// ...` evidence line) nor move the terminal - and chat-template markers
/// are broken.  Ordinary text passes unchanged.
pub fn neutralize(text: &str, out: &mut String) {
    for (i, c) in text.char_indices() {
        if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
            out.push('?');
            continue;
        }
        out.push(c);
        if MARKERS.iter().any(|m| text[i..].starts_with(m)) {
            out.push(' ');
        }
    }
}

/// At most `max` bytes of `s`, backed off to a char boundary, `...` when cut
/// (EFS2 / console excerpts hold UTF-8; a split char would be garbage).
/// Neutralized (2026-12-18): the cut is made first, so a marker split by
/// the cut is never completed by `...`.
fn push_trimmed(s: &str, max: usize, out: &mut String) {
    if s.len() <= max {
        neutralize(s, out);
        return;
    }
    let mut n = max;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    neutralize(&s[..n], out);
    out.push_str("...");
}

/// Compact result list handed to the model for the next call.  One line
/// per record; only the LAST executed round's failures carry an excerpt,
/// earlier rounds are one bare line each (2026-12-18, final review item
/// 10: three rounds of excerpts crowded the 1024-token plan budget; the
/// same idea as the transcript's `compact`).  Commands and excerpts go
/// through [`neutralize`].
pub fn render_evidence(records: &[StepRecord], obs_bytes: usize, out: &mut String) {
    let last = records.iter().map(|r| r.round).max();
    for (i, r) in records.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        match r.end {
            StepEnd::Ok => out.push_str("ok "),
            StepEnd::Failed | StepEnd::Unchecked => {
                out.push_str(end_word(r.end));
                out.push(' ');
            }
            StepEnd::Refused(_) => out.push_str("refused "),
            StepEnd::Skipped => out.push_str("not run "),
        }
        neutralize(&r.cmd, out);
        if matches!(r.end, StepEnd::Failed | StepEnd::Unchecked) && Some(r.round) == last {
            out.push_str(": ");
            push_trimmed(&r.excerpt, obs_bytes, out);
        }
    }
}

/// Step-mode transcript.  `compact` keeps excerpts only for the last two
/// records so a small context window is spent on the newest evidence.
pub fn render_transcript(
    records: &[StepRecord],
    obs_bytes: usize,
    compact: bool,
    out: &mut String,
) {
    let n = records.len();
    for (i, r) in records.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&alloc::format!("step {}: ", i + 1));
        neutralize(&r.cmd, out);
        out.push_str(" -> ");
        out.push_str(end_word(r.end));
        if (!compact || i + 2 >= n) && !r.excerpt.is_empty() {
            out.push('\n');
            push_trimmed(&r.excerpt, obs_bytes, out);
        }
    }
}

/// Does prompt + answer + a 64-token margin fit the model context?
#[must_use]
pub fn fits(prompt_tokens: usize, out_tokens: usize, context: usize) -> bool {
    prompt_tokens.saturating_add(out_tokens).saturating_add(64) <= context
}

/// Operator settings saved between boots (`obs_bytes` is not one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub budget: Budget,
}

impl Settings {
    /// `Step` (owner decision 2026-12-21; it was `Off` from 2026-12-18
    /// while no real-model run was recorded).  `agent loop mode off` brings
    /// the old single plan turn back.
    pub const DEFAULT: Settings = Settings {
        mode: Mode::Step,
        budget: Budget::DEFAULT,
    };
}

/// What reading `/etc/agentic/loop.conf` found (2026-12-18, final review
/// item 4): the glue classifies, [`decide_load`] decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedRead<'a> {
    /// The path resolved and nothing is there.
    NoFile,
    /// The file system answered with an error (not mounted yet, transient).
    NotReady,
    /// The file exists and could not be read whole.
    Unreadable,
    /// The file's bytes.
    Text(&'a [u8]),
}

/// Settings to use, whether to remember them for the boot (`latch`), and
/// whether to print the one "settings file invalid" note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadOutcome {
    pub settings: Settings,
    pub latch: bool,
    pub note: bool,
}

/// No file = the defaults, for good.  A file that exists but cannot be
/// used = loop OFF (never the defaults, whatever they become: an operator
/// who wrote the file meant something, and off is the old single turn)
/// with one note.  A file system that is not ready = the defaults for this
/// call only; the next use reads again (it used to latch the defaults for
/// the whole boot, silently).
#[must_use]
pub fn decide_load(r: SavedRead<'_>) -> LoadOutcome {
    let off = Settings {
        mode: Mode::Off,
        budget: Budget::DEFAULT,
    };
    let (settings, latch, note) = match r {
        SavedRead::NoFile => (Settings::DEFAULT, true, false),
        SavedRead::NotReady => (Settings::DEFAULT, false, false),
        SavedRead::Unreadable => (off, true, true),
        SavedRead::Text(b) => match core::str::from_utf8(b).ok().and_then(parse_settings) {
            Some(s) => (s, true, false),
            None => (off, true, true),
        },
    };
    LoadOutcome {
        settings,
        latch,
        note,
    }
}

/// `end`-terminated like the other saved configs, so a cut-short file is
/// rejected whole.  Strict: unknown key, bad value or duplicate = `None`.
#[must_use]
pub fn parse_settings(text: &str) -> Option<Settings> {
    let mut s = Settings::DEFAULT;
    let (mut m, mut r, mut st, mut w) = (false, false, false, false);
    let mut ended = false;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if ended {
            return None;
        }
        if line == "end" {
            ended = true;
            continue;
        }
        let (k, v) = line.split_once('=')?;
        let (k, v) = (k.trim(), v.trim());
        match k {
            "mode" => {
                if m {
                    return None;
                }
                m = true;
                s.mode = match v {
                    "plan" => Mode::Plan,
                    "step" => Mode::Step,
                    "auto" => Mode::Auto,
                    "off" => Mode::Off,
                    _ => return None,
                };
            }
            "rounds" | "steps" | "seconds" => {
                let seen = match k {
                    "rounds" => &mut r,
                    "steps" => &mut st,
                    _ => &mut w,
                };
                if *seen {
                    return None;
                }
                *seen = true;
                let n: u32 = v.parse().ok()?;
                set_budget(&mut s.budget, k, n).ok()?;
            }
            _ => return None,
        }
    }
    ended.then_some(s)
}

#[must_use]
pub fn serialize_settings(s: &Settings) -> String {
    let mode = match s.mode {
        Mode::Plan => "plan",
        Mode::Step => "step",
        Mode::Auto => "auto",
        Mode::Off => "off",
    };
    alloc::format!(
        "mode={}\nrounds={}\nsteps={}\nseconds={}\nend\n",
        mode,
        s.budget.rounds,
        s.budget.steps,
        s.budget.wall_s
    )
}

/// Bounded budget edit: rounds 1..=6, steps 1..=16, seconds 10..=600.
pub fn set_budget(b: &mut Budget, key: &str, n: u32) -> Result<(), &'static str> {
    match key {
        "rounds" if (1..=6).contains(&n) => b.rounds = n as u8,
        "steps" if (1..=16).contains(&n) => b.steps = n as u8,
        "seconds" if (10..=600).contains(&n) => b.wall_s = n as u16,
        "rounds" | "steps" | "seconds" => return Err("out of range"),
        _ => return Err("unknown budget"),
    }
    Ok(())
}

/// Audit-side record of one finished run: no request, no excerpts (either
/// may carry PHI); commands and outcomes only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEntry {
    pub mode: Mode,
    pub rounds: u8,
    pub records: Vec<StepRecord>,
    pub stop: Stop,
}

impl TraceEntry {
    /// Steps that ran, same rule as [`LoopState::steps_run`] (2026-12-18,
    /// final review item 11: `agent loop status` counted skipped records).
    #[must_use]
    pub fn steps_run(&self) -> u8 {
        count_run(&self.records)
    }
}

fn mode_word(m: Mode) -> &'static str {
    match m {
        Mode::Plan => "plan",
        Mode::Step => "step",
        Mode::Auto => "auto",
        Mode::Off => "off",
    }
}

pub fn render_trace_lines(t: &TraceEntry, out: &mut String) {
    for (i, r) in t.records.iter().enumerate() {
        out.push_str(&alloc::format!("round {} step {} ", r.round, i + 1));
        neutralize(&r.cmd, out);
        out.push(' ');
        out.push_str(end_word(r.end));
        out.push('\n');
    }
    out.push_str("stop ");
    out.push_str(t.stop.label());
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&alloc::format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn render_trace_json(t: &TraceEntry, out: &mut String) {
    out.push_str(&alloc::format!(
        "{{\"mode\":\"{}\",\"rounds\":{},\"stop\":\"{}\",\"steps\":[",
        mode_word(t.mode),
        t.rounds,
        t.stop.label()
    ));
    for (i, r) in t.records.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&alloc::format!("{{\"round\":{},\"cmd\":", r.round));
        json_str(&r.cmd, out);
        out.push_str(&alloc::format!(",\"end\":\"{}\"}}", end_word(r.end)));
    }
    out.push_str("]}");
}
