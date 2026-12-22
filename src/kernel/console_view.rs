//! Pure leaf: operator-console presentation helpers — the agent action
//! journal view (`agent journal`) and indented step-output blocks for the
//! plan-DAG echo. No fs/uart dependencies so the logic is host-testable
//! (`tests/kernel_unit_tests.rs`), mirroring the `console_line.rs` /
//! `par_slot.rs` pattern.
//!
//! These are RENDERINGS only: the on-disk journal
//! (`/var/log/agent-actions.log`) keeps its `tick= action= outcome= reason=`
//! wire format untouched — that file is the audit artifact (SOC 2 CC7.2,
//! HIPAA §164.312(b)); `read_console_recent_journal_outcome` parses the
//! file, never this view, so presentation changes cannot drift the audit
//! trail.
//!
//! Why this exists (board 2026-10-25): a widened zero-hit route planned
//! `agent_journal` for "check cpu" and the console dumped the raw 1 KiB
//! journal tail — multi-line `tick=` rows wrapping mid-screen between the
//! `dag: [i/N]` progress lines. The view below collapses the periodic
//! workflow heartbeat ticks (the dominant noise source), renders ages
//! instead of raw counter values, and aligns columns; the DAG echo indents
//! a step's captured output so it groups under its progress line.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// One parsed journal line: `tick=<u64> action=<tok> outcome=<tok>
/// reason=<rest of line>` (the reason is free-form and may contain spaces —
/// see `append_journal_entry` and the workflow reviewers' kv reasons).
pub struct JournalEntry<'a> {
    pub tick: u64,
    pub action: &'a str,
    pub outcome: &'a str,
    pub reason: &'a str,
}

/// Parse every well-formed journal line in `text`; malformed or partial
/// lines (the tail window can start mid-line) are skipped.
pub fn parse_journal_entries(text: &str) -> Vec<JournalEntry<'_>> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("tick=") else {
            continue;
        };
        let Some((tick_s, rest)) = rest.split_once(' ') else {
            continue;
        };
        let Ok(tick) = tick_s.parse::<u64>() else {
            continue;
        };
        let Some(rest) = rest.strip_prefix("action=") else {
            continue;
        };
        let Some((action, rest)) = rest.split_once(' ') else {
            continue;
        };
        let Some(rest) = rest.strip_prefix("outcome=") else {
            continue;
        };
        let Some((outcome, rest)) = rest.split_once(' ') else {
            continue;
        };
        let Some(reason) = rest.strip_prefix("reason=") else {
            continue;
        };
        out.push(JournalEntry {
            tick,
            action,
            outcome,
            reason,
        });
    }
    out
}

/// The error-triage journal reason (`solution=... auth_pressure=N ...`,
/// written by `agent_control::execute_error_triage`) in plain words: what was
/// found and the command to type next.  Board 2026-12-22: "how to fix the
/// errors in the operating system" got counters and no answer.  Triage reads
/// five counters and no log, so a clean result says so instead of claiming
/// the system has no errors.  `None` when `reason` is not a triage reason.
pub fn triage_findings(reason: &str) -> Option<Vec<String>> {
    let field = |key: &str| {
        reason
            .split_whitespace()
            .find_map(|t| t.strip_prefix(key)?.strip_prefix('='))
    };
    let count = |key: &str| field(key).and_then(|v| v.parse::<u32>().ok());
    let solution = field("solution")?;
    let auth = count("auth_pressure")?;
    let security = count("security_pressure")?;
    let threats = count("findings")?;
    let storage = count("storage_warning")?;
    let llm = field("llm_error")?;

    let mut out = Vec::new();
    let mut add = |found: core::fmt::Arguments<'_>| {
        let mut line = String::new();
        let _ = line.write_fmt(found);
        out.push(line);
    };
    if auth > 0 {
        add(format_args!(
            "failed sign-ins: {auth} counted -> agent journal, then log show event"
        ));
    }
    // The reason has no firewall field: "off" is only visible through the
    // chosen solution, and with events counted the two cannot be told apart.
    let inspect = solution.starts_with("inspect-firewall");
    match (security, inspect) {
        (0, true) => add(format_args!("firewall: turned off -> fw status")),
        (0, false) => {}
        (n, true) => add(format_args!(
            "security events: {n} counted, and the firewall may be off -> fw status"
        )),
        (n, false) => add(format_args!("security events: {n} counted -> fw status")),
    }
    if threats > 0 {
        add(format_args!(
            "threat scan: {threats} suspicious file(s) -> agent workflow run scan"
        ));
    }
    if storage > 0 {
        add(format_args!("storage: more than 80 % used -> fs status"));
    }
    if llm != "none" {
        add(format_args!(
            "language model: last error {llm} -> llm status"
        ));
    }
    if out.is_empty() {
        out.push(String::from(
            "nothing to fix in sign-ins, firewall, threat scan, storage space or language model",
        ));
        out.push(String::from(
            "the logs were not read -> log show event, storage events",
        ));
    }
    Some(out)
}

