# PQC-3: TLS 1.3 Hybrid Key Agreement `X25519MLKEM768` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every in-kernel TLS 1.3 listener and the outbound client negotiate RFC 10024 `X25519MLKEM768` (NamedGroup 0x11EC) with every peer that offers it, keep classical X25519 for the rest, and fail closed on every malformed share.

**Architecture:** A new pure leaf module `src/kernel/tls_pqc.rs` owns the hybrid KEM arithmetic (ML-KEM-768 via the `ml-kem` crate's deterministic API with caller-supplied randomness, X25519 via `x25519-dalek`, the FIPS 203 §7.2 key check, the all-zero check, zeroization). A pure, strict key_share selector lands in `tls_hello_ext.rs` (host-tested + fuzzed). `tls.rs` (server) and `tls_client.rs` (client) call those two modules; both get 64-byte-capable key schedules; `grpc.rs` adopts record reassembly; the server fails closed on transmit overflow. Everything is behind the default-on Cargo feature `tls-pqc`; without it both sides behave exactly as today.

**Tech Stack:** Rust 1.95 `no_std` kernel; `ml-kem` 0.2.3 (RustCrypto, `deterministic` + `zeroize` features), `x25519-dalek` 2.0.1, `zeroize`; host tests via `#[path]` mounts in `tests/kernel_unit_tests.rs`, `tests/real_modules.rs`, `tests/tls_client_certverify.rs`; QEMU e2e via `tools/medical_test_env/run_e2e.sh` with host OpenSSL 3.6.2.

**Spec:** `docs/superpowers/specs/2026-10-10-tls-hybrid-x25519mlkem768-design.md`

## Global Constraints

- Wire format is normative (RFC 10024): client share = ek(1184) ‖ x25519 pk(32) = 1216; server share = ct(1088) ‖ x25519 pk(32) = 1120; secret = ML-KEM ss(32) ‖ X25519 ss(32) = 64 bytes, used verbatim as HKDF-Extract IKM.
- Alerts: malformed key_share structure → `decode_error` (50); wrong length for a known group, duplicate known group, failed FIPS 203 §7.2 check, X25519 all-zero output, server-selected group not offered → `illegal_parameter` (47); decapsulation failure → `internal_error` (80); no usable share → `handshake_failure` (40).
- `tls_pqc.rs` is a pure leaf: `alloc`/`core`, `ml_kem`, `x25519_dalek`, `zeroize` only; no `crate::` imports; all randomness supplied by the caller.
- Feature `tls-pqc = ["dep:ml-kem"]` in `default`; every hybrid code path is `#[cfg(feature = "tls-pqc")]`; `cargo check --locked --target aarch64-unknown-none --no-default-features` must stay green.
- No new session field on the server except `negotiated_group: u16` (must be `const`-initialisable; add to `empty_with_alpn` and `reset`).
- Comments cite the control/standard and date (`PQC-3 (2026-10-10)`), per AGENTS.md.
- Nothing is committed: the operator reviews the working tree. Each task's final step is "stage nothing; run the listed checks".
- `HANDBOOK.md` must not grow (on-device RAG budget, `handbook_tests::corpus_fits_index_with_headroom`).

## Review Focus

1. A client whose key_share lists 0x11EC with a 1216-byte key **after** its X25519 share must still get the hybrid (preference by group, not by order) — Task 3 `hybrid_preferred_regardless_of_order`.
2. A ClientHello whose hybrid share has the right length but an encapsulation key with a coefficient ≥ q must be refused with alert 47 **before** any ServerHello byte is queued — Task 5 `invalid_encapsulation_key_is_illegal_parameter_before_server_hello`.
3. A server answering our hybrid offer with a 0x11EC share of the wrong length, or with a group we never shared (P-256 without HRR), must produce a fatal alert and never derive keys — Task 7 `hybrid_server_share_wrong_length_is_illegal_parameter`, `server_selecting_unoffered_group_is_illegal_parameter`.
4. A ServerHello key_share extension shorter than 2 bytes must not panic the client (today it does, and a panic resets the device) — Task 7 `short_key_share_extension_does_not_panic`.
5. A server flight that cannot fit `tx_buf` must leave the session in `Error` with nothing on the wire, never a truncated ciphertext record — Task 4 `flight_that_overflows_tx_buf_fails_closed`.

---

### Task 1: Feature flag, dependency, and `tls_pqc::ek_check`

**Files:**
- Modify: `Cargo.toml` (features block near line 36; `[dependencies]` near line 341)
- Create: `src/kernel/tls_pqc.rs`
- Modify: `src/kernel/mod.rs` (add the module next to `pub mod tls_hello_ext;`)
- Test: `tests/kernel_unit_tests.rs` (new mount + `tls_pqc_tests` module appended at the end of the file)

**Interfaces:**
- Produces: `tls_pqc::{NAMED_GROUP_X25519MLKEM768: u16, EK_LEN, CT_LEN, CLIENT_SHARE_LEN, SERVER_SHARE_LEN, SECRET_LEN, PqcError, ek_check(&[u8; 1184]) -> bool}`.

- [ ] **Step 1: Add the feature and the optional dependency**

In `Cargo.toml`, directly after the `ssh-pqc = ["sunset/mlkem"]` line:

```toml
# PQC-3 (2026-10-10): TLS 1.3 hybrid key agreement X25519MLKEM768 (RFC 10024,
# NamedGroup 0x11EC) on every in-kernel listener and the outbound client.
# Pulls `ml-kem` in as a DIRECT dependency (the vendored sunset already uses
# the same crate for SSH, so Cargo.lock does not change).  The kernel uses
# the crate's `deterministic` API with coins drawn from kernel::rng — the
# randomized API does exactly that internally — so no rand_core adapter is
# needed and host tests are repeatable.  Default-on; build without it to
# fall back to classical X25519 only (kill switch).  Evidence:
# `make test-medical-e2e` (OpenSSL 3.6 forcing -groups X25519MLKEM768), host
# tests in tests/{kernel_unit_tests,real_modules,tls_client_certverify}.rs.
# UCF CR-007, risk R-035.
tls-pqc = ["dep:ml-kem"]
```

Add `"tls-pqc"` to the `default = [...]` list after `"ssh-pqc"`.

In `[dependencies]`, after the `sunset = ...` line:

```toml
# PQC-3: ML-KEM-768 (FIPS 203) for the TLS hybrid group; see feature `tls-pqc`.
ml-kem = { version = "0.2", default-features = false, features = ["zeroize", "deterministic"], optional = true }
```

- [ ] **Step 2: Register the module**

In `src/kernel/mod.rs`, next to `pub mod tls_hello_ext;`:

```rust
/// PQC-3 (2026-10-10): hybrid X25519MLKEM768 key agreement (RFC 10024).
#[cfg(feature = "tls-pqc")]
pub mod tls_pqc;
```

- [ ] **Step 3: Write the failing tests**

Append to `tests/kernel_unit_tests.rs`:

```rust
// ── tls_pqc — PQC-3 (2026-10-10): RFC 10024 X25519MLKEM768 hybrid KEM ──────
#[allow(dead_code)]
#[path = "../src/kernel/tls_pqc.rs"]
mod kernel_tls_pqc;

mod tls_pqc_tests {
    use super::kernel_tls_pqc::*;

    /// A valid encapsulation key: generated from fixed coins.
    fn sample_ek() -> [u8; EK_LEN] {
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        *kem.ek_bytes()
    }

    #[test]
    fn ek_check_accepts_a_generated_key() {
        assert!(ek_check(&sample_ek()));
    }

    #[test]
    fn ek_check_rejects_a_coefficient_at_or_above_q() {
        // FIPS 203 §7.2: every 12-bit coefficient of t̂ must be < q = 3329.
        // Bytes 0..3 encode coefficients c0 = b0 | (b1 & 0x0F) << 8 and
        // c1 = (b1 >> 4) | b2 << 4.  Force c0 = 3329 (0xD01).
        let mut ek = sample_ek();
        ek[0] = 0x01;
        ek[1] = (ek[1] & 0xF0) | 0x0D;
        assert!(!ek_check(&ek));
        // All-0xFF: every coefficient is 4095 ≥ q.
        assert!(!ek_check(&[0xFF; EK_LEN]));
    }
}
```

- [ ] **Step 4: Run the test to verify it fails**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_pqc_tests`
Expected: compile error "file not found for module `kernel_tls_pqc`" (the module does not exist yet).

- [ ] **Step 5: Write the module with `ek_check` and the shared types**

Create `src/kernel/tls_pqc.rs`:

```rust
//! PQC-3 (2026-10-10): RFC 10024 hybrid key agreement `X25519MLKEM768` for
//! the in-kernel TLS 1.3 server (`tls.rs`) and client (`tls_client.rs`).
//!
//! Pure leaf: `alloc`, `ml-kem`, `x25519-dalek`, `zeroize` only, so both
//! host test crates mount it and every byte of randomness is supplied by
//! the caller (the kernel passes `rng::getrandom` output; tests pass fixed
//! coins).  The `ml-kem` crate's randomized API draws `d`, `z`, `m` from its
//! RNG and then calls the same deterministic routines used here, so the
//! security argument is unchanged (FIPS 203 Alg. 19/20 with DRBG coins).
//!
//! Wire layout (RFC 10024 §3.1, normative, ML-KEM part FIRST):
//!   client share = ek (1184) ‖ X25519 pk (32)      = 1216 bytes
//!   server share = ct (1088) ‖ X25519 pk (32)      = 1120 bytes
//!   shared secret = ML-KEM ss (32) ‖ X25519 ss (32) =   64 bytes (HKDF IKM)
//!
//! Controls: NIST IR 8547 (hybrid exempt from the 2035 disallowance),
//! CNSA 2.0, CRYPTO_MODULE_STATEMENT.md §8 phase 3, UCF CR-007, risk R-035.

#![allow(dead_code)]

use core::fmt;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, DecapsulationKey, EncapsulationKey};
use ml_kem::{EncapsulateDeterministic, EncodedSizeUser, KemCore, MlKem768, MlKem768Params, B32};
use zeroize::{Zeroize, Zeroizing};

/// RFC 10024 NamedGroup value for X25519MLKEM768.
pub const NAMED_GROUP_X25519MLKEM768: u16 = 0x11EC;
/// ML-KEM-768 encapsulation key (FIPS 203 Table 3).
pub const EK_LEN: usize = 1184;
/// ML-KEM-768 ciphertext.
pub const CT_LEN: usize = 1088;
pub const X25519_LEN: usize = 32;
pub const CLIENT_SHARE_LEN: usize = EK_LEN + X25519_LEN;
pub const SERVER_SHARE_LEN: usize = CT_LEN + X25519_LEN;
pub const SECRET_LEN: usize = 64;

/// TLS alert descriptions (RFC 8446 §6.2) the errors map to.
pub const ALERT_ILLEGAL_PARAMETER: u8 = 47;
pub const ALERT_INTERNAL_ERROR: u8 = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqcError {
    /// A share is not exactly the length RFC 10024 fixes for the group.
    BadLength,
    /// FIPS 203 §7.2 encapsulation key check failed (coefficient ≥ q).
    InvalidEncapsulationKey,
    /// RFC 8446 §7.4.2 / RFC 10024 §3.1: X25519 produced the all-zero output.
    NonContributory,
    /// ML-KEM decapsulation reported an error.
    DecapsulationFailed,
}

