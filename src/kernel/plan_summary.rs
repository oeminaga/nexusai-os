//! Post-run answer of a plan turn (2026-12-22): when a model writes one,
//! what it is asked, and what of its reply may reach the operator.
//!
//! Board 2026-12-22 (`agent loop bench step`): the 0.5B planner wrote the
//! summaries and copied the prompt's own section labels back until the token
//! limit.  The same prompts on the host: the 1.5B primary reads well, yet on
//! `key=value` status dumps it stated the opposite of the output ("no
//! default policy" for `default-policy: drop`).  A wrong sentence about a
//! device's state is worse than none, so:
//!  - a request that only asks to SHOW something gets no model text: the
//!    checklist already holds the output ([`wants_answer`]);
//!  - a question gets a short answer, printed only after [`check`] accepted
//!    it, and never when a yes/no question names something no output shows
//!    ([`asks_about_unshown`]).  The check proves figures, not meaning: a reply without a wrong
//!    number can still be wrong, so the caller labels it model-written.
//!
//! Pure: no I/O, no device state.  Host tests in `kernel_unit_tests.rs`.

use alloc::string::String;
use alloc::vec::Vec;

/// Prompt text is data; outside `.agents/nexusai/`, so the KV seed's stamp
/// does not depend on it.
pub const TEMPLATE: &str = include_str!("../../assets/agent/plan_summary.txt");

/// Bytes of step output in the prompt; whole steps are left out past it.
const OUTPUTS_MAX: usize = 3072;

/// Far below what the caller's 160-token budget holds, so a reply this short
/// was not cut by it.
const SHORT_REPLY: usize = 200;

/// Most answers one request gets; past it the request is asked whole.
const PARTS_MAX: usize = 4;

/// One executed step.  `output` = `None` unless the step passed and printed.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub cmd: &'a str,
    pub ok: bool,
    pub output: Option<&'a str>,
}

/// Why a reply was not printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Nothing left after the echoed prompt and the cut tail were removed.
    Empty,
    /// It repeats the prompt's layout instead of answering.
    Echo,
    /// A figure that neither the outputs nor the request holds.
    Figure,
    /// A failure reported although every step passed.
    InventedFailure,
    /// A step failed and the reply does not say so.
    HiddenFailure,
}

impl Reject {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Echo => "repeats the prompt",
            Self::Figure => "a figure the outputs do not show",
            Self::InventedFailure => "a failure the outputs do not show",
            Self::HiddenFailure => "a failed step left out",
        }
    }
}

/// Words that ask for an answer wherever they stand ("show the counters and
/// tell me which rule matched").
const ASKING: [&str; 10] = [
    "how",
    "what",
    "which",
    "who",
    "where",
    "why",
    "whether",
    "explain",
    "summarize",
    "summarise",
];
/// Words that ask only as the first word of a clause ("is the log full").
const ASKING_FIRST: [&str; 8] = ["is", "are", "was", "were", "does", "did", "has", "any"];

const ARTICLES: [&str; 8] = ["the", "a", "an", "any", "my", "this", "that", "our"];

/// Does the request ask a question, or only for output to be shown?
#[must_use]
pub fn wants_answer(request: &str) -> bool {
    if request.contains('?') {
        return true;
    }
    let mut first = true;
    for raw in request.split_whitespace() {
        let word = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        // "what's" asks like "what".
        let word = word.split('\'').next().unwrap_or("");
        let is = |list: &[&str]| list.iter().any(|w| word.eq_ignore_ascii_case(w));
        if is(&ASKING) || (first && is(&ASKING_FIRST)) {
            return true;
        }
        first = raw.ends_with([',', '.', ';', ':'])
            || word.eq_ignore_ascii_case("and")
            || word.eq_ignore_ascii_case("then");
    }
    false
}

/// The clauses (`agent_router::split_clauses`) to answer one by one, or
/// `None` = ask the request whole.  Asked whole, "how many packets were
/// dropped, and what is today's date" came back as "0 packets dropped today."
/// (QEMU 2026-12-22): two parts merged, one lost, and no figure wrong.
/// Whole when a clause after the first question does not ask by itself ("how
/// much ram, and storage is free") or is too short to stand alone ("why"):
/// split, that part would go unanswered.
#[must_use]
pub fn question_parts<'a>(clauses: &[&'a str]) -> Option<Vec<&'a str>> {
    if clauses.len() < 2 {
        return None;
    }
    let first = clauses.iter().position(|c| wants_answer(c))?;
    let asking = &clauses[first..];
    let alone = |c: &&str| wants_answer(c) && c.split_whitespace().count() >= 3;
    (asking.len() <= PARTS_MAX && asking.iter().all(alone)).then(|| asking.to_vec())
}

