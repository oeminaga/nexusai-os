# SP-2 Engineering Spec: CR-006 Hardware Key Wrap

**UCF Control:** CR-006 (Hardware-rooted Key Wrap / Key Storage)
**Status:** Decision-ready engineering spec — implementation gated on D1–D3
**Owner:** Cryptography lead
**Reviewers:** Security architect, Hardware lead, Compliance officer
**Frameworks:** NIST SP 800-57 (Key Management); FIPS 140-3 §6.1; ISO 27001 A.5.30, A.8.24;
IEC 81001-5-1 §5.5.6; FDA Premarket Cybersecurity §VI.D; EO 14028 §4.

---

## 1. Goal

All long-term keys (AES master key, signing keys, HMAC roots, BAA-scoped per-tenant keys)
MUST be wrapped using a hardware root of trust (HW RoT). Software-only key storage is
**forbidden in HIPAA mode** (`security_config::is_hipaa_mode() == true`).

A "long-term key" is any key whose lifetime spans more than one boot cycle. Per-session
or per-message ephemeral keys are out of scope.

The hardware root MUST:

- generate keys whose private material never leaves the device boundary
- enforce policy (PCR-binding, optional auth) before unsealing
- survive power-cycle without losing sealed material
- expose an attestation surface (so a customer can verify in deployment)

---

## 2. Hardware Option Matrix

The control is hardware-dependent. Pick exactly ONE primary backend per deployment target;
others may be optional secondary backends. The default column reflects the path we will
implement first.

| Target | HW root required | TPM 2.0 | ARM TrustZone TBB | Apple Secure Enclave | YubiHSM 2 |
|---|---|---|---|---|---|
| Workstation / x86 (Linux, Windows) | Yes | **DEFAULT** | n/a | n/a | optional |
| Workstation / Apple Silicon | Yes | n/a | optional | **DEFAULT** | optional |
| ARM SBC (Raspberry Pi 4/5, RK3588) | Yes | optional via i2c add-on | **DEFAULT** | n/a | optional |
| Embedded medical device (RK3588-class) | Yes | optional | **DEFAULT** | n/a | optional |
| Cloud (containerized inference / ingest) | Yes | n/a (no TPM in container) | n/a | n/a | use cloud KMS (AWS KMS / GCP KMS / Azure Key Vault) |

**Cloud note:** the term "HW RoT" extends to cloud KMS because the customer's threat model
is "is the key ever in software memory I control?" — answer is no in both TPM and KMS cases.

---

## 3. API Surface (Rust trait)

The kernel exposes a single trait. All backends implement it. This is the only surface
the rest of the kernel (FHIR, audit, webhook, vault) is permitted to call.

```rust
pub trait KeyStore {
    /// Seal `key` so it can only be unsealed when device state matches `pcr_policy`.
    /// Returns an opaque `Wrapped` blob safe to store on plaintext disk.
    fn seal(&self, key: &[u8], pcr_policy: PcrPolicy) -> Result<Wrapped, Error>;

    /// Unseal a previously-sealed blob. Backend verifies current PCR state matches
    /// `pcr_state` (caller-supplied for testability); returns the raw key bytes
    /// in a Zeroize'd container.
    fn unseal(&self, wrapped: &Wrapped, pcr_state: &PcrState) -> Result<Key, Error>;

    /// Re-wrap with a new policy or freshly-generated wrap key. Old `Wrapped` becomes
    /// invalid; return value is the new blob. Used by KEY-002 rotation.
    fn rotate(&self, wrapped: &Wrapped) -> Result<Wrapped, Error>;

    /// Permanently destroy the wrap key bound to this `Wrapped`. Post-eviction the
    /// key is unrecoverable even with a valid PCR state.
    fn evict(&self, wrapped: &Wrapped) -> Result<(), Error>;
}
```

Supporting types:

```rust
pub struct PcrPolicy {
    pub selection: BitSet<u32>,        // which PCRs (0..23 for TPM 2.0)
    pub expected_digest: [u8; 32],     // PCR composite SHA-256
    pub auth: Option<AuthPolicy>,      // optional PIN / biometric / quorum
}
pub struct PcrState { pub digest: [u8; 32] }
pub struct Wrapped(pub Vec<u8>);       // backend-defined opaque blob
pub struct Key(pub zeroize::Zeroizing<Vec<u8>>);
```

