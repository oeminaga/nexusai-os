//! `app.profile` at work (2026-12-25): the state the OS keeps for an app, its
//! sign of life and the console verbs over them.
//!
//! The OS cannot give a crashed app its memory back, that memory may be what
//! made it crash.  The app hands over what matters (`app.save`), and gets it at
//! its next start (`app.restore`), always with the time of saving.
//!
//! - A session is open from `app run <name>` to the end of that run, never for
//!   the agent, a script at the prompt or an app that stays in the background:
//!   an app reaches its own state and no other.
//! - The newest state is in memory.  With `state disk`, and only after an Admin
//!   allowed it for exactly this code, it also goes to [`DIR`], which nobody
//!   but the kernel reads or writes (`fs_write_policy::KERNEL_ONLY_DIRS`).
//! - A state may hold patient data: sizes and times are shown, never contents,
//!   and no log or report gets anything of it.
//! - Three crashes in a row right after a restore set it aside.
//!
//! Formats and rules are the pure leaves `app_profile.rs` and
//! `app_state_policy.rs`; when an app starts again is `cli.rs startup_*`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use super::app_code::Code;
use super::app_profile::{self, Keep, OnEnd};
use super::app_state_policy::{self as policy, Allowed};
use super::audit::{audit_log, AuditAction, AuditResult};
use super::crypto::{crc32, sha256};
use super::{app_identity, fs, wallclock};
use crate::drivers::uart::Uart;

const DIR: &str = "/etc/agentic/appstate";
const ALLOWED: &str = "/etc/agentic/appstate/allowed.conf";
/// Apps with a state in memory at one time.
const MAX_APPS: usize = 16;

const EIO: i32 = 5;
const EACCES: i32 = 13;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const EFBIG: i32 = 27;
const ENOSPC: i32 = 28;

const OP_SAVE: u32 = 0;
const OP_RESTORE: u32 = 1;
const OP_ALIVE: u32 = 2;
const OP_FORGET: u32 = 3;
/// The `main` entries of the run, a line `<module> <rule>` each.
const OP_MAINS: u32 = 4;

/// Runs after the last line of `main.py`, see [`with_mains`].
const RUN_MAINS: &str = "\nimport _appmains\n_appmains.run()\n";

/// The profile without the text it was read from.
#[derive(Clone)]
pub struct Settings {
    pub version: String,
    pub restart: (bool, bool),
    pub hang_s: Option<u32>,
    pub keep: Keep,
    pub kib: u32,
    pub screensaver: bool,
    pub mains: Vec<(String, OnEnd)>,
    sha: [u8; 32],
}

struct Session {
    name: String,
    /// `None`: no state for this run.
    code: Option<[u8; 32]>,
    /// The files `code` was made from, for an app without a signature: only
    /// they run in it, or the state and the Admin's permission would be there
    /// for code nobody looked at (security review 2026-12-26).  A signed app
    /// has its list in `app_identity`.
    files: Option<Code>,
    max: usize,
    disk: bool,
    hang_s: Option<u32>,
    restored: bool,
    began: u64,
    mains: Vec<(String, OnEnd)>,
    /// Storage failed once in this run; said once.
    told: bool,
}

/// What an app saved last, in memory.
struct Kept {
    name: String,
    code: [u8; 32],
    /// Unix seconds, 0 = the clock was not set.
    at: u64,
    /// Counter value of the saving; `None` when read from storage.
    ticks: Option<u64>,
    data: Vec<u8>,
    /// Newer than the file.
    dirty: bool,
    aside: bool,
}