/// A routine entry is a periodic autonomous workflow heartbeat that
/// succeeded: `agent-workflow-log-review` / `-firewall-audit` / … fire on a
/// timer whether or not anything happened, and dominated the board's
/// console dump. Failures and non-workflow actions (llm-plan fallbacks,
/// operator CLI verbs) always stay visible.
pub fn is_routine_tick(entry: &JournalEntry<'_>) -> bool {
    entry.outcome == "success" && entry.action.starts_with("agent-workflow-")
}

/// Compact age rendering: `<60s` → `12s`, `<60m` → `5m`, `<48h` → `9h`,
/// else `3d`. Future ticks (clock/domain skew) clamp to `0s`.
pub fn format_age(now_ticks: u64, tick: u64, hz: u64, out: &mut String) {
    let secs = if hz == 0 || tick > now_ticks {
        0
    } else {
        (now_ticks - tick) / hz
    };
    if secs < 60 {
        let _ = write!(out, "{secs}s");
    } else if secs < 3600 {
        let _ = write!(out, "{}m", secs / 60);
    } else if secs < 48 * 3600 {
        let _ = write!(out, "{}h", secs / 3600);
    } else {
        let _ = write!(out, "{}d", secs / 86400);
    }
}

pub struct JournalViewStats {
    /// Well-formed entries in the window.
    pub total: usize,
    /// Routine heartbeat ticks hidden by the default view (0 when a filter
    /// or `all` is given — explicit views hide nothing).
    pub hidden_routine: usize,
    /// Entries actually rendered.
    pub shown: usize,
}

/// Render the journal tail for the console.
///
/// `filter`: `None` hides routine workflow heartbeats; `Some("all")` shows
/// every entry; `Some(word)` keeps only lines containing `word`
/// (case-sensitive substring over the raw line, so `cpu`, a tick value, or
/// `outcome=failure` all work). The view is newest-last, matching the file.
pub fn render_journal(
    text: &str,
    now_ticks: u64,
    hz: u64,
    filter: Option<&str>,
    out: &mut String,
) -> JournalViewStats {
    let entries = parse_journal_entries(text);
    let show_all = filter == Some("all");
    let substring = match filter {
        Some("all") | None => None,
        Some(word) => Some(word),
    };

    let mut body = String::new();
    let mut hidden_routine = 0usize;
    let mut shown = 0usize;
    for entry in &entries {
        if let Some(word) = substring {
            // Match against the raw line shape so any field is searchable.
            let mut raw = String::with_capacity(96);
            let _ = write!(
                raw,
                "tick={} action={} outcome={} reason={}",
                entry.tick, entry.action, entry.outcome, entry.reason
            );
            if !raw.contains(word) {
                continue;
            }
        } else if !show_all && is_routine_tick(entry) {
            hidden_routine += 1;
            continue;
        }
        shown += 1;
        let mut age = String::new();
        format_age(now_ticks, entry.tick, hz, &mut age);
        let _ = writeln!(
            body,
            "  {:>5} ago  {:<30} {:<9} {}",
            age, entry.action, entry.outcome, entry.reason
        );
    }

    let stats = JournalViewStats {
        total: entries.len(),
        hidden_routine,
        shown,
    };

    if entries.is_empty() {
        out.push_str("agent journal: no entries\n");
        return stats;
    }
    let _ = write!(out, "agent journal: {} entr", entries.len());
    out.push_str(if entries.len() == 1 { "y" } else { "ies" });
    if hidden_routine > 0 {
        let _ = write!(
            out,
            ", {hidden_routine} routine hidden ('agent journal all' to show)"
        );
    }
    if let Some(word) = substring {
        let _ = write!(out, ", filter '{word}': {shown} match");
        out.push_str(if shown == 1 { "" } else { "es" });
    }
    out.push('\n');
    if shown == 0 {
        out.push_str("  (nothing to show)\n");
    } else {
        out.push_str(&body);
    }
    stats
}