**Why this trait?** it lets the integration tests run with a software stub (dev mode)
and against real hardware unchanged. No `unsafe` is required at the trait level.

---

## 4. PCR Binding Policy

For TPM 2.0 backends. Equivalent measurement registers exist for ARM TBB (measurement-
of-boot table) and Apple SE (Secure Enclave Boot Policy hash); the binding semantics are
analogous.

| PCR | Measures | Bind in dev | Bind in prod |
|---|---|---|---|
| 0 | SRTM (firmware code) | yes | yes |
| 1 | Firmware config | no | optional |
| 2 | Option ROMs (drivers) | yes | yes |
| 3 | Option ROM config | no | optional |
| 4 | Bootloader code | yes | yes |
| 5 | Bootloader config / GPT | no | optional |
| 6 | Platform-specific events | no | no |
| 7 | Secure-boot policy | no | **yes** |
| 8 | Kernel image (IMA-EVM) | no | optional |
| 9 | Initrd | no | optional |
| 14 | Root partition dm-verity root | no | optional |
| 23 | Debug override | no | no (must be 0) |

**Decision: bind to {0, 2, 4, 7} for production; {0, 2, 4} for dev.**

Rationale:

- {0, 2, 4} guarantees firmware + option ROMs + our bootloader are unchanged. Sufficient
  for development workstations where secure-boot policy is allowed to vary.
- Adding 7 in production guarantees the secure-boot policy hasn't been disabled; this is
  the single highest-leverage anti-tamper PCR (an attacker who turns secure-boot off
  cannot unseal any production key).
- We deliberately exclude PCR 8/9 from the default policy because kernel updates would
  invalidate every sealed key. Use IMA-EVM (separate path) for kernel-content integrity;
  use BOOT-001's signature chain for kernel-trust verification.
- PCR 14 (dm-verity root) MAY be added once UPD-001 stabilizes the rootfs hash format;
  not in the v1 policy because frequent rootfs updates would force re-sealing.

---

## 5. Sealing Wire Format

```
+--------+--------+----------------+--------------+--------------+
| ver:1  | bid:1  | policy_hash:32 | sealed:N     | auth_tag:32  |
+--------+--------+----------------+--------------+--------------+
```

| Field | Size | Definition |
|---|---|---|
| `version` | 1 byte | 0x01 for v1; 0x02..0xFF reserved |
| `backend_id` | 1 byte | 0x01 TPM2; 0x02 ARM TBB; 0x03 Apple SE; 0x04 YubiHSM2; 0x05 cloud KMS |
| `policy_hash` | 32 bytes | SHA-256 of canonical `PcrPolicy` encoding |
| `sealed_blob` | N bytes | backend-opaque payload (TPM2 sealed object, KMS ciphertext, etc.) |
| `auth_tag` | 32 bytes | HMAC-SHA256 over (`policy_hash` ‖ `sealed_blob`), keyed by a TPM-bound HMAC key |

The HMAC key itself is non-exportable (TPM2 `restricted | sign | sensitiveDataOrigin`)
and is never visible to software. This belt-and-suspenders design defends against:

- Wire-level tampering of `sealed_blob` (HMAC fails)
- Policy-substitution attacks where an attacker replaces a strict policy with a relaxed
  one before unseal (HMAC over `policy_hash` fails)

Canonical `PcrPolicy` encoding for `policy_hash`: little-endian u32 selection bitmap ‖
expected_digest ‖ optional auth-policy DER (zero-length if absent).

---

## 6. Migration Plan (software-stored keys → hardware-wrapped)

We currently store keys in software (`SecureVault`, `crypto::*` static state). The
migration is staged to keep the system bootable at every step.

**Phase 1 — dual-write (4 weeks).**
- New keys: `seal()` to hardware AND `SecureVault.put()`
- Read path still uses `SecureVault.get()`
- Add `keystore_mismatch_total` metric incremented when seal/unseal round-trip differs
- Telemetry must show 0 mismatches for ≥7 contiguous days before Phase 2