impl PqcError {
    /// RFC 10024 §3.1: length/validation failures are `illegal_parameter`;
    /// any other decapsulation failure is `internal_error`.
    pub fn alert(&self) -> u8 {
        match self {
            PqcError::BadLength | PqcError::InvalidEncapsulationKey | PqcError::NonContributory => {
                ALERT_ILLEGAL_PARAMETER
            }
            PqcError::DecapsulationFailed => ALERT_INTERNAL_ERROR,
        }
    }
}

impl fmt::Display for PqcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PqcError::BadLength => "bad-share-length",
            PqcError::InvalidEncapsulationKey => "invalid-encapsulation-key",
            PqcError::NonContributory => "x25519-non-contributory",
            PqcError::DecapsulationFailed => "decapsulation-failed",
        })
    }
}

type Ek = EncapsulationKey<MlKem768Params>;
type Dk = DecapsulationKey<MlKem768Params>;

/// FIPS 203 §7.2 "encapsulation key check": `ByteEncode12(ByteDecode12(ek)) == ek`
/// on the t̂ part (the ρ seed is unconstrained).  `ml-kem` 0.2.3's
/// `from_bytes` cannot fail and reduces every coefficient mod q, so a
/// re-encode-and-compare is exactly the standard's test.
pub fn ek_check(ek: &[u8; EK_LEN]) -> bool {
    let parsed = Ek::from_bytes(&Array::from(*ek));
    let reencoded = parsed.as_bytes();
    reencoded.as_slice() == &ek[..]
}
```

(`ClientKem` is added in Task 2; the test's `sample_ek` will not compile until then, so for this step temporarily use a known-good key: replace `sample_ek()` in the test with the Task 2 generator **after** Task 2. For the RED/GREEN of this task, use the all-`0xFF` rejection assertion only.)

Simplest sequencing: in this task's test module keep only `ek_check_rejects_a_coefficient_at_or_above_q` with the `[0xFF; EK_LEN]` assertion and a second assertion that a key of all zeros passes (`assert!(ek_check(&[0u8; EK_LEN]))` — every coefficient 0 < q). Add `ek_check_accepts_a_generated_key` in Task 2.

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_pqc_tests`
Expected: `test result: ok. 1 passed`

- [ ] **Step 7: Bare-metal and no-default checks**

Run: `cargo check --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features && git diff --stat Cargo.lock`
Expected: both `Finished`; `Cargo.lock` unchanged (ml-kem 0.2.3 is already resolved via `ssh-pqc`).

---

### Task 2: `tls_pqc` server encapsulation and client decapsulation

**Files:**
- Modify: `src/kernel/tls_pqc.rs`
- Test: `tests/kernel_unit_tests.rs` (`tls_pqc_tests`)

**Interfaces:**
- Produces:
  - `pub fn client_share(ek: &[u8; EK_LEN], x_pub: &[u8; 32]) -> [u8; CLIENT_SHARE_LEN]`
  - `pub struct ClientKem` with `generate(d: &[u8; 32], z: &[u8; 32]) -> ClientKem`, `ek_bytes(&self) -> &[u8; EK_LEN]`, `finish(self, server_share: &[u8], x_secret: &[u8; 32]) -> Result<Zeroizing<[u8; SECRET_LEN]>, PqcError>`
  - `pub struct ServerResponse { pub share: [u8; SERVER_SHARE_LEN], pub secret: Zeroizing<[u8; SECRET_LEN]> }`
  - `pub fn server_respond(client_share: &[u8], m: &[u8; 32], x_secret: &[u8; 32]) -> Result<ServerResponse, PqcError>`
  - `pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32]`

- [ ] **Step 1: Write the failing tests**

Append inside `mod tls_pqc_tests`:

```rust
    fn x25519_pub(secret: &[u8; 32]) -> [u8; 32] {
        x25519_public(secret)
    }

    #[test]
    fn ek_check_accepts_a_generated_key() {
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        assert!(ek_check(kem.ek_bytes()));
    }

    #[test]
    fn hybrid_round_trip_agrees_and_puts_mlkem_first() {
        let client_x = [0x33; 32];
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let share = client_share(kem.ek_bytes(), &x25519_pub(&client_x));
        assert_eq!(share.len(), CLIENT_SHARE_LEN);
        assert_eq!(&share[..EK_LEN], &kem.ek_bytes()[..]);

        let server_x = [0x44; 32];
        let resp = server_respond(&share, &[0x55; 32], &server_x).expect("valid share");
        assert_eq!(resp.share.len(), SERVER_SHARE_LEN);
        assert_eq!(&resp.share[CT_LEN..], &x25519_pub(&server_x)[..]);

        let client_secret = kem.finish(&resp.share, &client_x).expect("valid response");
        assert_eq!(&client_secret[..], &resp.secret[..]);
        // The X25519 half (bytes 32..64) is plain X25519 of the two shares.
        let sk = x25519_dalek::StaticSecret::from(client_x);
        let pk = x25519_dalek::PublicKey::from(x25519_pub(&server_x));
        assert_eq!(&client_secret[32..], sk.diffie_hellman(&pk).as_bytes());
        // The ML-KEM half differs from the X25519 half (sanity: it is not a copy).
        assert_ne!(&client_secret[..32], &client_secret[32..]);
    }

    #[test]
    fn wrong_share_lengths_are_bad_length() {
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let share = client_share(kem.ek_bytes(), &x25519_pub(&[0x33; 32]));
        assert_eq!(server_respond(&share[..CLIENT_SHARE_LEN - 1], &[0x55; 32], &[0x44; 32]).unwrap_err(), PqcError::BadLength);
        let resp = server_respond(&share, &[0x55; 32], &[0x44; 32]).unwrap();
        let kem2 = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        assert_eq!(kem2.finish(&resp.share[..SERVER_SHARE_LEN - 1], &[0x33; 32]).unwrap_err(), PqcError::BadLength);
        assert_eq!(PqcError::BadLength.alert(), 47);
        assert_eq!(PqcError::DecapsulationFailed.alert(), 80);
    }

    #[test]
    fn invalid_encapsulation_key_in_share_is_rejected() {
        let mut share = [0u8; CLIENT_SHARE_LEN];
        share[..EK_LEN].copy_from_slice(&[0xFF; EK_LEN]);
        share[EK_LEN..].copy_from_slice(&x25519_pub(&[0x33; 32]));
        assert_eq!(server_respond(&share, &[0x55; 32], &[0x44; 32]).unwrap_err(), PqcError::InvalidEncapsulationKey);
    }

    #[test]
    fn all_zero_x25519_peer_is_non_contributory() {
        // A client X25519 public key of all zeros (a low-order point) makes
        // the X25519 output all zeros: RFC 8446 §7.4.2 says abort.
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let share = client_share(kem.ek_bytes(), &[0u8; 32]);
        assert_eq!(server_respond(&share, &[0x55; 32], &[0x44; 32]).unwrap_err(), PqcError::NonContributory);
        // Same on the client side.
        let mut resp = server_respond(&client_share(kem.ek_bytes(), &x25519_pub(&[0x33; 32])), &[0x55; 32], &[0x44; 32]).unwrap();
        resp.share[CT_LEN..].copy_from_slice(&[0u8; 32]);
        assert_eq!(kem.finish(&resp.share, &[0x33; 32]).unwrap_err(), PqcError::NonContributory);
    }

    #[test]
    fn tampered_ciphertext_yields_a_different_secret() {
        // FIPS 203 implicit rejection: decapsulation "succeeds" with an
        // unrelated secret, so the handshake fails at Finished, not here.
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let share = client_share(kem.ek_bytes(), &x25519_pub(&[0x33; 32]));
        let mut resp = server_respond(&share, &[0x55; 32], &[0x44; 32]).unwrap();
        resp.share[7] ^= 0x80;
        let secret = kem.finish(&resp.share, &[0x33; 32]).expect("implicit rejection, no error");
        assert_ne!(&secret[..32], &resp.secret[..32]);
        assert_eq!(&secret[32..], &resp.secret[32..], "X25519 half unaffected");
    }
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_pqc_tests`
Expected: compile errors: `ClientKem`, `client_share`, `server_respond`, `x25519_public` not found.

- [ ] **Step 3: Implement**

Append to `src/kernel/tls_pqc.rs`:

```rust
/// X25519 public key for a 32-byte secret (`x25519-dalek` clamps).
pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    let sk = x25519_dalek::StaticSecret::from(*secret);
    *x25519_dalek::PublicKey::from(&sk).as_bytes()
}

/// X25519 with the RFC 8446 §7.4.2 all-zero check (RFC 10024 §3.1 makes it
/// mandatory for the hybrid group).
fn x25519_contributory(secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], PqcError> {
    let sk = x25519_dalek::StaticSecret::from(*secret);
    let pk = x25519_dalek::PublicKey::from(*peer);
    let ss = sk.diffie_hellman(&pk);
    if !ss.was_contributory() {
        return Err(PqcError::NonContributory);
    }
    Ok(*ss.as_bytes())
}

/// Client key_exchange value: ek ‖ X25519 pk.
pub fn client_share(ek: &[u8; EK_LEN], x_pub: &[u8; 32]) -> [u8; CLIENT_SHARE_LEN] {
    let mut out = [0u8; CLIENT_SHARE_LEN];
    out[..EK_LEN].copy_from_slice(ek);
    out[EK_LEN..].copy_from_slice(x_pub);
    out
}

/// Server side of one handshake.
pub struct ServerResponse {
    /// ct ‖ X25519 pk — the ServerHello key_exchange value.
    pub share: [u8; SERVER_SHARE_LEN],
    /// ML-KEM ss ‖ X25519 ss — the HKDF-Extract IKM.
    pub secret: Zeroizing<[u8; SECRET_LEN]>,
}

/// Validate the client's share (length, FIPS 203 §7.2), encapsulate with
/// coins `m`, run X25519 with the server's ephemeral `x_secret`, and build
/// the ServerHello share plus the 64-byte secret.  Nothing is written to a
/// transcript here; the caller decides on failure before any ServerHello
/// byte exists.
pub fn server_respond(
    client_share: &[u8],
    m: &[u8; 32],
    x_secret: &[u8; 32],
) -> Result<ServerResponse, PqcError> {
    if client_share.len() != CLIENT_SHARE_LEN {
        return Err(PqcError::BadLength);
    }
    let mut ek = [0u8; EK_LEN];
    ek.copy_from_slice(&client_share[..EK_LEN]);
    let mut peer_x = [0u8; X25519_LEN];
    peer_x.copy_from_slice(&client_share[EK_LEN..]);
    if !ek_check(&ek) {
        return Err(PqcError::InvalidEncapsulationKey);
    }
    let parsed = Ek::from_bytes(&Array::from(ek));
    let (ct, ss_pq) = parsed
        .encapsulate_deterministic(&B32::from(*m))
        .map_err(|_| PqcError::DecapsulationFailed)?;
    let ss_x = x25519_contributory(x_secret, &peer_x)?;

    let mut share = [0u8; SERVER_SHARE_LEN];
    share[..CT_LEN].copy_from_slice(ct.as_slice());
    share[CT_LEN..].copy_from_slice(&x25519_public(x_secret));
    let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
    secret[..32].copy_from_slice(ss_pq.as_slice());
    secret[32..].copy_from_slice(&ss_x);
    Ok(ServerResponse { share, secret })
}

/// Client side of one handshake: holds the ML-KEM decapsulation key between
/// ClientHello and ServerHello.  The X25519 secret stays in the caller
/// (`tls_client.rs` already owns it) and is passed to `finish`.
pub struct ClientKem {
    dk: Dk,
    ek: [u8; EK_LEN],
}

impl ClientKem {
    /// FIPS 203 Alg. 19 with caller-supplied coins `d`, `z` (32 bytes each,
    /// from the kernel DRBG; fixed in tests).
    pub fn generate(d: &[u8; 32], z: &[u8; 32]) -> Self {
        let (dk, ek) = MlKem768::generate_deterministic(&B32::from(*d), &B32::from(*z));
        let mut ek_bytes = [0u8; EK_LEN];
        ek_bytes.copy_from_slice(ek.as_bytes().as_slice());
        Self { dk, ek: ek_bytes }
    }

    pub fn ek_bytes(&self) -> &[u8; EK_LEN] {
        &self.ek
    }

    /// Validate the server share length (RFC 10024 §3.1 → illegal_parameter),
    /// decapsulate, X25519 with the all-zero check, return ML-KEM ss ‖ X25519 ss.
    pub fn finish(
        self,
        server_share: &[u8],
        x_secret: &[u8; 32],
    ) -> Result<Zeroizing<[u8; SECRET_LEN]>, PqcError> {
        if server_share.len() != SERVER_SHARE_LEN {
            return Err(PqcError::BadLength);
        }
        let ct: &ml_kem::Ciphertext<MlKem768> = server_share[..CT_LEN]
            .try_into()
            .map_err(|_| PqcError::BadLength)?;
        let ss_pq = self
            .dk
            .decapsulate(ct)
            .map_err(|_| PqcError::DecapsulationFailed)?;
        let mut peer_x = [0u8; X25519_LEN];
        peer_x.copy_from_slice(&server_share[CT_LEN..]);
        let ss_x = x25519_contributory(x_secret, &peer_x)?;
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        secret[..32].copy_from_slice(ss_pq.as_slice());
        secret[32..].copy_from_slice(&ss_x);
        Ok(secret)
    }
}

impl Drop for ClientKem {
    fn drop(&mut self) {
        // `dk` zeroizes itself (ml-kem `zeroize` feature); the encapsulation
        // key is public but clear it anyway so a reused stack slot carries
        // nothing identifying.
        self.ek.zeroize();
    }
}
```

If `ml_kem::Ciphertext<MlKem768>` does not coerce from `&[u8]` with `try_into`, use `let ct = Array::<u8, ml_kem::array::typenum::U1088>::try_from(&server_share[..CT_LEN])` — check `third_party/sunset/src/kex.rs:1018-1021` for the idiom that compiles with this crate version and copy it.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_pqc_tests`
Expected: `test result: ok. 7 passed`

- [ ] **Step 5: Bare-metal check**

Run: `cargo check --target aarch64-unknown-none`
Expected: `Finished` (module compiles for `no_std`; `try_into` on slices needs `core::convert::TryInto`, in the 2021 prelude).

---

### Task 3: `tls_hello_ext::select_key_share` (strict, preference by group) + fuzz

**Files:**
- Modify: `src/kernel/tls_hello_ext.rs` (add after `offers_sig_scheme`)
- Modify: `fuzz/fuzz_targets/tls_hello_ext.rs`
- Test: `tests/kernel_unit_tests.rs` (`tls_hello_ext_tests`)

**Interfaces:**
- Produces: `pub const EXT_KEY_SHARE: u16 = 0x0033; pub const GROUP_X25519: u16 = 0x001D; pub const GROUP_X25519MLKEM768: u16 = 0x11EC; pub const X25519_SHARE_LEN: usize = 32; pub const X25519MLKEM768_SHARE_LEN: usize = 1216;`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct KeyShareSel<'a> { pub group: u16, pub key: &'a [u8] }`
- `HelloExtError` gains `BadShareLength` and `DuplicateGroup` (both → alert 47).
- `pub fn select_key_share(body: &[u8], prefer_hybrid: bool) -> Result<Option<KeyShareSel<'_>>, HelloExtError>` — with `prefer_hybrid == false` (the `tls-pqc`-off build) a hybrid entry is still length-checked but never selected.

- [ ] **Step 1: Write the failing tests**

Append inside `mod tls_hello_ext_tests` in `tests/kernel_unit_tests.rs`:

```rust
    fn share(group: u16, key: &[u8]) -> Vec<u8> {
        let mut v = group.to_be_bytes().to_vec();
        v.extend_from_slice(&(key.len() as u16).to_be_bytes());
        v.extend_from_slice(key);
        v
    }

    fn key_share_body(entries: &[Vec<u8>]) -> Vec<u8> {
        let list: Vec<u8> = entries.concat();
        with_len16(&list)
    }

    #[test]
    fn hybrid_preferred_regardless_of_order() {
        let x = vec![0xAA; 32];
        let h = vec![0xBB; 1216];
        for body in [
            key_share_body(&[share(0x001D, &x), share(0x11EC, &h)]),
            key_share_body(&[share(0x11EC, &h), share(0x001D, &x)]),
            key_share_body(&[share(0x2A2A, &[0]), share(0x0017, &[4u8; 65]), share(0x001D, &x), share(0x11EC, &h)]),
        ] {
            let sel = select_key_share(&body, true).unwrap().expect("usable share");
            assert_eq!(sel.group, GROUP_X25519MLKEM768);
            assert_eq!(sel.key.len(), 1216);
            // Feature off: the hybrid entry is checked but X25519 wins.
            let classical = select_key_share(&body, false).unwrap().expect("x25519 share");
            assert_eq!(classical.group, GROUP_X25519);
        }
    }

    #[test]
    fn x25519_only_and_unknown_groups() {
        let x = vec![0xAA; 32];
        let sel = select_key_share(&key_share_body(&[share(0x2A2A, &[0]), share(0x001D, &x)]), true)
            .unwrap()
            .unwrap();
        assert_eq!(sel.group, GROUP_X25519);
        assert_eq!(sel.key, &x[..]);
        // Only P-256 and GREASE: nothing usable, but well-formed.
        assert_eq!(
            select_key_share(&key_share_body(&[share(0x0017, &[4u8; 65]), share(0x2A2A, &[0])]), true).unwrap(),
            None
        );
        assert_eq!(select_key_share(&key_share_body(&[]), true).unwrap(), None);
    }

    #[test]
    fn wrong_length_for_known_group_is_bad_share_length() {
        assert_eq!(
            select_key_share(&key_share_body(&[share(0x11EC, &[0u8; 1215])]), true).unwrap_err(),
            HelloExtError::BadShareLength
        );
        assert_eq!(
            select_key_share(&key_share_body(&[share(0x001D, &[0u8; 31])]), true).unwrap_err(),
            HelloExtError::BadShareLength
        );
    }

    #[test]
    fn duplicate_known_group_is_rejected() {
        let x = vec![0xAA; 32];
        assert_eq!(
            select_key_share(&key_share_body(&[share(0x001D, &x), share(0x001D, &x)]), true).unwrap_err(),
            HelloExtError::DuplicateGroup
        );
    }

    #[test]
    fn key_share_structure_must_tile_exactly() {
        let x = vec![0xAA; 32];
        let mut body = key_share_body(&[share(0x001D, &x)]);
        // list length claims one byte more than present
        body[1] = body[1].wrapping_add(1);
        assert_eq!(select_key_share(&body, true).unwrap_err(), HelloExtError::Truncated);
        let mut body = key_share_body(&[share(0x001D, &x)]);
        body.push(0x00); // trailing garbage after the list
        assert_eq!(select_key_share(&body, true).unwrap_err(), HelloExtError::Malformed);
        // entry overruns the list
        let mut body = key_share_body(&[share(0x001D, &x)]);
        body[5] = 0xFF;
        assert_eq!(select_key_share(&body, true).unwrap_err(), HelloExtError::Truncated);
        assert_eq!(select_key_share(&[0x00], true).unwrap_err(), HelloExtError::Truncated);
    }
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_hello_ext_tests`
Expected: compile errors (`select_key_share`, `GROUP_X25519MLKEM768`, `HelloExtError::BadShareLength` not found).

- [ ] **Step 3: Implement**

In `src/kernel/tls_hello_ext.rs`, after `pub const EXT_ALPN: u16 = 0x0010;`:

```rust
/// RFC 8446 §4.2.8 key_share.
pub const EXT_KEY_SHARE: u16 = 0x0033;
pub const GROUP_X25519: u16 = 0x001D;
/// RFC 10024 X25519MLKEM768 (PQC-3, 2026-10-10).
pub const GROUP_X25519MLKEM768: u16 = 0x11EC;
pub const X25519_SHARE_LEN: usize = 32;
pub const X25519MLKEM768_SHARE_LEN: usize = 1216;
```

Extend the error enum:

```rust
pub enum HelloExtError {
    Truncated,
    Duplicate,
    Malformed,
    /// RFC 7301 §3.2: ALPN configured but no overlap → alert 120.
    NoApplicationProtocol,
    /// RFC 8446 §4.2.8: a share for a known group has the wrong length → alert 47.
    BadShareLength,
    /// RFC 8446 §4.2.8: "Clients MUST NOT offer multiple KeyShareEntry values
    /// for the same group" → alert 47.
    DuplicateGroup,
}
```

After `offers_sig_scheme`:

```rust
/// One usable KeyShareEntry of the ClientHello key_share extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyShareSel<'a> {
    pub group: u16,
    pub key: &'a [u8],
}

/// Select the server's key-exchange group from the client's key_share
/// extension body (`client_shares<0..2^16-1>`).  PQC-3 (2026-10-10):
/// prefers X25519MLKEM768 (RFC 10024) whenever the client sent a share for
/// it, else X25519; order in the client list does not matter.  Unknown
/// groups (GREASE, P-256, future) are skipped.  Structure is checked
/// strictly: the vector must tile the body exactly (`Truncated` /
/// `Malformed` → decode_error), a known group with the wrong key length is
/// `BadShareLength` and a repeated known group is `DuplicateGroup` (both →
/// illegal_parameter).  `Ok(None)` = well-formed but nothing we can use
/// (→ handshake_failure, unchanged behaviour).
pub fn select_key_share(body: &[u8], prefer_hybrid: bool) -> Result<Option<KeyShareSel<'_>>, HelloExtError> {
    let list_len = be16(body, 0).ok_or(HelloExtError::Truncated)?;
    let list_end = 2usize.checked_add(list_len).ok_or(HelloExtError::Truncated)?;
    if list_end > body.len() {
        return Err(HelloExtError::Truncated);
    }
    if list_end != body.len() {
        return Err(HelloExtError::Malformed);
    }
    let mut p = 2usize;
    let mut hybrid: Option<&[u8]> = None;
    let mut x25519: Option<&[u8]> = None;
    while p < list_end {
        let group = be16(body, p).ok_or(HelloExtError::Truncated)? as u16;
        let key_len = be16(body, p + 2).ok_or(HelloExtError::Truncated)?;
        let start = p + 4;
        let end = start.checked_add(key_len).ok_or(HelloExtError::Truncated)?;
        if end > list_end {
            return Err(HelloExtError::Truncated);
        }
        let key = &body[start..end];
        match group {
            GROUP_X25519MLKEM768 => {
                if key.len() != X25519MLKEM768_SHARE_LEN {
                    return Err(HelloExtError::BadShareLength);
                }
                if hybrid.is_some() {
                    return Err(HelloExtError::DuplicateGroup);
                }
                hybrid = Some(key);
            }
            GROUP_X25519 => {
                if key.len() != X25519_SHARE_LEN {
                    return Err(HelloExtError::BadShareLength);
                }
                if x25519.is_some() {
                    return Err(HelloExtError::DuplicateGroup);
                }
                x25519 = Some(key);
            }
            _ => {}
        }
        p = end;
    }
    let hybrid = if prefer_hybrid { hybrid } else { None };
    Ok(hybrid
        .map(|key| KeyShareSel { group: GROUP_X25519MLKEM768, key })
        .or_else(|| x25519.map(|key| KeyShareSel { group: GROUP_X25519, key })))
}
```

In `fuzz/fuzz_targets/tls_hello_ext.rs`, inside the `fuzz_target!` closure, add:

```rust
    let _ = tls_hello_ext::select_key_share(data, true);
    let _ = tls_hello_ext::select_key_share(data, false);
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests tls_hello_ext_tests`
Expected: all `tls_hello_ext_tests` pass (11 existing + 5 new).

- [ ] **Step 5: Fuzz crate still builds**

Run: `cd fuzz && cargo check 2>&1 | tail -3`
Expected: `Finished` (or, if `cargo-fuzz`'s nightly toolchain is not installed locally, note the skip in the task report — CI's `fuzz-nightly.yml` covers it).

---

### Task 4: Server fails closed on transmit overflow

**Files:**
- Modify: `src/kernel/tls.rs` (`send_record` ~1897, `send_encrypted_handshake` ~1914, `send_alert` ~1922, `send_app_data` ~1940, the `WaitFinished` assignment at the end of `handle_client_hello` ~1235)
- Test: `tests/real_modules.rs` (device_identity stub + new `tls_server_handshake_tests` module)

**Interfaces:**
- Consumes: nothing new.
- Produces: `tests/real_modules.rs` test-side helpers reused by Task 5: `ClientHelloBuilder` (`fn client_hello(shares: &[(u16, &[u8])], sig_algs: &[u8]) -> Vec<u8>`), `fn parse_records(tx: &[u8]) -> Vec<(u8, Vec<u8>)>`, a `device_identity` stub with a real Ed25519 key and a settable served-cert length.

- [ ] **Step 1: Give the real_modules `device_identity` stub a real identity**

Replace the stub in `tests/real_modules.rs` (`pub mod device_identity { ... }` inside `mod kernel`, lines ~140-151) with:

```rust
    /// KEYS device identity stand-in: a FIXED Ed25519 identity so tls.rs
    /// gets past its fail-closed identity check (tls.rs KEYS-5) and the
    /// server handshake can be driven on the host (PQC-3, 2026-10-10).  The
    /// served certificate is opaque bytes of a test-settable length — the
    /// server only embeds it; the overflow test uses a 2.7 KB one.
    pub mod device_identity {
        use ed25519_dalek::{Signer, SigningKey};
        use std::sync::atomic::{AtomicUsize, Ordering};
        pub const SEED: [u8; 32] = [0x77; 32];
        pub static SERVED_CERT_LEN: AtomicUsize = AtomicUsize::new(254);
        pub fn scheme() -> Option<[u8; 2]> {
            Some([0x08, 0x07])
        }
        pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
            let cert = alloc::vec![0x30u8; SERVED_CERT_LEN.load(Ordering::Relaxed)];
            Some(f(&cert))
        }
        pub fn sign_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], alloc::vec::Vec<u8>)> {
            let sig = SigningKey::from_bytes(&SEED).sign(transcript);
            Some(([0x08, 0x07], sig.to_bytes().to_vec()))
        }
    }
```

Check that the existing `tls_pin_real_tests` still pass after this (they never handshake).

- [ ] **Step 2: Write the failing test**

Append to `tests/real_modules.rs`:

```rust
// ── TLS server handshake on the host (PQC-3, 2026-10-10) ───────────────────
mod tls_server_handshake_tests {
    use super::kernel::tls::{TlsSession, TlsState};
    use super::kernel::device_identity::SERVED_CERT_LEN;
    use std::sync::atomic::Ordering;
    use std::vec::Vec;

    /// Minimal TLS 1.3 ClientHello handshake message (no record header):
    /// one cipher suite (0x1303), supported_versions {0x0304},
    /// signature_algorithms `sig_algs`, key_share `shares` (group, key).
    pub fn client_hello(shares: &[(u16, &[u8])], sig_algs: &[u8]) -> Vec<u8> {
        let mut exts = Vec::new();
        let mut push_ext = |t: u16, data: &[u8]| {
            exts.extend_from_slice(&t.to_be_bytes());
            exts.extend_from_slice(&(data.len() as u16).to_be_bytes());
            exts.extend_from_slice(data);
        };
        push_ext(0x002B, &[0x02, 0x03, 0x04]);
        let mut sa = (sig_algs.len() as u16).to_be_bytes().to_vec();
        sa.extend_from_slice(sig_algs);
        push_ext(0x000D, &sa);
        let mut list = Vec::new();
        for (g, k) in shares {
            list.extend_from_slice(&g.to_be_bytes());
            list.extend_from_slice(&(k.len() as u16).to_be_bytes());
            list.extend_from_slice(k);
        }
        let mut ks = (list.len() as u16).to_be_bytes().to_vec();
        ks.extend_from_slice(&list);
        push_ext(0x0033, &ks);

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]);
        body.extend_from_slice(&[0x42; 32]); // client random
        body.push(0); // no session id
        body.extend_from_slice(&[0x00, 0x02, 0x13, 0x03]);
        body.extend_from_slice(&[0x01, 0x00]);
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);
        let mut hs = vec![0x01, (body.len() >> 16) as u8, (body.len() >> 8) as u8, body.len() as u8];
        hs.extend_from_slice(&body);
        hs
    }

    pub fn record(content_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut r = vec![content_type, 0x03, 0x03];
        r.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        r.extend_from_slice(payload);
        r
    }

    /// Split the session's queued output into (content_type, payload) records.
    pub fn parse_records(tx: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        let mut p = 0;
        while p + 5 <= tx.len() {
            let len = u16::from_be_bytes([tx[p + 3], tx[p + 4]]) as usize;
            assert!(p + 5 + len <= tx.len(), "truncated record in tx_buf");
            out.push((tx[p], tx[p + 5..p + 5 + len].to_vec()));
            p += 5 + len;
        }
        assert_eq!(p, tx.len(), "tx_buf must contain whole records only");
        out
    }

    #[test]
    fn flight_that_overflows_tx_buf_fails_closed() {
        // 2.7 KB served certificate: ServerHello + EE + CertReq + Certificate
        // (> 2.7 KB encrypted) no longer fits the 4 KiB tx_buf.  Before
        // PQC-3 the Certificate record was silently truncated mid-ciphertext.
        SERVED_CERT_LEN.store(2700, Ordering::Relaxed);
        let mut s = TlsSession::empty();
        let hello = client_hello(&[(0x001D, &[0x09; 32])], &[0x08, 0x07]);
        s.feed_data(&record(0x16, &hello));
        SERVED_CERT_LEN.store(254, Ordering::Relaxed);
        assert_eq!(s.state, TlsState::Error);
        // Whatever was queued before the overflow is whole records only.
        let _ = parse_records(&s.tx_buf[..s.tx_len]);
        assert!(s.tx_len <= 4096);
    }
}
```

(The X25519 share `[0x09; 32]` is an arbitrary non-low-order point; `x25519-dalek` clamps the server scalar, and `was_contributory()` is true for it.)

- [ ] **Step 3: Run the test to verify it fails**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test real_modules tls_server_handshake_tests`
Expected: FAIL — `assert_eq!(s.state, TlsState::Error)` fails (state is `WaitFinished`) or `parse_records` panics on a truncated record. Either failure proves the current silent truncation.

- [ ] **Step 4: Implement fail-closed queueing**

In `src/kernel/tls.rs` replace `send_record` and `send_encrypted_handshake` (~1897-1920) with:

```rust
    /// Queue one complete record or none.  PQC-3 (2026-10-10): the previous
    /// code dropped a plaintext record silently and TRUNCATED an encrypted
    /// one (after consuming a write sequence number), which put a partial
    /// ciphertext record on the wire.  A flight that does not fit the 4 KiB
    /// queue now fails the session closed; listeners tear `Error` down.
    fn queue_record_bytes(&mut self, record: &[u8]) -> bool {
        let space = self.tx_buf.len() - self.tx_len;
        if record.len() > space {
            self.state = TlsState::Error;
            return false;
        }
        self.tx_buf[self.tx_len..self.tx_len + record.len()].copy_from_slice(record);
        self.tx_len += record.len();
        true
    }

    fn send_record(&mut self, content_type: u8, data: &[u8]) {
        let total = 5 + data.len();
        if total > self.tx_buf.len() - self.tx_len {
            self.state = TlsState::Error;
            return;
        }
        let len = data.len() as u16;
        self.tx_buf[self.tx_len] = content_type;
        self.tx_buf[self.tx_len + 1] = 0x03;
        self.tx_buf[self.tx_len + 2] = 0x03;
        self.tx_buf[self.tx_len + 3] = (len >> 8) as u8;
        self.tx_buf[self.tx_len + 4] = (len & 0xFF) as u8;
        self.tx_buf[self.tx_len + 5..self.tx_len + 5 + data.len()].copy_from_slice(data);
        self.tx_len += total;
    }

    fn send_encrypted_handshake(&mut self, hs_msg: &[u8]) {
        if self.state == TlsState::Error {
            return;
        }
        let record = self.encrypt_record(TLS_HANDSHAKE, hs_msg);
        let _ = self.queue_record_bytes(&record);
    }
```

In `send_alert`, replace the manual copy in the encrypted branch with `let _ = self.queue_record_bytes(&record);`. In `send_app_data`, replace the manual copy with:

```rust
        let record = self.encrypt_record(TLS_APPLICATION_DATA, data);
        let _ = self.queue_record_bytes(&record);
```

At the end of `handle_client_hello`, replace `self.state = TlsState::WaitFinished;` with:

```rust
        if self.state == TlsState::Error {
            // A queued-flight overflow (queue_record_bytes) already failed
            // the session; do not resurrect it into WaitFinished.
            return;
        }
        self.state = TlsState::WaitFinished;
