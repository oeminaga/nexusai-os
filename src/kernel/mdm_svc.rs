//! Device management glue (2026-12-13, `nxmdm 2` since 2026-12-25): the signed
//! profile on the device.
//!
//! Formats and decisions are the crate `nxmdm`, shared with `server/certsvc`.
//! This module owns the files, the device's facts and the order of operations:
//!
//! - `/var/nxmdm/incoming/profile.conf` + `.sig`: what `nxdev push` delivers.
//!   Read only through `signed_conf` with the site's `ManagementVerify` key,
//!   so the SIGNATURE is the authority - there is no sign-in on this path, by
//!   design: a profile is applied unattended.
//! - `/etc/agentic/mdm.state` (kernel-written only): what was applied and what
//!   became of each command.  A command's `started` is written BEFORE it runs;
//!   if that write fails it does not run (`MD09`), so a `reboot` cannot repeat
//!   after the restart it caused.  A state file that exists but cannot be read
//!   is a refusal, never "nothing done yet".  Kept twice: `mdm.state.copy` is
//!   written FIRST, so it is never behind the file it stands in for.
//! - The lock (`locked`): an atomic flag, readable from every pump.  A state
//!   that cannot be read does not lock.
//! - `/var/nxmdm/report.txt` (kernel-written only): the device's answer.
//!
//! `check` and `step` are called from the console's idle prompt (`cli.rs
//! mdm_tick`), never while a foreground app owns the screen.  An image whose
//! file system key changes at every boot forgets the state: it takes no
//! profile with a command (`MD13`).

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use nxmdm::idle::{InUse, QUIET_CLIENT_S, QUIET_INPUT_S};
use nxmdm::profile::{self, name_ok};
use nxmdm::report::{self, InstalledApp};
use nxmdm::state::Device;
use nxmdm::{Action, Command, Lock, Next, Refusal, Startup, State, Status};

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::security::KeyRole;
use crate::kernel::signed_conf_format::SignedConfError;
use crate::kernel::{app_identity, crypto, fs, signed_conf, wallclock};

pub const INCOMING_DIR: &str = "/var/nxmdm/incoming";
pub const PROFILE_PATH: &str = "/var/nxmdm/incoming/profile.conf";
const PROFILE_SIG_PATH: &str = "/var/nxmdm/incoming/profile.conf.sig";
pub const STATE_PATH: &str = "/etc/agentic/mdm.state";
const STATE_COPY_PATH: &str = "/etc/agentic/mdm.state.copy";
pub const REPORT_PATH: &str = "/var/nxmdm/report.txt";
/// Larger than any state the crate writes.
const STATE_MAX: usize = 8192;
/// A larger Wasm module is reported as `unreadable`.
const MAX_WASM_BYTES: u64 = 16 * 1024 * 1024;

/// The id baked by `make flash DEVICE_ID=<id>` (build.rs).  The 5B has no
/// per-device identity injection, so this is the only per-device name.
const BAKED_ID: Option<&str> = option_env!("NEXUSAI_DEVICE_ID_DEFAULT");

#[must_use]
pub fn device_id() -> &'static str {
    BAKED_ID
        .map(str::trim)
        .filter(|id| name_ok(id))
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
    /// The state file as last read or written; `None` until the first look
    /// of this boot, which also settles what the last boot left `started`.
    state: Option<State>,
    /// `state` is newer than the file: the last write failed.
    unsaved: bool,
    /// Counter value at boot; a warm restart need not clear the counter.
    boot: u64,
}

static RAM: spin::Mutex<Ram> = spin::Mutex::new(Ram {
    last_sig: None,
    unverified_once: None,
    refusal: None,
    state: None,
    unsaved: false,
    boot: 0,
});

/// The lock as last read or set; no I/O to ask.
static LOCKED: AtomicBool = AtomicBool::new(false);

/// Is the device's own console locked by its management?
#[must_use]
pub fn locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

/// `s` is the state from here on.
fn remember(s: State, unsaved: bool) {
    LOCKED.store(s.lock == Lock::On, Ordering::Release);
    let mut ram = RAM.lock();
    ram.state = Some(s);
    ram.unsaved = unsaved;
}

pub fn log_audit(result: AuditResult, what: &str) {
    log_audit_by(u32::MAX, result, what);
}

