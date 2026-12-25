//! Runtime store for the operator filesystem ACL (2026-10-20).
//!
//! The pure matching engine is `kernel::fs_write_policy`; this module owns
//! the live table (built-in defaults + operator overrides), persistence to
//! `/etc/agentic/fs_acl.conf`, and the audit rows.  The conf file is
//! kernel-written ONLY (this module's `persist`): the console write policy
//! itself denies operator writes to `/etc`, so the ACL cannot be edited
//! around the audited `acl set|remove` verbs (SOC 2 CC8.1).
//!
//! Table discipline: built-in defaults are NEVER removed from the live
//! table — an operator override of a default prefix coexists with the
//! default and wins through the engine's longest-prefix/last-wins rule;
//! `remove` drops only the override, re-asserting the default.

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::fs;
use crate::kernel::fs_write_policy::{self, Access, AclEntry};

/// Persisted operator overrides (the built-in defaults are NOT written).
const ACL_PATH: &str = "/etc/agentic/fs_acl.conf";

/// Hard cap on the ACL file — the read buffer is sized by this; a runaway
/// file fails the load instead of exhausting the heap.
const ACL_MAX_BYTES: usize = 16 * 1024;

/// The merged table (defaults first, operator overrides appended — the
/// engine's longest-prefix/last-wins rule makes overrides take effect).
/// None = not loaded yet; first access loads from the FS.
static TABLE: Mutex<Option<Vec<AclEntry>>> = Mutex::new(None);

/// `what` holds the path of the entry.
fn log_audit(action: AuditAction, result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action,
        resource: "fs_acl",
        result,
        data_hash: crate::kernel::audit_path::path_hash(what),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// True when `e` is exactly one of the built-in defaults (same access AND
/// same prefix).  An operator override of a default PREFIX with a
/// different access is not a default — `remove` must be able to drop it.
fn is_default_entry(e: &AclEntry) -> bool {
    fs_write_policy::DEFAULT_ACL
        .iter()
        .any(|(a, p)| *p == e.prefix && a == &e.access.label())
}

fn load_locked(table: &mut Vec<AclEntry>) {
    *table = fs_write_policy::default_entries();
    let mut buf = [0u8; ACL_MAX_BYTES];
    if let Ok(n) = fs::read_file_path(ACL_PATH, &mut buf) {
        if let Ok(text) = core::str::from_utf8(&buf[..n]) {
            let mut skipped = 0u32;
            for line in text.lines() {
                match fs_write_policy::parse_acl_line(line) {
                    Some(entry) => {
                        // Exact-duplicate lines collapse; otherwise append
                        // (later wins at equal prefix length).
                        if !table.contains(&entry) {
                            table.push(entry);
                        }
                    }
                    None => {
                        if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                            skipped += 1;
                        }
                    }
                }
            }
            if skipped > 0 {
                log_audit(
                    AuditAction::ConfigChange,
                    AuditResult::Failure,
                    &alloc::format!("acl load: {skipped} malformed line(s) skipped"),
                );
            }
        }
    }
}

/// Forget the table, as a restart does.
#[cfg(test)]
pub fn reload() {
    *TABLE.lock() = None;
}

fn with_table<R>(f: impl FnOnce(&[AclEntry]) -> R) -> R {
    let mut guard = TABLE.lock();
    if guard.is_none() {
        let mut table = Vec::new();
        load_locked(&mut table);
        *guard = Some(table);
    }
    f(guard.as_ref().expect("just loaded"))
}

fn with_table_mut<R>(f: impl FnOnce(&mut Vec<AclEntry>) -> R) -> R {
    let mut guard = TABLE.lock();
    if guard.is_none() {
        let mut table = Vec::new();
        load_locked(&mut table);
        *guard = Some(table);
    }
    f(guard.as_mut().expect("just loaded"))
}

