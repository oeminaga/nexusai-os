# OTA Artifacts Signed with Hybrid Ed25519 + ML-DSA-65 — PQC phase 4a

Date: 2026-10-11
Status: draft for review. Implementation proceeds in the working tree
(nothing committed) under the operator's "continue" after PQC phases 1–3;
every design choice below is reversible and listed for review.
Scope: a second OTA artifact envelope (`NXOTAMF2`) that carries an Ed25519
signature **and** an ML-DSA-65 (FIPS 204) signature over the same manifest
hash, a 1952-byte ML-DSA trust anchor beside the 32-byte key registry, the
kernel verifier, the host signing tool, committed fixtures, host tests, the
QEMU delivery scenario and the compliance paperwork.
Out of scope: the payload format (`NXOTAPL1` stays; `NXOTAPL2` is the OTA
workstream's D7/D8), the RK3588 boot header (4b), signed config / pin files /
policy manifests / attestation quotes (4c), on-device ML-DSA *signing*
(never: devices only verify), and a "post-quantum required" policy that
refuses `NXOTAMF1` (follow-up; N-1 rule first).

## Problem (evidence-backed)

`docs/compliance/CRYPTO_MODULE_STATEMENT.md` §8 phase 4 and risk R-035
(forge-later): every OTA artifact is verified by one fixed 64-byte Ed25519
or ECDSA P-256 signature over a 32-byte manifest hash (`src/kernel/ota_artifact.rs:16-39`,
`src/kernel/ota.rs:144-173`). NIST IR 8547 deprecates both in 2030 and
disallows them in 2035; a device fielded in 2026 is still verifying updates
then, and an OTA root key is the one key an attacker can forge *later* to
own a fleet. Hybrid Ed25519 + ML-DSA-65 is CNSA 2.0's and the statement's
chosen shape: the classical half keeps today's assurance, the ML-DSA half
survives a quantum adversary, and both must verify.

Verified against d85d9fa (2026-10-11):

- `ota_artifact.rs`: no format-version field; magic is the only
  discriminant; `ParsedArtifact.signature: [u8; 64]`; exact-length check.
- `ota.rs`: `SignatureAlgorithm { HmacSha256 = 0, Ed25519 = 1, EcdsaP256 = 2 }`;
  verifier function pointers typed `fn(&[u8; 32], &[u8; 32], &[u8; 64]) -> bool`;
  `verify_artifact` looks the key up role-scoped via
  `security::find_key_for_role(KeyRole::OtaVerify, key_id, alg)`; no audit
  rows (the doorbell audits).
- `security.rs`: every slot is `TrustedKey { material: [u8; 32] }`,
  `provision` rejects any other length, lookups copy by value.
- `crypto_backend.rs` registers the two verifiers at boot; `main.rs`
  provisions role keys from 64-hex build envs; path-based secrets use
  `build.rs::embed_optional_file` → `branding::<CONST>: Option<&[u8]>`.
- `tools/sign_ota_manifest.py` writes `NXOTAMF1` with pyca `cryptography`
  (no ML-DSA there); host OpenSSL 3.6.2 generates deterministic ML-DSA-65
  keys from a seed (`-pkeyopt hexseed:`) and signs/verifies raw messages.
- The RustCrypto `ml-dsa` crate 0.1.1 is `no_std`, Apache-2.0 OR MIT,
  MSRV 1.85, FIPS 204 final; `VerifyingKey::<MlDsa65>::decode`,
  `Signature::decode -> Option`, `verify_with_context(msg, ctx, &sig) -> bool`;
  sizes 1952 / 3309.
- Host tests: `ota_artifact_tests` (parser + fixture signature checks),
  `ota_real_tests` (real `ota.rs` with fixtures `ota2_*`), registry tests.
  QEMU: `test-ota-delivery` fetches `artifact_ed25519.nxota` (v7) and checks
  the BCB; `test-net-routing` fetches the same artifact (N-1 coverage).

## Wire format `NXOTAMF2` (normative)

| offset | size | field |
|---|---|---|
| 0 | 8 | magic `NXOTAMF2` |
| 8 | 4 | `key_id` — Ed25519 registry slot (0xD604), little-endian |
| 12 | 4 | `manifest_version` — anti-rollback floor (unchanged semantics) |
| 16 | 1 | `algorithm` — **3 = HybridEd25519MlDsa65**, the only value accepted in MF2 |
| 17 | 4 | `pq_key_id` — ML-DSA-65 anchor slot (0xF706) |
| 21 | 4 | `payload_len` |
| 25 | N | payload — `NXOTAPL1` today (any future payload magic is orthogonal) |
| 25+N | 32 | `manifest_hash` = SHA-256(version_BE4 ‖ len_BE8 ‖ payload) (unchanged) |
| 57+N | 64 | Ed25519 signature over `manifest_hash` (RFC 8032, as MF1) |
| 121+N | 3309 | ML-DSA-65 signature over `manifest_hash` (FIPS 204 pure mode, empty context) |
| 3430+N | 32 | `image_sha256` — last, as in MF1 |

Total `25 + N + 3437` bytes, exact (no trailing bytes). `NXOTAMF1` keeps
its layout and remains accepted (N-1 rule of `docs/architecture/persisted-formats.md`);
an MF1 artifact with algorithm byte 3, or an MF2 artifact with any other
algorithm byte, is `UnsupportedAlgorithm`.

## Verification semantics

Both signatures must verify over the same 32-byte `manifest_hash`:

1. Structural checks and the anti-rollback floor as today.
2. Ed25519 half: role-scoped lookup of `key_id` in the 32-byte registry,
   existing verifier. Failure → `SignatureMismatch`; unknown key →
   `UntrustedKey`; no verifier → `CryptoBackendUnavailable`.
3. ML-DSA half: role-scoped lookup of `pq_key_id` in the **anchor store**
   (below); the ML-DSA verifier; same error mapping. The anchor lookup
   never copies the 1952 bytes (closure access).
4. Image binding as today.

Error enum `OtaError` is unchanged (it is persisted; no new variant).

With the Cargo feature `ota-pqc` off, no ML-DSA verifier is registered, so
every MF2 artifact fails closed with `CryptoBackendUnavailable` while MF1
keeps working — that is the kill switch.

## Design

### 1. `src/kernel/pqc_sig.rs` — pure ML-DSA-65 verification (new, feature `ota-pqc`)

```rust
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const MLDSA65_SIG_BYTES: usize = 3309;
/// FIPS 204 ML-DSA-65, pure mode, empty context. Any decode failure → false.
pub fn verify_mldsa65(pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool;
```

Leaf module (`ml-dsa` crate only), mounted by `tests/kernel_unit_tests.rs`.
Evidence: a cross-implementation known-answer fixture produced by OpenSSL
3.6.2 (`tests/fixtures/pqc/mldsa65_kat.{pub,msg,sig}`) must verify; a
flipped signature bit, a flipped message byte and a different key must not.

### 2. `src/kernel/security.rs` — ML-DSA anchor store

- `KeyAlgorithm::MlDsa65 = 3`, label `"ml-dsa-65"`.
- `SLOT_OTA_VERIFY_MLDSA65: u32 = 0xF706`.
- `PqAnchor { key_id, algorithm, role, material: [u8; 1952] }`,
  `PQ_ANCHOR_COUNT = 1`, held inside `KeyRegistry` next to `slots` (the
  global registry grows by 1.96 KB; the spin lock, the `locked` latch and
  the revocation bitmask are shared: anchor `i` uses bit `SLOT_COUNT + i`).
- `provision_pq_anchor(role, key_id, algorithm, material) -> Result<(), ProvisionError>`
  (`BadLength` unless 1952 bytes, `AllZero`, `Locked`, `UnknownSlot`, `RoleMismatch`).
- `with_pq_anchor<R>(role, key_id, algorithm, f: impl FnOnce(&[u8; 1952]) -> R) -> Option<R>`
  (`None` when unprovisioned, revoked, wrong role/algorithm).
- `revoke_key(key_id)` and `is_key_revoked` cover anchors; `registry_status()`
  returns `[SlotStatus; REGISTRY_STATUS_COUNT]` (`SLOT_COUNT + PQ_ANCHOR_COUNT`)
  with the anchor's SHA-256[..4] fingerprint (public material);
  `__test_reset_registry` clears it.

### 3. `src/kernel/ota.rs` and `src/kernel/crypto_backend.rs`

- `SignatureAlgorithm::HybridEd25519MlDsa65 = 3`; `algorithm_supported`
  accepts it; `to_key_algorithm(Hybrid) = Ed25519` (classical-half lookup).
- `SignedArtifact` gains `pq_key_id: u32` and `pq_signature: Option<&'a [u8]>`.
- `type MlDsa65Verifier = fn(&[u8; 1952], &[u8], &[u8; 3309]) -> bool`,
  `register_mldsa65_verifier` with the same one-shot latch and `lock_ota`
  semantics, reset in `__test_reset_backend_latches`.
- `verify_artifact`: after the classical half matches and the algorithm is
  Hybrid, run the ML-DSA half as in *Verification semantics*.
- `crypto_backend.rs`: `#[cfg(feature = "ota-pqc")] mldsa65_verify` wraps
  `pqc_sig::verify_mldsa65`; `init_crypto_backends` registers it.

### 4. `src/kernel/ota_artifact.rs`

`parse_artifact` dispatches on the magic. `ParsedArtifact` gains
`pq_key_id: u32` (0 for MF1) and `pq_signature: Option<&'a [u8]>` (3309-byte
slice for MF2, `None` for MF1). New constants `ARTIFACT_MAGIC_V2`,
`ARTIFACT_HEADER_BYTES_V2 = 25`, `ARTIFACT_TRAILER_BYTES_V2 = 3437`,
`ALG_HYBRID_ED25519_MLDSA65 = 3`, `MLDSA65_SIG_BYTES = 3309`, and
`MAX_ARTIFACT_BYTES_ANY = 25 + MAX_MANIFEST_PAYLOAD + 3437` for the fetch cap.
All existing MF1 checks and tests stay byte-for-byte.

### 5. Doorbell, provisioning, tool, fixtures, scenario

- `ota_doorbell.rs`: `MAX_ARTIFACT_BYTES = ota_artifact::MAX_ARTIFACT_BYTES_ANY`
  (also the `ota install` file cap); algorithm 3 maps to the hybrid variant;
  the manifest line gains `alg=<ed25519|ecdsa-p256|hybrid-ed25519-mldsa65>`.
- `build.rs`: env `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH` (raw 1952-byte
  file, repo-relative or absolute like the other `*_PATH` envs) →
  `embed_optional_file(…, "OTA_MLDSA65_PUBKEY")` → `branding::OTA_MLDSA65_PUBKEY`.
  `main.rs` provisions it into slot 0xF706 after the Ed25519 role keys and
  before `lock_registry()`, printing
  `key-role ota-verify provisioned (slot 0xf706, ml-dsa-65, build env)`.
- `tools/sign_ota_manifest.py`: `keygen --algorithm ml-dsa-65 [--seed]`
  (OpenSSL `genpkey -algorithm ML-DSA-65 [-pkeyopt hexseed:…]`, raw `.pub`
  = SPKI DER minus its 22-byte prefix), `sign --key ed.pem --mldsa-key
  mldsa.pem` (writes MF2; ML-DSA signature via `openssl pkeyutl -sign
  -rawin` over the 32-byte digest), `verify … --mldsa-pubkey mldsa.pub`.
  Requires OpenSSL ≥ 3.5 on the signing host (checked, clear error).
- Fixtures (committed, public-by-construction dev keys): Ed25519 seed
  `0101…01` (existing QEMU key) and `0404…04` (existing `ota2` key); ML-DSA-65
  seed `0505…05` → `tests/fixtures/ota/fixture_mldsa65.pub`;
  `artifact_hybrid.nxota` (v7, `fixture_image.bin`, target `orangepi-5b`),
  `ota2_v7_hybrid.nxota` (over `ota2_image.bin`), and the KAT triple under
  `tests/fixtures/pqc/`. README documents regeneration.
- `make test-ota-delivery`: builds with the ML-DSA anchor path, serves the
  hybrid artifact plus a copy with one flipped ML-DSA signature byte; the
  tampered fetch must be refused (`signature mismatch`), the good one staged
  at version 7 with `alg=hybrid-ed25519-mldsa65`; BCB check unchanged.
  `test-net-routing` keeps the MF1 artifact (N-1 evidence).

### 6. Compliance and docs

`docs/architecture/persisted-formats.md` entry 4 (MF2 + N-1 statement),
`docs/security/KEY_ROLES.md` row 0xF706, `CRYPTO_MODULE_STATEMENT.md` (§2.1
row 13 ML-DSA-65, §8 phase 4 → "OTA done; boot / config / pins / manifests /
attestation remain"), SOUP annotations for every new crate, R-035 re-score,
UCF CR-007 note.

## Validation matrix

| Input | Result |
|---|---|
| MF2, both signatures valid | verified, staged |
| MF2, ML-DSA signature tampered | `SignatureMismatch` |
| MF2, Ed25519 signature tampered | `SignatureMismatch` |
| MF2, anchor not provisioned or revoked | `UntrustedKey` |
| MF2, `ota-pqc` off (no verifier) | `CryptoBackendUnavailable` |
| MF2 with algorithm ≠ 3, MF1 with algorithm 3 | parse `UnsupportedAlgorithm` |
| MF2 truncated / trailing byte / last byte flipped | parse `LengthMismatch` / `ImageBindingMismatch` as MF1 |
| MF1 Ed25519 / P-256 | unchanged |
| Anchor material 1951 bytes or all-zero | `BadLength` / `AllZero` |

## Risks and rollback

- `ml-dsa` 0.1 is pre-1.0; the API surface used is three calls. It brings
  `crypto-common` 0.2, `hybrid-array` 0.4 and `signature` 3 beside the
  existing 0.1 / 0.2 / 2 versions (cargo-deny warns on duplicates, does not
  fail).
- ML-DSA-65 verification runs on core 0's 4 MiB boot stack (`ota fetch` /
  `ota install` are synchronous CLI paths); the crate's working set is a few
  tens of KB. The 1 MiB boot-skeleton stack is a 4b concern.
- Rollback: build without `ota-pqc` (MF2 refused, MF1 unchanged) or keep
  signing MF1; no on-disk state changes.