impl Drop for Kept {
    fn drop(&mut self) {
        for b in &mut self.data {
            // Safety: `b` is a valid, exclusive reference.
            unsafe { core::ptr::write_volatile(b, 0) };
        }
    }
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
/// Quick crashes in a row and the last write to storage (counter value).
static COUNTS: Mutex<Vec<(String, u8, Option<u64>)>> = Mutex::new(Vec::new());
/// The app that has the screen between two runs wants it left on.
static HOLD_SCREEN: AtomicBool = AtomicBool::new(false);

fn now() -> u64 {
    crate::arch::aarch64::counter_value()
}

fn seconds_since(ticks: u64) -> u64 {
    now().wrapping_sub(ticks) / crate::arch::aarch64::counter_frequency_hz().max(1)
}

fn state_path(name: &str) -> String {
    format!("{DIR}/{name}.state")
}

fn aside_path(name: &str) -> String {
    format!("{DIR}/{name}.aside")
}

fn row(what: &'static str, result: AuditResult, name: &str) {
    audit_log(
        u32::MAX,
        AuditAction::AppRun,
        what,
        result,
        crc32(name.as_bytes()),
    );
}

/// The profile of a Python app.  `Ok(None)` = it has none.
pub fn settings(name: &str) -> Result<Option<Settings>, String> {
    let path = format!("/sandbox/{name}/{}", app_profile::FILE);
    match fs::resolve_path(&path) {
        Ok(None) => return Ok(None),
        Ok(Some(_)) => {}
        Err(_) => return Err(String::from("it cannot be read")),
    }
    // Its error texts name a line of the file, so a `deny` holds here too.
    if !crate::kernel::fs_acl::read_allowed(&path) {
        return Err(String::from("it cannot be read"));
    }
    let mut buf = alloc::vec![0u8; app_profile::MAX_BYTES + 1];
    let n = fs::read_file_path(&path, &mut buf)
        .map_err(|_| String::from("it cannot be read"))?
        .min(buf.len());
    let bytes = &buf[..n];
    let text =
        core::str::from_utf8(bytes).map_err(|_| String::from("line 1: only plain ASCII text"))?;
    let p = app_profile::parse(text, name).map_err(|b| format!("line {}: {}", b.line, b.why))?;
    Ok(Some(Settings {
        version: String::from(p.version),
        restart: (p.restart_on_exit, p.restart_on_crash),
        hang_s: p.hang_s,
        keep: p.keep,
        kib: p.state_kib,
        screensaver: p.screensaver,
        mains: p
            .mains
            .iter()
            .flatten()
            .map(|m| (String::from(m.module), m.on_end))
            .collect(),
        sha: sha256(bytes),
    }))
}

/// The apps an Admin allowed.  A file that does not read allows nobody.
fn allowed() -> Allowed {
    let mut buf = alloc::vec![0u8; 4096];
    let Ok(n) = fs::read_file_path(ALLOWED, &mut buf) else {
        return Allowed::default();
    };
    core::str::from_utf8(&buf[..n.min(buf.len())])
        .ok()
        .and_then(Allowed::parse)
        .unwrap_or_default()
}

fn ensure_dir() -> bool {
    ["/etc", "/etc/agentic", DIR]
        .iter()
        .all(|d| match fs::resolve_path(d) {
            Ok(Some(_)) => true,
            Ok(None) => fs::create_dir_path(d).is_ok(),
            Err(_) => false,
        })
}

fn exists(path: &str) -> bool {
    matches!(fs::resolve_path(path), Ok(Some(_)))
}

/// `false` only when the file is still there.
fn remove(path: &str) -> bool {
    !exists(path) || fs::delete_path(path).is_ok()
}

/// Open the session of `app run <name>`.  `signed` = the verified code of an
/// app with a manifest.  `started_by_device` arms `on-hang`: a person who
/// tries an app out is there to stop it.  `true` = opened, call [`end`].
pub fn begin(
    name: &str,
    signed: Option<(&super::app_code::Code, [u8; 32])>,
    started_by_device: bool,
    uart: &mut Uart,
) -> bool {
    if super::python::script_origin_is_agent()
        && settings(name).is_ok_and(|s| s.is_some_and(|s| !s.mains.is_empty()))
    {
        uart.write_line(&format!(
            "app: the `main` entries of {name} are not started for the agent"
        ));
    }
    // The app that runs keeps its session whatever is started from inside it.
    if super::python::script_origin_is_agent()
        || super::python::interpreter_busy()
        || SESSION.lock().is_some()
    {
        return false;
    }
    let found = settings(name).and_then(|s| match (&s, signed) {
        // Read again after the signature was checked: it must be that text.
        (Some(s), Some((code, _))) if !code.lists(app_profile::FILE, &s.sha) => {
            Err(String::from("it is not the signed one"))
        }
        _ => Ok(s),
    });
    let s = match found {
        Ok(Some(s)) => s,
        Ok(None) => return false,
        Err(why) => {
            uart.write_line(&format!("app: {name} runs without its app.profile: {why}"));
            return false;
        }
    };
    let (code, files) = match signed {
        _ if s.keep == Keep::None && s.mains.is_empty() => (None, None),
        Some((_, digest)) => (Some(digest), None),
        None => app_identity::code_now(name)
            .map_or((None, None), |(files, digest)| (Some(digest), Some(files))),
    };
    if signed.is_none() && !s.mains.is_empty() && files.is_none() {
        // Nothing would check what it imports: `keeps` says no (security
        // review 2026-12-29).
        uart.write_line(&format!(
            "app: the code of {name} cannot be checked: at most 64 files and 2 MiB, all readable"
        ));
    }
    // `main` entries alone need the list of files (they are imported from the
    // app's own folder), not a state.
    let code = code.filter(|_| s.keep != Keep::None);
    let disk = s.keep == Keep::Disk && code.is_some_and(|c| allowed().covers(name, &c));
    if s.keep == Keep::Disk && !disk {
        uart.write_line(&format!(
            "app: the state of {name} is kept in memory only: an Admin has not allowed storage for this code (`app state allow {name}`)"
        ));
    } else if disk && !super::mdm_svc::keeps_state() {
        uart.write_line(&format!(
            "app: the state of {name} is lost at a restart: the storage key of this image changes every time"
        ));
    }
    *SESSION.lock() = Some(Session {
        name: String::from(name),
        code,
        files,
        max: s.kib as usize * 1024,
        disk,
        hang_s: s.hang_s.filter(|_| started_by_device),
        restored: false,
        began: now(),
        mains: s.mains,
        told: false,
    });
    true
}

/// The run is over; `failed` = by a crash or a hang.
pub fn end(failed: bool, uart: &mut Uart) {
    if !flush(true) {
        uart.write_line("app: the last state could not be written to storage; it is in memory");
    }
    let Some(s) = SESSION.lock().take() else {
        return;
    };
    let aside = {
        let mut counts = COUNTS.lock();
        let i = counts
            .iter()
            .position(|(n, ..)| *n == s.name)
            .unwrap_or_else(|| {
                counts.push((s.name.clone(), 0, None));
                counts.len() - 1
            });
        let (count, aside) =
            policy::after_run(counts[i].1, s.restored, failed, seconds_since(s.began));
        counts[i].1 = count;
        aside
    };
    if aside {
        let what = if set_aside(&s.name) {
            "the state is set aside"
        } else {
            "an earlier state stays set aside and this one is deleted"
        };
        row("app_state_set_aside", AuditResult::Success, &s.name);
        uart.write_line(&format!(
            "app: {0} failed three times right after getting its state back; {what} and {0} starts empty (`app state back {0}`)",
            s.name
        ));
    }
}

/// The code whose state is set aside, `None` = none, or it cannot be read.
fn aside_code(name: &str) -> Option<[u8; 32]> {
    let held = KEPT
        .lock()
        .iter()
        .find(|k| k.name == name && k.aside)
        .map(|k| k.code);
    held.or_else(|| read_record(&aside_path(name)).map(|(code, ..)| code))
}

/// A state of the same code set aside earlier stays the one that is kept: what
/// came after it was saved by an app that had started empty.  One of earlier
/// code is of no use any more.  `false` = the new one was deleted.
fn set_aside(name: &str) -> bool {
    let (from, to) = (state_path(name), aside_path(name));
    let code = KEPT
        .lock()
        .iter()
        .find(|k| k.name == name && !k.aside)
        .map(|k| k.code);
    if let Some(earlier) = aside_code(name) {
        if Some(earlier) == code {
            let _ = forget(name);
            return false;
        }
    }
    KEPT.lock().retain(|k| k.name != name || !k.aside);
    let _ = remove(&to);
    {
        let mut kept = KEPT.lock();
        for k in kept.iter_mut().filter(|k| k.name == name) {
            k.aside = true;
            k.dirty = false;
        }
    }
    if exists(&from) && fs::rename_path(&from, &to).is_err() {
        // It must not come back at the next start whatever happens.
        let _ = remove(&from);
    }
    true
}

/// From the service pump, where files may be written (review 2026-12-25: the
/// last change of an app that then only waits must reach storage too).
pub fn tick() {
    static LOOKED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    if seconds_since(LOOKED.load(Ordering::Relaxed)) < 1 {
        return;
    }
    LOOKED.store(now(), Ordering::Relaxed);
    let due = SESSION
        .try_lock()
        .is_some_and(|s| s.as_ref().is_some_and(|s| s.disk))
        && KEPT.try_lock().is_some()
        && COUNTS.try_lock().is_some();
    if due {
        let _ = flush(false);
    }
}

/// Does the run that was just opened need an interpreter of its own?  With a
/// state: what it holds is as private as what it saves.  With `main` entries: a
/// module of the same name from an earlier script must not stand in for one.
/// `false` for an app with entries (its files could not be listed) = the caller
/// refuses to run it.  Asked for apps without a signature only.
pub fn keeps() -> bool {
    SESSION.lock().as_ref().is_some_and(|s| {
        if s.mains.is_empty() {
            s.code.is_some()
        } else {
            s.files.is_some()
        }
    })
}

pub fn has_mains() -> bool {
    SESSION.lock().as_ref().is_some_and(|s| !s.mains.is_empty())
}

/// The text to run for the app's `main.py`, already checked by the caller: with
/// `main` entries they start when its last line is reached.  Appended, so line
/// numbers in errors stay those of the file.
pub fn with_mains(script: &str) -> alloc::borrow::Cow<'_, str> {
    if has_mains() {
        format!("{script}{RUN_MAINS}").into()
    } else {
        script.into()
    }
}

