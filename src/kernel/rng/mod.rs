// Cryptographically strong random number generation for the bare-metal kernel.
//
// Rewritten 2026-09-29 (gap review security-crypto-trust-05/06; plan
// docs/superpowers/plans/2026-09-29-gap-entropy.md).  Before this, the only
// entropy was FEAT_RNG — absent on the RK3588's Cortex-A76/A55 and on QEMU
// cortex-a72 — so every key on the flagship board came from CNTVCT + a stack
// address, and the SP 800-90B monitor was observation-only.
//
// Sources, gathered by `init_entropy()` and re-read on periodic reseeds:
//   * ARM FEAT_RNG (RNDRRS/RNDR) — only when cpufeatures::has_rng().
//   * RK3588 TRNG_NS @0xFE378000 (drivers::trng_rk3588, soc-rk3588 only).
//   * CPU timing jitter (jitter.rs) — mixed, NEVER credited.
//   * CNTVCT + a stack address — diversification only, never credited.
// Health: every hardware byte feeds health::HEALTH_MONITOR (H = 8); jitter
//   deltas feed health::JITTER_HEALTH_MONITOR (H = 1).
// DRBG: drbg::ChaChaDrbg (SHA-256 reseed extractor, ChaCha20, fast key
//   erasure), hardware reseed every drbg::RESEED_INTERVAL_BYTES.
// Policy: policy.rs.  Long-term keys go through `try_getrandom()` /
//   `require_healthy()`; `getrandom()` stays infallible for session and
//   nonce material — a DRBG seeded from a source that later trips keeps
//   producing output as strong as its last good seed (SP 800-90A), but no
//   new credit is taken and long-term keys are refused.
// Boot ordering: src/main.rs runs `run_post()` then `init_entropy()`
//   explicitly after the RK3588 CRU clock bring-up and before
//   crypto_backend, keystore, fs, net and sshd.  PRE_INIT_DRAWS counts any
//   earlier draw (and the lazy path prints its caller); `make test-rng`
//   asserts it is 0.
//
// Frameworks: NIST SP 800-90A/B, SOC2 CC6.1/CC7.1, ISO 27001 A.8.24,
// IEC 81001-5-1 §5.4.5.  UCF RNG-001/RNG-002/RNG-003.

pub mod drbg;
pub mod health;
pub mod jitter;
pub mod policy;

pub use drbg::chacha20_block;
pub use policy::{BootGateDecision, EntropySource, GateMode, PostState, RngError, RngStatus};

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use spin::Mutex;
use zeroize::Zeroize;

// ---------------------------------------------------------------------------
// Legacy LCG (kept for backward compatibility; not used for security).
// ---------------------------------------------------------------------------

static RNG_SEED: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

/// Simple LCG-based PRNG.  NOT cryptographically secure — use `getrandom`.
pub fn simple_prng(buf: &mut [u8]) {
    let mut seed = RNG_SEED.load(Ordering::Relaxed);
    for chunk in buf.chunks_mut(8) {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bytes = seed.to_le_bytes();
        let len = chunk.len().min(8);
        chunk[..len].copy_from_slice(&bytes[..len]);
    }
    RNG_SEED.store(seed, Ordering::Relaxed);
}