/// The agent and the DICOM store (security review 2026-12-12).  The objects
/// in `/rec/dicom` are patient data other systems sent.  A device script
/// reaches them only through `med_chan_svc::kept_read_allowed`, which always
/// refuses agent origin; this is the same refusal for every OTHER surface
/// that asks this gate while acting for the agent (console verbs in a plan
/// step, `fault as-agent`, script run, listen, ...): no read and no write
/// inside the store, and - because the rule is decided on the path - no
/// write (rename, remove) of the store directory or a directory above it.
/// A line the operator typed is not affected.
fn agent_store_refused(path: &str, mutating: bool) -> bool {
    use crate::kernel::med_chan::{is_dicom_store_path, is_dicom_store_root_or_above};
    crate::kernel::python::script_origin_is_agent()
        && (is_dicom_store_path(path) || (mutating && is_dicom_store_root_or_above(path)))
}

/// The agent and app programs (security review 2026-12-13): acting for the
/// agent, no surface that asks this gate may create, replace, rename or
/// remove a program an operator launches by name
/// (`fs_write_policy::app_program_target`).  Otherwise agent-written code
/// would run at operator origin the next time the operator types
/// `app run <name>`.  A line the operator typed, `nxdev` (SFTP) and the
/// boot seeder are not affected.
fn agent_app_program_refused(path: &str) -> bool {
    crate::kernel::python::script_origin_is_agent() && fs_write_policy::app_program_target(path)
}

/// The same rule for a rename: acting for the agent, a FOLDER is never
/// moved to a place inside `/sandbox` (it would carry a `main.py` written
/// elsewhere).  Callers ask this next to the two `write_allowed` checks of a
/// rename.  A source that cannot be inspected counts as a folder.
pub fn agent_dir_move_refused(old_path: &str, new_path: &str) -> bool {
    crate::kernel::python::script_origin_is_agent()
        && fs_write_policy::inside_sandbox(new_path)
        && !matches!(
            crate::kernel::fs::stat_path(old_path),
            Ok((crate::kernel::fs::NodeType::File, _))
        )
}

/// A folder with a rule inside it never moves, nor does a folder move onto
/// such a name (`fs_write_policy::rule_inside`); the operator removes the rule
/// first.  A source that cannot be inspected counts as a folder.
pub fn folder_move_refused(old_path: &str, new_path: &str) -> bool {
    with_table(|t| {
        fs_write_policy::rule_inside(t, old_path) || fs_write_policy::rule_inside(t, new_path)
    }) && !matches!(
        crate::kernel::fs::stat_path(old_path),
        Ok((crate::kernel::fs::NodeType::File, _))
    )
}

/// The ONE gate for a rename (commit security review 2026-12-13): both
/// names writable, no rule inside a folder that moves (2026-12-25), and not a
/// folder the agent moves into `/sandbox`.  Every
/// rename site asks this (console `mv`, the Python FFI, the Wasm
/// `path_rename`, `SYS_FS_RENAME`, SFTP) - a new one must too, so the
/// folder rule cannot be forgotten on a sibling path.
pub fn rename_allowed(old_path: &str, new_path: &str) -> bool {
    write_allowed(old_path)
        && write_allowed(new_path)
        && !folder_move_refused(old_path, new_path)
        && !agent_dir_move_refused(old_path, new_path)
}

/// Operator write gate (console verbs + SFTP write-class ops).
pub fn write_allowed(path: &str) -> bool {
    if agent_store_refused(path, true) || agent_app_program_refused(path) {
        return false;
    }
    // degraded-review I-2 (2026-11-27): while persistence is OFF, a write
    // to a place where a saved file means KEPT data (`/rec/`, `/var/`,
    // `/videos/`: recordings, patient files, form records) is refused on
    // every operator path this gate covers (console, SFTP, Python, NXUI,
    // Wasm, vitals capture) — the RAM store would lose it at power-off while
    // the app reported success.  Scratch places stay writable (the screen
    // indicator says nothing survives).  Kernel-internal writers bypass the
    // gate by construction (audit chain, logs into RAM).
    use crate::kernel::persistence_policy::{refused, PersistOp};
    if refused(PersistOp::Write(path), crate::kernel::fs::persist_state()) {
        return false;
    }
    with_table(|t| fs_write_policy::operator_write_allowed(t, path))
}

