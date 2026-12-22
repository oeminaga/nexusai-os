//! Agent policy (2026-12-06): what a package's policy lets a tool call do.
//!
//! Spec: docs/superpowers/specs/2026-12-06-agent-package-design.md §7.
//! Owner decision 2026-12-06: a policy only TIGHTENS.  It is consulted in
//! addition to every gate the device already has (autonomy tier on the
//! rendered command, the argument sanitizer, the operator FS ACL), never
//! instead of one, and nothing in it can raise what the agent may do.
//!
//! Pure leaf: no I/O.  The glue that knows which policy is in force is
//! `agent_registry` (active agent, running package item) and the one call
//! site is `cli.rs map_tool_name_to_command`.  Host tests:
//! `agent_policy_tests` in `tests/kernel_unit_tests.rs`.

use alloc::string::String;
use alloc::vec::Vec;

use super::agent_manifest::{ToolManifest, ToolTier};

/// `Advisory < Staged < Full`.  `ToolTier` itself carries no order (it is
/// prompt metadata everywhere else); a policy's `max_tier` needs one.
pub fn tier_rank(t: ToolTier) -> u8 {
    match t {
        ToolTier::Advisory => 0,
        ToolTier::Staged => 1,
        ToolTier::Full => 2,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub name: String,
    /// Canonical tool names.  A tool not listed is refused.
    pub allow_tools: Vec<String>,
    /// The highest manifest tier a tool may declare.
    pub max_tier: ToolTier,
    /// Refuse tools whose manifest says `egress: true`.
    pub egress_deny: bool,
    /// Tools that need a person's typed approval (`agent approve <tool>`)
    /// before each use.
    pub require_approval: Vec<String>,
}

/// Why a tool call is refused.  [`Refusal::code`] is the stable word the
/// console prints after `policy:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotAllowed,
    Tier,
    Egress,
    NeedsApproval,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotAllowed => "tool-not-allowed",
            Self::Tier => "tier-above-policy",
            Self::Egress => "egress-denied",
            Self::NeedsApproval => "needs-approval",
        }
    }
}

impl Policy {
    /// May `tool` run under this policy?  `approved` = a person approved
    /// this tool for one use.  Order: the cheapest, most general refusal
    /// first, approval last (so an approval is never spent on a call the
    /// policy refuses anyway).
    pub fn decide(&self, tool: &ToolManifest, approved: bool) -> Result<(), Refusal> {
        if !self.allow_tools.iter().any(|n| n == &tool.name) {
            return Err(Refusal::NotAllowed);
        }
        if tier_rank(tool.tier) > tier_rank(self.max_tier) {
            return Err(Refusal::Tier);
        }
        if self.egress_deny && tool.egress {
            return Err(Refusal::Egress);
        }
        if !approved && self.require_approval.iter().any(|n| n == &tool.name) {
            return Err(Refusal::NeedsApproval);
        }
        Ok(())
    }

    pub fn needs_approval(&self, tool: &str) -> bool {
        self.require_approval.iter().any(|n| n == tool)
    }
}
