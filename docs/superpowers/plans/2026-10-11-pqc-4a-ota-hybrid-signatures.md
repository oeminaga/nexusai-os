# PQC-4a: OTA Artifacts with Hybrid Ed25519 + ML-DSA-65 Signatures Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ota fetch` / `ota install` accept a new `NXOTAMF2` artifact whose Ed25519 **and** ML-DSA-65 signatures both verify over the manifest hash, refuse every tampered or unanchored variant, and keep `NXOTAMF1` working.

**Architecture:** A pure `pqc_sig.rs` wraps the `ml-dsa` crate's verifier. `security.rs` gains a 1952-byte anchor store beside the 32-byte registry (same lock, latch and revocation). `ota_artifact.rs` parses both envelopes; `ota.rs` verifies the classical half as today and then the ML-DSA half through a new verifier slot; `crypto_backend.rs` registers it. `sign_ota_manifest.py` produces MF2 with OpenSSL ≥ 3.5 for the ML-DSA half. Fixtures, host tests, the QEMU delivery scenario and docs follow.

**Tech Stack:** Rust 1.95 `no_std`; `ml-dsa` 0.1.1 (RustCrypto, `no_std`, `zeroize`); `ed25519-dalek` on the host for tests; Python 3 + pyca `cryptography` + OpenSSL 3.6.2 CLI for the tool; QEMU harness.

**Spec:** `docs/superpowers/specs/2026-10-11-ota-hybrid-mldsa-design.md`

## Global Constraints

- Wire format MF2 is normative: header 25 bytes (magic, key_id, manifest_version, algorithm = 3, pq_key_id, payload_len), trailer 3437 bytes (manifest_hash 32, Ed25519 sig 64, ML-DSA-65 sig 3309, image_sha256 32), exact length.
- Both signatures cover the same 32-byte `manifest_hash`; ML-DSA-65 pure mode, empty context.
- `OtaError` gets no new variant (persisted byte); errors map to `UntrustedKey`, `SignatureMismatch`, `CryptoBackendUnavailable`, `UnsupportedAlgorithm`.
- `NXOTAMF1` parsing and verification stay byte-for-byte; every existing OTA test keeps passing.
- `pqc_sig.rs` is a pure leaf (`ml-dsa` only, no `crate::` imports). Feature `ota-pqc = ["dep:ml-dsa"]` in `default`; `cargo check --locked --target aarch64-unknown-none --no-default-features` stays green.
- Dev keys for fixtures are seeded and public by construction (Ed25519 `0101…01` / `0404…04`, ML-DSA-65 `0505…05`); private halves are never committed.
- Comments cite the control and date (`PQC-4a (2026-10-11)`), per AGENTS.md. Nothing is committed; the operator reviews the working tree.
- Another session (os-c9) owns `block_dev.rs`, `ota_doorbell*.rs` plumbing, `bootctl.rs`, `main.rs` boot order and `cli.rs`; this plan touches `ota_doorbell.rs` only at the algorithm map / log line / cap constant, and `main.rs` only in the key-provisioning block.

## Review Focus

1. An MF2 artifact whose Ed25519 half verifies but whose ML-DSA half is tampered must be refused with `SignatureMismatch` and must not stage — Task 5 `hybrid_with_tampered_mldsa_signature_is_rejected`.
2. An MF2 artifact must be refused with `UntrustedKey` when the anchor is absent or revoked even though the Ed25519 key is trusted — Task 5 `hybrid_without_anchor_is_untrusted_key`, `hybrid_with_revoked_anchor_is_untrusted_key`.
3. A device built without `ota-pqc` must refuse MF2 with `CryptoBackendUnavailable` and keep accepting MF1 — Task 5 `hybrid_without_registered_verifier_is_backend_unavailable` (verifier not registered) and the no-default build gate.
4. The fetch cap must admit a maximum-payload MF2 artifact and the parser must still reject one trailing byte — Task 4 `mf2_rejects_trailing_garbage`, Task 6 constant.
5. The tool's MF2 bytes and the kernel parser must agree — Task 4 `hybrid_fixture_parses_and_both_signatures_verify` (cross-implementation: OpenSSL-signed ML-DSA half verified by the RustCrypto crate, pyca-signed Ed25519 half by dalek).

---

### Task 1: `ml-dsa` dependency and pure `pqc_sig::verify_mldsa65` with an OpenSSL known-answer fixture

**Files:**
- Modify: `Cargo.toml` (features after `tls-pqc`; `[dependencies]` after `ml-kem`)
- Create: `src/kernel/pqc_sig.rs`
- Modify: `src/kernel/mod.rs` (next to `pub mod tls_pqc;`)
- Create: `tests/fixtures/pqc/mldsa65_kat.pub`, `mldsa65_kat.msg`, `mldsa65_kat.sig`, `tests/fixtures/pqc/README.md`
- Test: `tests/kernel_unit_tests.rs` (append `pqc_sig_tests`)

**Interfaces:**
- Produces: `pqc_sig::{MLDSA65_PUBKEY_BYTES = 1952, MLDSA65_SIG_BYTES = 3309, verify_mldsa65(&[u8; 1952], &[u8], &[u8; 3309]) -> bool}`.

- [ ] **Step 1: Generate the KAT fixture with OpenSSL (seeded dev key)**

```bash
mkdir -p tests/fixtures/pqc /tmp/pqc4a && cd /tmp/pqc4a
openssl genpkey -algorithm ML-DSA-65 -pkeyopt hexseed:0505050505050505050505050505050505050505050505050505050505050505 -out mldsa65_dev.pem
openssl pkey -in mldsa65_dev.pem -pubout -outform DER -out mldsa65_dev.der
python3 - <<'EOF'
d = open('/tmp/pqc4a/mldsa65_dev.der','rb').read(); assert len(d) == 1974
open('/path/to/nexusai-os/tests/fixtures/pqc/mldsa65_kat.pub','wb').write(d[-1952:])
open('/path/to/nexusai-os/tests/fixtures/pqc/mldsa65_kat.msg','wb').write(bytes(range(32)))
EOF
openssl pkeyutl -sign -inkey mldsa65_dev.pem -rawin -in /path/to/nexusai-os/tests/fixtures/pqc/mldsa65_kat.msg -out /path/to/nexusai-os/tests/fixtures/pqc/mldsa65_kat.sig
wc -c /path/to/nexusai-os/tests/fixtures/pqc/mldsa65_kat.*   # 32 / 1952 / 3309
```

Write `tests/fixtures/pqc/README.md` with these commands and the public-by-construction warning.

- [ ] **Step 2: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
// ── pqc_sig — PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 verification ─────────
#[allow(dead_code)]
#[path = "../src/kernel/pqc_sig.rs"]
mod kernel_pqc_sig;

mod pqc_sig_tests {
    use super::kernel_pqc_sig::*;

    // Cross-implementation vector: OpenSSL 3.6.2 signed it (seeded dev key
    // 0505…05, PUBLIC BY CONSTRUCTION), the RustCrypto crate verifies it.
    const PUB: &[u8] = include_bytes!("fixtures/pqc/mldsa65_kat.pub");
    const MSG: &[u8] = include_bytes!("fixtures/pqc/mldsa65_kat.msg");
    const SIG: &[u8] = include_bytes!("fixtures/pqc/mldsa65_kat.sig");