/// No interpreter of its own: this run keeps nothing.
pub fn keep_nothing() {
    if let Some(s) = SESSION.lock().as_mut() {
        s.code = None;
        s.files = None;
        s.disk = false;
    }
}

/// The app without a signature for which a state is kept in this run.
pub fn bound_app() -> Option<String> {
    let session = SESSION.lock();
    let s = session.as_ref()?;
    s.files.as_ref().map(|_| s.name.clone())
}

/// May `bytes`, just read from `path`, run now?  Asked for `main.py` and for
/// every import; `true` when no such app runs.
pub fn code_allowed(path: &str, bytes: &[u8]) -> bool {
    let hash = sha256(bytes);
    SESSION.lock().as_ref().is_none_or(|s| {
        s.files.as_ref().is_none_or(|files| {
            path.strip_prefix("/sandbox/")
                .and_then(|p| p.strip_prefix(s.name.as_str()))
                .and_then(|p| p.strip_prefix('/'))
                .is_some_and(|rel| files.allows(rel, &hash))
        })
    })
}

/// Seconds after which the running app counts as hung (`svc::script_begin`).
pub fn hang_s() -> Option<u32> {
    SESSION.try_lock()?.as_ref()?.hang_s
}

pub fn hold_screen(on: bool) {
    HOLD_SCREEN.store(on, Ordering::Release);
}