fn log_audit_by(user_id: u32, result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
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

/// Boot hook: the delivery folder exists before anything is pushed, and the
/// lock is known before the console, a USB host or a scheduled job can ask.
pub fn boot_init() {
    RAM.lock().boot = crate::arch::aarch64::counter_value();
    for dir in ["/var", "/var/nxmdm", INCOMING_DIR] {
        ensure_dir(dir);
    }
    let _ = state();
}

fn exists(path: &str) -> bool {
    matches!(fs::resolve_path(path), Ok(Some(_)))
}

/// UTC minutes since 1970; `None` while the clock is not set.
fn now_minutes() -> Option<u64> {
    wallclock::now_unix_secs().map(|s| s / 60)
}

/// Is a file written now still readable after a restart?
pub fn keeps_state() -> bool {
    !matches!(
        fs::key_persistence_mode_label(),
        "ephemeral-random" | "degraded-ephemeral-random-missing-seed"
    )
}

/// The state, read once per boot.  `Err` when a file exists that cannot be
/// trusted, or its first correction cannot be saved.
fn state() -> Result<State, ()> {
    if let Some(s) = RAM.lock().state.as_ref() {
        return Ok(s.clone());
    }
    let (mut state, whole) = stored()?;
    LOCKED.store(state.lock == Lock::On, Ordering::Release);
    if state.after_boot() {
        save(&state)?;
        write_report();
    } else {
        remember(state.clone(), false);
        if !whole {
            // One copy was lost: write both again.  The other one is good, so
            // a failure here changes nothing.
            log_audit(AuditResult::Failure, "state-copy-lost");
            let _ = save(&state);
        }
    }
    Ok(state)
}

/// One of the two files; `Ok(None)` = not there.
fn read_state(path: &str) -> Result<Option<State>, ()> {
    if fs::resolve_path(path).map_err(|_| ())?.is_none() {
        return Ok(None);
    }
    let mut buf = alloc::vec![0u8; STATE_MAX + 1];
    let n = fs::read_file_path(path, &mut buf).map_err(|_| ())?;
    if n > STATE_MAX {
        return Err(());
    }
    core::str::from_utf8(&buf[..n])
        .ok()
        .and_then(State::parse)
        .map(Some)
        .ok_or(())
}

/// The state on storage, and whether both files say it.  `Err`: something was
/// recorded and neither file can be read.
fn stored() -> Result<(State, bool), ()> {
    match (read_state(STATE_PATH), read_state(STATE_COPY_PATH)) {
        (Ok(Some(s)), copy) => {
            let whole = copy == Ok(Some(s.clone()));
            Ok((s, whole))
        }
        (_, Ok(Some(copy))) => Ok((copy, false)),
        (Ok(None), Ok(None)) => Ok((State::default(), true)),
        _ => Err(()),
    }
}

fn save(state: &State) -> Result<(), ()> {
    ensure_dir("/etc/agentic");
    let text = state.serialize();
    for path in [STATE_COPY_PATH, STATE_PATH] {
        fs::upsert_file_path(path, text.as_bytes()).map_err(|_| ())?;
    }
    remember(state.clone(), false);
    let mut ram = RAM.lock();
    if ram.refusal == Some(Refusal::State) {
        ram.refusal = None;
    }
    Ok(())
}

/// `mdm unlock`, after the Admin's sign-in.  The device is needed now, so a
/// write that fails does not keep it locked: it is tried again, and `Ok(false)`
/// says that a restart could bring the lock back.  `Err`: it is not locked.
pub fn unlock(user_id: u32) -> Result<bool, ()> {
    // Storage that reads and does not write keeps `state` from settling.
    let mut s = state().or_else(|()| {
        stored().map(|(mut s, _)| {
            let _ = s.after_boot();
            s
        })
    })?;
    if !s.unlock_here() {
        return Err(());
    }
    let kept = save(&s).is_ok();
    if !kept {
        remember(s, true);
    }
    log_audit_by(user_id, AuditResult::Success, "unlock local");
    write_report();
    Ok(kept)
}

/// `mdm reset`, after the Admin's sign-in: only when neither copy of the state
/// can be read, or it would be a way round the lock and the sequence.
pub fn start_over(user_id: u32, seq: u64, last_cmd: u32) -> Result<(), &'static str> {
    if RAM.lock().state.is_some() || stored().is_ok() {
        return Err("the device's state can be read, nothing to reset");
    }
    save(&State::start_over(seq, last_cmd)).map_err(|()| "the new state could not be saved")?;
    // A profile refused meanwhile (MD09) is judged again.
    RAM.lock().last_sig = None;
    log_audit_by(
        user_id,
        AuditResult::Success,
        &alloc::format!("reset seq {seq} cmd {last_cmd}"),
    );
    write_report();
    Ok(())
}