/// Indent a captured console block: `prefix` is inserted at the start and
/// after every `\n` that has more bytes following it, so a DAG step's
/// echoed output reads as a block under its `dag: [i/N] ... ok` line.
/// `\r\n` endings pass through untouched.
pub fn indent_block(block: &[u8], prefix: &str, out: &mut Vec<u8>) {
    if block.is_empty() {
        return;
    }
    out.extend_from_slice(prefix.as_bytes());
    for (i, &b) in block.iter().enumerate() {
        out.push(b);
        if b == b'\n' && i + 1 < block.len() {
            out.extend_from_slice(prefix.as_bytes());
        }
    }
}

// ── Plan-run checklist (2026-11-02) ─────────────────────────────────────────
// Board transcript 2026-11-02, "check cpu": the plan turn printed the raw plan
// JSON, seven full command dumps (`htop` key=value tail, a 700-column `npu
// status` line) and step ids such as `sk1s3` that name nothing. The checklist
// below is the operator view of an `agent-plan` run: one row per step named by
// the command that really ran, plus a short preview. It is a RENDERING only:
// the synthesis prompt still reads the unfiltered capture and `dag output`
// prints it whole, so nothing is lost by what a preview leaves out.

/// Lines a successful step may show under its row. Five fits the `htop` head
/// exactly (CPU bar, Mem bar, Mem scope, Mem holds, CPU split).
pub const STEP_PREVIEW_LINES: usize = 5;
/// Preview text width: the console's 80 columns minus [`STEP_BODY_INDENT`] and
/// one spare cell, so a clipped line can never wrap (the pager counts columns
/// the same way, `CONSOLE_PAGER_COLUMNS`).
pub const STEP_PREVIEW_COLS: usize = 73;
/// Indent of every line printed under a step row.
pub const STEP_BODY_INDENT: &str = "      ";

const SGR_RESET: &str = "\x1b[0m";
const SGR_DIM: &str = "\x1b[2m";
const SGR_GREEN: &str = "\x1b[32m";
const SGR_RED: &str = "\x1b[31m";

/// Final state of one row of the checklist.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum StepMark {
    Ok,
    Failed,
    Skipped,
}

