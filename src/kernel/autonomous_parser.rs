//! Autonomous-agent action parser — the security boundary that keeps
//! the agent inside its allow-list.
//!
//! Kept as a leaf module (no kernel imports) so the parser can be
//! `#[path]`-mounted by host tests and exercised independently of
//! the LLM engine / FS / audit chain.  A regression that lets a
//! `reboot` or `format_disk` keyword sneak past this parser would
//! widen the agent's authority silently, so every change here is
//! pinned by a host test.

#![allow(dead_code)]

use alloc::string::{String, ToString};

/// Allow-listed actions the autonomous agent may invoke without
/// operator approval.  Anything outside this enum surfaces as
/// `ParseError::ActionRejected(kind)` and the caller converts that
/// into a defensive `alert(...)` so the operator still sees the
/// attempted action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentAction {
    None,
    Note(String),
    Alert(String),
    ClearCache(CacheKind),
    Suggest(String),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CacheKind {
    LlmPrompt,
    FsReadahead,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// `<action>` content didn't parse against the allow-list.  The
    /// `&'static str` argument tags which guard fired so the audit
    /// chain can correlate refusals (`unknown_action`,
    /// `clear_cache_kind`, `note_empty`, etc.).
    ActionRejected(&'static str),
}

/// Parse the captured `<action>` body into an `AgentAction`.
///
/// Recognised forms (case-sensitive on the keyword, case-insensitive
/// on the `none` sentinel which models like to capitalise):
///
/// ```text
///   ""                            → AgentAction::None
///   "none"  /  "None" / "NONE"    → AgentAction::None
///   "note: <text>"                → AgentAction::Note(text)
///   "alert: <text>"               → AgentAction::Alert(text)
///   "clear_cache: llm_prompt"     → AgentAction::ClearCache(LlmPrompt)
///   "clear_cache: fs_readahead"   → AgentAction::ClearCache(FsReadahead)
///   "suggest: <cmd>"              → AgentAction::Suggest(cmd)
/// ```
///
/// Anything else is rejected.  In particular, words like `reboot`,
/// `format`, `delete`, `shutdown` MUST surface as
/// `ActionRejected("unknown_action")` — that's the whole point of the
/// allow-list.  The host test `unknown_kinds_rejected` pins this.
pub fn parse_action(body: &str) -> Result<AgentAction, ParseError> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(AgentAction::None);
    }
    let (kind, arg) = match trimmed.find(':') {
        Some(i) => (&trimmed[..i], trimmed[i + 1..].trim()),
        None => (trimmed, ""),
    };
    match kind {
        "note" => {
            if arg.is_empty() {
                Err(ParseError::ActionRejected("note_empty"))
            } else {
                Ok(AgentAction::Note(arg.to_string()))
            }
        }
        "alert" => {
            if arg.is_empty() {
                Err(ParseError::ActionRejected("alert_empty"))
            } else {
                Ok(AgentAction::Alert(arg.to_string()))
            }
        }
        "clear_cache" => match arg {
            "llm_prompt" => Ok(AgentAction::ClearCache(CacheKind::LlmPrompt)),
            "fs_readahead" => Ok(AgentAction::ClearCache(CacheKind::FsReadahead)),
            _ => Err(ParseError::ActionRejected("clear_cache_kind")),
        },
        "suggest" => {
            if arg.is_empty() {
                Err(ParseError::ActionRejected("suggest_empty"))
            } else {
                Ok(AgentAction::Suggest(arg.to_string()))
            }
        }
        _ => Err(ParseError::ActionRejected("unknown_action")),
    }
}