/// Why `write_allowed(path)` refuses for persistence reasons, if it does —
/// the text the console and the Python/NXUI error paths print.
pub fn persistence_refusal(path: &str) -> Option<&'static str> {
    use crate::kernel::persistence_policy::{decide, Decision, PersistOp};
    match decide(PersistOp::Write(path), crate::kernel::fs::persist_state()) {
        Decision::Refuse(why) => Some(why),
        _ => None,
    }
}

/// Operator read gate (cat, editor open, md view, script run, SFTP read
/// ops).  Only an explicit `deny` blocks a read.
pub fn read_allowed(path: &str) -> bool {
    if agent_store_refused(path, false) {
        return false;
    }
    with_table(|t| fs_write_policy::operator_read_allowed(t, path))
}

/// Effective access for `path` — for the `acl check` diagnostic verb.
pub fn effective(path: &str) -> Access {
    with_table(|t| fs_write_policy::effective_access(t, path))
}

/// Whether the operator may read and write `path`, system files included
/// (they are closed whatever the table says), for `fs acl check`.
pub fn operator_rights(path: &str) -> (bool, bool) {
    with_table(|t| {
        (
            fs_write_policy::operator_read_allowed(t, path),
            fs_write_policy::operator_write_allowed(t, path),
        )
    })
}

/// The full merged table (defaults + overrides), for `acl list`.
pub fn list() -> Vec<AclEntry> {
    with_table(<[AclEntry]>::to_vec)
}

/// Serialize + write the operator overrides (entries that are not exactly
/// a built-in default).  On FS failure the live table is LEFT in place —
/// this boot's posture is still correct — and the caller gets the error.
fn persist(table: &[AclEntry]) -> Result<(), &'static str> {
    let overrides: Vec<AclEntry> = table
        .iter()
        .filter(|e| !is_default_entry(e))
        .cloned()
        .collect();
    let body = fs_write_policy::serialize_acl(&overrides);
    fs::upsert_file_path(ACL_PATH, body.as_bytes())
        .map(|_| ())
        .map_err(|_| "acl persist failed")
}

/// Insert or replace the operator entry for `prefix`.  A `set` on a
/// default prefix coexists with the default and wins by ordering.  Exact
/// duplicates collapse.  Persists + audits.
pub fn set(access: Access, prefix: &str) -> Result<(), &'static str> {
    let line = alloc::format!("{} {}", access.label(), prefix);
    let Some(entry) = fs_write_policy::parse_acl_line(&line) else {
        log_audit(AuditAction::ConfigChange, AuditResult::Failure, &line);
        return Err("invalid access level or prefix");
    };
    with_table_mut(|table| {
        // One operator entry per prefix: `persist` leaves out what equals a
        // default, so an older `rw` left in the file came back at the next
        // start after `deny` closed the folder again (2026-12-25).
        table.retain(|e| e.prefix != entry.prefix || is_default_entry(e));
        if !table.contains(&entry) {
            table.push(entry.clone());
        }
    });
    let result = with_table(persist);
    match result {
        Ok(()) => {
            log_audit(AuditAction::ConfigChange, AuditResult::Success, &line);
            Ok(())
        }
        Err(e) => {
            log_audit(AuditAction::ConfigChange, AuditResult::Failure, &line);
            Err(e)
        }
    }
}

/// Drop the OPERATOR entries for `prefix`; built-in defaults are never
/// removed (the deny-by-default posture is not operator-negotiable through
/// this verb).  `remove` after an override re-asserts the default.
pub fn remove(prefix: &str) -> Result<(), &'static str> {
    let prefix = &fs_write_policy::collapsed(prefix);
    let removed = with_table_mut(|table| {
        let before = table.len();
        table.retain(|e| e.prefix != *prefix || is_default_entry(e));
        before - table.len()
    });
    if removed == 0 {
        return Err("no operator entry for that prefix");
    }
    with_table(persist)?;
    log_audit(AuditAction::ConfigChange, AuditResult::Success, prefix);
    Ok(())
}