pub fn screen_held() -> bool {
    HOLD_SCREEN.load(Ordering::Acquire)
}

/// Write a newer state to storage when it is time, or now.  `false` = it is due
/// and could not be written.
fn flush(at_once: bool) -> bool {
    let (name, code) = match SESSION.lock().as_ref() {
        Some(s) if s.disk => (s.name.clone(), s.code),
        _ => return true,
    };
    let last = COUNTS
        .lock()
        .iter()
        .find(|(n, ..)| *n == name)
        .and_then(|c| c.2);
    if !at_once && last.is_some_and(|t| seconds_since(t) < policy::DISK_EVERY_S) {
        return true;
    }
    let record = match KEPT
        .lock()
        .iter()
        .find(|k| k.name == name && !k.aside && k.dirty && Some(k.code) == code)
    {
        Some(k) => policy::encode(&k.code, k.at, &k.data, sha256),
        None => return true,
    };
    // One commit: a power cut leaves the earlier state or this one.
    let ok = ensure_dir() && fs::upsert_file_path(&state_path(&name), &record).is_ok();
    {
        let mut counts = COUNTS.lock();
        if let Some(c) = counts.iter_mut().find(|(n, ..)| *n == name) {
            c.2 = Some(now());
        } else {
            counts.push((name.clone(), 0, Some(now())));
        }
    }
    if ok {
        if let Some(k) = KEPT.lock().iter_mut().find(|k| k.name == name && !k.aside) {
            k.dirty = false;
        }
        return true;
    }
    let first = SESSION
        .lock()
        .as_mut()
        .is_some_and(|s| !core::mem::replace(&mut s.told, true));
    if first {
        row("app_state_write", AuditResult::Failure, &name);
        Uart::new().write_line(&format!(
            "app: the state of {name} cannot be written to storage; it is kept in memory"
        ));
    }
    false
}

