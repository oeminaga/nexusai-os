//! Kernel time service — the only writer of `kernel::wallclock` (UCF TIME-001).
//!
//!   boot   → adopt the persisted floor, seed from the board RTC (HYM8563 on
//!            the Orange Pi 5B, PL031 on QEMU virt), audited;
//!   sync   → query the configured SNTP servers (ntp.rs), require agreement,
//!            apply `time_policy::evaluate`, install, write the RTC back and
//!            raise the persisted floor;
//!   manual → `time set <UTC> CONFIRM` (operator-attested, audited, never
//!            raises the floor);
//!   poll   → hourly resync, exponential backoff after failures, first
//!            attempt `FIRST_SYNC_DELAY_MS` after boot.
//! Every accepted step >1 s and every rejection emits `AuditAction::TimeSet`.
//! Gap review 2026-09-29: platform-boot-time-power-01/-v03, board-support-14,
//! drivers-hardware-v03, networking-15.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::logging::{self, LogOutcome};
use crate::kernel::ntp::{self, SyncFailureReason};
use crate::kernel::time_policy::{self, Candidate, Decision, TimeQuality};
use crate::kernel::{crypto, fs, time_civil, wallclock};

const FLOOR_DIR: &str = "/var/lib";
const FLOOR_PATH: &str = "/var/lib/time.floor";
const STEP_AUDIT_THRESHOLD_MS: i64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcKind {
    None,
    Pl031,
    Hym8563,
}

impl RtcKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RtcKind::None => "none",
            RtcKind::Pl031 => "pl031",
            RtcKind::Hym8563 => "hym8563",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcError {
    NotPresent,
    Bus,
    IntegrityLost,
    InvalidDate,
    OutOfRange,
}

impl RtcError {
    pub fn as_str(self) -> &'static str {
        match self {
            RtcError::NotPresent => "not-present",
            RtcError::Bus => "bus",
            RtcError::IntegrityLost => "integrity-lost",
            RtcError::InvalidDate => "invalid-date",
            RtcError::OutOfRange => "out-of-range",
        }
    }
    fn code(self) -> u8 {
        match self {
            RtcError::NotPresent => 2,
            RtcError::Bus => 3,
            RtcError::IntegrityLost => 4,
            RtcError::InvalidDate => 5,
            RtcError::OutOfRange => 6,
        }
    }
    fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            2 => RtcError::NotPresent,
            3 => RtcError::Bus,
            4 => RtcError::IntegrityLost,
            5 => RtcError::InvalidDate,
            6 => RtcError::OutOfRange,
            _ => return None,
        })
    }
}

#[cfg(feature = "rtc-hym8563")]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    use crate::drivers::rtc_hym8563;
    use crate::drivers::rtc_hym8563_regs::Hym8563Error;
    pub const KIND: RtcKind = RtcKind::Hym8563;
    fn map(e: Hym8563Error) -> RtcError {
        match e {
            Hym8563Error::Bus => RtcError::Bus,
            Hym8563Error::IntegrityLost => RtcError::IntegrityLost,
            Hym8563Error::BadBcd | Hym8563Error::BadDate => RtcError::InvalidDate,
            Hym8563Error::OutOfRange => RtcError::OutOfRange,
        }
    }
    pub fn read() -> Result<u64, RtcError> {
        rtc_hym8563::read_unix().map_err(map)
    }
    pub fn write(unix: u64) -> Result<(), RtcError> {
        rtc_hym8563::write_unix(unix).map_err(map)
    }
}

#[cfg(not(any(
    feature = "soc-rk3588",
    feature = "board-raspberry-pi",
    feature = "board-ti-am62x",
    feature = "board-arduino-ventuno-q"
)))]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    use crate::drivers::rtc_pl031;
    pub const KIND: RtcKind = RtcKind::Pl031;
    pub fn read() -> Result<u64, RtcError> {
        if !rtc_pl031::probe() {
            return Err(RtcError::NotPresent);
        }
        rtc_pl031::read_unix().ok_or(RtcError::NotPresent)
    }
    pub fn write(unix: u64) -> Result<(), RtcError> {
        if !rtc_pl031::probe() {
            return Err(RtcError::NotPresent);
        }
        if rtc_pl031::write_unix(unix) {
            Ok(())
        } else {
            Err(RtcError::OutOfRange)
        }
    }
}

