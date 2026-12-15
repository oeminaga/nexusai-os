//! Guarded firewall configuration apply layer (2026-06-04).
//!
//! The SINGLE path through which any agent-driven UI (Mode R = pure-Rust
//! `agent_ui` panels in cli.rs; Mode P = the `_firewall` `MicroPython` module via
//! python.rs FFI) mutates the firewall.  Every mutation passes four gates:
//!   1. validate args            (this module + `firewall::parse_*`)
//!   2. arm gate                 (cli.rs arms only after the autonomy check)
//!   3. confirm-on-destructive   (`agent_ui::confirm`, pure Rust, unspoofable)
//!   4. provenance audit         (`logging::log_security`, action "gui-config-apply")
//!      It then calls the existing `firewall::*_live` setter (which persists + logs
//!      the operation itself).

use crate::arch::aarch64;
use crate::kernel::agent_ui;
use crate::kernel::firewall::{self, Action, DefaultPolicy, FirewallError, Protocol, Rule};
use crate::kernel::logging::{self, LogOutcome};
use core::sync::atomic::{AtomicBool, Ordering};

/// Errors surfaced to callers (mapped to console text in Mode R, to a Python
/// exception in Mode P).
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FwConfigError {
    /// The FFI/UI path is not armed (cli.rs did not pass the autonomy gate).
    NotArmed,
    /// A destructive op's confirm modal was declined (or no display / timeout).
    ConfirmDenied,
    /// An argument failed validation.
    BadArg,
    /// The underlying firewall returned an error.
    Firewall(FirewallError),
}

/// Set only by cli.rs after `console_authorize_delegated_command` passes, for
/// the duration of an agent config session.  Mode P FFI refuses to mutate when
/// this is false, so generated Python cannot exceed the operator's autonomy.
static ARMED: AtomicBool = AtomicBool::new(false);

pub fn arm() {
    ARMED.store(true, Ordering::Release);
}

pub fn disarm() {
    ARMED.store(false, Ordering::Release);
}

pub fn is_armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

/// The three lockout-risky operations require an on-screen confirm.
///
/// Calls `agent_ui::confirm` which returns `false` on no-display / timeout /
/// decline.  Any non-confirmation maps to `FwConfigError::ConfirmDenied` so the
/// caller's operation is aborted cleanly.
fn confirm_destructive(title: &str, body: &str) -> Result<(), FwConfigError> {
    if agent_ui::confirm(title, body) {
        Ok(())
    } else {
        Err(FwConfigError::ConfirmDenied)
    }
}

fn audit_provenance(detail: &str) {
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "gui-config-apply",
        "ruleset",
        LogOutcome::Info,
        detail,
    );
}

pub fn parse_action(s: &str) -> Option<Action> {
    match s.trim().to_ascii_lowercase().as_str() {
        "allow" | "accept" | "0" => Some(Action::Allow),
        "drop" | "deny" | "1" => Some(Action::Drop),
        "reject" | "2" => Some(Action::Reject),
        _ => None,
    }
}

pub fn parse_protocol(s: &str) -> Option<Protocol> {
    match s.trim().to_ascii_lowercase().as_str() {
        "any" | "*" | "0" => Some(Protocol::Any),
        "tcp" | "6" => Some(Protocol::Tcp),
        "udp" | "17" => Some(Protocol::Udp),
        "icmp" | "1" => Some(Protocol::Icmp),
        _ => None,
    }
}

/// Parse an IP address string into `(ip, mask)`.
///
/// Accepts:
/// - `""` / whitespace-only → wildcard; caller must guard with `is_empty()` before calling.
/// - `"a.b.c.d/prefix"` → CIDR notation via `firewall::parse_cidr`
/// - `"a.b.c.d"` → dotted quad; treated as a /32 host address
fn parse_ip_field(s: &str) -> Option<(u32, u32)> {
    let s = s.trim();
    if s.contains('/') {
        firewall::parse_cidr(s.as_bytes())
    } else {
        // Plain dotted quad — treat as /32.
        // Synthesise a CIDR string by appending "/32".
        let mut buf = [0u8; 20];
        let sb = s.as_bytes();
        if sb.len() + 3 > buf.len() {
            return None;
        }
        buf[..sb.len()].copy_from_slice(sb);
        buf[sb.len()] = b'/';
        buf[sb.len() + 1] = b'3';
        buf[sb.len() + 2] = b'2';
        firewall::parse_cidr(&buf[..sb.len() + 3])
    }
}

