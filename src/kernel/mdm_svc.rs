//! Device management glue (2026-12-13): the signed profile on the device.
//!
//! Policy and formats are the pure leaf `mdm_doc.rs`.  This module owns the
//! files and the order of operations:
//!
//! - `/var/nxmdm/incoming/profile.conf` + `.sig`: what a management server
//!   or `nxdev push` delivers.  Read only through `signed_conf` with the
//!   `ConfigVerify` key, so the SIGNATURE is the authority - there is no
//!   sign-in on this path, by design: a profile is applied unattended.
//! - `/etc/agentic/mdm.state` (kernel-written only): the last sequence
//!   number and the last command id.  It is written BEFORE any command runs;
//!   if that write fails nothing runs (`MD09`), so a `reboot` command cannot
//!   repeat after the reboot it caused.  A state file that exists but cannot
//!   be read is a refusal, never "nothing done yet".
//! - `/var/nxmdm/report.txt` (kernel-written only): the device's answer,
//!   fetched by the server (SFTP today).
//!
//! `check` is called from the console's idle prompt (`cli.rs mdm_tick`),
//! never while a foreground app owns the screen: a profile and its commands
//! wait until the device is idle.  No network client lives here yet - the
//! transport is whatever delivers the two files.
//!
//! Under the board images' default per-boot FS key all three files are gone
//! after a reboot; a profile must then be delivered again.

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::mdm_doc::{self, Command, InstalledApp, Refusal, Startup, State};
use crate::kernel::security::KeyRole;
use crate::kernel::{crypto, fs, signed_conf};

pub const INCOMING_DIR: &str = "/var/nxmdm/incoming";
pub const PROFILE_PATH: &str = "/var/nxmdm/incoming/profile.conf";
const PROFILE_SIG_PATH: &str = "/var/nxmdm/incoming/profile.conf.sig";
pub const STATE_PATH: &str = "/etc/agentic/mdm.state";
pub const REPORT_PATH: &str = "/var/nxmdm/report.txt";

/// The id baked by `make flash DEVICE_ID=<id>` (build.rs).  The 5B has no
/// per-device identity injection, so this is the only per-device name.
const BAKED_ID: Option<&str> = option_env!("NEXUSAI_DEVICE_ID_DEFAULT");

#[must_use]
pub fn device_id() -> &'static str {
    BAKED_ID
        .map(str::trim)
        .filter(|id| mdm_doc::name_ok(id))
        .unwrap_or("unset")
}

struct Ram {
    /// sha256 over the signature file and the body last handled: the same
    /// pair is not verified again every few seconds.
    last_sig: Option<[u8; 32]>,
    /// A pair whose signature did not verify on the automatic path, seen
    /// once.  Body and signature are two files, so a delivery in progress
    /// looks exactly like a forgery for a moment; only a pair that is still
    /// wrong at the next look is refused and audited.
    unverified_once: Option<[u8; 32]>,
    refusal: Option<Refusal>,
    required: Vec<String>,
}

static RAM: spin::Mutex<Ram> = spin::Mutex::new(Ram {
    last_sig: None,
    unverified_once: None,
    refusal: None,
    required: Vec::new(),
});

