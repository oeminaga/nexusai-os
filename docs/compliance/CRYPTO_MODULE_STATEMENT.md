# Cryptographic Module Statement

**Document ID:** CR-007
**UCF Control:** CR-007
**Version:** 1.2
**Date:** 2026-12-03 (v1.0: 2026-05-06; v1.1: 2026-10-10)
**Status:** Active
**Owner:** Security Engineering
**Frameworks:** SOC 2 CC6.1, ISO/IEC 27001:2022 A.8.24, FDA premarket cybersecurity guidance §VI.E, NIST SP 800-140-series, FIPS 140-3 / 180-4 / 186-5 / 197 / 203 / 204 / 205

---

## 1. Purpose

This document is the authoritative statement of every cryptographic module embedded in NexusAI OS. For each algorithm, it records:

- The implementation (library + version) used.
- FIPS 140-3 (CMVP) validation status.
- The rationale for using a non-FIPS-validated module where applicable.
- Algorithm strength, key sizes, rotation policy, and audit hooks.
- Side-channel posture and quantum-resistance roadmap.
- Migration path to FIPS-validated modules for federal-customer deployments.

The document satisfies:

- **SOC 2 CC6.1** — encryption of data at rest and in transit must be documented with key management.
- **ISO/IEC 27001 A.8.24** — use of cryptography must be governed by a policy that addresses algorithms, key sizes, lifecycle, and roles.
- **FDA premarket cybersecurity guidance §VI.E** — cryptographic algorithms used to protect data and software integrity must be enumerated.
- **NIST SP 800-140-series** — derived test requirements for cryptographic modules.

---

## 2. Cryptographic module inventory

### 2.1 Inventory table