/// Build + validate a `Rule` from string fields (used by both modes).
/// `src`/`dst` accept "" (wildcard), a dotted quad, or CIDR; `port` "" == any.
pub fn build_rule(
    action: &str,
    proto: &str,
    src: &str,
    dst: &str,
    port: &str,
    comment: &str,
) -> Result<Rule, FwConfigError> {
    let action = parse_action(action).ok_or(FwConfigError::BadArg)?;
    let protocol = parse_protocol(proto).ok_or(FwConfigError::BadArg)?;

    let mut rule = Rule::empty();
    rule.action = action;
    rule.protocol = protocol;
    rule.enabled = true;

    if !src.trim().is_empty() {
        let (ip, mask) = parse_ip_field(src).ok_or(FwConfigError::BadArg)?;
        rule.src_ip = ip;
        rule.src_mask = mask;
    }
    if !dst.trim().is_empty() {
        let (ip, mask) = parse_ip_field(dst).ok_or(FwConfigError::BadArg)?;
        rule.dst_ip = ip;
        rule.dst_mask = mask;
    }
    if !port.trim().is_empty() {
        let p = firewall::parse_port(port.trim().as_bytes()).ok_or(FwConfigError::BadArg)?;
        rule.dst_port_lo = p;
        rule.dst_port_hi = p;
    }
    let cbytes = comment.as_bytes();
    let n = cbytes.len().min(rule.comment.len());
    rule.comment[..n].copy_from_slice(&cbytes[..n]);
    rule.comment_len = n as u8;
    Ok(rule)
}

pub fn add_rule(
    action: &str,
    proto: &str,
    src: &str,
    dst: &str,
    port: &str,
    comment: &str,
) -> Result<u32, FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    let rule = build_rule(action, proto, src, dst, port, comment)?;
    audit_provenance("add-rule");
    firewall::add_rule_live(rule).map_err(FwConfigError::Firewall)
}

pub fn remove_rule(id: u32) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    audit_provenance("remove-rule");
    firewall::remove_rule_live(id).map_err(FwConfigError::Firewall)
}

pub fn enable_rule(id: u32, on: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    audit_provenance(if on { "enable-rule" } else { "disable-rule" });
    firewall::set_rule_enabled(id, on).map_err(FwConfigError::Firewall)
}

pub fn set_enabled(on: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    if !on {
        confirm_destructive(
            "Disable firewall?",
            "This turns OFF all packet filtering. The device will accept all traffic. Continue?",
        )?;
    }
    audit_provenance(if on {
        "enable-firewall"
    } else {
        "disable-firewall"
    });
    firewall::set_enabled_live(on).map_err(FwConfigError::Firewall)
}

pub fn set_default_policy_drop(drop: bool) -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    if drop {
        confirm_destructive(
            "Default policy -> DROP?",
            "Packets matching no rule will be DROPPED. A wrong rule set can lock out all network access. Continue?",
        )?;
    }
    audit_provenance(if drop {
        "default-drop"
    } else {
        "default-allow"
    });
    let policy = if drop {
        DefaultPolicy::Drop
    } else {
        DefaultPolicy::Allow
    };
    firewall::set_default_policy_live(policy).map_err(FwConfigError::Firewall)
}

pub fn flush() -> Result<(), FwConfigError> {
    if !is_armed() {
        return Err(FwConfigError::NotArmed);
    }
    confirm_destructive(
        "Flush ALL rules?",
        "Every firewall rule will be removed. Only the default policy will remain. Continue?",
    )?;
    audit_provenance("flush");
    firewall::flush_rules();
    Ok(())
}
