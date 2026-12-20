//! Plan bench corpus as data (pure leaf, 2026-12-06, owner request).
//!
//! `agent plan bench` used to walk a Rust array of ten requests.  The
//! corpus is now a text file: the shipped default is
//! `assets/plan_bench.conf` (100 requests), and an operator copy at
//! [`OPERATOR_PATH`] replaces it when present, so the benchmark can be
//! changed on a running device (`agent plan bench list|add|remove|load|
//! reset`) with no rebuild.  The file is deliberately NOT under
//! `.agents/nexusai/`: that tree feeds the planner prompt digest, and a
//! benchmark edit must never stale the baked KV seed.
//!
//! One request per line, `#` starts a comment, blank lines are skipped:
//!
//! ```text
//! <level> <severity> <use-case> <expect> <request ...>
//! essential critical security agent_workflow_scan,agent_status run a threat scan then show agent status
//! ```
//!
//! * `level` — `essential` | `normal` | `comprehensive`.  A run at a level
//!   covers that level and the ones before it, so `essential` requests are
//!   in every run.
//! * `severity` — `routine` | `important` | `critical`: how much a wrong
//!   plan for this request would cost the operator (a missed step on a
//!   `critical` request hides a security, storage-fault or clinical signal).
//! * `use-case` — a free lowercase label (`[a-z0-9-]`, at most
//!   [`MAX_USE_CASE_BYTES`]); the bench reports a score per label, so an
//!   operator can add labels of their own.
//! * `expect` — the tools a correct plan must invoke: clauses joined by
//!   `,` (every clause must be covered), alternatives inside a clause by
//!   `/` (any one covers it).  Matching is on a step's first `cmd` token.
//! * `request` — the rest of the line, as an operator would type it.
//! * optional tail (2026-12-18, agent loop bench): ` ;; [fault=<verb> <tool> ]
//!   check=<command> expect=<substring>` or ` ;; fault=<verb> <tool>`.  The
//!   tail starts at the LAST [`TAIL_SEP`] of the line, so a request may itself
//!   hold `;;`; a tail that does not parse refuses the line ([`Refusal::Tail`])
//!   and never becomes part of the request.  Keys come in that fixed order and
//!   `expect=` runs to the end of the line.  `fault=` takes exactly the two
//!   verbs of [`fault_tool`]; the check command's read-only tier is judged at
//!   run time, not here (this leaf knows no command table).
//!
//! The item number is the line's position among the requests (1-based), so
//! appending never renumbers and removing renumbers what follows.
//!
//! Everything here is bounded and allocation is proportional to the input,
//! which is itself capped ([`MAX_FILE_BYTES`], [`MAX_ITEMS`]).

use alloc::string::String;
use alloc::vec::Vec;

/// The shipped corpus.
pub const DEFAULT: &str = include_str!("../../assets/plan_bench.conf");
/// Operator copy; kernel-written only (the verbs below), audited.
pub const OPERATOR_PATH: &str = "/etc/agentic/plan_bench.conf";

pub const MAX_FILE_BYTES: usize = 64 * 1024;
pub const MAX_ITEMS: usize = 256;
/// Same cap the fixed corpus was held to (`planslot_bench_corpus_shape`).
pub const MAX_REQUEST_BYTES: usize = 200;
pub const MAX_USE_CASE_BYTES: usize = 16;
/// One clause per plan step at most; the console plan step cap is 6.
pub const MAX_CLAUSES: usize = 6;
pub const MAX_ALTERNATIVES: usize = 4;
/// Separates the request from the optional loop tail (2026-12-18).
pub const TAIL_SEP: &str = " ;; ";
/// The whole tail text after [`TAIL_SEP`]; keeps a corpus line one screen.
pub const MAX_TAIL_BYTES: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Essential,
    Normal,
    Comprehensive,
}

impl Level {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "essential" => Some(Self::Essential),
            "normal" => Some(Self::Normal),
            "comprehensive" => Some(Self::Comprehensive),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Essential => "essential",
            Self::Normal => "normal",
            Self::Comprehensive => "comprehensive",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Routine,
    Important,
    Critical,
}

