//! Multi-factor authentication — TOTP (UCF AC-002).
//!
//! Frameworks: SOC2 CC6.1 + CC6.7, ISO 27001 A.5.17 + A.8.5,
//!             HIPAA §164.312(a)(1) + §164.312(d), IEC 81001-5-1 §5.4.1,
//!             FDA premarket §VI.B, RFC 6238.
//!
//! ## Algorithm
//!
//! - RFC 6238 TOTP, with the underlying HMAC primitive upgraded from the
//!   spec's HMAC-SHA1 to **HMAC-SHA256** (SOC2/HIPAA-friendly hardening; the
//!   algorithm is otherwise unchanged: dynamic-truncate the HMAC output and
//!   reduce mod 10^digits). Authenticator enrollment URIs MUST therefore
//!   include `algorithm=SHA256` — Google Authenticator and most apps default
//!   to SHA1 and will produce wrong codes without that override.
//! - Default parameters (per RFC 6238 §4):
//!     - `step  = 30s`
//!     - `digits = 6`
//!     - `drift  = 1` (accept current ± one step on verify)
//!
//! ## Security properties
//!
//! - **Constant-time verify**: `verify_code` evaluates every candidate counter
//!   in the drift window without short-circuiting and folds the equality
//!   result in branch-free arithmetic (RFC 6238 §5.4 / RFC 4226 §7.2).
//! - **Replay protection**: callers pass an `&mut last_used_counter` that is
//!   advanced past the matched step on success.  Re-presenting the same code
//!   within the drift window is rejected.

use zeroize::Zeroize;

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto::{self, hmac_sha256};

/// Default TOTP step size in seconds (RFC 6238 §4 X = 30).
pub const DEFAULT_STEP_S: u64 = 30;

/// Default code length in decimal digits.
pub const DEFAULT_DIGITS: u8 = 6;

/// Default tolerated drift (± steps) on `verify_code`.
pub const DEFAULT_DRIFT: u8 = 1;

/// Zeroize-on-drop wrapper for a TOTP shared secret.
///
/// Plain `[u8; 32]` would linger in stack frames, registers, and any heap
/// buffer it was copied through.  This wrapper guarantees the bytes are
/// scrubbed when the secret leaves scope or its owning struct is dropped —
/// mirroring the `SecureVault` pattern in `security_config.rs`.
pub struct TotpSecret(pub [u8; 32]);