**Phase 2 — switch reads (2 weeks).**
- Read path: try `unseal()`, fall back to `SecureVault.get()` on failure (with metric)
- Continue dual-write
- Telemetry must show 0 software-fallback events for ≥7 days

**Phase 3 — drop software path (1 week).**
- Delete `SecureVault::get` / `SecureVault::put` for long-term keys; retain it only for
  per-session ephemeral state
- `cargo deny` lint rule: forbid `SecureVault` import in modules that handle long-term keys
- Run `rg "SecureVault::put|SecureVault::get" src/` — must return empty for the long-term
  key set

**Rollback:** if Phase 2 telemetry shows hardware unseal failure rate >0.1%, revert to
Phase 1, root-cause, retry. Do not advance with hardware unreliability.

---

## 7. Test Plan (per backend)

Tests live in `tests/keystore_<backend>_tests.rs`. Hardware-required tests are gated
behind `#[cfg(feature = "hw-tpm2")]` etc. so CI on dev laptops still passes.

| ID | Test | Pass criterion |
|---|---|---|
| KS-T01 | Round-trip seal → unseal | bytes match exactly |
| KS-T02 | Tampered `policy_hash` (flip 1 bit) | unseal returns `Error::AuthTagMismatch` |
| KS-T03 | Tampered `sealed_blob` (flip 1 bit) | unseal returns `Error::AuthTagMismatch` |
| KS-T04 | PCR mismatch (extend a bound PCR with garbage) | unseal returns `Error::PolicyFailed` |
| KS-T05 | Eviction: post-evict unseal | `Error::EvictedOrUnknown` |
| KS-T06 | Rotate: old wrapped invalid, new wrapped valid | both expected behaviors |
| KS-T07 | Concurrent unseal under load (16 threads × 1000 ops) | no data races, no panics |
| KS-T08 | Backend unavailable (TPM disabled in BIOS) | fail-closed in HIPAA mode |
| KS-T09 | Cross-backend rejection (TPM blob → ARM TBB unseal) | `Error::WrongBackend` |
| KS-T10 | Power-cycle persistence | unseal across reboot recovers exact bytes |

CI integration: KS-T01..KS-T05, KS-T06, KS-T08, KS-T09 run on every PR using a software
stub backend. KS-T07 runs nightly. KS-T10 runs on the hardware-in-loop rig weekly.

---

## 8. Audit + Telemetry

Every `seal`/`unseal`/`rotate`/`evict` call logs to `AUDIT_LOG`:

```
AuditEntry {
    timestamp: <atomic tick>,
    user_id: <caller>,
    action: AuditAction::KeyStoreOp(KsAction::Seal | Unseal | Rotate | Evict),
    resource: "keystore:<backend_id>:<key_id>",
    result: AuditResult::{Success, Failure(error_code)},
    data_hash: 0,                 // never include key material, including hashes of it
}
```

`key_id` is the SHA-256 of the wrapped blob's `policy_hash` field, NOT of the key. This
gives operators a stable identifier for diagnosing rotation events without leaking
correlation against the actual key value.

Telemetry counters (Prometheus/OTel format):
- `keystore_seal_total{backend}`
- `keystore_unseal_total{backend, result}`
- `keystore_rotate_total{backend}`
- `keystore_evict_total{backend}`
- `keystore_pcr_mismatch_total{backend}` (sentinel: anomalous if >0 outside a planned update)

---

## 9. Failure Modes

| Mode | Detection | Response |
|---|---|---|
| TPM not present (HIPAA mode) | enumeration at boot | refuse to start; emit POST error to console + remote attestation endpoint |
| TPM not present (dev mode) | enumeration at boot | warn; load software stub; mark device as "dev-only" in attestation |
| PCR drift after kernel update | unseal fails KS-T04 | trigger rotation procedure (KEY-002); do not auto-relax policy |
| TPM hardware failure (e.g., bad I2C) | repeated unseal timeout | escalate to recovery: customer uses recovery key shares (M-of-N from KEY-002) |
| Policy substitution attempt | HMAC tag fails | log + alert; possible compromise — invoke incident response (the incident-response procedure (cyber risk R-012)) |
| Backend driver bug returns wrong bytes | seal→unseal mismatch metric | refuse to advance to Phase 2; pin to Phase 1 dual-write |