```

Also make `send_server_certificate` / `send_certificate_verify` / `send_finished` no-ops when `self.state == TlsState::Error` at entry if they call `encrypt_record` directly (grep `encrypt_record(` in tls.rs; every call site outside `queue_record_bytes` users must go through `send_encrypted_handshake` or check the state first).

- [ ] **Step 5: Run the test to verify it passes**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test real_modules`
Expected: `flight_that_overflows_tx_buf_fails_closed` passes; the pin-manifest test still passes.

- [ ] **Step 6: Bare-metal check**

Run: `cargo check --target aarch64-unknown-none`
Expected: `Finished`.

---

### Task 5: Server negotiates `X25519MLKEM768`

**Files:**
- Modify: `src/kernel/tls.rs` (key_share walk ~1013-1053 and the `found_key_share` check ~1083-1086; keygen/ServerHello ~1132-1209; `derive_handshake_keys` ~1268; struct field + `empty_with_alpn` + `reset` ~659-812; accessors ~1957)
- Modify: `tests/real_modules.rs` (mount `tls_pqc`; tests)

**Interfaces:**
- Consumes: `tls_hello_ext::{select_key_share, KeyShareSel, GROUP_X25519MLKEM768, GROUP_X25519, HelloExtError}` (Task 3); `tls_pqc::{server_respond, ServerResponse, PqcError, SECRET_LEN}` (Task 2).
- Produces: `TlsSession::negotiated_group(&self) -> Option<u16>`; `#[doc(hidden)] pub fn test_handshake_traffic_keys(&self) -> ([u8; 32], [u8; 32])` (server write key, client write key); `derive_handshake_keys(&mut self, shared_secret: &[u8])`.

- [ ] **Step 1: Mount `tls_pqc` in `tests/real_modules.rs`**

Next to the `kernel_tls_hello_ext` mount:

```rust
#[path = "../src/kernel/tls_pqc.rs"]
mod kernel_tls_pqc;
```

and inside `mod kernel`:

```rust
    pub mod tls_pqc {
        pub use super::super::kernel_tls_pqc::*;
    }
```

- [ ] **Step 2: Write the failing tests**

Append inside `mod tls_server_handshake_tests`:

```rust
    use super::kernel::tls_pqc::{client_share, x25519_public, ClientKem, CT_LEN, SERVER_SHARE_LEN};
    use super::kernel::ssh_crypto::hkdf_extract;
    use super::kernel::tls_hello_ext::hkdf_expand_label;
    use sha2::{Digest, Sha256};

    /// Parse the server's first plaintext record (ServerHello) → (group, key, hs_msg).
    fn server_hello_key_share(tx: &[u8]) -> (u16, Vec<u8>, Vec<u8>) {
        let recs = parse_records(tx);
        let (ct, sh) = &recs[0];
        assert_eq!(*ct, 0x16, "first record is handshake");
        assert_eq!(sh[0], 0x02, "ServerHello");
        // 4 hdr + 2 ver + 32 random + 1 sid_len + sid + 2 suite + 1 comp + 2 ext_len
        let sid_len = sh[4 + 2 + 32] as usize;
        let mut p = 4 + 2 + 32 + 1 + sid_len + 2 + 1;
        let ext_len = u16::from_be_bytes([sh[p], sh[p + 1]]) as usize;
        p += 2;
        let end = p + ext_len;
        while p < end {
            let t = u16::from_be_bytes([sh[p], sh[p + 1]]);
            let l = u16::from_be_bytes([sh[p + 2], sh[p + 3]]) as usize;
            if t == 0x0033 {
                let g = u16::from_be_bytes([sh[p + 4], sh[p + 5]]);
                let kl = u16::from_be_bytes([sh[p + 6], sh[p + 7]]) as usize;
                assert_eq!(kl, l - 4);
                return (g, sh[p + 8..p + 8 + kl].to_vec(), sh.clone());
            }
            p += 4 + l;
        }
        panic!("no key_share in ServerHello");
    }

    /// RFC 8446 §7.1 server handshake traffic KEY from the IKM and transcript.
    fn expected_server_hs_key(ikm: &[u8], client_hello: &[u8], server_hello: &[u8]) -> [u8; 32] {
        let early = hkdf_extract(&[], &[0u8; 32]);
        let empty_hash = Sha256::digest([]);
        let derived = hkdf_expand_label(&early, b"derived", &empty_hash, 32);
        let mut d = [0u8; 32];
        d.copy_from_slice(&derived[..32]);
        let hs = hkdf_extract(&d, ikm);
        let th = Sha256::digest([client_hello, server_hello].concat());
        let s_hs = hkdf_expand_label(&hs, b"s hs traffic", &th, 32);
        let mut s = [0u8; 32];
        s.copy_from_slice(&s_hs[..32]);
        let key = hkdf_expand_label(&s, b"key", &[], 32);
        let mut k = [0u8; 32];
        k.copy_from_slice(&key[..32]);
        k
    }

    #[test]
    fn hybrid_share_is_selected_and_keys_derive_from_the_64_byte_secret() {
        let client_x = [0x0A; 32];
        let kem = ClientKem::generate(&[0x11; 32], &[0x22; 32]);
        let hybrid = client_share(kem.ek_bytes(), &x25519_public(&client_x));
        // X25519 first in the list: preference must still pick the hybrid.
        let hello = client_hello(&[(0x001D, &x25519_public(&client_x)), (0x11EC, &hybrid)], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::WaitFinished);
        assert_eq!(s.negotiated_group(), Some(0x11EC));
        let (group, share, sh_msg) = server_hello_key_share(&s.tx_buf[..s.tx_len]);
        assert_eq!(group, 0x11EC);
        assert_eq!(share.len(), SERVER_SHARE_LEN);
        let secret = kem.finish(&share, &client_x).expect("server share decapsulates");
        let (server_write_key, _) = s.test_handshake_traffic_keys();
        assert_eq!(server_write_key, expected_server_hs_key(&secret[..], &hello, &sh_msg));
        let _ = CT_LEN;
    }

    #[test]
    fn x25519_only_client_still_negotiates_x25519() {
        let client_x = [0x0B; 32];
        let hello = client_hello(&[(0x001D, &x25519_public(&client_x))], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::WaitFinished);
        assert_eq!(s.negotiated_group(), Some(0x001D));
        let (group, share, sh_msg) = server_hello_key_share(&s.tx_buf[..s.tx_len]);
        assert_eq!(group, 0x001D);
        assert_eq!(share.len(), 32);
        let sk = x25519_dalek::StaticSecret::from(client_x);
        let mut pk = [0u8; 32];
        pk.copy_from_slice(&share);
        let ss = sk.diffie_hellman(&x25519_dalek::PublicKey::from(pk));
        let (server_write_key, _) = s.test_handshake_traffic_keys();
        assert_eq!(server_write_key, expected_server_hs_key(ss.as_bytes(), &hello, &sh_msg));
    }

    #[test]
    fn invalid_encapsulation_key_is_illegal_parameter_before_server_hello() {
        let mut bad = [0u8; 1216];
        bad[..1184].copy_from_slice(&[0xFF; 1184]);
        bad[1184..].copy_from_slice(&x25519_public(&[0x0C; 32]));
        let hello = client_hello(&[(0x11EC, &bad), (0x001D, &x25519_public(&[0x0C; 32]))], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs.len(), 1, "exactly one record: the alert");
        assert_eq!(recs[0].0, 0x15, "alert record");
        assert_eq!(recs[0].1, vec![2, 47], "fatal illegal_parameter");
    }

    #[test]
    fn all_zero_x25519_share_is_illegal_parameter() {
        let hello = client_hello(&[(0x001D, &[0u8; 32])], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs[0].1, vec![2, 47]);
    }

    #[test]
    fn wrong_length_hybrid_share_is_illegal_parameter() {
        let hello = client_hello(&[(0x11EC, &[0x01; 1215])], &[0x08, 0x07]);
        let mut s = TlsSession::empty();
        s.feed_data(&record(0x16, &hello));
        assert_eq!(s.state, TlsState::Error);
        let recs = parse_records(&s.tx_buf[..s.tx_len]);
        assert_eq!(recs[0].1, vec![2, 47]);
    }
```

`sha2` is a package dependency, so `use sha2::{Digest, Sha256}` resolves in the test crate. `hkdf_expand_label` in `tls_hello_ext.rs` returns a `Vec<u8>` (check its signature at `tls_hello_ext.rs:205`; adapt the `.copy_from_slice(&x[..32])` lines if it returns a fixed array).

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test real_modules tls_server_handshake_tests`
Expected: compile errors (`negotiated_group`, `test_handshake_traffic_keys` missing). After adding only those two accessors as stubs the hybrid test must FAIL on `assert_eq!(s.negotiated_group(), Some(0x11EC))` because the server still selects X25519.

- [ ] **Step 4: Implement the server side**

(a) Struct: add `negotiated_group: u16,` after `negotiated_alpn`, initialise `negotiated_group: 0,` in `empty_with_alpn`, add `self.negotiated_group = 0;` in `reset`. Accessors next to `negotiated_alpn()`:

```rust
    /// NamedGroup selected in ServerHello (PQC-3): 0x11EC X25519MLKEM768 or
    /// 0x001D X25519; `None` before ServerHello.
    pub fn negotiated_group(&self) -> Option<u16> {
        (self.negotiated_group != 0).then_some(self.negotiated_group)
    }

    /// Host-test hook (tests/real_modules.rs): (server write key, client write key)
    /// of the handshake traffic keys, to pin the key schedule to the RFC 10024
    /// 64-byte IKM.
    #[doc(hidden)]
    pub fn test_handshake_traffic_keys(&self) -> ([u8; 32], [u8; 32]) {
        (self.keys.write_key, self.keys.read_key)
    }
```

(b) Replace the key_share arm of the extension loop (`if ext_type == 0x0033 { ... }`, lines ~1026-1053) with:

```rust
            if ext_type == 0x0033 {
                // PQC-3 (2026-10-10): strict selection in tls_hello_ext —
                // prefers X25519MLKEM768 (RFC 10024) over X25519 whatever the
                // client's order (OpenSSL 3.5+ sends the hybrid first; the
                // 2026-09-12 fix that walked all shares is now the selector).
                match crate::kernel::tls_hello_ext::select_key_share(
                    &fragment[pos..pos + ext_len],
                    cfg!(feature = "tls-pqc"),
                ) {
                    Ok(Some(sel)) => {
                        selected_share = Some(sel);
                        found_key_share = true;
                    }
                    Ok(None) => {}
                    Err(crate::kernel::tls_hello_ext::HelloExtError::BadShareLength)
                    | Err(crate::kernel::tls_hello_ext::HelloExtError::DuplicateGroup) => {
                        self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                        return;
                    }
                    Err(_) => {
                        self.send_alert(2, ALERT_DECODE_ERROR);
                        return;
                    }
                }
            }
```

and change the locals above the loop from `let mut client_x25519_pub = [0u8; 32];` to `let mut selected_share: Option<crate::kernel::tls_hello_ext::KeyShareSel<'_>> = None;` (keep `found_key_share`). After the `if !found_key_share { ... }` check add `let selected = selected_share.expect("found_key_share implies a selection");` — or restructure as `let Some(selected) = selected_share else { self.send_alert(2, ALERT_HANDSHAKE_FAILURE); return; };` and drop `found_key_share`.

(c) Replace the keygen + DH block (from `// Generate ephemeral server X25519 keypair` to `let shared_secret = server_secret.diffie_hellman(&client_public);`) with:

```rust
        // Ephemeral server secrets from the FEAT_RNG-backed CSPRNG (forward
        // secrecy depends on this; never a PRNG).  PQC-3 (2026-10-10): for
        // X25519MLKEM768 the ML-KEM coins `m` come from the same DRBG and the
        // whole KEM runs in tls_pqc before any ServerHello byte exists, so a
        // bad share is refused with illegal_parameter and nothing leaks.
        use zeroize::Zeroize;
        let mut server_secret_bytes = [0u8; 32];
        crate::kernel::rng::getrandom(&mut server_secret_bytes);
        let mut ikm = zeroize::Zeroizing::new([0u8; 64]);
        let ikm_len: usize;
        let mut server_share: Vec<u8> = Vec::new();
        let group_bytes: [u8; 2];
        match selected.group {
            #[cfg(feature = "tls-pqc")]
            crate::kernel::tls_hello_ext::GROUP_X25519MLKEM768 => {
                let mut m = [0u8; 32];
                crate::kernel::rng::getrandom(&mut m);
                let resp = crate::kernel::tls_pqc::server_respond(selected.key, &m, &server_secret_bytes);
                m.zeroize();
                server_secret_bytes.zeroize();
                match resp {
                    Ok(r) => {
                        server_share.extend_from_slice(&r.share);
                        ikm[..64].copy_from_slice(&r.secret[..]);
                        ikm_len = 64;
                        group_bytes = crate::kernel::tls_hello_ext::GROUP_X25519MLKEM768.to_be_bytes();
                    }
                    Err(e) => {
                        self.send_alert(2, e.alert());
                        return;
                    }
                }
            }
            _ => {
                let server_secret = x25519_dalek::StaticSecret::from(server_secret_bytes);
                server_secret_bytes.zeroize();
                let server_public = x25519_dalek::PublicKey::from(&server_secret);
                let mut client_pub = [0u8; 32];
                client_pub.copy_from_slice(selected.key);
                let shared_secret = server_secret.diffie_hellman(&x25519_dalek::PublicKey::from(client_pub));
                // RFC 8446 §7.4.2: abort on the all-zero X25519 output.
                if !shared_secret.was_contributory() {
                    self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                    return;
                }
                server_share.extend_from_slice(server_public.as_bytes());
                ikm[..32].copy_from_slice(shared_secret.as_bytes());
                ikm_len = 32;
                group_bytes = NAMED_GROUP_X25519;
            }
        }
        self.negotiated_group = u16::from_be_bytes(group_bytes);
```

(With `tls-pqc` off `select_key_share(.., false)` never returns the hybrid group, so the `_` arm is the only reachable one.)

(d) ServerHello key_share build: replace the five `ext.extend_from_slice` lines for key_share with:

```rust
        ext.extend_from_slice(&[0x00, 0x33]); // type
        let ks_len = (2 + 2 + server_share.len()) as u16; // group + key_len + key
        ext.extend_from_slice(&ks_len.to_be_bytes());
        ext.extend_from_slice(&group_bytes);
        ext.extend_from_slice(&(server_share.len() as u16).to_be_bytes());
        ext.extend_from_slice(&server_share);
```

(e) Replace `self.derive_handshake_keys(shared_secret.as_bytes());` with `self.derive_handshake_keys(&ikm[..ikm_len]);` and change the signature to `fn derive_handshake_keys(&mut self, shared_secret: &[u8])` (the body already passes a slice to `hkdf_extract`).

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test real_modules`
Expected: all `tls_server_handshake_tests` and the pin test pass.

- [ ] **Step 6: Build gates**

Run: `cargo check --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features && cargo clippy --target aarch64-unknown-none --bins -- -D clippy::correctness`
Expected: all green.

---

### Task 6: gRPC listener reassembles records

**Files:**
- Modify: `src/kernel/grpc.rs` (~733-738 pop loop; `process_tls_data` ~751-760)

**Interfaces:**
- Consumes: `TlsSession::feed_data(&[u8])` (existing).

- [ ] **Step 1: Replace the single pop with a draining feed loop**

```rust
        // Read TCP data → feed to TLS.  PQC-3 (2026-10-10): feed_data
        // reassembles records across pops and polls like the other four
        // listeners (https.rs:548-558); the old single 2 KiB pop +
        // process_record loop discarded a trailing partial record, so a
        // ~1.5 KB hybrid ClientHello (OpenSSL 3.5+, every browser) split
        // across two segments never completed on port 50051.
        let mut got_any = false;
        while g.server.conns[ci].rx_available() > 0 {
            let mut tcp_rx = [0u8; 512];
            let n = g.server.conns[ci].rx_pop(&mut tcp_rx);
            if n == 0 {
                break;
            }
            got_any = true;
            g.conns[gi].tls.feed_data(&tcp_rx[..n]);
        }
        if got_any {
            g.conns[gi].idle_polls = 0;
            process_tls_state(g, gi);
        }
```

Rename `process_tls_data(g, gi, data)` to `process_tls_state(g, gi)` and delete its `while offset < data.len() { ... process_record ... }` loop, keeping the state-transition match that follows. (If `rx_available()` is not a method on `g.server.conns[ci]`'s type, use the same call https.rs makes at line 550 on its `tcp_conn`.)

- [ ] **Step 2: Build**

Run: `cargo check --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features`
Expected: `Finished`. (No host test can mount grpc.rs; Task 8's 50051 probe is the evidence.)

---

### Task 7: Client offers and completes `X25519MLKEM768`

**Files:**
- Modify: `src/kernel/tls_client.rs` (constants ~103; struct ~314-324; `new()` ~384-395; `refresh_client_key_share` ~519-564; `process_server_hello` key_share arm ~949-992 and secret match ~1055-1094; Finished zeroize block ~1694-1699; audit label ~1711-1712; `derive_handshake_keys` ~1745-1776; `derive_app_keys` ~1783; builders ~1917-1926 and ~1977-1993; test hooks ~2108)
- Modify: `tests/tls_client_certverify.rs` (mount `tls_pqc` into `mod kernel`; update `client_hello_browser_blend_profile`; new tests)

**Interfaces:**
- Consumes: `tls_pqc::{ClientKem, client_share, x25519_public, server_respond, PqcError, CLIENT_SHARE_LEN, SERVER_SHARE_LEN, EK_LEN}`.
- Produces: `TlsClientSession::test_negotiated_group(&self) -> [u8; 2]`.

- [ ] **Step 1: Mount `tls_pqc` in the client test crate**

In `tests/tls_client_certverify.rs` after the `mod ech { ... }` re-export inside `mod kernel`:

```rust
    // PQC-3: the real hybrid KEM core.
    pub mod tls_pqc {
        pub use crate::tls_pqc_real::*;
    }
```

and at top level next to the `hpke_real` mount:

```rust
#[path = "../src/kernel/tls_pqc.rs"]
mod tls_pqc_real;
```

- [ ] **Step 2: Write the failing tests**

Update `client_hello_browser_blend_profile`: replace

```rust
    assert_eq!(&sg[4..8], &[0x00, 0x1D, 0x00, 0x17]);
```
with
```rust
    // PQC-3: X25519MLKEM768 (RFC 10024) first, then x25519 + P-256.
    assert_eq!(&sg[4..10], &[0x11, 0xEC, 0x00, 0x1D, 0x00, 0x17]);
```
and replace the key_share assertions (`assert_eq!(&ks[7..9], &[0x00, 0x1D]);`) with:

```rust
    // key_share: GREASE dummy, then the 1216-byte hybrid share, then X25519.
    let list_len = u16::from_be_bytes([ks[0], ks[1]]) as usize;
    assert_eq!(list_len + 2, ks.len());
    assert_eq!(&ks[7..9], &[0x11, 0xEC]);
    assert_eq!(u16::from_be_bytes([ks[9], ks[10]]), 1216);
    let x_at = 11 + 1216;
    assert_eq!(&ks[x_at..x_at + 2], &[0x00, 0x1D]);
    assert_eq!(u16::from_be_bytes([ks[x_at + 2], ks[x_at + 3]]), 32);
    assert_eq!(ks.len(), x_at + 4 + 32);
```

Append new tests:

```rust
// ── PQC-3 (2026-10-10): X25519MLKEM768 ServerHello handling ────────────────

/// Extract (hybrid share, x25519 share) from the client's ClientHello.
fn client_shares(hs: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (_, exts) = parse_client_hello(hs);
    let ks = &exts.iter().find(|(t, _)| *t == 0x0033).unwrap().1;
    let hybrid = ks[11..11 + 1216].to_vec();
    let x_at = 11 + 1216 + 4;
    (hybrid, ks[x_at..x_at + 32].to_vec())
}

fn server_hello(session_id: &[u8; 32], key_share_ext: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x5A; 32]);
    body.push(32);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&[0x13, 0x03]);
    body.push(0);
    let mut exts = Vec::new();
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x02, 0x03, 0x04]);
    exts.extend_from_slice(&[0x00, 0x33]);
    exts.extend_from_slice(&(key_share_ext.len() as u16).to_be_bytes());
    exts.extend_from_slice(key_share_ext);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    let mut hs = vec![0x02, (body.len() >> 16) as u8, (body.len() >> 8) as u8, body.len() as u8];
    hs.extend_from_slice(&body);
    let mut rec = vec![0x16, 0x03, 0x03];
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