fn save(data: &[u8]) -> Result<Vec<u8>, i32> {
    let (name, code, max) = {
        let guard = SESSION.lock();
        let s = guard.as_ref().ok_or(ENODEV)?;
        (s.name.clone(), s.code.ok_or(ENODEV)?, s.max)
    };
    if data.len() > max {
        return Err(EFBIG);
    }
    let fresh = Kept {
        name: name.clone(),
        code,
        at: wallclock::now_unix_secs().unwrap_or(0),
        ticks: Some(now()),
        data: data.to_vec(),
        dirty: true,
        aside: false,
    };
    {
        let mut kept = KEPT.lock();
        if let Some(k) = kept.iter_mut().find(|k| k.name == name && !k.aside) {
            *k = fresh;
        } else if kept.len() < MAX_APPS {
            kept.push(fresh);
        } else {
            return Err(ENOSPC);
        }
    }
    // A failure is said on the console and must not end the app.
    let _ = flush(false);
    Ok(Vec::new())
}

type Record = ([u8; 32], u64, Vec<u8>);

fn read_record(path: &str) -> Option<Record> {
    let mut buf =
        alloc::vec![0u8; app_profile::STATE_MAX_KIB as usize * 1024 + policy::OVERHEAD + 1];
    let n = fs::read_file_path(path, &mut buf)
        .unwrap_or(0)
        .min(buf.len());
    policy::decode(&buf[..n], sha256).map(|(code, at, data)| (code, at, data.to_vec()))
}

/// Read the state from storage into memory, when none is there.
fn load(name: &str, code: &[u8; 32]) {
    if KEPT.lock().iter().any(|k| k.name == name && !k.aside) {
        return;
    }
    let path = state_path(name);
    if !exists(&path) {
        return;
    }
    match read_record(&path) {
        Some((c, at, data)) if c == *code => {
            let mut kept = KEPT.lock();
            if kept.len() < MAX_APPS {
                kept.push(Kept {
                    name: String::from(name),
                    code: c,
                    at,
                    ticks: None,
                    data,
                    dirty: false,
                    aside: false,
                });
            }
        }
        // Of an earlier version of the app.
        Some(_) => {}
        None => {
            row("app_state_read", AuditResult::Failure, name);
            Uart::new().write_line(&format!(
                "app: the state of {name} on storage is damaged; it starts empty"
            ));
        }
    }
}