impl TotpSecret {
    /// Borrow the secret bytes (e.g. to pass to `verify_code`).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Zeroize for TotpSecret {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl Drop for TotpSecret {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Generate a fresh 32-byte TOTP secret through the fail-closed entropy
/// path (ENT, 2026-09-29): a TOTP secret lives for the whole enrolment, so
/// it is refused — and the refusal audited — unless `rng::require_healthy()`
/// passes.  The returned `TotpSecret` zeroes itself on drop.
pub fn generate_secret(user_id: u32) -> Result<TotpSecret, crate::kernel::rng::RngError> {
    let mut secret = [0u8; 32];
    if let Err(e) = crate::kernel::rng::try_getrandom(&mut secret) {
        audit_log(
            user_id,
            AuditAction::MfaEnroll,
            "mfa_secret",
            AuditResult::Failure,
            crypto::crc32(&user_id.to_le_bytes()),
        );
        return Err(e);
    }
    audit_log(
        user_id,
        AuditAction::MfaEnroll,
        "mfa_secret",
        AuditResult::Success,
        // Hash the secret-derivation salt (user_id), never the secret itself.
        crypto::crc32(&user_id.to_le_bytes()),
    );
    Ok(TotpSecret(secret))
}

/// Compute a TOTP code at `time_s` for the given `secret`, `step`, and `digits`.
///
/// `digits` is clamped to the inclusive range `1..=9`.  Steps of zero are
/// rejected by returning `0` — callers should always pass `step >= 1`.
pub fn generate_code(secret: &[u8], time_s: u64, step: u64, digits: u8) -> u32 {
    if step == 0 {
        return 0;
    }
    let counter = time_s / step;
    hotp_truncate_counter(secret, counter, digits)
}

/// Verify `code` against the TOTP derived from `secret` at `time_s`, with
/// replay protection.
///
/// `last_used_counter` is the counter value advanced on the most recent
/// successful verify for this enrolled secret; it must be persisted across
/// verifications (typically per-user).  Initial value is `0`.  On a match the
/// matched counter is written back; the next verify of the same code (or any
/// earlier counter inside the drift window) is rejected.
///
/// The implementation evaluates every candidate counter in the drift window —
/// no early-exit — and folds the equality check using branch-free arithmetic,
/// so timing does not reveal which step matched.
pub fn verify_code(
    user_id: u32,
    secret: &[u8],
    code: u32,
    time_s: u64,
    step: u64,
    digits: u8,
    drift: u8,
    last_used_counter: &mut u64,
) -> bool {
    if step == 0 {
        audit_log(
            user_id,
            AuditAction::MfaVerify,
            "mfa_verify",
            AuditResult::Failure,
            crypto::crc32(&user_id.to_le_bytes()),
        );
        return false;
    }
    let counter = time_s / step;
    let drift_i = i64::from(drift);

    let mut matched_mask: u32 = 0;
    let mut matched_c: u64 = 0;

    for d in -drift_i..=drift_i {
        let c = if d >= 0 {
            counter.saturating_add(d as u64)
        } else {
            counter.saturating_sub((-d) as u64)
        };
        let candidate = hotp_truncate_counter(secret, c, digits);

        // 1 iff `code == candidate`, in constant time.
        let eq = ct_eq_u32(code, candidate);
        // 1 iff `c > *last_used_counter`, in constant time (replay rejection
        // for any counter at or below the most-recently-accepted step).
        let not_replay = ct_gt_u64(c, *last_used_counter);
        let this_match = eq & not_replay;

        // Latch first match; on multi-match (impossible for HOTP except by
        // truncation collision) the lowest-`d` step wins.
        let take = this_match & (1u32 ^ matched_mask);
        matched_c = ct_select_u64(take, c, matched_c);
        matched_mask |= this_match;
    }

    // Branching on `matched_mask` only reveals "did MFA succeed", which the
    // caller already learns from the return value — not which step matched.
    let ok = matched_mask == 1;
    if ok {
        *last_used_counter = matched_c;
    }
    audit_log(
        user_id,
        AuditAction::MfaVerify,
        "mfa_verify",
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        crypto::crc32(&user_id.to_le_bytes()),
    );
    ok
}

// ---------------------------------------------------------------------------
// Internal HOTP truncation (RFC 4226 §5.3).
// ---------------------------------------------------------------------------

fn hotp_truncate_counter(secret: &[u8], counter: u64, digits: u8) -> u32 {
    let counter_bytes = counter.to_be_bytes();
    let mac = hmac_sha256(secret, &counter_bytes);
    // Dynamic truncation: take the low nibble of the last byte as offset.
    // SHA-256 is 32 bytes, so `offset ∈ 0..=15` and `offset+3 ≤ 18 < 32`.
    let offset = (mac[mac.len() - 1] & 0x0F) as usize;
    debug_assert!(offset + 3 < mac.len());
    let bin_code = ((u32::from(mac[offset]) & 0x7F) << 24)
        | (u32::from(mac[offset + 1]) << 16)
        | (u32::from(mac[offset + 2]) << 8)
        | u32::from(mac[offset + 3]);
    let modulus = pow10_clamped(digits);
    bin_code % modulus
}

/// 10^digits, clamped to `digits ∈ 1..=9` to prevent u32 overflow.
fn pow10_clamped(digits: u8) -> u32 {
    let d = if digits == 0 {
        1
    } else if digits > 9 {
        9
    } else {
        digits
    };
    let mut v = 1u32;
    for _ in 0..d {
        v *= 10;
    }
    v
}

// ---------------------------------------------------------------------------
// Constant-time helpers.
// ---------------------------------------------------------------------------

/// Returns 1 iff `a == b`, in constant time.
#[inline]
fn ct_eq_u32(a: u32, b: u32) -> u32 {
    let x = a ^ b;
    // (x | -x) has its MSB set iff x != 0; shift to bit 0.
    let neq = (x | x.wrapping_neg()) >> 31;
    neq ^ 1
}

/// Returns 1 iff `a > b`, in constant time.
#[inline]
fn ct_gt_u64(a: u64, b: u64) -> u32 {
    // a > b iff (b - a) borrows i.e. its sign bit is set.
    let diff = b.wrapping_sub(a);
    ((diff >> 63) & 1) as u32
}

/// Returns `if_one` if `mask == 1`, else `if_zero`, in constant time.
#[inline]
fn ct_select_u64(mask: u32, if_one: u64, if_zero: u64) -> u64 {
    debug_assert!(mask <= 1);
    let m = u64::from(mask).wrapping_neg(); // all-ones if mask==1, all-zeros if mask==0
    (if_one & m) | (if_zero & !m)
}

// ---------------------------------------------------------------------------
// Tests — host-runnable counterparts live in tests/kernel_unit_tests.rs.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totp_deterministic_at_fixed_time() {
        let secret = b"12345678901234567890";
        let a = generate_code(secret, 59, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let b = generate_code(secret, 59, DEFAULT_STEP_S, DEFAULT_DIGITS);
        assert_eq!(a, b);
    }