#[cfg(all(
    not(feature = "rtc-hym8563"),
    any(
        feature = "soc-rk3588",
        feature = "board-raspberry-pi",
        feature = "board-ti-am62x",
        feature = "board-arduino-ventuno-q"
    )
))]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    pub const KIND: RtcKind = RtcKind::None;
    pub fn read() -> Result<u64, RtcError> {
        Err(RtcError::NotPresent)
    }
    pub fn write(_unix: u64) -> Result<(), RtcError> {
        Err(RtcError::NotPresent)
    }
}

static RTC_STATUS: AtomicU8 = AtomicU8::new(0); // 0 not read, 1 ok, else RtcError::code
static RTC_LAST_VALUE: AtomicU64 = AtomicU64::new(0);
static PERSISTED_FLOOR: AtomicU64 = AtomicU64::new(0);
static NEXT_SYNC_DUE_MS: AtomicU64 = AtomicU64::new(time_policy::FIRST_SYNC_DELAY_MS);
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);
static LAST_SYNC_MONO_MS: AtomicU64 = AtomicU64::new(0); // 0 = never
static LAST_OFFSET_MS: AtomicI64 = AtomicI64::new(0);
static LAST_AGREEING: AtomicU8 = AtomicU8::new(0);
static LAST_REQUIRED: AtomicU8 = AtomicU8::new(0);
static LAST_RTT_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ERROR: AtomicU8 = AtomicU8::new(0);
static AUTO_SYNC: AtomicBool = AtomicBool::new(true);
static IN_SYNC: AtomicBool = AtomicBool::new(false);

pub fn iso(secs: u64) -> String {
    let b = time_civil::iso8601_utc(secs);
    String::from(core::str::from_utf8(&b).unwrap_or("?"))
}

pub fn rtc_kind() -> RtcKind {
    rtc_backend::KIND
}

fn read_rtc() -> Result<u64, RtcError> {
    let r = rtc_backend::read();
    match r {
        Ok(v) => {
            RTC_STATUS.store(1, Ordering::Relaxed);
            RTC_LAST_VALUE.store(v, Ordering::Relaxed);
        }
        Err(e) => RTC_STATUS.store(e.code(), Ordering::Relaxed),
    }
    r
}

/// `time rtc`: read the hardware clock now (does not change the wall clock).
pub fn rtc_read_now() -> Result<u64, RtcError> {
    read_rtc()
}

fn load_persisted_floor() -> Option<u64> {
    let mut buf = [0u8; 32];
    match fs::read_file_path(FLOOR_PATH, &mut buf) {
        Ok(n) if n == time_policy::FLOOR_RECORD_LEN => time_policy::decode_floor(&buf[..n]),
        _ => None,
    }
}

fn maybe_persist_floor(accepted_secs: u64) {
    let new_floor = accepted_secs.saturating_sub(time_policy::FLOOR_SLACK_S);
    wallclock::raise_floor(new_floor);
    if !time_policy::floor_should_persist(PERSISTED_FLOOR.load(Ordering::Acquire), new_floor) {
        return;
    }
    let rec = time_policy::encode_floor(new_floor);
    let _ = fs::create_dir_path(FLOOR_DIR);
    let _ = fs::delete_path(FLOOR_PATH); // EFS2 has no truncate
    if fs::create_file_path(FLOOR_PATH, &rec).is_ok() {
        PERSISTED_FLOOR.store(new_floor, Ordering::Release);
    }
}

