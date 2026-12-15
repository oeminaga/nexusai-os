//! Glue for the medical settings store (not pure: global state, RBAC, FS,
//! audit).  All value rules live in the pure `medical_settings`; this module
//! only decides WHO may change a setting, WHERE it is kept and WHAT is logged.
//!
//! Settings design 2026-11-06.  Console (`medical config`) and the settings
//! window (`medconfig` handler) both call `apply_set` / `apply_reset`, so the
//! two surfaces cannot disagree.
//!
//! * Authorisation: the hw-bus pattern - the local console is trusted by its
//!   explicit origin, every remote session must hold `ModifyConfig`
//!   (SOC 2 CC6.1; same gate as `bus enable`).
//! * Persistence: `/etc/agentic/medical/settings.conf`, kernel-written (the
//!   operator ACL does not apply, like `fs_acl.conf`).  A change is applied
//!   to a CLONE, written, and only then swapped in, so a refused or failed
//!   save leaves both memory and file untouched (Review Focus 4).
//! * Audit: every attempt writes a chained `ConfigChange` row (resource
//!   `medical/settings`; Failure on a refusal) and a structured log row
//!   `medical.settings.*` carrying `key old->new` (no PHI: keys and
//!   thresholds only).  SOC 2 CC8.1, ISO 27001 A.8.32, IEC 62304 §5.5.2.
//! * Locks: `STORE` is taken alone.  The catalog is cloned out of the vitals
//!   lock first, and nothing here is called from code that holds `VITALS`
//!   (the engine snapshots the settings in `Medical::bind` before it takes
//!   its own locks).

use super::audit::{audit_log, AuditAction, AuditResult};
use super::hw_bus_policy::{needs_rbac, Origin};
use super::logging::{log_event, LogCategory, LogEvent, LogOutcome};
use super::medical_catalog::Catalog;
use super::medical_settings::{Schema, Settings, CONF_MAX_BYTES, SCHEMA_MAX_BYTES};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

pub const DIR: &str = "/etc/agentic/medical";
pub const CONF_PATH: &str = "/etc/agentic/medical/settings.conf";
pub const SCHEMA_PATH: &str = "/etc/agentic/medical/settings_schema.json";

struct Store {
    schema: Schema,
    settings: Settings,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

/// A change was applied this boot while storage was OFF (degraded final
/// review I-4, 2026-11-27): the monitor then says its limits are NOT SAVED
/// instead of DEFAULTS.
static SESSION_CHANGED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// How the last successful change was kept (I-4(a)): `Saved`, or applied
/// for this session only.  Read by every surface that reports a change.
pub fn save_outcome() -> super::persistence_policy::SettingSave {
    super::persistence_policy::setting_save(super::fs::persist_state())
}

/// The monitor footer's alarm-limit label (I-4(b)), `None` when the stored
/// configuration is in use.  Host-evaluated limits only: on a safety-link
/// build the safety MCU decides device-signal alarms from its own store.
pub fn alarm_limits_label() -> Option<&'static str> {
    super::persistence_policy::alarm_limits_label(
        super::fs::persist_state(),
        SESSION_CHANGED.load(core::sync::atomic::Ordering::Acquire),
    )
}

fn scenario_exists(name: &str) -> bool {
    super::fs::stat_path(&alloc::format!(
        "{}/{name}.json",
        super::vitals::SCENARIO_DIR
    ))
    .is_ok()
}

/// The catalog, cloned out from under the vitals lock.
fn catalog() -> Result<Catalog, &'static str> {
    super::vitals::ensure_loaded()?;
    super::vitals::with_bus(|_, cat| cat.clone()).ok_or("catalog-not-loaded")
}

/// Load the schema and `settings.conf` once.  A missing conf is the normal
/// first-boot state (all defaults); a missing or invalid schema is an error
/// and the screens run with built-in defaults.
pub fn ensure_loaded() -> Result<(), &'static str> {
    if STORE.lock().is_some() {
        return Ok(());
    }
    let raw = super::vitals::read_capped(SCHEMA_PATH, SCHEMA_MAX_BYTES)
        .map_err(|_| "schema-unreadable")?;
    let schema = Schema::parse(&raw).map_err(|e| e.code)?;
    let cat = catalog()?;
    let settings = match super::vitals::read_capped(CONF_PATH, CONF_MAX_BYTES) {
        Ok(b) => match core::str::from_utf8(&b) {
            Ok(t) => Settings::parse_conf(t, &schema, &cat, &scenario_exists),
            Err(_) => Settings::new(),
        },
        Err(_) => Settings::new(),
    };
    let mut g = STORE.lock();
    if g.is_none() {
        *g = Some(Store { schema, settings });
    }
    Ok(())
}

/// A copy for readers (the engine reads it once when a window loads).
pub fn snapshot() -> Option<(Settings, Schema)> {
    let _ = ensure_loaded();
    STORE
        .lock()
        .as_ref()
        .map(|s| (s.settings.clone(), s.schema.clone()))
}

fn authorized(user: u32, origin: Origin) -> bool {
    if !needs_rbac(origin, user) {
        return true;
    }
    super::rbac::with_user_registry(|reg| {
        reg.has_permission(user, super::rbac::Permission::ModifyConfig)
    })
}

