//! `startup` console verb and the saved startup-app choice (2026-12-13).
//!
//! `startup status | set <app> | keep <app> | run | off | clear`.  Policy and file format are
//! the pure leaf `startup_conf.rs`; this is the glue: the file, the audit
//! rows and the refusals.  A change is a configuration change (resource
//! `startup`; SOC 2 CC8.1, ISO 27001 A.8.32).  What runs unattended at every
//! power-on is persistence, so a change takes the same gate as the other
//! standing security settings (`log io config`, `medstream`; commit review
//! 2026-12-13): the LOCAL console, never agent origin, and an Admin sign-in
//! `--by <user> <password> <code>`; the audit row carries that user's id.
//! `status` is open.  The file is kernel-written only
//! (`fs_write_policy::KERNEL_ONLY_WRITE_FILES`).
//!
//! The launch itself is in `cli.rs` (`startup_app_tick`): once per boot, at
//! the first idle prompt of the local console, after a cancel window; a kept
//! app (2026-12-25) again whenever it ends.  `startup run` is there too.

use alloc::string::String;

use crate::drivers::uart::Uart;
use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::startup_conf::{self, Saved};
use crate::kernel::{crypto, fs};

pub const CONF_PATH: &str = "/etc/agentic/startup.conf";
const USAGE: &str =
    "startup: usage startup status | run | set <app> --by <admin> <password> <code> | keep <app> --by ... | off --by ... | clear --by ...";

/// The name baked by `make flash STARTUP_APP=<name>` (build.rs).
const BAKED: Option<&str> = option_env!("NEXUSAI_STARTUP_APP_DEFAULT");
/// `make flash STARTUP_APP=<name> STARTUP_KEEP=1`.
const BAKED_KEEP: bool = option_env!("NEXUSAI_STARTUP_KEEP_DEFAULT").is_some();

fn log_audit(user_id: u32, result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::ConfigChange,
        resource: "startup",
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// The saved file's text, `None` when there is none or it cannot be read.
fn saved_text() -> Option<String> {
    let mut buf = [0u8; 64];
    let n = fs::read_file_path(CONF_PATH, &mut buf).ok()?;
    core::str::from_utf8(&buf[..n]).ok().map(String::from)
}

/// The startup app now, if any, and whether it is kept running.
pub fn effective_app() -> Option<(String, bool)> {
    let text = saved_text();
    let saved = text.as_deref().and_then(startup_conf::parse);
    startup_conf::effective(saved, BAKED, BAKED_KEEP).map(|(n, keep)| (String::from(n), keep))
}

/// Would `app run <name>` run a Wasm module?
pub fn is_wasm(name: &str) -> bool {
    let wasm = alloc::format!("/opt/nxapps/{name}.wasm");
    matches!(fs::resolve_path(&wasm), Ok(Some(_)))
}

/// Is there something `app run <name>` would run?
pub fn app_exists(name: &str) -> bool {
    let python = alloc::format!("/sandbox/{name}/main.py");
    let wasm = alloc::format!("/opt/nxapps/{name}.wasm");
    matches!(fs::resolve_path(&python), Ok(Some(_)))
        || matches!(fs::resolve_path(&wasm), Ok(Some(_)))
}

fn save(choice: Saved<'_>) -> bool {
    let Some(text) = startup_conf::serialize(choice) else {
        return false;
    };
    if let Ok(None) = fs::resolve_path("/etc/agentic") {
        let _ = fs::create_dir_path("/etc/agentic");
    }
    fs::upsert_file_path(CONF_PATH, text.as_bytes()).is_ok()
}

fn status(uart: &mut Uart) {
    let text = saved_text();
    let saved = text.as_deref().and_then(startup_conf::parse);
    match (text.as_deref(), saved) {
        (None, _) => uart.write_line("startup: saved: none"),
        (Some(_), Some(Saved::Off)) => uart.write_line("startup: saved: off"),
        (Some(_), Some(Saved::App(name))) => {
            uart.write_line(&alloc::format!("startup: saved: app {name}"));
        }
        (Some(_), Some(Saved::Keep(name))) => {
            uart.write_line(&alloc::format!("startup: saved: keep {name}"));
        }
        (Some(_), None) => uart.write_line("startup: saved: unreadable file (ignored)"),
    }
    match BAKED.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => uart.write_line(&alloc::format!(
            "startup: image default: {} {name}",
            if BAKED_KEEP { "keep" } else { "app" }
        )),
        None => uart.write_line("startup: image default: none"),
    }
    match startup_conf::effective(saved, BAKED, BAKED_KEEP) {
        Some((name, true)) if app_exists(name) => uart.write_line(&alloc::format!(
            "startup: at boot and whenever it ends: app run {name} (after {} s or more, Ctrl-C holds it)",
            startup_conf::CANCEL_WINDOW_S
        )),
        Some((name, true)) => uart.write_line(&alloc::format!(
            "startup: app {name} is not installed; it starts when it is"
        )),
        Some((name, false)) if app_exists(name) => uart.write_line(&alloc::format!(
            "startup: at boot: app run {name} (after {} s, any key cancels)",
            startup_conf::CANCEL_WINDOW_S
        )),
        Some((name, false)) => uart.write_line(&alloc::format!(
            "startup: at boot: app {name} is not installed, nothing will run"
        )),
        None => uart.write_line("startup: at boot: nothing"),
    }
    let Some((name, false)) = startup_conf::effective(saved, BAKED, BAKED_KEEP) else {
        return;
    };
    if is_wasm(name) {
        return;
    }
    match crate::kernel::app_state::settings(name) {
        Err(why) => uart.write_line(&alloc::format!(
            "startup: its app.profile is not used: {why}"
        )),
        Ok(Some(p)) => {
            let hang = p.hang_s.map_or_else(String::new, |s| {
                alloc::format!(", after {s} s without a sign of life")
            });
            let when = match p.restart {
                (true, true) => "whenever it ends",
                (true, false) => "after it was closed",
                (false, true) => "after a crash",
                (false, false) => "not after its end",
            };
            uart.write_line(&alloc::format!(
                "startup: its app.profile starts it again: {when}{hang}"
            ));
        }
        Ok(None) => {}
    }
}