/// Operator recovery for a floor raised by a wrong accepted time
/// (`time floor reset CONFIRM`): lowers the in-memory floor to the build
/// epoch and deletes the persisted record, audited as `TIME_SET` on
/// `wall_clock_floor` (review 2026-09-29, TIME Important 3).  The current
/// wall clock is left as is; the next quorate sync or `time set` corrects it.
pub fn reset_floor() {
    let before = wallclock::floor_unix();
    wallclock::reset_floor_to_build();
    let _ = fs::delete_path(FLOOR_PATH);
    PERSISTED_FLOOR.store(0, Ordering::Release);
    audit_log(
        0,
        AuditAction::TimeSet,
        "wall_clock_floor_reset",
        AuditResult::Success,
        crate::kernel::crypto::crc32(&before.to_le_bytes()),
    );
    crate::kernel::logging::log_security(
        crate::arch::aarch64::counter_value(),
        "time",
        "floor-reset",
        "wall_clock_floor",
        crate::kernel::logging::LogOutcome::Success,
        "operator",
    );
}

fn audit_step(prev_unix_ms: Option<u64>, source: TimeQuality, new_unix_ms: u64) {
    let offset = prev_unix_ms.map(|p| new_unix_ms as i64 - p as i64);
    if let Some(o) = offset {
        if o.abs() < STEP_AUDIT_THRESHOLD_MS {
            return;
        }
    }
    let secs = new_unix_ms / 1_000;
    audit_log(
        0,
        AuditAction::TimeSet,
        "wall_clock",
        AuditResult::Success,
        crypto::crc32(&secs.to_le_bytes()),
    );
    let step = match offset {
        Some(o) => format!("{o}"),
        None => String::from("initial"),
    };
    logging::log_security(
        0,
        "time",
        "set",
        "wall_clock",
        LogOutcome::Success,
        &format!(
            "source={} now={} step_ms={}",
            source.as_str(),
            iso(secs),
            step
        ),
    );
}

fn audit_reject(source: TimeQuality, d: Decision) {
    audit_log(
        0,
        AuditAction::TimeSet,
        "wall_clock_rejected",
        AuditResult::Denied,
        d as u32,
    );
    logging::log_security(
        0,
        "time",
        "reject",
        "wall_clock",
        LogOutcome::Denied,
        &format!("source={} decision={}", source.as_str(), d.as_str()),
    );
}

#[derive(Clone, Copy, Debug)]
pub struct BootTimeReport {
    pub floor: u64,
    pub persisted_floor: Option<u64>,
    pub rtc: Result<u64, RtcError>,
    pub decision: Option<Decision>,
}

/// Boot step: must run after `fs::init` (floor file) and before `logging::init`
/// so every persisted line carries calendar time.
pub fn init_boot() -> BootTimeReport {
    let persisted = load_persisted_floor();
    if let Some(f) = persisted {
        wallclock::raise_floor(f);
        PERSISTED_FLOOR.store(f, Ordering::Release);
    }
    let floor = wallclock::floor_unix();
    let rtc = read_rtc();
    let decision = rtc.ok().map(|unix| {
        let d = time_policy::evaluate(
            &Candidate {
                unix_secs: unix,
                source: TimeQuality::Rtc,
                agreeing: 1,
                required_quorum: 1,
                responders: 1,
            },
            None,
            floor,
        );
        if d == Decision::Accept {
            wallclock::install(unix.saturating_mul(1_000), TimeQuality::Rtc);
            audit_step(None, TimeQuality::Rtc, unix.saturating_mul(1_000));
        } else {
            audit_reject(TimeQuality::Rtc, d);
        }
        d
    });
    BootTimeReport {
        floor,
        persisted_floor: persisted,
        rtc,
        decision,
    }
}

pub fn boot_report_line(r: &BootTimeReport) -> String {
    let rtc = match (r.rtc, r.decision) {
        (Ok(v), Some(d)) => format!("value={} decision={}", iso(v), d.as_str()),
        (Ok(v), None) => format!("value={}", iso(v)),
        (Err(e), _) => format!("error={}", e.as_str()),
    };
    format!(
        "nexusai: time rtc={} {} floor={}",
        rtc_backend::KIND.as_str(),
        rtc,
        iso(r.floor)
    )
}