fn record(user: u32, action: &str, key: &str, detail: &str, ok: bool) {
    let tag = alloc::format!("{action}:{key}:{detail}");
    let h = super::crypto::sha256(tag.as_bytes());
    audit_log(
        user,
        AuditAction::ConfigChange,
        "medical/settings",
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        u32::from_be_bytes([h[0], h[1], h[2], h[3]]),
    );
    log_event(LogEvent {
        tick: u64::from(super::vitals::now_ms()),
        category: LogCategory::Audit,
        actor: "operator",
        action,
        target: key,
        outcome: if ok {
            LogOutcome::Success
        } else {
            LogOutcome::Failure
        },
        reason: detail,
    });
}

fn persist(next: &Settings) -> Result<(), &'static str> {
    let body = next.render_conf();
    if body.len() > CONF_MAX_BYTES {
        return Err("too-large");
    }
    match super::fs::create_dir_path(DIR) {
        Ok(_) | Err(super::fs::FsError::AlreadyExists) => {}
        Err(_) => return Err("mkdir-failed"),
    }
    super::fs::upsert_file_path(CONF_PATH, body.as_bytes())
        .map(|_| ())
        .map_err(|_| "persist-failed")
}

fn change(
    user: u32,
    origin: Origin,
    action: &str,
    key: &str,
    detail_of: impl FnOnce(&Store) -> String,
    apply: impl FnOnce(&mut Settings, &Schema, &Catalog) -> Result<(), &'static str>,
    fail_detail: impl FnOnce(&'static str) -> String,
) -> Result<(), &'static str> {
    if !authorized(user, origin) {
        record(user, action, key, "denied", false);
        return Err("denied");
    }
    let result = (|| {
        ensure_loaded()?;
        let cat = catalog()?;
        let mut g = STORE.lock();
        let store = g.as_mut().ok_or("not-loaded")?;
        let mut next = store.settings.clone();
        apply(&mut next, &store.schema, &cat)?;
        let mut detail = detail_of(store);
        persist(&next)?;
        store.settings = next;
        // I-4(a): a save while storage is OFF lands on the RAM store; the
        // audit row and every surface say "session only", never "saved".
        if matches!(
            save_outcome(),
            super::persistence_policy::SettingSave::SessionOnly(_)
        ) {
            SESSION_CHANGED.store(true, core::sync::atomic::Ordering::Release);
            detail.push_str(":session-only");
        }
        Ok(detail)
    })();
    match result {
        Ok(detail) => {
            record(user, action, key, &detail, true);
            Ok(())
        }
        Err(code) => {
            record(user, action, key, &fail_detail(code), false);
            Err(code)
        }
    }
}

/// Validate, persist and audit one setting.  `Err` is a stable code
/// (`denied`, `unknown-key`, `bad-value`, `would-widen`, `unknown-signal`,
/// `no-limit`, or a storage fault).
pub fn apply_set(key: &str, value: &str, user: u32, origin: Origin) -> Result<(), &'static str> {
    let old = {
        let g = STORE.lock();
        g.as_ref()
            .map(|s| s.settings.get(key, &s.schema))
            .unwrap_or_default()
    };
    let new = String::from(value);
    change(
        user,
        origin,
        "medical.settings.set",
        key,
        move |_| alloc::format!("{old}->{new}"),
        |next, schema, cat| {
            next.set(key, value, schema, cat, &scenario_exists)
                .map_err(|e| e.code())
        },
        String::from,
    )
}

/// Reset one key (or every key when `key` is `None`).
pub fn apply_reset(key: Option<&str>, user: u32, origin: Origin) -> Result<(), &'static str> {
    change(
        user,
        origin,
        "medical.settings.reset",
        key.unwrap_or("*"),
        |_| String::from("reset"),
        |next, _, _| {
            next.reset(key);
            Ok(())
        },
        String::from,
    )
}

/// `medical config show` body: every schema key with its value and a
/// `(default)` marker, then the limit overrides with their catalog units.
pub fn show_lines(out: &mut Vec<String>) -> Result<(), &'static str> {
    ensure_loaded()?;
    let cat = catalog()?;
    let g = STORE.lock();
    let store = g.as_ref().ok_or("not-loaded")?;
    for spec in store.schema.keys() {
        if spec.key == "limit" {
            continue;
        }
        let v = store.settings.get(&spec.key, &store.schema);
        let shown = if v.is_empty() { "(none)" } else { v.as_str() };
        let mark = if store.settings.is_default(&spec.key) {
            " (default)"
        } else {
            ""
        };
        out.push(alloc::format!("{} = {shown}{mark}", spec.key));
    }
    let mut any = false;
    for (k, v) in store
        .settings
        .entries()
        .iter()
        .filter(|(k, _)| k.starts_with("limit."))
    {
        let unit = k
            .strip_prefix("limit.")
            .and_then(|r| r.split('.').next())
            .and_then(|s| cat.get(s))
            .map(|s| s.unit.as_str())
            .unwrap_or("");
        out.push(alloc::format!("{k} = {v} {unit} (tightened)"));
        any = true;
    }
    if !any {
        out.push(String::from("limit.* = (catalog limits)"));
    }
    Ok(())
}