/// Age in seconds, `None` when it cannot be told.
fn age(k: &Kept) -> Option<u64> {
    k.ticks.map(seconds_since).or_else(|| {
        wallclock::now_unix_secs()
            .filter(|_| k.at != 0)
            .and_then(|n| n.checked_sub(k.at))
    })
}

/// Time of saving (0 = unknown), age (`u64::MAX` = unknown), state; empty = none.
fn restore() -> Result<Vec<u8>, i32> {
    let (name, code, disk) = {
        let guard = SESSION.lock();
        let s = guard.as_ref().ok_or(ENODEV)?;
        (s.name.clone(), s.code.ok_or(ENODEV)?, s.disk)
    };
    if disk {
        load(&name, &code);
    }
    let mut out = Vec::new();
    if let Some(k) = KEPT
        .lock()
        .iter()
        .find(|k| k.name == name && !k.aside && k.code == code)
    {
        out.extend_from_slice(&k.at.to_le_bytes());
        out.extend_from_slice(&age(k).unwrap_or(u64::MAX).to_le_bytes());
        out.extend_from_slice(&k.data);
    }
    if !out.is_empty() {
        if let Some(s) = SESSION.lock().as_mut() {
            s.restored = true;
        }
    }
    Ok(out)
}

/// `true` = nothing of `name` is left but what was set aside.
fn forget(name: &str) -> bool {
    KEPT.lock().retain(|k| k.name != name || k.aside);
    remove(&state_path(name))
}

fn call(op: u32, data: &[u8]) -> Result<Vec<u8>, i32> {
    if super::python::script_origin_is_agent() {
        return Err(EACCES);
    }
    match op {
        OP_SAVE => save(data),
        OP_RESTORE => restore(),
        OP_ALIVE => {
            super::svc::note_alive();
            let _ = flush(false);
            Ok(Vec::new())
        }
        OP_FORGET => {
            // Also what was set aside: the patient it was about has left.
            let name = SESSION.lock().as_ref().ok_or(ENODEV)?.name.clone();
            KEPT.lock().retain(|k| k.name != name);
            let (state, aside) = (remove(&state_path(&name)), remove(&aside_path(&name)));
            if state && aside {
                Ok(Vec::new())
            } else {
                Err(EIO)
            }
        }
        OP_MAINS => {
            let guard = SESSION.lock();
            let s = guard.as_ref().ok_or(ENODEV)?;
            let lines: Vec<String> = s
                .mains
                .iter()
                .map(|(module, on_end)| format!("{module} {}", on_end.word()))
                .collect();
            Ok(lines.join("\n").into_bytes())
        }
        _ => Err(EINVAL),
    }
}

/// `_app.call(op, data)`; the buffer goes back with `nexusai_fhir_free_buffer`.
///
/// # Safety
/// `data` is `data_len` readable bytes; `out_ptr` and `out_len` are writable.
#[no_mangle]
pub unsafe extern "C" fn nexusai_app_call(
    op: u32,
    data: *const u8,
    data_len: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut u32,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() || (data.is_null() && data_len != 0) {
        return -EINVAL;
    }
    let input: &[u8] = if data_len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(data, data_len as usize) }
    };
    match call(op, input) {
        Ok(v) => {
            let Ok(len) = u32::try_from(v.len()) else {
                return -EINVAL;
            };
            let boxed: alloc::boxed::Box<[u8]> = v.into_boxed_slice();
            // SAFETY: caller contract.
            unsafe {
                *out_ptr = alloc::boxed::Box::into_raw(boxed).cast::<u8>();
                *out_len = len;
            }
            0
        }
        Err(e) => -e,
    }
}