/// The newest run of each command, in the order of those runs: a failure
/// the loop recovered from is not the state to report.
#[must_use]
pub fn latest<'a>(steps: &[Step<'a>]) -> Vec<Step<'a>> {
    steps
        .iter()
        .enumerate()
        .filter(|(i, s)| !steps[i + 1..].iter().any(|later| later.cmd == s.cmd))
        .map(|(_, s)| *s)
        .collect()
}

/// The steps that ran the command `head` ("fw stats"); all of them when none
/// did or the clause names no command.
#[must_use]
pub fn steps_for<'a>(head: Option<&str>, steps: &[Step<'a>]) -> Vec<Step<'a>> {
    let own: Vec<Step<'a>> = steps
        .iter()
        .filter(|s| {
            head.and_then(|h| s.cmd.strip_prefix(h))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        })
        .copied()
        .collect();
    if own.is_empty() {
        steps.to_vec()
    } else {
        own
    }
}

/// Is there a yes/no question about something no output names?  The model
/// answers such a question anyway: asked "is encryption at rest active" over
/// `SEC hipaa=no vault=initialized`, the 1.5B said "not active" (QEMU
/// 2026-12-22).  The subject is the first word after the question word, an
/// article skipped, and has to stand in a command or a passed step's output.
/// `fw` does not count for "firewall": no answer is the safe side.
#[must_use]
pub fn asks_about_unshown(request: &str, steps: &[Step<'_>]) -> bool {
    let shown = |word: &str| {
        let word = word.to_ascii_lowercase();
        steps.iter().any(|s| {
            s.cmd.to_ascii_lowercase().contains(&word)
                || (s.ok
                    && s.output
                        .is_some_and(|o| usable(o).to_ascii_lowercase().contains(&word)))
        })
    };
    let mut first = true;
    let mut subject_next = false;
    for raw in request.split_whitespace() {
        let word = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let is = |list: &[&str]| list.iter().any(|w| word.eq_ignore_ascii_case(w));
        if subject_next && !word.is_empty() && !is(&ARTICLES) {
            if !shown(word) {
                return true;
            }
            subject_next = false;
        } else if is(&["whether", "if"]) || (first && is(&ASKING_FIRST)) {
            subject_next = true;
        }
        first = raw.ends_with([',', '.', ';', ':', '?']) || is(&["and", "then"]);
    }
    false
}

/// Was a document searched and nothing found?  A model asked all the same
/// answers from what it knows of such things, not from the document.
#[must_use]
pub fn document_is_silent(steps: &[Step<'_>]) -> bool {
    let silent = |s: &Step<'_>| {
        s.output
            .is_some_and(|o| o.trim_end().ends_with(super::doc_line::NOT_THERE))
    };
    !steps.is_empty() && steps.iter().all(silent)
}

/// An excerpt that ends in `...` was cut inside its last line: half a figure
/// is a wrong figure, so that line goes (unless it is the only one).
fn whole_lines(output: &str) -> &str {
    match output.strip_suffix("...") {
        Some(cut) => cut.rfind('\n').map_or(output, |at| &output[..at]),
        None => output,
    }
}

/// The part of an output an answer may rest on.  When the first line says
/// the value is not set, that line is the whole result: `date` without a
/// clock goes on with the build time, and the model gave it as today's date
/// (board 2026-12-22).  [`check`] then refuses any figure from the rest.
fn usable(output: &str) -> &str {
    let text = whole_lines(output);
    let first = text.trim_start().lines().next().unwrap_or("");
    if first.contains(": not set") {
        first
    } else {
        text
    }
}

/// Render [`TEMPLATE`].  The caller passes text already neutralized for a
/// model (`agent_loop::neutralize`).
pub fn build_prompt(request: &str, steps: &[Step<'_>], out: &mut String) {
    let mut outputs = String::new();
    for s in steps {
        let body = match (s.ok, s.output) {
            (true, Some(text)) => usable(text),
            (true, None) => "(this command printed nothing)",
            (false, _) => "(this command failed: no result)",
        };
        if outputs.len() + s.cmd.len() + body.len() + 5 > OUTPUTS_MAX {
            break;
        }
        for part in ["$ ", s.cmd, "\n", body, "\n\n"] {
            outputs.push_str(part);
        }
    }
    // One pass over the template: a `{{request}}` inside an output stays text.
    let mut rest = TEMPLATE.trim_end();
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(tail) = rest.strip_prefix("{{outputs}}") {
            out.push_str(outputs.trim_end_matches('\n'));
            out.push('\n');
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("{{request}}") {
            out.push_str(request);
            rest = tail;
        } else {
            out.push_str("{{");
            rest = &rest[2..];
        }
    }
    out.push_str(rest);
}

/// Every run of digits, leading zeros dropped ("09" = "9").
fn figures(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|d| !d.is_empty())
        .map(|d| {
            let t = d.trim_start_matches('0');
            if t.is_empty() {
                "0"
            } else {
                t
            }
        })
}

/// Is `before` (text up to a dot) just a list number on its line ("2")?
fn ends_list_marker(before: &str) -> bool {
    let line = before.rsplit('\n').next().unwrap_or("").trim_start();
    !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit())
}

