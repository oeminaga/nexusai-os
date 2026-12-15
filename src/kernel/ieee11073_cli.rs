//! `medical ieee11073 measurements [clear]` (2026-12-12): the operator's
//! view of the measurements the 20601 manager kept (`ieee11073_obs::Store`,
//! RAM only).
//!
//! PHI posture, the same gate as `medical hl7 census|orders|results|clear`
//! (the sibling view of received patient data; a weaker gate here was a
//! review finding the day it was written): local console only, never an
//! agent-origin line and never while console output is intercepted (a
//! captured line would reach a model or a script), AND a device-user
//! sign-in - `--by <user> <password> <code>`.  Reading needs Admin or
//! Clinician; `clear` needs Admin.  A line with `--by` never reaches the
//! console history (`cli.rs should_store_history`).  The header lines carry
//! identifiers and counts and may be teed to `/var/log/console.log`; every
//! line with a VALUE goes out through the untee'd `Uart::write_echo`.  The
//! audit row names who read or cleared the records, nothing more.

use super::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use super::crypto::crc32;
use super::ieee11073_obs as obs;
use super::ieee11073d;
use crate::drivers::uart::Uart;
use alloc::string::String;
use core::fmt::Write as _;

fn audit(user_id: u32, action: AuditAction, resource: &'static str, result: AuditResult) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action,
        resource,
        result,
        data_hash: crc32(resource.as_bytes()),
        prev_entry_hash: [0u8; 32],
    });
}

fn hex(out: &mut String, bytes: &[u8]) {
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
}

const RESOURCE: &str = "phd_measurements";
const USAGE: &str =
    "medical ieee11073: usage medical ieee11073 measurements [clear] --by <user> <password> <code>";

pub fn measurements(args: &[u8], uart: &mut Uart, local_console: bool) {
    let text = core::str::from_utf8(args).unwrap_or("");
    let toks: alloc::vec::Vec<&str> = text.split_whitespace().collect();
    let (pos, by) = super::user_cli::split_by(&toks);
    let clear = match pos {
        [] => false,
        ["clear"] => true,
        _ => {
            uart.write_line(USAGE);
            return;
        }
    };
    let action = if clear {
        AuditAction::DataDelete
    } else {
        AuditAction::DataRead
    };

    let human = local_console
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    if !human {
        audit(u32::MAX, action, RESOURCE, AuditResult::Denied);
        uart.write_line("medical ieee11073 measurements: refused - local console only");
        return;
    }
    if by.is_none() {
        uart.write_line(
            "medical ieee11073 measurements: sign-in required: --by <user> <password> <code>",
        );
        return;
    }
    let user = match super::user_cli::sign_in(by) {
        Ok(v) => v,
        Err(e) => {
            audit(u32::MAX, action, RESOURCE, AuditResult::Denied);
            uart.write_line(&alloc::format!(
                "medical ieee11073 measurements: {}",
                e.message()
            ));
            return;
        }
    };
    let may = if clear {
        user.role == super::rbac::Role::Admin
    } else {
        matches!(
            user.role,
            super::rbac::Role::Admin | super::rbac::Role::Clinician
        )
    };
    if !may {
        audit(user.id, action, RESOURCE, AuditResult::Denied);
        uart.write_line(&alloc::format!(
            "medical ieee11073 measurements: refused - role {} may not",
            user.role.as_str()
        ));
        return;
    }

    if clear {
        let n = ieee11073d::with_measurements(|s, _| s.clear());
        audit(user.id, action, RESOURCE, AuditResult::Success);
        uart.write_line(&alloc::format!(
            "medical ieee11073 measurements: cleared {n} record(s)"
        ));
    } else {
        audit(user.id, action, RESOURCE, AuditResult::Success);
        show(uart);
    }
}

fn show(uart: &mut Uart) {
    let not_kept = ieee11073d::total_reports_not_kept();
    ieee11073d::with_measurements(|store, now| {
        uart.write_line(&alloc::format!(
            "medical ieee11073 measurements: {} record(s) from {} agent(s) (RAM only; newest {} per agent, {} agents, 24 h; reports not kept={} agents replaced={})",
            store.held(),
            store.agents().count(),
            obs::RECS_PER_AGENT,
            obs::MAX_AGENTS,
            not_kept,
            store.evicted,
        ));
        for a in store.agents() {
            let mut head = String::new();
            let _ = write!(head, "  agent system-id=");
            hex(&mut head, &a.sys_id);
            let _ = write!(head, " (self-asserted) client-cert=");
            hex(&mut head, a.peer.get(..8).unwrap_or(&[]));
            let _ = write!(
                head,
                ".. config={} held={} received={}",
                a.dev_config_id,
                a.len(),
                a.total
            );
            uart.write_line(&head);
            for r in a.recent() {
                // VALUES below: untee'd.
                let mut line = String::new();
                let _ = write!(
                    line,
                    "    {:>6} s ago  handle={}",
                    now.saturating_sub(r.rx_ms) / 1000,
                    r.obs.handle
                );
                if r.obs.person != obs::NO_PERSON {
                    let _ = write!(line, " person={}", r.obs.person);
                }
                let _ = write!(line, "  {} ({})  ", obs::code_name(r.obs.code), r.obs.code);
                let _ = obs::fmt_value(r.obs.value, &mut line);
                let _ = write!(line, " {}", obs::unit_name(r.obs.unit));
                if let Some(t) = r.obs.time {
                    let _ = write!(
                        line,
                        "  agent-clock={:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                        t.year, t.month, t.day, t.hour, t.minute, t.second
                    );
                }
                line.push_str("\r\n");
                uart.write_echo(line.as_bytes());
            }
        }
    });
}
