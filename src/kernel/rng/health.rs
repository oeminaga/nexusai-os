//! NIST SP 800-90B online entropy-source health tests (UCF: RNG-002).
//!
//! Implements the two continuous tests of SP 800-90B §4.4 exactly as the
//! standard specifies them (rewritten 2026-09-29, gap review
//! security-crypto-trust-06):
//!
//! - **Repetition Count Test (§4.4.1)** — B is the length of the current run
//!   of identical samples (first sample included); FAIL when B ≥ C,
//!   C = 1 + ceil(-log2(α) / H).
//! - **Adaptive Proportion Test (§4.4.2)** — NON-overlapping windows of W
//!   samples (W = 512 for non-binary sources).  A = first sample of the
//!   window, B = occurrences of A in the window (A included); FAIL when
//!   B ≥ C, C = 1 + CRITBINOM(W, 2^-H, 1 - α).
//!
//! α = 2⁻³⁰.  Cutoffs were computed with exact rational CRITBINOM (python
//! `math.comb` + `fractions.Fraction`) and are re-derived in f64 by the
//! host test `cutoffs_match_sp800_90b`:
//!
//! | Monitor                          | H / sample | RCT C | APT W | APT C |
//! |----------------------------------|------------|-------|-------|-------|
//! | `HEALTH_MONITOR` (`FEAT_RNG`, TRNG)  | 8          | 5     | 512   | 16    |
//! | `JITTER_HEALTH_MONITOR` (Δt byte)  | 1          | 31    | 512   | 325   |
//!
//! History: until 2026-09-29 the APT used a SLIDING 1024-sample window with
//! C = 53 (labelled "Table 1" but not derivable from the formula — even
//! W = 1024 gives C = 22) and the RCT tripped only at B > C.  Both made the
//! monitor far more lenient than documented, and the sliding window
//! multiplied the false-positive rate on long raw captures.
//!
//! State is sticky: once tripped it stays tripped until `reset()` (§4.4 —
//! silent recovery would mask a persistent fault).  Consumers gate through
//! `rng::health_ok()` / `rng::require_healthy()` (rng/mod.rs).
//!
//! Frameworks: NIST SP 800-90B §4.4, FIPS 140-3 IG 10.3.A, SOC2 CC7.2,
//!             ISO 27001 A.8.24, IEC 81001-5-1 §5.4.5.
//!
//! Audit integration: transitions emit a `ConfigChange` audit event against
//! the monitor's resource name.  When this file is `#[path]`-mounted by
//! `tests/kernel_unit_tests.rs` (`cfg(test)`) the audit hook is compiled out.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::kernel::audit::{AuditAction, AuditResult, AUDIT_LOG};

/// APT window for non-binary (byte) samples — SP 800-90B §4.4.2.
pub const APT_WINDOW: u32 = 512;
/// RCT cutoff, full-entropy byte source: C = 1 + ceil(30 / 8) = 5.
pub const RCT_CUTOFF: u32 = 5;
/// APT cutoff, H = 8, W = 512, α = 2⁻³⁰: C = 16.
pub const APT_CUTOFF: u32 = 16;
/// RCT cutoff for the jitter collector (H = 1 bit per delta byte): C = 31.
pub const JITTER_RCT_CUTOFF: u32 = 31;
/// APT cutoff, H = 1, W = 512, α = 2⁻³⁰: C = 325.
pub const JITTER_APT_CUTOFF: u32 = 325;

/// Health monitor state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthState {
    /// All tests within thresholds.
    Ok,
    /// Reserved for future heuristics — not currently emitted.
    Warn,
    /// An SP 800-90B test (or a source-specific continuous test via
    /// `force_trip`) fired.  Sticky until `reset()`.
    Tripped,
}

impl HealthState {
    fn as_u8(self) -> u8 {
        match self {
            HealthState::Ok => 0,
            HealthState::Warn => 1,
            HealthState::Tripped => 2,
        }
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => HealthState::Warn,
            2 => HealthState::Tripped,
            _ => HealthState::Ok,
        }
    }
}

struct Inner {
    rct_last: u8,
    rct_run: u32,
    rct_have_first: bool,
    apt_first: u8,
    apt_count: u32,
    apt_seen: u32,
    total_samples: u64,
}

impl Inner {
    const fn new() -> Self {
        Self {
            rct_last: 0,
            rct_run: 0,
            rct_have_first: false,
            apt_first: 0,
            apt_count: 0,
            apt_seen: 0,
            total_samples: 0,
        }
    }
}

/// Online SP 800-90B health monitor (RCT + non-overlapping APT).
pub struct HealthMonitor {
    resource: &'static str,
    rct_cutoff: u32,
    apt_window: u32,
    apt_cutoff: u32,
    inner: UnsafeCell<Inner>,
    state: AtomicU8,
}

// SAFETY: samples are fed from one context at a time — the boot core during
// `rng::init_entropy`, periodic reseeds and `rng raw` (secondaries run only
// the llm_workers mailbox; AGENTS.md `smp-secondary-tasks`).  `state` is
// atomic so any core may read it.
unsafe impl Sync for HealthMonitor {}