fn key_share_ext(group: [u8; 2], key: &[u8]) -> Vec<u8> {
    let mut v = group.to_vec();
    v.extend_from_slice(&(key.len() as u16).to_be_bytes());
    v.extend_from_slice(key);
    v
}

fn started_session() -> (TlsClientSession, Vec<u8>, Vec<u8>, [u8; 32]) {
    let mut s = TlsClientSession::new();
    s.set_server_name(b"example.com");
    s.start_handshake();
    let tx = s.drain_tx();
    let hs = tx[5..].to_vec();
    let (hybrid, x) = client_shares(&hs);
    // legacy_session_id = bytes 4+2+32+1 .. +32 of the handshake message
    let mut sid = [0u8; 32];
    sid.copy_from_slice(&hs[39..71]);
    (s, hybrid, x, sid)
}

#[test]
fn hybrid_server_hello_advances_to_encrypted_handshake() {
    let (mut s, hybrid, _x, sid) = started_session();
    let resp = kernel::tls_pqc::server_respond(&hybrid, &[0x55; 32], &[0x44; 32]).expect("client share valid");
    s.feed(&server_hello(&sid, &key_share_ext([0x11, 0xEC], &resp.share)));
    assert_eq!(s.test_state(), TlsClientState::WaitEncryptedHandshake);
    assert_eq!(s.test_negotiated_group(), [0x11, 0xEC]);
    assert!(s.drain_tx().is_empty(), "no alert");
}

