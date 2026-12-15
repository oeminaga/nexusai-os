//! Entropy-source classification and the fail-closed key-generation policy
//! for `kernel::rng` — pure, host-mountable (no `crate::` paths).
//!
//! Gap review 2026-09-29 security-crypto-trust-05/06: the kernel used to
//! seed every key from CNTVCT + a stack address on the RK3588 and never
//! consulted its health monitor.  The rules here decide, from facts gathered
//! by rng/mod.rs, whether a long-term key may be generated and whether a
//! HIPAA boot may continue.  Controls: UCF RNG-001, RNG-002, RNG-003;
//! SOC2 CC6.1/CC7.1, ISO 27001 A.8.24, IEC 81001-5-1 §5.4.5.

use alloc::format;
use alloc::string::String;

/// Which entropy sources seeded the DRBG at the last `init_entropy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EntropySource {
    /// Nothing usable: no hardware source and the jitter collector failed.
    None = 0,
    /// Only CPU timing jitter — mixed, never credited as hardware.
    JitterOnly = 1,
    /// ARM `FEAT_RNG` (RNDRRS/RNDR).
    ArmRndr = 2,
    /// RK3588 `TRNG_NS` (`drivers::trng_rk3588`).
    Rk3588Trng = 3,
    /// Both hardware sources.
    ArmRndrAndRk3588Trng = 4,
}

impl EntropySource {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => EntropySource::JitterOnly,
            2 => EntropySource::ArmRndr,
            3 => EntropySource::Rk3588Trng,
            4 => EntropySource::ArmRndrAndRk3588Trng,
            _ => EntropySource::None,
        }
    }

    pub fn is_hardware(self) -> bool {
        matches!(
            self,
            EntropySource::ArmRndr
                | EntropySource::Rk3588Trng
                | EntropySource::ArmRndrAndRk3588Trng
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            EntropySource::None => "none",
            EntropySource::JitterOnly => "jitter-only",
            EntropySource::ArmRndr => "arm-rndr",
            EntropySource::Rk3588Trng => "rk3588-trng",
            EntropySource::ArmRndrAndRk3588Trng => "arm-rndr+rk3588-trng",
        }
    }
}

/// Classify from per-source success flags (hardware flags already include
/// the health verdict).
pub fn classify(rndr_ok: bool, trng_ok: bool, jitter_ok: bool) -> EntropySource {
    match (rndr_ok, trng_ok) {
        (true, true) => EntropySource::ArmRndrAndRk3588Trng,
        (true, false) => EntropySource::ArmRndr,
        (false, true) => EntropySource::Rk3588Trng,
        (false, false) => {
            if jitter_ok {
                EntropySource::JitterOnly
            } else {
                EntropySource::None
            }
        }
    }
}

/// Why long-term key material was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RngError {
    NotSeeded,
    HealthTripped,
    NoHardwareSource,
    SelfTestFailed,
    HardwareReadFailed,
}

impl RngError {
    pub fn as_str(self) -> &'static str {
        match self {
            RngError::NotSeeded => "rng: not seeded (init_entropy/POST have not run)",
            RngError::HealthTripped => "rng: SP 800-90B health test tripped",
            RngError::NoHardwareSource => {
                "rng: no hardware entropy source (required in HIPAA mode)"
            }
            RngError::SelfTestFailed => "rng: crypto power-on self-test failed",
            RngError::HardwareReadFailed => "rng: hardware entropy read failed",
        }
    }

    pub fn code(self) -> u32 {
        match self {
            RngError::NotSeeded => 1,
            RngError::HealthTripped => 2,
            RngError::NoHardwareSource => 3,
            RngError::SelfTestFailed => 4,
            RngError::HardwareReadFailed => 5,
        }
    }
}

/// getrandom 0.2 `Error::CUSTOM_START` — custom backends report codes above it.
pub const GETRANDOM_CUSTOM_START: u32 = (1 << 31) + (1 << 30);

/// Error code returned from `__getrandom_custom` (src/main.rs).
pub fn getrandom_error_code(e: RngError) -> u32 {
    GETRANDOM_CUSTOM_START + e.code()
}

/// Boot-gate strictness.  `Warn` exists only for dev images (HVF, or an
/// explicit `NEXUSAI_ENTROPY_GATE=warn` build) and makes
/// `security_config::hipaa_failure_reason()` report non-compliance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateMode {
    Halt,
    Warn,
}