impl HealthMonitor {
    /// Monitor for full-entropy hardware bytes (`FEAT_RNG`, RK3588 TRNG).
    pub const fn new() -> Self {
        Self::with_params("rng_health", RCT_CUTOFF, APT_WINDOW, APT_CUTOFF)
    }

    /// Monitor with explicit cutoffs (see the table in the module docs).
    pub const fn with_params(
        resource: &'static str,
        rct_cutoff: u32,
        apt_window: u32,
        apt_cutoff: u32,
    ) -> Self {
        Self {
            resource,
            rct_cutoff,
            apt_window,
            apt_cutoff,
            inner: UnsafeCell::new(Inner::new()),
            state: AtomicU8::new(0),
        }
    }

    /// Current state.  A single atomic load.
    pub fn state(&self) -> HealthState {
        HealthState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// `true` while no test has fired.
    pub fn is_ok(&self) -> bool {
        self.state() == HealthState::Ok
    }

    /// Samples observed since the last `reset()` (informational).
    pub fn total_samples(&self) -> u64 {
        // SAFETY: single feeding context (see `unsafe impl Sync`); a torn
        // read would only mis-report an informational counter.
        unsafe { (*self.inner.get()).total_samples }
    }

    /// Feed one sample.  Once tripped, samples are counted but not
    /// evaluated (sticky state per §4.4).
    pub fn feed(&self, byte: u8) {
        // SAFETY: single feeding context (see `unsafe impl Sync`).
        let inner = unsafe { &mut *self.inner.get() };
        inner.total_samples = inner.total_samples.saturating_add(1);
        if self.state() == HealthState::Tripped {
            return;
        }

        // §4.4.1 Repetition Count Test.
        let rct_fail = if !inner.rct_have_first {
            inner.rct_last = byte;
            inner.rct_run = 1;
            inner.rct_have_first = true;
            false
        } else if byte == inner.rct_last {
            inner.rct_run = inner.rct_run.saturating_add(1);
            inner.rct_run >= self.rct_cutoff
        } else {
            inner.rct_last = byte;
            inner.rct_run = 1;
            false
        };

        // §4.4.2 Adaptive Proportion Test, non-overlapping windows.
        let apt_fail = if inner.apt_seen == 0 {
            inner.apt_first = byte;
            inner.apt_count = 1;
            inner.apt_seen = 1;
            false
        } else {
            inner.apt_seen += 1;
            if byte == inner.apt_first {
                inner.apt_count += 1;
            }
            let fail = inner.apt_count >= self.apt_cutoff;
            if inner.apt_seen >= self.apt_window {
                inner.apt_seen = 0;
            }
            fail
        };

        if rct_fail || apt_fail {
            self.transition_to(HealthState::Tripped);
        }
    }

    /// A source-specific continuous test (e.g. the RK3588 TRNG stuck-block
    /// check in `drivers::trng_rk3588`) failed: trip without a sample.
    pub fn force_trip(&self) {
        self.transition_to(HealthState::Tripped);
    }

    /// Reset to `Ok` and clear all test state.
    pub fn reset(&self) {
        // SAFETY: single feeding context (see `unsafe impl Sync`).
        unsafe {
            *self.inner.get() = Inner::new();
        }
        self.transition_to(HealthState::Ok);
    }

    fn transition_to(&self, new_state: HealthState) {
        let prev = self.state.swap(new_state.as_u8(), Ordering::AcqRel);
        if prev != new_state.as_u8() {
            {
                let result = match new_state {
                    HealthState::Ok => AuditResult::Success,
                    HealthState::Warn | HealthState::Tripped => AuditResult::Failure,
                };
                AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
                    timestamp: 0,
                    user_id: 0,
                    action: AuditAction::ConfigChange,
                    resource: self.resource,
                    result,
                    data_hash: u32::from(new_state.as_u8()),
                    prev_entry_hash: [0u8; 32],
                });
            }
        }
    }
}

/// Monitor for every hardware entropy byte (`FEAT_RNG` + RK3588 TRNG).
/// Wired in rng/mod.rs (`read_arm_trng`, `gather_rk3588_trng`).
pub static HEALTH_MONITOR: HealthMonitor = HealthMonitor::new();

/// Monitor for the CPU-jitter collector (rng/jitter.rs), H = 1 calibration.
pub static JITTER_HEALTH_MONITOR: HealthMonitor = HealthMonitor::with_params(
    "rng_jitter_health",
    JITTER_RCT_CUTOFF,
    APT_WINDOW,
    JITTER_APT_CUTOFF,
);

#[cfg(test)]
mod tests {
    use super::*;

    /// 2⁻³⁰ — the false-positive rate every cutoff in this file targets.
    const ALPHA: f64 = 1.0 / 1_073_741_824.0;