    #[test]
    fn totp_changes_with_step() {
        let secret = b"12345678901234567890";
        let a = generate_code(secret, 59, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let b = generate_code(secret, 1_111_111_109, DEFAULT_STEP_S, DEFAULT_DIGITS);
        assert_ne!(a, b);
    }

    #[test]
    fn totp_verify_within_drift() {
        let secret = b"12345678901234567890";
        let t = 59u64;
        let code = generate_code(secret, t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        // Same step → accepted regardless of drift.
        let mut last = 0u64;
        assert!(verify_code(
            1,
            secret,
            code,
            t,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            0,
            &mut last
        ));
        assert_eq!(last, t / DEFAULT_STEP_S);

        // Replay of the same code at the same time is rejected.
        let mut last2 = last;
        assert!(!verify_code(
            1,
            secret,
            code,
            t,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            1,
            &mut last2
        ));

        // One step ahead → drift=0 rejects, drift=1 accepts only if the new
        // counter is > last_used.
        let later = t + DEFAULT_STEP_S;
        let mut last3 = 0u64;
        assert!(!verify_code(
            1,
            secret,
            code,
            later,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            0,
            &mut last3
        ));
        let mut last4 = 0u64;
        assert!(verify_code(
            1,
            secret,
            code,
            later,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            1,
            &mut last4
        ));
    }

    #[test]
    fn totp_replay_within_drift_rejected() {
        let secret = b"12345678901234567890";
        let t = 59u64;
        let code = generate_code(secret, t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let mut last = 0u64;
        // First use accepted.
        assert!(verify_code(
            1,
            secret,
            code,
            t,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            1,
            &mut last
        ));
        // Same code, slightly later in the drift window — must NOT replay.
        let later = t + 5; // still inside step
        assert!(!verify_code(
            1,
            secret,
            code,
            later,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            1,
            &mut last
        ));
    }

    #[test]
    fn totp_six_digits_within_bound() {
        let secret = b"12345678901234567890";
        for t in [0u64, 30, 60, 1_111_111_109, 2_000_000_000] {
            let code = generate_code(secret, t, DEFAULT_STEP_S, DEFAULT_DIGITS);
            assert!(code < 1_000_000, "code {code} >= 10^6");
        }
    }
}