#[derive(Clone, Copy, Debug)]
pub struct SyncReport {
    pub unix_secs: u64,
    pub agreeing: u8,
    pub required: u8,
    pub answered: u8,
    pub offset_ms: Option<i64>,
    pub rtt_ms: u64,
}

pub fn sync_now() -> Result<SyncReport, SyncFailureReason> {
    if IN_SYNC.swap(true, Ordering::Acquire) {
        return Err(SyncFailureReason::Busy);
    }
    let r = sync_inner();
    IN_SYNC.store(false, Ordering::Release);
    let now = wallclock::monotonic_ms();
    match &r {
        Ok(_) => {
            CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
            LAST_ERROR.store(0, Ordering::Relaxed);
            NEXT_SYNC_DUE_MS.store(now + time_policy::next_sync_delay_ms(0), Ordering::Release);
        }
        Err(e) => {
            let n = CONSECUTIVE_FAILURES
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            LAST_ERROR.store(e.code(), Ordering::Relaxed);
            NEXT_SYNC_DUE_MS.store(now + time_policy::next_sync_delay_ms(n), Ordering::Release);
            logging::log_system(0, "ntp-sync", LogOutcome::Failure, e.as_message());
        }
    }
    r
}

fn sync_inner() -> Result<SyncReport, SyncFailureReason> {
    let floor = wallclock::floor_unix();
    let pivot = wallclock::now_unix_secs().unwrap_or(floor).max(floor);
    let mut samples = [ntp::NtpSample::EMPTY; ntp::MAX_SERVERS];
    let q = ntp::query_configured(pivot, &mut samples)?;
    // Samples were taken at different monotonic instants; bring each to one
    // reference instant before comparing them.
    let mono_ref = wallclock::monotonic_ms();
    let mut at_ref = [0u64; ntp::MAX_SERVERS];
    for (dst, s) in at_ref.iter_mut().zip(samples[..q.answered].iter()) {
        *dst = s.unix_ms.saturating_add(mono_ref.saturating_sub(s.mono_ms));
    }
    let (agreed_ms, agreeing) =
        time_policy::agree(&at_ref[..q.answered]).ok_or(SyncFailureReason::NoQuorum)?;
    let required = q.configured.min(2) as u8;
    LAST_AGREEING.store(agreeing, Ordering::Relaxed);
    LAST_REQUIRED.store(required, Ordering::Relaxed);
    let current = wallclock::anchor().map(|a| (a.unix_ms_at(mono_ref) / 1_000, a.quality));
    let decision = time_policy::evaluate(
        &Candidate {
            unix_secs: agreed_ms / 1_000,
            source: TimeQuality::Ntp,
            agreeing,
            required_quorum: required,
            responders: q.answered as u8,
        },
        current,
        floor,
    );
    match decision {
        Decision::Accept => {}
        Decision::NeedsQuorum => {
            audit_reject(TimeQuality::Ntp, decision);
            return Err(SyncFailureReason::NoQuorum);
        }
        _ => {
            audit_reject(TimeQuality::Ntp, decision);
            return Err(SyncFailureReason::Implausible);
        }
    }
    let prev = wallclock::install_at(agreed_ms, mono_ref, TimeQuality::Ntp);
    let prev_ms = prev.map(|a| a.unix_ms_at(mono_ref));
    let offset_ms = prev_ms.map(|p| agreed_ms as i64 - p as i64);
    audit_step(prev_ms, TimeQuality::Ntp, agreed_ms);
    let secs = agreed_ms / 1_000;
    // RTC write-back keeps the battery-backed clock within 1 s of NTP so the
    // next cold boot seeds correctly.
    set_rtc(secs, false);
    maybe_persist_floor(secs);
    let rtt_ms = samples[..q.answered]
        .iter()
        .map(|s| s.rtt_ms)
        .max()
        .unwrap_or(0);
    LAST_SYNC_MONO_MS.store(mono_ref.max(1), Ordering::Relaxed);
    LAST_OFFSET_MS.store(offset_ms.unwrap_or(0), Ordering::Relaxed);
    LAST_RTT_MS.store(rtt_ms, Ordering::Relaxed);
    Ok(SyncReport {
        unix_secs: secs,
        agreeing,
        required,
        answered: q.answered as u8,
        offset_ms,
        rtt_ms,
    })
}