    /// P(X ≥ c) for X ~ Binomial(n, p), accumulated in f64 from an
    /// iteratively updated pmf (exact enough near 1e-9; see plan Task 2).
    fn binom_upper_tail(n: u32, p: f64, c: u32) -> f64 {
        let mut pmf = (1.0 - p).powi(n as i32);
        let mut tail = 0.0;
        for k in 0..=n {
            if k > 0 {
                pmf = pmf * f64::from(n - k + 1) / f64::from(k) * p / (1.0 - p);
            }
            if k >= c {
                tail += pmf;
            }
        }
        tail
    }

    #[test]
    fn cutoffs_match_sp800_90b() {
        // APT: C = 1 + CRITBINOM(W, 2^-H, 1-α)  ⇔  tail(C) ≤ α < tail(C-1).
        assert!(binom_upper_tail(APT_WINDOW, 1.0 / 256.0, APT_CUTOFF) <= ALPHA);
        assert!(binom_upper_tail(APT_WINDOW, 1.0 / 256.0, APT_CUTOFF - 1) > ALPHA);
        assert!(binom_upper_tail(APT_WINDOW, 0.5, JITTER_APT_CUTOFF) <= ALPHA);
        assert!(binom_upper_tail(APT_WINDOW, 0.5, JITTER_APT_CUTOFF - 1) > ALPHA);
        // RCT: C = 1 + ceil(30 / H).
        assert_eq!(RCT_CUTOFF, 1 + (30 + 8 - 1) / 8);
        assert_eq!(JITTER_RCT_CUTOFF, 1 + 30);
        assert_eq!(APT_WINDOW, 512);
    }

    #[test]
    fn uniform_cycle_stays_ok() {
        let m = HealthMonitor::new();
        for i in 0..100_000u32 {
            m.feed((i & 0xFF) as u8);
        }
        assert_eq!(m.state(), HealthState::Ok);
        assert_eq!(m.total_samples(), 100_000);
    }

    #[test]
    fn rct_trips_exactly_at_cutoff() {
        let m = HealthMonitor::new();
        for _ in 0..(RCT_CUTOFF - 1) {
            m.feed(0x42);
        }
        assert_eq!(m.state(), HealthState::Ok);
        m.feed(0x42); // B == C
        assert_eq!(m.state(), HealthState::Tripped);
    }

    /// Next filler byte: never 0xAA, never equal to the previous filler.
    fn filler(state: &mut u8) -> u8 {
        loop {
            *state = state.wrapping_add(1);
            if *state != 0xAA {
                return *state;
            }
        }
    }

    #[test]
    fn apt_trips_exactly_at_cutoff() {
        let m = HealthMonitor::new();
        let mut f = 0u8;
        m.feed(0xAA); // A, B = 1
        for _ in 0..(APT_CUTOFF - 2) {
            m.feed(filler(&mut f));
            m.feed(0xAA);
        }
        assert_eq!(m.state(), HealthState::Ok); // B = C - 1
        m.feed(filler(&mut f));
        m.feed(0xAA); // B = C
        assert_eq!(m.state(), HealthState::Tripped);
    }

    #[test]
    fn apt_windows_do_not_overlap() {
        // 2 × (C-1) occurrences of A spread over two windows must NOT trip:
        // a sliding or cumulative counter (the pre-2026-09-29 bug) would.
        let m = HealthMonitor::new();
        let mut f = 0u8;
        for _window in 0..2 {
            let mut fed = 0u32;
            m.feed(0xAA);
            fed += 1;
            for _ in 0..(APT_CUTOFF - 2) {
                m.feed(filler(&mut f));
                m.feed(0xAA);
                fed += 2;
            }
            while fed < APT_WINDOW {
                m.feed(filler(&mut f));
                fed += 1;
            }
        }
        assert_eq!(m.state(), HealthState::Ok);
    }

    #[test]
    fn jitter_params_tolerate_bias_but_not_stuck() {
        let m = HealthMonitor::with_params(
            "test_jitter",
            JITTER_RCT_CUTOFF,
            APT_WINDOW,
            JITTER_APT_CUTOFF,
        );
        for i in 0..4096u32 {
            m.feed(0x10 + (i & 1) as u8); // 50 % one value — fine at H = 1
        }
        assert_eq!(m.state(), HealthState::Ok);
        for _ in 0..JITTER_RCT_CUTOFF {
            m.feed(0x77);
        }
        assert_eq!(m.state(), HealthState::Tripped);
    }

    #[test]
    fn force_trip_and_reset() {
        let m = HealthMonitor::new();
        m.force_trip();
        assert!(!m.is_ok());
        m.feed(0x01); // counted, not evaluated
        assert_eq!(m.total_samples(), 1);
        m.reset();
        assert!(m.is_ok());
        assert_eq!(m.total_samples(), 0);
    }

    #[test]
    fn monitors_are_independent() {
        let a = HealthMonitor::new();
        let b = HealthMonitor::new();
        a.force_trip();
        assert!(b.is_ok());
    }
}