pub fn audit_denied(user_id: u32, what: &str) {
    log_audit_by(user_id, AuditResult::Denied, what);
}

/// The applied profile names the code of `app`, and what `app run` would
/// start is something else (or cannot be read whole).
pub fn other_code(app: &str) -> bool {
    let Some(want) = state().ok().and_then(|s| {
        s.required
            .iter()
            .find(|r| r.name == app)
            .and_then(|r| r.sha256)
    }) else {
        return false;
    };
    let wasm = alloc::format!("/opt/nxapps/{app}.wasm");
    let have = if exists(&wasm) {
        app_identity::file_digest(&wasm, MAX_WASM_BYTES)
    } else {
        app_identity::code_digest(app)
    };
    have != Some(want)
}

/// TEST ONLY: `fault inject mdm-state-damage one|both`, then read it again as
/// a boot would.
#[cfg(feature = "fault-injection")]
pub fn fault_damage(both: bool) {
    let _ = fs::upsert_file_path(STATE_PATH, b"damaged");
    if both {
        let _ = fs::upsert_file_path(STATE_COPY_PATH, b"damaged");
    }
    LOCKED.store(false, Ordering::Release);
    RAM.lock().state = None;
    let _ = state();
}

pub enum Outcome {
    /// Nothing new.
    Nothing,
    Refused(Refusal),
    Applied {
        seq: u64,
        commands: usize,
    },
    /// Restart `id` waits for a person, for this reason.
    NeedsPerson {
        id: u32,
        why: &'static str,
    },
    /// An app that is not run, because the device is locked.
    Locked(Command),
    /// Recorded as started: run it now, then `finish`.
    Start(Command),
}

fn refuse(r: Refusal) -> Outcome {
    RAM.lock().refusal = Some(r);
    log_audit(AuditResult::Denied, r.code());
    write_report();
    Outcome::Refused(r)
}

/// The state cannot be read or written.  Tried again at every look, but
/// audited once, and said again only to somebody who asked (`say`).
fn refuse_state(say: bool) -> Outcome {
    let known = RAM.lock().refusal == Some(Refusal::State);
    match (known, say) {
        (false, _) => refuse(Refusal::State),
        (true, true) => Outcome::Refused(Refusal::State),
        (true, false) => Outcome::Nothing,
    }
}

/// The Bluetooth policy of a profile (2026-12-29).
#[cfg(feature = "bluetooth")]
mod radio {
    use nxmdm::bluetooth::{Change, InReport};
    use nxmdm::Profile;

    use super::{log_audit, AuditResult};
    use crate::kernel::bt_policy::{self, Undo};

    pub fn store(p: &Profile) -> Result<Option<Undo>, ()> {
        match &p.bluetooth {
            Some(change) => bt_policy::store(change, p.seq).map(Some),
            None => Ok(None),
        }
    }

    pub fn undo(old: Option<Undo>) {
        if let Some(old) = old {
            bt_policy::undo(old);
        }
    }

    pub fn activate(p: &Profile) {
        let Some(change) = &p.bluetooth else { return };
        bt_policy::activate(change, p.seq);
        let what = match change {
            Change::Set(p) => alloc::format!(
                "bluetooth {} {} listed {}",
                p.level.word(),
                if p.on { "on" } else { "off" },
                p.sensors.len()
            ),
            Change::Unmanaged => "bluetooth unmanaged".into(),
        };
        log_audit(AuditResult::Success, &what);
    }

    pub fn repair(p: &Profile) -> bool {
        let done = p
            .bluetooth
            .as_ref()
            .is_some_and(|change| bt_policy::repair(change, p.seq));
        if done {
            log_audit(AuditResult::Success, "bluetooth policy repaired");
        }
        done
    }

    pub fn in_report() -> Option<InReport> {
        bt_policy::in_report()
    }
}

/// Without Bluetooth a profile that names it is refused (MD14).
#[cfg(not(feature = "bluetooth"))]
mod radio {
    use nxmdm::bluetooth::InReport;
    use nxmdm::Profile;

    // The signature of the other one.
    #[allow(clippy::unnecessary_wraps)]
    pub fn store(_: &Profile) -> Result<(), ()> {
        Ok(())
    }
    pub fn undo((): ()) {}
    pub fn activate(_: &Profile) {}
    pub fn repair(_: &Profile) -> bool {
        false
    }
    pub fn in_report() -> Option<InReport> {
        None
    }
}