#[test]
fn hybrid_server_share_wrong_length_is_illegal_parameter() {
    let (mut s, hybrid, _x, sid) = started_session();
    let resp = kernel::tls_pqc::server_respond(&hybrid, &[0x55; 32], &[0x44; 32]).unwrap();
    s.feed(&server_hello(&sid, &key_share_ext([0x11, 0xEC], &resp.share[..1119])));
    assert_eq!(s.test_state(), TlsClientState::Error);
    let tx = s.drain_tx();
    assert_eq!(&tx[..5], &[0x15, 0x03, 0x03, 0x00, 0x02]);
    assert_eq!(&tx[5..7], &[2, 47]);
}

#[test]
fn server_selecting_unoffered_group_is_illegal_parameter() {
    // P-256 answer without a HelloRetryRequest: we never sent a P-256 share.
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(&sid, &key_share_ext([0x00, 0x17], &[0x04; 65])));
    assert_eq!(s.test_state(), TlsClientState::Error);
    let tx = s.drain_tx();
    assert_eq!(&tx[5..7], &[2, 47]);
}

#[test]
fn classical_x25519_server_hello_still_works() {
    let (mut s, _hybrid, x, sid) = started_session();
    let _ = x;
    s.feed(&server_hello(&sid, &key_share_ext([0x00, 0x1D], &kernel::tls_pqc::x25519_public(&[0x44; 32]))));
    assert_eq!(s.test_state(), TlsClientState::WaitEncryptedHandshake);
    assert_eq!(s.test_negotiated_group(), [0x00, 0x1D]);
}

#[test]
fn all_zero_x25519_server_share_is_illegal_parameter() {
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(&sid, &key_share_ext([0x00, 0x1D], &[0u8; 32])));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(&s.drain_tx()[5..7], &[2, 47]);
}