/// Seed the legacy LCG and fold the value (uncredited) into the DRBG.
pub fn init_rng_seed(initial_value: u64) {
    let mixed = initial_value ^ 0xdead_beef_cafe_babe;
    RNG_SEED.store(mixed, Ordering::Release);
    mix_entropy(mixed);
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

// Lock order: DRBG is never held while gathering hardware bytes.  No IRQ
// handler draws randomness (the kernel is cooperative; TCP ISNs and DNS ids
// are drawn from the poll loop), so a plain spin::Mutex cannot self-deadlock.
static DRBG: Mutex<drbg::ChaChaDrbg> = Mutex::new(drbg::ChaChaDrbg::new());
static INIT_DONE: AtomicBool = AtomicBool::new(false);
static SOURCE: AtomicU8 = AtomicU8::new(0);
static JITTER_OK: AtomicBool = AtomicBool::new(false);
static PRE_INIT_DRAWS: AtomicU32 = AtomicU32::new(0);
static HW_RESEEDS: AtomicU64 = AtomicU64::new(0);
static POST_STATE: AtomicU8 = AtomicU8::new(0); // 0 NotRun, 1 Pass, 2 Fail
static POST_FAIL_ID: Mutex<&'static str> = Mutex::new("");
static JITTER_WORK: Mutex<[u8; 16384]> = Mutex::new([0u8; 16384]);

/// Upper bound for one `rng raw` capture (board evidence, Task 12).
pub const RAW_MAX_BYTES: usize = 1 << 20;

// ---------------------------------------------------------------------------
// ARM FEAT_RNG
// ---------------------------------------------------------------------------

/// Read one 64-bit value from `FEAT_RNG` (RNDRRS, falling back to RNDR).
/// `None` when the CPU lacks `FEAT_RNG` (`cpufeatures::has_rng` — probed once
/// in kmain) or both reads report failure (PSTATE.C set / value 0).
pub fn read_arm_trng() -> Option<u64> {
    if !crate::kernel::cpufeatures::has_rng() {
        return None;
    }
    let mut val: u64;
    let mut ok: u64;
    // SAFETY: RNDRRS/RNDR are readable at EL1 when FEAT_RNG is implemented
    // (checked above); only the named output registers are written.
    unsafe {
        core::arch::asm!(
            "mrs  {val}, s3_3_c2_c4_0",   // RNDRRS
            "cset {ok},  cc",
            val = out(reg) val,
            ok  = out(reg) ok,
            options(nomem, nostack),
        );
    }
    if ok != 0 && val != 0 {
        feed_health_monitor(val);
        return Some(val);
    }
    // SAFETY: as above.
    unsafe {
        core::arch::asm!(
            "mrs  {val}, s3_3_c2_c4_1",   // RNDR
            "cset {ok},  cc",
            val = out(reg) val,
            ok  = out(reg) ok,
            options(nomem, nostack),
        );
    }
    if ok != 0 && val != 0 {
        feed_health_monitor(val);
        return Some(val);
    }
    None
}

#[inline]
fn feed_health_monitor(val: u64) {
    for &byte in &val.to_le_bytes() {
        health::HEALTH_MONITOR.feed(byte);
    }
}

// ---------------------------------------------------------------------------
// Source gathering
// ---------------------------------------------------------------------------

fn gather_rndr(material: &mut [u8], len: &mut usize, words: usize) -> bool {
    let mut got = 0;
    for _ in 0..words {
        if *len + 8 > material.len() {
            break;
        }
        if let Some(v) = read_arm_trng() {
            material[*len..*len + 8].copy_from_slice(&v.to_le_bytes());
            *len += 8;
            got += 1;
        }
    }
    got == words
}

#[cfg(feature = "soc-rk3588")]
fn gather_rk3588_trng(material: &mut [u8], len: &mut usize, blocks: usize) -> bool {
    use crate::drivers::trng_rk3588 as trng;
    if !trng::enabled_by_build() {
        return false;
    }
    if !trng::is_ready() {
        let mut uart = crate::drivers::uart::Uart::new();
        // Breadcrumb BEFORE the first MMIO access: a bus hang right after
        // this line means the TRNG clock/firewall is not NS-accessible.
        uart.write_line("rng: probing rk3588 trng @0xfe378000");
        if let Err(e) = trng::probe() {
            uart.write(b"rng: rk3588 trng probe failed: ");
            uart.write(e.label().as_bytes());
            uart.write(b" 0x");
            uart.write_hex_u64(u64::from(e.value()));
            uart.write_line("");
            return false;
        }
    }
    let mut ok = true;
    for _ in 0..blocks {
        if *len + 32 > material.len() {
            ok = false;
            break;
        }
        let mut blk = [0u8; 32];
        match trng::read_block(&mut blk) {
            Ok(()) => {
                for &b in blk.iter() {
                    health::HEALTH_MONITOR.feed(b);
                }
                material[*len..*len + 32].copy_from_slice(&blk);
                *len += 32;
            }
            Err(trng::TrngError::StuckOutput) => {
                health::HEALTH_MONITOR.force_trip();
                ok = false;
            }
            Err(_) => ok = false,
        }
        blk.zeroize();
    }
    ok
}

#[cfg(not(feature = "soc-rk3588"))]
fn gather_rk3588_trng(_material: &mut [u8], _len: &mut usize, _blocks: usize) -> bool {
    false
}

fn gather_jitter() -> jitter::JitterOutcome {
    let mut work = JITTER_WORK.lock();
    jitter::collect(
        crate::arch::aarch64::counter_value,
        &mut work[..],
        jitter::JITTER_TOUCHES_PER_SAMPLE,
        jitter::JITTER_SAMPLES,
        &health::JITTER_HEALTH_MONITOR,
    )
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

/// XOR-free, uncredited top-up (legacy API): folds `seed` into the DRBG.
pub fn mix_entropy(seed: u64) {
    DRBG.lock().reseed(&seed.to_le_bytes());
}

/// Gather every available source, reseed the DRBG, classify.  Called
/// explicitly from kmain; safe to call again (reseeds).
pub fn init_entropy() -> EntropySource {
    let mut material = [0u8; 192];
    let mut len = 0usize;
    let rndr_ok = gather_rndr(&mut material, &mut len, 8);
    let trng_ok = gather_rk3588_trng(&mut material, &mut len, 2);
    let j = gather_jitter();
    material[len..len + 32].copy_from_slice(&j.seed);
    len += 32;
    let timer = crate::arch::aarch64::counter_value();
    material[len..len + 8].copy_from_slice(&timer.to_le_bytes());
    len += 8;
    let local: u64 = 0;
    let stack = core::ptr::addr_of!(local) as u64;
    material[len..len + 8].copy_from_slice(&stack.to_le_bytes());
    len += 8;

    let hw_healthy = health::HEALTH_MONITOR.is_ok();
    let source = policy::classify(rndr_ok && hw_healthy, trng_ok && hw_healthy, j.healthy);
    DRBG.lock().reseed(&material[..len]);
    material.zeroize();
    JITTER_OK.store(j.healthy, Ordering::Release);
    SOURCE.store(source as u8, Ordering::Release);
    INIT_DONE.store(true, Ordering::Release);
    source
}

fn reseed_from_hardware() {
    let mut material = [0u8; 64];
    let mut len = 0usize;
    let src = source();
    let mut gathered = false;
    if src.is_hardware() && health::HEALTH_MONITOR.is_ok() {
        if matches!(
            src,
            EntropySource::ArmRndr | EntropySource::ArmRndrAndRk3588Trng
        ) {
            gathered |= gather_rndr(&mut material, &mut len, 4);
        }
        if matches!(
            src,
            EntropySource::Rk3588Trng | EntropySource::ArmRndrAndRk3588Trng
        ) {
            gathered |= gather_rk3588_trng(&mut material, &mut len, 1);
        }
    }
    if gathered && health::HEALTH_MONITOR.is_ok() {
        DRBG.lock().reseed(&material[..len]);
        HW_RESEEDS.fetch_add(1, Ordering::Relaxed);
    } else {
        // Nothing creditable: fold the counter so the interval restarts
        // (keeps getrandom from re-trying every call).
        let t = crate::arch::aarch64::counter_value();
        DRBG.lock().reseed(&t.to_le_bytes());
    }
    material.zeroize();
}

#[track_caller]
fn note_pre_init_draw() {
    PRE_INIT_DRAWS.fetch_add(1, Ordering::Relaxed);
    // Allocation-free: may run before the heap exists.
    let loc = core::panic::Location::caller();
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write(b"rng: WARNING pre-init draw from ");
    uart.write(loc.file().as_bytes());
    uart.write(b":");
    uart.write_dec(loc.line());
    uart.write_line("");
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// Fill `buf` from the DRBG.  Infallible — for session/nonce material only;
/// long-term keys use `try_getrandom`.
#[track_caller]
pub fn getrandom(buf: &mut [u8]) {
    if !INIT_DONE.load(Ordering::Acquire) {
        note_pre_init_draw();
        let _ = init_entropy();
    }
    let reseed_due = DRBG.lock().needs_reseed();
    if reseed_due {
        reseed_from_hardware();
    }
    crate::kernel::cpufeatures::enable_dit();
    DRBG.lock().fill(buf);
    crate::kernel::cpufeatures::disable_dit();
}

/// Fill `buf` only if `require_healthy()` passes.  Never lazily initialises.
#[track_caller]
pub fn try_getrandom(buf: &mut [u8]) -> Result<(), RngError> {
    if !INIT_DONE.load(Ordering::Acquire) {
        note_pre_init_draw();
        return Err(RngError::NotSeeded);
    }
    require_healthy()?;
    getrandom(buf);
    Ok(())
}

// ---------------------------------------------------------------------------
// C-ENTROPY queries
// ---------------------------------------------------------------------------

pub fn source() -> EntropySource {
    EntropySource::from_u8(SOURCE.load(Ordering::Acquire))
}

pub fn entropy_ready() -> bool {
    INIT_DONE.load(Ordering::Acquire) && source() != EntropySource::None
}

pub fn health_ok() -> bool {
    health::HEALTH_MONITOR.is_ok()
}

/// `NEXUSAI_ENTROPY_GATE=warn` (build env) or an HVF build ⇒ `Warn`.
pub fn gate_mode() -> GateMode {
    policy::gate_mode(
        option_env!("NEXUSAI_ENTROPY_GATE"),
        cfg!(feature = "hvf-runtime"),
    )
}

/// Record the POST verdict; a failure is sticky (a later pass never clears it).
pub fn record_post_result(post: PostState) {
    if POST_STATE.load(Ordering::Acquire) == 2 {
        return;
    }
    match post {
        PostState::NotRun => POST_STATE.store(0, Ordering::Release),
        PostState::Pass => POST_STATE.store(1, Ordering::Release),
        PostState::Fail(id) => {
            *POST_FAIL_ID.lock() = id;
            POST_STATE.store(2, Ordering::Release);
        }
    }
}

pub fn post_state() -> PostState {
    match POST_STATE.load(Ordering::Acquire) {
        1 => PostState::Pass,
        2 => PostState::Fail(*POST_FAIL_ID.lock()),
        _ => PostState::NotRun,
    }
}

/// Run the crypto KATs with the kernel's own primitives and record the result.
pub fn run_post() -> Result<u8, &'static str> {
    let hooks = crate::kernel::crypto_kat::KatHooks {
        chacha20_block,
        sha256_accel: crate::kernel::cpufeatures::sha256,
        hmac_sha256_accel: crate::kernel::cpufeatures::hmac_sha256,
    };
    let r = crate::kernel::crypto_kat::run_all(&hooks).map_err(super::crypto_kat::KatId::name);
    record_post_result(match r {
        Ok(_) => PostState::Pass,
        Err(name) => PostState::Fail(name),
    });
    r
}

/// Gate for any key that outlives a session (C-ENTROPY).
pub fn require_healthy() -> Result<(), RngError> {
    if !INIT_DONE.load(Ordering::Acquire) {
        return Err(RngError::NotSeeded);
    }
    let hipaa = crate::kernel::security_config::CONFIG_MANAGER
        .config()
        .hipaa_mode;
    policy::long_term_key_policy(source(), health_ok(), post_state(), hipaa, gate_mode())
}

pub fn boot_gate_decision(hipaa_mode: bool) -> BootGateDecision {
    policy::boot_gate(source(), health_ok(), post_state(), hipaa_mode, gate_mode())
}

pub fn hipaa_entropy_failure() -> Option<&'static str> {
    policy::hipaa_entropy_failure(source(), health_ok(), post_state())
}

fn trng_version() -> Option<u32> {
    #[cfg(feature = "soc-rk3588")]
    {
        crate::drivers::trng_rk3588::version()
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        None
    }
}

pub fn status() -> RngStatus {
    RngStatus {
        source: source(),
        health_ok: health_ok(),
        jitter_ok: JITTER_OK.load(Ordering::Acquire),
        post: post_state(),
        gate: gate_mode(),
        pre_init_draws: PRE_INIT_DRAWS.load(Ordering::Relaxed),
        reseeds: DRBG.lock().reseeds(),
        hw_reseeds: HW_RESEEDS.load(Ordering::Relaxed),
        health_samples: health::HEALTH_MONITOR.total_samples(),
        trng_version: trng_version(),
    }
}

pub fn status_line() -> alloc::string::String {
    policy::status_line(&status())
}

/// Raw hardware bytes (≤ 32 per call recommended), bypassing the DRBG, for
/// the `rng raw` evidence capture.  Every byte also feeds the health monitor.
pub fn read_raw_hardware(out: &mut [u8]) -> Result<EntropySource, RngError> {
    let src = source();
    if !src.is_hardware() {
        return Err(RngError::NoHardwareSource);
    }
    let use_trng = matches!(
        src,
        EntropySource::Rk3588Trng | EntropySource::ArmRndrAndRk3588Trng
    );
    for chunk in out.chunks_mut(32) {
        let mut m = [0u8; 32];
        let mut len = 0usize;
        let ok = if use_trng {
            gather_rk3588_trng(&mut m, &mut len, 1)
        } else {
            gather_rndr(&mut m, &mut len, 4)
        };
        if !ok {
            m.zeroize();
            return Err(RngError::HardwareReadFailed);
        }
        chunk.copy_from_slice(&m[..chunk.len()]);
        m.zeroize();
    }
    if !health_ok() {
        return Err(RngError::HealthTripped);
    }
    Ok(if use_trng {
        EntropySource::Rk3588Trng
    } else {
        EntropySource::ArmRndr
    })
}

/// `rng selftest`: re-run the KATs, draw one hardware block, check health.
pub fn run_selftest() -> Result<(u8, EntropySource), &'static str> {
    let n = run_post()?;
    let src = source();
    if src.is_hardware() {
        let mut probe = [0u8; 32];
        let r = read_raw_hardware(&mut probe);
        probe.zeroize();
        r.map_err(RngError::as_str)?;
    }
    if !health_ok() {
        return Err(RngError::HealthTripped.as_str());
    }
    Ok((n, src))
}