    fn pk() -> [u8; MLDSA65_PUBKEY_BYTES] {
        PUB.try_into().unwrap()
    }
    fn sig() -> [u8; MLDSA65_SIG_BYTES] {
        SIG.try_into().unwrap()
    }

    #[test]
    fn openssl_signed_vector_verifies() {
        assert_eq!(PUB.len(), 1952);
        assert_eq!(SIG.len(), 3309);
        assert!(verify_mldsa65(&pk(), MSG, &sig()));
    }

    #[test]
    fn tampered_signature_message_or_key_fail() {
        let mut s = sig();
        s[100] ^= 0x01;
        assert!(!verify_mldsa65(&pk(), MSG, &s));
        let mut m = MSG.to_vec();
        m[0] ^= 0x80;
        assert!(!verify_mldsa65(&pk(), &m, &sig()));
        let mut k = pk();
        k[7] ^= 0x01;
        assert!(!verify_mldsa65(&k, MSG, &sig()));
        assert!(!verify_mldsa65(&[0u8; MLDSA65_PUBKEY_BYTES], MSG, &sig()));
    }
}
```

- [ ] **Step 3: Run it to verify it fails**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests pqc_sig_tests`
Expected: compile error, file not found for module `kernel_pqc_sig`.

- [ ] **Step 4: Add the dependency, the feature, the module**

`Cargo.toml`, after `tls-pqc = ["dep:ml-kem"]`:

```toml
# PQC-4a (2026-10-11): ML-DSA-65 (FIPS 204) VERIFICATION of hybrid
# Ed25519+ML-DSA-65 OTA artifacts (NXOTAMF2).  Devices only verify; the
# ML-DSA signing key lives in the key ceremony.  Default-on; built without
# it the kernel refuses NXOTAMF2 with CryptoBackendUnavailable and keeps
# accepting NXOTAMF1 (kill switch, N-1 rule).  Evidence: tests/fixtures/pqc
# OpenSSL vector, ota_artifact_tests / ota_real_tests hybrid cases,
# `make test-ota-delivery`.  UCF CR-007, risk R-035 (forge-later).
ota-pqc = ["dep:ml-dsa"]
```

Add `"ota-pqc"` to `default` after `"tls-pqc"`. In `[dependencies]` after the `ml-kem` line:

```toml
# PQC-4a: ML-DSA-65 verifier; default features would pull getrandom 0.4 + pkcs8 — off.
ml-dsa = { version = "0.1", default-features = false, features = ["zeroize"], optional = true }
```

`src/kernel/mod.rs`, after the `tls_pqc` entry:

```rust
/// PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 verification for hybrid OTA signatures.
#[cfg(feature = "ota-pqc")]
pub mod pqc_sig;
```

Create `src/kernel/pqc_sig.rs`:

```rust
//! PQC-4a (2026-10-11): ML-DSA-65 (FIPS 204) signature VERIFICATION for the
//! post-quantum half of hybrid `NXOTAMF2` OTA artifacts.
//!
//! Pure leaf (the `ml-dsa` crate only) so `tests/kernel_unit_tests.rs`
//! mounts it and checks a cross-implementation vector (OpenSSL 3.6 signed,
//! RustCrypto verified).  Devices never sign with ML-DSA; the signing key is
//! a key-ceremony output (docs/compliance/KEY_CEREMONY.md).  Pure mode with
//! the empty context, matching `openssl pkeyutl -sign -rawin`.
//!
//! Controls: NIST IR 8547 (2035 disallowance of classical signatures),
//! CNSA 2.0, CRYPTO_MODULE_STATEMENT.md §8 phase 4, UCF CR-007, risk R-035.

#![allow(dead_code)]

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};

/// FIPS 204 Table 2: ML-DSA-65 public key and signature sizes.
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const MLDSA65_SIG_BYTES: usize = 3309;

/// `true` iff `sig` is a valid ML-DSA-65 signature by `pk` over `msg`
/// (pure mode, empty context).  Any decode failure is `false`.
pub fn verify_mldsa65(
    pk: &[u8; MLDSA65_PUBKEY_BYTES],
    msg: &[u8],
    sig: &[u8; MLDSA65_SIG_BYTES],
) -> bool {
    let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
        return false;
    };
    let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
        return false;
    };
    let vk = VerifyingKey::<MlDsa65>::decode(enc_pk);
    let Some(signature) = Signature::<MlDsa65>::decode(enc_sig) else {
        return false;
    };
    vk.verify_with_context(msg, &[], &signature)
}
```

If `EncodedVerifyingKey` / `EncodedSignature` are not re-exported at the crate root, use `ml_dsa::param::{EncodedSignature, EncodedVerifyingKey}`; if `try_from(&[u8])` for `&Array` is unavailable in hybrid-array 0.4, build the array with `Array::try_from(&pk[..])` (owned) and pass a reference.

- [ ] **Step 5: Resolve the lockfile once, then run the tests**

Run: `cargo check --target aarch64-unknown-none` (unlocked, adds the crates), then `git diff --stat Cargo.lock`, then
`cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --test kernel_unit_tests pqc_sig_tests`
Expected: 2 passed. Note the new crates for Task 7's SOUP rows.

- [ ] **Step 6: Gates**

Run: `cargo check --locked --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features && cargo deny check licenses bans sources`
Expected: all green (duplicate-version warnings only).

---

### Task 2: ML-DSA anchor store in `security.rs`

**Files:**
- Modify: `src/kernel/security.rs`
- Test: `tests/kernel_unit_tests.rs` (the module that mounts `kernel_security_real`; add tests next to `short_and_all_zero_material_refused`)

**Interfaces:**
- Produces: `KeyAlgorithm::MlDsa65 = 3` (label `"ml-dsa-65"`), `MLDSA65_PUBKEY_BYTES`, `SLOT_OTA_VERIFY_MLDSA65 = 0xF706`, `PQ_ANCHOR_COUNT = 1`, `REGISTRY_STATUS_COUNT`, `provision_pq_anchor(role, key_id, algorithm, &[u8]) -> Result<(), ProvisionError>`, `with_pq_anchor(role, key_id, algorithm, f) -> Option<R>`, `registry_status() -> [SlotStatus; REGISTRY_STATUS_COUNT]`.

- [ ] **Step 1: Write the failing tests** (inside the security test module; use its existing imports/reset helper — read the module header first)