impl GateMode {
    pub fn label(self) -> &'static str {
        match self {
            GateMode::Halt => "halt",
            GateMode::Warn => "warn",
        }
    }
}

/// `build_env` = `option_env!("NEXUSAI_ENTROPY_GATE")`; only the exact
/// value "warn" relaxes the gate (fail-closed on typos).
pub fn gate_mode(build_env: Option<&str>, hvf_runtime: bool) -> GateMode {
    if hvf_runtime || build_env == Some("warn") {
        GateMode::Warn
    } else {
        GateMode::Halt
    }
}

/// Result of the crypto power-on self-test (`kernel::crypto_kat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostState {
    NotRun,
    Pass,
    Fail(&'static str),
}

/// May a key that outlives a session be generated now?
pub fn long_term_key_policy(
    source: EntropySource,
    health_ok: bool,
    post: PostState,
    hipaa_mode: bool,
    gate: GateMode,
) -> Result<(), RngError> {
    match post {
        PostState::Fail(_) => return Err(RngError::SelfTestFailed),
        PostState::NotRun => return Err(RngError::NotSeeded),
        PostState::Pass => {}
    }
    if !health_ok {
        return Err(RngError::HealthTripped);
    }
    if source == EntropySource::None {
        // init_entropy ran (POST passed) but found no source at all — not
        // "not seeded"; the operator needs to hear "no hardware entropy"
        // (QEMU test-rng 2026-09-29: the HIPAA FATAL line blamed init order).
        return Err(RngError::NoHardwareSource);
    }
    if hipaa_mode && gate == GateMode::Halt && !source.is_hardware() {
        return Err(RngError::NoHardwareSource);
    }
    Ok(())
}

/// What kmain does right after `init_entropy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootGateDecision {
    Continue,
    ContinueDegraded(RngError),
    Halt(RngError),
}

pub fn boot_gate(
    source: EntropySource,
    health_ok: bool,
    post: PostState,
    hipaa_mode: bool,
    gate: GateMode,
) -> BootGateDecision {
    match long_term_key_policy(source, health_ok, post, hipaa_mode, GateMode::Halt) {
        Ok(()) => BootGateDecision::Continue,
        Err(e) if hipaa_mode && gate == GateMode::Halt => BootGateDecision::Halt(e),
        Err(e) => BootGateDecision::ContinueDegraded(e),
    }
}

/// HIPAA verdict independent of the gate mode (a `warn` build is never
/// HIPAA-compliant without hardware entropy).
pub fn hipaa_entropy_failure(
    source: EntropySource,
    health_ok: bool,
    post: PostState,
) -> Option<&'static str> {
    long_term_key_policy(source, health_ok, post, true, GateMode::Halt)
        .err()
        .map(RngError::as_str)
}

/// Snapshot rendered by `rng status` and at boot.
#[derive(Clone, Copy, Debug)]
pub struct RngStatus {
    pub source: EntropySource,
    pub health_ok: bool,
    pub jitter_ok: bool,
    pub post: PostState,
    pub gate: GateMode,
    pub pre_init_draws: u32,
    pub reseeds: u64,
    pub hw_reseeds: u64,
    pub health_samples: u64,
    pub trng_version: Option<u32>,
}

/// One line; `make test-rng` and the board batch grep its prefix.
pub fn status_line(s: &RngStatus) -> String {
    let post = match s.post {
        PostState::NotRun => String::from("not-run"),
        PostState::Pass => String::from("pass"),
        PostState::Fail(id) => format!("FAIL:{id}"),
    };
    let trng = match s.trng_version {
        Some(v) => format!("0x{v:x}"),
        None => String::from("absent"),
    };
    format!(
        "rng: source={} health={} post={} jitter={} gate={} pre-init-draws={} reseeds={} hw-reseeds={} health-samples={} trng={}",
        s.source.label(),
        if s.health_ok { "ok" } else { "TRIPPED" },
        post,
        if s.jitter_ok { "ok" } else { "fail" },
        s.gate.label(),
        s.pre_init_draws,
        s.reseeds,
        s.hw_reseeds,
        s.health_samples,
        trng
    )
}