/// `startup set|keep <app>` of a signed-in Admin.
fn choose(name: &str, keep: bool, admin: u32, uart: &mut Uart) {
    let verb = if keep { "keep" } else { "set" };
    if !startup_conf::name_ok(name) {
        uart.write_line("startup: invalid app name");
    } else if !app_exists(name) {
        uart.write_line(&alloc::format!(
            "startup: no app {name} (see `app list`; push one with nxdev)"
        ));
    } else if save(if keep {
        Saved::Keep(name)
    } else {
        Saved::App(name)
    }) {
        log_audit(
            admin,
            AuditResult::Success,
            &alloc::format!("{verb} {name}"),
        );
        uart.write_line(&if keep {
            alloc::format!("startup: app {name} is kept running from now on")
        } else {
            alloc::format!("startup: app {name} runs at the next boot")
        });
    } else {
        log_audit(
            admin,
            AuditResult::Failure,
            &alloc::format!("{verb} {name}"),
        );
        uart.write_line("startup: could not save the choice");
    }
}

/// `startup ...`.  `local_console` = this line came from the device's own
/// console (UART / attached keyboard), not an SSH session.
pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool) {
    let Ok(args) = core::str::from_utf8(args) else {
        uart.write_line(USAGE);
        return;
    };
    let toks: alloc::vec::Vec<&str> = args.split_ascii_whitespace().collect();
    let (toks, by) = crate::kernel::user_cli::split_by(&toks);
    let (verb, arg) = (
        toks.first().copied().unwrap_or("status"),
        toks.get(1).copied(),
    );
    if toks.len() > 2 {
        uart.write_line(USAGE);
        return;
    }
    if verb == "status" && arg.is_none() && by.is_none() {
        status(uart);
        return;
    }
    if !matches!(
        (verb, arg),
        ("set" | "keep", Some(_)) | ("off" | "clear", None)
    ) {
        uart.write_line(USAGE);
        return;
    }
    if crate::kernel::python::script_origin_is_agent() {
        uart.write_line(
            "startup: denied: the startup app is chosen by the operator, never by an agent",
        );
        log_audit(u32::MAX, AuditResult::Denied, "agent");
        return;
    }
    if !local_console {
        uart.write_line("startup: denied: change it on the device's own console");
        log_audit(u32::MAX, AuditResult::Denied, "remote");
        return;
    }
    let admin = match crate::kernel::user_cli::sign_in(by) {
        Ok(user) if user.role == crate::kernel::rbac::Role::Admin => user,
        Ok(user) => {
            uart.write_line("startup: denied: an Admin sign-in is needed");
            log_audit(user.id, AuditResult::Denied, "not-admin");
            return;
        }
        Err(_) => {
            uart.write_line(
                "startup: denied: sign in with --by <admin> <password> <code> (see `user list`)",
            );
            log_audit(u32::MAX, AuditResult::Denied, "sign-in");
            return;
        }
    };
    match (verb, arg) {
        ("set" | "keep", Some(name)) => {
            choose(name, verb == "keep", admin.id, uart);
        }
        ("off", None) => {
            if save(Saved::Off) {
                log_audit(admin.id, AuditResult::Success, "off");
                uart.write_line("startup: off (the image default is not used either)");
            } else {
                log_audit(admin.id, AuditResult::Failure, "off");
                uart.write_line("startup: could not save the choice");
            }
        }
        _ => {
            let gone = match fs::resolve_path(CONF_PATH) {
                Ok(Some(_)) => fs::delete_path(CONF_PATH).is_ok(),
                Ok(None) => true,
                Err(_) => false,
            };
            if gone {
                log_audit(admin.id, AuditResult::Success, "clear");
                uart.write_line("startup: saved choice removed (the image default applies)");
            } else {
                log_audit(admin.id, AuditResult::Failure, "clear");
                uart.write_line("startup: could not remove the saved choice");
            }
        }
    }
}

/// The startup choice set by a verified management profile (`mdm_svc`):
/// `None` = off.  No sign-in here - the profile's signature is the
/// authority - and the audit row says where the change came from.
pub fn policy_set(app: Option<(&str, bool)>) -> bool {
    let (choice, what) = match app {
        Some((name, true)) => (Saved::Keep(name), alloc::format!("mdm keep {name}")),
        Some((name, false)) => (Saved::App(name), alloc::format!("mdm set {name}")),
        None => (Saved::Off, String::from("mdm off")),
    };
    let ok = save(choice);
    log_audit(
        u32::MAX,
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        &what,
    );
    ok
}

/// One audit row for the automatic launch (or its cancellation).
pub fn audit_launch(result: AuditResult, what: &str) {
    log_audit(u32::MAX, result, what);
}