```rust
    #[test]
    fn pq_anchor_provision_lookup_revoke_and_lock() {
        security::__test_reset_registry();
        let mut pk = [0x11u8; security::MLDSA65_PUBKEY_BYTES];
        pk[0] = 0x42;
        // wrong length / all-zero refused
        assert_eq!(
            security::provision_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, &pk[..1951]),
            Err(security::ProvisionError::BadLength)
        );
        assert_eq!(
            security::provision_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, &[0u8; 1952]),
            Err(security::ProvisionError::AllZero)
        );
        // wrong role refused; unknown slot refused
        assert_eq!(
            security::provision_pq_anchor(KeyRole::ConfigVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, &pk),
            Err(security::ProvisionError::RoleMismatch)
        );
        assert_eq!(
            security::provision_pq_anchor(KeyRole::OtaVerify, 0xF799, KeyAlgorithm::MlDsa65, &pk),
            Err(security::ProvisionError::UnknownSlot)
        );
        // unprovisioned → None
        assert!(security::with_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, |_| ()).is_none());
        security::provision_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, &pk).unwrap();
        assert_eq!(
            security::with_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, |m| m[0]),
            Some(0x42)
        );
        // role-scoped: another role cannot read it
        assert!(security::with_pq_anchor(KeyRole::ConfigVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, |_| ()).is_none());
        // status lists it with a fingerprint
        let st = security::registry_status();
        assert_eq!(st.len(), security::REGISTRY_STATUS_COUNT);
        let a = st.iter().find(|s| s.key_id == security::SLOT_OTA_VERIFY_MLDSA65).unwrap();
        assert!(a.provisioned && !a.revoked && a.public_fingerprint.is_some());
        assert_eq!(a.algorithm, KeyAlgorithm::MlDsa65);
        // revoke → None, status revoked
        security::revoke_key(security::SLOT_OTA_VERIFY_MLDSA65);
        assert!(security::with_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, |_| ()).is_none());
        assert!(security::is_key_revoked(security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65));
        // lock → provisioning refused
        security::__test_reset_registry();
        security::lock_registry();
        assert_eq!(
            security::provision_pq_anchor(KeyRole::OtaVerify, security::SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, &pk),
            Err(security::ProvisionError::Locked)
        );
        security::__test_reset_registry();
    }
```

(Adapt the `security::` path and the reset/lock idiom to what the surrounding tests use; the registry is process-global, so take the same lock they take.)

- [ ] **Step 2: Run to verify it fails** — compile errors on the new items.

- [ ] **Step 3: Implement**

In `security.rs`:

```rust
pub enum KeyAlgorithm {
    HmacSha256 = 0,
    Ed25519 = 1,
    EcdsaP256 = 2,
    /// PQC-4a (2026-10-11): FIPS 204 ML-DSA-65 (1952-byte public keys, held
    /// in the anchor store, never in a 32-byte `TrustedKey` slot).
    MlDsa65 = 3,
}
// label(): Self::MlDsa65 => "ml-dsa-65",

/// FIPS 204 ML-DSA-65 public key size.
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const SLOT_OTA_VERIFY_MLDSA65: u32 = 0xF706;
/// Large-key anchors (post-quantum public keys) beside the 32-byte slots.
pub const PQ_ANCHOR_COUNT: usize = 1;
pub const REGISTRY_STATUS_COUNT: usize = SLOT_COUNT + PQ_ANCHOR_COUNT;

/// PQC-4a (2026-10-11): a trust anchor too large for `TrustedKey`.  Shares
/// the registry lock, the boot-time `locked` latch and the revocation
/// bitmask (anchor `i` is bit `SLOT_COUNT + i`); lookups hand out a
/// reference inside the lock instead of copying 1952 bytes.
pub struct PqAnchor {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    material: [u8; MLDSA65_PUBKEY_BYTES],
}

impl PqAnchor {
    const fn empty(key_id: u32, algorithm: KeyAlgorithm, role: KeyRole) -> Self {
        Self { key_id, algorithm, role, material: [0u8; MLDSA65_PUBKEY_BYTES] }
    }
}
```

`KeyRegistry` gains `pq: [PqAnchor; PQ_ANCHOR_COUNT],` initialised in `new()` with
`PqAnchor::empty(SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, KeyRole::OtaVerify)`, plus:

```rust
    pub fn provision_pq_anchor(
        &mut self,
        role: KeyRole,
        key_id: u32,
        algorithm: KeyAlgorithm,
        material: &[u8],
    ) -> Result<(), ProvisionError> {
        if self.locked {
            return Err(ProvisionError::Locked);
        }
        if role == KeyRole::TlsServerIdentity {
            return Err(ProvisionError::NotARegistryRole);
        }
        if material.len() != MLDSA65_PUBKEY_BYTES {
            return Err(ProvisionError::BadLength);
        }
        if !material_nonzero(material) {
            return Err(ProvisionError::AllZero);
        }
        let Some(idx) = self
            .pq
            .iter()
            .position(|a| a.key_id == key_id && a.algorithm == algorithm)
        else {
            return Err(ProvisionError::UnknownSlot);
        };
        if self.pq[idx].role != role {
            return Err(ProvisionError::RoleMismatch);
        }
        self.pq[idx].material.copy_from_slice(material);
        Ok(())
    }

    fn pq_usable(&self, index: usize) -> bool {
        !self.revoked_at(SLOT_COUNT + index) && material_nonzero(&self.pq[index].material)
    }

    pub fn with_pq_anchor<R>(
        &self,
        role: KeyRole,
        key_id: u32,
        algorithm: KeyAlgorithm,
        f: impl FnOnce(&[u8; MLDSA65_PUBKEY_BYTES]) -> R,
    ) -> Option<R> {
        let (i, a) = self.pq.iter().enumerate().find(|(_, a)| {
            a.key_id == key_id && a.algorithm == algorithm && a.role == role
        })?;
        self.pq_usable(i).then(|| f(&a.material))
    }
```

`revoke`: also `for (i, a) in self.pq.iter().enumerate() { if a.key_id == key_id { self.revoked |= 1u32 << (SLOT_COUNT + i); } }`.
`is_revoked`: fall back to the anchors when no slot matches.
`status()`: return `[SlotStatus; REGISTRY_STATUS_COUNT]`, filling indices `SLOT_COUNT..` from `pq` (fingerprint = SHA-256(material)[..4] when provisioned and `role.holds_public_material()`).
Free functions: `pub fn provision_pq_anchor(...)` and `pub fn with_pq_anchor<R>(...)` through `with_registry`; `registry_status()` now returns the larger array (fix the one `keyroles` CLI consumer in `cli.rs` and any test that pins `.len() == 10` — grep `registry_status()`).

- [ ] **Step 4: Run the security tests, the OTA tests and the bare-metal check**

Run: `cargo test --locked --target <host> --test kernel_unit_tests security` and `cargo check --locked --target aarch64-unknown-none`
Expected: new test passes, existing ones unchanged, kernel builds (`keyroles` iterates the longer array).

---

### Task 3: Signing tool — ML-DSA-65 keygen, hybrid `NXOTAMF2` sign/verify, fixtures

**Files:**
- Modify: `tools/sign_ota_manifest.py`
- Create: `tests/fixtures/ota/fixture_mldsa65.pub`, `tests/fixtures/ota/artifact_hybrid.nxota`, `tests/fixtures/ota/ota2_v7_hybrid.nxota`
- Modify: `tests/fixtures/ota/README.md`

**Interfaces:**
- Produces: artifacts in the MF2 layout of the spec; `keygen --algorithm ml-dsa-65 [--seed]`; `sign --mldsa-key PEM [--pq-key-id 0xF706]`; `verify --mldsa-pubkey RAW`.