/// `app profile <name>` and `app state ...`.
pub fn handle(args: &str, uart: &mut Uart, local_console: bool) {
    let toks: Vec<&str> = args.split_ascii_whitespace().collect();
    let (pos, by) = super::user_cli::split_by(&toks);
    let (verb, name) = match pos {
        ["profile", name] if by.is_none() && super::app_code::valid_name(name) => {
            show_profile(name, uart);
            return;
        }
        ["state"] | ["state", "list"] if by.is_none() => {
            list(uart);
            return;
        }
        ["state", verb @ ("allow" | "deny" | "clear" | "back"), name]
            if super::app_code::valid_name(name) =>
        {
            (*verb, *name)
        }
        _ => {
            for l in [
                "app: usage app profile <app>",
                "app: usage app state [list]",
                "app: usage app state allow|deny|clear|back <app> --by <admin> <password> <code>",
            ] {
                uart.write_line(l);
            }
            return;
        }
    };
    let refused = |user: u32, why: &'static str| {
        audit_log(
            user,
            AuditAction::ConfigChange,
            "app-state",
            AuditResult::Denied,
            crc32(why.as_bytes()),
        );
    };
    if super::python::script_origin_is_agent() || !local_console {
        refused(u32::MAX, "origin");
        uart.write_line("app: denied: only a person at the device's own console changes this");
        return;
    }
    let admin = match super::user_cli::sign_in(by) {
        Ok(u) if u.role == super::rbac::Role::Admin => u.id,
        Ok(u) => {
            refused(u.id, "not-admin");
            uart.write_line("app: denied: an Admin sign-in is needed");
            return;
        }
        Err(_) => {
            refused(u32::MAX, "sign-in");
            uart.write_line("app: denied: sign in with --by <admin> <password> <code>");
            return;
        }
    };
    let done = change(verb, name);
    audit_log(
        admin,
        AuditAction::ConfigChange,
        "app-state",
        if done.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        crc32(format!("{verb} {name}").as_bytes()),
    );
    uart.write_line(&match done {
        Ok(text) => format!("app: {text}"),
        Err(why) => format!("app: not done: {why}"),
    });
}

fn save_allowed(list: &Allowed) -> Result<(), &'static str> {
    if ensure_dir() && fs::upsert_file_path(ALLOWED, list.text().as_bytes()).is_ok() {
        Ok(())
    } else {
        Err("the choice could not be saved")
    }
}

fn change(verb: &str, name: &str) -> Result<String, &'static str> {
    match verb {
        "allow" => {
            let s = settings(name).map_err(|_| "its app.profile has a mistake (`app profile`)")?;
            if s.is_none_or(|s| s.keep != Keep::Disk) {
                return Err("its app.profile does not ask for `state disk`");
            }
            let code = app_identity::code_digest(name).ok_or("its code cannot be read")?;
            let mut list = allowed();
            if !list.allow(name, code) {
                return Err("32 apps are allowed already");
            }
            save_allowed(&list)?;
            Ok(format!(
                "the state of {name} may lie on storage, for this code; it may hold patient data. A new version of the app needs this again"
            ))
        }
        "deny" => {
            let mut list = allowed();
            list.deny(name);
            save_allowed(&list)?;
            if !(remove(&state_path(name)) && remove(&aside_path(name))) {
                return Err("its state on storage could not be deleted");
            }
            Ok(format!("{name}: nothing on storage any more, memory only"))
        }
        "clear" => {
            KEPT.lock().retain(|k| k.name != name);
            if !(remove(&state_path(name)) && remove(&aside_path(name))) {
                return Err("its state on storage could not be deleted");
            }
            Ok(format!("{name}: saved state deleted"))
        }
        _ => {
            let in_memory = KEPT.lock().iter().any(|k| k.name == name && k.aside);
            let file = aside_path(name);
            if !in_memory && !exists(&file) {
                return Err("nothing was set aside");
            }
            // The app would not get it, and its present state would be gone.
            let of = aside_code(name).ok_or("the state set aside is damaged")?;
            if app_identity::code_digest(name) != Some(of) {
                return Err("it was saved by an earlier version of the app");
            }
            if exists(&file)
                && !(remove(&state_path(name)) && fs::rename_path(&file, &state_path(name)).is_ok())
            {
                return Err("the file on storage could not be renamed");
            }
            let mut kept = KEPT.lock();
            // What was saved since then goes, also when the other is a file.
            kept.retain(|k| k.name != name || k.aside);
            for k in kept.iter_mut().filter(|k| k.name == name) {
                k.aside = false;
                k.dirty = true;
            }
            Ok(format!(
                "{name} gets the state that was set aside at its next start"
            ))
        }
    }
}