/// A line without its list number: "2. " is layout, not a figure.
fn without_marker(line: &str) -> &str {
    match line.split_once(". ") {
        Some((head, tail)) if ends_list_marker(head) => tail,
        _ => line,
    }
}

/// Text up to the last finished sentence; `None` when no sentence ends.
/// A dot inside a figure or a name ("0.1.2") does not end one.
fn finished(text: &str) -> Option<&str> {
    let text = text.trim_end();
    let b = text.as_bytes();
    (0..b.len())
        .rev()
        .find(|&i| {
            matches!(b[i], b'.' | b'!' | b'?')
                && b.get(i + 1).is_none_or(u8::is_ascii_whitespace)
                && !ends_list_marker(&text[..i])
        })
        .map(|i| &text[..=i])
}

fn says_failed(lower: &str) -> bool {
    [
        "fail",
        "skipped",
        "did not run",
        "not executed",
        "no output",
        "no result",
        "error",
        "unavailable",
        "could not",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// Is the reply the command itself, whole or cut short?  "doc find
/// /var/docs/manual." was one (QEMU 2026-12-29).
fn copies_command(text: &str, cmd: &str) -> bool {
    let said = text.trim_matches(|c: char| !c.is_alphanumeric());
    said.len() > 3 && cmd.starts_with(said)
}

/// What of `reply` may be printed.  `cut` = it does not end like a sentence
/// (`console_view::reply_looks_cut`); the unfinished one is dropped.
pub fn check<'a>(
    reply: &'a str,
    request: &str,
    steps: &[Step<'_>],
    cut: bool,
) -> Result<&'a str, Reject> {
    let mut text = reply.trim();
    // The small model likes to open with the request itself.
    if let Some((head, tail)) = text.split_once('\n') {
        if head
            .trim()
            .trim_end_matches([':', '?', '.'])
            .eq_ignore_ascii_case(request.trim().trim_end_matches(['?', '.']))
        {
            text = tail.trim();
        }
    }
    if cut {
        // No finished sentence: a short reply is one the model wrote without
        // a full stop ("The link is up"), a long one hit the limit.
        text = finished(text).unwrap_or(if text.len() < SHORT_REPLY { text } else { "" });
    }
    if !text.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err(Reject::Empty);
    }
    if text.eq_ignore_ascii_case(request.trim())
        || text.lines().any(|l| l.trim_start().starts_with("$ "))
        || text.contains("The operator asked")
        || steps.iter().any(|s| copies_command(text, s.cmd))
    {
        return Err(Reject::Echo);
    }
    let shown: Vec<&str> = steps
        .iter()
        .filter(|s| s.ok)
        .filter_map(|s| s.output.map(usable))
        .collect();
    let known = |n: &str| {
        shown
            .iter()
            .copied()
            .chain(steps.iter().map(|s| s.cmd))
            .chain(core::iter::once(request))
            .any(|t| figures(t).any(|k| k == n))
    };
    if !text
        .lines()
        .map(without_marker)
        .flat_map(figures)
        .all(known)
    {
        return Err(Reject::Figure);
    }
    let lower = text.to_ascii_lowercase();
    if steps.iter().any(|s| !s.ok) {
        if !says_failed(&lower) {
            return Err(Reject::HiddenFailure);
        }
    } else if super::agent_plan::summary_claims_unseen_failure(text, &shown) {
        return Err(Reject::InventedFailure);
    }
    Ok(text)
}