**Fail-closed policy:** in HIPAA mode, every error in this module aborts the requesting
operation. There is no "best effort" key access. Audit logs continue using a
TPM-resident HMAC key that is provisioned at first boot (or device refuses to boot).

---

## 10. Implementation Effort

12–15 person-days **per backend**, in suggested order:

1. TPM 2.0 (highest install base; enables x86 workstation deployment)
2. ARM TBB (medical-device path; gates RK3588 product)
3. Apple Secure Enclave (Apple Silicon dev workstations)
4. Cloud KMS (containerised inference; enables backend services)

Total for all four: 50–60 person-days. The trait abstraction and software stub are
shared (~5 person-days, included in the TPM line).

---

## 11. Decision Points (BLOCK implementation)

These are product / architecture decisions required before code lands:

**D1 — Highest-priority target?**
Default recommendation: **ARM TBB on RK3588** because the medical-device deployment is
the regulatory critical path. Workstation TPM 2.0 is second; Apple SE third; cloud KMS
fourth.
Decision owner: Product + Security architect.
Required artifacts before coding: target hardware in lab, signed NDA with vendor
(Rockchip BSP), datasheet for TBB firmware version.

**D2 — TPM 2.0 binding library?**
Options:
- (a) Use Rust crate `tss-esapi` (mature, ~25k lines, links against `tpm2-tss` C library)
- (b) Roll a minimal subset (only commands we need: `TPM2_CC_CreatePrimary`, `_Create`,
  `_Load`, `_Unseal`, `_PolicyPCR`, `_FlushContext`)
Recommendation: **(a) `tss-esapi`** for v1; revisit (b) only if dependency footprint or
CVE history becomes a problem.
Decision owner: Cryptography lead.

**D3 — Cloud KMS path: same trait or separate?**
Cloud KMS does not have PCRs. Options:
- (a) Implement `KeyStore` for KMS; treat `pcr_policy` as `IamPolicy` internally; trait
  surface unchanged
- (b) Separate `RemoteKeyStore` trait; force all callers to switch on deployment type
Recommendation: **(a)** — keeps callers simple; the `PcrState` argument becomes a unit
type for the KMS backend. Document the policy-translation rule in the KMS impl.
Decision owner: Security architect + Cloud platform lead.

---

## 12. Acceptance Criteria

CR-006 evidence_artifacts (per `UCF_CONTROLS.yaml`) MUST exist:

- [ ] `src/kernel/crypto/keystore.rs` — `KeyStore` trait + at least one real backend
- [ ] `src/kernel/crypto/keystore_tpm2.rs` (or `_tbb.rs` if D1 = ARM)
- [ ] Tests KS-T01..KS-T10 passing on real hardware-in-loop CI
- [ ] `docs/compliance/specs/SP2-CR006-key-wrap.md` (this file) signed off by reviewers
- [ ] First key ceremony executed per `KEY_CEREMONY.md` with witness-signed log
- [ ] Migration Phase 3 complete: no software-key code path remains for long-term keys
- [ ] Audit log contains at least one entry of each `KsAction` variant from real ops
- [ ] Telemetry dashboard live; `keystore_pcr_mismatch_total == 0` for ≥30 days

When all boxes are checked, CR-006 status moves from `planned` to `implemented` in
`UCF_CONTROLS.yaml` and the corresponding row in `READINESS_ASSESSMENT.md` flips green.

---

## 13. References

- NIST SP 800-57 Part 1 Rev. 5 — Recommendation for Key Management
- TCG TPM 2.0 Library Specification — Part 1 Architecture, Part 3 Commands
- Arm Trusted Base System Architecture — TBSA-CLIENT 1.0
- Apple Platform Security Guide — Secure Enclave (current revision)
- AWS KMS Cryptographic Details — current
- IEC 81001-5-1 §5.5.6 — Secure storage of confidential data
- FDA Premarket Cybersecurity Guidance §VI.D — Cryptographic Module Use
- EO 14028 §4 — Software Supply Chain Security (links to SLSA)
