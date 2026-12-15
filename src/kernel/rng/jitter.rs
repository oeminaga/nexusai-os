//! CPU-timing-jitter entropy collector — pure, host-mountable.
//!
//! SECONDARY source (gap review 2026-09-29 security-crypto-trust-05): its
//! output is hashed into the DRBG reseed but NEVER credited as hardware
//! entropy, so it can never satisfy the HIPAA gate on its own.  It exists so
//! (a) non-HIPAA / dev boots without a hardware source are not seeded from a
//! bare timer, and (b) hardware output is diversified with an independent
//! physical effect.  The clock is injected: the kernel passes
//! `arch::aarch64::counter_value` (CNTVCT — HVF-safe, 24 MHz on RK3588),
//! tests pass fakes.
//!
//! Each sample times `touches_per_sample` dependent read-modify-writes over
//! `work`; the low byte of every delta feeds an H = 1 SP 800-90B monitor
//! (`health::JITTER_HEALTH_MONITOR`), and all deltas are hashed with
//! SHA-256.  With the RK3588's 41.7 ns counter tick the default 4096
//! touches keep each delta in the tens-of-ticks range; if the board still
//! shows `jitter=fail` the collector simply contributes nothing creditable
//! (recorded in the board batch, not a boot failure).

use super::health::HealthMonitor;
use sha2::{Digest, Sha256};

/// Samples per collection (two full APT windows at W = 512).
pub const JITTER_SAMPLES: usize = 1024;
/// Dependent memory touches timed per sample.
pub const JITTER_TOUCHES_PER_SAMPLE: usize = 4096;
/// Minimum distinct delta low-bytes for a healthy verdict.
pub const JITTER_MIN_DISTINCT: u32 = 8;

/// Result of one collection.
pub struct JitterOutcome {
    /// SHA-256 over every delta (domain-separated).
    pub seed: [u8; 32],
    /// Monitor still Ok, samples > 0 and enough distinct deltas.
    pub healthy: bool,
    pub distinct_low_bytes: u32,
    pub min_delta: u64,
    pub max_delta: u64,
}

/// Collect `samples` timing deltas.  Resets `monitor` first: each
/// collection is an independent assessment.
pub fn collect(
    mut now: impl FnMut() -> u64,
    work: &mut [u8],
    touches_per_sample: usize,
    samples: usize,
    monitor: &HealthMonitor,
) -> JitterOutcome {
    monitor.reset();
    let mut h = Sha256::new();
    h.update(b"nexusai-rng-jitter-v1");
    let mut seen = [false; 256];
    let mut distinct = 0u32;
    let mut min_d = u64::MAX;
    let mut max_d = 0u64;
    let mut prev = 0u64;
    let len = work.len();
    for _ in 0..samples {
        let t0 = now();
        if len != 0 {
            let mut idx = (prev as usize).wrapping_mul(0x9E37) % len;
            for j in 0..touches_per_sample {
                let v = work[idx];
                work[idx] = v.wrapping_add(j as u8) ^ (prev as u8);
                idx = (idx + 64 + v as usize) % len;
            }
        }
        let t1 = now();
        let delta = t1.wrapping_sub(t0);
        let low = delta as u8;
        monitor.feed(low);
        if !seen[low as usize] {
            seen[low as usize] = true;
            distinct += 1;
        }
        min_d = min_d.min(delta);
        max_d = max_d.max(delta);
        h.update(delta.to_le_bytes());
        prev = delta;
    }
    core::hint::black_box(&*work);
    let d = h.finalize();
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&d);
    JitterOutcome {
        seed,
        healthy: samples > 0 && monitor.is_ok() && distinct >= JITTER_MIN_DISTINCT,
        distinct_low_bytes: distinct,
        min_delta: if samples == 0 { 0 } else { min_d },
        max_delta: max_d,
    }
}