/// Compact duration: `340ms`, `1.2s`, `2m05s`.
pub fn format_elapsed_ms(ms: u64, out: &mut String) {
    if ms < 1000 {
        let _ = write!(out, "{ms}ms");
    } else if ms < 60_000 {
        let _ = write!(out, "{}.{}s", ms / 1000, (ms % 1000) / 100);
    } else {
        let _ = write!(out, "{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000);
    }
}

/// The in-flight row. The caller overwrites it (`\r\x1b[K`) with
/// [`render_step_row`] when the step ends.
pub fn render_step_running(pos: usize, total: usize, label: &str, out: &mut String) {
    let _ = write!(out, "  {SGR_DIM}·{SGR_RESET} [{pos}/{total}] {label} …");
}

/// One finished row, without a line ending: `  ✓ [1/7] htop  1.2s`.
/// `attempt` is named only when a step failed after a retry.
pub fn render_step_row(
    mark: StepMark,
    pos: usize,
    total: usize,
    label: &str,
    elapsed_ms: Option<u64>,
    attempt: u8,
    out: &mut String,
) {
    let (color, glyph) = match mark {
        StepMark::Ok => (SGR_GREEN, "✓"),
        StepMark::Failed => (SGR_RED, "✗"),
        StepMark::Skipped => (SGR_DIM, "-"),
    };
    let _ = write!(out, "  {color}{glyph}{SGR_RESET} [{pos}/{total}] {label}");
    match mark {
        StepMark::Ok => {}
        StepMark::Failed if attempt > 1 => {
            let _ = write!(out, "  {SGR_RED}failed (attempt {attempt}){SGR_RESET}");
        }
        StepMark::Failed => {
            let _ = write!(out, "  {SGR_RED}failed{SGR_RESET}");
        }
        StepMark::Skipped => {
            let _ = write!(out, "  {SGR_DIM}skipped{SGR_RESET}");
        }
    }
    if let Some(ms) = elapsed_ms {
        out.push_str("  ");
        out.push_str(SGR_DIM);
        format_elapsed_ms(ms, out);
        out.push_str(SGR_RESET);
    }
}

/// Clip `line` to `cols` display cells, ending in `…` when anything was cut.
fn clip_to_cols(line: &str, cols: usize, out: &mut String) {
    let mut used = 0usize;
    let mut fits_end = 0usize;
    for (i, ch) in line.char_indices() {
        let w = super::unicode_width::char_width(ch);
        if used + w > cols {
            // Room for the ellipsis: back off to the last boundary at or
            // below cols - 1 cells.
            let mut kept = 0usize;
            let mut end = 0usize;
            for (j, c) in line.char_indices() {
                let cw = super::unicode_width::char_width(c);
                if kept + cw + 1 > cols {
                    break;
                }
                kept += cw;
                end = j + c.len_utf8();
            }
            out.push_str(&line[..end]);
            out.push('…');
            return;
        }
        used += w;
        fits_end = i + ch.len_utf8();
    }
    out.push_str(&line[..fits_end]);
}

/// Text of a capture with CSI / two-byte escapes and CRs removed. Previews
/// measure and clip display cells, so an escape must not count as text.
fn plain_text(captured: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(captured.len());
    let mut i = 0usize;
    while i < captured.len() {
        let b = captured[i];
        i += 1;
        if b == 0x1b {
            if captured.get(i) == Some(&b'[') {
                i += 1;
                while i < captured.len() && !(0x40..=0x7e).contains(&captured[i]) {
                    i += 1;
                }
            }
            i += 1;
        } else if b != b'\r' {
            bytes.push(b);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Lines of output a preview did not show, for the `… N more lines` hint.
pub struct PreviewStats {
    pub shown: usize,
    pub hidden: usize,
}

/// Render the preview of a successful step's capture: the first paragraph (a
/// blank line separates the human head from the machine key=value tail, the
/// `htop` contract), at most `max_lines` lines clipped to `cols` cells, each
/// CRLF-terminated. When lines remain, a dim hint names the verb that prints
/// them: `… 38 more lines: dag output 1`.
pub fn render_step_preview(
    captured: &[u8],
    max_lines: usize,
    cols: usize,
    pos: usize,
    out: &mut String,
) -> PreviewStats {
    let text = plain_text(captured);
    let mut shown = 0usize;
    let mut hidden = 0usize;
    let mut in_head = true;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            // Leading blanks are not the end of the head.
            in_head = in_head && shown == 0;
            continue;
        }
        if in_head && shown < max_lines {
            out.push_str(STEP_BODY_INDENT);
            clip_to_cols(line, cols, out);
            out.push_str("\r\n");
            shown += 1;
        } else {
            hidden += 1;
        }
    }
    if hidden > 0 {
        let noun = if hidden == 1 { "line" } else { "lines" };
        let _ = write!(
            out,
            "{STEP_BODY_INDENT}{SGR_DIM}… {hidden} more {noun}: dag output {pos}{SGR_RESET}\r\n"
        );
    }
    PreviewStats { shown, hidden }
}

/// The line closing a checklist: `done: 7 ok · 12.3s`, naming the failed and
/// skipped counts only when there are any.
pub fn render_run_summary(ok: usize, failed: usize, skipped: usize, ms: u64, out: &mut String) {
    let color = if failed > 0 { SGR_RED } else { SGR_GREEN };
    let _ = write!(out, "  {color}done{SGR_RESET}: {ok} ok");
    if failed > 0 {
        let _ = write!(out, ", {failed} failed");
    }
    if skipped > 0 {
        let _ = write!(out, ", {skipped} skipped");
    }
    let _ = write!(out, " {SGR_DIM}· ");
    format_elapsed_ms(ms, out);
    out.push_str(SGR_RESET);
}

/// `part` as a percentage of `whole`, or `na` when there is no window to
/// measure against. `npu status` printed `npu_bound_pct=581372600` and
/// `attn=…/204706400%` from a zero-token, zero-wall decode window (board
/// 2026-11-02): dividing by `whole.max(1)` turns "no window" into a number.
pub fn write_pct_or_na(part: u64, whole: u64, out: &mut String) {
    if whole == 0 {
        out.push_str("na");
    } else {
        let _ = write!(out, "{}", part.saturating_mul(100) / whole);
    }
}

/// Whether a finished model reply stopped mid-sentence, which on the plan
/// summary means it ran into its token budget (board 2026-11-02: the report
/// ended at "2. The actual console output of"). The stream is already on the
/// screen, so the caller can only say so.
pub fn reply_looks_cut(reply: &str) -> bool {
    let t = reply.trim_end();
    !t.is_empty() && !t.ends_with(['.', '!', '?', ':', ')', ']', '`', '"', '*'])
}