| # | Algorithm | Implementation | FIPS 140-3 status | Rationale | Reference |
|---|-----------|----------------|-------------------|-----------|-----------|
| 1 | AES-256-GCM | `aes-gcm` 0.10 (RustCrypto) | Not FIPS-validated | Modern, widely-reviewed Rust implementation; pure Rust avoids C-FFI attack surface. Migration path: `aws-lc-rs` (FIPS-validated AWS-LC fork) or `openssl-fips` (OpenSSL FIPS 3.0 module) when a customer requires CMVP. | `src/kernel/crypto.rs`, `Cargo.toml` |
| 2 | HMAC-SHA-256 | `hmac` 0.12 + `sha2` 0.10 (RustCrypto) | Not FIPS-validated | Same. | `src/kernel/crypto.rs` |
| 3 | PBKDF2-HMAC-SHA-256 | `pbkdf2` 0.12 (RustCrypto) | Not FIPS-validated | Same. | `src/kernel/crypto.rs` |
| 4 | ChaCha20-Poly1305 | `chacha20poly1305` (RustCrypto) | Not FIPS-validated | Used in TLS / cloud-storage paths. FIPS 140-3 IG D.M (2023) approves ChaCha20-Poly1305 with caveats; not yet in initial CMVP scope for this product. | `src/kernel/cloud_storage.rs` |
| 5 | Ed25519 / EdDSA | `ed25519-dalek` 3 (RustCrypto); `ed25519-compact` in the RK3588 boot skeleton | Not FIPS-validated | FIPS 186-5 approves EdDSA; the crate is not CMVP-certified. Classical half of default hybrid artifact signatures. Standalone Ed25519 SSH/TLS identities, config and migration artifacts are allowed only in an explicit N-1 migration build. | `src/kernel/crypto_backend.rs`, `src/kernel/ota.rs`, `src/kernel/sshd.rs`, `src/kernel/identity_material.rs`, `boot/rk3588-skeleton/src/verify.rs` |
| 6 | ECDSA P-256 | `p256` 0.13 (RustCrypto) | Not FIPS-validated | FIPS 186-4 / 186-5 approved curve; the RustCrypto crate itself is not CMVP-certified. SMART-on-FHIR ES256 JWTs, TLS identity / CertificateVerify (both directions), second OTA signing slot; P-256 ECDH only in the outbound TLS client after HelloRetryRequest. | `src/kernel/smart_auth.rs`, `src/kernel/tls_cv_verify.rs`, `src/kernel/tls_client.rs`, `src/kernel/ota.rs` |
| 7 | SHA-256 / SHA-512 | `sha2` 0.10 (RustCrypto) | Not FIPS-validated | FIPS 180-4 approved algorithm; the RustCrypto crate itself is not CMVP-certified. | various (`crypto.rs`, `audit.rs` for signing chains, `ssh*.rs`, `tls*.rs`) |
| 8 | RNG: ChaCha20 DRBG seeded from RK3588 TRNG_NS / ARM FEAT_RNG | src/kernel/rng/ (drbg.rs, health.rs, policy.rs, jitter.rs) + src/drivers/trng_rk3588.rs | Hardware: NIST SP 800-90A DRBG (vendor claim — to be confirmed at platform-qualification time) | SHA-256 reseed extractor, fast key erasure; SP 800-90B RCT/APT on every hardware byte; long-term keys fail closed (RNG-001/002/003). | `src/kernel/rng/mod.rs` |
| 9 | CRC-32 (IEEE 802.3) | built-in | n/a (not cryptographic) | Used only for the audit-log `data_hash` field; never relied upon for security or integrity. | `src/kernel/audit.rs` |
| 10 | X25519 (RFC 7748) key agreement | `x25519-dalek` 3 (dalek-cryptography) | Not FIPS-validated (SP 800-186 lists Curve25519; the crate is not CMVP-certified) | Classical half of the SSH/TLS hybrids. Standalone X25519 is confined to an explicit migration build; HPKE/ECH uses ML-KEM-768 by default and MIoT v1 is refused. Quantum-vulnerable on its own — see §8. | `src/kernel/tls.rs`, `src/kernel/tls_client.rs`, `src/kernel/miot.rs` |
| 11 | ML-KEM-768 (FIPS 203) key encapsulation | `ml-kem` 0.2 (RustCrypto): via the vendored `sunset` `mlkem` feature for SSH (Cargo feature `ssh-pqc`) and directly from `src/kernel/tls_pqc.rs` for TLS (Cargo feature `tls-pqc`), both default-on. SHA3 / SHAKE (FIPS 202) via `sha3` + `keccak`. | Not FIPS-validated (no CMVP-validated pure-Rust ML-KEM exists yet) | Post-quantum half of the SSH `mlkem768x25519-sha256` (PQC-1) and TLS 1.3 `X25519MLKEM768` (PQC-3, RFC 10024) hybrid key exchanges. Hybrid, never PQ-only, per CNSA 2.0 and NIST IR 8547 (hybrids are exempt from the 2035 disallowance). Coins come from the kernel DRBG; the FIPS 203 §7.2 encapsulation-key check is enforced on every received key; the ML-KEM keypair is the client's and lives for one key exchange. | `third_party/sunset/src/kex.rs`, `src/kernel/tls_pqc.rs`, `src/kernel/tls.rs`, `src/kernel/tls_client.rs`, `Cargo.toml` (`ssh-pqc`, `tls-pqc`) |
| 13 | ML-DSA-65 (FIPS 204) sign + verify | `ml-dsa` 0.1 (RustCrypto) via `src/kernel/pqc_sig.rs`; available in every build | Not FIPS-validated (no CMVP-validated pure-Rust ML-DSA exists yet) | Required for default SSH/TLS authentication, hybrid OTA and v3 verified boot, NXSC/ZTPN/ZTRV v2, net-policy and sandbox manifests, attestation and SMART-on-FHIR. Role-scoped public anchors live at 0xF706–0xF70C; private identity keys are provisioned separately. Cross-implementation evidence: OpenSSL ML-DSA vectors, mTLS and SSH wire tests. | `src/kernel/pqc_sig.rs`, `src/kernel/identity_material.rs`, `src/kernel/sshd.rs`, `src/kernel/ota.rs`, `tests/fixtures/pqc/` |
| 12 | RSA-PSS-SHA256 (verify only) | `rsa` 0.9 (RustCrypto) | Not FIPS-validated | Outbound TLS client verifies a server's RSA CertificateVerify only (§2.2); the device holds no RSA private key, so the crate's open timing-side-channel advisory (RUSTSEC-2023-0071, private-key operations) does not reach an exploitable path — recorded in the SOUP register and re-evaluated at every SOUP review. | `src/kernel/tls_client.rs`, `src/kernel/x509_spki.rs` |

### 2.2 Forbidden algorithms

The following algorithms are explicitly **not used** by NexusAI OS:

- **MD5** — collision-broken; not in codebase.
- **SHA-1** — collision-broken; not in codebase. (Some legacy interop targets may compute SHA-1 fingerprints for X.509 certificate display only; never for security decisions.)
- **DES / 3DES** — disallowed by NIST SP 800-131A; not in codebase.
- **RC4** — disallowed; not in codebase.
- **RSA signing / RSA key transport** — not used. RSA *verification* is used by the outbound TLS client and by the scoped exceptions below. The outbound TLS 1.3 client verifies a server's RSA-PSS-SHA256 CertificateVerify (`src/kernel/tls_client.rs`, crate `rsa` 0.9) and refuses moduli below 2048 bits (`x509_spki::MIN_RSA_MOD_BITS`, the size public endpoints present; NIST SP 800-131A Rev. 2 permits 2048-bit verification through 2030). RSASSA-PKCS1-v1_5 is refused in CertificateVerify (RFC 8446 §4.4.3). Any RSA *signing* key introduced later shall be ≥ 3072 bits per NIST SP 800-57 Part 1 Rev. 5.
- **CBC-mode AES without an authenticated MAC** — not used; AES-GCM (AEAD) is used everywhere.