impl Severity {
    pub const ALL: [Severity; 3] = [Self::Routine, Self::Important, Self::Critical];

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "routine" => Some(Self::Routine),
            "important" => Some(Self::Important),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Important => "important",
            Self::Critical => "critical",
        }
    }
}

/// Loop-bench tail of a corpus line (2026-12-18): an optional injected fault
/// and an optional end-state check run after the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopTail {
    /// `<verb> <tool>`, one of the two verbs [`fault_tool`] accepts.
    pub fault: Option<String>,
    /// (command, expected substring of its output).
    pub check: Option<(String, String)>,
}

/// `(tool, always)` for `loop-step-fail-once <tool>` (false) and
/// `loop-step-fail-always <tool>` (true); anything else is `None`.
pub fn fault_tool(fault: &str) -> Option<(&str, bool)> {
    let (verb, tool) = fault.split_once(' ')?;
    let always = match verb {
        "loop-step-fail-once" => false,
        "loop-step-fail-always" => true,
        _ => return None,
    };
    let ok = !tool.is_empty()
        && tool.len() <= 32
        && tool
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some((tool, always))
}

fn parse_tail(tail: &str) -> Option<LoopTail> {
    if tail.len() > MAX_TAIL_BYTES || tail.chars().any(char::is_control) {
        return None;
    }
    let (fault, rest) = match tail.strip_prefix("fault=") {
        Some(after) => match after.find(" check=") {
            Some(i) => (Some(&after[..i]), &after[i + 1..]),
            None => (Some(after), ""),
        },
        None => (None, tail),
    };
    if let Some(f) = fault {
        fault_tool(f)?;
    }
    let check = if rest.is_empty() {
        // A tail that is only a fault; an empty tail has neither.
        fault?;
        None
    } else {
        let body = rest.strip_prefix("check=")?;
        let (cmd, expect) = body.split_once(" expect=")?;
        // Keys are in a fixed order: a later key inside a value means the
        // tail was written out of order (2026-12-18 review), never a value.
        if cmd.trim().is_empty()
            || cmd != cmd.trim()
            || cmd.contains(" fault=")
            || expect.trim().is_empty()
            || expect.contains(" fault=")
            || expect.contains(" check=")
        {
            return None;
        }
        Some((String::from(cmd), String::from(expect)))
    };
    Some(LoopTail {
        fault: fault.map(String::from),
        check,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub level: Level,
    pub severity: Severity,
    pub use_case: String,
    /// Clauses (AND) of alternative tool names (OR).
    pub expect: Vec<Vec<String>>,
    pub request: String,
    /// Loop-bench tail; `None` for every plain plan-bench line.
    pub tail: Option<LoopTail>,
}

/// Stable refusal codes, printed with the line number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// PB01: fewer than five fields on the line.
    Fields,
    /// PB02: unknown level word.
    Level,
    /// PB03: unknown severity word.
    Severity,
    /// PB04: use-case label empty, too long, or outside `[a-z0-9-]`.
    UseCase,
    /// PB05: expect list empty, too many clauses/alternatives, or a tool
    /// name outside `[a-z0-9_]`.
    Expect,
    /// PB06: request empty, too long, or holding a control character.
    Request,
    /// PB07: more than [`MAX_ITEMS`] requests.
    TooMany,
    /// PB08: file larger than [`MAX_FILE_BYTES`].
    TooLarge,
    /// PB09: no request in the file.
    Empty,
    /// PB10: loop tail after ` ;; ` does not parse.
    Tail,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::Fields => "PB01 need: <level> <severity> <use-case> <expect> <request>",
            Self::Level => "PB02 level is essential, normal or comprehensive",
            Self::Severity => "PB03 severity is routine, important or critical",
            Self::UseCase => "PB04 use-case is 1-16 of a-z 0-9 -",
            Self::Expect => "PB05 expect is tool names joined by , (all) and / (any)",
            Self::Request => "PB06 request is 1-200 bytes with no control characters",
            Self::TooMany => "PB07 more than 256 requests",
            Self::TooLarge => "PB08 file larger than 64 KiB",
            Self::Empty => "PB09 no request in the file",
            Self::Tail => "PB10 tail is ;; [fault=<verb> <tool> ]check=<command> expect=<text>",
        }
    }
}

