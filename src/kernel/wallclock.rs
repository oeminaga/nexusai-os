//! Kernel wall clock — contract C-TIME (UCF TIME-001).
//!
//! One anchor ("Unix ms X was true at monotonic ms Y, obtained via quality
//! Q") extrapolated with the `AArch64` generic timer.  Readers are lock-free
//! (seqlock); the only writer is `kernel::time_service`.  While the quality is
//! `Unset` every calendar accessor returns `None` — the kernel never invents a
//! date (gap review 2026-09-29: HL7 MSH-7, audit, TOTP and cloud signing all
//! consumed an event counter or a hard-coded 2026-01-01 as time).
//!
//! Elapsed-time controls (session idle/absolute, MFA lockout, step-up TTL,
//! rate buckets) must use `monotonic_ms`/`monotonic_secs`, which never step
//! when the wall clock is corrected.  Host-mounted by `tests/kernel_unit_tests.rs`.

use core::sync::atomic::{fence, AtomicU32, AtomicU64, AtomicU8, Ordering};

pub use crate::kernel::time_civil::{hl7_dtm_utc, iso8601_utc};
pub use crate::kernel::time_policy::TimeQuality;

const FALLBACK_BUILD_FLOOR_UNIX: u64 = 1_790_640_000; // 2026-09-29T00:00:00Z

const fn parse_decimal(s: Option<&str>, fallback: u64) -> u64 {
    let Some(s) = s else { return fallback };
    let b = s.as_bytes();
    if b.is_empty() {
        return fallback;
    }
    let mut i = 0;
    let mut v: u64 = 0;
    while i < b.len() {
        let c = b[i];
        if c < b'0' || c > b'9' {
            return fallback;
        }
        v = match v.checked_mul(10) {
            Some(x) => match x.checked_add((c - b'0') as u64) {
                Some(y) => y,
                None => return fallback,
            },
            None => return fallback,
        };
        i += 1;
    }
    v
}

/// Commit time of the build (build.rs `NEXUSAI_BUILD_EPOCH`): no RTC, NTP or
/// operator value earlier than this is ever accepted.
pub const BUILD_FLOOR_UNIX: u64 = parse_decimal(
    option_env!("NEXUSAI_BUILD_EPOCH"),
    FALLBACK_BUILD_FLOOR_UNIX,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub unix_ms: u64,
    pub mono_ms: u64,
    pub quality: TimeQuality,
}

impl Anchor {
    /// Wall time at monotonic instant `mono_ms` (never earlier than the anchor).
    pub fn unix_ms_at(&self, mono_ms: u64) -> u64 {
        self.unix_ms
            .saturating_add(mono_ms.saturating_sub(self.mono_ms))
    }
}

static SEQ: AtomicU32 = AtomicU32::new(0);
static ANCHOR_UNIX_MS: AtomicU64 = AtomicU64::new(0);
static ANCHOR_MONO_MS: AtomicU64 = AtomicU64::new(0);
static ANCHOR_QUALITY: AtomicU8 = AtomicU8::new(TimeQuality::Unset as u8);
static FLOOR_UNIX: AtomicU64 = AtomicU64::new(BUILD_FLOOR_UNIX);
/// Bounded so an IRQ-context reader that interrupted a writer on the same
/// core cannot spin forever; it reports "unset" instead (conservative).
const READ_RETRIES: u32 = 64;

/// Milliseconds on the generic timer (CNTVCT).  Monotonic within a boot.
pub fn monotonic_ms() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return 0;
    }
    let c = crate::arch::aarch64::counter_value();
    ((u128::from(c) * 1_000) / u128::from(f)) as u64
}

pub fn monotonic_secs() -> u64 {
    monotonic_ms() / 1_000
}

pub fn anchor() -> Option<Anchor> {
    for _ in 0..READ_RETRIES {
        let s1 = SEQ.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let unix_ms = ANCHOR_UNIX_MS.load(Ordering::Relaxed);
        let mono_ms = ANCHOR_MONO_MS.load(Ordering::Relaxed);
        let quality = TimeQuality::from_u8(ANCHOR_QUALITY.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        if SEQ.load(Ordering::Relaxed) == s1 {
            return if quality.is_set() {
                Some(Anchor {
                    unix_ms,
                    mono_ms,
                    quality,
                })
            } else {
                None
            };
        }
    }
    None
}

pub fn now_unix_ms() -> Option<u64> {
    anchor().map(|a| a.unix_ms_at(monotonic_ms()))
}

pub fn now_unix_secs() -> Option<u64> {
    now_unix_ms().map(|ms| ms / 1_000)
}

pub fn quality() -> TimeQuality {
    anchor().map_or(TimeQuality::Unset, |a| a.quality)
}

/// Packed (quality, Unix seconds) for the audit chain; 0 while unset.
pub fn audit_stamp() -> u64 {
    match anchor() {
        Some(a) => crate::kernel::time_policy::pack_stamp(
            Some(a.unix_ms_at(monotonic_ms()) / 1_000),
            a.quality,
        ),
        None => 0,
    }
}

pub fn floor_unix() -> u64 {
    FLOOR_UNIX.load(Ordering::Acquire)
}

/// Raise (never lower) the earliest acceptable wall time.
pub fn raise_floor(unix_secs: u64) {
    FLOOR_UNIX.fetch_max(unix_secs, Ordering::AcqRel);
}

/// Lower the floor back to the build epoch.  Only for the operator's
/// audited `time floor reset CONFIRM` (`time_service::reset_floor)`: a wrong
/// time accepted once (single server, or before the dissent rule) otherwise
/// locked every later correct source out as BelowFloor/Implausible with no
/// way back (review 2026-09-29, TIME Important 3).
pub fn reset_floor_to_build() {
    FLOOR_UNIX.store(BUILD_FLOOR_UNIX, Ordering::Release);
}

/// Install a new anchor: `unix_ms` is true now.  Only `kernel::time_service`
/// calls this, after `time_policy::evaluate` accepted the value.
pub fn install(unix_ms: u64, quality: TimeQuality) -> Option<Anchor> {
    install_at(unix_ms, monotonic_ms(), quality)
}

/// Install an anchor measured at monotonic instant `mono_ms`.  IRQs are
/// masked across the write so an interrupt handler on this core can never
/// observe (and spin on) a half-written anchor.
pub fn install_at(unix_ms: u64, mono_ms: u64, quality: TimeQuality) -> Option<Anchor> {
    let prev = anchor();
    let daif = crate::arch::aarch64::save_and_disable_interrupts();
    let s = SEQ.load(Ordering::Relaxed);
    SEQ.store(s.wrapping_add(1), Ordering::Relaxed);
    fence(Ordering::Release);
    ANCHOR_UNIX_MS.store(unix_ms, Ordering::Relaxed);
    ANCHOR_MONO_MS.store(mono_ms, Ordering::Relaxed);
    ANCHOR_QUALITY.store(quality as u8, Ordering::Relaxed);
    SEQ.store(s.wrapping_add(2), Ordering::Release);
    crate::arch::aarch64::restore_daif(daif);
    prev
}

pub fn iso8601_now() -> Option<[u8; 20]> {
    now_unix_secs().map(iso8601_utc)
}

pub fn hl7_dtm_now() -> Option<[u8; 19]> {
    now_unix_secs().map(hl7_dtm_utc)
}

#[cfg(test)]
pub fn reset_for_tests() {
    install_at(0, 0, TimeQuality::Unset);
    FLOOR_UNIX.store(BUILD_FLOOR_UNIX, Ordering::Release);
}