**Scoped exception — Wi-Fi 802.1X on the Orange Pi 5 Plus (2026-12-17, owner decision).** WPA2/WPA3-Enterprise needs what the network's RADIUS server speaks, so the `wifi-rtl8852be` station (Orange Pi 5 Plus images only) carries, for the 802.1X exchange and nothing else:

- a **TLS 1.2** client (`src/drivers/wifi_tls12.rs`): ECDHE (X25519, P-256) with AES-128/256-GCM only, RFC 5746 required, extended master secret offered, no resumption or renegotiation. The server chain must validate (`x509_chain`, classical algorithms allowed on this path only) to a CA the operator installs, with the server name the operator gives, at the device clock. The kernel's own TLS stays TLS 1.3 + ML-KEM/ML-DSA; nothing else can reach this client.
- **RSA PKCS#1 v1.5 signing and ECDSA P-256 signing** with the operator's EAP-TLS client key (2048–4096-bit RSA), in CertificateVerify.
- **MD4, single DES and SHA-1 inside EAP-MSCHAPv2** (`src/drivers/wifi_mschapv2.rs`), the inner method of PEAPv0, exactly as RFC 2759 / RFC 3079 fix them; they run only inside the server-authenticated TLS tunnel. EAP-TLS needs none of them.

Host-tested against OpenSSL (`tests/wifi_eap_tests.rs`); never run against a production RADIUS server or on the board.

**Scoped exception — remote medical servers (2026-12-23, owner decision).** Hospital FHIR and HL7 v2 servers present RSA or ECDSA certificates and most know no hybrid key exchange. A connection to a server an Admin entered with `medical remote add` (`src/kernel/med_remote_svc.rs`), and no other, therefore also offers:

- **X25519 and P-256 key exchange**, after X25519MLKEM768, which stays first and is used when the server knows it;
- **ECDSA and RSA-PSS server signatures**, and classical signatures in a certificate chain that ends at the CA the Admin named. The certificate or CA fingerprint is required; there is no permissive mode;
- an **ECDSA P-256 client certificate** and an **ES384 signature** (P-384, `p384` crate) on the SMART Backend Services assertion, with keys made on the device for this purpose only.

It is TLS 1.3 in every case. The build-wide `ALLOW_CLASSICAL` is not touched: a host test (`tests/tls_client_certverify.rs`) checks that a session without this policy still offers ML-KEM and ML-DSA only. QEMU-tested against OpenSSL on the host; never run on the board or against a hospital's server.

**Extended to sending results (2026-12-23, owner decision).** `medical send` may use the same algorithms, under the same rules: only for a destination an Admin entered with `medical send add` and a certificate or CA fingerprint, X25519MLKEM768 offered first, TLS 1.3 in every case, no permissive mode. Its client certificate and ES384 assertion keys are made on the device for sending and are separate from those of `medical remote`. The exception reaches no other connection. Tested on the host and in QEMU against test servers from this repository (2026-12-23), with made-up data and in test mode only; production mode not tested end to end; no real EHR, 11073 device or board.

**Scoped exception — access tokens from a hospital's SMART server (2026-12-23, owner decision).** Hospital authorization servers sign access tokens with RSA or ECDSA. The FHIR patient routes therefore verify, on such a token and nothing else (`src/kernel/smart_sig.rs`):

- **RS256 and RS384** (RSASSA-PKCS1-v1_5 with SHA-256 / SHA-384, 2048–4096-bit keys, crate `rsa`), **ES384** (ECDSA P-384 with SHA-384, crate `p384`) and **ML-DSA-65**;
- only under public keys from a settings file that carries the default hybrid Ed25519 + ML-DSA-65 signature of the ConfigVerify role. The token cannot choose its algorithm: each key has one.

Verification only; the device signs no token. The connection itself stays TLS 1.3 with the default hybrid key exchange and mutual authentication, so a forged classical signature alone opens nothing. Tested on the host against the Python `cryptography` package and a Keycloak server, and in QEMU; never on the board.

---

## 3. FIPS 140-3 designation policy

### 3.1 Current default

The current default cryptographic backend is the **RustCrypto** family of pure-Rust crates (`aes-gcm`, `hmac`, `sha2`, `pbkdf2`, `chacha20poly1305`, `ed25519-dalek`, `p256`, `x25519-dalek`, `ml-kem`, and `rsa` for verification only). These crates are not CMVP-validated.