fn next_field(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

fn parse_expect(field: &str) -> Option<Vec<Vec<String>>> {
    let mut clauses = Vec::new();
    for clause in field.split(',') {
        let mut alts = Vec::new();
        for tool in clause.split('/') {
            let ok = !tool.is_empty()
                && tool.len() <= 32
                && tool
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !ok {
                return None;
            }
            alts.push(String::from(tool));
        }
        if alts.len() > MAX_ALTERNATIVES {
            return None;
        }
        clauses.push(alts);
    }
    (!clauses.is_empty() && clauses.len() <= MAX_CLAUSES).then_some(clauses)
}

/// One request line (not a comment, not blank).
pub fn parse_line(line: &str) -> Result<Item, Refusal> {
    // The tail is split off first (at the LAST separator) so the request cap
    // applies to the request alone.
    let (line, tail) = match line.rfind(TAIL_SEP) {
        Some(i) => (
            &line[..i],
            Some(parse_tail(&line[i + TAIL_SEP.len()..]).ok_or(Refusal::Tail)?),
        ),
        None => (line, None),
    };
    let (level, rest) = next_field(line).ok_or(Refusal::Fields)?;
    let (severity, rest) = next_field(rest).ok_or(Refusal::Fields)?;
    let (use_case, rest) = next_field(rest).ok_or(Refusal::Fields)?;
    let (expect, rest) = next_field(rest).ok_or(Refusal::Fields)?;
    let request = rest.trim();
    if request.is_empty() {
        return Err(Refusal::Fields);
    }
    let level = Level::parse(level).ok_or(Refusal::Level)?;
    let severity = Severity::parse(severity).ok_or(Refusal::Severity)?;
    let use_ok = !use_case.is_empty()
        && use_case.len() <= MAX_USE_CASE_BYTES
        && use_case
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !use_ok {
        return Err(Refusal::UseCase);
    }
    let expect = parse_expect(expect).ok_or(Refusal::Expect)?;
    if request.len() > MAX_REQUEST_BYTES || request.chars().any(char::is_control) {
        return Err(Refusal::Request);
    }
    Ok(Item {
        level,
        severity,
        use_case: String::from(use_case),
        expect,
        request: String::from(request),
        tail,
    })
}

/// The whole file.  `Err((line, why))`: `line` is 1-based, 0 for a
/// whole-file refusal.
pub fn parse(text: &str) -> Result<Vec<Item>, (usize, Refusal)> {
    if text.len() > MAX_FILE_BYTES {
        return Err((0, Refusal::TooLarge));
    }
    let mut items = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if items.len() >= MAX_ITEMS {
            return Err((n + 1, Refusal::TooMany));
        }
        items.push(parse_line(line).map_err(|why| (n + 1, why))?);
    }
    if items.is_empty() {
        return Err((0, Refusal::Empty));
    }
    Ok(items)
}

/// The shipped corpus, parsed.  Its validity is a host test
/// (`plan_bench_corpus_tests`), so a failure here means a corrupt image;
/// the caller then has nothing to run and says so.
pub fn default_items() -> Vec<Item> {
    parse(DEFAULT).unwrap_or_default()
}

pub fn render_expect(expect: &[Vec<String>], out: &mut String) {
    for (i, clause) in expect.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        for (j, tool) in clause.iter().enumerate() {
            if j > 0 {
                out.push('/');
            }
            out.push_str(tool);
        }
    }
}