- [ ] **Step 1: Write the failing check (the tool's own `verify` is the test here)**

Run (before implementing): `python3 tools/sign_ota_manifest.py keygen --out /tmp/pqc4a/mldsa65_dev.pem --algorithm ml-dsa-65 --seed 0505050505050505050505050505050505050505050505050505050505050505 --force`
Expected: argparse error (`invalid choice: 'ml-dsa-65'`).

- [ ] **Step 2: Implement**

Add to the constants block:

```python
ARTIFACT_MAGIC_V2 = b"NXOTAMF2"
ALG_HYBRID_ED25519_MLDSA65 = 3
KEY_ID_MLDSA65 = 0xF706
MLDSA65_PK_LEN = 1952
MLDSA65_SIG_LEN = 3309
# SubjectPublicKeyInfo prefix OpenSSL emits for id-ml-dsa-65 (2.16.840.1.101.3.4.3.18)
MLDSA65_SPKI_PREFIX = bytes.fromhex("308207b2300b0609608648016503040312038207a100")
TRAILER_V1 = 128
TRAILER_V2 = 32 + 64 + MLDSA65_SIG_LEN + 32
```

Helpers (after `public_key_bytes`):

```python
def _openssl(*args: str, input: bytes | None = None) -> bytes:
    import shutil, subprocess
    exe = shutil.which("openssl")
    if exe is None:
        raise SystemExit("error: ML-DSA needs an `openssl` >= 3.5 on PATH")
    out = subprocess.run([exe, *args], input=input, capture_output=True)
    if out.returncode != 0:
        raise SystemExit(f"error: openssl {args[0]} failed: {out.stderr.decode(errors='replace').strip()}")
    return out.stdout


def _require_openssl_mldsa() -> None:
    algs = _openssl("list", "-signature-algorithms").decode(errors="replace")
    if "ML-DSA-65" not in algs:
        raise SystemExit("error: this openssl has no ML-DSA-65 (need OpenSSL >= 3.5)")


def mldsa_keygen(out: Path, seed: bytes | None) -> bytes:
    """Write an ML-DSA-65 PKCS#8 PEM; return the raw 1952-byte public key."""
    _require_openssl_mldsa()
    args = ["genpkey", "-algorithm", "ML-DSA-65", "-out", str(out)]
    if seed is not None:
        args += ["-pkeyopt", f"hexseed:{seed.hex()}"]
    _openssl(*args)
    der = _openssl("pkey", "-in", str(out), "-pubout", "-outform", "DER")
    if not der.startswith(MLDSA65_SPKI_PREFIX) or len(der) != len(MLDSA65_SPKI_PREFIX) + MLDSA65_PK_LEN:
        raise SystemExit("error: unexpected ML-DSA-65 SPKI encoding from openssl")
    return der[len(MLDSA65_SPKI_PREFIX):]


def mldsa_sign(key_pem: Path, digest: bytes) -> bytes:
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        msg = Path(td) / "msg.bin"
        msg.write_bytes(digest)
        sig = _openssl("pkeyutl", "-sign", "-inkey", str(key_pem), "-rawin", "-in", str(msg))
    if len(sig) != MLDSA65_SIG_LEN:
        raise SystemExit(f"error: ML-DSA-65 signature is {len(sig)} bytes, expected {MLDSA65_SIG_LEN}")
    return sig


def mldsa_verify(pub_raw: bytes, digest: bytes, sig: bytes) -> bool:
    import subprocess, tempfile
    if len(pub_raw) != MLDSA65_PK_LEN:
        raise SystemExit("error: --mldsa-pubkey must be the raw 1952-byte key")
    with tempfile.TemporaryDirectory() as td:
        td = Path(td)
        (td / "pk.der").write_bytes(MLDSA65_SPKI_PREFIX + pub_raw)
        (td / "msg.bin").write_bytes(digest)
        (td / "sig.bin").write_bytes(sig)
        r = subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER",
                            "-inkey", str(td / "pk.der"), "-rawin", "-in", str(td / "msg.bin"),
                            "-sigfile", str(td / "sig.bin")], capture_output=True)
    return r.returncode == 0
```

`cmd_keygen`: when `args.algorithm == "ml-dsa-65"`, call `mldsa_keygen(out, seed)` (seed may be None), `out.chmod(0o600)`, write `out.with_suffix(".pub")` with the raw key, print the sizes, return. Add `"ml-dsa-65"` to the `--algorithm` choices and say in `--seed`'s help that ML-DSA seeds go through `openssl -pkeyopt hexseed`.

`cmd_sign`: add `--mldsa-key` (PEM) and `--pq-key-id` (default `KEY_ID_MLDSA65`). When `--mldsa-key` is given: require `alg == ALG_ED25519` (hybrid = Ed25519 + ML-DSA; P-256 is not part of the hybrid), compute `ed_sig = sign_digest(ALG_ED25519, key, digest)`, `pq_sig = mldsa_sign(Path(args.mldsa_key), digest)` and write

```python
    artifact = (
        ARTIFACT_MAGIC_V2
        + struct.pack("<I", key_id)
        + struct.pack("<I", args.version)
        + struct.pack("B", ALG_HYBRID_ED25519_MLDSA65)
        + struct.pack("<I", args.pq_key_id)
        + struct.pack("<I", len(payload))
        + payload
        + digest
        + ed_sig
        + pq_sig
        + image_hash
    )
```

printing `alg=hybrid-ed25519-mldsa65, key_id=…, pq_key_id=…`.

`cmd_verify`: add `--mldsa-pubkey`. Dispatch on the magic: for `NXOTAMF2`, `key_id, version, alg, pq_key_id, payload_len = struct.unpack_from("<IIBII", blob, 8)`, `header = 25`, require `alg == 3` and `len(blob) == header + payload_len + TRAILER_V2`; slice `digest`, `ed_sig` (64), `pq_sig` (3309), `image_hash`; verify Ed25519 with `--pubkey` and ML-DSA with `mldsa_verify(Path(args.mldsa_pubkey).read_bytes(), digest, pq_sig)` (fail → `SystemExit("error: ML-DSA-65 signature verification failed")`). Update the module docstring with the MF2 layout.

- [ ] **Step 3: Generate the fixtures and verify them with the tool**

```bash
python3 tools/sign_ota_manifest.py keygen --out /tmp/pqc4a/fixture_ed.pem --seed 0101010101010101010101010101010101010101010101010101010101010101 --force
cmp /tmp/pqc4a/fixture_ed.pub tests/fixtures/ota/fixture_ed.pub          # must be identical
python3 tools/sign_ota_manifest.py keygen --out /tmp/pqc4a/ota2_dev_key.pem --seed 0404040404040404040404040404040404040404040404040404040404040404 --force
cmp /tmp/pqc4a/ota2_dev_key.pub tests/fixtures/ota/ota2_fixture.pub       # must be identical
python3 tools/sign_ota_manifest.py keygen --out /tmp/pqc4a/mldsa65_dev.pem --algorithm ml-dsa-65 --seed 0505050505050505050505050505050505050505050505050505050505050505 --force
cp /tmp/pqc4a/mldsa65_dev.pub tests/fixtures/ota/fixture_mldsa65.pub
cmp tests/fixtures/ota/fixture_mldsa65.pub tests/fixtures/pqc/mldsa65_kat.pub   # same dev key
python3 tools/sign_ota_manifest.py sign --key /tmp/pqc4a/fixture_ed.pem --mldsa-key /tmp/pqc4a/mldsa65_dev.pem --image tests/fixtures/ota/fixture_image.bin --version 7 --target orangepi-5b --notes "host-test fixture" --out tests/fixtures/ota/artifact_hybrid.nxota
python3 tools/sign_ota_manifest.py sign --key /tmp/pqc4a/ota2_dev_key.pem --mldsa-key /tmp/pqc4a/mldsa65_dev.pem --image tests/fixtures/ota/ota2_image.bin --version 7 --target host-test --notes "OTA-2 hybrid fixture v7" --out tests/fixtures/ota/ota2_v7_hybrid.nxota
python3 tools/sign_ota_manifest.py verify --artifact tests/fixtures/ota/artifact_hybrid.nxota --pubkey tests/fixtures/ota/fixture_ed.pub --mldsa-pubkey tests/fixtures/ota/fixture_mldsa65.pub --image tests/fixtures/ota/fixture_image.bin
python3 tools/sign_ota_manifest.py verify --artifact tests/fixtures/ota/artifact_ed25519.nxota --pubkey tests/fixtures/ota/fixture_ed.pub   # MF1 still verifies
```

Expected: both `cmp`s silent (seeded keys reproduce the committed pubs), `OK: version=7 … alg=hybrid-ed25519-mldsa65`, and the MF1 verify unchanged. Document all of this in `tests/fixtures/ota/README.md` (new section "Hybrid fixtures (PQC-4a)").

---

### Task 4: `ota_artifact.rs` parses `NXOTAMF2`

**Files:**
- Modify: `src/kernel/ota_artifact.rs`
- Test: `tests/kernel_unit_tests.rs` `ota_artifact_tests`

**Interfaces:**
- Produces: `ARTIFACT_MAGIC_V2`, `ARTIFACT_HEADER_BYTES_V2 = 25`, `ARTIFACT_TRAILER_BYTES_V2 = 3437`, `MLDSA65_SIG_BYTES = 3309`, `ALG_HYBRID_ED25519_MLDSA65 = 3`, `MAX_ARTIFACT_BYTES_ANY`; `ParsedArtifact { pq_key_id: u32, pq_signature: Option<&'a [u8]>, .. }`.

- [ ] **Step 1: Write the failing tests** (inside `mod ota_artifact_tests`)

```rust
    const ARTIFACT_HYBRID: &[u8] = include_bytes!("fixtures/ota/artifact_hybrid.nxota");
    const PUB_MLDSA: &[u8] = include_bytes!("fixtures/ota/fixture_mldsa65.pub");

    #[test]
    fn hybrid_fixture_parses_and_both_signatures_verify() {
        let a = parse_artifact(ARTIFACT_HYBRID).expect("hybrid fixture must parse");
        assert_eq!(a.key_id, 0xD604);
        assert_eq!(a.pq_key_id, 0xF706);
        assert_eq!(a.manifest_version, 7);
        assert_eq!(a.algorithm, ALG_HYBRID_ED25519_MLDSA65);
        assert_eq!(&a.target[..12], b"orangepi-5b\0");
        assert_eq!(compute_manifest_hash(a.payload, a.manifest_version), a.manifest_hash);
        use ed25519_dalek::{Signature, VerifyingKey};
        let vk = VerifyingKey::from_bytes(PUB_ED.try_into().unwrap()).unwrap();
        vk.verify_strict(&a.manifest_hash, &Signature::from_bytes(&a.signature))
            .expect("ed25519 half");
        let pq = a.pq_signature.expect("MF2 carries the ML-DSA half");
        assert_eq!(pq.len(), MLDSA65_SIG_BYTES);
        assert!(super::kernel_pqc_sig::verify_mldsa65(
            PUB_MLDSA.try_into().unwrap(),
            &a.manifest_hash,
            pq.try_into().unwrap()
        ), "openssl-signed ML-DSA half must verify with the RustCrypto crate");
        let mut h = Sha256::new();
        h.update(IMAGE);
        assert_eq!(&h.finalize()[..], &a.image_sha256[..]);
        assert_eq!(ARTIFACT_HYBRID.len(), ARTIFACT_HEADER_BYTES_V2 + a.payload.len() + ARTIFACT_TRAILER_BYTES_V2);
        assert!(ARTIFACT_HYBRID.len() <= MAX_ARTIFACT_BYTES_ANY);
    }

    #[test]
    fn mf1_artifact_has_no_pq_half() {
        let a = parse_artifact(ARTIFACT_ED).unwrap();
        assert_eq!(a.pq_key_id, 0);
        assert!(a.pq_signature.is_none());
    }

    #[test]
    fn mf2_rejects_wrong_algorithm_byte_and_mf1_rejects_hybrid_byte() {
        let mut bad = ARTIFACT_HYBRID.to_vec();
        bad[16] = ALG_ED25519;
        assert_eq!(parse_artifact(&bad).unwrap_err(), ArtifactParseError::UnsupportedAlgorithm);
        let mut bad = ARTIFACT_ED.to_vec();
        bad[16] = ALG_HYBRID_ED25519_MLDSA65;
        assert_eq!(parse_artifact(&bad).unwrap_err(), ArtifactParseError::UnsupportedAlgorithm);
    }

    #[test]
    fn mf2_rejects_trailing_garbage_truncation_and_last_byte_flip() {
        let mut v = ARTIFACT_HYBRID.to_vec();
        v.push(0);
        assert_eq!(parse_artifact(&v).unwrap_err(), ArtifactParseError::LengthMismatch);
        assert_eq!(
            parse_artifact(&ARTIFACT_HYBRID[..ARTIFACT_HYBRID.len() - 1]).unwrap_err(),
            ArtifactParseError::LengthMismatch
        );
        let mut v = ARTIFACT_HYBRID.to_vec();
        let last = v.len() - 1;
        v[last] ^= 0x01;
        assert_eq!(parse_artifact(&v).unwrap_err(), ArtifactParseError::ImageBindingMismatch);
        // bad MF2 magic
        let mut v = ARTIFACT_HYBRID.to_vec();
        v[7] = b'9';
        assert_eq!(parse_artifact(&v).unwrap_err(), ArtifactParseError::BadArtifactMagic);
    }
```

Add `ARTIFACT_HEADER_BYTES_V2, ARTIFACT_TRAILER_BYTES_V2, ALG_HYBRID_ED25519_MLDSA65, MLDSA65_SIG_BYTES, MAX_ARTIFACT_BYTES_ANY` to the module's `use super::ota_artifact::{…}` list.

- [ ] **Step 2: Run to verify it fails** — compile errors on the new items.

- [ ] **Step 3: Implement the dual-envelope parser**

Constants after `ALG_ECDSA_P256`:

```rust
/// PQC-4a (2026-10-11): hybrid envelope — Ed25519 AND ML-DSA-65 over the same
/// manifest hash (docs/superpowers/specs/2026-10-11-ota-hybrid-mldsa-design.md).
pub const ARTIFACT_MAGIC_V2: &[u8; 8] = b"NXOTAMF2";
/// 8 magic + 4 key_id + 4 version + 1 algorithm + 4 pq_key_id + 4 payload_len.
pub const ARTIFACT_HEADER_BYTES_V2: usize = 25;
/// FIPS 204 ML-DSA-65 signature size.
pub const MLDSA65_SIG_BYTES: usize = 3309;
/// 32 manifest_hash + 64 ed25519 + 3309 ml-dsa-65 + 32 image_sha256.
pub const ARTIFACT_TRAILER_BYTES_V2: usize = 32 + 64 + MLDSA65_SIG_BYTES + 32;
pub const ALG_HYBRID_ED25519_MLDSA65: u8 = 3;
/// Largest artifact either envelope can be: the fetch / `ota install` cap.
pub const MAX_ARTIFACT_BYTES_ANY: usize =
    ARTIFACT_HEADER_BYTES_V2 + MAX_MANIFEST_PAYLOAD + ARTIFACT_TRAILER_BYTES_V2;
```

`ParsedArtifact` gains, after `signature`:

```rust
    /// PQC-4a: ML-DSA-65 anchor slot named by an MF2 artifact (0 for MF1).
    pub pq_key_id: u32,
    /// PQC-4a: the 3309-byte ML-DSA-65 signature of an MF2 artifact.
    pub pq_signature: Option<&'a [u8]>,
```

Replace the body of `parse_artifact` with a magic dispatch:

```rust
pub fn parse_artifact(bytes: &[u8]) -> Result<ParsedArtifact<'_>, ArtifactParseError> {
    if bytes.len() < 8 {
        return Err(ArtifactParseError::TooShort);
    }
    let v2 = if &bytes[..8] == ARTIFACT_MAGIC {
        false
    } else if &bytes[..8] == ARTIFACT_MAGIC_V2 {
        true
    } else {
        return Err(ArtifactParseError::BadArtifactMagic);
    };
    let (header_len, trailer_len) = if v2 {
        (ARTIFACT_HEADER_BYTES_V2, ARTIFACT_TRAILER_BYTES_V2)
    } else {
        (ARTIFACT_HEADER_BYTES, ARTIFACT_TRAILER_BYTES)
    };
    if bytes.len() < header_len + trailer_len {
        return Err(ArtifactParseError::TooShort);
    }
    let key_id = read_u32_le(bytes, 8);
    let manifest_version = read_u32_le(bytes, 12);
    let algorithm = bytes[16];
    let (pq_key_id, payload_len) = if v2 {
        // MF2 exists for exactly one algorithm: the hybrid.
        if algorithm != ALG_HYBRID_ED25519_MLDSA65 {
            return Err(ArtifactParseError::UnsupportedAlgorithm);
        }
        (read_u32_le(bytes, 17), read_u32_le(bytes, 21) as usize)
    } else {
        if algorithm != ALG_ED25519 && algorithm != ALG_ECDSA_P256 {
            return Err(ArtifactParseError::UnsupportedAlgorithm);
        }
        (0, read_u32_le(bytes, 17) as usize)
    };
    if payload_len > MAX_MANIFEST_PAYLOAD {
        return Err(ArtifactParseError::PayloadTooLarge);
    }
    // Exact-length check: no truncation, no trailing garbage.
    if bytes.len() != header_len + payload_len + trailer_len {
        return Err(ArtifactParseError::LengthMismatch);
    }
    let payload = &bytes[header_len..header_len + payload_len];
    // … (payload checks unchanged: PAYLOAD_HEADER_BYTES, PAYLOAD_MAGIC, image hash, len, target, ts, notes) …
    let trailer = &bytes[header_len + payload_len..];
    let mut manifest_hash = [0u8; 32];
    manifest_hash.copy_from_slice(&trailer[..32]);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(&trailer[32..96]);
    let pq_signature = v2.then(|| &trailer[96..96 + MLDSA65_SIG_BYTES]);
    let image_at = if v2 { 96 + MLDSA65_SIG_BYTES } else { 96 };
    let mut image_sha256 = [0u8; 32];
    image_sha256.copy_from_slice(&trailer[image_at..image_at + 32]);
    // … digest + binding checks unchanged …
    Ok(ParsedArtifact { key_id, manifest_version, algorithm, payload, manifest_hash, signature, pq_key_id, pq_signature, image_sha256, image_len, target, timestamp_unix, notes })
}
```

Update the header comment with the MF2 table from the spec.

- [ ] **Step 4: Run the tests**

Run: `cargo test --locked --target <host> --test kernel_unit_tests ota_artifact_tests`
Expected: all pass (9 existing + 4 new). Fix every other constructor of `ParsedArtifact` if any (grep).

---

### Task 5: `ota.rs` verifies the hybrid; `crypto_backend.rs` registers the ML-DSA verifier

**Files:**
- Modify: `src/kernel/ota.rs`, `src/kernel/crypto_backend.rs`, `src/kernel/ota_doorbell.rs` (only the `SignedArtifact { … }` literal), `tests/kernel_unit_tests.rs` (`ota_real_tests`: `signed_artifact` helper + new tests; `reset_all` registers an ML-DSA verifier and provisions the anchor)

**Interfaces:**
- Consumes: Task 1 `pqc_sig::verify_mldsa65`, Task 2 anchor API, Task 4 parser fields.
- Produces: `SignatureAlgorithm::HybridEd25519MlDsa65 = 3`; `SignedArtifact { pq_key_id, pq_signature }`; `pub unsafe fn register_mldsa65_verifier(fn(&[u8; 1952], &[u8], &[u8; 3309]) -> bool) -> Result<(), BackendRegistrationError>`.

- [ ] **Step 1: Write the failing tests** (inside `mod ota_real_tests`)

Add fixtures and a host verifier:

```rust
    const ARTIFACT_V7_HYBRID: &[u8] = include_bytes!("fixtures/ota/ota2_v7_hybrid.nxota");
    const PUB_MLDSA: &[u8] = include_bytes!("fixtures/ota/fixture_mldsa65.pub");

    fn host_mldsa65_verify(pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
        super::kernel_pqc_sig::verify_mldsa65(pk, msg, sig)
    }
```

Extend `signed_artifact()` to map `ALG_HYBRID_ED25519_MLDSA65 => ota::SignatureAlgorithm::HybridEd25519MlDsa65` and to set `pq_key_id: parsed.pq_key_id, pq_signature: parsed.pq_signature`. Extend `reset_all()` to register `host_mldsa65_verify` via `ota::register_mldsa65_verifier` and to provision `PUB_MLDSA` with `security::provision_pq_anchor(KeyRole::OtaVerify, SLOT_OTA_VERIFY_MLDSA65, KeyAlgorithm::MlDsa65, PUB_MLDSA)`.

Tests:

```rust
    #[test]
    fn hybrid_artifact_verifies_and_stages() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        assert!(ota::verify_artifact(signed_artifact(ARTIFACT_V7_HYBRID), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::None));
        assert!(ota::stage_candidate(IMAGE));
    }

    fn with_flipped(bytes: &[u8], at: usize) -> Vec<u8> {
        let mut v = bytes.to_vec();
        v[at] ^= 0x01;
        v
    }

    #[test]
    fn hybrid_with_tampered_mldsa_signature_is_rejected() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        let a = super::ota_artifact::parse_artifact(ARTIFACT_V7_HYBRID).unwrap();
        // byte 100 of the ML-DSA signature: header 25 + payload + 32 + 64 + 100
        let at = 25 + a.payload.len() + 32 + 64 + 100;
        let tampered = with_flipped(ARTIFACT_V7_HYBRID, at);
        assert!(!ota::verify_artifact(signed_artifact(&tampered), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::SignatureMismatch));
        assert!(!ota::stage_candidate(IMAGE));
    }

    #[test]
    fn hybrid_with_tampered_ed25519_signature_is_rejected() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        let a = super::ota_artifact::parse_artifact(ARTIFACT_V7_HYBRID).unwrap();
        let at = 25 + a.payload.len() + 32 + 10;
        let tampered = with_flipped(ARTIFACT_V7_HYBRID, at);
        assert!(!ota::verify_artifact(signed_artifact(&tampered), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::SignatureMismatch));
    }

    #[test]
    fn hybrid_without_anchor_is_untrusted_key() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        security::__test_reset_registry();
        security::provision_trusted_key(KeyRole::OtaVerify, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519, PUB).unwrap();
        // no ML-DSA anchor provisioned
        assert!(!ota::verify_artifact(signed_artifact(ARTIFACT_V7_HYBRID), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::UntrustedKey));
    }

    #[test]
    fn hybrid_with_revoked_anchor_is_untrusted_key() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        security::revoke_key(security::SLOT_OTA_VERIFY_MLDSA65);
        assert!(!ota::verify_artifact(signed_artifact(ARTIFACT_V7_HYBRID), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::UntrustedKey));
    }

    #[test]
    fn hybrid_without_registered_verifier_is_backend_unavailable() {
        let _g = OTA_LOCK.lock().unwrap();
        reset_all();
        ota::__test_reset_backend_latches();
        unsafe { ota::register_ed25519_verifier(dalek_verify).unwrap() };
        // ML-DSA verifier deliberately NOT registered: the `ota-pqc`-off posture.
        assert!(!ota::verify_artifact(signed_artifact(ARTIFACT_V7_HYBRID), IMAGE));
        assert!(matches!(ota::snapshot().last_error, ota::OtaError::CryptoBackendUnavailable));
        // MF1 keeps working in that posture.
        assert!(ota::verify_artifact(signed_artifact(ARTIFACT_V7), IMAGE));
    }
```

(`signed_artifact` takes `&[u8]`; the `Vec` tampered copies borrow fine. Keep `reset_all`'s `__test_reset_backend_latches` before the registrations.)

- [ ] **Step 2: Run to verify it fails** — compile errors (`HybridEd25519MlDsa65`, `register_mldsa65_verifier`, new fields).

- [ ] **Step 3: Implement**

`ota.rs`:

```rust
pub enum SignatureAlgorithm {
    HmacSha256 = 0,
    Ed25519 = 1,
    EcdsaP256 = 2,
    /// PQC-4a (2026-10-11): NXOTAMF2 — Ed25519 AND ML-DSA-65 over the same
    /// manifest hash; both must verify.
    HybridEd25519MlDsa65 = 3,
}

pub struct SignedArtifact<'a> {
    …
    pub signature: [u8; 64],
    /// PQC-4a: ML-DSA-65 anchor slot (0 for MF1) and signature (None for MF1).
    pub pq_key_id: u32,
    pub pq_signature: Option<&'a [u8]>,
    pub image_sha256: [u8; 32],
}

/// PQC-4a: ML-DSA-65 verifier — message is the 32-byte manifest hash.
type MlDsa65Verifier = fn(
    public_key: &[u8; security::MLDSA65_PUBKEY_BYTES],
    message: &[u8],
    signature: &[u8; MLDSA65_SIG_BYTES],
) -> bool;
pub const MLDSA65_SIG_BYTES: usize = 3309;
static MLDSA65_VERIFIER_PTR: AtomicUsize = AtomicUsize::new(0);
static MLDSA65_BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);
```

`register_mldsa65_verifier` mirrors `register_ecdsa_p256_verifier`; `__test_reset_backend_latches` also resets the two new statics. `algorithm_supported` matches `Ed25519 | EcdsaP256 | HybridEd25519MlDsa65`; `to_key_algorithm(HybridEd25519MlDsa65) = Ed25519`; `verify_signature`'s match handles `SignatureAlgorithm::Ed25519 | SignatureAlgorithm::HybridEd25519MlDsa65` with the Ed25519 arm (classical half).

New helper:

```rust
/// PQC-4a: the ML-DSA-65 half of a hybrid artifact.  Looked up role-scoped
/// in the anchor store (no 1952-byte copy); `None` from the store means
/// unprovisioned / revoked / wrong role → UntrustedKey.
fn verify_pq_half(artifact: &SignedArtifact<'_>) -> Result<(), OtaError> {
    let Some(sig_bytes) = artifact.pq_signature else {
        return Err(OtaError::SignatureMismatch);
    };
    let Ok(sig) = <&[u8; MLDSA65_SIG_BYTES]>::try_from(sig_bytes) else {
        return Err(OtaError::SignatureMismatch);
    };
    let ptr = MLDSA65_VERIFIER_PTR.load(Ordering::Acquire);
    if ptr == 0 {
        return Err(OtaError::CryptoBackendUnavailable);
    }
    let verifier: MlDsa65Verifier = unsafe { core::mem::transmute(ptr) };
    match security::with_pq_anchor(
        security::KeyRole::OtaVerify,
        artifact.pq_key_id,
        security::KeyAlgorithm::MlDsa65,
        |pk| verifier(pk, &artifact.manifest_hash, sig),
    ) {
        None => Err(OtaError::UntrustedKey),
        Some(true) => Ok(()),
        Some(false) => Err(OtaError::SignatureMismatch),
    }
}
```

In `verify_artifact`, right after the classical `SignatureVerifyResult::Match => {}` arm's match statement:

```rust
    if matches!(artifact.algorithm, SignatureAlgorithm::HybridEd25519MlDsa65) {
        if let Err(e) = verify_pq_half(&artifact) {
            ARTIFACT_VERIFIED.store(false, Ordering::Release);
            STAGE.store(OtaStage::Failed as u8, Ordering::Release);
            set_error(e);
            return false;
        }
    }
```

Order note (UntrustedKey before BackendUnavailable in the test expectations): check the anchor first, then the verifier pointer — reorder `verify_pq_half` so `with_pq_anchor` is consulted before `ptr == 0` is tested but the closure returns `Option<bool>` only when a verifier exists: simplest is to load `ptr` first and, if zero, still look the anchor up (`.is_none() → UntrustedKey`) before returning `CryptoBackendUnavailable`. The test `hybrid_without_registered_verifier_is_backend_unavailable` provisions the anchor, so both orders satisfy the tests; keep UntrustedKey-first for parity with the classical path.

`crypto_backend.rs`:

```rust
/// PQC-4a (2026-10-11): ML-DSA-65 verifier for the hybrid OTA envelope.
#[cfg(feature = "ota-pqc")]
pub fn mldsa65_verify(public_key: &[u8; 1952], message: &[u8], signature: &[u8; 3309]) -> bool {
    crate::kernel::pqc_sig::verify_mldsa65(public_key, message, signature)
}
```

and in `init_crypto_backends`: `#[cfg(feature = "ota-pqc")] let _ = crate::kernel::ota::register_mldsa65_verifier(mldsa65_verify);`.

`ota_doorbell.rs` literal: add `pq_key_id: parsed.pq_key_id, pq_signature: parsed.pq_signature,` and the algorithm arm `ota_artifact::ALG_HYBRID_ED25519_MLDSA65 => ota::SignatureAlgorithm::HybridEd25519MlDsa65,` (Task 6 finishes the doorbell).

- [ ] **Step 4: Run the OTA tests and the gates**

Run: `cargo test --locked --target <host> --test kernel_unit_tests ota_` and `cargo check --locked --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features`
Expected: all `ota_artifact_tests` + `ota_real_tests` pass; both builds green.

---

### Task 6: Doorbell cap and log line, build-time anchor, Make target, QEMU scenario

**Files:**
- Modify: `src/kernel/ota_doorbell.rs` (`MAX_ARTIFACT_BYTES`, manifest log line), `build.rs`, `src/main.rs` (provisioning block), `Makefile` (`test-ota-delivery` env), `tools/qemu_harness/scenarios/ota_delivery.py`

- [ ] **Step 1: Make the scenario fail first**

Edit `ota_delivery.py`: serve a temp dir containing `fixture_image.bin`, `artifact_hybrid.nxota` and a generated `artifact_hybrid_tampered.nxota` (copy with byte `25 + payload_len + 32 + 64 + 100` flipped, where `payload_len = struct.unpack_from("<I", data, 21)[0]`); run

```python
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_hybrid_tampered.nxota /fixture_image.bin",
                    expect=r"ota fetch: failed", timeout=300)
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_hybrid.nxota /fixture_image.bin",
                    expect=r"ota: candidate staged slot=B version=7", timeout=300)
            con.run("ota status", expect=r"OTA stage=pending-boot", timeout=60)
```

and assert `con.assert_transcript(r"verify_artifact rejected \(signature mismatch\)", …)`, `con.assert_transcript(r"ota doorbell: manifest v7 .*alg=hybrid-ed25519-mldsa65", …)`, keep the BCB check. Run `make test-ota-delivery`.
Expected: FAIL — the kernel has no anchor yet (`verify_artifact rejected (untrusted key)` on the good artifact) and no `alg=` in the log line.

- [ ] **Step 2: Implement**

`ota_doorbell.rs`: `pub const MAX_ARTIFACT_BYTES: usize = ota_artifact::MAX_ARTIFACT_BYTES_ANY;` (comment: PQC-4a, MF2 trailer is 3437 B). Log line:

```rust
    uart.write_line(&format!(
        "ota doorbell: manifest v{} key={:#x} target={} image={} B alg={}",
        parsed.manifest_version, parsed.key_id, target, image.len(), algorithm_label(parsed.algorithm)
    ));
```

with `fn algorithm_label(alg: u8) -> &'static str { match alg { ota_artifact::ALG_ED25519 => "ed25519", ota_artifact::ALG_ECDSA_P256 => "ecdsa-p256", ota_artifact::ALG_HYBRID_ED25519_MLDSA65 => "hybrid-ed25519-mldsa65", _ => "?" } }`.

`build.rs`: next to the other `rerun-if-env-changed` lines add `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH`; `let ota_mldsa_path = parse_env_string("NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH").unwrap_or_default();` and `let ota_mldsa_const = embed_optional_file(&manifest_dir, &ota_mldsa_path, "OTA_MLDSA65_PUBKEY");` emitted into the generated file beside `{fs_seed_const}`.

`main.rs`, after the role-key loop's closing brace and before `kernel::ota::lock_ota();`:

```rust
    // PQC-4a (2026-10-11): ML-DSA-65 OTA trust anchor (slot 0xF706) from the
    // build-time raw public-key file — the post-quantum half of hybrid
    // NXOTAMF2 artifacts.  DEV/TEST path like the Ed25519 role keys above;
    // production anchors come from the RFC 0002 OTP ceremony.
    if let Some(pk) = kernel::branding::OTA_MLDSA65_PUBKEY {
        match kernel::security::provision_pq_anchor(
            kernel::security::KeyRole::OtaVerify,
            kernel::security::SLOT_OTA_VERIFY_MLDSA65,
            kernel::security::KeyAlgorithm::MlDsa65,
            pk,
        ) {
            Ok(()) => uart.write_line("key-role ota-verify provisioned (slot 0xf706, ml-dsa-65, build env)"),
            Err(e) => uart.write_line(&alloc::format!(
                "key-role ota-verify ml-dsa-65 provisioning REFUSED: {:?}",
                e
            )),
        }
    }
```

`Makefile` `test-ota-delivery`: add `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH=tests/fixtures/ota/fixture_mldsa65.pub \` to the build env and update the comment (hybrid artifact + tampered refusal; `test-net-routing` keeps MF1 = N-1 evidence).

- [ ] **Step 3: Run**

Run: `make test-ota-delivery` and `make test-net-routing`
Expected: both PASS; the delivery transcript shows the tampered refusal and `alg=hybrid-ed25519-mldsa65`.

---

### Task 7: Docs, compliance and full verification

**Files:**
- Modify: `docs/architecture/persisted-formats.md` (entry 4), `docs/security/KEY_ROLES.md` (row 0xF706 + `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH`), `docs/compliance/CRYPTO_MODULE_STATEMENT.md` (§2.1 row 13, §8 phase 4 row), `docs/compliance/SOUP_ANNOTATIONS.yaml` (ml-dsa + each new crate), `docs/compliance/risks.yaml` (R-035), `docs/compliance/RISK_REGISTER.md`, `docs/compliance/UCF_CONTROLS.yaml` (CR-007), `SECURITY.md` (OTA bullet), `AGENTS.md` (OTA line in Security considerations)

- [ ] **Step 1: Update the documents**, then `python3 tools/compliance/generate_soup.py && python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check && python3 tests/python/test_ucf_export.py && python3 tools/docs/doc_truth.py --check`.

- [ ] **Step 2: Full verification (fresh)**

```bash
cargo fmt --check
cargo check --locked --target aarch64-unknown-none
cargo check --locked --target aarch64-unknown-none --no-default-features
cargo clippy --locked --target aarch64-unknown-none --bins -- -D clippy::correctness
cargo test --locked --target $(rustc -vV | sed -n 's/^host: //p') --tests --no-fail-fast
cargo deny check licenses bans sources
python3 tools/ci/check_tree_hygiene.py
make test-ota-delivery
make test-net-routing
```

Expected: all green; `cargo deny check advisories` stays the known pre-existing failure.