**This is sufficient for HIPAA, SOC 2, and ISO 27001 compliance**, all of which require encryption of PHI / sensitive data at rest and in transit but do not specifically require FIPS 140-3 / CMVP validation.

### 3.2 Customers requiring CMVP

Customers with the following requirements **do** require CMVP-validated modules and cannot deploy the default backend:

- **U.S. Federal contracts** governed by FISMA / FedRAMP (NIST SP 800-53 SC-13 control).
- **Department of Defense** contracts (DoD CIO memoranda; CNSS-CIO instruction 11/2018).
- **VA / DoD healthcare workloads** subject to FedRAMP High.
- **Some state Medicaid / CMS contracts** that incorporate FedRAMP requirements.
- **Customers in regulated jurisdictions** (Canadian GC, Australian DTA, UK NCSC) that mandate FIPS-validated crypto for federal data.

### 3.3 Migration path to FIPS-validated modules

Two primary migration paths exist:

| Option | Backend | CMVP Cert | Pros | Cons |
|--------|---------|-----------|------|------|
| A | `aws-lc-rs` (AWS Libcrypto for Rust) | AWS-LC has CMVP cert #4759 / #4631 (FIPS 140-3 Level 1) | Rust-friendly API; actively maintained by AWS; covers AES-GCM, HMAC, ECDSA, EdDSA, PBKDF2, RSA. | C dependency in build; may require platform-specific build flags on bare-metal AArch64. |
| B | `openssl-fips` 3.0 (OpenSSL FIPS provider) | CMVP cert #4282 | Industry-standard; widest algorithm coverage; long support runway. | Heavier C dependency; OpenSSL FIPS provider configuration is non-trivial; build-system burden on a `no_std` bare-metal target. |

**Implementation plan (deferred until first federal customer):**

1. Introduce a Cargo feature flag, e.g. `crypto_backend_fips`, in `Cargo.toml`.
2. Behind that flag, swap the RustCrypto crate dependencies for `aws-lc-rs` (preferred). **Corrective note (2026-10-10 review):** `crypto_backend.rs` is a set of free functions over fixed-size key / signature types, not a trait, and most call sites (`tls.rs`, `tls_client.rs`, `hpke.rs`, `miot.rs`, `smart_auth.rs`, `signed_conf_format.rs`, `tls_pinfile.rs`, the vendored `sunset`) bind their crate directly. Introducing the backend seam (trait over KEM / signature / AEAD with slice-based inputs) is part of this step, not a precondition that is already met.
3. Build the FIPS variant against the bare-metal target with the FIPS provider statically linked.
4. Re-run the validation suite (`cargo test-host` + `cargo check`).
5. Document the FIPS-mode self-tests (POST) that the FIPS provider runs at startup (per FIPS 140-3 IG 7.10).
6. Obtain customer sign-off on the CMVP certificate number(s) and FIPS-validated boundary.

A backend seam of that shape is the architectural lever that makes both this migration and the post-quantum migration in §8 tractable; it does not exist yet, and §8 phases 3–4 are where it gets built.

---

## 4. Algorithm strength

| Property | Value | Notes |
|----------|-------|-------|
| Symmetric block cipher | AES-256 | 256-bit key; FIPS 197. |
| Symmetric AEAD mode | GCM (96-bit IV, 128-bit tag) | NIST SP 800-38D. |
| Stream cipher AEAD (TLS / cloud) | ChaCha20-Poly1305 | RFC 8439. |
| MAC | HMAC-SHA-256 | RFC 2104; FIPS 198-1; 256-bit key. |
| Hash | SHA-256 / SHA-512 | FIPS 180-4. |
| Password / KDF | PBKDF2-HMAC-SHA-256 | ≥ **600 000** iterations (OWASP 2023 recommendation); 128-bit unique salt per credential. |
| Asymmetric signature | Ed25519 + ML-DSA-65 | Default hybrid artifact signatures and ML-DSA-65 protocol authentication. Standalone Ed25519 is migration-only and quantum-vulnerable (§8 phase 4). |
| Key agreement (classical) | X25519 (RFC 7748) | Classical half of default SSH/TLS hybrids; standalone X25519 and the MIoT envelope are migration-only or refused. Quantum-vulnerable on its own (§8 phase 3). |
| Key agreement (post-quantum hybrid) | ML-KEM-768 + X25519 (SSH `mlkem768x25519-sha256`; TLS 1.3 `X25519MLKEM768`) | SSH (PQC-1) and TLS (PQC-3), both 2026-10-10. ML-KEM-768 is NIST security category 3; SSH hashes both halves, TLS feeds their concatenation to HKDF-Extract, so breaking the exchange requires breaking both. |
| Asymmetric signature (smartcard / PIV) | ECDSA P-256 (FIPS 186-4 / 186-5) | 256-bit. |
| RSA (verify only) | RSA-PSS-SHA256 (`rsa` 0.9) | Outbound TLS server CertificateVerify; modulus ≥ 2048 bits; PKCS#1 v1.5 refused in CertificateVerify. RSASSA-PKCS1-v1_5 with SHA-256/384 only for SMART access tokens (section 2.2). Any RSA signing key: ≥ 3072 bits. |
| SHA-1, MD5 | **not used** | Forbidden. |