/// The line [`parse_line`] reads back to the same item.
pub fn render_line(item: &Item) -> String {
    let mut s = String::new();
    s.push_str(item.level.name());
    s.push(' ');
    s.push_str(item.severity.name());
    s.push(' ');
    s.push_str(&item.use_case);
    s.push(' ');
    render_expect(&item.expect, &mut s);
    s.push(' ');
    s.push_str(&item.request);
    if let Some(t) = &item.tail {
        s.push_str(TAIL_SEP);
        if let Some(f) = &t.fault {
            s.push_str("fault=");
            s.push_str(f);
            if t.check.is_some() {
                s.push(' ');
            }
        }
        if let Some((cmd, expect)) = &t.check {
            s.push_str("check=");
            s.push_str(cmd);
            s.push_str(" expect=");
            s.push_str(expect);
        }
    }
    s
}

/// The file [`parse`] reads back to the same items.
pub fn render(items: &[Item]) -> String {
    let mut s = String::from("# NexusAI plan bench corpus (operator copy)\n");
    for item in items {
        s.push_str(&render_line(item));
        s.push('\n');
    }
    s
}

/// Tail selector of a [`Filter`]: lines without a loop tail, only lines with
/// one, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailSel {
    Plain,
    Loop,
    Any,
}

/// Which requests a sweep runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub level: Level,
    pub use_case: Option<String>,
    pub severity: Option<Severity>,
    /// Which lines by tail (2026-12-18): the plain plan bench sweeps only
    /// lines without one so its scores stay comparable with earlier runs.
    pub tail: TailSel,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            level: Level::Essential,
            use_case: None,
            severity: None,
            tail: TailSel::Plain,
        }
    }
}

impl Filter {
    pub fn selects(&self, item: &Item) -> bool {
        item.level <= self.level
            && match self.tail {
                TailSel::Plain => item.tail.is_none(),
                TailSel::Loop => item.tail.is_some(),
                TailSel::Any => true,
            }
            && self.severity.is_none_or(|s| s == item.severity)
            && self.use_case.as_deref().is_none_or(|u| u == item.use_case)
    }

    /// True when the filter is the plain level sweep the author gate is
    /// defined on (no use-case or severity narrowing).
    pub fn is_plain(&self) -> bool {
        self.use_case.is_none() && self.severity.is_none() && self.tail == TailSel::Plain
    }
}

/// True when some request carries this use-case label.
pub fn has_use_case(items: &[Item], label: &str) -> bool {
    items.iter().any(|i| i.use_case == label)
}

/// Planner-earned passes per use case and per severity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassTally {
    /// `(label, passes, tasks)` in first-seen order.
    pub by_use: Vec<(String, u32, u32)>,
    /// `(passes, tasks)` indexed like [`Severity::ALL`].
    pub by_severity: [(u32, u32); 3],
}

impl ClassTally {
    /// `won` = the same rule `BenchTally::model_pass` scores: a `pass*`
    /// verdict other than `pass-clause`.
    pub fn record(&mut self, item: &Item, won: bool) {
        let w = u32::from(won);
        match self.by_use.iter_mut().find(|(u, _, _)| *u == item.use_case) {
            Some(slot) => {
                slot.1 += w;
                slot.2 += 1;
            }
            None => self.by_use.push((item.use_case.clone(), w, 1)),
        }
        let s = &mut self.by_severity[item.severity as usize];
        s.0 += w;
        s.1 += 1;
    }

    /// Two lines: `agent: plan bench by use-case a:P/N ...` and
    /// `agent: plan bench by severity routine:P/N ...`; empty buckets
    /// omitted.
    pub fn summary(&self, out: &mut String) {
        use core::fmt::Write as _;
        out.push_str("agent: plan bench by use-case");
        for (u, p, t) in &self.by_use {
            let _ = write!(out, " {u}:{p}/{t}");
        }
        out.push_str("\nagent: plan bench by severity");
        for (sev, (p, t)) in Severity::ALL.iter().zip(self.by_severity.iter()) {
            if *t > 0 {
                let _ = write!(out, " {}:{p}/{t}", sev.name());
            }
        }
    }
}