fn set_startup(startup: &Startup) {
    let app = match startup {
        Startup::Unchanged => return,
        Startup::Off => None,
        Startup::App(name) => Some((name.as_str(), false)),
        Startup::Keep(name) => Some((name.as_str(), true)),
    };
    let _ = crate::kernel::startup_cli::policy_set(app);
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
    let mut raw = alloc::vec![0u8; profile::MAX_BYTES + 1];
    let raw_len = fs::read_file_path(PROFILE_PATH, &mut raw).unwrap_or(0);
    let mut both = Vec::with_capacity(64);
    both.extend_from_slice(&crypto::sha256(&sig[..n]));
    both.extend_from_slice(&crypto::sha256(&raw[..raw_len]));
    let pair = crypto::sha256(&both);
    let clock = now_minutes();
    {
        let ram = RAM.lock();
        // Two refusals are not lasting: the same pair is judged again as soon
        // as there is a time, and while the state cannot be read or written.
        let settled = match ram.refusal {
            Some(Refusal::NoClock) => clock.is_none(),
            Some(Refusal::State) => false,
            _ => true,
        };
        if !force && ram.last_sig == Some(pair) && settled {
            return Outcome::Nothing;
        }
    }
    let body = match signed_conf::load_verified(PROFILE_PATH, KeyRole::ManagementVerify) {
        Ok(body) => body,
        Err(why) => {
            let mut ram = RAM.lock();
            // Possibly half delivered: look once more before judging.
            let half = why != SignedConfError::KeyUnprovisioned;
            if half && !force && ram.unverified_once != Some(pair) {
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
        .and_then(profile::parse)
    {
        Ok(p) => p,
        Err(r) => return refuse(r),
    };
    let Ok(old) = state() else {
        return refuse_state(force);
    };
    let device = Device {
        id: device_id(),
        now: clock,
        keeps_state: keeps_state(),
        has_bluetooth: cfg!(feature = "bluetooth"),
    };
    match old.judge(&profile, &device) {
        Err(r) => return refuse(r),
        // The applied one, seen again at every boot: it must not undo what an
        // Admin set on the device since.
        Ok(false) => {
            let refusal = RAM.lock().refusal;
            // Of the storage: over once a write works again.
            if refusal == Some(Refusal::State) && save(&old).is_err() {
                return refuse_state(force);
            }
            RAM.lock().refusal = None;
            if radio::repair(&profile) || refusal.is_some() {
                write_report();
            }
            return Outcome::Nothing;
        }
        Ok(true) => {}
    }
    let new = old.apply(&profile);
    // The Bluetooth policy before the state (2026-12-29): after a power cut in
    // between, the same profile is applied again.
    let Ok(undo) = radio::store(&profile) else {
        return refuse_state(force);
    };
    // State first: if it cannot be recorded, nothing is set and nothing runs.
    if save(&new).is_err() {
        radio::undo(undo);
        return refuse_state(force);
    }
    radio::activate(&profile);
    set_startup(&profile.startup);
    RAM.lock().refusal = None;
    let commands = new
        .commands
        .iter()
        .filter(|e| e.status == Status::Waiting)
        .count();
    log_audit(
        AuditResult::Success,
        &alloc::format!("apply seq {} commands {commands}", profile.seq),
    );
    write_report();
    Outcome::Applied {
        seq: profile.seq,
        commands,
    }
}

/// The next command, if one may start.  `in_use` is read only when one waits.
pub fn step(in_use: impl FnOnce() -> InUse) -> Outcome {
    let Ok(mut s) = state() else {
        return Outcome::Nothing;
    };
    // An outcome that could not be written: before anything else, or the next
    // boot would read a stopped restart as one that happened.
    let unsaved = RAM.lock().unsaved;
    if unsaved {
        if save(&s).is_err() {
            return Outcome::Nothing;
        }
        write_report();
    }
    if !s.commands.iter().any(|e| e.status.open()) {
        return Outcome::Nothing;
    }
    let now = in_use();
    let idle = nxmdm::idle::clearly_idle(&now);
    match s.step(now_minutes(), now.foreground == Some(false), idle.is_ok()) {
        Next::Nothing => Outcome::Nothing,
        Next::Changed => {
            let waits = s
                .commands
                .iter()
                .find(|e| e.status == Status::NeedsPerson)
                .map(|e| e.command.id);
            if save(&s).is_err() {
                return Outcome::Nothing;
            }
            write_report();
            match (waits, idle) {
                (Some(id), Err(why)) => Outcome::NeedsPerson { id, why },
                _ => Outcome::Nothing,
            }
        }
        Next::Locked(c) => {
            debug_assert!(matches!(c.action, Action::RunApp(_)));
            if save(&s).is_err() {
                return Outcome::Nothing;
            }
            audit_command(&c, Status::FailedLocked.word());
            write_report();
            Outcome::Locked(c)
        }
        Next::Start(c) => start(&s, c, false),
    }
}

/// `mdm reboot`: a person at the device agrees to the waiting restart.
pub fn person_agrees() -> Outcome {
    let Ok(mut s) = state() else {
        return refuse_state(true);
    };
    match s.person_agrees(now_minutes()) {
        Some(c) => start(&s, c, true),
        None => Outcome::Nothing,
    }
}

fn start(s: &State, c: Command, say: bool) -> Outcome {
    if save(s).is_err() {
        return refuse_state(say);
    }
    write_report();
    audit_command(&c, "started");
    Outcome::Start(c)
}

/// What became of a started command.
pub fn finish(c: &Command, status: Status) {
    if let Ok(mut s) = state() {
        s.finish(c.id, status);
        if save(&s).is_err() {
            // `step` writes it before it does anything else.
            remember(s, true);
        }
    }
    audit_command(c, status.word());
    write_report();
}

/// Everything about "in use" that is not the console's own state.  Each fact
/// is `None` when it cannot be read, and that counts as in use.
#[must_use]
pub fn in_use(foreground: Option<bool>) -> InUse {
    use crate::kernel::live_content;
    InUse {
        foreground,
        input: Some(input_quiet_s() < quiet(QUIET_INPUT_S)),
        screen: Some(
            live_content::do_not_interrupt()
                || live_content::fresh().is_some()
                || crate::kernel::det_svc::is_on()
                || crate::kernel::demo_stream_hd::running()
                || crate::drivers::vga::is_private(),
        ),
        recording: crate::kernel::screen_capture::recording()
            .map(|on| on || crate::kernel::audio_out::audio_recording()),
        usb_share: Some(usb_share()),
        medical_client: Some(crate::kernel::net::medical_client_within(quiet(
            QUIET_CLIENT_S,
        ))),
        sensor: sensor(),
        records: Some(records()),
        update: Some(!matches!(
            crate::kernel::ota::snapshot().stage,
            crate::kernel::ota::OtaStage::Idle
                | crate::kernel::ota::OtaStage::Confirmed
                | crate::kernel::ota::OtaStage::RolledBack
                | crate::kernel::ota::OtaStage::Failed
        )),
        model: Some(crate::kernel::llm_engine::inference_running()),
        group_output: Some(group_output()),
    }
}

/// Seconds since the last key, pointer or touch input.
pub fn input_quiet_s() -> u64 {
    let last = crate::kernel::screensaver::last_activity_ticks()
        .max(crate::drivers::virtio_input::last_input_ticks())
        .max(RAM.lock().boot);
    // No input at all this boot: count from the start of the boot, so that a
    // device is not "quiet for ever" in its first minute.
    crate::arch::aarch64::counter_value().saturating_sub(last)
        / crate::arch::aarch64::counter_frequency_hz().max(1)
}

fn usb_share() -> bool {
    #[cfg(feature = "usb-mtp")]
    {
        crate::kernel::usb_export::status().user.is_some()
    }
    #[cfg(not(feature = "usb-mtp"))]
    {
        false
    }
}

fn sensor() -> Option<bool> {
    let source = crate::kernel::sensor_svc::world_source()?;
    #[cfg(feature = "safety-link")]
    if crate::kernel::safety_link_svc::device_active() || crate::kernel::safety_link_svc::ever_up()
    {
        return Some(true);
    }
    #[cfg(feature = "bluetooth")]
    if crate::kernel::bt_svc::enabled() && !crate::kernel::bt_svc::status()?.conns.is_empty() {
        return Some(true);
    }
    Some(source != "none")
}

fn records() -> bool {
    #[cfg(feature = "medical-send")]
    if crate::kernel::med_send_svc::unconfirmed() != 0 {
        return true;
    }
    #[cfg(feature = "medical-remote")]
    if crate::kernel::med_agent_svc::takes_lines() {
        return true;
    }
    false
}

fn group_output() -> bool {
    #[cfg(feature = "redundancy-group")]
    {
        crate::kernel::group_svc::configured() && crate::kernel::group_svc::may_serve()
    }
    #[cfg(not(feature = "redundancy-group"))]
    {
        false
    }
}

/// TEST ONLY: `fault inject mdm-quiet-seconds <n>` shortens both quiet times.
#[cfg(feature = "fault-injection")]
static TEST_QUIET_S: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "fault-injection")]
pub fn fault_quiet_seconds(s: u64) {
    TEST_QUIET_S.store(s, core::sync::atomic::Ordering::Relaxed);
}

fn quiet(rule: u64) -> u64 {
    #[cfg(feature = "fault-injection")]
    {
        let s = TEST_QUIET_S.load(core::sync::atomic::Ordering::Relaxed);
        if s != 0 {
            return s;
        }
    }
    rule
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
                if e.node_type == fs::NodeType::File && name_ok(stem) {
                    out.push(InstalledApp {
                        name: String::from(stem),
                        wasm: true,
                        sha256: app_identity::file_digest(
                            &alloc::format!("/opt/nxapps/{n}"),
                            MAX_WASM_BYTES,
                        ),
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
            if e.node_type == fs::NodeType::File || !name_ok(n) {
                continue;
            }
            if exists(&alloc::format!("/sandbox/{n}/main.py")) && !out.iter().any(|a| a.name == n) {
                out.push(InstalledApp {
                    name: String::from(n),
                    wasm: false,
                    sha256: app_identity::code_digest(n),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The report text as of now.
pub fn report_text() -> String {
    let refusal = RAM.lock().refusal;
    // Not `state()`: that one writes this report.
    let (state, refusal) = match RAM.lock().state.clone() {
        Some(s) => (s, refusal),
        // Read and not settled (storage that does not write), or not readable.
        None => (stored().map(|(s, _)| s).unwrap_or_default(), refusal),
    };
    let startup =
        crate::kernel::startup_cli::effective_app()
            .map(|(name, keep)| if keep { name + " keep" } else { name });
    report::text(
        &state,
        &report::Facts {
            device: device_id(),
            os: env!("CARGO_PKG_VERSION"),
            refused: refusal,
            startup: startup.as_deref(),
            apps: &installed_apps(),
            bluetooth: radio::in_report(),
        },
    )
}

/// For the console: the report, after a first look at the state file.
pub fn status_text() -> String {
    if state().is_err() {
        RAM.lock().refusal.get_or_insert(Refusal::State);
    }
    report_text()
}

/// Rewrite the report file.  Best effort: a failed write changes nothing
/// else.
pub fn write_report() -> bool {
    ensure_dir("/var");
    ensure_dir("/var/nxmdm");
    let text = report_text();
    #[cfg(feature = "cert-bundle")]
    crate::kernel::mdm_sync::note_report(&text);
    fs::upsert_file_path(REPORT_PATH, text.as_bytes()).is_ok()
}

/// Sequence number of the applied profile; 0 = none, or not readable.
#[cfg(feature = "cert-bundle")]
pub fn applied_seq() -> u64 {
    state().map_or(0, |s| s.seq)
}

/// Put a profile from the check-in where a pushed one goes; `check` judges it
/// the same way.  `Ok(false)`: exactly these files are already there.
#[cfg(feature = "cert-bundle")]
pub fn deliver(body: &[u8], signature: &[u8]) -> Result<bool, ()> {
    let holds = |path: &str, want: &[u8]| {
        let mut have = alloc::vec![0u8; want.len() + 1];
        matches!(fs::read_file_path(path, &mut have), Ok(n) if have[..n] == *want)
    };
    if holds(PROFILE_PATH, body) && holds(PROFILE_SIG_PATH, signature) {
        return Ok(false);
    }
    for dir in ["/var", "/var/nxmdm", INCOMING_DIR] {
        ensure_dir(dir);
    }
    for (path, bytes) in [(PROFILE_PATH, body), (PROFILE_SIG_PATH, signature)] {
        fs::upsert_file_path(path, bytes).map_err(|_| ())?;
    }
    Ok(true)
}

/// Why this image takes no profile with a command, if it does not.
pub fn state_note() -> Option<&'static str> {
    (!keeps_state()).then_some(
        "mdm: this image forgets its settings at every restart: no profile with a command (MD13)",
    )
}

fn audit_command(c: &Command, word: &str) {
    log_audit(
        AuditResult::Success,
        &alloc::format!("command {} {} {word}", c.id, c.action.text()),
    );
}