/// The RTC still has the old time: see [`set_rtc`].
static RTC_WAITS: AtomicBool = AtomicBool::new(false);

/// For the operator, while the RTC waits: see [`rtc_note`].
const RTC_LATER: &str = "time: the hourly counts of apps could not be saved, so the battery-backed clock keeps its old time for now; the device tries again";

/// The same on a volume that did not mount: no retry helps in this boot.
const RTC_NO_VOLUME: &str = "time: the file system did not mount, so the battery-backed clock keeps its old time; restart the device, then set the time again";

fn rtc_waits() -> bool {
    RTC_WAITS.load(Ordering::Relaxed)
}

/// What to tell the operator while the RTC keeps its old time.
#[must_use]
pub fn rtc_note() -> Option<&'static str> {
    #[cfg(feature = "medical-remote")]
    if rtc_waits() && crate::kernel::med_app_svc::limits_unmounted() {
        return Some(RTC_NO_VOLUME);
    }
    rtc_waits().then_some(RTC_LATER)
}

/// Are the ages of the apps' calls saved with the time just set (2026-12-24)?
fn ages_are_safe() -> bool {
    #[cfg(feature = "medical-remote")]
    return crate::kernel::med_app_svc::clock_set();
    #[cfg(not(feature = "medical-remote"))]
    true
}

/// The RTC follows the running clock, but only once a restart with the new
/// time would free no app's hourly limit; until then [`retry_rtc`] tries.
/// `always`: also when it is at most a second off.
fn set_rtc(secs: u64, always: bool) {
    if !ages_are_safe() {
        RTC_WAITS.store(true, Ordering::Relaxed);
        return;
    }
    RTC_WAITS.store(false, Ordering::Relaxed);
    if !always && matches!(rtc_backend::read(), Ok(r) if r.abs_diff(secs) <= 1) {
        return;
    }
    if rtc_backend::write(secs).is_ok() {
        RTC_STATUS.store(1, Ordering::Relaxed);
        RTC_LAST_VALUE.store(secs, Ordering::Relaxed);
    }
}

/// `med_app_svc::limits_tick`.  `false` = it still waits.
#[cfg(feature = "medical-remote")]
pub fn retry_rtc() -> bool {
    if let Some(secs) = wallclock::now_unix_secs().filter(|_| rtc_waits()) {
        set_rtc(secs, true);
    }
    !rtc_waits()
}

/// Operator-attested time (`time set <UTC> CONFIRM`).  Audited; floor and
/// 20-year bounds apply; never raises the persisted floor (a typo must not
/// lock out later NTP corrections).
pub fn set_manual(unix_secs: u64) -> Result<(), Decision> {
    let now_mono = wallclock::monotonic_ms();
    let current = wallclock::anchor().map(|a| (a.unix_ms_at(now_mono) / 1_000, a.quality));
    let d = time_policy::evaluate(
        &Candidate {
            unix_secs,
            source: TimeQuality::Manual,
            agreeing: 1,
            required_quorum: 1,
            responders: 1,
        },
        current,
        wallclock::floor_unix(),
    );
    if d != Decision::Accept {
        audit_reject(TimeQuality::Manual, d);
        return Err(d);
    }
    let new_ms = unix_secs.saturating_mul(1_000);
    let prev = wallclock::install_at(new_ms, now_mono, TimeQuality::Manual);
    audit_step(
        prev.map(|a| a.unix_ms_at(now_mono)),
        TimeQuality::Manual,
        new_ms,
    );
    set_rtc(unix_secs, true);
    Ok(())
}

