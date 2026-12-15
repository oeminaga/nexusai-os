//! Tool-call façade over `agent_registry` for the console/ReAct whitelist
//! and the plan-step renderer.
//!
//! `map_tool_name_to_command` (cli.rs) used to be a hand-rolled chain of
//! `if name == b"..." || name == b"..." { ... }` branches — one ad hoc
//! sanitizer per verb, easy to drift, hard to audit as a whole.  The
//! declarative replacement was a compiled-in tool/alias table; since
//! 2026-10-11 (spec docs/superpowers/specs/2026-10-11-agent-router-skills-
//! design.md, no-hardcoding rule) every model-callable tool is a parsed
//! `tools/<name>.json` manifest held by `agent_registry`, and this module keeps
//! only the logic that is NOT data: [`render_command`] — the ONE arg
//! sanitizer every templated tool goes through — and the deny-list
//! renderer.  The planner's tool lines are rendered by
//! `agent_plan::push_tool_line` from the router's ranked `RouteSet`.
//!
//! Two verbs do NOT fit the `{arg}` template model and stay hand-written
//! branches in `cli.rs`'s `map_tool_name_to_command` (narrower character
//! classes / positional transforms than this module's generic sanitizer
//! allows): `net_reach` (`:` -> ` ` rewrite, host/IPv4-safe charset,
//! 256-byte cap) and `vision` (path-only single arg from the tool-call path
//! even though the CLI verb itself also accepts a second `[prompt]` arg; a
//! tighter no-space path charset, 256-byte cap).  Both still have a
//! manifest purely so they show up in the planner prompt / deny list like
//! every other tool; `cli.rs` intercepts them before this module's
//! `render_command` would ever run for them.

use alloc::string::String;

/// Delegation tier a rendered command requires, mirroring
/// `console_delegation_required_tier` (cli.rs) for the exact rendered
/// command string.  Each manifest's `tier` is prompt metadata verified
/// against that function by hand (several verbs land on a different tier
/// than their read-only/mutating *appearance* would suggest, e.g. `sshd
/// status` is `Full` because the whole `sshd` verb is gated); authorization
/// itself is always decided on the RENDERED command at execution time.
pub use super::agent_manifest::{ToolManifest, ToolTier};

/// Look up a tool by its canonical name or any alias.  Owned copy: the
/// registry lock is released before the caller renders or executes.
pub fn find(name: &str) -> Option<ToolManifest> {
    super::agent_registry::find_tool(name)
}

/// Argument sanitizer shared by every templated tool: no control chars
/// (`char::is_control` — C0, DEL, and the C1 range), no `;`, 1..=128
/// bytes.  Built-in and operator-added tools render through this same
/// function (invariant: one sanitizer).
///
/// ⚠ CHANGE-CONTROL NOTE (2026-10-27, SOC 2 CC8.1-style change record):
/// this DELIBERATELY relaxes a deliberate injection-control gate.  Until
/// today the accepted charset was printable ASCII 0x20..=0x7E minus `;`;
/// non-ASCII bytes (≥0x80) were rejected outright.  The agent layer went
/// multilingual the same day (`agent_router::is_word_char`,
/// `plan_template::request_words`), so an arg-taking tool invoked from a
/// Chinese/German/Turkish request (e.g. `rag_query 血糖 指标`) must not be
/// denied for its bytes alone.  `raw` is a `&str`, i.e. valid UTF-8 by
/// construction — allowing non-ASCII chars cannot smuggle malformed byte
/// sequences.  What this gate still enforces, unchanged: control chars and
/// `;` (the command-separator class this sanitizer exists to exclude) and
/// the 128-byte cap.  Crucially, authorization was never decided here:
/// execution-tier gating is on the RENDERED command string
/// (`console_delegation_required_tier`, cli.rs — this module's stated
/// invariant), which is unchanged, and the deny-list/whitelist paths are
/// byte-for-byte what they were for ASCII args.
fn sanitize_arg(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 128 {
        return None;
    }
    if !raw.chars().all(|c| !c.is_control() && c != ';') {
        return None;
    }
    Some(String::from(raw))
}

/// Render `spec`'s CLI command, substituting `arg` into `{arg}` when the
/// template takes one.  Returns `None` when: an arg is given to a no-arg
/// tool, an arg is missing for an arg-taking tool, or the given arg fails
/// [`sanitize_arg`].
pub fn render_command(spec: &ToolManifest, arg: Option<&str>) -> Option<String> {
    match (spec.takes_arg(), arg) {
        (false, None) => Some(spec.cli_template.clone()),
        (false, Some(_)) | (true, None) => None,
        (true, Some(raw)) => {
            let sanitized = sanitize_arg(raw)?;
            Some(spec.cli_template.replacen("{arg}", &sanitized, 1))
        }
    }
}

/// Append the comma-separated list of every registered tool name — the
/// `ReAct` whitelist, `plan_step: false` tools included (canonical names
/// only; `cli.rs` supplies the surrounding "not in whitelist" framing).
/// ALL tools, not just plan-step ones: this is printed as the "Whitelist:"
/// after a rejected single-shot tool call, where `dag_*` are callable.
pub fn render_deny_list(out: &mut String) {
    super::agent_registry::with(|r| {
        for (i, t) in r.tools.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&t.name);
        }
    });
}