fn log_audit(result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::ConfigChange,
        resource: "mdm",
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

fn ensure_dir(dir: &str) {
    if let Ok(None) = fs::resolve_path(dir) {
        let _ = fs::create_dir_path(dir);
    }
}

/// Boot hook: the delivery folder exists before anything is pushed.
pub fn boot_init() {
    for dir in ["/var", "/var/nxmdm", INCOMING_DIR] {
        ensure_dir(dir);
    }
}

fn exists(path: &str) -> bool {
    matches!(fs::resolve_path(path), Ok(Some(_)))
}

/// `Ok(default)` when there is no state yet, `Err` when one exists and
/// cannot be trusted.
fn load_state() -> Result<State, ()> {
    if !exists(STATE_PATH) {
        return Ok(State::default());
    }
    let mut buf = [0u8; 96];
    let n = fs::read_file_path(STATE_PATH, &mut buf).map_err(|_| ())?;
    core::str::from_utf8(&buf[..n])
        .ok()
        .and_then(mdm_doc::parse_state)
        .ok_or(())
}

fn save_state(state: State) -> bool {
    ensure_dir("/etc/agentic");
    fs::upsert_file_path(STATE_PATH, mdm_doc::serialize_state(state).as_bytes()).is_ok()
}

pub enum Outcome {
    /// No profile, the pair already handled, or the profile already applied.
    Nothing,
    Refused(Refusal),
    /// Applied; these commands are to be run now, in order.
    Applied {
        seq: u64,
        commands: Vec<Command>,
    },
}

fn refuse(r: Refusal) -> Outcome {
    RAM.lock().refusal = Some(r);
    log_audit(AuditResult::Denied, r.code());
    write_report();
    Outcome::Refused(r)
}

/// Look at the delivered profile.  `force` handles it again even when the
/// same signature file was already seen (`mdm apply`).
pub fn check(force: bool) -> Outcome {
    if !exists(PROFILE_PATH) || !exists(PROFILE_SIG_PATH) {
        return Outcome::Nothing;
    }
    let mut sig = alloc::vec![0u8; 8192];
    let Ok(n) = fs::read_file_path(PROFILE_SIG_PATH, &mut sig) else {
        return Outcome::Nothing;
    };
    let mut raw = alloc::vec![0u8; mdm_doc::MAX_BYTES + 1];
    let raw_len = fs::read_file_path(PROFILE_PATH, &mut raw).unwrap_or(0);
    let mut both = Vec::with_capacity(64);
    both.extend_from_slice(&crypto::sha256(&sig[..n]));
    both.extend_from_slice(&crypto::sha256(&raw[..raw_len]));
    let pair = crypto::sha256(&both);
    if !force && RAM.lock().last_sig == Some(pair) {
        return Outcome::Nothing;
    }
    let body = match signed_conf::load_verified(PROFILE_PATH, KeyRole::ConfigVerify) {
        Ok(body) => body,
        Err(_) => {
            let mut ram = RAM.lock();
            if !force && ram.unverified_once != Some(pair) {
                // Possibly half delivered: look once more before judging.
                ram.unverified_once = Some(pair);
                return Outcome::Nothing;
            }
            ram.last_sig = Some(pair);
            drop(ram);
            return refuse(Refusal::Signature);
        }
    };
    {
        let mut ram = RAM.lock();
        ram.last_sig = Some(pair);
        ram.unverified_once = None;
    }
    let profile = match core::str::from_utf8(&body)
        .map_err(|_| Refusal::Format)
        .and_then(mdm_doc::parse)
    {
        Ok(p) => p,
        Err(r) => return refuse(r),
    };
    let Ok(state) = load_state() else {
        return refuse(Refusal::State);
    };
    if let Err(r) = mdm_doc::accept(&profile, device_id(), state) {
        return refuse(r);
    }
    let fresh = mdm_doc::is_new(&profile, state);
    let (commands, next) = mdm_doc::pending(&profile, state);
    // State first: if it cannot be recorded, no command runs.
    if next != state && !save_state(next) {
        return refuse(Refusal::State);
    }
    // Settings only from a profile not applied before: the applied one is
    // seen again at every boot and must not undo what an Admin set since.
    match &profile.startup {
        _ if !fresh => {}
        Startup::Unchanged => {}
        Startup::Off => {
            let _ = crate::kernel::startup_cli::policy_set(None);
        }
        Startup::App(name) => {
            let _ = crate::kernel::startup_cli::policy_set(Some(name));
        }
    }
    {
        let mut ram = RAM.lock();
        ram.refusal = None;
        ram.required = profile.required.clone();
    }
    if fresh {
        log_audit(
            AuditResult::Success,
            &alloc::format!("apply seq {} commands {}", profile.seq, commands.len()),
        );
    }
    write_report();
    if !fresh {
        return Outcome::Nothing;
    }
    Outcome::Applied {
        seq: profile.seq,
        commands,
    }
}

/// Installed apps: Wasm modules in `/opt/nxapps`, Python apps in `/sandbox`.
fn installed_apps() -> Vec<InstalledApp> {
    let mut out: Vec<InstalledApp> = Vec::new();
    let mut entries = [fs::DirListEntry::empty(); 64];
    if let Ok(Some(dir)) = fs::resolve_path("/opt/nxapps") {
        let count = fs::list_dir(dir, &mut entries).unwrap_or(0);
        for e in entries.iter().take(count) {
            let Ok(n) = core::str::from_utf8(&e.name[..e.name_len as usize]) else {
                continue;
            };
            if let Some(stem) = n.strip_suffix(".wasm") {
                if e.node_type == fs::NodeType::File && mdm_doc::name_ok(stem) {
                    out.push(InstalledApp {
                        name: String::from(stem),
                        wasm: true,
                    });
                }
            }
        }
    }
    if let Ok(Some(dir)) = fs::resolve_path("/sandbox") {
        let count = fs::list_dir(dir, &mut entries).unwrap_or(0);
        for e in entries.iter().take(count) {
            let Ok(n) = core::str::from_utf8(&e.name[..e.name_len as usize]) else {
                continue;
            };
            if e.node_type == fs::NodeType::File || !mdm_doc::name_ok(n) {
                continue;
            }
            if exists(&alloc::format!("/sandbox/{n}/main.py")) && !out.iter().any(|a| a.name == n) {
                out.push(InstalledApp {
                    name: String::from(n),
                    wasm: false,
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The report text as of now.
pub fn report_text() -> String {
    let (refusal, required) = {
        let ram = RAM.lock();
        (ram.refusal, ram.required.clone())
    };
    let (state, refusal) = match load_state() {
        Ok(s) => (s, refusal),
        Err(()) => (State::default(), Some(refusal.unwrap_or(Refusal::State))),
    };
    let startup = crate::kernel::startup_cli::effective_app();
    mdm_doc::report(
        device_id(),
        env!("CARGO_PKG_VERSION"),
        state,
        refusal,
        startup.as_deref(),
        &installed_apps(),
        &required,
    )
}

/// Rewrite the report file.  Best effort: a failed write changes nothing
/// else.
pub fn write_report() -> bool {
    ensure_dir("/var");
    ensure_dir("/var/nxmdm");
    fs::upsert_file_path(REPORT_PATH, report_text().as_bytes()).is_ok()
}

/// One audit row per command the console runs for a profile.
pub fn audit_command(id: u32, what: &str) {
    log_audit(AuditResult::Success, &alloc::format!("command {id} {what}"));
}