/// Service-loop hook (main.rs `task_service_io`).  The SNTP wait is still a
/// blocking spin (dns.rs) until SVC's deadline-based waits land; hourly
/// cadence + backoff bounds the stall.
pub fn poll() {
    if !AUTO_SYNC.load(Ordering::Relaxed) || !crate::kernel::net::is_up() {
        return;
    }
    if wallclock::monotonic_ms() < NEXT_SYNC_DUE_MS.load(Ordering::Acquire) {
        return;
    }
    let waited = rtc_waits();
    let _ = sync_now();
    if let Some(note) = rtc_note().filter(|_| !waited) {
        crate::kernel::console_log::status_note(note);
    }
}

pub fn set_auto_sync(on: bool) {
    AUTO_SYNC.store(on, Ordering::Relaxed);
}

pub fn auto_sync() -> bool {
    AUTO_SYNC.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug)]
pub struct TimeStatus {
    pub floor: u64,
    pub build_floor: u64,
    pub persisted_floor: Option<u64>,
    pub rtc_kind: RtcKind,
    pub rtc_last: Option<Result<u64, RtcError>>,
    pub last_sync_age_ms: Option<u64>,
    pub last_agreeing: u8,
    pub last_required: u8,
    pub last_rtt_ms: u64,
    pub last_offset_ms: i64,
    pub next_sync_in_ms: u64,
    pub auto_sync: bool,
    pub last_error: Option<SyncFailureReason>,
}

pub fn status() -> TimeStatus {
    let now = wallclock::monotonic_ms();
    let rtc_last = match RTC_STATUS.load(Ordering::Relaxed) {
        0 => None,
        1 => Some(Ok(RTC_LAST_VALUE.load(Ordering::Relaxed))),
        c => RtcError::from_code(c).map(Err),
    };
    let last = LAST_SYNC_MONO_MS.load(Ordering::Relaxed);
    let persisted = PERSISTED_FLOOR.load(Ordering::Relaxed);
    TimeStatus {
        floor: wallclock::floor_unix(),
        build_floor: wallclock::BUILD_FLOOR_UNIX,
        persisted_floor: if persisted == 0 {
            None
        } else {
            Some(persisted)
        },
        rtc_kind: rtc_backend::KIND,
        rtc_last,
        last_sync_age_ms: if last == 0 {
            None
        } else {
            Some(now.saturating_sub(last))
        },
        last_agreeing: LAST_AGREEING.load(Ordering::Relaxed),
        last_required: LAST_REQUIRED.load(Ordering::Relaxed),
        last_rtt_ms: LAST_RTT_MS.load(Ordering::Relaxed),
        last_offset_ms: LAST_OFFSET_MS.load(Ordering::Relaxed),
        next_sync_in_ms: NEXT_SYNC_DUE_MS.load(Ordering::Relaxed).saturating_sub(now),
        auto_sync: auto_sync(),
        last_error: ntp::SyncFailureReason::from_code(LAST_ERROR.load(Ordering::Relaxed)),
    }
}

/// `MicroPython` `_time.ticks_ms()`: monotonic ms since boot, wrapping at 2^30
/// (`MicroPython` ticks convention).  Replaces time.py's `time()*1000`, which
/// was 0 until NTP and had 1 s resolution (UCF TIME-001).
#[no_mangle]
pub extern "C" fn nexusai_time_ticks_ms() -> u32 {
    (wallclock::monotonic_ms() & ((1 << 30) - 1)) as u32
}

/// `MicroPython` `_time.quality()`: `TimeQuality` code (0 unset, 1 rtc,
/// 2 ntp, 3 manual).
#[no_mangle]
pub extern "C" fn nexusai_time_quality() -> u32 {
    wallclock::quality() as u32
}