// ── settings window ─────────────────────────────────────────────────────────
//
// The window is plain NXUI; the engine runs these two functions for the
// `medconfig` / `medreset` builtins.  Identity: the engine sees a window, not a
// console session, so `monitor settings` registers the opener's principal and
// origin for the window's lifetime.  A settings window opened any other way
// has none and every Save/Reset answers `denied` (fail closed).

static WINDOW: Mutex<Option<(u32, Origin)>> = Mutex::new(None);

/// Register the opener of a settings window; true when it may change settings
/// (`ModifyConfig`, or the local console).
pub fn open_window(user: u32, origin: Origin) -> bool {
    *WINDOW.lock() = Some((user, origin));
    authorized(user, origin)
}

pub fn close_window() {
    *WINDOW.lock() = None;
}

/// Apply a form's changes atomically: one clone, one file write, one audit
/// pair.  `Err((key, code))` names the key that was refused (empty when the
/// whole attempt was, e.g. `denied`).
pub fn apply_many(
    pairs: &[(String, String)],
    user: u32,
    origin: Origin,
) -> Result<usize, (String, &'static str)> {
    let failed = core::cell::RefCell::new(String::new());
    let target = super::medical_settings::audit_target(pairs);
    let r = change(
        user,
        origin,
        "medical.settings.set",
        &target,
        |st| super::medical_settings::audit_detail(pairs, &st.settings, &st.schema),
        |next, schema, cat| match super::medical_settings::apply_all(
            next,
            pairs,
            schema,
            cat,
            &scenario_exists,
        ) {
            Ok(n) => {
                *next = n;
                Ok(())
            }
            Err((k, e)) => {
                *failed.borrow_mut() = k;
                Err(e.code())
            }
        },
        |code| {
            let k = failed.borrow();
            if k.is_empty() {
                String::from(code)
            } else {
                alloc::format!("{k}:{code}")
            }
        },
    );
    let failed = failed.into_inner();
    r.map(|()| pairs.len()).map_err(|code| (failed, code))
}

fn window_identity() -> Option<(u32, Origin)> {
    *WINDOW.lock()
}

/// The `medconfig` action: the form's `record_json` -> a one-line status.
pub fn window_save(record_json: &str) -> String {
    use super::medical_settings::{form_changes, parse_record, window_error};
    let Some((user, origin)) = window_identity() else {
        record(
            0,
            "medical.settings.set",
            "(window)",
            "denied: no window identity",
            false,
        );
        return window_error("settings", "denied");
    };
    let Some((settings, schema)) = snapshot() else {
        return window_error("settings", "not-loaded");
    };
    let changes = form_changes(&parse_record(record_json), &settings, &schema);
    if changes.is_empty() {
        return String::from("Nothing to save.");
    }
    match apply_many(&changes, user, origin) {
        Ok(n) => match save_outcome() {
            super::persistence_policy::SettingSave::Saved => {
                alloc::format!("Saved {n} setting(s). Applies when a screen opens.")
            }
            // I-4(a): <= 64 bytes, the label's cap.
            super::persistence_policy::SettingSave::SessionOnly(_) => window_error_free(
                &alloc::format!("NOT SAVED: {n} setting(s) in effect until power-off"),
            ),
        },
        Err((key, code)) => window_error(if key.is_empty() { "settings" } else { &key }, code),
    }
}

/// The `medreset` action: clear the limit the form's signal/bound names.
pub fn window_reset(record_json: &str) -> String {
    use super::medical_settings::{form_limit_key, parse_record, window_error};
    let Some((user, origin)) = window_identity() else {
        record(
            0,
            "medical.settings.reset",
            "(window)",
            "denied: no window identity",
            false,
        );
        return window_error("settings", "denied");
    };
    // Authorise BEFORE any no-op shortcut: a refused caller must leave a row
    // and must not learn which limits are set.
    if !authorized(user, origin) {
        record(user, "medical.settings.reset", "(window)", "denied", false);
        return window_error("settings", "denied");
    }
    let Some(key) = form_limit_key(&parse_record(record_json)) else {
        return String::from("Type a signal to reset its limit.");
    };
    // A typo'd signal must not read as a successful reset.
    if snapshot().is_some_and(|(settings, _)| settings.is_default(&key)) {
        return window_error_free(&alloc::format!("Nothing to reset for {key}."));
    }
    match apply_reset(Some(&key), user, origin) {
        Ok(()) => match save_outcome() {
            super::persistence_policy::SettingSave::Saved => {
                window_error_free(&alloc::format!("Reset {key}."))
            }
            super::persistence_policy::SettingSave::SessionOnly(_) => {
                window_error_free(&alloc::format!("Reset {key}: NOT SAVED, until power-off"))
            }
        },
        Err(code) => window_error(&key, code),
    }
}

/// A status line cut to the 64 bytes a label takes.
fn window_error_free(s: &str) -> String {
    let mut m = String::from(s);
    let mut end = m.len().min(64);
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    m.truncate(end);
    m
}