fn show_profile(name: &str, uart: &mut Uart) {
    match settings(name) {
        Err(why) => uart.write_line(&format!("app: {name}: app.profile is not used: {why}")),
        Ok(None) => uart.write_line(&format!("app: {name} has no app.profile")),
        Ok(Some(s)) => {
            let word = |restart| if restart { "restart" } else { "stop" };
            uart.write_line(&format!(
                "app: {name} {}: on-exit {}, on-crash {}, on-hang {}, screensaver {}",
                s.version,
                word(s.restart.0),
                word(s.restart.1),
                s.hang_s
                    .map_or_else(|| String::from("off"), |n| format!("{n} s")),
                if s.screensaver { "on" } else { "off" }
            ));
            uart.write_line(&match s.keep {
                Keep::None => String::from("app: state: none"),
                Keep::Memory => format!("app: state: memory, at most {} KiB", s.kib),
                Keep::Disk => format!(
                    "app: state: disk, at most {} KiB - {}",
                    s.kib,
                    if app_identity::code_digest(name).is_some_and(|c| allowed().covers(name, &c)) {
                        "allowed"
                    } else {
                        "not allowed for this code, memory only"
                    }
                ),
            });
            for (module, on_end) in &s.mains {
                uart.write_line(&format!(
                    "app: main {module}: {}",
                    match on_end {
                        OnEnd::App => "when it ends, the app ends",
                        OnEnd::Restart => "starts again by itself",
                        OnEnd::Stop => "may end, the others go on",
                    }
                ));
            }
            uart.write_line(
                "app: the restart settings count for the startup app (`startup status`)",
            );
        }
    }
}

/// Sizes and times; never contents.
fn list(uart: &mut Uart) {
    let mut any = false;
    for k in KEPT.lock().iter() {
        any = true;
        uart.write_line(&format!(
            "app: {}: {} bytes in memory{}{}",
            k.name,
            k.data.len(),
            age(k).map_or_else(String::new, |s| format!(", saved {s} s ago")),
            if k.aside { ", set aside" } else { "" }
        ));
    }
    if let Ok(Some(dir)) = fs::resolve_path(DIR) {
        let mut entries = alloc::vec![fs::DirListEntry::empty(); 2 * policy::MAX_ALLOWED + 2];
        let n = fs::list_dir(dir, &mut entries).unwrap_or(0);
        for e in entries.iter().take(n) {
            let file = core::str::from_utf8(&e.name[..usize::from(e.name_len)]).unwrap_or("");
            let (name, what) = match file.rsplit_once('.') {
                Some((n, "state")) => (n, ""),
                Some((n, "aside")) => (n, ", set aside"),
                _ => continue,
            };
            any = true;
            uart.write_line(&format!("app: {name}: {} bytes on storage{what}", e.size));
        }
    }
    if !any {
        uart.write_line("app: no app has a saved state");
    }
}