#[test]
fn short_key_share_extension_does_not_panic() {
    // Pre-PQC-3 the parser indexed ext_data[0..2] unconditionally: a 1-byte
    // key_share extension from a MITM panicked the kernel (→ device reset).
    let (mut s, _hybrid, _x, sid) = started_session();
    s.feed(&server_hello(&sid, &[0x11]));
    assert_eq!(s.test_state(), TlsClientState::Error);
    assert_eq!(&s.drain_tx()[5..7], &[2, 50], "decode_error");
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test tls_client_certverify`
Expected: `client_hello_browser_blend_profile` fails on `sg[4..10]`; the new tests fail to compile on `test_negotiated_group` (add the hook as the first implementation step, then they fail on assertions: hybrid hello → `Error` ("no usable server key_share"), short extension → panic).

- [ ] **Step 4: Implement the client side**

(a) Constants, after `NAMED_GROUP_SECP256R1`:

```rust
/// RFC 10024 X25519MLKEM768 (PQC-3, 2026-10-10).
const NAMED_GROUP_X25519MLKEM768: [u8; 2] = [0x11, 0xEC];
```

(b) Struct: replace `shared_secret: [u8; 32],` with

```rust
    // Key-agreement output used as HKDF-Extract IKM: 32 bytes for X25519 /
    // P-256, 64 for X25519MLKEM768 (RFC 10024: ML-KEM ss ‖ X25519 ss).
    // Zeroed right after derive_handshake_keys.
    shared_secret: [u8; 64],
    shared_secret_len: usize,
    // Handshake secret kept for derive_app_keys (was aliased onto
    // shared_secret before PQC-3), zeroed with the rest at Finished.
    hs_secret: [u8; 32],
    // ML-KEM-768 decapsulation key between ClientHello and ServerHello.
    #[cfg(feature = "tls-pqc")]
    pq: Option<alloc::boxed::Box<crate::kernel::tls_pqc::ClientKem>>,
    // NamedGroup the server selected (audit label + offered-group check).
    negotiated_group: [u8; 2],
```

`new()`: `shared_secret: [0; 64], shared_secret_len: 0, hs_secret: [0; 32], #[cfg(feature = "tls-pqc")] pq: None, negotiated_group: [0; 2],`.

(c) `refresh_client_key_share`, X25519 arm — after `self.public_key_bytes = x25519_raw_public(...)`:

```rust
                // PQC-3: fresh ML-KEM-768 key per ClientHello (FIPS 203
                // Alg. 19 coins from the DRBG, never reused).
                #[cfg(feature = "tls-pqc")]
                {
                    let mut d = [0u8; 32];
                    let mut z = [0u8; 32];
                    rng::getrandom(&mut d);
                    rng::getrandom(&mut z);
                    self.pq = Some(alloc::boxed::Box::new(
                        crate::kernel::tls_pqc::ClientKem::generate(&d, &z),
                    ));
                    zeroize_slice(&mut d);
                    zeroize_slice(&mut z);
                }
```

P-256 arm (HRR): at its start add `#[cfg(feature = "tls-pqc")] { self.pq = None; }`.

(d) supported_groups builder (replace the `sg` block):

```rust
        let mut groups: Vec<u8> = Vec::new();
        groups.extend_from_slice(&grease_group);
        #[cfg(feature = "tls-pqc")]
        groups.extend_from_slice(&NAMED_GROUP_X25519MLKEM768);
        groups.extend_from_slice(&NAMED_GROUP_X25519);
        groups.extend_from_slice(&NAMED_GROUP_SECP256R1);
        let mut sg: Vec<u8> = (groups.len() as u16).to_be_bytes().to_vec();
        sg.extend_from_slice(&groups);
        push_ext(&mut exts, EXT_SUPPORTED_GROUPS, &sg);
```

key_share builder (replace from `let key_share = match ...` through `push_ext(&mut exts, EXT_KEY_SHARE, &ks);`):

```rust
        // extension: key_share = GREASE dummy entry + our real shares
        // (Chrome sends a 1-byte GREASE key first; servers ignore it).
        // PQC-3: in X25519 mode the X25519MLKEM768 share (ek ‖ pk, 1216 B)
        // precedes the X25519 share so an RFC 10024 server picks the hybrid
        // and a classical one still finds X25519; after HRR only P-256.
        let mut entries: Vec<u8> = Vec::new();
        entries.extend_from_slice(&grease_ks);
        entries.extend_from_slice(&1u16.to_be_bytes());
        entries.push(0x00);
        let mut push_share = |group: &[u8; 2], key: &[u8]| {
            entries.extend_from_slice(group);
            entries.extend_from_slice(&(key.len() as u16).to_be_bytes());
            entries.extend_from_slice(key);
        };
        match self.client_key_share_group {
            NAMED_GROUP_SECP256R1 => push_share(&NAMED_GROUP_SECP256R1, &self.p256_public_key_bytes[..]),
            _ => {
                #[cfg(feature = "tls-pqc")]
                if let Some(pq) = self.pq.as_ref() {
                    let hybrid = crate::kernel::tls_pqc::client_share(pq.ek_bytes(), &self.public_key_bytes);
                    push_share(&NAMED_GROUP_X25519MLKEM768, &hybrid[..]);
                }
                push_share(&NAMED_GROUP_X25519, &self.public_key_bytes[..]);
            }
        }
        let mut ks: Vec<u8> = (entries.len() as u16).to_be_bytes().to_vec();
        ks.extend_from_slice(&entries);
        push_ext(&mut exts, EXT_KEY_SHARE, &ks);
```

(`build_client_hello_ex` takes `&self`; `push_share` borrows `entries` mutably only, so this compiles.)

(e) `process_server_hello` key_share arm — replace from `} else if ext_type == EXT_KEY_SHARE {` through its closing brace with:

```rust
            } else if ext_type == EXT_KEY_SHARE {
                // PQC-3: bounds first — a <2-byte extension used to index
                // ext_data[0..2] unconditionally (remote panic → reset).
                if ext_data.len() < 2 {
                    self.queue_fatal_alert(ALERT_DECODE_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                let group = [ext_data[0], ext_data[1]];
                if server_random == HELLO_RETRY_REQUEST_RANDOM {
                    if ext_data.len() == 2 {
                        let detail = alloc::format!(
                            "server-requested-retry-group={:02x}{:02x}",
                            group[0],
                            group[1]
                        );
                        logging::log_network(0, "tls", "hello-retry-request", "handshake", logging::LogOutcome::Info, &detail);
                        retry_group = Some(group);
                    }
                } else {
                    if ext_data.len() < 4 {
                        self.queue_fatal_alert(ALERT_DECODE_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    }
                    let kl = u16::from_be_bytes([ext_data[2], ext_data[3]]) as usize;
                    if ext_data.len() != 4 + kl {
                        self.queue_fatal_alert(ALERT_DECODE_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    }
                    let key = &ext_data[4..];
                    let detail = alloc::format!(
                        "server-key-share-group={:02x}{:02x} len={}",
                        group[0],
                        group[1],
                        kl
                    );
                    logging::log_network(0, "tls", "server-key-share", "handshake", logging::LogOutcome::Info, &detail);
                    if group == NAMED_GROUP_X25519 && kl == 32 {
                        server_x25519.copy_from_slice(key);
                        found_group = Some(group);
                    } else if group == NAMED_GROUP_SECP256R1 && kl == 65 {
                        server_p256.copy_from_slice(key);
                        found_group = Some(group);
                    } else if group == NAMED_GROUP_X25519MLKEM768 {
                        // RFC 10024 §3.1: the client MUST check the length.
                        if kl != HYBRID_SERVER_SHARE_LEN {
                            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                            self.state = TlsClientState::Error;
                            return;
                        }
                        server_hybrid = key.to_vec();
                        found_group = Some(group);
                    }
                }
            }
```

Define `const ALERT_ILLEGAL_PARAMETER: u8 = 47;` and `const ALERT_DECODE_ERROR: u8 = 50;` next to the other alert constants if absent (grep first), `const HYBRID_SERVER_SHARE_LEN: usize = 1120;` next to `NAMED_GROUP_X25519MLKEM768` (a plain constant so the no-feature build compiles without the module), and the local `let mut server_hybrid: Vec<u8> = Vec::new();` next to `server_x25519`.

(f) Replace the `match found_group { ... }` block (secret computation) with:

```rust
        // RFC 8446 §4.2.8: the server MUST select a group we sent a share
        // for in the latest ClientHello.
        let Some(group) = found_group else {
            crate::drivers::uart::Uart::new().write_line("tls: no usable server key_share found");
            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
            self.state = TlsClientState::Error;
            return;
        };
        let offered = match group {
            NAMED_GROUP_X25519 => self.client_key_share_group == NAMED_GROUP_X25519,
            NAMED_GROUP_SECP256R1 => self.client_key_share_group == NAMED_GROUP_SECP256R1,
            #[cfg(feature = "tls-pqc")]
            NAMED_GROUP_X25519MLKEM768 => {
                self.client_key_share_group == NAMED_GROUP_X25519 && self.pq.is_some()
            }
            _ => false,
        };
        if !offered {
            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
            self.state = TlsClientState::Error;
            return;
        }
        match group {
            NAMED_GROUP_X25519 => {
                let ss = x25519_raw_dh(&self.private_key_bytes, &server_x25519);
                // RFC 8446 §7.4.2 all-zero check.
                if ss == [0u8; 32] {
                    self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                    self.state = TlsClientState::Error;
                    return;
                }
                self.shared_secret[..32].copy_from_slice(&ss);
                self.shared_secret_len = 32;
                #[cfg(feature = "tls-pqc")]
                {
                    self.pq = None;
                }
            }
            NAMED_GROUP_SECP256R1 => {
                let peer = match P256PublicKey::from_sec1_bytes(&server_p256) {
                    Ok(peer) => peer,
                    Err(_) => {
                        crate::drivers::uart::Uart::new().write_line("tls: invalid P-256 server key_share");
                        self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                        self.state = TlsClientState::Error;
                        return;
                    }
                };
                let secret = match P256SecretKey::from_slice(&self.p256_private_key_bytes) {
                    Ok(secret) => secret,
                    Err(_) => {
                        crate::drivers::uart::Uart::new().write_line("tls: invalid P-256 client key_share");
                        self.state = TlsClientState::Error;
                        return;
                    }
                };
                let shared = ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
                self.shared_secret[..32].copy_from_slice(shared.raw_secret_bytes());
                self.shared_secret_len = 32;
            }
            #[cfg(feature = "tls-pqc")]
            NAMED_GROUP_X25519MLKEM768 => {
                let pq = self.pq.take().expect("offered check");
                match pq.finish(&server_hybrid, &self.private_key_bytes) {
                    Ok(secret) => {
                        self.shared_secret.copy_from_slice(&secret[..]);
                        self.shared_secret_len = 64;
                    }
                    Err(e) => {
                        self.queue_fatal_alert(e.alert());
                        self.state = TlsClientState::Error;
                        return;
                    }
                }
            }
            _ => {
                self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                self.state = TlsClientState::Error;
                return;
            }
        }
        self.negotiated_group = group;
```

(g) `derive_handshake_keys`: replace `let hs_secret = hkdf_extract(&derived, &self.shared_secret);` with `let hs_secret = hkdf_extract(&derived, &self.shared_secret[..self.shared_secret_len]);` and the trailing `self.shared_secret.copy_from_slice(&hs_secret);` with:

```rust
        // Keep hs_secret for derive_app_keys; the IKM is no longer needed.
        self.hs_secret = hs_secret;
        zeroize_slice(&mut self.shared_secret);
        self.shared_secret_len = 0;
```

`derive_app_keys`: `let hs_secret = self.hs_secret;`.

(h) Finished zeroize block: add `zeroize_slice(&mut self.hs_secret);` and `#[cfg(feature = "tls-pqc")] { self.pq = None; }`.

(i) Audit label: replace `let prefix = b"tls13:x25519:";` with

```rust
        let prefix: &[u8] = match self.negotiated_group {
            NAMED_GROUP_X25519MLKEM768 => b"tls13:x25519mlkem768:",
            NAMED_GROUP_SECP256R1 => b"tls13:p256:",
            _ => b"tls13:x25519:",
        };
```

(j) Test hook, in the `impl TlsClientSession` test block:

```rust
    #[allow(dead_code)]
    pub(crate) fn test_negotiated_group(&self) -> [u8; 2] {
        self.negotiated_group
    }
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test tls_client_certverify`
Expected: all 12 tests pass.

- [ ] **Step 6: Build gates**

Run: `cargo check --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features && cargo clippy --target aarch64-unknown-none --bins -- -D clippy::correctness && cargo fmt --check`
Expected: all green.

---

### Task 8: End-to-end evidence against OpenSSL 3.6 (inbound)

**Files:**
- Modify: `tools/medical_test_env/run_e2e.sh` (after the KeyUpdate probe, ~line 334; plus the QEMU hostfwd list for 50051)

- [ ] **Step 1: Confirm the exact s_client output line on this host**

Run (host only, no kernel):

```bash
cd /private/tmp/claude-501/-Users-oeminaga-OS/32f1d4ce-3cd6-465b-b927-b708206e85be/scratchpad && openssl req -x509 -newkey ed25519 -nodes -keyout k.pem -out c.pem -subj /CN=t -days 1 2>/dev/null && (openssl s_server -accept 127.0.0.1:48443 -tls1_3 -cert c.pem -key k.pem -groups X25519MLKEM768 -www >/dev/null 2>&1 & echo $! > s.pid; sleep 1; echo | openssl s_client -connect 127.0.0.1:48443 -tls1_3 -groups X25519MLKEM768 2>&1 | grep -i "group"; kill $(cat s.pid))
```

Expected: a line `Negotiated TLS1.3 group: X25519MLKEM768`. Use that exact text in the probe grep below.

- [ ] **Step 2: Add the probes**

After the KeyUpdate probe block in `run_e2e.sh`:

```bash
# PQC-3 (2026-10-10): RFC 10024 X25519MLKEM768 on every listener, and the
# classical fallback.  OpenSSL >= 3.5 reports the negotiated group; forcing
# a single group makes a completed handshake proof that the server chose it.
if openssl version 2>/dev/null | grep -qE '^OpenSSL (3\.([5-9]|[1-9][0-9])|[4-9])'; then
    for entry in "fhir:$FHIR_PORT" "mllp:$MLLP_PORT" "dicom:$DICOM_PORT" "phd:$PHD_PORT" "grpc:$GRPC_PORT"; do
        name="${entry%%:*}"; port="${entry##*:}"
        for grp in X25519MLKEM768 X25519; do
            probe="$LOG_DIR/pqc-probe-$name-$grp.log"
            alpn=(); [ "$name" = "grpc" ] && alpn=(-alpn h2)
            { sleep 2; } | openssl s_client -connect "127.0.0.1:$port" -tls1_3 -groups "$grp" "${alpn[@]}" \
                -cert "$STATE_DIR/client.crt" -key "$STATE_DIR/client.key" -CAfile "$SERVER_CERT" \
                >"$probe" 2>&1 || true
            if ! grep -q "Negotiated TLS1.3 group: $grp" "$probe"; then
                echo "run_e2e: FAIL - $name:$port did not negotiate $grp (see $probe)" >&2
                CLIENT_RC=1
            fi
        done
    done
fi
```

Add `GRPC_PORT` next to the other port variables and a `hostfwd=tcp:127.0.0.1:$GRPC_PORT-:50051` entry in the QEMU `-netdev user,...` string (find it with `grep -n hostfwd tools/medical_test_env/run_e2e.sh`). If the gRPC listener refuses the handshake for a reason unrelated to the group (e.g. it needs a pinned client cert the harness lacks), drop `grpc` from the list and record why in the task report.

- [ ] **Step 3: Run the e2e**

Run: `make test-medical-e2e 2>&1 | tail -15`
Expected: `run_e2e: PASS`, and `grep -l "Negotiated TLS1.3 group: X25519MLKEM768" .state/medical_test_env/logs/pqc-probe-*-X25519MLKEM768.log` lists every listener.

---

### Task 9: Compliance paperwork and full verification

**Files:**
- Modify: `docs/compliance/CRYPTO_MODULE_STATEMENT.md` (§2.1 rows 10–11, §8 status + phase-3 row), `docs/compliance/risks.yaml` (R-035), `docs/compliance/RISK_REGISTER.md` (R-035 row), `docs/compliance/UCF_CONTROLS.yaml` (CR-007 notes), `SECURITY.md` (TLS 1.3 section), `AGENTS.md` (the SSH bullet's "TLS key agreement and all signatures are still classical")

- [ ] **Step 1: Update the documents**

- CRYPTO_MODULE_STATEMENT.md §8: status paragraph → "the SSH key exchange **and TLS 1.3 key agreement on every listener and the outbound client** are post-quantum hybrid"; phase 3 row → `**Done 2026-10-10.**` with evidence `make test-medical-e2e` (OpenSSL 3.6.2 forcing `X25519MLKEM768` and `X25519` on 8443/2575/11112/11073[/50051]) + the three host test crates; row 11 (ML-KEM) scope → "SSH `mlkem768x25519-sha256` and TLS 1.3 `X25519MLKEM768`"; row 10 (X25519) → "classical half of the SSH and TLS hybrids; sole key agreement only for HPKE/ECH and MIoT and for peers without the hybrid".
- risks.yaml R-035: `current_controls` add `"PQC-3 (2026-10-10): TLS 1.3 X25519MLKEM768 on all listeners + client"`, `vulnerability` → HPKE/ECH + MIoT still classical and all signatures fixed-format; `current_control_effectiveness: 0.5`, `residual: 5`, `treatment_action` → phase 4 only. RISK_REGISTER.md row residual 7 → 5 and status text.
- UCF CR-007 notes: append `PQC-3 (2026-10-10): TLS 1.3 hybrid X25519MLKEM768 (RFC 10024) negotiated on all five listeners and the outbound client (feature tls-pqc, default-on; evidence make test-medical-e2e + host tests); gRPC listener now reassembles records; server fails closed on transmit overflow.`
- SECURITY.md "### TLS 1.3": add `- Key agreement: X25519MLKEM768 hybrid (RFC 10024) preferred, X25519 fallback; FIPS 203 §7.2 key check and the X25519 all-zero check are enforced (alert illegal_parameter).`
- AGENTS.md: "TLS key agreement and all signatures are still classical" → "TLS key agreement is hybrid too since PQC-3 (feature `tls-pqc`, `make test-medical-e2e`); all signatures are still classical".

Then: `python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check && python3 tests/python/test_ucf_export.py && python3 tools/docs/doc_truth.py --check`.

- [ ] **Step 2: Full verification (fresh, complete)**

```bash
cargo fmt --check
cargo check --target aarch64-unknown-none
cargo check --locked --target aarch64-unknown-none --no-default-features
cargo clippy --target aarch64-unknown-none --bins -- -D clippy::correctness
cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness
cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --tests --no-fail-fast
cargo deny check licenses bans sources
python3 tools/ci/check_tree_hygiene.py
make test-medical-e2e
make test-sshd-pqc
```

Expected: every command exits 0; `cargo deny check advisories` is the known pre-existing failure (rsa / yanked spin) and is reported, not fixed here.

---

### Task 10 (stretch): Outbound evidence against `openssl s_server`

**Files:**
- Create: `tools/qemu_harness/scenarios/tls_client_pqc.py`
- Modify: `Makefile` (target `test-tls-client-pqc`, modelled on `test-sshd-pqc`)

Design: the host runs `openssl s_server -accept 127.0.0.1:S -tls1_3 -groups X25519MLKEM768 -cert -key -www -msg` and a 40-line Python CONNECT shim on `127.0.0.1:P` (answers `HTTP/1.1 200 Connection established` and splices to S). The guest runs `server-pin add test.local <sha256(leaf DER)>`, `web-search configure https://test.local`, `web-search proxy 10.0.2.2:P`, `web-search hi`. Pass = s_server's `-msg` log shows a ServerHello `key_share` for group 4588 followed by the client's `Finished`, and the guest prints `web-search: failed (no-results-in-response)` (TLS + HTTP 200 succeeded; the `-www` page is HTML). Fail = `tls-handshake-failed`. Build with the same bench seed as `test-sshd-pqc`. If `web-search configure` cannot persist on a disk-less boot, attach the 128 MiB blank disk the way `ota_delivery.py` does. Report honestly if this does not land.