All symmetric algorithms use 256-bit keys for a 128-bit post-quantum security margin (Grover's algorithm halves symmetric strength).

---

## 5. Key sizes and rotation

| Use | Algorithm | Key size | Rotation policy |
|-----|-----------|---------:|-----------------|
| Data-at-rest encryption (PHI on local storage) | AES-256-GCM | 256 bit | Per-tenant key per provisioned device; rotation procedure per **KEY-002** (planned in SP-2) — no later than 12 months or upon trigger event (suspected key compromise, departing privileged operator, customer offboarding). |
| Webhook signing (outbound HMAC) | HMAC-SHA-256 | 256 bit | Per-customer secret; rotation TBD (target: 90-day rotation with 14-day overlap window). |
| Password derivation | PBKDF2-HMAC-SHA-256 | 256-bit output, 128-bit salt | Per-user; salt regenerated on every password change. |
| Token signing (planned) | Ed25519 | 256 bit | Per-deployment; rotated at every major release or upon suspicion of compromise. |
| Cloud storage envelope encryption | AES-256-GCM (DEK) wrapped under tenant KEK | DEK 256, KEK 256 | DEK rotated per-object; KEK rotated annually or per KEY-002 trigger. |
| TLS 1.3 session keys | derived via TLS handshake | 256 bit | Per-session (ephemeral); not stored. |
| SSH host key | ML-DSA-65 (Ed25519 migration only) | 32-byte private seed; 1952-byte public key | Per-deployment; rotated at major release. |
| SSH session keys | `mlkem768x25519-sha256` hybrid KEX → chacha20-poly1305@openssh.com / aes256-ctr | ephemeral (ML-KEM-768 encapsulation key 1184 B, ciphertext 1088 B; X25519 32 B) | Per key exchange; the ML-KEM keypair is generated by the client for one exchange and never persisted on the device; re-key per sunset policy (KEYS-8). |

The full key-management lifecycle (generation, distribution, storage, use, rotation, revocation, archival, destruction) is documented under **KEY-002** (with CR-006 for the hardware key wrap) in `UCF_CONTROLS.yaml`.

---

## 6. Side-channel posture

### 6.1 Constant-time operations

- RustCrypto crates use the `subtle` crate for constant-time equality comparison. This is used in:
  - HMAC tag verification (`crypto.rs`).
  - GCM authentication-tag verification (within `aes-gcm`).
  - Ed25519 / ECDSA scalar comparisons (within `ed25519-dalek` / `p256`).
- Password-equality / authentication-token comparisons in `rbac.rs` use the constant-time comparator from RustCrypto.

### 6.2 Timing-oracle prevention

- `edgeos_check_permission` performs a registry lookup *and* a dummy PBKDF2 evaluation when the user-id is unknown, so that the wall-clock time of an authentication failure does not reveal whether the user-id exists (Group F security fix, 2026-03-14).
- The HMAC verify path always processes the full input length, never short-circuits.

### 6.3 Key zeroization

- All key material zeros on drop via the `Zeroize` trait. The `SecureVault` type explicitly implements `Zeroize + Drop` so the underlying `key: [u8; 32]` array is zeroed on drop (Group H security fix).
- AES-GCM keys, HMAC keys, PBKDF2-derived material, and Ed25519 / ECDSA private keys are all zeroized.

### 6.4 Power / electromagnetic side channels

Not in current threat model — NexusAI OS targets clinical environments with physical access controls, not adversaries with side-channel measurement equipment in proximity to the device. If the threat model expands (e.g., portable diagnostic tools deployed in the field), this section will be revisited and side-channel-resistant hardware crypto accelerators (e.g., ARM CryptoCell) shall be considered.

---

## 7. Random nonce uniqueness

AES-GCM nonces are 12 bytes (96 bit), generated from `crate::kernel::rng::getrandom` (ChaCha20 DRBG seeded from hardware entropy; see §2.1 row 8).

- Birthday-bound collision risk after ≈ 2⁴⁸ encryptions per key (≈ 280 trillion). NIST SP 800-38D §8.3 requires < 2³² invocations per key with random nonces; we comply with substantial margin.
- Per-key encryption counter is monitored; key rotation under KEY-002 ensures we never approach the bound.
- Wire format: `[nonce:12] || [ciphertext+tag:N+16]` (verified by unit tests).

If a deterministic-IV mode is ever needed (e.g., for de-duplication), AES-GCM-SIV (`aes-gcm-siv` crate) shall be evaluated and added to this document.

---

## 8. Quantum-resistance roadmap

**Status (2026-12-03, PQC-1 + PQC-3 + PQC-4):** default SSH uses `mlkem768x25519-sha256` with `ssh-mldsa-65` host/user authentication; default TLS uses `X25519MLKEM768` with ML-DSA-65 CertificateVerify, and HPKE/ECH uses ML-KEM-768. OTA, RK3588 verified boot (lab-only), signed config (`NXSC` v2), pins/revocations (`ZTPN`/`ZTRV` v2), network/sandbox manifests (v2), attestation quotes and SMART-on-FHIR assertions all require their ML-DSA-65 component by default. `NEXUSAI_ALLOW_CLASSICAL=1` is an explicit whole-image N-1 migration exception, never a negotiation-triggered fallback. MIoT v1 and RSA/P-256 USB CMS recipient mode are refused by default pending PQ peer formats; AES-256 encrypted USB export remains available. Symmetric algorithms (AES-256, ChaCha20-Poly1305, SHA-2, SHA-3, HMAC) retain ≥ 128-bit security under Grover's algorithm and need no migration. This is not a CMVP validation, external security audit, board-verification, or production-readiness claim.

**Standards landscape:**

- **FIPS 203 / 204 / 205** (ML-KEM, ML-DSA, SLH-DSA) — final since August 2024; HQC selected as the backup KEM in March 2025.
- **NIST IR 8547** (transition schedule) — quantum-vulnerable public-key algorithms at 112-bit security (RSA-2048, P-256) are *deprecated* after 2030 and every quantum-vulnerable public-key algorithm is *disallowed* after 2035; hybrid modes are exempt as long as the post-quantum component is approved.
- **RFC 10024** (August 2026) — hybrid key agreement for TLS 1.3; `X25519MLKEM768` is the only "Recommended = Y" group and is what browsers, CDNs and OpenSSL ≥ 3.5 negotiate by default (the host clients of `make test-medical-e2e` already offer it).
- **draft-ietf-sshm-mlkem-hybrid-kex / OpenSSH 10.0** (April 2025) — `mlkem768x25519-sha256` is OpenSSH's default key exchange.
- **CNSA 2.0** — hybrid or PQ-only key establishment and signatures for national-security systems, with software and firmware signing expected to move first.

**Migration plan (ordered; each phase is its own change with its own evidence):**

| Phase | Scope | Status | Evidence |
|---|---|---|---|
| 1 | SSH key agreement and identity → `mlkem768x25519-sha256` + `ssh-mldsa-65`, both default; classical KEX and Ed25519 are migration-only. | **Implemented 2026-12-03.** | Sunset's full authenticated hybrid KEX tests, ML-DSA wire/tamper tests, and `make test-sshd-pqc` for network negotiation/refusal (stock OpenSSH does not supply an ML-DSA login client). |
| 2 | Posture: this statement (v1.1), risk **R-035** (harvest-now-decrypt-later / forge-later), SOUP rows for `ml-kem`, `kem`, `hybrid-array`, `sha3`, `keccak`, and a `deny.toml` dependency graph that covers optional-feature crates. | **Done 2026-10-10.** | `python3 tools/compliance/ucf_export.py --check`, `tools/compliance/generate_soup.py`, `cargo deny check licenses bans sources`. |
| 3 | TLS key agreement, identity and ECH → `X25519MLKEM768` + ML-DSA-65 CertificateVerify + ML-KEM-768 HPKE, all default; classical negotiation is migration-only. | **Implemented 2026-12-03.** | `make test-medical-e2e`, real client/server key-schedule tests, 30 outbound TLS tests including OpenSSL ML-DSA mTLS, and HPKE/ECH host tests. |
| 4 | Signature agility → hybrid Ed25519 + ML-DSA-65 (FIPS 204). **4a (OTA) implemented 2026-10-11, default-only 2026-12-03:** `NXOTAMF2` artifacts carry both signatures over the manifest hash, verified against the Ed25519 slot 0xD604 and the 1952-byte ML-DSA-65 anchor 0xF706 (`security.rs` post-quantum store; `ota.rs`; `crypto_backend.rs`; pure `pqc_sig.rs`). `NXOTAMF1` is refused by default because the shared non-domain-separated digest would otherwise let its Ed25519 half be re-wrapped without ML-DSA; `NEXUSAI_OTA_ALLOW_CLASSICAL=1` is the explicit N-1 migration override. `sign_ota_manifest.py` requires `--mldsa-key` and emits MF2 by default; `--allow-classical` is required for MF1. Feature `ota-pqc` is default-on. **4b (verified boot) implemented 2026-10-11, default in skeleton image recipes since 2026-12-03, lab-only:** v3 4096-byte header (`boot/rk3588-skeleton/src/verify.rs`) with both signatures over SHA-256("NXKL3SIG" ‖ magic ‖ version ‖ algorithm ‖ key_id ‖ pq_key_id ‖ image_version ‖ image_size ‖ image_sha256) — envelope + algorithm + key ids are inside the digest, so v2/v3 halves cannot re-wrap. `SKELETON_VERIFIED_BOOT=pq` accepts v3 only; `=1` permits v2/v3 migration and `=0` explicitly disables verification. `sign_boot_image.py` requires `--mldsa-key` by default and `--allow-classical` for v2. A v3 is never accepted on one half (`PqKeyNotPinned` without an anchor). Board verification (EL3 MMU-off alignment / stack / timing) pending. **4c–4e (implemented 2026-12-03):** NXSC/ZTPN/ZTRV v2, net-policy and sandbox v2 manifests, attestation quotes, SSH/TLS identity and SMART-on-FHIR now carry ML-DSA-65 by default. SLH-DSA remains a long-archive candidate; hardware-rooted key ceremonies and independent review remain release gates. | **4a–4e implemented; 4b lab-only, board-verification pending.** | `make test-ota-delivery` (tampered ML-DSA half refused, hybrid staged) + `make test-net-routing` (MF1 accepted only in its explicit migration build) + host tests `ota_artifact_tests`, `ota_real_tests`, `key_registry_tests`, `pqc_sig_tests` (OpenSSL vector); 4b: `skeleton_verify_tests` (real `verify.rs`, OpenSSL-signed ML-DSA fixture, tamper / re-wrap / wrong-anchor / policy cases), `tests/python/test_sign_boot_image.py`, three cross-built skeleton variants (plain 41.6 KB, verified-boot 157.9 KB, verified-boot-pq 175.0 KB flat). |
| 5 | CMVP: adopt a validated ML-KEM / ML-DSA module (e.g. AWS-LC) through the backend seam of §3.3 once a federal customer requires it. | Deferred (same trigger as §3.2). | — |

**Certificate service (2026-12-25).** The board listener of `server/certsvc` offers X25519MLKEM768 first and serves an ML-DSA-65 certificate (rustls with aws-lc-rs), so a default device build can fetch its trust bundle. The certificate a device presents there is still ECDSA P-256: the device's proof of identity on this connection is classical, while the key exchange, the server's identity and the signature on the bundle are post-quantum or hybrid.

**Rules that apply to every phase:** hybrid first (classical + PQ; never PQ-only before the 2035 disallowance forces it); a new algorithm enters behind a Cargo feature that is default-on with a documented kill switch; each algorithm gets a SOUP row, a known-answer test in `crypto_kat.rs` where the crate exposes a vector API, and an end-to-end negotiation test against an independent implementation (OpenSSH / OpenSSL); the post-quantum half of a hybrid is generated per session and never persisted.

**Note on the v1.0 text (2026-05-06):** it planned to "monitor until 2027–2028". By October 2026 the TLS hybrid is an RFC, the SSH hybrid is OpenSSH's default and the device's own test clients offer both, so phases 1–2 were pulled forward. v1.0 also stated that a `crypto_backend.rs` trait makes backends swappable; it does not exist (see §3.3), and building that seam is work inside phases 3–4.

---

## 9. Audit logging of cryptographic operations

Every cryptographic key use is logged to the HIPAA audit log (`AUDIT_LOG`) per **LOG-001**:

- The `data_hash` field of an audit entry is a CRC-32 of the data **footprint**, not the plaintext, and never carries PHI.
- Crypto-key references are logged by opaque key-id, never by raw key bytes.
- Key generation, key rotation, key deletion, and key-use-failure events are all distinct `AuditAction` variants.

See `src/kernel/audit.rs` and `docs/compliance/UCF_CONTROLS.yaml` (LOG-001).

---

## 10. Verification and self-tests

| Test | Scope | Status |
|------|-------|--------|
| Known-answer tests (KAT) — AES-GCM | RFC 7714 / NIST CAVP vectors | On-device POST (src/kernel/crypto_kat.rs) + upstream suites. |
| Known-answer tests — HMAC-SHA-256 | RFC 4231 vectors | On-device POST (src/kernel/crypto_kat.rs) + upstream suites. |
| Known-answer tests — PBKDF2-HMAC-SHA-256 | RFC 6070 vectors | Provided by upstream `pbkdf2` test suite. |
| Wire-format integration tests | `[nonce:12] || [ciphertext+tag]` round-trip | Local tests in `tests/kernel_unit_tests.rs`. |
| RNG health (planned RNG-002, SP-2) | Repeated-output / stuck-bit detector | Implemented, fail-closed for long-term keys (RNG-002). |
| SSH hybrid KEX + ML-DSA authentication | Sunset's in-memory client/server completes the authenticated hybrid exchange; stock OpenSSH negotiates hybrid KEX and classical KEX is refused. ML-DSA wire and tamper tests run in the vendored crate. | `make test-sshd-pqc` (host + QEMU; `tools/qemu_harness/scenarios/sshd_pqc.py`). |
| TLS 1.3 post-quantum hybrid key agreement | Host OpenSSL 3.6 forces `-groups X25519MLKEM768`, then `X25519`, against all five listeners; host tests drive the real server and client key schedules with deterministic ML-KEM coins (round trip, FIPS 203 §7.2 rejection, all-zero X25519, wrong lengths, implicit rejection) | `make test-medical-e2e`; `cargo test --locked --target <host> --test real_modules tls_server_handshake_tests`, `--test tls_client_certverify`, `--test kernel_unit_tests tls_pqc_tests`. The `ml-kem` crate's `deterministic` feature is enabled, so FIPS 203 ACVP vectors can be added as known-answer tests (not yet bundled). |
| Power-on self-test (POST) | When FIPS backend is enabled — invoked by FIPS provider per FIPS 140-3 IG 7.10 | Implemented for the non-FIPS RustCrypto backend (RNG-003); FIPS-provider POST remains §3.2 item 5. |

Test execution: `cargo test-host` (alias in `.cargo/config.toml`); current pass rate: 83 tests as of 2026-04-08.

---

## 11. Approval

| Role | Name | Signature | Date |
|------|------|-----------|------|
| Security Engineering Lead | ________________ | ________________ | __________ |
| CISO / Security Officer | ________________ | ________________ | __________ |
| Quality / Regulatory | ________________ | ________________ | __________ |

(Sign-off deferred to organizational bootstrap.)

---

## 12. References

- **FIPS 140-3** — Security Requirements for Cryptographic Modules
- **FIPS 180-4** — Secure Hash Standard (SHA)
- **FIPS 186-5** — Digital Signature Standard
- **FIPS 197** — Advanced Encryption Standard
- **FIPS 198-1** — The Keyed-Hash Message Authentication Code (HMAC)
- **FIPS 202** — SHA-3 Standard (SHA3 / SHAKE, used inside ML-KEM)
- **FIPS 203 / 204 / 205** — Post-quantum standards (ML-KEM, ML-DSA, SLH-DSA)
- **NIST IR 8547** — Transition to Post-Quantum Cryptography Standards (2030 deprecation / 2035 disallowance schedule)
- **RFC 10024** — Post-Quantum Traditional (PQ/T) Hybrid Key Agreement Mechanisms for TLS 1.3 (X25519MLKEM768)
- **draft-ietf-sshm-mlkem-hybrid-kex** — PQ/T hybrid ML-KEM key exchange for SSH (`mlkem768x25519-sha256`); OpenSSH 10.0 release notes (default since April 2025)
- **RFC 7748** — Elliptic Curves for Security (X25519)
- **NIST SP 800-38D** — Recommendation for Block Cipher Modes of Operation: GCM and GMAC
- **NIST SP 800-57 Part 1 Rev. 5** — Recommendation for Key Management
- **NIST SP 800-90A Rev. 1** — Recommendation for Random Number Generation Using Deterministic Random Bit Generators
- **NIST SP 800-131A Rev. 2** — Transitioning the Use of Cryptographic Algorithms and Key Lengths
- **NIST SP 800-140-series** — FIPS 140-3 derived test requirements
- **OWASP** — Password Storage Cheat Sheet (2023): PBKDF2-HMAC-SHA-256 ≥ 600 000 iterations
- **CNSA 2.0** — NSA Commercial National Security Algorithm Suite 2.0 (post-quantum migration profile)
- **RFC 4231** — Identifiers and Test Vectors for HMAC-SHA
- **RFC 6070** — PKCS #5: PBKDF2 Test Vectors
- **RFC 8439** — ChaCha20 and Poly1305 for IETF Protocols
- Internal: `src/kernel/crypto.rs`, `src/kernel/crypto_backend.rs`, `src/kernel/key_hierarchy.rs`, `src/kernel/rng/`, `src/kernel/audit.rs`, `third_party/sunset/src/kex.rs`
- Internal: `docs/compliance/UCF_CONTROLS.yaml` (CR-001 … CR-007, KEY-002, LOG-001)
- Internal: `Cargo.toml` — version-pinned crate references
