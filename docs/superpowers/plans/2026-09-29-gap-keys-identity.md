# Key Roles, Device Identity and Signed Security Config Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every trust anchor on NexusAI OS exactly one role, serve a real provisioned TLS and SSH identity instead of leaking trusted-key slot 0xD604 on the wire, and make every security-relevant configuration file on the filesystem unforgeable — plus the smaller identity defects (RSA floor, SSH password handling and re-key, mTLS allow-list size, TLS KeyUpdate/ALPN/SNI, one shared MAC on every Orange Pi 5B).

**Architecture:** `src/kernel/security.rs` becomes a role-scoped registry (contract C-KEYROLES): a slot answers only lookups that name its `KeyRole`, and private signing keys never live in it. The TLS server identity moves to a new `src/kernel/device_identity.rs` that loads the build-embedded `TLS_KEY_PEM`/`TLS_CERT_PEM` (parsed by the new pure leaf `identity_material.rs`) and fails closed when absent; the SSH host key is loaded from `SSH_HOST_KEY` or derived from the provisioned seed. A detached-signature format (`signed_conf_format.rs` pure + `signed_conf.rs` kernel, contract C-SIGNEDCONF) gates `server-pins.conf` and `zt_cert_scopes.bin`; the HIPAA-mode override is compiled out of non-dev builds.

**Tech Stack:** Rust `no_std` (core + alloc), ed25519-dalek 2.2, p256 0.13 (`ecdsa` + `der`), hkdf 0.12 / hmac 0.12 / sha2 0.10, zeroize 1.7, vendored sunset 0.4 SSH (`third_party/sunset`, `// NexusAI patch:` hunks), Python 3 + `cryptography` for host tooling, QEMU `virt` serial-transcript tests, cargo-fuzz.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md` — [security-crypto-trust-02] (L1542), [security-crypto-trust-v01] (L1586), [security-crypto-trust-03] (L1606), [security-crypto-trust-04] (L1617), [security-crypto-trust-v04] (L1700), [security-crypto-trust-11] (L1638), [security-crypto-trust-12] (L1729), [security-crypto-trust-15] (L1738), [security-crypto-trust-16] (L1748), [platform-boot-time-power-16] (L846), [networking-v03] (L1473); appendix APPX:audit-logging-observability-v01 (L4589), APPX:networking-v02 (L4699), APPX:security-crypto-trust-v03 (L4781), APPX:security-crypto-trust-v04 (L5104), APPX:security-crypto-trust-v06 (L5288); synthesis top-15 gap #5 (L74) and Tier-1 item 5 (L169). Program roadmap: `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- The kernel is `no_std`: new kernel code uses `core`/`alloc` and existing `kernel::*` facilities only; no new crates are added to `[dependencies]` (everything needed — ed25519-dalek, p256, hkdf, hmac, sha2, zeroize, spin — is already there).
- Pure modules created by this plan (`identity_material.rs`, `tls_hello_ext.rs`, `signed_conf_format.rs`, `ssh_auth_format.rs`) must not import anything from `crate::kernel` except the leaf modules `x509_spki` and `tls_cv_verify`, so `tests/kernel_unit_tests.rs` can `#[path]`-mount them. `security.rs` stays pure too and is mounted for real (replacing the host stub).
- Host test command: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`; TLS client: `cargo test --test tls_client_certverify --target aarch64-apple-darwin <filter>`. Kernel compile gates: `cargo build --target aarch64-unknown-none` (default features) and `cargo check --target aarch64-unknown-none --no-default-features`.
- New Cargo features `dev-config-overrides` (dev/bench: accept unsigned `server-pins.conf`/`zt_cert_scopes.bin`, apply `hipaa-mode-override`) and `ssh-rekey-test` (QEMU-only 64-packet SSH re-key threshold) must never appear in `default`, any `board-*` bundle, `medical-device`, `agentic-os`, `LLM_BOARD_FEATURE` or `LLM_BOARD_FEATURE_SMP`. Never enable the danger flags (`npu-high-dram-model-heap`, `smp-secondary-tasks`, `*-stub-blobs`).
- No literal PEM private-key armor line may appear in any file this plan creates or edits (source, tests, docs, this plan): the `detect-private-key` pre-commit hook and the gitleaks `private-key` rule match them. PEM armor is assembled at runtime from label constants; test key material is generated in-test from fixed seeds; no private-key fixture file is committed.
- Private key material is never printed, logged, audited or put on the wire. Boot and CLI output show public fingerprints only.
- Slot id 0xD604 keeps its numeric value but only the `OtaVerify` role, so `tools/sign_ota_manifest.py`, `tools/sign_boot_image.py` and `tests/fixtures/ota/*` keep working unchanged.
- `COMPLIANCE_*_CONTROLS.md` are generated: edit `docs/compliance/UCF_CONTROLS.yaml`, then `python3 tools/compliance/ucf_export.py --emit`; `python3 tools/compliance/ucf_export.py --check` must pass (C-UCFCHECK, owned by TRUTH).
- No RK3588 register is read or written by this plan (the per-device MAC comes from the key hierarchy; an OTP-based source is handed to ROT). Every board step is marked **board-verify** and batched in one flash.
- Comments follow the codebase style: dense, dated (2026-09-29), explain WHY, cite the finding id and the control (IEC 81001-5-1 §5.4.5, HIPAA §164.312(e)(1)/(c)(1), SOC 2 CC6.1/CC6.7, ISO 27001 A.8.24). Preserve existing dated memory-note comments next to edited code.
- Commits: small, conventional-commit messages, stage only the listed paths (`git add <paths>` — the tree carries other people's uncommitted work), every message ends with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Cross-role key reuse** — an OTA artifact whose `key_id` names a non-OTA Ed25519 slot (0xD605 pin-manifest verifier) must be rejected as `UntrustedKey` even when that slot's key produced the signature. Test: `key_registry_tests::ota_role_rejects_pin_manifest_slot` (KEYS-6).
2. **Signed-file transplant and replay** — a valid `.sig` moved to another device path, presented under another role, or carrying an older counter (or the same counter over a different body) must be rejected. Tests: `signed_conf_format_tests::{path_binding_rejects_transplant, role_tag_mismatch_rejected, lower_counter_rejected, equal_counter_different_body_rejected}` (KEYS-9) and QEMU scenario C (KEYS-10).
3. **Served certificate disagreeing with the signing key** — a branding certificate or MIoT-rotated certificate whose SPKI is not the identity key must never be served. Tests: `identity_material_tests::cert_matches_key_rejects_other_key` (KEYS-2) and the P-256 QEMU run (KEYS-5).
4. **Client that does not offer our CertificateVerify scheme** — P-256 identity with a client offering only `ed25519`, or a ClientHello without `signature_algorithms`, must get an alert before ServerHello, never a CertificateVerify the client cannot check. Tests: `tls_hello_ext_tests::{offers_sig_scheme_matches_exact_pairs, missing_sig_algs_is_none}` (KEYS-3) and the `openssl s_client -sigalgs ed25519` probe (KEYS-5).
5. **Legacy on-disk state after upgrade** — a v1 unauthenticated `/etc/ssh_authkeys.bin`, a v2 `/etc/ssh_acl.bin` tagged with the old 0xD604 bytes, and an unsigned `server-pins.conf` containing `strict off` must each be rejected with a named log line and leave the fail-closed default (key-required SSH, strict server pinning). Tests: `ssh_auth_format_tests::legacy_v1_authkeys_rejected` (KEYS-7) and QEMU scenario A (KEYS-10).

## Findings covered

Evidence was re-verified against the working tree on 2026-09-29 (line numbers are current, not the review's).

| Finding | Sev | Status in current tree (verified evidence) | Closed by |
|---|---|---|---|
| security-crypto-trust-02 | blocker | confirmed — `src/kernel/security.rs:39-43` one Ed25519 slot 0xD604; `src/main.rs:2350-2371` fills it from `NEXUSAI_OTA_TRUSTED_PUBKEY` (Makefile:3821 = committed public fixture); `src/kernel/tls.rs:1362-1379` signs CertificateVerify with it as a seed; `src/kernel/tls_pinfile.rs:77,118-131` derives the manifest verifier from it as a seed; `src/kernel/ssh.rs:39-45,240-243` uses it as the policy HMAC key; `src/kernel/sshd.rs:344-349` compares client pubkeys to it; `tools/medical_test_env/provision.py:12-21` relies on the seed reading | KEYS-5, KEYS-6 |
| security-crypto-trust-v01 | blocker | confirmed — `src/kernel/tls.rs:1241-1311` synthetic "DER-like" certificate; `:1267-1272` copies slot material into the Certificate message sent to every client | KEYS-5 |
| security-crypto-trust-03 | high | confirmed — `build.rs:192-194` emits `TLS_CERT_PEM`/`TLS_KEY_PEM`/`CA_CERT_PEM`; `grep -rn "TLS_CERT_PEM\|TLS_KEY_PEM\|CA_CERT_PEM" src` finds no reader; `docs/security/PRODUCTION_GATE_CHECKLIST.md:76-96` tells operators to paste PEM text into a field that is a path | KEYS-2, KEYS-4, KEYS-5, KEYS-14 (CA-anchored mTLS → ROT) |
| security-crypto-trust-04 | high | confirmed — `src/kernel/sshd.rs:476-486` `SignKey::generate` on every boot; `build.rs:195` emits `SSH_HOST_KEY` with no reader; `HANDBOOK.md:113` claims a load | KEYS-2, KEYS-4, KEYS-7 |
| security-crypto-trust-v04 | high | confirmed — `src/kernel/security_config.rs:317-351` plaintext override; `src/main.rs:2812-2821` applies it before `init_strict_from_security_config` (`:2828`); `src/kernel/server_pin.rs:458-470` honours `strict off`, `:496` installs any unsigned pin line | KEYS-9, KEYS-10 |
| security-crypto-trust-11 | high | confirmed — `src/kernel/tls.rs:93-94` caps 16/16; `src/kernel/tls_pinfile.rs:60-64` `MAX_ENTRIES = 16`, `:215-218` RAM-only counters; `HANDBOOK.md:814` describes `ca_cert_pem` as inbound-mTLS trust although nothing reads it. This plan raises the caps and makes the CA field honest; persisted counters and CA-anchored chain validation are reassigned to ROT (they need the monotonic backend and TIME) | KEYS-11, KEYS-4, KEYS-14; remainder → ROT |
| security-crypto-trust-12 | medium | confirmed — `src/kernel/tls.rs:72-79` fail-closed at 2^24 records instead of KeyUpdate; no `server_name`/`alpn` handling; `fuzz/Cargo.toml` has 4 targets, none TLS. New in this verification: `src/kernel/tls.rs:941-955` accepts any of 0x1301/0x1302/0x1303 but always answers 0x1303 | KEYS-3, KEYS-5 (suite check), KEYS-12 |
| security-crypto-trust-15 | medium | confirmed — `src/kernel/sshd.rs:606-614` stores the password in plaintext, `:849-853` copies it to an un-zeroized stack buffer; `third_party/sunset/src/conn.rs:311` re-key TODO; `src/kernel/ssh.rs:30` cap 8. The idle/pre-auth timeout half is reassigned to SVC | KEYS-8 (+ SVC) |
| security-crypto-trust-16 | medium | confirmed — `src/kernel/x509_spki.rs:48` upper bound only, `:252-256` no floor; `src/kernel/tls_client.rs:1381-1384` accepts `rsa_pkcs1_sha256` in CertificateVerify (RFC 8446 §4.4.3 forbids it), `:1586-1616` verifies it; `docs/compliance/CRYPTO_MODULE_STATEMENT.md:57,114` says RSA unused | KEYS-1, KEYS-14 |
| platform-boot-time-power-16 | medium | confirmed — `src/drivers/net_gmac_rk3588.rs:401-405` `FALLBACK_MAC`, `:886-899` used whenever the reset value is unusable; `HANDBOOK.md:941-943`; no setter anywhere | KEYS-4, KEYS-13 |
| networking-v03 | medium | confirmed (same defect as platform-boot-time-power-16) | KEYS-13 |
| APPX:audit-logging-observability-v01 (L4589) | high | confirmed (duplicate of security-crypto-trust-v04) — `src/kernel/security_config.rs:327-360` flips `hipaa_mode` with no audit entry and no cfg gate | KEYS-10 |
| APPX:networking-v02 (L4699) | high | confirmed (duplicate of networking-v03) | KEYS-13 |
| APPX:security-crypto-trust-v03 (L4781) | high | confirmed (duplicate of security-crypto-trust-v04); the SFTP half (`src/kernel/sftp.rs:720-732` `normalize_path` has no confinement) is defence-in-depth once signatures exist → EFS2 | KEYS-10; SFTP write policy → EFS2 |
| APPX:security-crypto-trust-v04 (L5104) | medium | partially latent — `src/kernel/miot.rs:296-305` unkeyed SHA-256 and `:345` CA key read from the blob are real, but `MiotChannel::load_from_fs`/`from_blob_slice` have no caller (grep), so the blob path is dead today; the live exposure is `miot::init_cert_from_fs` (`src/main.rs:2873`) whose PEM `src/kernel/tls.rs:1232-1239` serves with no SPKI check | KEYS-5 (SPKI gate), KEYS-6 (CA key pinned to the `MiotCaVerify` slot) |
| APPX:security-crypto-trust-v06 (L5288) | low | confirmed — `src/kernel/cli.rs:28160` points at `/etc/sshd/authorized_keys`; the only store is `/etc/ssh_authkeys.bin` (`src/kernel/ssh.rs:8`) | KEYS-7 |

Additional defect found while verifying (added to KEYS-7): `/etc/ssh_authkeys.bin` is **not** integrity-protected (`src/kernel/ssh.rs:516-559` writes and reads it raw, contrary to the appendix text), so any filesystem writer can add an SSH login key.

## Contracts

### Produced

**C-KEYROLES** — module `src/kernel/security.rs` (pure; host-mounted for real by KEYS-6).

```rust
#[repr(u8)] #[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyAlgorithm { HmacSha256 = 0, Ed25519 = 1, EcdsaP256 = 2 }

#[repr(u8)] #[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyRole {
    OtaVerify = 1, OtaStateHmac = 2, PinManifestVerify = 3, SshAdminPubkey = 4,
    SshPolicyHmac = 5, ConfigVerify = 6, MiotCaVerify = 7, TlsServerIdentity = 8,
}
impl KeyRole {
    pub const fn label(self) -> &'static str;
    pub const fn holds_public_material(self) -> bool;
    pub const fn signs_config_files(self) -> bool; // PinManifestVerify | ConfigVerify
}
pub const SLOT_OTA_STATE_HMAC: u32 = 0xA501;          // OtaStateHmac, HmacSha256
pub const SLOT_OTA_STATE_HMAC_LEGACY_B: u32 = 0xB502; // OtaStateHmac, HmacSha256
pub const SLOT_OTA_STATE_HMAC_LEGACY_C: u32 = 0xC503; // OtaStateHmac, HmacSha256
pub const SLOT_SSH_POLICY_HMAC: u32 = 0xA510;         // SshPolicyHmac, HmacSha256 (seed-derived)
pub const SLOT_OTA_VERIFY_ED25519: u32 = 0xD604;      // OtaVerify, Ed25519 (public)
pub const SLOT_PIN_MANIFEST_VERIFY: u32 = 0xD605;     // PinManifestVerify, Ed25519 (public)
pub const SLOT_SSH_ADMIN_PUBKEY: u32 = 0xD606;        // SshAdminPubkey, Ed25519 (public)
pub const SLOT_CONFIG_VERIFY: u32 = 0xD607;           // ConfigVerify, Ed25519 (public)
pub const SLOT_MIOT_CA_VERIFY: u32 = 0xD608;          // MiotCaVerify, Ed25519 (public)
pub const SLOT_OTA_VERIFY_P256: u32 = 0xE705;         // OtaVerify, EcdsaP256
#[derive(Copy, Clone)]
pub struct TrustedKey { pub key_id: u32, pub algorithm: KeyAlgorithm, pub role: KeyRole, pub material: [u8; 32] }
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ProvisionError { Locked, UnknownSlot, RoleMismatch, NotARegistryRole, BadLength, AllZero }
pub struct KeyRegistry { /* private */ }            // pure, testable instance type
pub fn provision_trusted_key(role: KeyRole, key_id: u32, algorithm: KeyAlgorithm, material: &[u8]) -> Result<(), ProvisionError>;
pub fn find_key_for_role(role: KeyRole, key_id: u32, algorithm: KeyAlgorithm) -> Option<TrustedKey>;
pub fn find_role_key(role: KeyRole, algorithm: KeyAlgorithm) -> Option<TrustedKey>;
pub fn is_key_revoked(key_id: u32, algorithm: KeyAlgorithm) -> bool;
pub fn lock_registry();
pub fn registry_locked() -> bool;
pub fn registry_status() -> [SlotStatus; SLOT_COUNT];
```

Adaptations of the sketched contract (keep the name): `OtaVerify` has two slots (Ed25519 0xD604, ECDSA-P256 0xE705) and `OtaStateHmac` three (active + two legacy) because the OTA wire formats carry `key_id`/`algorithm`; `TlsServerIdentity` has **no** registry slot — the private key lives in `device_identity.rs` and is only reachable through `device_identity::sign_cert_verify`, so no code path can read it the way `find_trusted_key(0xD604)` could. Lookups return owned copies, not `&'static`. The old `find_trusted_key` is deleted so every consumer must name a role (compile errors find them all).

**C-SIGNEDCONF** — `src/kernel/signed_conf.rs` (kernel) over the pure `src/kernel/signed_conf_format.rs`.

```rust
// signed_conf.rs
pub fn load_verified(path: &str, role: KeyRole) -> Result<Vec<u8>, SignedConfError>;
#[cfg(feature = "dev-config-overrides")]
pub fn load_unverified_dev(path: &str) -> Result<Vec<u8>, SignedConfError>;
// signed_conf_format.rs
pub const SIG_MAGIC: [u8; 4] = *b"NXSC";
pub const SIG_VERSION: u8 = 1;
pub const SIGNED_PREFIX_BYTES: usize = 88;
pub const SIG_RECORD_BYTES: usize = 152;
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SignedConfError { Missing, SigMissing, TooLarge, Io, Truncated, BadMagic, UnsupportedVersion,
    Malformed, RoleMismatch, PathMismatch, BodyMismatch, Rollback, InvalidSignature, KeyUnprovisioned, RoleNotAllowed }
pub struct Accepted { pub counter: u64, pub body_hash: [u8; 32] }
pub fn build_signed_prefix(body: &[u8], device_path: &str, role_tag: u8, counter: u64) -> [u8; SIGNED_PREFIX_BYTES];
pub fn verify_detached(body: &[u8], sig: &[u8], device_path: &str, role_tag: u8,
    floor: Option<(u64, [u8; 32])>, vk: &ed25519_dalek::VerifyingKey) -> Result<Accepted, SignedConfError>;
```

Detached record `<path>.sig` (little-endian): `0 magic "NXSC" | 4 version=1 | 5 role_tag (KeyRole as u8) | 6..8 reserved 0 | 8 counter u64 | 16 SHA-256(device path bytes) | 48 SHA-256(body) | 80 body_len u32 | 84..88 reserved 0 | 88 Ed25519 signature over bytes 0..88`. Only `PinManifestVerify` and `ConfigVerify` may be passed as `role` (`RoleNotAllowed` otherwise). Host signer: `tools/sign_config.py`. Consumers: KEYS-10 (server pins, cert scopes), EGRESS, AGENT (`agent.conf` with `ConfigVerify`), CONSOLE, OTA. Anti-rollback floors are RAM-only (per boot); persisting them is ROT's job.

### Consumed

- **C-UCFCHECK** (TRUTH) — KEYS-14 edits `docs/compliance/UCF_CONTROLS.yaml` and must pass `ucf_export.py --check`.
- Not consumed in code, handed off: **C-ENTROPY** (ENT adds `rng::require_healthy()?` to the ephemeral SSH host-key branch KEYS-7 creates), **C-TIME** (EGRESS/ROT certificate validity).

## File Structure

| File | Responsibility |
|---|---|
| `src/kernel/identity_material.rs` (new, pure) | PEM/base64, PKCS#8 (Ed25519, P-256), SEC1, OpenSSH Ed25519 parsers; public-key derivation; server CertificateVerify signing; cert↔key SPKI match; SSH fingerprint |
| `src/kernel/tls_hello_ext.rs` (new, pure) | ClientHello extension parser (signature_algorithms, ALPN, SNI), ALPN selection, EncryptedExtensions builder, TLS 1.3 HKDF-Expand-Label / KeyUpdate helpers |
| `src/kernel/device_identity.rs` (new) | Holds the TLS server identity (`KeyRole::TlsServerIdentity`), status, served-cert selection incl. MIoT SPKI gate, CertificateVerify signing |
| `src/kernel/signed_conf_format.rs` (new, pure) | NXSC detached-signature record format + verification |
| `src/kernel/signed_conf.rs` (new) | C-SIGNEDCONF kernel loader (fs reads, role key lookup, per-boot floors, dev bypass) |
| `src/kernel/ssh_auth_format.rs` (new, pure) | HMAC-tagged authorized-keys store v2, password policy + RAM verifier |
| `src/kernel/security.rs` | C-KEYROLES registry (rewritten) |
| `src/kernel/mod.rs` | module declarations |
| `src/kernel/tls.rs` | no synthetic cert; identity-based CertificateVerify; sig-alg/suite negotiation; ALPN/SNI; KeyUpdate; allow-list caps |
| `src/kernel/tls_client.rs`, `src/kernel/x509_spki.rs` | RSA ≥ 2048 bits, RSA-PSS only in CertificateVerify |
| `src/kernel/tls_pinfile.rs` | verify against `PinManifestVerify` public key; `MAX_ENTRIES = 128` |
| `src/kernel/ota.rs` | `OtaVerify` / `OtaStateHmac` role lookups |
| `src/kernel/ssh.rs`, `src/kernel/sshd.rs` | role lookups, authkeys HMAC, persistent host key + fingerprint, password verifier |
| `src/kernel/server_pin.rs`, `src/kernel/session.rs`, `src/kernel/security_config.rs` | signed loading, strict-off refusal, override gating + audit |
| `src/kernel/miot.rs` | identity blob CA key must equal the `MiotCaVerify` slot |
| `src/kernel/cli.rs` | `keyroles` verb, `servers` identity line, sshd help/password output, pin list buffers |
| `src/kernel/https.rs`, `src/kernel/grpc.rs` | per-listener ALPN |
| `src/drivers/net_gmac_rk3588.rs` | MAC source selection (override > hardware > seed-derived > shared fallback) |
| `src/main.rs` | role provisioning, registry lock, identity init, override/pin boot lines |
| `build.rs`, `Cargo.toml`, `Makefile` | identity path envs, role pubkey envs, MAC env, `ca_cert_pem` warning, features, `DEV_FEATURE`, new QEMU targets |
| `third_party/sunset/src/{encrypt.rs,traffic.rs,conn.rs}`, `third_party/sunset/Cargo.toml` | server-initiated re-key (`// NexusAI patch:`) |
| `tools/sign_config.py` (new) | keygen / pubkey-hex / sign / verify for NXSC records |
| `tools/keys_test_env/ssh_identity_e2e.sh`, `tools/keys_test_env/signed_config_e2e.sh` (new) | QEMU e2e drivers |
| `tools/medical_test_env/{provision.py,run_e2e.sh,clients.py,README.md}` | identity + pin-signing key split, server-cert verification, ALPN/KeyUpdate probes |
| `tools/audit_run_llm_azure.py`, `tools/stage_llm_remote_assets.py` | sign staged pin files; dev mode uses `DEV_FEATURE` |
| `fuzz/Cargo.toml`, `fuzz/fuzz_targets/tls_hello_ext.rs` (new) | fuzz the ClientHello extension parser |
| `tests/kernel_unit_tests.rs`, `tests/tls_client_certverify.rs`, `tests/python/test_sign_config.py` (new), `tests/python/test_audit_run_llm_azure.py` | tests |
| `docs/security/KEY_ROLES.md` (new), `HANDBOOK.md`, `branding.yaml`, `docs/security/PRODUCTION_GATE_CHECKLIST.md`, `docs/compliance/CRYPTO_MODULE_STATEMENT.md`, `docs/compliance/UCF_CONTROLS.yaml` (+ generated), `docs/compliance/KEY_CEREMONY.md` | documentation truth, rotation note |

Task order and dependencies: KEYS-1 (independent) → KEYS-2 → KEYS-3 → KEYS-4 → KEYS-5 (needs 2, 3, 4) → KEYS-6 (needs 5) → KEYS-7 (needs 2, 6) → KEYS-8 (needs 7) → KEYS-9 (needs 6) → KEYS-10 (needs 9) → KEYS-11 (needs 6) → KEYS-12 (needs 3, 5) → KEYS-13 (needs 4) → KEYS-14 (needs all).

---

### Task KEYS-1: RSA ≥ 2048 bits and RSA-PSS-only CertificateVerify in the TLS client

Closes [security-crypto-trust-16]. Independent of every other task.

**Files:**
- Modify: `src/kernel/x509_spki.rs:45-48` (constants), `:252-256` (`parse_rsa_spki` modulus checks)
- Modify: `src/kernel/tls_client.rs:1375-1391` (scheme/pubkey match), `:1551-1617` (RSA verify arms), `:2150-2183` (test hooks)
- Modify: `docs/compliance/CRYPTO_MODULE_STATEMENT.md:57`, `:114`
- Test: `tests/kernel_unit_tests.rs` (append module), `tests/tls_client_certverify.rs` (append test)

**Interfaces:**
- Produces: `pub const MIN_RSA_MOD_BITS: usize = 2048;` and `pub const fn be_bit_len(n: &[u8]) -> usize` in `x509_spki`; `fn cv_scheme_allowed(pubkey: &ServerPubKey, scheme: [u8; 2]) -> bool` in `tls_client`; test hook `TlsClientSession::test_cv_scheme_allowed_for_rsa(scheme: [u8; 2]) -> bool`.
- Consumes: nothing new.

- [ ] **Step 1: Write the failing host tests (x509 floor).** Append to the end of `tests/kernel_unit_tests.rs`:

```rust
// ── x509_spki RSA modulus floor — KEYS-1 (2026-09-29 [security-crypto-trust-16]) ──
mod x509_rsa_floor_tests {
    use super::kernel_x509_spki::{be_bit_len, parse_rsa_spki, MIN_RSA_MOD_BITS};
    use std::vec::Vec;

    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(value.len() + 4);
        out.push(tag);
        let len = value.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xFF {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xFF) as u8);
        }
        out.extend_from_slice(value);
        out
    }

    fn seq(value: &[u8]) -> Vec<u8> {
        tlv(0x30, value)
    }

    /// Synthetic leaf certificate whose SPKI is rsaEncryption with the given
    /// modulus (big-endian, no sign byte) and e = 65537.  Structure only —
    /// the SPKI walker never checks the outer signature.
    fn rsa_cert(modulus: &[u8]) -> Vec<u8> {
        let mut n = vec![0x00];
        n.extend_from_slice(modulus);
        let rsa_pub = seq(&[tlv(0x02, &n), tlv(0x02, &[0x01, 0x00, 0x01])].concat());
        let mut bit_string = vec![0x00];
        bit_string.extend_from_slice(&rsa_pub);
        let alg = seq(&[
            tlv(0x06, &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01]),
            vec![0x05, 0x00],
        ]
        .concat());
        let spki = seq(&[alg, tlv(0x03, &bit_string)].concat());
        let tbs = seq(&[
            tlv(0xA0, &tlv(0x02, &[0x02])),
            tlv(0x02, &[0x01]),
            seq(&[]),
            seq(&[]),
            seq(&[]),
            seq(&[]),
            spki,
        ]
        .concat());
        seq(&[tbs, seq(&[]), tlv(0x03, &[0x00])].concat())
    }

    #[test]
    fn floor_constant_is_2048_bits() {
        assert_eq!(MIN_RSA_MOD_BITS, 2048);
        assert_eq!(be_bit_len(&[0x80, 0x00]), 16);
        assert_eq!(be_bit_len(&[0x01, 0x00]), 9);
        assert_eq!(be_bit_len(&[]), 0);
    }

    #[test]
    fn rsa_1024_bit_server_key_rejected() {
        let modulus = [0xC3u8; 128];
        assert!(parse_rsa_spki(&rsa_cert(&modulus)).is_none());
    }

    #[test]
    fn rsa_2041_bit_modulus_rejected() {
        // 256 bytes but the top byte is 0x01: 255*8 + 1 = 2041 bits.
        let mut modulus = [0xC3u8; 256];
        modulus[0] = 0x01;
        assert!(parse_rsa_spki(&rsa_cert(&modulus)).is_none());
    }

    #[test]
    fn rsa_2048_bit_server_key_accepted() {
        let modulus = [0xC3u8; 256];
        let (parsed, len, e) =
            parse_rsa_spki(&rsa_cert(&modulus)).expect("2048-bit RSA SPKI must parse");
        assert_eq!(len, 256);
        assert_eq!(e, 65537);
        assert_eq!(&parsed[..256], &modulus[..]);
    }
}
```

- [ ] **Step 2: Write the failing TLS client test.** Append to `tests/tls_client_certverify.rs`:

```rust
// ── KEYS-1 (2026-09-29, [security-crypto-trust-16]) ─────────────────────────
// RFC 8446 §4.4.3: RSASSA-PKCS1-v1_5 schemes MUST NOT be used in
// CertificateVerify; they may only be advertised for certificate
// signatures.  The client used to accept rsa_pkcs1_sha256 (0x0401) here.
#[test]
fn rsa_certificate_verify_accepts_only_pss() {
    assert!(TlsClientSession::test_cv_scheme_allowed_for_rsa([0x08, 0x04]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([0x04, 0x01]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([0x08, 0x07]));
    assert!(!TlsClientSession::test_cv_scheme_allowed_for_rsa([0x04, 0x03]));
}
```

- [ ] **Step 3: Run both and confirm they fail.**
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin x509_rsa_floor_tests` → compile error `unresolved imports ... be_bit_len, MIN_RSA_MOD_BITS`.
  `cargo test --test tls_client_certverify --target aarch64-apple-darwin rsa_certificate_verify_accepts_only_pss` → compile error `no function or associated item named test_cv_scheme_allowed_for_rsa`.

- [ ] **Step 4: Implement the floor in `src/kernel/x509_spki.rs`.** Directly below `pub const MAX_RSA_MOD_BYTES: usize = 512;` add:

```rust
/// RSA modulus lower bound in bits.  KEYS-1 (2026-09-29 gap review
/// [security-crypto-trust-16]): the SPKI parser only bounded the modulus
/// from above, so a 1024-bit (or smaller) server key verified.  NIST
/// SP 800-131A Rev. 2 disallows < 2048-bit RSA for signature verification
/// of new data; 2048 (not 3072) is deliberate because the public LLM /
/// FHIR endpoints the TLS client pins (e.g. Azure OpenAI) present 2048-bit
/// RSA leaves.  CRYPTO_MODULE_STATEMENT.md §2.2 records the rationale.
pub const MIN_RSA_MOD_BITS: usize = 2048;

/// Bit length of a big-endian unsigned integer (0 for an empty slice).
pub const fn be_bit_len(n: &[u8]) -> usize {
    if n.is_empty() {
        return 0;
    }
    (n.len() - 1) * 8 + (8 - n[0].leading_zeros() as usize)
}
```

In `parse_rsa_spki`, directly after

```rust
    if n.is_empty() || n.len() > MAX_RSA_MOD_BYTES {
        return None;
    }
```

insert:

```rust
    // KEYS-1: refuse sub-2048-bit moduli (see MIN_RSA_MOD_BITS).
    if be_bit_len(n) < MIN_RSA_MOD_BITS {
        return None;
    }
```

- [ ] **Step 5: Implement PSS-only CertificateVerify in `src/kernel/tls_client.rs`.** Replace the `let scheme_matches_pubkey = match (&pubkey, scheme) { ... };` expression (lines 1378-1387) with:

```rust
        let scheme_matches_pubkey = cv_scheme_allowed(&pubkey, scheme);
```

Add this free function directly above `impl TlsClientSession {` that contains `process_server_cert_verify` (place it just before the `// ── Free functions: TLS record helpers` banner at the end of the file is also acceptable; it must be a module-level `fn`):

```rust
/// Which CertificateVerify SignatureScheme is acceptable for a given leaf
/// key type.  KEYS-1 (2026-09-29 gap review [security-crypto-trust-16]):
/// RFC 8446 §4.4.3 forbids RSASSA-PKCS1-v1_5 in CertificateVerify — 0x0401
/// stays in our signature_algorithms list only because it describes
/// certificate signatures — so an RSA leaf must sign with RSA-PSS-SHA256.
/// A scheme/key-type mismatch still signals downgrade / cipher confusion.
fn cv_scheme_allowed(pubkey: &ServerPubKey, scheme: [u8; 2]) -> bool {
    match pubkey {
        ServerPubKey::Ed25519(_) => scheme == SIG_SCHEME_ED25519,
        ServerPubKey::P256(_) => scheme == SIG_SCHEME_ECDSA_P256_SHA256,
        ServerPubKey::Rsa { .. } => scheme == SIG_ALG_RSA_PSS_SHA256,
        ServerPubKey::None => false,
    }
}
```

In the `ServerPubKey::Rsa { .. } =>` verify arm, replace the line `if scheme == SIG_ALG_RSA_PSS_SHA256 {` with `{` and delete the whole `} else { use rsa::pkcs1v15::{ ... }; ... }` branch (current lines 1586-1616, which end with the `return;` / `}` pair just before the blank line and `"cert-verified-rsa"`). Add a one-line comment above the now-unconditional block: `// PSS only — cv_scheme_allowed() refused 0x0401 above (KEYS-1).`

Add this hook inside the existing `impl TlsClientSession { ... }` test-hook block that holds `test_build_client_hello` (after that method):

```rust
    #[allow(dead_code)]
    pub(crate) fn test_cv_scheme_allowed_for_rsa(scheme: [u8; 2]) -> bool {
        cv_scheme_allowed(
            &ServerPubKey::Rsa {
                modulus: [0u8; MAX_RSA_MOD_BYTES],
                modulus_len: 256,
                exponent: 65537,
            },
            scheme,
        )
    }
```

- [ ] **Step 6: Run the tests — expect PASS.**
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin x509_rsa_floor_tests` → `4 passed`.
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin x509_spki` → all existing x509 tests still pass.
  `cargo test --test tls_client_certverify --target aarch64-apple-darwin` → all tests pass (including `client_hello_browser_blend_profile`, whose sig_algs list is unchanged).
  `cargo check --target aarch64-unknown-none --no-default-features` → no errors.

- [ ] **Step 7: Correct the crypto module statement.** In `docs/compliance/CRYPTO_MODULE_STATEMENT.md` replace line 57 (the `- **RSA** — not currently used. ...` bullet) with:

```markdown
- **RSA signing / RSA key transport** — not used. RSA *verification* is used in exactly one place: the outbound TLS 1.3 client verifies a server's RSA-PSS-SHA256 CertificateVerify (`src/kernel/tls_client.rs`, crate `rsa` 0.9) and refuses moduli below 2048 bits (`x509_spki::MIN_RSA_MOD_BITS`, the size public endpoints present; NIST SP 800-131A Rev. 2 permits 2048-bit verification through 2030). RSASSA-PKCS1-v1_5 is refused in CertificateVerify (RFC 8446 §4.4.3). Any RSA *signing* key introduced later shall be ≥ 3072 bits per NIST SP 800-57 Part 1 Rev. 5.
```

and replace the table row at line 114 (`| RSA | **not used** | ... |`) with:

```markdown
| RSA (verify only) | RSA-PSS-SHA256 (`rsa` 0.9) | Outbound TLS server CertificateVerify only; modulus ≥ 2048 bits; PKCS#1 v1.5 refused in CertificateVerify. Any RSA signing key: ≥ 3072 bits. |
```

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/x509_spki.rs src/kernel/tls_client.rs tests/kernel_unit_tests.rs tests/tls_client_certverify.rs docs/compliance/CRYPTO_MODULE_STATEMENT.md
git commit -m "fix(tls-client): enforce RSA >= 2048 bits and PSS-only CertificateVerify

The TLS client accepted any RSA modulus up to 4096 bits with no floor and
accepted rsa_pkcs1_sha256 in CertificateVerify, which RFC 8446 4.4.3
forbids. The crypto module statement claimed RSA was unused.
Gap review security-crypto-trust-16.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-2: Pure identity-material parsers (`identity_material.rs`)

Parsing half of [security-crypto-trust-03], [security-crypto-trust-04], [security-crypto-trust-v01]. No kernel wiring yet.

**Files:**
- Create: `src/kernel/identity_material.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod identity_material;` after `pub mod miot;` region — alphabetical position between the existing `pub mod` lines for `i…` modules)
- Modify: `tests/kernel_unit_tests.rs` — shim re-exports inside `mod kernel {` (line 1436) and a new test module at the end of the file

**Interfaces:**
- Consumes: `crate::kernel::tls_cv_verify::{build_signed_content, CvPubKey, CONTEXT_SERVER, SIG_SCHEME_ED25519, SIG_SCHEME_ECDSA_P256_SHA256}`, `crate::kernel::x509_spki::{parse_ed25519_spki, parse_p256_spki}`.
- Produces:
  - `pub enum IdentityError { NoPem, Encrypted, Malformed, UnsupportedAlgorithm, InvalidKey, PublicKeyMismatch }` + `as_str()`
  - `pub enum IdentityKey { Ed25519 { seed: [u8; 32] }, P256 { scalar: [u8; 32] } }` (zeroized on drop) with `scheme() -> [u8; 2]`, `public_key() -> Option<CvPubKey>`
  - `pub fn pem_decode(pem: &[u8], label: &[u8]) -> Option<Vec<u8>>`, `pub fn base64_decode(input: &[u8]) -> Option<Vec<u8>>`, `pub fn base64_encode_nopad(data: &[u8]) -> String`
  - `pub fn parse_pkcs8(der: &[u8]) -> Result<IdentityKey, IdentityError>`, `pub fn parse_sec1(der: &[u8]) -> Result<IdentityKey, IdentityError>`, `pub fn parse_tls_key_pem(pem: &[u8]) -> Result<IdentityKey, IdentityError>`
  - `pub fn cert_matches_key(cert_der: &[u8], key: &IdentityKey) -> bool`
  - `pub fn sign_cert_verify(key: &IdentityKey, transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)>`
  - `pub fn parse_openssh_ed25519(pem: &[u8]) -> Result<[u8; 32], IdentityError>`, `pub fn ssh_ed25519_fingerprint(pk: &[u8; 32]) -> String`, `pub fn scheme_label(scheme: [u8; 2]) -> &'static str`
  - label constants `LABEL_PKCS8`, `LABEL_SEC1_EC`, `LABEL_PKCS8_ENCRYPTED`, `LABEL_OPENSSH`, `LABEL_CERTIFICATE`

- [ ] **Step 1: Add the host-test shims.** Inside `mod kernel {` in `tests/kernel_unit_tests.rs`, directly after the existing block

```rust
    pub mod fhir {
        pub use super::super::kernel_fhir::*;
    }
```

insert:

```rust
    // KEYS-2 (2026-09-29): identity_material consumes the leaf TLS helpers
    // through their production paths `crate::kernel::{x509_spki,tls_cv_verify}`.
    pub mod x509_spki {
        pub use super::super::kernel_x509_spki::*;
    }
    pub mod tls_cv_verify {
        pub use super::super::kernel_tls_cv_verify::*;
    }
```

- [ ] **Step 2: Write the failing tests.** Append to the end of `tests/kernel_unit_tests.rs`:

```rust
// ── identity_material — KEYS-2 (2026-09-29 [security-crypto-trust-03/04/v01]) ──
#[allow(dead_code)]
#[path = "../src/kernel/identity_material.rs"]
mod kernel_identity_material;

mod identity_material_tests {
    //! Cross-implementation vectors computed 2026-09-29 with Python
    //! `cryptography` 46.0.5 (keys from fixed seeds) and `ssh-keygen -lf`
    //! (fingerprint).  Keys are generated here from fixed seeds and armored
    //! at runtime — no private-key fixture is committed (detect-private-key).
    use super::kernel_identity_material::*;
    use super::kernel_tls_cv_verify::{
        verify_cert_verify, CvPubKey, CONTEXT_SERVER, SIG_SCHEME_ECDSA_P256_SHA256,
        SIG_SCHEME_ED25519,
    };
    use std::string::String;
    use std::vec::Vec;

    const ED_SEED: [u8; 32] = [0x11; 32];
    const ED_PUB_HEX: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";
    const P256_SCALAR: [u8; 32] = [0x22; 32];
    const P256_PUB_HEX: &str = "04d65a93977caa3d1b081852ff57a79e465f1660577304baead505dd3a48589cf350185e895372df6221ea3a137557e473fddb6755f05bd507c3c533fce9c91285";
    const SSH_SEED: [u8; 32] = [0x33; 32];
    const SSH_PUB_HEX: &str = "17cb79fb2b4120f2b1ec65e4198d6e08b28e813feb01e4a400839b85e18080ce";
    const SSH_FP: &str = "SHA256:58W2hV7EVrRFr45qq6uJ3RtwLFI092Rek+4H+ojHPN8";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
            out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
        }
        out
    }

    /// PEM armor assembled at runtime (never a literal armor line).
    fn pem(label: &str, der: &[u8]) -> Vec<u8> {
        let body = b64(der);
        let mut s = String::from("-----BEGIN ");
        s.push_str(label);
        s.push_str("-----\n");
        for line in body.as_bytes().chunks(64) {
            s.push_str(std::str::from_utf8(line).unwrap());
            s.push('\n');
        }
        s.push_str("-----END ");
        s.push_str(label);
        s.push_str("-----\n");
        s.into_bytes()
    }

    fn ed25519_pkcs8(seed: &[u8; 32]) -> Vec<u8> {
        let mut d = unhex("302e020100300506032b657004220420");
        d.extend_from_slice(seed);
        d
    }

    fn p256_pkcs8() -> Vec<u8> {
        let mut d = unhex("308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420");
        d.extend_from_slice(&P256_SCALAR);
        d.extend_from_slice(&unhex("a144034200"));
        d.extend_from_slice(&unhex(P256_PUB_HEX));
        d
    }

    fn p256_sec1(public: &[u8]) -> Vec<u8> {
        let mut d = unhex("30770201010420");
        d.extend_from_slice(&P256_SCALAR);
        d.extend_from_slice(&unhex("a00a06082a8648ce3d030107a144034200"));
        d.extend_from_slice(public);
        d
    }

    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if value.len() < 0x80 {
            out.push(value.len() as u8);
        } else {
            out.push(0x81);
            out.push(value.len() as u8);
        }
        out.extend_from_slice(value);
        out
    }

    fn synth_cert(spki: &[u8]) -> Vec<u8> {
        let tbs = tlv(
            0x30,
            &[
                tlv(0xA0, &tlv(0x02, &[0x02])),
                tlv(0x02, &[0x01]),
                tlv(0x30, &[]),
                tlv(0x30, &[]),
                tlv(0x30, &[]),
                tlv(0x30, &[]),
                spki.to_vec(),
            ]
            .concat(),
        );
        tlv(0x30, &[tbs, tlv(0x30, &[]), tlv(0x03, &[0x00])].concat())
    }

    fn ed_spki(pk: &[u8]) -> Vec<u8> {
        let mut bs = vec![0x00];
        bs.extend_from_slice(pk);
        tlv(0x30, &[tlv(0x30, &unhex("06032b6570")), tlv(0x03, &bs)].concat())
    }

    fn p256_spki(point: &[u8]) -> Vec<u8> {
        let mut bs = vec![0x00];
        bs.extend_from_slice(point);
        tlv(
            0x30,
            &[
                tlv(0x30, &unhex("06072a8648ce3d020106082a8648ce3d030107")),
                tlv(0x03, &bs),
            ]
            .concat(),
        )
    }

    fn ssh_string(v: &[u8]) -> Vec<u8> {
        let mut out = (v.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(v);
        out
    }

    fn openssh_key(seed: &[u8; 32], public: &[u8], cipher: &[u8]) -> Vec<u8> {
        let mut pub_blob = ssh_string(b"ssh-ed25519");
        pub_blob.extend(ssh_string(public));
        let mut private = Vec::new();
        private.extend_from_slice(&0x0102_0304u32.to_be_bytes());
        private.extend_from_slice(&0x0102_0304u32.to_be_bytes());
        private.extend(ssh_string(b"ssh-ed25519"));
        private.extend(ssh_string(public));
        let mut sk = seed.to_vec();
        sk.extend_from_slice(public);
        private.extend(ssh_string(&sk));
        private.extend(ssh_string(b"nexusai-test"));
        let mut pad = 1u8;
        while private.len() % 8 != 0 {
            private.push(pad);
            pad += 1;
        }
        let kdf: &[u8] = if cipher == b"none".as_slice() { b"none" } else { b"bcrypt" };
        let mut blob = b"openssh-key-v1\0".to_vec();
        blob.extend(ssh_string(cipher));
        blob.extend(ssh_string(kdf));
        blob.extend(ssh_string(b""));
        blob.extend_from_slice(&1u32.to_be_bytes());
        blob.extend(ssh_string(&pub_blob));
        blob.extend(ssh_string(&private));
        pem("OPENSSH PRIVATE KEY", &blob)
    }

    fn ed_pub_of(key: &IdentityKey) -> [u8; 32] {
        match key.public_key() {
            Some(CvPubKey::Ed25519(pk)) => pk,
            _ => panic!("expected an Ed25519 public key"),
        }
    }

    fn p256_pub_of(key: &IdentityKey) -> [u8; 65] {
        match key.public_key() {
            Some(CvPubKey::P256(pk)) => pk,
            _ => panic!("expected a P-256 public key"),
        }
    }

    #[test]
    fn pkcs8_ed25519_parses_and_derives_known_public_key() {
        let key = parse_tls_key_pem(&pem("PRIVATE KEY", &ed25519_pkcs8(&ED_SEED)))
            .expect("Ed25519 PKCS#8 must parse");
        assert_eq!(key.scheme(), SIG_SCHEME_ED25519);
        assert_eq!(ed_pub_of(&key).to_vec(), unhex(ED_PUB_HEX));
    }

    #[test]
    fn pkcs8_p256_parses_and_derives_known_public_key() {
        let key = parse_tls_key_pem(&pem("PRIVATE KEY", &p256_pkcs8()))
            .expect("P-256 PKCS#8 must parse");
        assert_eq!(key.scheme(), SIG_SCHEME_ECDSA_P256_SHA256);
        assert_eq!(p256_pub_of(&key).to_vec(), unhex(P256_PUB_HEX));
    }

    #[test]
    fn sec1_p256_parses() {
        let key = parse_tls_key_pem(&pem("EC PRIVATE KEY", &p256_sec1(&unhex(P256_PUB_HEX))))
            .expect("SEC1 P-256 must parse");
        assert_eq!(p256_pub_of(&key).to_vec(), unhex(P256_PUB_HEX));
    }

    #[test]
    fn sec1_with_wrong_embedded_public_key_rejected() {
        let mut wrong = unhex(P256_PUB_HEX);
        wrong[10] ^= 0x01;
        assert_eq!(
            parse_tls_key_pem(&pem("EC PRIVATE KEY", &p256_sec1(&wrong))).err(),
            Some(IdentityError::PublicKeyMismatch)
        );
    }

    #[test]
    fn encrypted_pkcs8_refused() {
        let armored = pem("ENCRYPTED PRIVATE KEY", &[0x30, 0x03, 0x02, 0x01, 0x00]);
        assert_eq!(parse_tls_key_pem(&armored).err(), Some(IdentityError::Encrypted));
    }

    #[test]
    fn legacy_proc_type_encrypted_pem_refused() {
        let mut s = String::from("-----BEGIN ");
        s.push_str("EC PRIVATE KEY");
        s.push_str("-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAAA\n-----END ");
        s.push_str("EC PRIVATE KEY");
        s.push_str("-----\n");
        assert_eq!(parse_tls_key_pem(s.as_bytes()).err(), Some(IdentityError::Encrypted));
    }

    #[test]
    fn non_pem_input_is_no_pem() {
        assert_eq!(parse_tls_key_pem(b"not a key").err(), Some(IdentityError::NoPem));
    }

    #[test]
    fn ed448_pkcs8_is_unsupported() {
        let mut d = unhex("302e020100300506032b657104220420");
        d.extend_from_slice(&ED_SEED);
        assert_eq!(
            parse_tls_key_pem(&pem("PRIVATE KEY", &d)).err(),
            Some(IdentityError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn sign_cert_verify_ed25519_verifies_with_the_tls_verifier() {
        let key = parse_pkcs8(&ed25519_pkcs8(&ED_SEED)).unwrap();
        let transcript = [0x5Au8; 32];
        let (scheme, sig) = sign_cert_verify(&key, &transcript).expect("sign");
        let pk = key.public_key().unwrap();
        assert!(verify_cert_verify(&pk, scheme, &sig, CONTEXT_SERVER, &transcript));
        assert!(!verify_cert_verify(
            &pk,
            scheme,
            &sig,
            b"TLS 1.3, client CertificateVerify",
            &transcript
        ));
    }

    #[test]
    fn sign_cert_verify_p256_verifies_with_the_tls_verifier() {
        let key = parse_pkcs8(&p256_pkcs8()).unwrap();
        let transcript = [0xA5u8; 32];
        let (scheme, sig) = sign_cert_verify(&key, &transcript).expect("sign");
        assert_eq!(scheme, SIG_SCHEME_ECDSA_P256_SHA256);
        assert_eq!(sig[0], 0x30, "ECDSA signature must be DER");
        assert!(sig.len() <= 72);
        let pk = key.public_key().unwrap();
        assert!(verify_cert_verify(&pk, scheme, &sig, CONTEXT_SERVER, &transcript));
    }

    #[test]
    fn cert_matches_key_accepts_own_spki() {
        let ed = parse_pkcs8(&ed25519_pkcs8(&ED_SEED)).unwrap();
        assert!(cert_matches_key(&synth_cert(&ed_spki(&unhex(ED_PUB_HEX))), &ed));
        let p = parse_pkcs8(&p256_pkcs8()).unwrap();
        assert!(cert_matches_key(&synth_cert(&p256_spki(&unhex(P256_PUB_HEX))), &p));
    }

    #[test]
    fn cert_matches_key_rejects_other_key() {
        let ed = parse_pkcs8(&ed25519_pkcs8(&ED_SEED)).unwrap();
        assert!(!cert_matches_key(&synth_cert(&ed_spki(&[0x55u8; 32])), &ed));
        assert!(!cert_matches_key(&synth_cert(&p256_spki(&unhex(P256_PUB_HEX))), &ed));
        let p = parse_pkcs8(&p256_pkcs8()).unwrap();
        assert!(!cert_matches_key(&synth_cert(&ed_spki(&unhex(ED_PUB_HEX))), &p));
    }

    #[test]
    fn openssh_ed25519_parses_known_seed() {
        let armored = openssh_key(&SSH_SEED, &unhex(SSH_PUB_HEX), b"none");
        assert_eq!(parse_openssh_ed25519(&armored), Ok(SSH_SEED));
    }

    #[test]
    fn openssh_encrypted_key_refused() {
        let armored = openssh_key(&SSH_SEED, &unhex(SSH_PUB_HEX), b"aes256-ctr");
        assert_eq!(parse_openssh_ed25519(&armored), Err(IdentityError::Encrypted));
    }

    #[test]
    fn openssh_public_mismatch_refused() {
        let armored = openssh_key(&SSH_SEED, &[0x44u8; 32], b"none");
        assert_eq!(parse_openssh_ed25519(&armored), Err(IdentityError::PublicKeyMismatch));
    }

    #[test]
    fn ssh_fingerprint_matches_ssh_keygen() {
        let mut pk = [0u8; 32];
        pk.copy_from_slice(&unhex(SSH_PUB_HEX));
        assert_eq!(ssh_ed25519_fingerprint(&pk), SSH_FP);
    }

    #[test]
    fn base64_round_trip_and_rejections() {
        assert_eq!(base64_decode(b"Zm9v").unwrap(), b"foo".to_vec());
        assert_eq!(base64_decode(b"Zm8=").unwrap(), b"fo".to_vec());
        assert_eq!(base64_decode(b"Zm\r\n9v").unwrap(), b"foo".to_vec());
        assert!(base64_decode(b"Zm9").is_none());
        assert!(base64_decode(b"Zm9=v").is_none());
        assert!(base64_decode(b"Zm9*").is_none());
        assert_eq!(base64_encode_nopad(b"foo"), "Zm9v");
        assert_eq!(base64_encode_nopad(b"fo"), "Zm8");
    }
}
```

- [ ] **Step 3: Run and confirm failure.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin identity_material_tests` → compile error: `couldn't read src/kernel/identity_material.rs` (file not found).

- [ ] **Step 4: Create `src/kernel/identity_material.rs`:**

```rust
//! Parsers and signing helpers for the provisioned device identity: the TLS
//! server key + certificate (branding `tls_key_pem` / `tls_cert_pem`) and the
//! SSH host key (branding `ssh_host_key`).
//!
//! KEYS-2 (2026-09-29 gap review [security-crypto-trust-03/04/v01]): build.rs
//! embedded those branding files but nothing parsed them, so the TLS server
//! fell back to a synthetic certificate carrying trusted-key slot 0xD604 (the
//! same bytes it signed CertificateVerify with) and sshd generated a fresh
//! host key on every boot.  This module is the parsing half of the fix;
//! device_identity.rs and sshd.rs consume it.
//!
//! Leaf module by design (core + alloc + RustCrypto + the leaf TLS helpers
//! x509_spki / tls_cv_verify) so tests/kernel_unit_tests.rs #[path]-mounts it
//! and drives it with real Ed25519 / P-256 key material.  Nothing here reads
//! the filesystem, touches MMIO or kernel globals.
//!
//! PEM armor lines are assembled at runtime from ARMOR_* + label, so this file
//! never contains a literal private-key armor line (the detect-private-key
//! pre-commit hook and the gitleaks `private-key` rule match those).
//!
//! Controls: IEC 81001-5-1 §5.4.5 (key management), SOC 2 CC6.1,
//! HIPAA §164.312(e)(1) (the identity every TLS listener presents).

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::kernel::tls_cv_verify::{
    build_signed_content, CvPubKey, CONTEXT_SERVER, SIG_SCHEME_ECDSA_P256_SHA256,
    SIG_SCHEME_ED25519,
};
use crate::kernel::x509_spki::{parse_ed25519_spki, parse_p256_spki};

pub const LABEL_PKCS8: &[u8] = b"PRIVATE KEY";
pub const LABEL_SEC1_EC: &[u8] = b"EC PRIVATE KEY";
pub const LABEL_PKCS8_ENCRYPTED: &[u8] = b"ENCRYPTED PRIVATE KEY";
pub const LABEL_OPENSSH: &[u8] = b"OPENSSH PRIVATE KEY";
pub const LABEL_CERTIFICATE: &[u8] = b"CERTIFICATE";

const ARMOR_BEGIN: &[u8] = b"-----BEGIN ";
const ARMOR_END: &[u8] = b"-----END ";
const ARMOR_TAIL: &[u8] = b"-----";
/// RFC 1421 header OpenSSL writes into legacy password-protected PEM.
const LEGACY_ENCRYPTED_HEADER: &[u8] = b"Proc-Type: 4,ENCRYPTED";

const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX0: u8 = 0xA0;
const TAG_CTX1: u8 = 0xA1;

/// AlgorithmIdentifier contents for id-Ed25519 (RFC 8410 §3: OID, no params).
const ALG_ED25519: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x70];
/// AlgorithmIdentifier contents for id-ecPublicKey + secp256r1 (RFC 5480 §2.1.1).
const ALG_EC_P256: &[u8] = &[
    0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE,
    0x3D, 0x03, 0x01, 0x07,
];
const OID_SECP256R1: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OPENSSH_MAGIC: &[u8] = b"openssh-key-v1\0";
const SSH_ED25519: &[u8] = b"ssh-ed25519";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// No armor block with the expected label.
    NoPem,
    /// Password-protected key (PKCS#8 EncryptedPrivateKeyInfo, legacy
    /// Proc-Type PEM, or an OpenSSH key with a cipher).  Unattended boot
    /// cannot prompt for a passphrase, so these are refused, never guessed.
    Encrypted,
    /// DER / OpenSSH structure violation.
    Malformed,
    /// Well-formed key of an algorithm the TLS server cannot sign with.
    UnsupportedAlgorithm,
    /// Scalar outside the curve order / not a usable key.
    InvalidKey,
    /// The file's embedded public key disagrees with its private key.
    PublicKeyMismatch,
}

impl IdentityError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoPem => "no-pem-block",
            Self::Encrypted => "encrypted-key-refused",
            Self::Malformed => "malformed",
            Self::UnsupportedAlgorithm => "unsupported-algorithm",
            Self::InvalidKey => "invalid-key",
            Self::PublicKeyMismatch => "public-key-mismatch",
        }
    }
}

/// A private signing key for the TLS server identity.  Zeroized on drop.
pub enum IdentityKey {
    Ed25519 { seed: [u8; 32] },
    P256 { scalar: [u8; 32] },
}

impl Drop for IdentityKey {
    fn drop(&mut self) {
        match self {
            IdentityKey::Ed25519 { seed } => seed.zeroize(),
            IdentityKey::P256 { scalar } => scalar.zeroize(),
        }
    }
}

impl IdentityKey {
    /// RFC 8446 §4.2.3 SignatureScheme this key signs CertificateVerify with.
    pub fn scheme(&self) -> [u8; 2] {
        match self {
            IdentityKey::Ed25519 { .. } => SIG_SCHEME_ED25519,
            IdentityKey::P256 { .. } => SIG_SCHEME_ECDSA_P256_SHA256,
        }
    }

    /// Public half, in the same representation the TLS verifiers use.
    pub fn public_key(&self) -> Option<CvPubKey> {
        match self {
            IdentityKey::Ed25519 { seed } => Some(CvPubKey::Ed25519(
                ed25519_dalek::SigningKey::from_bytes(seed)
                    .verifying_key()
                    .to_bytes(),
            )),
            IdentityKey::P256 { scalar } => {
                let sk = p256::ecdsa::SigningKey::from_slice(scalar).ok()?;
                let point = sk.verifying_key().to_encoded_point(false);
                let bytes = point.as_bytes();
                if bytes.len() != 65 {
                    return None;
                }
                let mut out = [0u8; 65];
                out.copy_from_slice(bytes);
                Some(CvPubKey::P256(out))
            }
        }
    }
}

/// Human label for a SignatureScheme (boot / CLI output only).
pub fn scheme_label(scheme: [u8; 2]) -> &'static str {
    if scheme == SIG_SCHEME_ED25519 {
        "ed25519"
    } else if scheme == SIG_SCHEME_ECDSA_P256_SHA256 {
        "ecdsa_secp256r1_sha256"
    } else {
        "unknown"
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn armor(prefix: &[u8], label: &[u8]) -> Vec<u8> {
    let mut line = Vec::with_capacity(prefix.len() + label.len() + ARMOR_TAIL.len());
    line.extend_from_slice(prefix);
    line.extend_from_slice(label);
    line.extend_from_slice(ARMOR_TAIL);
    line
}

/// Decode the first PEM block with exactly `label`.  Returns `None` when
/// the block is absent, malformed, or carries legacy encryption headers.
pub fn pem_decode(pem: &[u8], label: &[u8]) -> Option<Vec<u8>> {
    let begin = armor(ARMOR_BEGIN, label);
    let end = armor(ARMOR_END, label);
    let start = find(pem, &begin)? + begin.len();
    let stop = start + find(&pem[start..], &end)?;
    let body = &pem[start..stop];
    if find(body, LEGACY_ENCRYPTED_HEADER).is_some() {
        return None;
    }
    base64_decode(body)
}

/// RFC 4648 standard-alphabet base64 decoder; whitespace ignored, padding
/// only at the end, total quanta must be complete.
pub fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut pad = 0usize;
    let mut seen = 0usize;
    for &c in input {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pad += 1;
                seen += 1;
                continue;
            }
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        if pad > 0 {
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        seen += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    if seen % 4 != 0 || pad > 2 {
        return None;
    }
    Some(out)
}

/// Base64 without padding (OpenSSH fingerprint convention).
pub fn base64_encode_nopad(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() * 4 + 2) / 3);
    for chunk in data.chunks(3) {
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = ((chunk[0] as u32) << 16) | ((b1 as u32) << 8) | b2 as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

/// One DER TLV: (tag, contents, rest).  Short form and minimal 1-/2-byte
/// long form only — identity files are small and DER forbids anything else.
fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let first = input[1];
    let (len, header) = if first < 0x80 {
        (first as usize, 2)
    } else if first == 0x81 {
        let l = *input.get(2)? as usize;
        if l < 0x80 {
            return None;
        }
        (l, 3)
    } else if first == 0x82 {
        let l = ((*input.get(2)? as usize) << 8) | *input.get(3)? as usize;
        if l < 0x100 {
            return None;
        }
        (l, 4)
    } else {
        return None;
    };
    let end = header.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[header..end], &input[end..]))
}

/// PKCS#8 PrivateKeyInfo / OneAsymmetricKey (RFC 5208, RFC 5958) holding an
/// Ed25519 (RFC 8410) or P-256 (RFC 5915 inside) private key.
pub fn parse_pkcs8(der: &[u8]) -> Result<IdentityKey, IdentityError> {
    use IdentityError::{Malformed, UnsupportedAlgorithm};
    let (tag, body, rest) = read_tlv(der).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE || !rest.is_empty() {
        return Err(Malformed);
    }
    let (tag, version, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_INTEGER || !matches!(version, [0x00] | [0x01]) {
        return Err(Malformed);
    }
    let (tag, alg, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE {
        return Err(Malformed);
    }
    // Trailing [0] attributes / [1] publicKey (v2) are allowed and ignored;
    // the public key is re-derived from the private key instead.
    let (tag, private_key, _optional) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_OCTET_STRING {
        return Err(Malformed);
    }
    if alg == ALG_ED25519 {
        let (tag, seed_bytes, rest) = read_tlv(private_key).ok_or(Malformed)?;
        if tag != TAG_OCTET_STRING || seed_bytes.len() != 32 || !rest.is_empty() {
            return Err(Malformed);
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(seed_bytes);
        let key = IdentityKey::Ed25519 { seed };
        seed.zeroize();
        Ok(key)
    } else if alg == ALG_EC_P256 {
        parse_sec1(private_key)
    } else {
        Err(UnsupportedAlgorithm)
    }
}

/// SEC1 ECPrivateKey (RFC 5915) for P-256.  An embedded public key, when
/// present, must equal the one derived from the scalar.
pub fn parse_sec1(der: &[u8]) -> Result<IdentityKey, IdentityError> {
    use IdentityError::{InvalidKey, Malformed, PublicKeyMismatch, UnsupportedAlgorithm};
    let (tag, body, rest) = read_tlv(der).ok_or(Malformed)?;
    if tag != TAG_SEQUENCE || !rest.is_empty() {
        return Err(Malformed);
    }
    let (tag, version, body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_INTEGER || !matches!(version, [0x01]) {
        return Err(Malformed);
    }
    let (tag, private_octets, mut body) = read_tlv(body).ok_or(Malformed)?;
    if tag != TAG_OCTET_STRING || private_octets.len() != 32 {
        return Err(Malformed);
    }
    let mut embedded_public: Option<&[u8]> = None;
    while !body.is_empty() {
        let (tag, value, rest) = read_tlv(body).ok_or(Malformed)?;
        match tag {
            TAG_CTX0 => {
                if value != OID_SECP256R1 {
                    return Err(UnsupportedAlgorithm);
                }
            }
            TAG_CTX1 => {
                let (bit_tag, bits, bit_rest) = read_tlv(value).ok_or(Malformed)?;
                if bit_tag != TAG_BIT_STRING || !bit_rest.is_empty() || bits.len() != 66 || bits[0] != 0
                {
                    return Err(Malformed);
                }
                embedded_public = Some(&bits[1..]);
            }
            _ => return Err(Malformed),
        }
        body = rest;
    }
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(private_octets);
    let key = IdentityKey::P256 { scalar };
    scalar.zeroize();
    let derived = match key.public_key() {
        Some(CvPubKey::P256(point)) => point,
        _ => return Err(InvalidKey),
    };
    if let Some(public) = embedded_public {
        if public != &derived[..] {
            return Err(PublicKeyMismatch);
        }
    }
    Ok(key)
}

/// Parse the branding `tls_key_pem` file: PKCS#8 (Ed25519 or P-256) or SEC1
/// P-256.  Encrypted keys are refused explicitly.
pub fn parse_tls_key_pem(pem: &[u8]) -> Result<IdentityKey, IdentityError> {
    if let Some(mut der) = pem_decode(pem, LABEL_PKCS8) {
        let parsed = parse_pkcs8(&der);
        der.zeroize();
        return parsed;
    }
    if let Some(mut der) = pem_decode(pem, LABEL_SEC1_EC) {
        let parsed = parse_sec1(&der);
        der.zeroize();
        return parsed;
    }
    if pem_decode(pem, LABEL_PKCS8_ENCRYPTED).is_some() || find(pem, LEGACY_ENCRYPTED_HEADER).is_some()
    {
        return Err(IdentityError::Encrypted);
    }
    Err(IdentityError::NoPem)
}

/// True when the certificate's SubjectPublicKeyInfo is exactly `key`'s
/// public key — the invariant that makes a served certificate honest.
pub fn cert_matches_key(cert_der: &[u8], key: &IdentityKey) -> bool {
    match key.public_key() {
        Some(CvPubKey::Ed25519(pk)) => parse_ed25519_spki(cert_der) == Some(pk),
        Some(CvPubKey::P256(pk)) => parse_p256_spki(cert_der).map(|c| c == pk).unwrap_or(false),
        None => false,
    }
}

/// Server CertificateVerify signature (RFC 8446 §4.4.3) over `transcript`.
/// Ed25519 → 64-byte signature (0x0807); P-256 → DER ECDSA (0x0403,
/// RFC 6979 deterministic nonce, so no RNG dependency at handshake time).
pub fn sign_cert_verify(key: &IdentityKey, transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
    let signed = build_signed_content(CONTEXT_SERVER, transcript);
    match key {
        IdentityKey::Ed25519 { seed } => {
            use ed25519_dalek::Signer;
            let sk = ed25519_dalek::SigningKey::from_bytes(seed);
            Some((SIG_SCHEME_ED25519, sk.sign(&signed).to_bytes().to_vec()))
        }
        IdentityKey::P256 { scalar } => {
            use p256::ecdsa::signature::Signer;
            let sk = p256::ecdsa::SigningKey::from_slice(scalar).ok()?;
            let sig: p256::ecdsa::Signature = sk.sign(&signed);
            Some((SIG_SCHEME_ECDSA_P256_SHA256, sig.to_der().as_bytes().to_vec()))
        }
    }
}

struct SshReader<'a> {
    buf: &'a [u8],
}

impl<'a> SshReader<'a> {
    fn u32(&mut self) -> Result<u32, IdentityError> {
        if self.buf.len() < 4 {
            return Err(IdentityError::Malformed);
        }
        let v = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        self.buf = &self.buf[4..];
        Ok(v)
    }

    fn string(&mut self) -> Result<&'a [u8], IdentityError> {
        let len = self.u32()? as usize;
        if self.buf.len() < len {
            return Err(IdentityError::Malformed);
        }
        let (s, rest) = self.buf.split_at(len);
        self.buf = rest;
        Ok(s)
    }
}

/// Parse an unencrypted OpenSSH-format Ed25519 private key (the format
/// `ssh-keygen -t ed25519 -N ""` writes; PROTOCOL.key) and return its seed.
pub fn parse_openssh_ed25519(pem: &[u8]) -> Result<[u8; 32], IdentityError> {
    let mut blob = pem_decode(pem, LABEL_OPENSSH).ok_or(IdentityError::NoPem)?;
    let parsed = parse_openssh_blob(&blob);
    blob.zeroize();
    parsed
}

fn parse_openssh_blob(b: &[u8]) -> Result<[u8; 32], IdentityError> {
    use IdentityError::{Encrypted, Malformed, PublicKeyMismatch, UnsupportedAlgorithm};
    if !b.starts_with(OPENSSH_MAGIC) {
        return Err(Malformed);
    }
    let mut r = SshReader { buf: &b[OPENSSH_MAGIC.len()..] };
    let cipher = r.string()?;
    let kdf = r.string()?;
    let _kdf_options = r.string()?;
    if cipher != b"none" || kdf != b"none" {
        return Err(Encrypted);
    }
    if r.u32()? != 1 {
        return Err(Malformed);
    }
    let public_blob = r.string()?;
    let private_section = r.string()?;
    if !r.buf.is_empty() {
        return Err(Malformed);
    }
    let mut p = SshReader { buf: public_blob };
    if p.string()? != SSH_ED25519 {
        return Err(UnsupportedAlgorithm);
    }
    let public = p.string()?;
    if public.len() != 32 {
        return Err(Malformed);
    }
    let mut s = SshReader { buf: private_section };
    if s.u32()? != s.u32()? {
        return Err(Malformed);
    }
    if s.string()? != SSH_ED25519 {
        return Err(UnsupportedAlgorithm);
    }
    if s.string()? != public {
        return Err(PublicKeyMismatch);
    }
    let secret = s.string()?;
    if secret.len() != 64 || &secret[32..] != public {
        return Err(PublicKeyMismatch);
    }
    let _comment = s.string()?;
    for (i, &byte) in s.buf.iter().enumerate() {
        if byte as usize != i + 1 {
            return Err(Malformed);
        }
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&secret[..32]);
    let derived = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    if &derived[..] != public {
        seed.zeroize();
        return Err(PublicKeyMismatch);
    }
    Ok(seed)
}

/// OpenSSH SHA256 fingerprint of an Ed25519 public key
/// (`ssh-keygen -lf` format: "SHA256:" + unpadded base64 of the blob hash).
pub fn ssh_ed25519_fingerprint(pk: &[u8; 32]) -> String {
    let mut blob = Vec::with_capacity(4 + SSH_ED25519.len() + 4 + 32);
    blob.extend_from_slice(&(SSH_ED25519.len() as u32).to_be_bytes());
    blob.extend_from_slice(SSH_ED25519);
    blob.extend_from_slice(&32u32.to_be_bytes());
    blob.extend_from_slice(pk);
    let digest = Sha256::digest(&blob);
    let mut out = String::from("SHA256:");
    out.push_str(&base64_encode_nopad(&digest));
    out
}
```

Note on `if s.u32()? != s.u32()?`: both reads happen left to right (check1 then check2), which is what the OpenSSH format needs.

- [ ] **Step 5: Register the module.** In `src/kernel/mod.rs` add `pub mod identity_material;` in alphabetical order among the existing `pub mod` lines (before `pub mod miot;` at line 135, after the last `h…` module).

- [ ] **Step 6: Run tests — expect PASS.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin identity_material_tests` → `17 passed`. Then `cargo build --target aarch64-unknown-none` → builds (module compiled, not yet used: `#![allow(dead_code)]`).

- [ ] **Step 7: Commit.**

```bash
git add src/kernel/identity_material.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(identity): parse provisioned TLS keys, certificates and SSH host keys

Pure leaf module for PKCS#8 (Ed25519, P-256), SEC1, OpenSSH Ed25519, PEM and
base64, plus CertificateVerify signing and cert/key SPKI matching. Encrypted
keys are refused. Host-tested against cross-implementation vectors.
Gap review security-crypto-trust-03, -04, -v01 (parsing half).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-3: Pure ClientHello-extension parser and TLS 1.3 key-update helpers (`tls_hello_ext.rs`) + fuzz target

Foundation for [security-crypto-trust-12] and the scheme negotiation in KEYS-5.

**Files:**
- Create: `src/kernel/tls_hello_ext.rs`, `fuzz/fuzz_targets/tls_hello_ext.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod tls_hello_ext;` after `pub mod tls_cv_verify;`, line 203), `fuzz/Cargo.toml` (deps + bin)
- Test: `tests/kernel_unit_tests.rs` (append module)

**Interfaces:**
- Produces: `HelloExtensions<'a> { sig_algs, alpn, server_name }`, `HelloExtError { Truncated, Duplicate, Malformed, NoApplicationProtocol }`, `parse_extensions(&[u8]) -> Result<HelloExtensions, HelloExtError>`, `offers_sig_scheme(&[u8], [u8; 2]) -> bool`, `select_alpn(&[u8], &[&'static [u8]]) -> Result<Option<&'static [u8]>, HelloExtError>`, `encrypted_extensions(Option<&[u8]>) -> Vec<u8>`, `hkdf_expand_label(&[u8; 32], &[u8], &[u8], &mut [u8]) -> bool`, `next_traffic_secret(&[u8; 32]) -> [u8; 32]`, `key_update_msg(bool) -> [u8; 5]`, `parse_key_update(&[u8]) -> Option<bool>`; constants `EXT_SERVER_NAME`, `EXT_SIGNATURE_ALGORITHMS`, `EXT_ALPN`, `HS_KEY_UPDATE`, `MAX_SNI_LEN`, `ALPN_H2`, `ALPN_HTTP11`, `ALPN_HTTPS_LISTENER`, `ALPN_GRPC_LISTENER`, `ALPN_NONE`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
// ── tls_hello_ext — KEYS-3 (2026-09-29 [security-crypto-trust-12]) ─────────
#[allow(dead_code)]
#[path = "../src/kernel/tls_hello_ext.rs"]
mod kernel_tls_hello_ext;

mod tls_hello_ext_tests {
    use super::kernel_tls_hello_ext::*;
    use std::vec::Vec;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn ext(t: u16, data: &[u8]) -> Vec<u8> {
        let mut v = t.to_be_bytes().to_vec();
        v.extend_from_slice(&(data.len() as u16).to_be_bytes());
        v.extend_from_slice(data);
        v
    }

    fn with_len16(body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u16).to_be_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    fn sni(host: &[u8]) -> Vec<u8> {
        let mut entry = vec![0u8];
        entry.extend_from_slice(&(host.len() as u16).to_be_bytes());
        entry.extend_from_slice(host);
        with_len16(&entry)
    }

    fn alpn(names: &[&[u8]]) -> Vec<u8> {
        let mut list = Vec::new();
        for n in names {
            list.push(n.len() as u8);
            list.extend_from_slice(n);
        }
        with_len16(&list)
    }

    fn sample_block() -> Vec<u8> {
        let mut block = Vec::new();
        block.extend(ext(EXT_SERVER_NAME, &sni(b"device.example")));
        block.extend(ext(0x002B, &[0x02, 0x03, 0x04])); // supported_versions: ignored
        block.extend(ext(EXT_SIGNATURE_ALGORITHMS, &with_len16(&[0x04, 0x03, 0x08, 0x07])));
        block.extend(ext(EXT_ALPN, &alpn(&[b"h2", b"http/1.1"])));
        block
    }

    #[test]
    fn parses_sig_algs_alpn_and_sni() {
        let block = sample_block();
        let exts = parse_extensions(&block).expect("well-formed block");
        assert_eq!(exts.sig_algs, Some(&[0x04u8, 0x03, 0x08, 0x07][..]));
        assert_eq!(exts.server_name, Some(&b"device.example"[..]));
        assert_eq!(exts.alpn.map(|l| l.len()), Some(1 + 2 + 1 + 8));
    }

    #[test]
    fn missing_sig_algs_is_none() {
        let block = ext(EXT_ALPN, &alpn(&[b"h2"]));
        assert_eq!(parse_extensions(&block).unwrap().sig_algs, None);
    }

    #[test]
    fn duplicate_extension_rejected() {
        let mut block = sample_block();
        block.extend(ext(EXT_ALPN, &alpn(&[b"h2"])));
        assert_eq!(parse_extensions(&block).err(), Some(HelloExtError::Duplicate));
    }

    #[test]
    fn truncated_extension_rejected() {
        let mut block = sample_block();
        block.truncate(block.len() - 3);
        assert_eq!(parse_extensions(&block).err(), Some(HelloExtError::Truncated));
    }

    #[test]
    fn zero_length_alpn_name_and_odd_sig_algs_rejected() {
        let bad_alpn = ext(EXT_ALPN, &with_len16(&[0x00]));
        assert_eq!(parse_extensions(&bad_alpn).err(), Some(HelloExtError::Malformed));
        let bad_sig = ext(EXT_SIGNATURE_ALGORITHMS, &with_len16(&[0x08]));
        assert_eq!(parse_extensions(&bad_sig).err(), Some(HelloExtError::Malformed));
    }

    #[test]
    fn oversized_sni_rejected() {
        let long = vec![b'a'; MAX_SNI_LEN + 1];
        assert_eq!(
            parse_extensions(&ext(EXT_SERVER_NAME, &sni(&long))).err(),
            Some(HelloExtError::Malformed)
        );
    }

    #[test]
    fn offers_sig_scheme_matches_exact_pairs() {
        let list = [0x04u8, 0x03, 0x08, 0x07];
        assert!(offers_sig_scheme(&list, [0x08, 0x07]));
        assert!(offers_sig_scheme(&list, [0x04, 0x03]));
        assert!(!offers_sig_scheme(&list, [0x03, 0x08]), "misaligned pair must not match");
        assert!(!offers_sig_scheme(&list, [0x08, 0x04]));
    }

    #[test]
    fn select_alpn_uses_server_preference_and_refuses_no_overlap() {
        let client = &alpn(&[b"http/1.1", b"h2"])[2..];
        assert_eq!(select_alpn(client, ALPN_GRPC_LISTENER), Ok(Some(ALPN_H2)));
        assert_eq!(select_alpn(client, ALPN_HTTPS_LISTENER), Ok(Some(ALPN_HTTP11)));
        let only_h2 = &alpn(&[b"h2"])[2..];
        assert_eq!(
            select_alpn(only_h2, ALPN_HTTPS_LISTENER),
            Err(HelloExtError::NoApplicationProtocol)
        );
        assert_eq!(select_alpn(only_h2, ALPN_NONE), Ok(None));
    }

    #[test]
    fn encrypted_extensions_encoding() {
        assert_eq!(encrypted_extensions(None), vec![0x08, 0x00, 0x00, 0x02, 0x00, 0x00]);
        assert_eq!(
            encrypted_extensions(Some(b"h2")),
            vec![0x08, 0x00, 0x00, 0x0B, 0x00, 0x09, 0x00, 0x10, 0x00, 0x05, 0x00, 0x03, 0x02, b'h', b'2']
        );
    }

    #[test]
    fn hkdf_expand_label_matches_rfc8448() {
        // RFC 8448 §3 "{server} derive write traffic keys for handshake data".
        let mut prk = [0u8; 32];
        prk.copy_from_slice(&unhex(
            "b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38",
        ));
        let mut key = [0u8; 16];
        assert!(hkdf_expand_label(&prk, b"key", &[], &mut key));
        assert_eq!(key.to_vec(), unhex("3fce516009c21727d0f2e4e86ee403bc"));
        let mut iv = [0u8; 12];
        assert!(hkdf_expand_label(&prk, b"iv", &[], &mut iv));
        assert_eq!(iv.to_vec(), unhex("5d313eb2671276ee13000b30"));
        // "traffic upd" (RFC 8446 §7.2), vector computed with Python hmac.
        assert_eq!(
            next_traffic_secret(&prk).to_vec(),
            unhex("c5847ffa1bfea2d5c409eee45d2813181327a78a52ee6d02d8a5e10fbf0fface")
        );
    }

    #[test]
    fn key_update_round_trip() {
        assert_eq!(key_update_msg(true), [HS_KEY_UPDATE, 0, 0, 1, 1]);
        assert_eq!(key_update_msg(false), [HS_KEY_UPDATE, 0, 0, 1, 0]);
        assert_eq!(parse_key_update(&[1]), Some(true));
        assert_eq!(parse_key_update(&[0]), Some(false));
        assert_eq!(parse_key_update(&[2]), None);
        assert_eq!(parse_key_update(&[]), None);
    }
}
```

- [ ] **Step 2: Run and confirm failure.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tls_hello_ext_tests` → compile error: file `src/kernel/tls_hello_ext.rs` not found.

- [ ] **Step 3: Create `src/kernel/tls_hello_ext.rs`:**

```rust
//! TLS 1.3 ClientHello extension parsing and key-schedule helpers for the
//! in-kernel TLS server (src/kernel/tls.rs).
//!
//! KEYS-3 (2026-09-29 gap review [security-crypto-trust-12]): the server never
//! read signature_algorithms, ALPN or server_name, and it could not re-key
//! (it failed the session closed at 2^24 records).  The parsing lives here
//! as a pure leaf so it is host-tested (tests/kernel_unit_tests.rs) and
//! fuzzed (fuzz/fuzz_targets/tls_hello_ext.rs): the ClientHello is the first
//! attacker-controlled input every TLS listener (https, grpc, FHIR, MLLP,
//! DICOM, IEEE 11073) sees.  Controls: IEC 62443-4-2 CR 3.1, SOC 2 CC6.7.

#![allow(dead_code)]

use alloc::vec::Vec;
use hkdf::Hkdf;
use sha2::Sha256;

pub const EXT_SERVER_NAME: u16 = 0x0000;
pub const EXT_SIGNATURE_ALGORITHMS: u16 = 0x000D;
pub const EXT_ALPN: u16 = 0x0010;
pub const HS_ENCRYPTED_EXTENSIONS: u8 = 0x08;
/// RFC 8446 §4.6.3 KeyUpdate handshake type.
pub const HS_KEY_UPDATE: u8 = 0x18;
/// RFC 6066 §3: HostName is at most 255 bytes.
pub const MAX_SNI_LEN: usize = 255;

pub const ALPN_H2: &[u8] = b"h2";
pub const ALPN_HTTP11: &[u8] = b"http/1.1";
/// https.rs speaks HTTP/1.1 only.
pub const ALPN_HTTPS_LISTENER: &[&[u8]] = &[ALPN_HTTP11];
/// grpc.rs speaks HTTP/2 only.
pub const ALPN_GRPC_LISTENER: &[&[u8]] = &[ALPN_H2];
/// Medical listeners (MLLP/DICOM/11073) do not negotiate ALPN.
pub const ALPN_NONE: &[&[u8]] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloExtError {
    Truncated,
    Duplicate,
    Malformed,
    /// RFC 7301 §3.2: ALPN configured but no overlap → alert 120.
    NoApplicationProtocol,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HelloExtensions<'a> {
    /// SignatureScheme list body (2-byte entries, length prefix stripped).
    pub sig_algs: Option<&'a [u8]>,
    /// ProtocolNameList body (1-byte-length names, length prefix stripped).
    pub alpn: Option<&'a [u8]>,
    /// First host_name entry of server_name.
    pub server_name: Option<&'a [u8]>,
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    if at + 2 > b.len() {
        return None;
    }
    Some(((b[at] as usize) << 8) | b[at + 1] as usize)
}

/// Parse the ClientHello `extensions` block (after its 2-byte length).
/// RFC 8446 §4.2: duplicate extension types are an error.
pub fn parse_extensions(block: &[u8]) -> Result<HelloExtensions<'_>, HelloExtError> {
    let mut out = HelloExtensions::default();
    let mut seen: Vec<u16> = Vec::new();
    let mut pos = 0usize;
    while pos < block.len() {
        let ext_type = be16(block, pos).ok_or(HelloExtError::Truncated)? as u16;
        let ext_len = be16(block, pos + 2).ok_or(HelloExtError::Truncated)?;
        let start = pos + 4;
        let end = start.checked_add(ext_len).ok_or(HelloExtError::Truncated)?;
        if end > block.len() {
            return Err(HelloExtError::Truncated);
        }
        if seen.contains(&ext_type) {
            return Err(HelloExtError::Duplicate);
        }
        seen.push(ext_type);
        let data = &block[start..end];
        match ext_type {
            EXT_SIGNATURE_ALGORITHMS => out.sig_algs = Some(parse_len16_list(data, 2)?),
            EXT_ALPN => {
                let list = parse_len16_list(data, 1)?;
                validate_alpn_list(list)?;
                out.alpn = Some(list);
            }
            EXT_SERVER_NAME => out.server_name = parse_sni(data)?,
            _ => {}
        }
        pos = end;
    }
    Ok(out)
}

/// `data` = u16 length || list; the list must be non-empty, a multiple of
/// `unit` bytes, and tile `data` exactly.
fn parse_len16_list(data: &[u8], unit: usize) -> Result<&[u8], HelloExtError> {
    let len = be16(data, 0).ok_or(HelloExtError::Malformed)?;
    if len == 0 || len + 2 != data.len() || len % unit != 0 {
        return Err(HelloExtError::Malformed);
    }
    Ok(&data[2..])
}

fn validate_alpn_list(list: &[u8]) -> Result<(), HelloExtError> {
    let mut p = 0usize;
    while p < list.len() {
        let n = list[p] as usize;
        if n == 0 || p + 1 + n > list.len() {
            return Err(HelloExtError::Malformed);
        }
        p += 1 + n;
    }
    Ok(())
}

fn parse_sni(data: &[u8]) -> Result<Option<&[u8]>, HelloExtError> {
    let list = parse_len16_list(data, 1)?;
    let mut p = 0usize;
    let mut host = None;
    while p < list.len() {
        if p + 3 > list.len() {
            return Err(HelloExtError::Malformed);
        }
        let name_type = list[p];
        let n = be16(list, p + 1).ok_or(HelloExtError::Malformed)?;
        let start = p + 3;
        let end = start + n;
        if n == 0 || end > list.len() {
            return Err(HelloExtError::Malformed);
        }
        if name_type == 0 {
            if host.is_some() {
                return Err(HelloExtError::Duplicate);
            }
            if n > MAX_SNI_LEN {
                return Err(HelloExtError::Malformed);
            }
            host = Some(&list[start..end]);
        }
        p = end;
    }
    Ok(host)
}

/// True when the client's signature_algorithms list contains `scheme`
/// (whole 2-byte entries only).
pub fn offers_sig_scheme(sig_algs: &[u8], scheme: [u8; 2]) -> bool {
    sig_algs
        .chunks_exact(2)
        .any(|c| c[0] == scheme[0] && c[1] == scheme[1])
}

/// RFC 7301 §3.2 selection in SERVER preference order.  `Ok(None)` when
/// the listener has no ALPN configuration (client offer ignored).
pub fn select_alpn(
    client_list: &[u8],
    server_prefs: &[&'static [u8]],
) -> Result<Option<&'static [u8]>, HelloExtError> {
    if server_prefs.is_empty() {
        return Ok(None);
    }
    for pref in server_prefs {
        let mut p = 0usize;
        while p < client_list.len() {
            let n = client_list[p] as usize;
            if p + 1 + n > client_list.len() {
                return Err(HelloExtError::Malformed);
            }
            if &client_list[p + 1..p + 1 + n] == *pref {
                return Ok(Some(*pref));
            }
            p += 1 + n;
        }
    }
    Err(HelloExtError::NoApplicationProtocol)
}

/// EncryptedExtensions handshake message, optionally carrying the selected
/// ALPN protocol (RFC 8446 §4.3.1, RFC 7301 §3.1).
pub fn encrypted_extensions(alpn: Option<&[u8]>) -> Vec<u8> {
    let mut exts = Vec::new();
    if let Some(p) = alpn {
        let list_len = 1 + p.len();
        exts.extend_from_slice(&EXT_ALPN.to_be_bytes());
        exts.extend_from_slice(&((list_len + 2) as u16).to_be_bytes());
        exts.extend_from_slice(&(list_len as u16).to_be_bytes());
        exts.push(p.len() as u8);
        exts.extend_from_slice(p);
    }
    let body_len = 2 + exts.len();
    let mut msg = Vec::with_capacity(4 + body_len);
    msg.push(HS_ENCRYPTED_EXTENSIONS);
    msg.push((body_len >> 16) as u8);
    msg.push((body_len >> 8) as u8);
    msg.push(body_len as u8);
    msg.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    msg.extend_from_slice(&exts);
    msg
}

/// HKDF-Expand-Label (RFC 8446 §7.1) with SHA-256; `out.len()` is the
/// requested length.  Returns false only if HKDF rejects the length.
pub fn hkdf_expand_label(secret: &[u8; 32], label: &[u8], context: &[u8], out: &mut [u8]) -> bool {
    let mut info = Vec::with_capacity(2 + 1 + 6 + label.len() + 1 + context.len());
    info.extend_from_slice(&(out.len() as u16).to_be_bytes());
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    match Hkdf::<Sha256>::from_prk(secret) {
        Ok(hk) => hk.expand(&info, out).is_ok(),
        Err(_) => false,
    }
}

/// RFC 8446 §7.2: application_traffic_secret_N+1.
pub fn next_traffic_secret(secret: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let _ = hkdf_expand_label(secret, b"traffic upd", &[], &mut out);
    out
}

/// KeyUpdate handshake message (RFC 8446 §4.6.3).
pub fn key_update_msg(update_requested: bool) -> [u8; 5] {
    [HS_KEY_UPDATE, 0, 0, 1, update_requested as u8]
}

/// Parse a KeyUpdate body; any value other than 0/1 is illegal_parameter.
pub fn parse_key_update(body: &[u8]) -> Option<bool> {
    match body {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}
```

- [ ] **Step 4: Register the module.** `src/kernel/mod.rs`: add `pub mod tls_hello_ext;` directly after `pub mod tls_cv_verify;`.

- [ ] **Step 5: Add the fuzz target.** Create `fuzz/fuzz_targets/tls_hello_ext.rs`:

```rust
#![no_main]
//! Fuzz the TLS server's ClientHello extension parser (KEYS-3, 2026-09-29
//! [security-crypto-trust-12]).  Mounts the REAL kernel module — unlike the
//! older replica targets in this directory.
extern crate alloc;
use libfuzzer_sys::fuzz_target;

#[path = "../../src/kernel/tls_hello_ext.rs"]
mod tls_hello_ext;

fuzz_target!(|data: &[u8]| {
    if let Ok(exts) = tls_hello_ext::parse_extensions(data) {
        if let Some(list) = exts.sig_algs {
            let _ = tls_hello_ext::offers_sig_scheme(list, [0x08, 0x07]);
        }
        if let Some(alpn) = exts.alpn {
            let _ = tls_hello_ext::select_alpn(alpn, tls_hello_ext::ALPN_HTTPS_LISTENER);
            let _ = tls_hello_ext::select_alpn(alpn, tls_hello_ext::ALPN_GRPC_LISTENER);
        }
    }
    let _ = tls_hello_ext::parse_key_update(data);
});
```

In `fuzz/Cargo.toml` add under `[dependencies]`:

```toml
hkdf = { version = "0.12", default-features = false }
sha2 = { version = "0.10", default-features = false }
```

and a new bin section after `webhook_url`:

```toml
[[bin]]
name = "tls_hello_ext"
path = "fuzz_targets/tls_hello_ext.rs"
test = false
doc = false
```

- [ ] **Step 6: Run tests — expect PASS.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tls_hello_ext_tests` → `11 passed`. `cargo build --target aarch64-unknown-none` → OK. Optional (needs nightly + cargo-fuzz): `cd fuzz && cargo fuzz run tls_hello_ext -- -max_total_time=60` → no crash.

- [ ] **Step 7: Commit.**

```bash
git add src/kernel/tls_hello_ext.rs src/kernel/mod.rs tests/kernel_unit_tests.rs fuzz/Cargo.toml fuzz/fuzz_targets/tls_hello_ext.rs
git commit -m "feat(tls): pure ClientHello extension parser and TLS 1.3 key-update helpers

Parses signature_algorithms, ALPN and server_name with duplicate/length
checks, selects ALPN in server order, builds EncryptedExtensions and derives
the RFC 8446 traffic-update secret (RFC 8448 vectors). Adds a cargo-fuzz
target that mounts the real module. Gap review security-crypto-trust-12.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-4: Build plumbing — identity file paths, role public keys, MAC override, `ca_cert_pem` honesty, `DEV_FEATURE`

Makes per-device identity injectable without editing `branding.yaml` (the FS-seed pattern) and prepares every env var later tasks consume.

**Files:**
- Modify: `build.rs:147-160` (rerun lines), `:190-197` (embedding), `:1302-1320` (pubkey pass-through)
- Modify: `branding.yaml:129-134` (`ca_cert_pem` comment)
- Modify: `Makefile:33-41` (feature variables)

**Interfaces:**
- Produces build-time envs consumed later: `NEXUSAI_TLS_CERT_PEM_PATH`, `NEXUSAI_TLS_KEY_PEM_PATH`, `NEXUSAI_CA_CERT_PEM_PATH`, `NEXUSAI_SSH_HOST_KEY_PATH` (override the branding paths; relative paths resolve against the repo root, absolute paths are used as-is — `Path::join` semantics); `NEXUSAI_PIN_VERIFY_PUBKEY`, `NEXUSAI_SSH_ADMIN_PUBKEY`, `NEXUSAI_CONF_VERIFY_PUBKEY`, `NEXUSAI_MIOT_CA_PUBKEY` (64 hex chars, passed to `option_env!`); `NEXUSAI_GMAC_MAC` (`aa:bb:cc:dd:ee:ff`, unicast); Make variable `DEV_FEATURE`.

- [ ] **Step 1: Identity path overrides.** In `build.rs::generate_branding`, after `println!("cargo:rerun-if-env-changed=NEXUSAI_FS_KEY_SEED_PATH");` add:

```rust
    // KEYS-4 (2026-09-29 gap review [security-crypto-trust-03/04]): per-device
    // identity files come from the provisioning bundle
    // (tools/provision_device.py) without rewriting branding.yaml — same
    // pattern as NEXUSAI_FS_KEY_SEED_PATH.  Paths are joined onto the repo
    // root, so absolute paths work unchanged.
    println!("cargo:rerun-if-env-changed=NEXUSAI_TLS_CERT_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_TLS_KEY_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CA_CERT_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_SSH_HOST_KEY_PATH");
```

Replace the four lines

```rust
    let tls_cert_const = embed_optional_file(&manifest_dir, &b.tls_cert_pem, "TLS_CERT_PEM");
    let tls_key_const = embed_optional_file(&manifest_dir, &b.tls_key_pem, "TLS_KEY_PEM");
    let ca_cert_const = embed_optional_file(&manifest_dir, &b.ca_cert_pem, "CA_CERT_PEM");
    let ssh_key_const = embed_optional_file(&manifest_dir, &b.ssh_host_key, "SSH_HOST_KEY");
```

with:

```rust
    let tls_cert_path =
        parse_env_string("NEXUSAI_TLS_CERT_PEM_PATH").unwrap_or_else(|| b.tls_cert_pem.clone());
    let tls_key_path =
        parse_env_string("NEXUSAI_TLS_KEY_PEM_PATH").unwrap_or_else(|| b.tls_key_pem.clone());
    let ca_cert_path =
        parse_env_string("NEXUSAI_CA_CERT_PEM_PATH").unwrap_or_else(|| b.ca_cert_pem.clone());
    let ssh_key_path =
        parse_env_string("NEXUSAI_SSH_HOST_KEY_PATH").unwrap_or_else(|| b.ssh_host_key.clone());
    if !ca_cert_path.is_empty() {
        // [security-crypto-trust-11]: nothing reads CA_CERT_PEM; inbound mTLS
        // trust is the signed ZTPN pin manifest.  CA-anchored client-chain
        // validation is planned (ROT workstream) and needs trusted time.
        println!(
            "cargo:warning=ca_cert_pem is embedded but NOT consumed by this kernel; \
             inbound mTLS trust is the signed pin manifest (docs/security/KEY_ROLES.md)"
        );
    }
    let tls_cert_const = embed_optional_file(&manifest_dir, &tls_cert_path, "TLS_CERT_PEM");
    let tls_key_const = embed_optional_file(&manifest_dir, &tls_key_path, "TLS_KEY_PEM");
    let ca_cert_const = embed_optional_file(&manifest_dir, &ca_cert_path, "CA_CERT_PEM");
    let ssh_key_const = embed_optional_file(&manifest_dir, &ssh_key_path, "SSH_HOST_KEY");
```

- [ ] **Step 2: Role public keys and MAC override.** Replace the whole `// ── OTA dev/test trusted pubkey ...` block (from `println!("cargo:rerun-if-env-changed=NEXUSAI_OTA_TRUSTED_PUBKEY");` through the closing `}` of its `if let Ok(key) = ...`) with:

```rust
    // ── Role public keys (KEYS-4/KEYS-6, 2026-09-29 gap review
    // [security-crypto-trust-02]) ──────────────────────────────────────────
    // Pass-through ONLY: each env var holds 64 hex chars (an Ed25519 PUBLIC
    // key) that main.rs provisions into exactly one KeyRole slot of the
    // trusted-key registry before lock_registry().  DEV/TEST path — production
    // values arrive via the RFC 0002 Phase 5 OTP ceremony (ROT workstream).
    // No key value is ever written into source or a committed file; a build
    // without the env keeps that slot all-zero (fail closed).  Malformed
    // values are dropped here (with a warning) so option_env! stays None.
    //   NEXUSAI_OTA_TRUSTED_PUBKEY  → 0xD604 OtaVerify
    //   NEXUSAI_PIN_VERIFY_PUBKEY   → 0xD605 PinManifestVerify
    //   NEXUSAI_SSH_ADMIN_PUBKEY    → 0xD606 SshAdminPubkey
    //   NEXUSAI_CONF_VERIFY_PUBKEY  → 0xD607 ConfigVerify
    //   NEXUSAI_MIOT_CA_PUBKEY      → 0xD608 MiotCaVerify
    for name in [
        "NEXUSAI_OTA_TRUSTED_PUBKEY",
        "NEXUSAI_PIN_VERIFY_PUBKEY",
        "NEXUSAI_SSH_ADMIN_PUBKEY",
        "NEXUSAI_CONF_VERIFY_PUBKEY",
        "NEXUSAI_MIOT_CA_PUBKEY",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        if let Ok(key) = std::env::var(name) {
            let trimmed = key.trim();
            if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                println!("cargo:rustc-env={name}={trimmed}");
            } else {
                println!(
                    "cargo:warning={name} ignored: expected 64 hex chars, got {}",
                    trimmed.len()
                );
            }
        }
    }

    // ── GMAC1 MAC override (KEYS-13, [platform-boot-time-power-16]) ───────────
    // Optional operator-assigned address for the Orange Pi 5B RJ45; must be
    // aa:bb:cc:dd:ee:ff with the I/G (multicast) bit clear.
    println!("cargo:rerun-if-env-changed=NEXUSAI_GMAC_MAC");
    if let Ok(mac) = std::env::var("NEXUSAI_GMAC_MAC") {
        let mac = mac.trim().to_ascii_lowercase();
        let parts: Vec<&str> = mac.split(':').collect();
        let well_formed = parts.len() == 6
            && parts
                .iter()
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
        let unicast = well_formed
            && u8::from_str_radix(parts[0], 16).map(|b| b & 0x01 == 0).unwrap_or(false);
        if unicast {
            println!("cargo:rustc-env=NEXUSAI_GMAC_MAC={mac}");
        } else {
            println!("cargo:warning=NEXUSAI_GMAC_MAC ignored: need a unicast aa:bb:cc:dd:ee:ff");
        }
    }
```

- [ ] **Step 3: `branding.yaml` — make `ca_cert_pem` honest.** Replace the comment block above `ca_cert_pem: ""` (lines 129-133, from `# ── Certificate Authority (CA) Certificate` through `# validating OTA update signatures.  Leave empty to skip CA embedding.`) with:

```yaml
# ── Certificate Authority (CA) Certificate ───────────────────────────────────
#
# RESERVED (2026-09-29, KEYS-4): embedded if set, but NOT read by this kernel.
# Inbound mTLS trust is the signed client pin manifest (/etc/zt_client_pins.bin,
# PinManifestVerify key 0xD605) and OTA trust is the OtaVerify key (0xD604).
# CA-anchored client-chain validation is planned (ROT workstream).  The build
# prints a warning when this is non-empty.  See docs/security/KEY_ROLES.md.
```

- [ ] **Step 4: `DEV_FEATURE` make variable.** In `Makefile`, after `BOARD_FEATURE ?=` (line 36) add `DEV_FEATURE ?=`; after the `BOARD_FEATURE_ARGS :=` line add

```make
# KEYS-4 (2026-09-29): dev/QEMU-only Cargo features (dev-config-overrides,
# ssh-rekey-test).  Never set for board images — see docs/security/KEY_ROLES.md.
DEV_FEATURE_ARGS := $(if $(DEV_FEATURE),--features $(DEV_FEATURE),)
```

and change `ALL_FEATURE_ARGS :=` to append `$(DEV_FEATURE_ARGS)`:

```make
ALL_FEATURE_ARGS := $(FEATURE_ARGS) $(DISPLAY_FEATURE_ARGS) $(MODEM_FEATURE_ARGS) $(BOARD_FEATURE_ARGS) $(DEV_FEATURE_ARGS)
```

- [ ] **Step 5: Verify.**
  `cargo build --target aarch64-unknown-none` → OK, no new warnings.
  `NEXUSAI_PIN_VERIFY_PUBKEY=zz cargo build --target aarch64-unknown-none 2>&1 | grep "NEXUSAI_PIN_VERIFY_PUBKEY ignored"` → one warning line.
  `NEXUSAI_GMAC_MAC=03:00:00:00:00:01 cargo build --target aarch64-unknown-none 2>&1 | grep "NEXUSAI_GMAC_MAC ignored"` → one warning line (multicast bit).
  `make -n build DEV_FEATURE=dev-config-overrides | grep -c "dev-config-overrides"` → `1` (the feature is only declared in KEYS-10; `-n` does not compile).

- [ ] **Step 6: Commit.**

```bash
git add build.rs branding.yaml Makefile
git commit -m "build: identity path overrides, role public-key envs, GMAC MAC env, DEV_FEATURE

Per-device TLS/SSH identity files can be injected like the FS seed. Adds
pass-through for the new key-role public keys and an optional unicast MAC,
warns that ca_cert_pem is not consumed, and adds a DEV_FEATURE make variable
for dev/QEMU-only features. Gap review security-crypto-trust-02/-03/-04/-11,
platform-boot-time-power-16.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-5: Serve the provisioned TLS identity; delete the synthetic certificate

Closes [security-crypto-trust-v01] and the TLS half of [security-crypto-trust-02]/[security-crypto-trust-03]; adds the SPKI gate for APPX:security-crypto-trust-v04; fixes the cipher-suite answer found during verification.

**Files:**
- Create: `src/kernel/device_identity.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod device_identity;` alphabetically, before `pub mod miot;`)
- Modify: `src/kernel/tls.rs` — constants (`:62-69`), `handle_client_hello` (`:938-1152`), `send_server_certificate` (`:1227-1311`), `send_certificate_verify` (`:1343-1399`)
- Modify: `src/main.rs:2872-2881` (after `kernel::miot::init_cert_from_fs();`)
- Modify: `src/kernel/cli.rs` — `handle_servers_command` (`:28054-…`, after the sshd lines) and `handle_servers_diagnose` (before `// ── HTTPS ───` at `:28172`)
- Modify: `branding.yaml:116-127` (TLS comments)
- Modify: `tools/medical_test_env/provision.py`, `tools/medical_test_env/run_e2e.sh`, `tools/medical_test_env/clients.py`, `tools/medical_test_env/README.md`
- Modify: `Makefile` `test-cli` recipe (one new assertion)

**Interfaces:**
- Consumes: KEYS-2 `identity_material::{parse_tls_key_pem, pem_decode, LABEL_CERTIFICATE, cert_matches_key, sign_cert_verify, scheme_label, IdentityKey}`; KEYS-3 `tls_hello_ext::{parse_extensions, offers_sig_scheme}`; KEYS-4 `NEXUSAI_TLS_KEY_PEM_PATH` / `NEXUSAI_TLS_CERT_PEM_PATH`; existing `miot::{get_active_cert_pem, pem_to_der, clear_cert_reload_flag}`.
- Produces (`device_identity`): `pub enum TlsIdentityStatus { Uninitialized, Ready, NotProvisioned, KeyInvalid, CertInvalid, CertKeyMismatch }` + `label()`; `pub fn init() -> TlsIdentityStatus`; `pub fn status() -> TlsIdentityStatus`; `pub fn scheme() -> Option<[u8; 2]>`; `pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R>`; `pub fn sign_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)>`.

The server logic itself is not host-mountable (`tls.rs` pulls in fs/audit/miot); its pure parts were tested in KEYS-2/KEYS-3, and this task is verified end-to-end in QEMU with real OpenSSL clients.

- [ ] **Step 1: Make the QEMU test demand server-certificate verification (failing first).** In `tools/medical_test_env/clients.py`:
  - below `DEFAULT_STATE_DIR = ...` add

```python
# KEYS-5 (2026-09-29, [security-crypto-trust-v01]): when set, clients verify
# the device certificate against this provisioned identity cert and OpenSSL
# checks the server CertificateVerify against it.  Before this the suites ran
# with CERT_NONE and could not notice a server signing with a key its
# certificate did not contain.
SERVER_CERT: pathlib.Path | None = None
```

  - in `make_ctx`, replace the two lines `ctx.check_hostname = False` / `ctx.verify_mode = ssl.CERT_NONE` with:

```python
    ctx.check_hostname = False
    if SERVER_CERT is not None:
        ctx.verify_mode = ssl.CERT_REQUIRED
        ctx.load_verify_locations(cafile=str(SERVER_CERT))
        # Python 3.13+ may enable X509_STRICT, which rejects extension-less
        # self-signed test anchors; the anchor is pinned byte-for-byte here.
        ctx.verify_flags &= ~getattr(ssl, "VERIFY_X509_STRICT", 0)
    else:
        ctx.verify_mode = ssl.CERT_NONE
```

  - in `main()`, add after the `--state-dir` argument:

```python
    parser.add_argument(
        "--server-cert",
        type=pathlib.Path,
        default=None,
        help="provisioned device certificate to verify the server against (KEYS-5)",
    )
```

    and directly after `args = parser.parse_args()`:

```python
    global SERVER_CERT
    SERVER_CERT = args.server_cert
```

  - in the module docstring replace "clients use CERT_NONE (authentication is the client-cert pin + CertificateVerify on the device side, not CA validation)." with "clients verify the server certificate against the provisioned identity cert passed via --server-cert (KEYS-5) and the device verifies the client pin + CertificateVerify."
  - in `tools/medical_test_env/run_e2e.sh`, add `--server-cert "$STATE_DIR/device.crt" \` to the `clients.py` invocation (after `--state-dir "$STATE_DIR" \` — keep the `2>&1 | tee` on the last line).

  - in `tools/medical_test_env/run_e2e.sh`, directly after the `while ! grep -q "NexusAI OS: uart cli ready"` wait loop, add
    `grep -q "tls-identity: ready" "$SERIAL_LOG" || { echo "run_e2e: error: TLS identity not ready (see $SERIAL_LOG)" >&2; exit 1; }`

  Run `make test-medical-e2e` → **FAIL** with `run_e2e: error: TLS identity not ready`: the current kernel has no provisioned-identity path at all (it serves a synthetic certificate or whatever `/etc/miot/device.crt` holds and signs with slot 0xD604). Note that server-certificate verification alone would still pass today, because the harness aligns `device.crt` with `NEXUSAI_OTA_TRUSTED_PUBKEY=hex(S)` by construction — which is exactly how the defect stayed hidden; the P-256 run in Step 9 is the case the old code can never satisfy.

- [ ] **Step 2: Create `src/kernel/device_identity.rs`:**

```rust
//! Device TLS server identity — the only holder of `KeyRole::TlsServerIdentity`.
//!
//! KEYS-5 (2026-09-29 gap review [security-crypto-trust-v01/-02/-03], appendix
//! security-crypto-trust-v04): the TLS server used to present a synthetic
//! "DER-like" certificate containing trusted-key slot 0xD604 and to sign
//! CertificateVerify with the SAME 32 bytes interpreted as an Ed25519 seed —
//! every handshake disclosed the signing key (or, when the slot held the OTA
//! public key, anyone could forge CertificateVerify).  The identity now comes
//! only from the build-embedded branding `tls_key_pem` + `tls_cert_pem`
//! (per-device, from tools/provision_device.py or NEXUSAI_TLS_*_PATH), is
//! checked for cert/key agreement at boot, and is never exposed outside this
//! module: callers get a signature, not the key.  With no identity every TLS
//! listener refuses the handshake before ServerHello (fail closed).
//!
//! Controls: HIPAA §164.312(e)(1), IEC 81001-5-1 §5.4.5, IEC 62443-4-2 CR 1.2,
//! SOC 2 CC6.7.  Sealing the key in hardware is the ROT workstream.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::kernel::identity_material::{self, IdentityKey};

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TlsIdentityStatus {
    Uninitialized = 0,
    Ready = 1,
    /// branding tls_key_pem / tls_cert_pem not embedded.
    NotProvisioned = 2,
    KeyInvalid = 3,
    CertInvalid = 4,
    /// The certificate's SPKI is not the private key's public key.
    CertKeyMismatch = 5,
}

impl TlsIdentityStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Ready => "ready",
            Self::NotProvisioned => "not-provisioned",
            Self::KeyInvalid => "key-invalid",
            Self::CertInvalid => "cert-invalid",
            Self::CertKeyMismatch => "cert-key-mismatch",
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Ready,
            2 => Self::NotProvisioned,
            3 => Self::KeyInvalid,
            4 => Self::CertInvalid,
            5 => Self::CertKeyMismatch,
            _ => Self::Uninitialized,
        }
    }
}

struct Identity {
    key: IdentityKey,
    cert_der: Vec<u8>,
}

struct IdentityCell(UnsafeCell<Option<Identity>>);

// SAFETY: written exactly once by `init()` on the boot core before any TLS
// listener is initialised (main.rs orders it before https/grpc/medical
// listener init) and only read afterwards.
unsafe impl Sync for IdentityCell {}

static IDENTITY: IdentityCell = IdentityCell(UnsafeCell::new(None));
static STATUS: AtomicU8 = AtomicU8::new(0);
static MIOT_MISMATCH_REPORTED: AtomicBool = AtomicBool::new(false);

/// Load the identity from the build-embedded branding constants.
pub fn init() -> TlsIdentityStatus {
    let status = match (
        crate::kernel::branding::TLS_KEY_PEM,
        crate::kernel::branding::TLS_CERT_PEM,
    ) {
        (Some(key_pem), Some(cert_pem)) => load(key_pem, cert_pem),
        _ => TlsIdentityStatus::NotProvisioned,
    };
    STATUS.store(status as u8, Ordering::Release);
    status
}

fn load(key_pem: &[u8], cert_pem: &[u8]) -> TlsIdentityStatus {
    let key = match identity_material::parse_tls_key_pem(key_pem) {
        Ok(key) => key,
        Err(_) => return TlsIdentityStatus::KeyInvalid,
    };
    let Some(cert_der) = identity_material::pem_decode(cert_pem, identity_material::LABEL_CERTIFICATE)
    else {
        return TlsIdentityStatus::CertInvalid;
    };
    if !identity_material::cert_matches_key(&cert_der, &key) {
        return TlsIdentityStatus::CertKeyMismatch;
    }
    // SAFETY: see IdentityCell.
    unsafe {
        *IDENTITY.0.get() = Some(Identity { key, cert_der });
    }
    TlsIdentityStatus::Ready
}

pub fn status() -> TlsIdentityStatus {
    TlsIdentityStatus::from_u8(STATUS.load(Ordering::Acquire))
}

fn identity() -> Option<&'static Identity> {
    if status() != TlsIdentityStatus::Ready {
        return None;
    }
    // SAFETY: see IdentityCell — immutable after init().
    unsafe { (*IDENTITY.0.get()).as_ref() }
}

/// SignatureScheme the identity signs CertificateVerify with.
pub fn scheme() -> Option<[u8; 2]> {
    identity().map(|id| id.key.scheme())
}

/// Run `f` with the certificate to present.  A MIoT-rotated certificate
/// (/etc/miot/device.crt, miot.rs) is served only when its SPKI is the
/// identity key; otherwise it is ignored (logged + audited once) and the
/// provisioned certificate is served.  `None` when no identity is loaded.
pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let id = identity()?;
    if let Some(pem) = crate::kernel::miot::get_active_cert_pem() {
        if let Some(der) = crate::kernel::miot::pem_to_der(pem) {
            if identity_material::cert_matches_key(&der, &id.key) {
                crate::kernel::miot::clear_cert_reload_flag();
                return Some(f(&der));
            }
            if !MIOT_MISMATCH_REPORTED.swap(true, Ordering::AcqRel) {
                crate::kernel::logging::log_security(
                    0,
                    "tls",
                    "miot-cert-select",
                    "/etc/miot/device.crt",
                    crate::kernel::logging::LogOutcome::Denied,
                    "spki-does-not-match-identity-key",
                );
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "tls_miot_cert_spki_mismatch",
                    crate::kernel::audit::AuditResult::Denied,
                    0,
                );
            }
        }
    }
    Some(f(&id.cert_der))
}

/// Server CertificateVerify signature over `transcript` (RFC 8446 §4.4.3).
pub fn sign_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
    identity_material::sign_cert_verify(&identity()?.key, transcript)
}
```

Add `pub mod device_identity;` to `src/kernel/mod.rs` (alphabetical, before `pub mod miot;`).

- [ ] **Step 3: Rewire `src/kernel/tls.rs`.**
  1. After `const ALERT_INTERNAL_ERROR: u8 = 80;` add:

```rust
const ALERT_MISSING_EXTENSION: u8 = 109;
```

  2. In `handle_client_hello`, replace the suite test `if suite == [0x13, 0x01] || suite == [0x13, 0x02] || suite == [0x13, 0x03] {` with `if suite == CIPHER_SUITE {` and replace the comment `// Require at least one TLS 1.3 cipher suite to be offered.` with:

```rust
        // Require the ONE suite this server implements (0x1303).  Until
        // 2026-09-29 any TLS 1.3 suite passed here and ServerHello still
        // answered 0x1303 — a suite the client never offered (RFC 8446
        // §4.1.3 violation; found while verifying [security-crypto-trust-12]).
```

  3. Directly after `let ext_end = (pos + ext_total).min(fragment.len());` insert:

```rust
        // KEYS-5 (2026-09-29, [security-crypto-trust-12]): parse the
        // extensions the server must honour (signature_algorithms, ALPN,
        // server_name) with the host-tested + fuzzed leaf parser.  Malformed
        // or duplicated extensions are a decode_error (RFC 8446 §4.2).
        let hello_exts =
            match crate::kernel::tls_hello_ext::parse_extensions(&fragment[pos..ext_end]) {
                Ok(exts) => exts,
                Err(_) => {
                    self.send_alert(2, ALERT_DECODE_ERROR);
                    return;
                }
            };
```

  4. Directly after the `if !found_key_share { ... }` block insert:

```rust
        // KEYS-5 (2026-09-29, [security-crypto-trust-v01]): fail closed
        // BEFORE ServerHello when no provisioned identity exists, or when the
        // client cannot verify the scheme our key signs with (RFC 8446
        // §4.4.3: the CertificateVerify scheme MUST be one the client
        // offered; a certificate-authenticated handshake without
        // signature_algorithms is missing_extension, §9.2).
        let Some(identity_scheme) = crate::kernel::device_identity::scheme() else {
            self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
            return;
        };
        match hello_exts.sig_algs {
            None => {
                self.send_alert(2, ALERT_MISSING_EXTENSION);
                return;
            }
            Some(list)
                if !crate::kernel::tls_hello_ext::offers_sig_scheme(list, identity_scheme) =>
            {
                self.send_alert(2, ALERT_HANDSHAKE_FAILURE);
                return;
            }
            Some(_) => {}
        }
```

  5. Replace the tail of `handle_client_hello` from `// Send server Certificate` through `self.state = TlsState::WaitFinished;` with:

```rust
        // Send server Certificate — the provisioned identity (KEYS-5).
        if !self.send_server_certificate() {
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            return;
        }

        // Send CertificateVerify
        self.send_certificate_verify();
        if self.state == TlsState::Error {
            return;
        }

        // Send Finished
        self.send_finished();

        self.state = TlsState::WaitFinished;
```

  6. Replace the entire `fn send_server_certificate(&mut self) { ... }` (from the `// ── Server Certificate ──` banner's following `fn` through its closing brace, current lines 1227-1311) with:

```rust
    /// Sends the provisioned identity certificate (KEYS-5, 2026-09-29).
    /// Returns false when no identity is loaded; the caller aborts.  There is
    /// deliberately no fallback: the synthetic "DER-like" certificate this
    /// replaced was not X.509 and carried the trusted-key slot 0xD604 bytes
    /// that also signed CertificateVerify [security-crypto-trust-v01].  A
    /// MIoT-rotated certificate is used only when its SPKI matches the
    /// identity key (device_identity::with_served_cert).
    fn send_server_certificate(&mut self) -> bool {
        crate::kernel::device_identity::with_served_cert(|der| {
            self.send_server_certificate_der(der)
        })
        .is_some()
    }
```

  7. Replace the entire `fn send_certificate_verify(&mut self) { ... }` (current lines 1343-1399) with:

```rust
    fn send_certificate_verify(&mut self) {
        // CertificateVerify per RFC 8446 §4.4.3, signed by the device identity
        // key (Ed25519 → 0x0807; P-256 → 0x0403, DER).  KEYS-5 (2026-09-29):
        // the key lives only in device_identity.rs — the trusted-key registry
        // (which used to hand slot 0xD604 to this function as a "seed") holds
        // public/HMAC material only.
        let transcript = self.hasher_state.finalize_current();
        let Some((scheme, signature)) =
            crate::kernel::device_identity::sign_cert_verify(&transcript)
        else {
            self.send_alert(2, ALERT_INTERNAL_ERROR);
            return;
        };

        let mut msg = Vec::with_capacity(8 + signature.len());
        msg.push(HS_CERT_VERIFY);
        msg.extend_from_slice(&[0, 0, 0]); // length placeholder
        msg.extend_from_slice(&scheme);
        msg.extend_from_slice(&(signature.len() as u16).to_be_bytes());
        msg.extend_from_slice(&signature);

        let body_len = msg.len() - 4;
        msg[1] = ((body_len >> 16) & 0xFF) as u8;
        msg[2] = ((body_len >> 8) & 0xFF) as u8;
        msg[3] = (body_len & 0xFF) as u8;

        self.hasher_state.update(&msg);
        self.send_encrypted_handshake(&msg);
    }
```

  After this step `grep -n "security::" src/kernel/tls.rs` must print nothing.

- [ ] **Step 4: Initialise at boot.** In `src/main.rs`, directly after the `if kernel::miot::get_active_cert_pem().is_some() { ... } else { ... }` block that follows `kernel::miot::init_cert_from_fs();`, insert:

```rust
    // KEYS-5 (2026-09-29 gap review [security-crypto-trust-v01/-03]): load
    // the provisioned TLS server identity before any TLS listener starts.
    // No identity ⇒ every TLS listener refuses the handshake (there is no
    // synthetic fallback any more).  uart.write_line (not boot_info) so the
    // QEMU tests can always grep it.
    let tls_identity = kernel::device_identity::init();
    if tls_identity == kernel::device_identity::TlsIdentityStatus::Ready {
        let scheme = kernel::device_identity::scheme().unwrap_or([0, 0]);
        uart.write_line(&alloc::format!(
            "tls-identity: ready scheme={}",
            kernel::identity_material::scheme_label(scheme)
        ));
    } else {
        uart.write_line(&alloc::format!(
            "tls-identity: {} - TLS listeners will refuse handshakes",
            tls_identity.label()
        ));
        kernel::logging::log_security(
            timer.ticks(),
            "tls",
            "identity-load",
            "branding",
            kernel::logging::LogOutcome::Failure,
            tls_identity.label(),
        );
    }
```

  Also change the adjacent string `"nexusai: miot device cert missing, fallback cert active"` to `"nexusai: miot device cert absent (provisioned identity cert is served)"`.

- [ ] **Step 5: Operator visibility.** In `src/kernel/cli.rs::handle_servers_command`, after the block that prints the `sshd:` line and before the `https` output, add:

```rust
    write_bytes(uart, b"tls-identity: ");
    uart.write_line(kernel::device_identity::status().label());
```

  In `handle_servers_diagnose`, directly before `// ── HTTPS ───`, add:

```rust
    // ── TLS identity (KEYS-5, 2026-09-29) ─────────────────────────────
    if kernel::device_identity::status() != kernel::device_identity::TlsIdentityStatus::Ready {
        found_issue = true;
        write_bytes(uart, b"ISSUE tls-identity: ");
        uart.write_line(kernel::device_identity::status().label());
        uart.write_line("  every TLS listener (https/grpc/fhir/mllp/dicom/11073) refuses handshakes");
        uart.write_line("  provision: NEXUSAI_TLS_KEY_PEM_PATH + NEXUSAI_TLS_CERT_PEM_PATH (docs/security/KEY_ROLES.md)");
    }
```

- [ ] **Step 6: Update `branding.yaml` TLS comments** (lines 116-127): replace `# If empty, the kernel falls back to its built-in self-signed certificate.` with

```yaml
# If empty, every TLS listener refuses handshakes: there is no built-in
# fallback certificate since 2026-09-29 (KEYS-5; the old fallback leaked the
# signing key).  Per-device builds may set NEXUSAI_TLS_CERT_PEM_PATH instead.
```

  and append to the `tls_key_pem` comment: `# Encrypted keys are refused (unattended boot). Override: NEXUSAI_TLS_KEY_PEM_PATH.`

- [ ] **Step 7: Migrate the medical e2e harness to a real identity.** In `tools/medical_test_env/provision.py`:
  - add constants after `DEVICE_CRT = ...`:

```python
DEVICE_TLS_KEY = STATE_DIR / "device_tls_key.pem"  # PKCS#8 of seed S (PRIVATE) → NEXUSAI_TLS_KEY_PEM_PATH
DEVICE_P256_TLS_KEY = STATE_DIR / "device_tls_key_p256.pem"  # PRIVATE, --tls-alg p256
DEVICE_P256_CRT = STATE_DIR / "device_p256.crt"
```

  - change `def make_self_signed_cert(x509, NameOID, key, common_name: str, days: int = 3650):` to take `hash_alg=None` as a last keyword parameter and `.sign(key, algorithm=hash_alg)` (Ed25519 still passes `None`).
  - change `def provision_keys_and_certs(regen: bool) -> None:` to `def provision_keys_and_certs(regen: bool, tls_alg: str) -> None:` and insert after the `# ── Device certificate PEM` block:

```python
    # ── TLS identity files for build.rs (KEYS-5, 2026-09-29) ──────────────
    # The kernel now presents ONLY the build-embedded identity
    # (NEXUSAI_TLS_KEY_PEM_PATH / NEXUSAI_TLS_CERT_PEM_PATH); the synthetic
    # fallback certificate and the slot-0xD604 signing path are gone.
    if not DEVICE_TLS_KEY.exists():
        write_file_mode_600(
            DEVICE_TLS_KEY,
            device_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ),
        )
    if tls_alg == "p256" and not (DEVICE_P256_TLS_KEY.exists() and DEVICE_P256_CRT.exists()):
        from cryptography.hazmat.primitives import hashes
        from cryptography.hazmat.primitives.asymmetric import ec

        p256_key = ec.generate_private_key(ec.SECP256R1())
        write_file_mode_600(
            DEVICE_P256_TLS_KEY,
            p256_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ),
        )
        p256_cert = make_self_signed_cert(
            x509, NameOID, p256_key, "NexusAI Test Device P-256", hash_alg=hashes.SHA256()
        )
        DEVICE_P256_CRT.write_bytes(p256_cert.public_bytes(serialization.Encoding.PEM))
```

  - replace the staging lines

```python
    miot_dir = STAGING_DIR / "etc" / "miot"
    miot_dir.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(DEVICE_CRT, miot_dir / "device.crt")
```

    with

```python
    # KEYS-5: the identity cert is build-embedded now; stop staging it as a
    # MIoT-rotated cert so the e2e exercises the branding path.
    shutil.rmtree(STAGING_DIR / "etc" / "miot", ignore_errors=True)
    (STAGING_DIR / "etc").mkdir(parents=True, exist_ok=True)
```

  - in `main()` add `parser.add_argument("--tls-alg", choices=("ed25519", "p256"), default="ed25519", help="TLS identity key type (KEYS-5)")` and call `provision_keys_and_certs(regen=args.regen, tls_alg=args.tls_alg)`.
  - update the module docstring's `/etc/miot/device.crt` paragraph to say the cert is build-embedded via `NEXUSAI_TLS_CERT_PEM_PATH` and signed-for by `device_tls_key.pem`.

  In `tools/medical_test_env/run_e2e.sh`:
  - after `BOOT_WAIT_S=...` add

```bash
TLS_IDENTITY_ALG="${TLS_IDENTITY_ALG:-ed25519}"   # KEYS-5: ed25519 | p256
if [ "$TLS_IDENTITY_ALG" = "p256" ]; then
    TLS_KEY="$STATE_DIR/device_tls_key_p256.pem"
    SERVER_CERT="$STATE_DIR/device_p256.crt"
else
    TLS_KEY="$STATE_DIR/device_tls_key.pem"
    SERVER_CERT="$STATE_DIR/device.crt"
fi
```

  - change the provision call to `"$PYTHON" tools/medical_test_env/provision.py --tls-alg "$TLS_IDENTITY_ALG" "${PROVISION_ARGS[@]}"`.
  - add two env lines to the build invocation, before `make build ...`: `NEXUSAI_TLS_KEY_PEM_PATH="$TLS_KEY" \` and `NEXUSAI_TLS_CERT_PEM_PATH="$SERVER_CERT" \` (keep the existing `NEXUSAI_OTA_TRUSTED_PUBKEY` line — the ZTPN pin manifest still verifies against slot 0xD604 until KEYS-6).
  - change the Step-1 client flag to `--server-cert "$SERVER_CERT" \`.
  - right after `CLIENT_RC=${PIPESTATUS[0]}` / `set -e`, before `cleanup`, add the Review-Focus-4 probe:

```bash
# KEYS-5 Review Focus 4: a client that cannot verify our scheme must get an
# alert before ServerHello (P-256 identity vs an ed25519-only client).
if [ "$TLS_IDENTITY_ALG" = "p256" ] && openssl version 2>/dev/null | grep -q '^OpenSSL 3'; then
    if openssl s_client -connect "127.0.0.1:$FHIR_PORT" -tls1_3 -sigalgs ed25519 \
        </dev/null >"$LOG_DIR/sigalgs-probe.log" 2>&1; then
        echo "run_e2e: FAIL - ed25519-only client completed a handshake with a P-256 identity" >&2
        CLIENT_RC=1
    elif ! grep -qi "handshake failure" "$LOG_DIR/sigalgs-probe.log"; then
        echo "run_e2e: FAIL - sigalgs probe did not end in handshake_failure ($LOG_DIR/sigalgs-probe.log)" >&2
        CLIENT_RC=1
    fi
fi
```

  In `tools/medical_test_env/README.md`, replace the sentence that says the kernel "treats those bytes as the Ed25519 **seed** for trusted-key slot `0xD604`" (line 43) and its paragraph with: "The device TLS identity is `device_tls_key.pem` + `device.crt` (or the P-256 pair with `TLS_IDENTITY_ALG=p256`), embedded at build time via `NEXUSAI_TLS_KEY_PEM_PATH` / `NEXUSAI_TLS_CERT_PEM_PATH`; clients verify the server against `device.crt`."

- [ ] **Step 8: Default-build boot line in `test-cli`.** In the `test-cli` recipe of the `Makefile`, after the `grep -Eq "NexusAI OS: uart cli ready" ...` assertion add:

```make
	grep -q "tls-identity: not-provisioned" $(STATE_DIR)/serial.log || { echo "test-cli: missing fail-closed tls-identity line"; exit 1; }; \
```

- [ ] **Step 9: Verify.**
  `cargo build --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --no-default-features` → OK.
  `make test-cli` → `test-cli: PASS`.
  `make test-medical-e2e` → serial shows `tls-identity: ready scheme=ed25519`; clients print `clients: all 4 suites PASS`; `run_e2e: PASS`.
  `REGEN=1 TLS_IDENTITY_ALG=p256 make test-medical-e2e` → serial shows `tls-identity: ready scheme=ecdsa_secp256r1_sha256`; all 4 suites PASS; with Homebrew OpenSSL 3 on PATH the sigalgs probe passes (log contains `handshake failure`).
  `make test-ota-delivery` → still PASS (OTA uses 0xD604 as a public key; untouched here).

- [ ] **Step 10: Commit.**

```bash
git add src/kernel/device_identity.rs src/kernel/mod.rs src/kernel/tls.rs src/main.rs src/kernel/cli.rs branding.yaml Makefile tools/medical_test_env/provision.py tools/medical_test_env/run_e2e.sh tools/medical_test_env/clients.py tools/medical_test_env/README.md
git commit -m "fix(tls)!: serve the provisioned TLS identity; remove the synthetic certificate

The TLS server sent a non-X.509 placeholder certificate containing trusted-key
slot 0xD604 and signed CertificateVerify with the same bytes as a private
seed, disclosing the key on every handshake. It now presents only the
build-embedded tls_key_pem/tls_cert_pem (Ed25519 or P-256), checks cert/key
agreement at boot, negotiates the CertificateVerify scheme from the client's
signature_algorithms, answers only the cipher suite it implements, serves a
MIoT-rotated cert only when its SPKI matches, and fails closed without an
identity. The medical e2e now verifies the server certificate.
Gap review security-crypto-trust-v01, -02, -03, appendix -v04.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-6: Role-scoped trusted-key registry (C-KEYROLES)

Closes the remainder of [security-crypto-trust-02] and pins the MIoT CA key (APPX:security-crypto-trust-v04).

**Files:**
- Modify (rewrite): `src/kernel/security.rs`
- Modify: `src/kernel/ota.rs:392-394`, `:716-731`; `src/kernel/tls_pinfile.rs:1-56` (module doc), `:73-77`, `:109-134`; `src/kernel/ssh.rs:1`, `:35-45`, `:228-243`; `src/kernel/sshd.rs:344-349`; `src/kernel/miot.rs:54-100` (error enum), `:296-346` (`parse_identity_blob`)
- Modify: `src/main.rs:2331-2400` (provisioning + lock); `src/kernel/cli.rs` (new `keyroles` verb before the `name == b"servers"` branch at `:45919`)
- Modify: `tools/medical_test_env/provision.py`, `tools/medical_test_env/run_e2e.sh`, `tools/medical_test_env/README.md`; `Makefile` `test-cli` recipe
- Test: `tests/kernel_unit_tests.rs` (replace the `security` stub at `:2040-2066`, append modules)

**Interfaces:**
- Produces: C-KEYROLES exactly as in **Contracts** (`KeyAlgorithm`, `KeyRole`, `SLOT_*`, `TrustedKey`, `ProvisionError`, `SlotStatus`, `KeyRegistry` with `new/provision/lock/is_locked/find/find_role/revoke/is_revoked/status`, and the global wrappers).
- Removes: `security::find_trusted_key`, `security::key_known`, the 3-argument `provision_trusted_key(key_id, alg, material)`.
- Consumed later by: KEYS-7/8 (`SshPolicyHmac`, `SshAdminPubkey`), KEYS-9/10 (`PinManifestVerify`, `ConfigVerify`), OTA workstream (`OtaVerify`, `OtaStateHmac`), EGRESS/AGENT/CONSOLE via C-SIGNEDCONF.

- [ ] **Step 1: Mount the real registry in the host tests.** In `tests/kernel_unit_tests.rs`, replace the whole stub `pub mod security { ... }` inside `mod kernel {` (current lines 2040-2066, beginning with the doc comment `/// Stub \`kernel::security\` for the host tests...`) with:

```rust
    /// The REAL trusted-key registry (KEYS-6, 2026-09-29): security.rs is
    /// pure (core + sha2), so tls_pinfile and every other mount see the
    /// production role checks instead of a stub that always said "None".
    pub mod security {
        pub use super::super::kernel_security_real::*;
    }
```

- [ ] **Step 2: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
// ── security.rs role-scoped registry — KEYS-6 (2026-09-29 [security-crypto-trust-02]) ──
#[allow(dead_code)]
#[path = "../src/kernel/security.rs"]
mod kernel_security_real;

mod key_registry_tests {
    //! Local `KeyRegistry` instances only — the global registry is shared by
    //! every test in this binary (see tls_pinfile_role_tests for the one
    //! global use).
    use super::kernel_security_real::*;

    const PUB_A: [u8; 32] = [0x07; 32];
    const PUB_B: [u8; 32] = [0x09; 32];

    #[test]
    fn slot_answers_only_its_own_role() {
        let mut r = KeyRegistry::new();
        r.provision(KeyRole::OtaVerify, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519, &PUB_A)
            .unwrap();
        assert_eq!(
            r.find(KeyRole::OtaVerify, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519)
                .map(|k| k.material),
            Some(PUB_A)
        );
        for role in [
            KeyRole::PinManifestVerify,
            KeyRole::SshAdminPubkey,
            KeyRole::ConfigVerify,
            KeyRole::MiotCaVerify,
            KeyRole::TlsServerIdentity,
        ] {
            assert!(r.find(role, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519).is_none());
        }
        assert!(r
            .find(KeyRole::SshPolicyHmac, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::HmacSha256)
            .is_none());
    }

    #[test]
    fn ota_role_rejects_pin_manifest_slot() {
        // Review Focus 1: an OTA artifact naming key_id 0xD605 must not verify
        // even though 0xD605 holds a valid Ed25519 public key.
        let mut r = KeyRegistry::new();
        r.provision(
            KeyRole::PinManifestVerify,
            SLOT_PIN_MANIFEST_VERIFY,
            KeyAlgorithm::Ed25519,
            &PUB_B,
        )
        .unwrap();
        assert!(r
            .find(KeyRole::OtaVerify, SLOT_PIN_MANIFEST_VERIFY, KeyAlgorithm::Ed25519)
            .is_none());
        assert!(r
            .find(KeyRole::PinManifestVerify, SLOT_PIN_MANIFEST_VERIFY, KeyAlgorithm::Ed25519)
            .is_some());
    }

    #[test]
    fn provisioning_with_the_wrong_role_is_refused() {
        let mut r = KeyRegistry::new();
        assert_eq!(
            r.provision(
                KeyRole::PinManifestVerify,
                SLOT_OTA_VERIFY_ED25519,
                KeyAlgorithm::Ed25519,
                &PUB_A
            ),
            Err(ProvisionError::RoleMismatch)
        );
        assert_eq!(
            r.provision(KeyRole::OtaVerify, 0xDEAD, KeyAlgorithm::Ed25519, &PUB_A),
            Err(ProvisionError::UnknownSlot)
        );
    }

    #[test]
    fn tls_server_identity_never_lives_in_the_registry() {
        let mut r = KeyRegistry::new();
        assert_eq!(
            r.provision(
                KeyRole::TlsServerIdentity,
                SLOT_OTA_VERIFY_ED25519,
                KeyAlgorithm::Ed25519,
                &PUB_A
            ),
            Err(ProvisionError::NotARegistryRole)
        );
        assert!(r.status().iter().all(|s| s.role != KeyRole::TlsServerIdentity));
    }

    #[test]
    fn short_and_all_zero_material_refused() {
        let mut r = KeyRegistry::new();
        assert_eq!(
            r.provision(KeyRole::OtaVerify, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519, &[1u8; 31]),
            Err(ProvisionError::BadLength)
        );
        assert_eq!(
            r.provision(KeyRole::OtaVerify, SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519, &[0u8; 32]),
            Err(ProvisionError::AllZero)
        );
    }

    #[test]
    fn lock_blocks_further_provisioning_but_not_revocation() {
        let mut r = KeyRegistry::new();
        r.provision(KeyRole::ConfigVerify, SLOT_CONFIG_VERIFY, KeyAlgorithm::Ed25519, &PUB_A)
            .unwrap();
        r.lock();
        assert!(r.is_locked());
        assert_eq!(
            r.provision(KeyRole::ConfigVerify, SLOT_CONFIG_VERIFY, KeyAlgorithm::Ed25519, &PUB_B),
            Err(ProvisionError::Locked)
        );
        r.revoke(SLOT_CONFIG_VERIFY);
        assert!(r.is_revoked(SLOT_CONFIG_VERIFY, KeyAlgorithm::Ed25519));
        assert!(r.find_role(KeyRole::ConfigVerify, KeyAlgorithm::Ed25519).is_none());
    }

    #[test]
    fn status_never_fingerprints_secret_roles() {
        let mut r = KeyRegistry::new();
        r.provision(KeyRole::SshPolicyHmac, SLOT_SSH_POLICY_HMAC, KeyAlgorithm::HmacSha256, &PUB_A)
            .unwrap();
        r.provision(KeyRole::SshAdminPubkey, SLOT_SSH_ADMIN_PUBKEY, KeyAlgorithm::Ed25519, &PUB_B)
            .unwrap();
        for s in r.status().iter() {
            if s.role == KeyRole::SshPolicyHmac {
                assert!(s.provisioned);
                assert!(s.public_fingerprint.is_none());
            }
            if s.role == KeyRole::SshAdminPubkey {
                assert!(s.public_fingerprint.is_some());
            }
        }
    }

    #[test]
    fn every_registry_role_has_a_slot() {
        let r = KeyRegistry::new();
        for role in [
            KeyRole::OtaVerify,
            KeyRole::OtaStateHmac,
            KeyRole::PinManifestVerify,
            KeyRole::SshAdminPubkey,
            KeyRole::SshPolicyHmac,
            KeyRole::ConfigVerify,
            KeyRole::MiotCaVerify,
        ] {
            assert!(r.status().iter().any(|s| s.role == role), "{:?} has no slot", role);
        }
    }
}

mod tls_pinfile_role_tests {
    //! The pin manifest now verifies against the PinManifestVerify PUBLIC key
    //! in slot 0xD605 — not a verifying key derived from a "seed" in 0xD604.
    //! Uses the global registry; provisioning is idempotent (same bytes).
    use super::kernel_security_real::{
        find_key_for_role, provision_trusted_key, KeyAlgorithm, KeyRole, SLOT_PIN_MANIFEST_VERIFY,
    };
    use super::kernel_tls_pinfile::{load_signed_pin_file, PIN_MAGIC};
    use ed25519_dalek::{Signer, SigningKey};
    use std::vec::Vec;

    fn build_signed(sk: &SigningKey, counter: u64, entries: &[[u8; 32]]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&PIN_MAGIC);
        buf.push(1u8);
        buf.extend_from_slice(&[0, 0, 0]);
        buf.extend_from_slice(&counter.to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for e in entries {
            buf.extend_from_slice(e);
        }
        let sig = sk.sign(&buf);
        buf.extend_from_slice(&sig.to_bytes());
        buf
    }

    #[test]
    fn load_signed_pin_file_uses_the_pin_manifest_role_slot() {
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let _ = provision_trusted_key(
            KeyRole::PinManifestVerify,
            SLOT_PIN_MANIFEST_VERIFY,
            KeyAlgorithm::Ed25519,
            &sk.verifying_key().to_bytes(),
        );
        let blob = build_signed(&sk, 3, &[[0x5Au8; 32]]);
        let (entries, counter) =
            load_signed_pin_file(&blob, &PIN_MAGIC, 0).expect("manifest signed by the pin key");
        assert_eq!(counter, 3);
        assert_eq!(entries, vec![[0x5Au8; 32]]);
        // The same public key must not be visible under the OTA role.
        assert!(find_key_for_role(
            KeyRole::OtaVerify,
            SLOT_PIN_MANIFEST_VERIFY,
            KeyAlgorithm::Ed25519
        )
        .is_none());
        // A manifest signed by any other key is rejected.
        let other = SigningKey::from_bytes(&[0x43u8; 32]);
        assert!(load_signed_pin_file(&build_signed(&other, 4, &[]), &PIN_MAGIC, 0).is_err());
    }
}
```

- [ ] **Step 3: Run and confirm failure.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin key_registry_tests` → compile errors (`KeyRegistry`, `KeyRole`, `SLOT_*` not found).

- [ ] **Step 4: Rewrite `src/kernel/security.rs`** (keep `set_secure_boot`/`secure_boot_enabled` semantics):

```rust
//! Trusted-key registry with per-role slots — contract C-KEYROLES.
//!
//! KEYS-6 (2026-09-29 gap review [security-crypto-trust-02]): one 32-byte slot
//! (0xD604) used to be simultaneously the OTA Ed25519 PUBLIC verify key
//! (main.rs provisioned it from NEXUSAI_OTA_TRUSTED_PUBKEY, a committed test
//! fixture in `make test-ota-delivery`), the TLS server's PRIVATE
//! CertificateVerify seed (tls.rs), the pin-manifest verifier (tls_pinfile.rs
//! derived a verifying key from it as if it were a seed) and the SSH policy
//! HMAC key (ssh.rs) — and the TLS fallback certificate put those bytes on the
//! wire.  Every lookup now names a KeyRole and a slot answers only for its own
//! role, so a key provisioned for one purpose can never be consumed by
//! another.  Private signing keys are NOT stored here at all: the TLS server
//! identity lives in device_identity.rs (KEYS-5).
//!
//! Slots ship all-zero (fail closed) and are provisioned during boot, before
//! `lock_registry()`; afterwards nothing can install or replace a key (only
//! revoke).  Production material arrives via the RFC 0002 Phase 5 OTP
//! ceremony (docs/compliance/KEY_CEREMONY.md, ROT workstream); the build-env
//! path in main.rs is DEV/TEST only.  Slot map: docs/security/KEY_ROLES.md.
//! Controls: IEC 81001-5-1 §5.4.5, SOC 2 CC6.1, ISO 27001 A.8.24, UCF KEY-002.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use sha2::{Digest, Sha256};

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyAlgorithm {
    HmacSha256 = 0,
    Ed25519 = 1,
    EcdsaP256 = 2,
}

impl KeyAlgorithm {
    pub const fn label(self) -> &'static str {
        match self {
            Self::HmacSha256 => "hmac-sha256",
            Self::Ed25519 => "ed25519",
            Self::EcdsaP256 => "ecdsa-p256",
        }
    }
}

/// What a key is FOR.  The discriminant doubles as the role tag inside
/// signed-config records (signed_conf_format.rs) — never renumber.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum KeyRole {
    OtaVerify = 1,
    OtaStateHmac = 2,
    PinManifestVerify = 3,
    SshAdminPubkey = 4,
    SshPolicyHmac = 5,
    ConfigVerify = 6,
    MiotCaVerify = 7,
    /// Private key; held by device_identity.rs, never in this registry.
    TlsServerIdentity = 8,
}

impl KeyRole {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OtaVerify => "ota-verify",
            Self::OtaStateHmac => "ota-state-hmac",
            Self::PinManifestVerify => "pin-manifest-verify",
            Self::SshAdminPubkey => "ssh-admin-pubkey",
            Self::SshPolicyHmac => "ssh-policy-hmac",
            Self::ConfigVerify => "config-verify",
            Self::MiotCaVerify => "miot-ca-verify",
            Self::TlsServerIdentity => "tls-server-identity",
        }
    }

    /// Public verification material — safe to fingerprint on the console.
    pub const fn holds_public_material(self) -> bool {
        matches!(
            self,
            Self::OtaVerify
                | Self::PinManifestVerify
                | Self::SshAdminPubkey
                | Self::ConfigVerify
                | Self::MiotCaVerify
        )
    }

    /// Roles allowed to verify detached signed-config records (C-SIGNEDCONF).
    pub const fn signs_config_files(self) -> bool {
        matches!(self, Self::PinManifestVerify | Self::ConfigVerify)
    }
}

pub const SLOT_OTA_STATE_HMAC: u32 = 0xA501;
pub const SLOT_OTA_STATE_HMAC_LEGACY_B: u32 = 0xB502;
pub const SLOT_OTA_STATE_HMAC_LEGACY_C: u32 = 0xC503;
pub const SLOT_SSH_POLICY_HMAC: u32 = 0xA510;
pub const SLOT_OTA_VERIFY_ED25519: u32 = 0xD604;
pub const SLOT_PIN_MANIFEST_VERIFY: u32 = 0xD605;
pub const SLOT_SSH_ADMIN_PUBKEY: u32 = 0xD606;
pub const SLOT_CONFIG_VERIFY: u32 = 0xD607;
pub const SLOT_MIOT_CA_VERIFY: u32 = 0xD608;
pub const SLOT_OTA_VERIFY_P256: u32 = 0xE705;
pub const SLOT_COUNT: usize = 10;

#[derive(Copy, Clone)]
pub struct TrustedKey {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    pub material: [u8; 32],
}

impl TrustedKey {
    const fn empty(key_id: u32, algorithm: KeyAlgorithm, role: KeyRole) -> Self {
        Self { key_id, algorithm, role, material: [0u8; 32] }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ProvisionError {
    Locked,
    UnknownSlot,
    RoleMismatch,
    NotARegistryRole,
    BadLength,
    AllZero,
}

/// Console-safe view of one slot (never contains material).
#[derive(Copy, Clone, Debug)]
pub struct SlotStatus {
    pub key_id: u32,
    pub algorithm: KeyAlgorithm,
    pub role: KeyRole,
    pub provisioned: bool,
    pub revoked: bool,
    /// First 4 bytes of SHA-256(material), public roles only.
    pub public_fingerprint: Option<[u8; 4]>,
}

fn material_nonzero(m: &[u8]) -> bool {
    // fold, not any(): no early exit on the first non-zero byte.
    m.iter().fold(0u8, |acc, &b| acc | b) != 0
}

pub struct KeyRegistry {
    slots: [TrustedKey; SLOT_COUNT],
    revoked: u32,
    locked: bool,
}

impl KeyRegistry {
    pub const fn new() -> Self {
        Self {
            slots: [
                TrustedKey::empty(SLOT_OTA_STATE_HMAC, KeyAlgorithm::HmacSha256, KeyRole::OtaStateHmac),
                TrustedKey::empty(SLOT_OTA_STATE_HMAC_LEGACY_B, KeyAlgorithm::HmacSha256, KeyRole::OtaStateHmac),
                TrustedKey::empty(SLOT_OTA_STATE_HMAC_LEGACY_C, KeyAlgorithm::HmacSha256, KeyRole::OtaStateHmac),
                TrustedKey::empty(SLOT_SSH_POLICY_HMAC, KeyAlgorithm::HmacSha256, KeyRole::SshPolicyHmac),
                TrustedKey::empty(SLOT_OTA_VERIFY_ED25519, KeyAlgorithm::Ed25519, KeyRole::OtaVerify),
                TrustedKey::empty(SLOT_PIN_MANIFEST_VERIFY, KeyAlgorithm::Ed25519, KeyRole::PinManifestVerify),
                TrustedKey::empty(SLOT_SSH_ADMIN_PUBKEY, KeyAlgorithm::Ed25519, KeyRole::SshAdminPubkey),
                TrustedKey::empty(SLOT_CONFIG_VERIFY, KeyAlgorithm::Ed25519, KeyRole::ConfigVerify),
                TrustedKey::empty(SLOT_MIOT_CA_VERIFY, KeyAlgorithm::Ed25519, KeyRole::MiotCaVerify),
                TrustedKey::empty(SLOT_OTA_VERIFY_P256, KeyAlgorithm::EcdsaP256, KeyRole::OtaVerify),
            ],
            revoked: 0,
            locked: false,
        }
    }

    pub fn provision(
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
        if material.len() != 32 {
            return Err(ProvisionError::BadLength);
        }
        if !material_nonzero(material) {
            return Err(ProvisionError::AllZero);
        }
        let Some(idx) = self
            .slots
            .iter()
            .position(|s| s.key_id == key_id && s.algorithm == algorithm)
        else {
            return Err(ProvisionError::UnknownSlot);
        };
        if self.slots[idx].role != role {
            return Err(ProvisionError::RoleMismatch);
        }
        self.slots[idx].material.copy_from_slice(material);
        Ok(())
    }

    pub fn lock(&mut self) {
        self.locked = true;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    fn revoked_at(&self, index: usize) -> bool {
        self.revoked & (1u32 << index) != 0
    }

    fn usable(&self, index: usize) -> bool {
        !self.revoked_at(index) && material_nonzero(&self.slots[index].material)
    }

    pub fn find(&self, role: KeyRole, key_id: u32, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
        self.slots.iter().enumerate().find_map(|(i, s)| {
            (s.key_id == key_id && s.algorithm == algorithm && s.role == role && self.usable(i))
                .then_some(*s)
        })
    }

    pub fn find_role(&self, role: KeyRole, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
        self.slots.iter().enumerate().find_map(|(i, s)| {
            (s.role == role && s.algorithm == algorithm && self.usable(i)).then_some(*s)
        })
    }

    pub fn revoke(&mut self, key_id: u32) {
        for (i, s) in self.slots.iter().enumerate() {
            if s.key_id == key_id {
                self.revoked |= 1u32 << i;
            }
        }
    }

    pub fn is_revoked(&self, key_id: u32, algorithm: KeyAlgorithm) -> bool {
        self.slots
            .iter()
            .position(|s| s.key_id == key_id && s.algorithm == algorithm)
            .map(|i| self.revoked_at(i))
            .unwrap_or(false)
    }

    pub fn status(&self) -> [SlotStatus; SLOT_COUNT] {
        let mut out = [SlotStatus {
            key_id: 0,
            algorithm: KeyAlgorithm::HmacSha256,
            role: KeyRole::OtaStateHmac,
            provisioned: false,
            revoked: false,
            public_fingerprint: None,
        }; SLOT_COUNT];
        for (i, s) in self.slots.iter().enumerate() {
            let provisioned = material_nonzero(&s.material);
            let public_fingerprint = if provisioned && s.role.holds_public_material() {
                let d = Sha256::digest(s.material);
                Some([d[0], d[1], d[2], d[3]])
            } else {
                None
            };
            out[i] = SlotStatus {
                key_id: s.key_id,
                algorithm: s.algorithm,
                role: s.role,
                provisioned,
                revoked: self.revoked_at(i),
                public_fingerprint,
            };
        }
        out
    }
}

struct GlobalRegistry {
    lock: AtomicBool,
    inner: UnsafeCell<KeyRegistry>,
}

// SAFETY: every access to `inner` goes through `with_registry`, which holds
// the `lock` spin flag for the duration of the closure.
unsafe impl Sync for GlobalRegistry {}

static REGISTRY: GlobalRegistry = GlobalRegistry {
    lock: AtomicBool::new(false),
    inner: UnsafeCell::new(KeyRegistry::new()),
};

fn with_registry<R>(f: impl FnOnce(&mut KeyRegistry) -> R) -> R {
    while REGISTRY
        .lock
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: the spin flag above serialises every access.
    let result = f(unsafe { &mut *REGISTRY.inner.get() });
    REGISTRY.lock.store(false, Ordering::Release);
    result
}

/// Provision one role slot (boot only; refused after `lock_registry`).
pub fn provision_trusted_key(
    role: KeyRole,
    key_id: u32,
    algorithm: KeyAlgorithm,
    material: &[u8],
) -> Result<(), ProvisionError> {
    with_registry(|r| r.provision(role, key_id, algorithm, material))
}

/// Latch the registry: no key can be installed or replaced afterwards.
pub fn lock_registry() {
    with_registry(|r| r.lock());
}

pub fn registry_locked() -> bool {
    with_registry(|r| r.is_locked())
}

/// The key in slot `key_id` if — and only if — that slot belongs to `role`.
pub fn find_key_for_role(role: KeyRole, key_id: u32, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
    with_registry(|r| r.find(role, key_id, algorithm))
}

/// First usable slot of `role` (roles with a single slot).
pub fn find_role_key(role: KeyRole, algorithm: KeyAlgorithm) -> Option<TrustedKey> {
    with_registry(|r| r.find_role(role, algorithm))
}

pub fn is_key_revoked(key_id: u32, algorithm: KeyAlgorithm) -> bool {
    with_registry(|r| r.is_revoked(key_id, algorithm))
}

/// Field revocation primitive (RAM-only today; persisted revocation is the
/// ROT workstream — appendix security-crypto-trust-v05).
#[allow(dead_code)]
pub fn revoke_key(key_id: u32) {
    with_registry(|r| r.revoke(key_id));
}

pub fn registry_status() -> [SlotStatus; SLOT_COUNT] {
    with_registry(|r| r.status())
}

static SECURE_BOOT_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_secure_boot(enabled: bool) {
    SECURE_BOOT_ENABLED.store(enabled, Ordering::Release);
}

pub fn secure_boot_enabled() -> bool {
    SECURE_BOOT_ENABLED.load(Ordering::Acquire)
}
```

- [ ] **Step 5: Migrate every consumer.**
  - `src/kernel/ota.rs`: replace `persistence_hmac_key_for_id` with

```rust
fn persistence_hmac_key_for_id(key_id: u32) -> Option<security::TrustedKey> {
    // KEYS-6: only OtaStateHmac slots (0xA501 + legacy 0xB502/0xC503).
    security::find_key_for_role(security::KeyRole::OtaStateHmac, key_id, security::KeyAlgorithm::HmacSha256)
}
```

    and in `verify_artifact` replace `security::find_trusted_key(artifact.key_id, to_key_algorithm(artifact.algorithm))` with

```rust
        // KEYS-6 (2026-09-29, [security-crypto-trust-02]): the artifact names
        // its key_id, so the lookup MUST be role-scoped — otherwise any other
        // Ed25519 slot (pin-manifest, SSH admin, config) could verify an OTA
        // image.
        security::find_key_for_role(
            security::KeyRole::OtaVerify,
            artifact.key_id,
            to_key_algorithm(artifact.algorithm),
        )
```

    and pass `&key` (not `key`) to `verify_signature(artifact.algorithm, &key, ...)`. The persistence call sites (`key.material`) compile unchanged against the owned `TrustedKey`.
  - `src/kernel/tls_pinfile.rs`: replace the module-doc bullet `- Verified against the device-root Ed25519 key (slot 0xD604) — same key-id used for the TLS server's CertificateVerify.` with `- Verified against the PinManifestVerify Ed25519 PUBLIC key (slot 0xD605, KEYS-6).`; replace the whole `## Trust model` section and the `TODO(provisioning)` paragraph with:

```rust
//! ## Trust model
//!
//! KEYS-6 (2026-09-29 gap review [security-crypto-trust-02]): the verifier is
//! the PinManifestVerify public key in slot 0xD605, provisioned from
//! NEXUSAI_PIN_VERIFY_PUBKEY (dev/test) or the OTP ceremony (production).
//! The operator's offline signer holds the private half.  Until this change
//! the verifying key was DERIVED from slot 0xD604 as if that slot held the
//! signing seed — the same bytes the TLS fallback certificate sent to every
//! client, so anyone could mint an mTLS allow-list.
```

    replace `use ed25519_dalek::{SigningKey, VerifyingKey};` with `use ed25519_dalek::VerifyingKey;`, change `pub const PIN_VERIFY_KEY_ID: u32 = 0xD604;` to `pub const PIN_VERIFY_KEY_ID: u32 = crate::kernel::security::SLOT_PIN_MANIFEST_VERIFY;` (and its doc comment to "PinManifestVerify slot"), and replace the body of `load_signed_pin_file` above `verify_pin_file_with(...)` with:

```rust
    let key = match crate::kernel::security::find_key_for_role(
        crate::kernel::security::KeyRole::PinManifestVerify,
        PIN_VERIFY_KEY_ID,
        crate::kernel::security::KeyAlgorithm::Ed25519,
    ) {
        Some(k) => k,
        None => return Err(PinFileError::KeyUnprovisioned),
    };
    let verifying_key =
        VerifyingKey::from_bytes(&key.material).map_err(|_| PinFileError::KeyUnprovisioned)?;
```

  - `src/kernel/ssh.rs`: change `const DEFAULT_REQUIRED_KEY_ID: u32 = 0xD604;` to `const DEFAULT_REQUIRED_KEY_ID: u32 = security::SLOT_SSH_ADMIN_PUBKEY;`; delete `SSH_POLICY_HMAC_KEY_ID` and its comment; change `const SSH_POLICY_VERSION: u8 = 2;` to `3` with the comment `// v3 (KEYS-6, 2026-09-29): tag key moved from slot 0xD604 to the seed-derived SshPolicyHmac slot 0xA510; v2 files cannot verify and are refused explicitly.`; update the format comment's `HMAC-SHA256(device_root_key, ...)` to `HMAC-SHA256(SshPolicyHmac key 0xA510, ...)`; replace the two helpers with

```rust
fn key_usable_for_ssh(key_id: u32) -> bool {
    // KEYS-6: only SshAdminPubkey slots can satisfy "require key".
    security::find_key_for_role(security::KeyRole::SshAdminPubkey, key_id, security::KeyAlgorithm::Ed25519)
        .is_some()
}

/// HMAC key for /etc/ssh_acl.bin (and, from KEYS-7, /etc/ssh_authkeys.bin):
/// the seed-derived SshPolicyHmac slot 0xA510.  None ⇒ persistence disabled
/// (no provisioned seed) — we never write or trust unauthenticated policy.
fn policy_hmac_key() -> Option<[u8; 32]> {
    security::find_role_key(security::KeyRole::SshPolicyHmac, security::KeyAlgorithm::HmacSha256)
        .map(|k| k.material)
}
```

  - `src/kernel/sshd.rs::pubkey_matches_policy`: replace `security::find_trusted_key(policy.required_key_id, security::KeyAlgorithm::Ed25519)` with `security::find_key_for_role(security::KeyRole::SshAdminPubkey, policy.required_key_id, security::KeyAlgorithm::Ed25519)` (the `Some(trusted) if key.key.0 == trusted.material` arm is unchanged).
  - `src/kernel/miot.rs`: add variants `CaKeyNotPinned` and `CaKeyMismatch` to `MiotError` with Display arms `"miot CA key not provisioned (slot 0xD608, NEXUSAI_MIOT_CA_PUBKEY)"` and `"identity blob CA key differs from the pinned MiotCaVerify key"`; in `parse_identity_blob`, directly after the version check insert

```rust
    // APPX security-crypto-trust-v04 / KEYS-6 (2026-09-29): the blob's
    // checksum is an unkeyed SHA-256 any filesystem writer can recompute, so
    // the cert-rotation CA key inside it cannot be trusted on its own.  It
    // must equal the MiotCaVerify key pinned at build/provision time.
    let pinned = crate::kernel::security::find_role_key(
        crate::kernel::security::KeyRole::MiotCaVerify,
        crate::kernel::security::KeyAlgorithm::Ed25519,
    )
    .ok_or(MiotError::CaKeyNotPinned)?;
    let blob_ca = &blob[4412..4444];
    if blob_ca.iter().zip(pinned.material.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0 {
        return Err(MiotError::CaKeyMismatch);
    }
```

- [ ] **Step 6: Boot provisioning + lock.** In `src/main.rs`, replace the block from `if let Some(hex) = option_env!("NEXUSAI_OTA_TRUSTED_PUBKEY") {` through the end of the `if kernel::key_hierarchy::require_provisioned_seed().is_ok() { ... 0xA501 ... }` block (keep the two comment blocks above them, and add `(KEYS-6: one role per slot; see security.rs)` to the first comment's last line) with:

```rust
    {
        use kernel::security::{KeyAlgorithm, KeyRole};
        // KEYS-6 (2026-09-29 gap review [security-crypto-trust-02]): every
        // DEV/TEST public key lands in the slot of exactly ONE role.
        let role_pubkeys: [(Option<&str>, KeyRole, u32, &str); 5] = [
            (option_env!("NEXUSAI_OTA_TRUSTED_PUBKEY"), KeyRole::OtaVerify, kernel::security::SLOT_OTA_VERIFY_ED25519, "NEXUSAI_OTA_TRUSTED_PUBKEY"),
            (option_env!("NEXUSAI_PIN_VERIFY_PUBKEY"), KeyRole::PinManifestVerify, kernel::security::SLOT_PIN_MANIFEST_VERIFY, "NEXUSAI_PIN_VERIFY_PUBKEY"),
            (option_env!("NEXUSAI_SSH_ADMIN_PUBKEY"), KeyRole::SshAdminPubkey, kernel::security::SLOT_SSH_ADMIN_PUBKEY, "NEXUSAI_SSH_ADMIN_PUBKEY"),
            (option_env!("NEXUSAI_CONF_VERIFY_PUBKEY"), KeyRole::ConfigVerify, kernel::security::SLOT_CONFIG_VERIFY, "NEXUSAI_CONF_VERIFY_PUBKEY"),
            (option_env!("NEXUSAI_MIOT_CA_PUBKEY"), KeyRole::MiotCaVerify, kernel::security::SLOT_MIOT_CA_VERIFY, "NEXUSAI_MIOT_CA_PUBKEY"),
        ];
        for (hex, role, slot, env_name) in role_pubkeys {
            let Some(hex) = hex else { continue };
            match parse_hex_32(hex) {
                Some(material) => match kernel::security::provision_trusted_key(role, slot, KeyAlgorithm::Ed25519, &material) {
                    Ok(()) => uart.write_line(&alloc::format!(
                        "key-role {} provisioned (slot 0x{:04x}, build env)",
                        role.label(),
                        slot
                    )),
                    Err(e) => uart.write_line(&alloc::format!(
                        "key-role {} provisioning REFUSED: {:?}",
                        role.label(),
                        e
                    )),
                },
                None => uart.write_line(&alloc::format!("{}: malformed (need 64 hex chars)", env_name)),
            }
        }

        // Seed-derived HMAC roles.  0xA501: 2026-08-30 board bring-up finding —
        // this slot was NEVER provisioned, so OTA state never persisted
        // (export skipped the tag, import rejected with NoUsableKey).  0xA510
        // (KEYS-6): the SSH policy/authkeys HMAC key, previously the 0xD604
        // bytes.  With an ephemeral root both stay zero and the dependent
        // persistence stays fail-closed, matching the HIPAA seed gate below.
        if kernel::key_hierarchy::require_provisioned_seed().is_ok() {
            let derived: [(&[u8], KeyRole, u32); 2] = [
                (b"nexusai-ota-persist-hmac-v1", KeyRole::OtaStateHmac, kernel::security::SLOT_OTA_STATE_HMAC),
                (b"nexusai-ssh-policy-hmac-v1", KeyRole::SshPolicyHmac, kernel::security::SLOT_SSH_POLICY_HMAC),
            ];
            for (label, role, slot) in derived {
                let mut material = kernel::key_hierarchy::derive_key_32(label);
                let result = kernel::security::provision_trusted_key(role, slot, KeyAlgorithm::HmacSha256, &material);
                material.fill(0);
                match result {
                    Ok(()) => boot_info(&mut uart, &alloc::format!("nexusai: {} key provisioned (seed-derived)", role.label())),
                    Err(_) => uart.write_line(&alloc::format!("nexusai: {} key provisioning REFUSED", role.label())),
                }
            }
        }
    }
```

  Directly after `kernel::ota::lock_ota();` add:

```rust
    // KEYS-6: latch the key registry — nothing post-boot may install or
    // replace a key (revocation stays possible).
    kernel::security::lock_registry();
```

- [ ] **Step 7: `keyroles` CLI verb.** In `src/kernel/cli.rs`, directly before `} else if name == b"servers" {` add:

```rust
    } else if name == b"keyroles" {
        handle_keyroles_command(uart);
```

  and add the handler next to `handle_servers_command`:

```rust
/// `keyroles` — trusted-key registry slots by role (KEYS-6, 2026-09-29 gap
/// review [security-crypto-trust-02]).  Never prints key material: public
/// roles show a 4-byte SHA-256 fingerprint prefix, HMAC roles only
/// provisioned=yes|no.
fn handle_keyroles_command(uart: &mut drivers::uart::Uart) {
    for s in kernel::security::registry_status().iter() {
        let fp = match s.public_fingerprint {
            Some(f) => alloc::format!(" fp={:02x}{:02x}{:02x}{:02x}", f[0], f[1], f[2], f[3]),
            None => alloc::string::String::new(),
        };
        uart.write_line(&alloc::format!(
            "key-role {} slot=0x{:04x} alg={} provisioned={}{}{}",
            s.role.label(),
            s.key_id,
            s.algorithm.label(),
            if s.provisioned { "yes" } else { "no" },
            if s.revoked { " revoked" } else { "" },
            fp
        ));
    }
    uart.write_line(&alloc::format!(
        "key-registry locked={}",
        if kernel::security::registry_locked() { "yes" } else { "no" }
    ));
    uart.write_line(&alloc::format!(
        "key-role tls-server-identity holder=device_identity status={}",
        kernel::device_identity::status().label()
    ));
}
```

- [ ] **Step 8: Split the medical e2e pin-signing key from the device key.** In `tools/medical_test_env/provision.py` add constants

```python
PIN_SIGNING_SEED = STATE_DIR / "pin_signing_seed.bin"  # Ed25519 seed of the pin-manifest signer (PRIVATE)
PIN_VERIFY_PUB_HEX = STATE_DIR / "pin_verify_pub.hex"  # → NEXUSAI_PIN_VERIFY_PUBKEY (slot 0xD605)
```

  and, before the `# ── Signed ZTPN pin manifest` block:

```python
    # ── Pin-manifest signing key (KEYS-6, 2026-09-29) ─────────────────────
    # Separate from the device TLS key: the kernel verifies ZTPN manifests
    # against the PinManifestVerify PUBLIC key (slot 0xD605), never against a
    # key derived from the device seed.
    if PIN_SIGNING_SEED.exists():
        pin_seed = PIN_SIGNING_SEED.read_bytes()
        if len(pin_seed) != 32:
            raise fail(f"{PIN_SIGNING_SEED}: expected 32 bytes, got {len(pin_seed)}")
    else:
        pin_seed = os.urandom(32)
        write_file_mode_600(PIN_SIGNING_SEED, pin_seed)
    pin_key = Ed25519PrivateKey.from_private_bytes(pin_seed)
    PIN_VERIFY_PUB_HEX.write_text(
        pin_key.public_key()
        .public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
        .hex()
        + "\n"
    )
```

  and change `signature = device_key.sign(body)` to `signature = pin_key.sign(body)`. Update the docstring (`/etc/zt_client_pins.bin ... Ed25519-signed with S (slot 0xD604 seed semantics on the verify side too)` → `... signed with the pin-manifest key; verified against slot 0xD605`). In `tools/medical_test_env/run_e2e.sh` replace `NEXUSAI_OTA_TRUSTED_PUBKEY="$(tr -d '[:space:]' < "$STATE_DIR/device_seed.hex")" \` with `NEXUSAI_PIN_VERIFY_PUBKEY="$(tr -d '[:space:]' < "$STATE_DIR/pin_verify_pub.hex")" \` and rewrite the comment above it to: `# NEXUSAI_PIN_VERIFY_PUBKEY = public key of the pin-manifest signer (slot 0xD605, KEYS-6). The device TLS identity is embedded via NEXUSAI_TLS_*_PATH (KEYS-5). Never echoed.` Update README accordingly.

- [ ] **Step 9: `test-cli` assertion.** In the `test-cli` recipe, add `keyroles\n` at the start of the `printf` command string and these assertions after the banner check:

```make
	grep -q "key-role ota-verify slot=0xd604 alg=ed25519 provisioned=no" $(STATE_DIR)/serial.log || { echo "test-cli: keyroles output missing"; exit 1; }; \
	grep -q "key-registry locked=yes" $(STATE_DIR)/serial.log || { echo "test-cli: key registry not locked"; exit 1; }; \
	grep -q "key-role ssh-policy-hmac slot=0xa510 alg=hmac-sha256 provisioned=yes" $(STATE_DIR)/serial.log || { echo "test-cli: seed-derived ssh policy key missing"; exit 1; }; \
```

  (`test-cli` builds with `provisioned-hmac`, so the seed-derived slot is provisioned and no build-env pubkey is set.)

- [ ] **Step 10: Verify.**
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin key_registry_tests` → `8 passed`; `... tls_pinfile` → all tls_pinfile tests pass, incl. `tls_pinfile_role_tests`.
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin` → whole suite green.
  `grep -rn "find_trusted_key(" src tests` → no matches (comments naming the old API were rewritten in Step 5).
  `cargo build --target aarch64-unknown-none` / `cargo check --target aarch64-unknown-none --no-default-features` → OK.
  `make test-cli` → PASS; `make test-ota-delivery` → PASS (0xD604 is still the OtaVerify slot); `make test-medical-e2e` → PASS (pins verified against 0xD605).

- [ ] **Step 11: Commit.**

```bash
git add src/kernel/security.rs src/kernel/ota.rs src/kernel/tls_pinfile.rs src/kernel/ssh.rs src/kernel/sshd.rs src/kernel/miot.rs src/main.rs src/kernel/cli.rs tests/kernel_unit_tests.rs tools/medical_test_env/provision.py tools/medical_test_env/run_e2e.sh tools/medical_test_env/README.md Makefile
git commit -m "fix(security)!: one role per trusted-key slot (C-KEYROLES)

Slot 0xD604 was the OTA public key, the TLS private seed, the pin-manifest
verifier seed and the SSH policy HMAC key at once. The registry is now
role-scoped: OTA 0xD604/0xE705, pin manifests 0xD605, SSH admin 0xD606,
signed config 0xD607, MIoT CA 0xD608, seed-derived SSH policy HMAC 0xA510.
Lookups must name a role, the registry locks after boot, the MIoT identity
blob CA key must match the pinned slot, and a keyroles verb shows the map
without material. Gap review security-crypto-trust-02, appendix -v04.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-7: Persistent SSH host key, HMAC-sealed authorized keys, truthful help

Closes [security-crypto-trust-04], APPX:security-crypto-trust-v06, and the unauthenticated `/etc/ssh_authkeys.bin` found during verification.

**Files:**
- Create: `src/kernel/ssh_auth_format.rs`, `tools/keys_test_env/ssh_identity_e2e.sh`
- Modify: `src/kernel/mod.rs` (add `pub mod ssh_auth_format;` after `pub mod ssh;`)
- Modify: `src/kernel/ssh.rs:1` (imports), `:8-37` (auth-key consts), `:516-582` (encode/decode/save/load)
- Modify: `src/kernel/sshd.rs:367-395` (host-key comment), `:476-500` (`init` host-key block)
- Modify: `src/main.rs` (after `if kernel::ssh::load_policy_from_fs().is_ok() { ... }`, ~`:2883`)
- Modify: `src/kernel/cli.rs:28160` (help text)
- Modify: `branding.yaml:136-142` (ssh_host_key comment), `Makefile` (new target)
- Test: `tests/kernel_unit_tests.rs` (append module)

**Interfaces:**
- Consumes: KEYS-2 `identity_material::{parse_openssh_ed25519, ssh_ed25519_fingerprint}`; KEYS-6 `SshPolicyHmac` via `ssh::policy_hmac_key()`, `SshAdminPubkey`; existing `key_hierarchy::{require_provisioned_seed, derive_key_32}`, `sunset::SignKey::Ed25519(ed25519_dalek::SigningKey)` (public enum variant, `third_party/sunset/src/sign.rs:236-240`; one ed25519-dalek 2.2.0 in Cargo.lock).
- Produces (`ssh_auth_format`): `AUTH_KEY_BYTES`, `AUTH_KEY_CAP`, `AUTH_KEYS_VERSION = 2`, `AUTH_KEYS_BYTES = 294`, `StoreError { Truncated, BadMagic, LegacyUnauthenticated, UnsupportedVersion, TooManyKeys, TagMismatch }` + `as_str()`, `encode_auth_keys(&[[u8;32];8], usize, &[u8;32]) -> [u8; 294]`, `decode_auth_keys(&[u8], &[u8;32]) -> Result<([[u8;32];8], usize), StoreError>`, `auth_keys_tag(&[u8;32], &[u8]) -> [u8;32]`, `ct_eq_32(&[u8], &[u8]) -> bool`.

- [ ] **Step 1: Write the failing host tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
// ── ssh_auth_format — KEYS-7 (2026-09-29, authkeys store v2) ────────────────
#[allow(dead_code)]
#[path = "../src/kernel/ssh_auth_format.rs"]
mod kernel_ssh_auth_format;

mod ssh_auth_format_tests {
    use super::kernel_ssh_auth_format::*;

    const K: [u8; 32] = [0x3C; 32];

    fn keys() -> [[u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP] {
        let mut k = [[0u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP];
        k[0] = [0x11; 32];
        k[1] = [0x22; 32];
        k
    }

    #[test]
    fn authkeys_round_trip() {
        let blob = encode_auth_keys(&keys(), 2, &K);
        assert_eq!(blob.len(), AUTH_KEYS_BYTES);
        let (decoded, count) = decode_auth_keys(&blob, &K).expect("round trip");
        assert_eq!(count, 2);
        assert_eq!(decoded[0], [0x11; 32]);
        assert_eq!(decoded[1], [0x22; 32]);
    }

    #[test]
    fn injected_key_is_detected() {
        // An FS writer (SFTP, Python FsWrite) appends its own key.
        let mut blob = encode_auth_keys(&keys(), 2, &K);
        blob[5] = 3;
        blob[6 + 2 * 32..6 + 3 * 32].copy_from_slice(&[0x66; 32]);
        assert_eq!(decode_auth_keys(&blob, &K).err(), Some(StoreError::TagMismatch));
    }

    #[test]
    fn wrong_device_key_rejected() {
        let blob = encode_auth_keys(&keys(), 2, &K);
        assert_eq!(decode_auth_keys(&blob, &[0x3D; 32]).err(), Some(StoreError::TagMismatch));
    }

    #[test]
    fn legacy_v1_authkeys_rejected() {
        // Review Focus 5: the pre-KEYS-7 format had no tag at all.
        let mut v1 = vec![b'S', b'S', b'H', b'A', 1, 1];
        v1.extend_from_slice(&[0x11; 32]);
        assert_eq!(decode_auth_keys(&v1, &K).err(), Some(StoreError::LegacyUnauthenticated));
    }

    #[test]
    fn truncated_bad_magic_and_unknown_version_rejected() {
        let blob = encode_auth_keys(&keys(), 2, &K);
        assert_eq!(decode_auth_keys(&blob[..100], &K).err(), Some(StoreError::Truncated));
        let mut bad = blob;
        bad[0] = b'X';
        assert_eq!(decode_auth_keys(&bad, &K).err(), Some(StoreError::BadMagic));
        let mut v9 = blob;
        v9[4] = 9;
        assert_eq!(decode_auth_keys(&v9, &K).err(), Some(StoreError::UnsupportedVersion));
    }

    #[test]
    fn count_above_cap_rejected_even_with_valid_tag() {
        let mut blob = encode_auth_keys(&keys(), 2, &K);
        blob[5] = (AUTH_KEY_CAP + 1) as u8;
        let body_end = AUTH_KEYS_BYTES - 32;
        let tag = auth_keys_tag(&K, &blob[..body_end]);
        blob[body_end..].copy_from_slice(&tag);
        assert_eq!(decode_auth_keys(&blob, &K).err(), Some(StoreError::TooManyKeys));
    }
}
```

- [ ] **Step 2: Run and confirm failure.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin ssh_auth_format_tests` → compile error, `src/kernel/ssh_auth_format.rs` not found.

- [ ] **Step 3: Create `src/kernel/ssh_auth_format.rs`:**

```rust
//! Pure encoders for SSH credential state (host-mounted by
//! tests/kernel_unit_tests.rs).
//!
//! KEYS-7 (2026-09-29): `/etc/ssh_authkeys.bin` was written and read with no
//! integrity protection (ssh.rs v1 format: magic, version, count, raw keys),
//! so any filesystem writer — an SFTP session, a Python script with FsWrite —
//! could add its own SSH login key; the gap review appendix even assumed it
//! was HMAC-tagged.  v2 appends HMAC-SHA256 under the seed-derived
//! SshPolicyHmac key (slot 0xA510, KEYS-6) and v1 files are refused with an
//! explicit LegacyUnauthenticated error.  Controls: HIPAA §164.312(c)(1),
//! IEC 62443-4-2 CR 3.4, SOC 2 CC6.1.

#![allow(dead_code)]

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const AUTH_KEY_BYTES: usize = 32;
pub const AUTH_KEY_CAP: usize = 8;
pub const AUTH_KEYS_MAGIC: [u8; 4] = *b"SSHA";
pub const AUTH_KEYS_VERSION: u8 = 2;
pub const AUTH_KEYS_HEADER_BYTES: usize = 6;
pub const AUTH_KEYS_TAG_BYTES: usize = 32;
pub const AUTH_KEYS_BYTES: usize =
    AUTH_KEYS_HEADER_BYTES + AUTH_KEY_BYTES * AUTH_KEY_CAP + AUTH_KEYS_TAG_BYTES;
const AUTH_KEYS_DOMAIN: &[u8] = b"nexusai.ssh.authkeys.v2";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum StoreError {
    Truncated,
    BadMagic,
    /// v1 file (pre-2026-09-29): no integrity tag — never trusted.
    LegacyUnauthenticated,
    UnsupportedVersion,
    TooManyKeys,
    TagMismatch,
}

impl StoreError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Truncated => "truncated",
            Self::BadMagic => "bad-magic",
            Self::LegacyUnauthenticated => "legacy-v1-unauthenticated-file-ignored",
            Self::UnsupportedVersion => "unsupported-version",
            Self::TooManyKeys => "too-many-keys",
            Self::TagMismatch => "hmac-mismatch",
        }
    }
}

fn hmac_tag(key: &[u8; 32], domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut tag = [0u8; 32];
    // HMAC accepts any key length; on the impossible error the all-zero tag
    // simply fails every comparison (fail closed).
    let Ok(mut mac) = <HmacSha256 as Mac>::new_from_slice(key) else {
        return tag;
    };
    mac.update(domain);
    for part in parts {
        mac.update(part);
    }
    tag.copy_from_slice(&mac.finalize().into_bytes());
    tag
}

/// Constant-time equality of two 32-byte values.
pub fn ct_eq_32(a: &[u8], b: &[u8]) -> bool {
    if a.len() != 32 || b.len() != 32 {
        return false;
    }
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Tag over the header + key area of an authkeys v2 blob.
pub fn auth_keys_tag(hmac_key: &[u8; 32], body: &[u8]) -> [u8; 32] {
    hmac_tag(hmac_key, AUTH_KEYS_DOMAIN, &[body])
}

pub fn encode_auth_keys(
    keys: &[[u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP],
    count: usize,
    hmac_key: &[u8; 32],
) -> [u8; AUTH_KEYS_BYTES] {
    let count = count.min(AUTH_KEY_CAP);
    let mut out = [0u8; AUTH_KEYS_BYTES];
    out[..4].copy_from_slice(&AUTH_KEYS_MAGIC);
    out[4] = AUTH_KEYS_VERSION;
    out[5] = count as u8;
    for (i, key) in keys.iter().take(count).enumerate() {
        let off = AUTH_KEYS_HEADER_BYTES + i * AUTH_KEY_BYTES;
        out[off..off + AUTH_KEY_BYTES].copy_from_slice(key);
    }
    let body_end = AUTH_KEYS_BYTES - AUTH_KEYS_TAG_BYTES;
    let tag = auth_keys_tag(hmac_key, &out[..body_end]);
    out[body_end..].copy_from_slice(&tag);
    out
}

pub fn decode_auth_keys(
    payload: &[u8],
    hmac_key: &[u8; 32],
) -> Result<([[u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP], usize), StoreError> {
    if payload.len() < AUTH_KEYS_HEADER_BYTES {
        return Err(StoreError::Truncated);
    }
    if payload[..4] != AUTH_KEYS_MAGIC[..] {
        return Err(StoreError::BadMagic);
    }
    if payload[4] == 1 {
        return Err(StoreError::LegacyUnauthenticated);
    }
    if payload[4] != AUTH_KEYS_VERSION {
        return Err(StoreError::UnsupportedVersion);
    }
    if payload.len() != AUTH_KEYS_BYTES {
        return Err(StoreError::Truncated);
    }
    let body_end = AUTH_KEYS_BYTES - AUTH_KEYS_TAG_BYTES;
    let expected = auth_keys_tag(hmac_key, &payload[..body_end]);
    if !ct_eq_32(&expected, &payload[body_end..]) {
        return Err(StoreError::TagMismatch);
    }
    let count = payload[5] as usize;
    if count > AUTH_KEY_CAP {
        return Err(StoreError::TooManyKeys);
    }
    let mut keys = [[0u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP];
    for (i, slot) in keys.iter_mut().take(count).enumerate() {
        let off = AUTH_KEYS_HEADER_BYTES + i * AUTH_KEY_BYTES;
        slot.copy_from_slice(&payload[off..off + AUTH_KEY_BYTES]);
    }
    Ok((keys, count))
}
```

  Add `pub mod ssh_auth_format;` to `src/kernel/mod.rs` after `pub mod ssh;`.

- [ ] **Step 4: Use it from `src/kernel/ssh.rs`.**
  - Line 1: `use crate::kernel::{crypto, fs, logging, security, ssh_auth_format};`
  - Replace the consts `SSH_AUTH_KEY_BYTES` … `SSH_AUTH_KEYS_VERSION` (lines 29-37, keeping `SSH_POLICY_*` consts) with:

```rust
pub const SSH_AUTH_KEY_BYTES: usize = ssh_auth_format::AUTH_KEY_BYTES;
const SSH_AUTH_KEY_CAP: usize = ssh_auth_format::AUTH_KEY_CAP;
```

  - Delete `fn encode_auth_keys_bytes` and `fn decode_auth_keys_bytes` (lines 516-559) and replace `save_authorized_ed25519_to_fs` / `load_authorized_ed25519_from_fs` with:

```rust
/// Persist the authorized-key table, HMAC-sealed (KEYS-7, 2026-09-29).
/// Refuses (KeyRejected) when the SshPolicyHmac key is not provisioned —
/// an unauthenticated file is exactly what we are replacing.
pub fn save_authorized_ed25519_to_fs() -> Result<(), SshError> {
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;
    let payload = SSH.with_ref(|state| {
        ssh_auth_format::encode_auth_keys(
            &state.authorized_ed25519,
            state.authorized_ed25519_count,
            &key,
        )
    });
    fs::upsert_file_path(SSH_AUTH_KEYS_PATH, &payload).map_err(|_| SshError::PersistFailed)?;
    Ok(())
}

/// Load the authorized-key table; the HMAC must verify before any key is
/// trusted.  v1 (untagged) files are refused and logged.
pub fn load_authorized_ed25519_from_fs() -> Result<(), SshError> {
    let key = policy_hmac_key().ok_or(SshError::KeyRejected)?;
    let mut payload = [0u8; ssh_auth_format::AUTH_KEYS_BYTES];
    let len = fs::read_file_path(SSH_AUTH_KEYS_PATH, &mut payload)
        .map_err(|_| SshError::PersistFailed)?;
    let (decoded, count) = match ssh_auth_format::decode_auth_keys(&payload[..len], &key) {
        Ok(v) => v,
        Err(e) => {
            logging::log_security(
                0,
                "ssh",
                "authkeys-load",
                SSH_AUTH_KEYS_PATH,
                logging::LogOutcome::Denied,
                e.as_str(),
            );
            return Err(SshError::PersistFailed);
        }
    };
    SSH.with_mut(|state| {
        state.authorized_ed25519 = decoded;
        state.authorized_ed25519_count = count;
    });
    Ok(())
}
```

- [ ] **Step 5: Load the table at boot.** In `src/main.rs`, directly after the `if kernel::ssh::load_policy_from_fs().is_ok() { boot_info(...ssh policy loaded...); }` block add:

```rust
    // KEYS-7 (2026-09-29): authorized keys saved with `ssh auth save` were
    // never reloaded at boot; they are now, and only if the HMAC verifies.
    if kernel::ssh::load_authorized_ed25519_from_fs().is_ok() {
        boot_info(&mut uart, "nexusai: ssh authorized keys loaded (hmac verified)");
    }
```

- [ ] **Step 6: Persistent host key in `src/kernel/sshd.rs`.** Add above `pub fn init() -> bool {`:

```rust
/// Where the SSH host key came from (KEYS-7, 2026-09-29 gap review
/// [security-crypto-trust-04]).  Before this change the key was generated
/// on every boot, so the fingerprint changed at each reboot and operators
/// were trained to accept host-key-changed warnings (a MITM enabler).
#[derive(Copy, Clone, PartialEq, Eq)]
enum HostKeySource {
    /// branding `ssh_host_key` / NEXUSAI_SSH_HOST_KEY_PATH (OpenSSH format).
    Provisioned,
    /// HKDF of the provisioned FS root seed — stable per device.
    SeedDerived,
    /// No provisioned material at all: fresh key, fingerprint changes.
    Ephemeral,
}

impl HostKeySource {
    const fn label(self) -> &'static str {
        match self {
            Self::Provisioned => "provisioned",
            Self::SeedDerived => "seed-derived",
            Self::Ephemeral => "ephemeral",
        }
    }
}

const HOSTKEY_KDF_LABEL: &[u8] = b"nexusai-ssh-hostkey-ed25519-v1";

/// Provisioned > seed-derived > ephemeral.  A provisioned key that does not
/// parse is an error (sshd stays down) — never a silent fallback.
fn load_host_key() -> Result<(SignKey, HostKeySource, [u8; 32]), &'static str> {
    use zeroize::Zeroize;
    if let Some(pem) = crate::kernel::branding::SSH_HOST_KEY {
        let mut seed = crate::kernel::identity_material::parse_openssh_ed25519(pem)
            .map_err(|e| e.as_str())?;
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        seed.zeroize();
        let public = signing.verifying_key().to_bytes();
        return Ok((SignKey::Ed25519(signing), HostKeySource::Provisioned, public));
    }
    if crate::kernel::key_hierarchy::require_provisioned_seed().is_ok() {
        let mut seed = crate::kernel::key_hierarchy::derive_key_32(HOSTKEY_KDF_LABEL);
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        seed.zeroize();
        let public = signing.verifying_key().to_bytes();
        return Ok((SignKey::Ed25519(signing), HostKeySource::SeedDerived, public));
    }
    let key = SignKey::generate(KeyType::Ed25519, None).map_err(|_| "rng-or-alloc-failed")?;
    let public = match key.pubkey() {
        PubKey::Ed25519(pk) => pk.key.0,
        _ => return Err("unexpected-host-key-type"),
    };
    Ok((key, HostKeySource::Ephemeral, public))
}
```

  In `init()`, replace the whole `match SignKey::generate(KeyType::Ed25519, None) { ... }` block (keep the CRITICAL 3 comment above it, adding the line `// KEYS-7: the key is now loaded, not generated, whenever possible.`) with:

```rust
    match load_host_key() {
        Ok((key, source, public)) => {
            // Safety: init() is called exactly once at kernel startup,
            // before any reader; install completes before sshd() is callable.
            unsafe {
                SHARED_HOSTKEY.install(key);
            }
            let fingerprint = crate::kernel::identity_material::ssh_ed25519_fingerprint(&public);
            uart::Uart::new().write_line(&format!(
                "sshd: host key {} source={}",
                fingerprint,
                source.label()
            ));
            if source == HostKeySource::Ephemeral {
                uart::Uart::new().write_line(
                    "sshd: WARNING ephemeral host key - fingerprint changes every boot; provision ssh_host_key or a provisioned-hmac FS seed",
                );
                logging::log_security(
                    0,
                    "sshd",
                    "hostkey-load",
                    "ed25519",
                    logging::LogOutcome::Info,
                    "ephemeral-host-key",
                );
            }
        }
        Err(reason) => {
            uart::Uart::new().write_line(&format!("sshd: host key unavailable: {}", reason));
            logging::log_security(
                0,
                "sshd",
                "hostkey-load",
                "ed25519",
                logging::LogOutcome::Failure,
                reason,
            );
            return false;
        }
    }
```

- [ ] **Step 7: Truthful operator text.** `src/kernel/cli.rs:28160`: replace `"  enable: \`sshd password <pw>\` OR install keys to /etc/sshd/authorized_keys",` with

```rust
            "  enable: `ssh auth add <64-hex ed25519 pubkey>` then `ssh auth save` (HMAC-sealed /etc/ssh_authkeys.bin), or `sshd password <15+ chars>`",
```

  `branding.yaml` ssh_host_key comment: replace `# If empty, a fresh ephemeral key is generated every boot (default).` with

```yaml
# If empty: a stable host key is derived from the provisioned FS seed
# (fs_key_persistence_strategy: provisioned-hmac); only with no provisioned
# seed at all is a fresh ephemeral key generated (sshd prints a WARNING).
# The boot log prints the fingerprint: "sshd: host key SHA256:... source=...".
# Override path: NEXUSAI_SSH_HOST_KEY_PATH.  Encrypted keys are refused.
```

- [ ] **Step 8: QEMU e2e.** Create `tools/keys_test_env/ssh_identity_e2e.sh` (mode `client` now; KEYS-8 adds `server`):

```bash
#!/usr/bin/env bash
# QEMU e2e for the SSH identity work (KEYS-7/KEYS-8, 2026-09-29 gap review
# [security-crypto-trust-04/-15], appendix -v06):
#   1. the served host key is the PROVISIONED one: StrictHostKeyChecking=yes
#      against a known_hosts line built from the provisioned public key —
#      a regenerated/ephemeral key fails the connection;
#   2. key-required auth works against the SshAdminPubkey slot (0xD606)
#      provisioned from NEXUSAI_SSH_ADMIN_PUBKEY.
# Usage: tools/keys_test_env/ssh_identity_e2e.sh [client]
set -euo pipefail
cd "$(dirname "$0")/../.."
MODE="${1:-client}"
STATE_DIR=".state/keys_test_env/ssh"
LOG_DIR="$STATE_DIR/logs"
mkdir -p "$LOG_DIR"
PYTHON=python3
[ -x .venv/bin/python3 ] && PYTHON=.venv/bin/python3
KERNEL_PROFILE="${KERNEL_PROFILE:-debug}"
KERNEL_ELF="target/aarch64-unknown-none/$KERNEL_PROFILE/nexusai"
QEMU_CPU="${QEMU_CPU:--cpu cortex-a72}"

[ -f .state/fs_key_seed.bin ] || "$PYTHON" -c "import os; open('.state/fs_key_seed.bin','wb').write(os.urandom(32))"
[ -f "$STATE_DIR/host_ed25519" ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-host -f "$STATE_DIR/host_ed25519"
[ -f "$STATE_DIR/admin_ed25519" ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-admin -f "$STATE_DIR/admin_ed25519"
ADMIN_PUB_HEX="$("$PYTHON" -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' "$STATE_DIR/admin_ed25519.pub")"
DEV_FEATURE_ARG=""

echo "ssh_identity_e2e[$MODE]: building"
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_SSH_HOST_KEY_PATH="$STATE_DIR/host_ed25519" \
NEXUSAI_SSH_ADMIN_PUBKEY="$ADMIN_PUB_HEX" \
    make build DISPLAY_FEATURES=display-virtio-gpu $DEV_FEATURE_ARG >"$LOG_DIR/build-$MODE.log" 2>&1

SSH_PORT="$("$PYTHON" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
echo "[127.0.0.1]:$SSH_PORT $(cut -d' ' -f1,2 "$STATE_DIR/host_ed25519.pub")" >"$STATE_DIR/known_hosts"
SERIAL="$LOG_DIR/serial-$MODE.log"
: >"$SERIAL"
PIPE="$STATE_DIR/qemu-serial"
rm -f "$PIPE.in" "$PIPE.out"
mkfifo "$PIPE.in" "$PIPE.out"
cat "$PIPE.out" >"$SERIAL" &
CAT_PID=$!
exec 3<>"$PIPE.in"
qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
    -device virtio-gpu-pci \
    -device virtio-net-pci,netdev=net0 -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22" \
    -serial "pipe:$PIPE" -kernel "$KERNEL_ELF" >"$LOG_DIR/qemu-$MODE.log" 2>&1 &
QEMU_PID=$!
cleanup() {
    kill "$QEMU_PID" 2>/dev/null || true
    kill "$CAT_PID" 2>/dev/null || true
    exec 3>&- 2>/dev/null || true
    rm -f "$PIPE.in" "$PIPE.out"
}
trap cleanup EXIT
wait_for() {
    local pattern="$1" limit="$2" waited=0
    while ! grep -q "$pattern" "$SERIAL"; do
        if ! kill -0 "$QEMU_PID" 2>/dev/null || [ "$waited" -ge "$limit" ]; then
            echo "ssh_identity_e2e: timeout waiting for '$pattern' (see $SERIAL)" >&2
            exit 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
}
wait_for "NexusAI OS: uart cli ready" 240
wait_for "dhcp lease acquired" 90
printf 'sshd start\nsshd status\n' >&3
sleep 4

SSH_OPTS=(-i "$STATE_DIR/admin_ed25519" -p "$SSH_PORT"
    -o StrictHostKeyChecking=yes -o UserKnownHostsFile="$STATE_DIR/known_hosts"
    -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=30
    -o PreferredAuthentications=publickey)
set +e
ssh -v "${SSH_OPTS[@]}" admin@127.0.0.1 help >"$LOG_DIR/ssh-$MODE.out" 2>"$LOG_DIR/ssh-$MODE.err"
SSH_RC=$?
set -e

fail=0
EXPECTED_FP="$(ssh-keygen -lf "$STATE_DIR/host_ed25519.pub" | awk '{print $2}')"
grep -q "sshd: host key $EXPECTED_FP source=provisioned" "$SERIAL" \
    || { echo "FAIL: boot fingerprint is not the provisioned key ($EXPECTED_FP)"; fail=1; }
grep -q "key-role ssh-admin-pubkey provisioned" "$SERIAL" \
    || { echo "FAIL: SshAdminPubkey slot not provisioned"; fail=1; }
[ "$SSH_RC" -eq 0 ] || { echo "FAIL: ssh exited $SSH_RC (see $LOG_DIR/ssh-$MODE.err)"; fail=1; }
if grep -q "Host key verification failed" "$LOG_DIR/ssh-$MODE.err"; then
    echo "FAIL: served host key differs from the provisioned one"
    fail=1
fi
[ -s "$LOG_DIR/ssh-$MODE.out" ] || { echo "FAIL: empty exec output"; fail=1; }
if [ "$fail" -ne 0 ]; then
    echo "ssh_identity_e2e[$MODE]: FAIL (logs in $LOG_DIR)"
    exit 1
fi
echo "ssh_identity_e2e[$MODE]: PASS"
```

  `chmod +x tools/keys_test_env/ssh_identity_e2e.sh`. In the `Makefile`, next to `test-sshd:` add:

```make
.PHONY: test-ssh-identity
test-ssh-identity:
	# KEYS-7 (2026-09-29, [security-crypto-trust-04]): provisioned SSH host key
	# (StrictHostKeyChecking=yes) + SshAdminPubkey (0xD606) auth over QEMU slirp.
	@bash tools/keys_test_env/ssh_identity_e2e.sh client
```

- [ ] **Step 9: Verify.**
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin ssh_auth_format_tests` → `6 passed`.
  `cargo build --target aarch64-unknown-none`; `cargo check --target aarch64-unknown-none --no-default-features` → OK.
  `make test-ssh-identity` → `ssh_identity_e2e[client]: PASS`.
  `make test-sshd` → PASS (password step still uses the old policy until KEYS-8 — it passes `secret` and the old code accepts it).
  `make test-cli` → PASS; its serial log now contains `sshd: host key SHA256:… source=seed-derived`.

- [ ] **Step 10: Commit.**

```bash
git add src/kernel/ssh_auth_format.rs src/kernel/mod.rs src/kernel/ssh.rs src/kernel/sshd.rs src/main.rs src/kernel/cli.rs branding.yaml Makefile tests/kernel_unit_tests.rs tools/keys_test_env/ssh_identity_e2e.sh
git commit -m "fix(ssh): persistent host key, HMAC-sealed authorized keys, truthful help

sshd generated a new host key every boot and never read ssh_host_key. It now
loads the provisioned OpenSSH key, else derives a stable key from the
provisioned seed, and prints the SHA256 fingerprint at boot. The authorized
key store was unauthenticated; v2 is HMAC-sealed under the seed-derived
SshPolicyHmac key, v1 files are refused, and the table is reloaded at boot.
The sshd help no longer points at a path the kernel never reads.
Gap review security-crypto-trust-04, appendix -v06.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-8: SSH password verifier without plaintext, password policy, server-initiated re-key

Closes the credential and re-key halves of [security-crypto-trust-15] (idle/pre-auth timeouts → SVC).

**Files:**
- Modify: `src/kernel/ssh_auth_format.rs` (append password section)
- Modify: `src/kernel/sshd.rs:116-124` (state), `:208-219` (delete `constant_time_eq`), `:304-306`, `:530-531`, `:606-630`, `:846-853`, `:991-995`
- Modify: `src/kernel/cli.rs:46755-46770` (`sshd password` handler)
- Modify: `third_party/sunset/src/encrypt.rs:44-135`, `third_party/sunset/src/traffic.rs:486-492`, `third_party/sunset/src/conn.rs:311`, `third_party/sunset/Cargo.toml` (`[features]`)
- Modify: `Cargo.toml` (`[features]`), `Makefile` (`test-sshd` password, new `test-ssh-rekey`), `tools/keys_test_env/ssh_identity_e2e.sh`
- Test: `tests/kernel_unit_tests.rs` (append), `third_party/sunset/src/encrypt.rs` (unit test)

**Interfaces:**
- Produces: `ssh_auth_format::{PASSWORD_MIN_LEN = 15, PASSWORD_MAX_LEN = 64, PasswordPolicyError { TooShort, TooLong, SingleRepeatedCharacter, ServiceUnavailable } + as_str(), password_policy_check(&[u8]) -> Result<(), PasswordPolicyError>, PasswordVerifier::{new([u8;32], [u8;16], &[u8]), verify(&self, &[u8]) -> bool}}`; `sshd::set_password(&[u8]) -> Result<(), PasswordPolicyError>` (was `-> bool`); sunset `KeyState::packets_since_kex() -> u32`, `TrafSend::packets_since_kex() -> u32`; features `sunset/rekey-test-threshold`, kernel `ssh-rekey-test`.

Design note (owner decision 2): the verifier is HMAC-SHA256(boot-random key, salt ‖ password), not PBKDF2-600k. The password is RAM-only (set from the console each boot, never persisted), so PBKDF2's offline-cracking protection buys nothing while its ~1 s cost per attempt would stall the single cooperative core on every remote guess — an unauthenticated DoS amplifier.

- [ ] **Step 1: Failing host tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
mod ssh_password_tests {
    //! KEYS-8 (2026-09-29, [security-crypto-trust-15]).
    use super::kernel_ssh_auth_format::*;

    #[test]
    fn policy_enforces_length_and_variety() {
        assert_eq!(password_policy_check(b"short-password"), Err(PasswordPolicyError::TooShort)); // 14
        assert_eq!(password_policy_check(b"fifteen-chars!!"), Ok(()));
        assert_eq!(password_policy_check(&[b'x'; 65]), Err(PasswordPolicyError::TooLong));
        assert_eq!(
            password_policy_check(b"aaaaaaaaaaaaaaaaaaaa"),
            Err(PasswordPolicyError::SingleRepeatedCharacter)
        );
    }

    #[test]
    fn verifier_accepts_only_the_exact_password() {
        let v = PasswordVerifier::new([0x42; 32], [0x24; 16], b"correct-horse-battery-staple");
        assert!(v.verify(b"correct-horse-battery-staple"));
        assert!(!v.verify(b"correct-horse-battery-stapl"));
        assert!(!v.verify(b"correct-horse-battery-staple "));
        assert!(!v.verify(b""));
        let cloned = v.clone();
        assert!(cloned.verify(b"correct-horse-battery-staple"));
    }

    #[test]
    fn verifier_is_keyed() {
        let a = PasswordVerifier::new([0x01; 32], [0x24; 16], b"correct-horse-battery-staple");
        let b = PasswordVerifier::new([0x02; 32], [0x24; 16], b"another-long-passphrase");
        assert!(!a.verify(b"another-long-passphrase"));
        assert!(!b.verify(b"correct-horse-battery-staple"));
    }
}
```

  Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin ssh_password_tests` → compile error (`password_policy_check`, `PasswordVerifier` not found).

- [ ] **Step 2: Implement the password section.** Append to `src/kernel/ssh_auth_format.rs`:

```rust
// ── sshd password verifier (KEYS-8, 2026-09-29 [security-crypto-trust-15]) ──
//
// The console password used to live in kernel memory as plaintext (≤63
// bytes, no policy) and was copied into an un-zeroized stack buffer on every
// poll.  Now only HMAC-SHA256(boot-random key, domain ‖ salt ‖ password) is
// kept, key/salt/tag are zeroized on drop, and a minimum policy applies.
// NIST SP 800-63B-4 §3.1.1.2: single-factor passwords ≥ 15 characters.
// PBKDF2 is deliberately not used: the value is RAM-only (never persisted),
// and a ~1 s KDF per attempt on the single cooperative core would let any
// remote client stall every service (see owner decision in the KEYS plan).

use zeroize::Zeroize;

pub const PASSWORD_MIN_LEN: usize = 15;
pub const PASSWORD_MAX_LEN: usize = 64;
const PASSWORD_DOMAIN: &[u8] = b"nexusai.sshd.password.v1";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PasswordPolicyError {
    TooShort,
    TooLong,
    SingleRepeatedCharacter,
    ServiceUnavailable,
}

impl PasswordPolicyError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooShort => "too-short (minimum 15 characters, NIST SP 800-63B-4)",
            Self::TooLong => "too-long (maximum 64 bytes)",
            Self::SingleRepeatedCharacter => "single-repeated-character",
            Self::ServiceUnavailable => "sshd-not-initialised",
        }
    }
}

pub fn password_policy_check(password: &[u8]) -> Result<(), PasswordPolicyError> {
    if password.len() < PASSWORD_MIN_LEN {
        return Err(PasswordPolicyError::TooShort);
    }
    if password.len() > PASSWORD_MAX_LEN {
        return Err(PasswordPolicyError::TooLong);
    }
    if password.iter().all(|&b| b == password[0]) {
        return Err(PasswordPolicyError::SingleRepeatedCharacter);
    }
    Ok(())
}

#[derive(Clone)]
pub struct PasswordVerifier {
    key: [u8; 32],
    salt: [u8; 16],
    tag: [u8; 32],
}

impl PasswordVerifier {
    pub fn new(key: [u8; 32], salt: [u8; 16], password: &[u8]) -> Self {
        let tag = hmac_tag(&key, PASSWORD_DOMAIN, &[&salt, password]);
        Self { key, salt, tag }
    }

    pub fn verify(&self, attempt: &[u8]) -> bool {
        let mut candidate = hmac_tag(&self.key, PASSWORD_DOMAIN, &[&self.salt, attempt]);
        let ok = ct_eq_32(&candidate, &self.tag);
        candidate.zeroize();
        ok
    }
}

impl Drop for PasswordVerifier {
    fn drop(&mut self) {
        self.key.zeroize();
        self.salt.zeroize();
        self.tag.zeroize();
    }
}
```

- [ ] **Step 3: Wire it into `src/kernel/sshd.rs`.**
  - In `struct SshdState`, replace `password: [u8; 64],` and `password_len: usize,` with `password: Option<crate::kernel::ssh_auth_format::PasswordVerifier>,`.
  - Delete `fn constant_time_eq` (lines 208-219; its only caller is replaced below).
  - `password_auth_enabled`: `state.password.is_some() && !ssh::policy_snapshot().require_key`.
  - In `init()`, replace the two `addr_of_mut!((*state_ptr).password…)` writes with `core::ptr::addr_of_mut!((*state_ptr).password).write(None);`.
  - Replace `pub fn set_password(pw: &[u8]) -> bool { ... }` with:

```rust
/// Set (or with an empty slice, disable) the sshd console password.
/// KEYS-8 (2026-09-29): policy-checked, stored only as a keyed verifier.
pub fn set_password(pw: &[u8]) -> Result<(), crate::kernel::ssh_auth_format::PasswordPolicyError> {
    use crate::kernel::ssh_auth_format::{password_policy_check, PasswordPolicyError, PasswordVerifier};
    use zeroize::Zeroize;
    let Some(s) = sshd_opt() else {
        return Err(PasswordPolicyError::ServiceUnavailable);
    };
    if pw.is_empty() {
        s.password = None;
    } else {
        password_policy_check(pw)?;
        let mut key = [0u8; 32];
        let mut salt = [0u8; 16];
        crate::kernel::rng::getrandom(&mut key);
        crate::kernel::rng::getrandom(&mut salt);
        s.password = Some(PasswordVerifier::new(key, salt, pw));
        key.zeroize();
        salt.zeroize();
    }
    logging::log_security(
        0,
        "sshd",
        "password-update",
        "auth-policy",
        logging::LogOutcome::Success,
        if pw.is_empty() {
            "credential-disabled"
        } else {
            "credential-rotated"
        },
    );
    Ok(())
}
```

  - In `poll`, replace

```rust
        let allow_password = s.password_len > 0 && !policy.require_key;
        let allow_pubkey = ssh::transport_policy_ready();
        let password_len = s.password_len;
        let mut expected_password = [0u8; 64];
        if password_len > 0 {
            expected_password[..password_len].copy_from_slice(&s.password[..password_len]);
        }
```

    with

```rust
        let allow_password = s.password.is_some() && !policy.require_key;
        let allow_pubkey = ssh::transport_policy_ready();
        // KEYS-8: a clone of the keyed verifier (zeroized on drop) — the
        // plaintext password no longer exists anywhere to copy.
        let password_verifier = s.password.clone();
```

    and in the `PasswordAuth` arm replace

```rust
                        if constant_time_eq(
                            pw_attempt.as_bytes(),
                            &expected_password[..password_len],
                        ) {
```

    with

```rust
                        if password_verifier
                            .as_ref()
                            .map(|v| v.verify(pw_attempt.as_bytes()))
                            .unwrap_or(false)
                        {
```

- [ ] **Step 4: CLI.** In `src/kernel/cli.rs` (the `sub == b"password"` branch, ~`:46755`), replace the `pw == b"off"` / `set_password(pw)` arms with:

```rust
        } else if pw == b"off" {
            if kernel::sshd::set_password(&[]).is_ok() {
                uart.write_line("sshd: password auth disabled");
            } else {
                uart.write_line("sshd: failed to disable password auth");
            }
        } else {
            match kernel::sshd::set_password(pw) {
                Ok(()) => uart.write_line("sshd: password updated"),
                Err(e) => {
                    write_bytes(uart, b"sshd: password rejected: ");
                    uart.write_line(e.as_str());
                }
            }
        }
```

- [ ] **Step 5: Sunset server-initiated re-key (`// NexusAI patch:` hunks).**
  - `third_party/sunset/src/encrypt.rs`: in `struct KeyState` add after `pub seq_decrypt: Wrapping<u32>,`

```rust
    // NexusAI patch (2026-09-29 gap review [security-crypto-trust-15]):
    // packets carried under the current keys, per direction, so
    // Conn::progress can initiate a re-key long before the 32-bit
    // ChaCha20-Poly1305 sequence space (RFC 4344 §3.1: rekey at least every
    // 2^32 packets).  Reset by rekey_send / rekey_recv.
    sent_since_kex: u32,
    recv_since_kex: u32,
```

    initialise both to `0` in `new_cleartext`; in `rekey_send` add `self.sent_since_kex = 0; // NexusAI patch` and in `rekey_recv` add `self.recv_since_kex = 0; // NexusAI patch`; in `decrypt` add `self.recv_since_kex = self.recv_since_kex.saturating_add(1); // NexusAI patch` after `self.seq_decrypt += 1;`; in `encrypt` add `self.sent_since_kex = self.sent_since_kex.saturating_add(1); // NexusAI patch` after `self.seq_encrypt += 1;`; and add the method

```rust
    /// NexusAI patch: packets under the current keys (max of both directions).
    pub fn packets_since_kex(&self) -> u32 {
        core::cmp::max(self.sent_since_kex, self.recv_since_kex)
    }
```

    In its `#[cfg(test)] mod tests`, add:

```rust
    // NexusAI patch: re-key accounting.
    #[test]
    fn packets_since_kex_tracks_max_and_resets_on_rekey_send() {
        let mut ks = KeyState::new_cleartext();
        ks.sent_since_kex = 7;
        ks.recv_since_kex = 9;
        assert_eq!(ks.packets_since_kex(), 9);
        ks.rekey_send(KeysSend::new_cleartext(), false);
        assert_eq!(ks.sent_since_kex, 0);
        assert_eq!(ks.packets_since_kex(), 9);
    }
```

  - `third_party/sunset/src/traffic.rs`, in `impl TrafSend`, after `recv_seq`:

```rust
    /// NexusAI patch: see KeyState::packets_since_kex.
    pub fn packets_since_kex(&self) -> u32 {
        self.keys.packets_since_kex()
    }
```

  - `third_party/sunset/src/conn.rs`: replace the line `// TODO: if keys.seq > MAX_REKEY then we must rekey for security.` with

```rust
        // NexusAI patch (2026-09-29 gap review [security-crypto-trust-15]):
        // upstream left "TODO: if keys.seq > MAX_REKEY then we must rekey".
        // Initiate the re-key from our side once either direction has carried
        // REKEY_PACKET_LIMIT packets under the current keys.  Only from
        // Kex::Idle after the first kex (send_kexinit returns a bug error
        // otherwise); the remote's KEXINIT reply is handled by the existing
        // handle_kexinit path, which already serves client-initiated re-keys.
        if !self.is_first_kex()
            && matches!(self.kex, Kex::Idle)
            && s.packets_since_kex() >= REKEY_PACKET_LIMIT
        {
            self.kex.send_kexinit(&self.algo_conf, s)?;
        }
```

    and near the top of `conn.rs` (after the `use` block) add

```rust
// NexusAI patch: RFC 4344 §3.1 requires a re-key at least every 2^32
// packets; 2^28 keeps a 16x margin.  The test threshold lets QEMU prove the
// path (feature rekey-test-threshold, enabled only by the kernel's
// ssh-rekey-test feature).
#[cfg(not(feature = "rekey-test-threshold"))]
const REKEY_PACKET_LIMIT: u32 = 1 << 28;
#[cfg(feature = "rekey-test-threshold")]
const REKEY_PACKET_LIMIT: u32 = 64;
```

  - `third_party/sunset/Cargo.toml` `[features]`: add `rekey-test-threshold = []` with a comment line `# NexusAI patch: QEMU-only low re-key threshold`.
  - Root `Cargo.toml` `[features]`, after `host-unit-tests = []`:

```toml
# KEYS-8 (2026-09-29, [security-crypto-trust-15]): QEMU-only — makes sunset
# initiate an SSH re-key every 64 packets so `make test-ssh-rekey` can prove
# the server-initiated path.  NEVER in a board bundle or release image.
ssh-rekey-test = ["sunset/rekey-test-threshold"]
```

- [ ] **Step 6: Extend the QEMU e2e.** In `tools/keys_test_env/ssh_identity_e2e.sh`:
  - header comment: add lines `#   3. a re-key completes mid-session: client-initiated (mode client, RekeyLimit=2K) or server-initiated (mode server, DEV_FEATURE=ssh-rekey-test, 64-packet threshold);` and `#   4. the sshd password policy rejects short passwords (KEYS-8).`, and change the usage line to `[client|server]`.
  - replace `DEV_FEATURE_ARG=""` with

```bash
DEV_FEATURE_ARG=""
[ "$MODE" = "server" ] && DEV_FEATURE_ARG="DEV_FEATURE=ssh-rekey-test"
```

  - replace `printf 'sshd start\nsshd status\n' >&3` with

```bash
printf 'sshd start\nsshd status\nsshd password short-password\nsshd password correct-horse-battery-staple\nsshd password off\n' >&3
wait_for "sshd: password auth disabled" 30
```

  - after the `SSH_OPTS=(...)` array add `[ "$MODE" = "client" ] && SSH_OPTS+=(-o RekeyLimit=2K)`
  - before `if [ "$fail" -ne 0 ]; then` add

```bash
grep -q "sshd: password rejected: too-short" "$SERIAL" || { echo "FAIL: short password accepted"; fail=1; }
grep -q "sshd: password updated" "$SERIAL" || { echo "FAIL: policy-compliant password refused"; fail=1; }
NEWKEYS="$(grep -c "SSH2_MSG_NEWKEYS received" "$LOG_DIR/ssh-$MODE.err" || true)"
[ "$NEWKEYS" -ge 2 ] || { echo "FAIL: no re-key observed (NEWKEYS received x$NEWKEYS)"; fail=1; }
```

  In the `Makefile`: in `test-sshd`, change `sshd password secret` to `sshd password nexusai-bench-passphrase`; add after `test-ssh-identity`:

```make
.PHONY: test-ssh-rekey
test-ssh-rekey:
	# KEYS-8: server-initiated SSH re-key (sunset patch) with the QEMU-only
	# 64-packet threshold (DEV_FEATURE=ssh-rekey-test).
	@bash tools/keys_test_env/ssh_identity_e2e.sh server
```

- [ ] **Step 7: Verify.**
  `cargo test --test kernel_unit_tests --target aarch64-apple-darwin ssh_password_tests` → `3 passed`; `... ssh_auth_format_tests` → still `6 passed`.
  `cargo test -p sunset --target aarch64-apple-darwin --lib packets_since_kex` → `1 passed` (if the sunset dev-dependencies cannot be fetched offline, record that and rely on the QEMU check below).
  `cargo build --target aarch64-unknown-none` and `cargo build --target aarch64-unknown-none --features ssh-rekey-test` → OK.
  `make test-sshd` → PASS. `make test-ssh-identity` → PASS (client-initiated re-key: `NEWKEYS received` ≥ 2). `make test-ssh-rekey` → PASS (server-initiated; the client has no RekeyLimit).

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/ssh_auth_format.rs src/kernel/sshd.rs src/kernel/cli.rs third_party/sunset/src/encrypt.rs third_party/sunset/src/traffic.rs third_party/sunset/src/conn.rs third_party/sunset/Cargo.toml Cargo.toml Makefile tests/kernel_unit_tests.rs tools/keys_test_env/ssh_identity_e2e.sh
git commit -m "fix(ssh): keyed password verifier with policy; server-initiated re-key

The sshd password was kept in plaintext with no policy and copied to an
unzeroized stack buffer on every poll. It is now a zeroizing HMAC verifier
under a boot-random key with a 15-character minimum. The vendored sunset
initiates a re-key after 2^28 packets per direction (NexusAI patch), with a
QEMU-only threshold feature that proves the path.
Gap review security-crypto-trust-15.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-9: Detached-signature config verifier (C-SIGNEDCONF) + host signing tool

Foundation for [security-crypto-trust-v04] / APPX:security-crypto-trust-v03; consumed by KEYS-10, EGRESS, AGENT, CONSOLE, OTA.

**Files:**
- Create: `src/kernel/signed_conf_format.rs` (pure), `src/kernel/signed_conf.rs` (kernel), `tools/sign_config.py`, `tests/python/test_sign_config.py`
- Modify: `src/kernel/mod.rs` (add `pub mod signed_conf;` and `pub mod signed_conf_format;` alphabetically, after `pub mod session;`/before `pub mod ssh;`)
- Test: `tests/kernel_unit_tests.rs` (append module)

**Interfaces:**
- Produces: C-SIGNEDCONF exactly as in **Contracts**.
- Consumes: KEYS-6 `security::{find_role_key, KeyRole::signs_config_files, KeyAlgorithm}`; existing `fs::{stat_path, read_file_path, FsError::NotFound}`; `spin::Mutex` (dependency `spin` 0.9, feature `mutex`).

- [ ] **Step 1: Failing Rust tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
// ── signed_conf_format — KEYS-9 (2026-09-29, C-SIGNEDCONF) ───────────────────
#[allow(dead_code)]
#[path = "../src/kernel/signed_conf_format.rs"]
mod kernel_signed_conf_format;

mod signed_conf_format_tests {
    use super::kernel_signed_conf_format::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::vec::Vec;

    const PATH: &str = "/etc/agentic/server-pins.conf";
    const ROLE_PIN: u8 = 3; // KeyRole::PinManifestVerify
    const ROLE_CONFIG: u8 = 6; // KeyRole::ConfigVerify

    /// Produced by tools/sign_config.py (Python `cryptography` 46.0.5) with
    /// seed 0x44*32, counter 7, role 3, this PATH and body() — Ed25519 is
    /// deterministic, so the record is a fixed cross-language vector.
    const VECTOR_PUB_HEX: &str = "d759793bbc13a2819a827c76adb6fba8a49aee007f49f2d0992d99b825ad2c48";
    const VECTOR_RECORD_HEX: &str = "4e585343010300000700000000000000f96845ea9232f17a88d200dbbb26a8d0eaee560c68080b5be7f3ce9ed5218d65a522dc0f4c359e9fe74c9b0d3cd7b40908d109745370ad5698a0bd1121ea1e315900000000000000e17558bd57ad9d7836b0658f1b898f47e68e0203397768328c409ac02baccb74e3337d101f2e109c83b1446d8d193b6e9db39d359e04e1288ffe391b3367be07";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn body() -> Vec<u8> {
        let mut b = b"strict on\nexample.org 1 ".to_vec();
        b.extend_from_slice("ab".repeat(32).as_bytes());
        b.push(b'\n');
        b
    }

    fn sk() -> SigningKey {
        SigningKey::from_bytes(&[0x44u8; 32])
    }

    fn sign(body: &[u8], path: &str, role: u8, counter: u64) -> Vec<u8> {
        let prefix = build_signed_prefix(body, path, role, counter);
        let mut rec = prefix.to_vec();
        rec.extend_from_slice(&sk().sign(&prefix).to_bytes());
        rec
    }

    #[test]
    fn python_tool_vector_verifies() {
        let mut pk = [0u8; 32];
        pk.copy_from_slice(&unhex(VECTOR_PUB_HEX));
        let vk = ed25519_dalek::VerifyingKey::from_bytes(&pk).unwrap();
        assert_eq!(vk, sk().verifying_key());
        let rec = unhex(VECTOR_RECORD_HEX);
        assert_eq!(rec.len(), SIG_RECORD_BYTES);
        assert_eq!(rec, sign(&body(), PATH, ROLE_PIN, 7), "Rust and Python encoders agree");
        let ok = verify_detached(&body(), &rec, PATH, ROLE_PIN, None, &vk).expect("verifies");
        assert_eq!(ok.counter, 7);
    }

    #[test]
    fn path_binding_rejects_transplant() {
        let rec = sign(&body(), PATH, ROLE_PIN, 7);
        assert_eq!(
            verify_detached(&body(), &rec, "/etc/zt_cert_scopes.bin", ROLE_PIN, None, &sk().verifying_key()).err(),
            Some(SignedConfError::PathMismatch)
        );
    }

    #[test]
    fn role_tag_mismatch_rejected() {
        let rec = sign(&body(), PATH, ROLE_CONFIG, 7);
        assert_eq!(
            verify_detached(&body(), &rec, PATH, ROLE_PIN, None, &sk().verifying_key()).err(),
            Some(SignedConfError::RoleMismatch)
        );
    }

    #[test]
    fn tampered_body_rejected() {
        let rec = sign(&body(), PATH, ROLE_PIN, 7);
        let mut evil = body();
        evil[7] = b'f'; // "strict of..." — any byte change
        assert_eq!(
            verify_detached(&evil, &rec, PATH, ROLE_PIN, None, &sk().verifying_key()).err(),
            Some(SignedConfError::BodyMismatch)
        );
    }

    #[test]
    fn forged_signature_rejected() {
        let mut rec = sign(&body(), PATH, ROLE_PIN, 7);
        rec[SIG_RECORD_BYTES - 1] ^= 0x01;
        assert_eq!(
            verify_detached(&body(), &rec, PATH, ROLE_PIN, None, &sk().verifying_key()).err(),
            Some(SignedConfError::InvalidSignature)
        );
        let other = SigningKey::from_bytes(&[0x45u8; 32]).verifying_key();
        assert_eq!(
            verify_detached(&body(), &sign(&body(), PATH, ROLE_PIN, 7), PATH, ROLE_PIN, None, &other).err(),
            Some(SignedConfError::InvalidSignature)
        );
    }

    #[test]
    fn lower_counter_rejected() {
        let rec = sign(&body(), PATH, ROLE_PIN, 5);
        let floor = Some((6u64, sha256(&body())));
        assert_eq!(
            verify_detached(&body(), &rec, PATH, ROLE_PIN, floor, &sk().verifying_key()).err(),
            Some(SignedConfError::Rollback)
        );
    }

    #[test]
    fn equal_counter_different_body_rejected() {
        let rec = sign(b"strict on\n", PATH, ROLE_PIN, 6);
        let floor = Some((6u64, sha256(&body())));
        assert_eq!(
            verify_detached(b"strict on\n", &rec, PATH, ROLE_PIN, floor, &sk().verifying_key()).err(),
            Some(SignedConfError::Rollback)
        );
    }

    #[test]
    fn equal_counter_same_body_is_an_idempotent_reload() {
        let rec = sign(&body(), PATH, ROLE_PIN, 6);
        let floor = Some((6u64, sha256(&body())));
        assert!(verify_detached(&body(), &rec, PATH, ROLE_PIN, floor, &sk().verifying_key()).is_ok());
    }

    #[test]
    fn structural_errors() {
        let rec = sign(&body(), PATH, ROLE_PIN, 7);
        let vk = sk().verifying_key();
        assert_eq!(verify_detached(&body(), &rec[..151], PATH, ROLE_PIN, None, &vk).err(), Some(SignedConfError::Truncated));
        let mut m = rec.clone();
        m[0] = b'X';
        assert_eq!(verify_detached(&body(), &m, PATH, ROLE_PIN, None, &vk).err(), Some(SignedConfError::BadMagic));
        let mut v = rec.clone();
        v[4] = 2;
        assert_eq!(verify_detached(&body(), &v, PATH, ROLE_PIN, None, &vk).err(), Some(SignedConfError::UnsupportedVersion));
        let mut r = rec.clone();
        r[6] = 1;
        assert_eq!(verify_detached(&body(), &r, PATH, ROLE_PIN, None, &vk).err(), Some(SignedConfError::Malformed));
    }
}
```

  Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin signed_conf_format_tests` → compile error (module file missing).

- [ ] **Step 2: Create `src/kernel/signed_conf_format.rs`:**

```rust
//! NXSC detached-signature records for security-relevant configuration files
//! (pure half of contract C-SIGNEDCONF; kernel loader: signed_conf.rs; host
//! signer: tools/sign_config.py).
//!
//! KEYS-9 (2026-09-29 gap review [security-crypto-trust-v04], appendix
//! security-crypto-trust-v03): `/etc/agentic/server-pins.conf` (outbound TLS
//! pins + `strict on|off`) and `/etc/agentic/hipaa-mode-override` were parsed
//! as unsigned plaintext from a filesystem that SFTP and Python can write,
//! while the inbound pin manifests next to them were Ed25519-signed.  A
//! detached `<path>.sig` keeps the files human-readable and binds a signature
//! to (role, device path, counter, body).
//!
//! Record (little-endian, 152 bytes):
//!   0  magic "NXSC" | 4 version = 1 | 5 role tag (KeyRole as u8) | 6..8 zero
//!   8  counter u64 (anti-rollback; per-boot floor in signed_conf.rs)
//!   16 SHA-256(device path)   — a signature cannot be moved to another file
//!   48 SHA-256(body) | 80 body length u32 | 84..88 zero
//!   88 Ed25519 signature over bytes 0..88
//! Controls: IEC 81001-5-1 §5.4.5, SOC 2 CC8.1, ISO 27001 A.8.9.

#![allow(dead_code)]

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

pub const SIG_MAGIC: [u8; 4] = *b"NXSC";
pub const SIG_VERSION: u8 = 1;
pub const SIGNED_PREFIX_BYTES: usize = 88;
pub const SIG_RECORD_BYTES: usize = SIGNED_PREFIX_BYTES + 64;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SignedConfError {
    Missing,
    SigMissing,
    TooLarge,
    Io,
    Truncated,
    BadMagic,
    UnsupportedVersion,
    Malformed,
    RoleMismatch,
    PathMismatch,
    BodyMismatch,
    Rollback,
    InvalidSignature,
    KeyUnprovisioned,
    RoleNotAllowed,
}

impl SignedConfError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "file-missing",
            Self::SigMissing => "signature-missing",
            Self::TooLarge => "too-large",
            Self::Io => "io-error",
            Self::Truncated => "signature-truncated",
            Self::BadMagic => "bad-magic",
            Self::UnsupportedVersion => "unsupported-version",
            Self::Malformed => "malformed",
            Self::RoleMismatch => "role-mismatch",
            Self::PathMismatch => "path-mismatch",
            Self::BodyMismatch => "body-mismatch",
            Self::Rollback => "rollback",
            Self::InvalidSignature => "invalid-signature",
            Self::KeyUnprovisioned => "verify-key-unprovisioned",
            Self::RoleNotAllowed => "role-not-allowed",
        }
    }
}

/// What a verified record established (fed back as the next floor).
#[derive(Copy, Clone, Debug)]
pub struct Accepted {
    pub counter: u64,
    pub body_hash: [u8; 32],
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn build_signed_prefix(
    body: &[u8],
    device_path: &str,
    role_tag: u8,
    counter: u64,
) -> [u8; SIGNED_PREFIX_BYTES] {
    let mut p = [0u8; SIGNED_PREFIX_BYTES];
    p[0..4].copy_from_slice(&SIG_MAGIC);
    p[4] = SIG_VERSION;
    p[5] = role_tag;
    p[8..16].copy_from_slice(&counter.to_le_bytes());
    p[16..48].copy_from_slice(&sha256(device_path.as_bytes()));
    p[48..80].copy_from_slice(&sha256(body));
    p[80..84].copy_from_slice(&(body.len() as u32).to_le_bytes());
    p
}

/// Verify `sig` (the whole `.sig` file) for `body` read from `device_path`.
/// `floor` = (counter, body hash) accepted earlier this boot for this path:
/// a lower counter, or the same counter over a different body, is Rollback.
pub fn verify_detached(
    body: &[u8],
    sig: &[u8],
    device_path: &str,
    role_tag: u8,
    floor: Option<(u64, [u8; 32])>,
    vk: &VerifyingKey,
) -> Result<Accepted, SignedConfError> {
    if sig.len() != SIG_RECORD_BYTES {
        return Err(SignedConfError::Truncated);
    }
    if sig[0..4] != SIG_MAGIC[..] {
        return Err(SignedConfError::BadMagic);
    }
    if sig[4] != SIG_VERSION {
        return Err(SignedConfError::UnsupportedVersion);
    }
    if sig[6] != 0 || sig[7] != 0 || sig[84..88] != [0u8; 4][..] {
        return Err(SignedConfError::Malformed);
    }
    if sig[5] != role_tag {
        return Err(SignedConfError::RoleMismatch);
    }
    if sig[16..48] != sha256(device_path.as_bytes())[..] {
        return Err(SignedConfError::PathMismatch);
    }
    let body_hash = sha256(body);
    let body_len = u32::from_le_bytes([sig[80], sig[81], sig[82], sig[83]]) as usize;
    if body_len != body.len() || sig[48..80] != body_hash[..] {
        return Err(SignedConfError::BodyMismatch);
    }
    let mut sig_bytes = [0u8; 64];
    sig_bytes.copy_from_slice(&sig[SIGNED_PREFIX_BYTES..SIG_RECORD_BYTES]);
    if vk
        .verify_strict(&sig[..SIGNED_PREFIX_BYTES], &Signature::from_bytes(&sig_bytes))
        .is_err()
    {
        return Err(SignedConfError::InvalidSignature);
    }
    let mut counter_bytes = [0u8; 8];
    counter_bytes.copy_from_slice(&sig[8..16]);
    let counter = u64::from_le_bytes(counter_bytes);
    if let Some((floor_counter, floor_hash)) = floor {
        if counter < floor_counter || (counter == floor_counter && body_hash != floor_hash) {
            return Err(SignedConfError::Rollback);
        }
    }
    Ok(Accepted { counter, body_hash })
}
```

- [ ] **Step 3: Create `src/kernel/signed_conf.rs`:**

```rust
//! Kernel loader for signed configuration files — contract C-SIGNEDCONF.
//!
//! `load_verified(path, role)` returns the body of `path` only when
//! `<path>.sig` is a valid NXSC record (signed_conf_format.rs) for that path,
//! signed by the Ed25519 key in `role`'s trusted-key slot
//! (PinManifestVerify 0xD605 or ConfigVerify 0xD607, KEYS-6).
//! Anti-rollback floors live in RAM for this boot only; persisting them needs
//! the hardware monotonic counter (ROT workstream) — until then an attacker
//! who can write the filesystem can replay an OLDER validly-signed file
//! across a reboot, but can never forge or transplant one.
//! KEYS-9, 2026-09-29 gap review [security-crypto-trust-v04].

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::security::{self, KeyAlgorithm, KeyRole};
use crate::kernel::signed_conf_format::{self as fmt, SignedConfError, SIG_RECORD_BYTES};

/// Upper bound on a signed config body (pin files, scope tables, agent.conf).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
const SIG_SUFFIX: &str = ".sig";
const FLOOR_SLOTS: usize = 16;

#[derive(Copy, Clone)]
struct Floor {
    used: bool,
    path_hash: [u8; 32],
    counter: u64,
    body_hash: [u8; 32],
}

impl Floor {
    const EMPTY: Floor = Floor { used: false, path_hash: [0; 32], counter: 0, body_hash: [0; 32] };
}

static FLOORS: spin::Mutex<[Floor; FLOOR_SLOTS]> = spin::Mutex::new([Floor::EMPTY; FLOOR_SLOTS]);

fn floor_for(path_hash: &[u8; 32]) -> Option<(u64, [u8; 32])> {
    FLOORS
        .lock()
        .iter()
        .find(|f| f.used && f.path_hash == *path_hash)
        .map(|f| (f.counter, f.body_hash))
}

fn record_floor(path_hash: [u8; 32], accepted: fmt::Accepted) {
    let mut floors = FLOORS.lock();
    if let Some(f) = floors.iter_mut().find(|f| f.used && f.path_hash == path_hash) {
        f.counter = accepted.counter;
        f.body_hash = accepted.body_hash;
        return;
    }
    if let Some(f) = floors.iter_mut().find(|f| !f.used) {
        *f = Floor { used: true, path_hash, counter: accepted.counter, body_hash: accepted.body_hash };
    }
    // Table full (more than 16 distinct signed files): the floor is simply
    // not tracked for this path — verification itself still happened.
}

fn read_whole(path: &str, cap: usize) -> Result<Vec<u8>, SignedConfError> {
    let size = match crate::kernel::fs::stat_path(path) {
        Ok((_, size)) => size as usize,
        Err(crate::kernel::fs::FsError::NotFound) => return Err(SignedConfError::Missing),
        Err(_) => return Err(SignedConfError::Io),
    };
    if size > cap {
        return Err(SignedConfError::TooLarge);
    }
    let mut buf = alloc::vec![0u8; size];
    let n = crate::kernel::fs::read_file_path(path, &mut buf).map_err(|_| SignedConfError::Io)?;
    buf.truncate(n);
    Ok(buf)
}

/// Body of `path`, verified against `<path>.sig` and `role`'s key.
pub fn load_verified(path: &str, role: KeyRole) -> Result<Vec<u8>, SignedConfError> {
    if !role.signs_config_files() {
        return Err(SignedConfError::RoleNotAllowed);
    }
    let body = read_whole(path, MAX_BODY_BYTES)?;
    let mut sig_path = String::from(path);
    sig_path.push_str(SIG_SUFFIX);
    let sig = match read_whole(&sig_path, SIG_RECORD_BYTES + 1) {
        Ok(sig) => sig,
        Err(SignedConfError::Missing) => return Err(SignedConfError::SigMissing),
        Err(e) => return Err(e),
    };
    let key = security::find_role_key(role, KeyAlgorithm::Ed25519)
        .ok_or(SignedConfError::KeyUnprovisioned)?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&key.material)
        .map_err(|_| SignedConfError::KeyUnprovisioned)?;
    let path_hash = fmt::sha256(path.as_bytes());
    let accepted = fmt::verify_detached(&body, &sig, path, role as u8, floor_for(&path_hash), &vk)?;
    record_floor(path_hash, accepted);
    Ok(body)
}

/// DEV/BENCH builds only (feature `dev-config-overrides`): read a policy file
/// that has no signature.  Callers audit the use.
#[cfg(feature = "dev-config-overrides")]
pub fn load_unverified_dev(path: &str) -> Result<Vec<u8>, SignedConfError> {
    read_whole(path, MAX_BODY_BYTES)
}
```

  Register both modules in `src/kernel/mod.rs`. (`dev-config-overrides` is declared in KEYS-10; the `#[cfg]` item is simply absent until then.)

- [ ] **Step 4: Run Rust tests — expect PASS.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin signed_conf_format_tests` → `9 passed`. `cargo build --target aarch64-unknown-none` → OK.

- [ ] **Step 5: Failing Python test.** Create `tests/python/test_sign_config.py`:

```python
#!/usr/bin/env python3
"""Tests for tools/sign_config.py (KEYS-9, 2026-09-29, C-SIGNEDCONF).

The fixed vector below is ALSO asserted by the Rust host test
`signed_conf_format_tests::python_tool_vector_verifies`, so the Python signer
and the kernel verifier cannot drift apart silently.
"""

from __future__ import annotations

import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))
import sign_config  # noqa: E402

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey  # noqa: E402

VECTOR_RECORD_HEX = (
    "4e585343010300000700000000000000f96845ea9232f17a88d200dbbb26a8d0eaee560c68080b5be7f3ce9ed5218d"
    "65a522dc0f4c359e9fe74c9b0d3cd7b40908d109745370ad5698a0bd1121ea1e315900000000000000e17558bd57ad"
    "9d7836b0658f1b898f47e68e0203397768328c409ac02baccb74e3337d101f2e109c83b1446d8d193b6e9db39d359e"
    "04e1288ffe391b3367be07"
)
BODY = b"strict on\nexample.org 1 " + b"ab" * 32 + b"\n"
PATH = "/etc/agentic/server-pins.conf"


class SignConfigTests(unittest.TestCase):
    def test_fixed_vector(self) -> None:
        key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
        record = sign_config.sign_detached(BODY, PATH, sign_config.ROLE_TAGS["pin-manifest"], 7, key)
        self.assertEqual(record.hex(), VECTOR_RECORD_HEX)
        self.assertEqual(
            sign_config.verify_detached(BODY, record, PATH, 3, key.public_key()), 7
        )

    def test_transplant_and_tamper_rejected(self) -> None:
        key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
        record = sign_config.sign_detached(BODY, PATH, 3, 7, key)
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY, record, "/etc/zt_cert_scopes.bin", 3, key.public_key())
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY + b"x", record, PATH, 3, key.public_key())
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY, record, PATH, 6, key.public_key())

    def test_cli_keygen_sign_verify(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            key_path = tmp_path / "k.pem"
            conf = tmp_path / "server-pins.conf"
            conf.write_bytes(BODY)
            tool = [sys.executable, str(REPO_ROOT / "tools" / "sign_config.py")]
            subprocess.run(tool + ["keygen", "--out", str(key_path)], check=True)
            self.assertEqual(key_path.stat().st_mode & 0o777, 0o600)
            pub = subprocess.run(
                tool + ["pubkey-hex", "--key", str(key_path)],
                check=True, capture_output=True, text=True,
            ).stdout.strip()
            self.assertEqual(len(pub), 64)
            subprocess.run(
                tool + ["sign", "--key", str(key_path), "--file", str(conf),
                        "--device-path", PATH, "--role", "pin-manifest", "--counter", "9"],
                check=True,
            )
            res = subprocess.run(
                tool + ["verify", "--pubkey-hex", pub, "--file", str(conf),
                        "--device-path", PATH, "--role", "pin-manifest"],
                capture_output=True, text=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn("counter=9", res.stdout)


if __name__ == "__main__":
    unittest.main()
```

  Run `python3 tests/python/test_sign_config.py` → `ModuleNotFoundError: No module named 'sign_config'`.

- [ ] **Step 6: Create `tools/sign_config.py`:**

```python
#!/usr/bin/env python3
"""Sign NexusAI security-configuration files with detached NXSC records.

KEYS-9 (2026-09-29 gap review [security-crypto-trust-v04]): the kernel only
applies /etc/agentic/server-pins.conf and /etc/zt_cert_scopes.bin when a
valid `<file>.sig` exists (src/kernel/signed_conf.rs).  The record format
mirrors src/kernel/signed_conf_format.rs exactly:

  0  "NXSC" | 4 version=1 | 5 role tag | 6..8 zero | 8 counter u64 LE
  16 SHA-256(device path) | 48 SHA-256(body) | 80 body_len u32 LE | 84..88 zero
  88 Ed25519 signature over bytes 0..88                      (152 bytes)

Roles: pin-manifest (tag 3, device slot 0xD605, NEXUSAI_PIN_VERIFY_PUBKEY)
       config       (tag 6, device slot 0xD607, NEXUSAI_CONF_VERIFY_PUBKEY)

  sign_config.py keygen --out KEY.pem
  sign_config.py pubkey-hex (--key KEY.pem | --openssh id_ed25519.pub)
  sign_config.py sign --key KEY.pem --file LOCAL --device-path /etc/... --role pin-manifest [--counter N]
  sign_config.py verify --pubkey-hex HEX --file LOCAL --device-path /etc/... --role pin-manifest

The counter defaults to the current Unix time, so successive signings
increase without keeping state.  Keep signing keys offline; never commit them.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import os
import pathlib
import struct
import sys
import time

MAGIC = b"NXSC"
VERSION = 1
PREFIX_BYTES = 88
RECORD_BYTES = 152
ROLE_TAGS = {"pin-manifest": 3, "config": 6}


def _crypto():
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import (
            Ed25519PrivateKey,
            Ed25519PublicKey,
        )
    except ImportError as exc:  # pragma: no cover - environment problem
        raise SystemExit(
            "sign_config: the 'cryptography' package is required "
            "(.venv/bin/pip install cryptography)"
        ) from exc
    return serialization, Ed25519PrivateKey, Ed25519PublicKey


def build_prefix(body: bytes, device_path: str, role_tag: int, counter: int) -> bytes:
    prefix = (
        MAGIC
        + bytes([VERSION, role_tag, 0, 0])
        + struct.pack("<Q", counter)
        + hashlib.sha256(device_path.encode()).digest()
        + hashlib.sha256(body).digest()
        + struct.pack("<I", len(body))
        + b"\0" * 4
    )
    assert len(prefix) == PREFIX_BYTES
    return prefix


def sign_detached(body: bytes, device_path: str, role_tag: int, counter: int, private_key) -> bytes:
    prefix = build_prefix(body, device_path, role_tag, counter)
    return prefix + private_key.sign(prefix)


def verify_detached(body: bytes, record: bytes, device_path: str, role_tag: int, public_key) -> int:
    """Return the counter; raise ValueError on any mismatch."""
    if len(record) != RECORD_BYTES:
        raise ValueError("record must be 152 bytes")
    counter = struct.unpack_from("<Q", record, 8)[0]
    if record[:PREFIX_BYTES] != build_prefix(body, device_path, role_tag, counter):
        raise ValueError("record does not match this path / role / body")
    try:
        public_key.verify(record[PREFIX_BYTES:], record[:PREFIX_BYTES])
    except Exception as exc:  # cryptography.exceptions.InvalidSignature
        raise ValueError("invalid signature") from exc
    return counter


def load_private_key(path: pathlib.Path):
    serialization, Ed25519PrivateKey, _ = _crypto()
    key = serialization.load_pem_private_key(path.read_bytes(), password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise SystemExit("sign_config: the signing key must be Ed25519")
    return key


def pubkey_hex_from_private(key) -> str:
    serialization, _, _ = _crypto()
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def pubkey_hex_from_openssh(path: pathlib.Path) -> str:
    blob = base64.b64decode(path.read_text().split()[1])
    if not blob.startswith(b"\x00\x00\x00\x0bssh-ed25519"):
        raise SystemExit("sign_config: not an ssh-ed25519 public key")
    return blob[-32:].hex()


def _cmd_keygen(args) -> int:
    serialization, Ed25519PrivateKey, _ = _crypto()
    out = pathlib.Path(args.out)
    if out.exists():
        raise SystemExit(f"sign_config: refusing to overwrite {out}")
    out.parent.mkdir(parents=True, exist_ok=True)
    pem = Ed25519PrivateKey.generate().private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as fh:
        fh.write(pem)
    print(f"sign_config: wrote {out} (mode 0600)")
    return 0


def _cmd_pubkey_hex(args) -> int:
    if args.key:
        print(pubkey_hex_from_private(load_private_key(pathlib.Path(args.key))))
    else:
        print(pubkey_hex_from_openssh(pathlib.Path(args.openssh)))
    return 0


def _cmd_sign(args) -> int:
    key = load_private_key(pathlib.Path(args.key))
    conf = pathlib.Path(args.file)
    counter = args.counter if args.counter is not None else int(time.time())
    record = sign_detached(conf.read_bytes(), args.device_path, ROLE_TAGS[args.role], counter, key)
    sig_path = pathlib.Path(str(conf) + ".sig")
    sig_path.write_bytes(record)
    print(f"sign_config: wrote {sig_path} role={args.role} counter={counter}")
    return 0


def _cmd_verify(args) -> int:
    _, _, Ed25519PublicKey = _crypto()
    public_key = Ed25519PublicKey.from_public_bytes(bytes.fromhex(args.pubkey_hex))
    conf = pathlib.Path(args.file)
    record = pathlib.Path(str(conf) + ".sig").read_bytes()
    try:
        counter = verify_detached(conf.read_bytes(), record, args.device_path, ROLE_TAGS[args.role], public_key)
    except ValueError as exc:
        print(f"sign_config: FAIL {exc}", file=sys.stderr)
        return 1
    print(f"sign_config: OK counter={counter}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("keygen")
    p.add_argument("--out", required=True)
    p.set_defaults(func=_cmd_keygen)
    p = sub.add_parser("pubkey-hex")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--key")
    g.add_argument("--openssh")
    p.set_defaults(func=_cmd_pubkey_hex)
    for name, func in (("sign", _cmd_sign), ("verify", _cmd_verify)):
        p = sub.add_parser(name)
        if name == "sign":
            p.add_argument("--key", required=True)
            p.add_argument("--counter", type=int, default=None)
        else:
            p.add_argument("--pubkey-hex", required=True)
        p.add_argument("--file", required=True)
        p.add_argument("--device-path", required=True)
        p.add_argument("--role", choices=sorted(ROLE_TAGS), required=True)
        p.set_defaults(func=func)
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
```

- [ ] **Step 7: Run — expect PASS.** `python3 tests/python/test_sign_config.py` → `Ran 3 tests ... OK`. `cargo test --test kernel_unit_tests --target aarch64-apple-darwin signed_conf_format_tests` → `9 passed`.

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/signed_conf_format.rs src/kernel/signed_conf.rs src/kernel/mod.rs tests/kernel_unit_tests.rs tools/sign_config.py tests/python/test_sign_config.py
git commit -m "feat(security): detached-signature verifier for security config (C-SIGNEDCONF)

NXSC records bind an Ed25519 signature to role, device path, counter and body
hash; the kernel loader verifies against the PinManifestVerify or
ConfigVerify slot with per-boot anti-rollback floors. tools/sign_config.py
signs, and a shared fixed vector keeps the Python signer and Rust verifier in
lockstep. Gap review security-crypto-trust-v04.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-10: Signed server pins and cert scopes; HIPAA override compiled out of non-dev builds

Closes [security-crypto-trust-v04], APPX:audit-logging-observability-v01, APPX:security-crypto-trust-v03.

**Files:**
- Modify: `Cargo.toml` (`[features]`: `dev-config-overrides`)
- Modify: `src/kernel/server_pin.rs:412-436` (outcome/report types), `:458-470` (strict off), `:533-574` (`apply_pin_file`), `:576-600` (`load_pin_file_from_fs`)
- Modify: `src/kernel/session.rs:237-320` (save/load)
- Modify: `src/kernel/security_config.rs:309-360` (override)
- Modify: `src/main.rs:2796-2860` (scope/override/pin boot lines)
- Modify: `tools/audit_run_llm_azure.py`, `tools/stage_llm_remote_assets.py`, `tools/medical_test_env/provision.py`
- Create: `tools/keys_test_env/signed_config_e2e.sh`; Modify: `Makefile` (new target)
- Modify: `HANDBOOK.md:834-835`, `:1000-1004`; `docs/security/AUDIT_TOOLING.md:154-157`
- Test: `tests/python/test_audit_run_llm_azure.py` (new test), QEMU script

**Interfaces:**
- Consumes: KEYS-9 `signed_conf::{load_verified, load_unverified_dev}`, `signed_conf_format::SignedConfError`; KEYS-6 `KeyRole::PinManifestVerify`; KEYS-4 `DEV_FEATURE`.
- Produces: `server_pin::PinFileRejection { Signature(SignedConfError), NotUtf8 }` + `as_str()`; `load_pin_file_from_fs() -> Result<PinFileLoadReport, PinFileRejection>`; `PinFileLineOutcome::StrictOffRefused`; `PinFileLoadReport.strict_refused: u32`; `security_config::HipaaOverride { Absent, Malformed, IgnoredNotDevBuild(bool), Applied(bool) }`, `apply_hipaa_mode_override_from_fs() -> HipaaOverride`; Cargo feature `dev-config-overrides`.

- [ ] **Step 1: Failing QEMU test.** Create `tools/keys_test_env/signed_config_e2e.sh`:

```bash
#!/usr/bin/env bash
# QEMU e2e for signed security config (KEYS-10, 2026-09-29 gap review
# [security-crypto-trust-v04], appendix audit-logging-observability-v01 and
# security-crypto-trust-v03).  One default (non-dev) build, three FS images:
#   A unsigned server-pins.conf with "strict off" + an unsigned
#     hipaa-mode-override=off   → both ignored, strict pinning stays on
#   B server-pins.conf signed by the pin-manifest key, still containing
#     "strict off"               → pin installed, strict-off refused (HIPAA)
#   C zt_cert_scopes.bin with the server-pins .sig transplanted onto it
#                                → rejected (path binding)
set -euo pipefail
cd "$(dirname "$0")/../.."
STATE_DIR=".state/keys_test_env/signed_config"
LOG_DIR="$STATE_DIR/logs"
mkdir -p "$LOG_DIR"
PYTHON=python3
[ -x .venv/bin/python3 ] && PYTHON=.venv/bin/python3
KERNEL_PROFILE="${KERNEL_PROFILE:-debug}"
KERNEL_ELF="target/aarch64-unknown-none/$KERNEL_PROFILE/nexusai"
QEMU_CPU="${QEMU_CPU:--cpu cortex-a72}"
FS_KEY_SEED=".state/fs_key_seed.bin"
[ -f "$FS_KEY_SEED" ] || "$PYTHON" -c "import os; open('$FS_KEY_SEED','wb').write(os.urandom(32))"
SIGNING_KEY="$STATE_DIR/pin_signing.pem"
[ -f "$SIGNING_KEY" ] || "$PYTHON" tools/sign_config.py keygen --out "$SIGNING_KEY"
PIN_PUB="$("$PYTHON" tools/sign_config.py pubkey-hex --key "$SIGNING_KEY")"
PIN_LINE="example.org 1 $(printf 'ab%.0s' $(seq 1 32))"

echo "signed_config_e2e: building (pin verify key baked in, no dev features)"
NEXUSAI_FS_KEY_SEED_PATH="$FS_KEY_SEED" \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_PIN_VERIFY_PUBKEY="$PIN_PUB" \
    make build DISPLAY_FEATURES=display-virtio-gpu >"$LOG_DIR/build.log" 2>&1

stage() { # $1 source dir, $2 image
    "$PYTHON" tools/stage_nexusai_fs_image.py --image "$2" --image-size 64M \
        --source-dir "$1" --guest-dir / --fs-encryption true \
        --fs-key-persistence-strategy provisioned-hmac --fs-key-seed "$FS_KEY_SEED" >/dev/null
}
boot() { # $1 image, $2 serial log
    : >"$2"
    qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
        -device virtio-gpu-pci \
        -drive if=none,file="$1",format=raw,id=vdisk0 -device virtio-blk-pci,drive=vdisk0 \
        -serial "file:$2" -kernel "$KERNEL_ELF" >"$LOG_DIR/qemu.log" 2>&1 &
    local pid=$! waited=0
    while ! grep -q "NexusAI OS: uart cli ready" "$2" 2>/dev/null; do
        if ! kill -0 "$pid" 2>/dev/null || [ "$waited" -ge 240 ]; then
            kill "$pid" 2>/dev/null || true
            echo "signed_config_e2e: boot failed (see $2)" >&2
            return 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
fail=0
expect() { # $1 log, $2 pattern, $3 message
    grep -q "$2" "$1" || { echo "FAIL: $3 (pattern '$2' not in $1)"; fail=1; }
}

A="$STATE_DIR/scenario_a"; rm -rf "$A"; mkdir -p "$A/etc/agentic"
printf 'strict off\n%s\n' "$PIN_LINE" >"$A/etc/agentic/server-pins.conf"
printf 'hipaa_mode=off\n' >"$A/etc/agentic/hipaa-mode-override"
stage "$A" "$STATE_DIR/a.img"; boot "$STATE_DIR/a.img" "$LOG_DIR/serial-a.log"
expect "$LOG_DIR/serial-a.log" "server-pins: REJECTED signature-missing" "unsigned pin file applied"
expect "$LOG_DIR/serial-a.log" "hipaa-mode override IGNORED: build lacks dev-config-overrides" "override applied on a non-dev build"
expect "$LOG_DIR/serial-a.log" "server-pin strict mode enabled (HIPAA)" "strict pinning not on"

B="$STATE_DIR/scenario_b"; rm -rf "$B"; mkdir -p "$B/etc/agentic"
printf 'strict off\n%s\n' "$PIN_LINE" >"$B/etc/agentic/server-pins.conf"
"$PYTHON" tools/sign_config.py sign --key "$SIGNING_KEY" --file "$B/etc/agentic/server-pins.conf" \
    --device-path /etc/agentic/server-pins.conf --role pin-manifest >/dev/null
stage "$B" "$STATE_DIR/b.img"; boot "$STATE_DIR/b.img" "$LOG_DIR/serial-b.log"
expect "$LOG_DIR/serial-b.log" "server-pins: applied installed=1" "signed pin not installed"
expect "$LOG_DIR/serial-b.log" "server-pins: strict-off directive refused (hipaa_mode on)" "strict off honoured in HIPAA mode"
expect "$LOG_DIR/serial-b.log" "server-pin strict mode enabled (HIPAA)" "strict pinning not on"

C="$STATE_DIR/scenario_c"; rm -rf "$C"; mkdir -p "$C/etc"
"$PYTHON" -c "import sys; sys.stdout.buffer.write(bytes([0x5A])*32 + (0x50000).to_bytes(8,'big'))" >"$C/etc/zt_cert_scopes.bin"
cp "$B/etc/agentic/server-pins.conf.sig" "$C/etc/zt_cert_scopes.bin.sig"
stage "$C" "$STATE_DIR/c.img"; boot "$STATE_DIR/c.img" "$LOG_DIR/serial-c.log"
expect "$LOG_DIR/serial-c.log" "zt-scopes: REJECTED path-mismatch" "transplanted signature accepted"

if [ "$fail" -ne 0 ]; then
    echo "signed_config_e2e: FAIL (logs in $LOG_DIR)"
    exit 1
fi
echo "signed_config_e2e: PASS"
```

  In the `Makefile`, after `test-ssh-rekey`:

```make
.PHONY: test-signed-config
test-signed-config:
	# KEYS-10 (2026-09-29, [security-crypto-trust-v04]): unsigned policy files
	# ignored, signed ones applied, strict-off refused in HIPAA mode, signature
	# transplant rejected — three boots of one non-dev build.
	@bash tools/keys_test_env/signed_config_e2e.sh
```

  Run `make test-signed-config` → **FAIL** at scenario A (the current kernel applies the unsigned file: no `server-pins: REJECTED` line, and it prints `nexusai: hipaa-mode override applied (=off, dev/bench)`).

- [ ] **Step 2: Declare the feature.** In `Cargo.toml` `[features]`, after the `ssh-rekey-test` entry:

```toml
# KEYS-10 (2026-09-29 gap review [security-crypto-trust-v04], appendix
# audit-logging-observability-v01): DEV/BENCH ONLY.  Accepts UNSIGNED
# /etc/agentic/server-pins.conf and /etc/zt_cert_scopes.bin, and applies
# /etc/agentic/hipaa-mode-override.  Without it (every board bundle and
# release image) unsigned policy files are ignored and the override is
# refused and audited.  Never add to a bundle.  HIPAA §164.312(b), SOC 2 CC8.1.
dev-config-overrides = []
```

- [ ] **Step 3: Signed server pins (`src/kernel/server_pin.rs`).**
  - Add `StrictOffRefused,` to `enum PinFileLineOutcome` and `pub strict_refused: u32,` to `struct PinFileLoadReport`.
  - In `parse_and_apply_line`, replace the `"off" | "false" | "0" | "no" => { ... }` arm with:

```rust
            "off" | "false" | "0" | "no" => {
                // KEYS-10 (2026-09-29 gap review [security-crypto-trust-v04]):
                // no file — signed or not — may switch outbound TLS to the
                // zero-validation permissive mode while HIPAA mode is on.
                if crate::kernel::security_config::config().hipaa_mode {
                    return PinFileLineOutcome::StrictOffRefused;
                }
                SERVER_PIN_REGISTRY.set_strict_mode(false);
                PinFileLineOutcome::StrictOff
            }
```

  - In `apply_pin_file`, add before the catch-all `outcome => {` arm:

```rust
            PinFileLineOutcome::StrictOffRefused => {
                report.strict_refused += 1;
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "server_pin_strict_off_refused",
                    crate::kernel::audit::AuditResult::Denied,
                    line_no as u32,
                );
            }
```

  - Replace `load_pin_file_from_fs` (and its doc comment) with:

```rust
/// Why the pin file was not applied (KEYS-10).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PinFileRejection {
    Signature(crate::kernel::signed_conf_format::SignedConfError),
    NotUtf8,
}

impl PinFileRejection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signature(e) => e.as_str(),
            Self::NotUtf8 => "not-utf8",
        }
    }
}

/// Read `/etc/agentic/server-pins.conf` and apply it — only when
/// `server-pins.conf.sig` verifies against the PinManifestVerify key
/// (C-SIGNEDCONF, KEYS-10, 2026-09-29 [security-crypto-trust-v04]).  Missing
/// file ⇒ empty report (strict mode keeps following hipaa_mode).  Any
/// signature failure ⇒ the whole file is ignored and audited.
/// `dev-config-overrides` builds additionally accept an unsigned file.
pub fn load_pin_file_from_fs() -> Result<PinFileLoadReport, PinFileRejection> {
    use crate::kernel::signed_conf_format::SignedConfError;
    let body = match crate::kernel::signed_conf::load_verified(
        PIN_FILE_PATH,
        crate::kernel::security::KeyRole::PinManifestVerify,
    ) {
        Ok(body) => body,
        Err(SignedConfError::Missing) => return Ok(PinFileLoadReport::default()),
        #[cfg(feature = "dev-config-overrides")]
        Err(SignedConfError::SigMissing) => {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::ConfigChange,
                "server_pin_file_unsigned_dev_override",
                crate::kernel::audit::AuditResult::Success,
                0,
            );
            crate::kernel::signed_conf::load_unverified_dev(PIN_FILE_PATH)
                .map_err(PinFileRejection::Signature)?
        }
        Err(e) => {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "server_pin_file_rejected",
                crate::kernel::audit::AuditResult::Denied,
                e as u32,
            );
            return Err(PinFileRejection::Signature(e));
        }
    };
    let text = core::str::from_utf8(&body).map_err(|_| PinFileRejection::NotUtf8)?;
    Ok(apply_pin_file(text))
}
```

- [ ] **Step 4: Signed cert scopes (`src/kernel/session.rs`).** Replace `save_cert_scope_policies_to_fs` with

```rust
/// Persisting the scope table on-device is disabled (KEYS-10, 2026-09-29):
/// `/etc/zt_cert_scopes.bin` grants FHIR scopes to pinned client certs, so it
/// must be signed offline like the pin manifest (tools/sign_config.py
/// --role pin-manifest).  Runtime `zt scope` edits stay ephemeral.
pub fn save_cert_scope_policies_to_fs() -> Result<(), &'static str> {
    Err("scope policy persistence requires offline signing (tools/sign_config.py --role pin-manifest)")
}
```

  and replace `load_cert_scope_policies_from_fs` with:

```rust
/// Load the cert scope table — only when `/etc/zt_cert_scopes.bin.sig`
/// verifies (C-SIGNEDCONF, KEYS-10).  Missing file ⇒ empty table.
pub fn load_cert_scope_policies_from_fs() -> Result<usize, &'static str> {
    use crate::kernel::signed_conf_format::SignedConfError;
    let body = match crate::kernel::signed_conf::load_verified(
        CERT_SCOPE_POLICY_PATH,
        crate::kernel::security::KeyRole::PinManifestVerify,
    ) {
        Ok(body) => body,
        Err(SignedConfError::Missing) => {
            clear_cert_scope_policies();
            return Ok(0);
        }
        #[cfg(feature = "dev-config-overrides")]
        Err(SignedConfError::SigMissing) => {
            match crate::kernel::signed_conf::load_unverified_dev(CERT_SCOPE_POLICY_PATH) {
                Ok(body) => body,
                Err(e) => {
                    clear_cert_scope_policies();
                    return Err(e.as_str());
                }
            }
        }
        Err(e) => {
            clear_cert_scope_policies();
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "cert_scope_policy_rejected",
                crate::kernel::audit::AuditResult::Denied,
                e as u32,
            );
            return Err(e.as_str());
        }
    };
    apply_cert_scope_records(&body)
}

fn apply_cert_scope_records(buf: &[u8]) -> Result<usize, &'static str> {
    if buf.is_empty() {
        clear_cert_scope_policies();
        return Ok(0);
    }
    if buf.len() % CERT_SCOPE_POLICY_RECORD_BYTES != 0 {
        return Err("invalid scope policy file length");
    }
    let count = buf.len() / CERT_SCOPE_POLICY_RECORD_BYTES;
    if count > MAX_CERT_SCOPE_POLICIES {
        return Err("too many scope policy entries");
    }
    clear_cert_scope_policies();
    let mut loaded = 0usize;
    unsafe {
        for i in 0..count {
            let base = i * CERT_SCOPE_POLICY_RECORD_BYTES;
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&buf[base..base + 32]);
            let mut mask_bytes = [0u8; 8];
            mask_bytes.copy_from_slice(&buf[base + 32..base + 40]);
            let scope_mask = u64::from_be_bytes(mask_bytes);
            if scope_mask == 0 {
                continue;
            }
            CERT_SCOPE_POLICIES[loaded] = CertScopePolicy { hash, scope_mask, used: true };
            loaded += 1;
        }
    }
    CERT_SCOPE_POLICY_COUNT.store(loaded, Ordering::Release);
    Ok(loaded)
}
```

- [ ] **Step 5: HIPAA override behind the feature (`src/kernel/security_config.rs`).** Replace `apply_hipaa_mode_override_from_fs` and its doc comment with:

```rust
/// Outcome of the boot-time hipaa-mode override probe (KEYS-10).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum HipaaOverride {
    Absent,
    Malformed,
    /// File present but this is not a `dev-config-overrides` build.
    IgnoredNotDevBuild(bool),
    Applied(bool),
}

fn parse_hipaa_override(text: &str) -> Option<bool> {
    for raw in text.lines() {
        let line = match raw.find('#') {
            Some(i) => &raw[..i],
            None => raw,
        }
        .trim();
        let Some(eq) = line.find('=') else { continue };
        if !line[..eq].trim().eq_ignore_ascii_case("hipaa_mode") {
            continue;
        }
        // Tightened 2026-09-29: an unrecognised value used to mean "off".
        return match line[eq + 1..].trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" | "enabled" => Some(true),
            "off" | "false" | "0" | "no" | "disabled" => Some(false),
            _ => None,
        };
    }
    None
}

/// KEYS-10 (2026-09-29 gap review [security-crypto-trust-v04], appendix
/// audit-logging-observability-v01): this file could switch HIPAA mode off
/// from an unprotected filesystem with no audit entry, relying on the
/// convention that production images never carry it.  Now only builds with
/// the `dev-config-overrides` feature apply it (and audit ConfigChange);
/// every other build refuses it and audits the refusal.
pub fn apply_hipaa_mode_override_from_fs() -> HipaaOverride {
    const READ_CAP: usize = 1024;
    let mut buf = [0u8; READ_CAP];
    let n = match crate::kernel::fs::read_file_path(HIPAA_MODE_OVERRIDE_PATH, &mut buf) {
        Ok(n) => n,
        Err(_) => return HipaaOverride::Absent,
    };
    let Ok(text) = core::str::from_utf8(&buf[..n]) else {
        return HipaaOverride::Malformed;
    };
    let Some(on) = parse_hipaa_override(text) else {
        return HipaaOverride::Malformed;
    };
    #[cfg(not(feature = "dev-config-overrides"))]
    {
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_mode_override_ignored",
            crate::kernel::audit::AuditResult::Denied,
            on as u32,
        );
        HipaaOverride::IgnoredNotDevBuild(on)
    }
    #[cfg(feature = "dev-config-overrides")]
    {
        CONFIG_MANAGER.set_hipaa_mode(on);
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "hipaa_mode_override_applied",
            crate::kernel::audit::AuditResult::Success,
            on as u32,
        );
        HipaaOverride::Applied(on)
    }
}
```

  Update the `baa_signed` default comment in `SecurityConfig::default` to drop "or via the `/etc/agentic/hipaa-mode-override` file" (that file cannot change `baa_signed` and is dev-only now).

- [ ] **Step 6: Boot lines (`src/main.rs`).**
  - zt scope load: change `Err(_) => {` / `uart.write_line("nexusai: zt scope policy invalid");` to `Err(reason) => {` / `uart.write_line(&alloc::format!("zt-scopes: REJECTED {}", reason));`.
  - Replace the `if let Some(new_state) = kernel::security_config::apply_hipaa_mode_override_from_fs() { ... }` block (and rewrite its comment: "KEYS-10: applied only on dev-config-overrides builds; refused and audited otherwise") with:

```rust
    match kernel::security_config::apply_hipaa_mode_override_from_fs() {
        kernel::security_config::HipaaOverride::Absent => {}
        kernel::security_config::HipaaOverride::Malformed => {
            uart.write_line("hipaa-mode override IGNORED: malformed file");
        }
        kernel::security_config::HipaaOverride::IgnoredNotDevBuild(_) => {
            uart.write_line("hipaa-mode override IGNORED: build lacks dev-config-overrides");
        }
        kernel::security_config::HipaaOverride::Applied(true) => {
            uart.write_line("hipaa-mode override applied (=on)");
        }
        kernel::security_config::HipaaOverride::Applied(false) => {
            uart.write_line("hipaa-mode override applied (=off) - DEV BUILD, not for clinical use");
        }
    }
```

  - Replace the `match kernel::server_pin::load_pin_file_from_fs() { ... }` block with:

```rust
    match kernel::server_pin::load_pin_file_from_fs() {
        Ok(report) => {
            if report.installed + report.failed + report.strict_lines + report.strict_refused > 0 {
                uart.write_line(&alloc::format!(
                    "server-pins: applied installed={} failed={} strict_lines={}",
                    report.installed,
                    report.failed,
                    report.strict_lines
                ));
            }
            if report.strict_refused > 0 {
                uart.write_line("server-pins: strict-off directive refused (hipaa_mode on)");
            }
            if report.failed > 0 {
                uart.write_line("nexusai: server-pin file had failed lines - see audit log");
            }
        }
        Err(reason) => {
            uart.write_line(&alloc::format!(
                "server-pins: REJECTED {} (file ignored; strict pinning follows hipaa_mode)",
                reason.as_str()
            ));
            kernel::logging::log_security(
                timer.ticks(),
                "server-pin",
                "pin-file-load",
                kernel::server_pin::PIN_FILE_PATH,
                kernel::logging::LogOutcome::Denied,
                reason.as_str(),
            );
        }
    }
```

- [ ] **Step 7: Host tooling signs what it stages.**
  - `tools/audit_run_llm_azure.py`: add `import sys` if absent; change `def stage_pin_file(host: str, sha256_hex: str, *, strict: bool) -> pathlib.Path:` to `def stage_pin_file(host: str, sha256_hex: str, *, strict: bool, signing_key_path: Optional[pathlib.Path] = None) -> pathlib.Path:` and before `return out` add:

```python
    if signing_key_path is not None:
        # KEYS-10 (2026-09-29): the kernel ignores an unsigned pin file on
        # every non-dev build; sign it for slot 0xD605 (pin-manifest role).
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import sign_config

        key = sign_config.load_private_key(signing_key_path)
        record = sign_config.sign_detached(
            out.read_bytes(),
            "/etc/agentic/server-pins.conf",
            sign_config.ROLE_TAGS["pin-manifest"],
            int(_dt.datetime.now(_dt.timezone.utc).timestamp()),
            key,
        )
        pathlib.Path(str(out) + ".sig").write_bytes(record)
```

    Change `stage_boot_artifacts(report, mode)` to `stage_boot_artifacts(report, mode, signing_key_path=None)` and pass `signing_key_path=signing_key_path` to `stage_pin_file`. In `cmd_run`, before `stage_boot_artifacts(...)`:

```python
    signing_key = pathlib.Path(args.pin_signing_key) if args.pin_signing_key else None
    if args.mode == "production" and not args.dry_run and signing_key is None:
        say("stage", "FAIL — production mode needs --pin-signing-key: the kernel ignores unsigned server-pins.conf (KEYS-10)")
        return 1
```

    call `stage_boot_artifacts(report, args.mode, signing_key)`, and replace `res = subprocess.run(cmd, cwd=REPO_ROOT)` with:

```python
    env = dict(os.environ)
    if signing_key is not None:
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import sign_config

        env["NEXUSAI_PIN_VERIFY_PUBKEY"] = sign_config.pubkey_hex_from_private(
            sign_config.load_private_key(signing_key)
        )
    if args.mode == "dev":
        # The hipaa-mode override is only honoured by dev-config-overrides builds.
        cmd.append("DEV_FEATURE=dev-config-overrides")
    res = subprocess.run(cmd, cwd=REPO_ROOT, env=env)
```

    In `build_parser` add `p.add_argument("--pin-signing-key", default="", help="Ed25519 PKCS#8 key that signs server-pins.conf (tools/sign_config.py keygen); required in production mode")`. Update the `stage_hipaa_off_marker` docstring: "Only honoured by builds with the dev-config-overrides feature; other builds refuse and audit it (KEYS-10)."
  - `tools/stage_llm_remote_assets.py`: add

```python
def stage_pin_file(agent_dir: Path, pin_text: str) -> None:
    """Write server-pins.conf and, when NEXUSAI_PIN_SIGNING_KEY names an
    Ed25519 key, its NXSC signature (KEYS-10, 2026-09-29).  Unsigned files
    are only honoured by DEV_FEATURE=dev-config-overrides builds."""
    import os
    import sys
    import time

    path = agent_dir / "server-pins.conf"
    write_text(path, pin_text)
    key_path = os.environ.get("NEXUSAI_PIN_SIGNING_KEY", "")
    if not key_path:
        print("staged server-pins.conf UNSIGNED (honoured only by dev-config-overrides builds)")
        return
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import sign_config

    record = sign_config.sign_detached(
        path.read_bytes(),
        "/etc/agentic/server-pins.conf",
        sign_config.ROLE_TAGS["pin-manifest"],
        int(time.time()),
        sign_config.load_private_key(Path(key_path)),
    )
    Path(str(path) + ".sig").write_bytes(record)
    print("staged server-pins.conf.sig (pin-manifest role)")
```

    and replace both `write_text(agent_dir / "server-pins.conf", pin_text)` calls with `stage_pin_file(agent_dir, pin_text)`.
  - `tools/medical_test_env/provision.py`: after `write_file_mode_600(SCOPES_BIN, ...)` add

```python
    # ── Sign the scope table (KEYS-10): the kernel ignores an unsigned one ──
    sys.path.insert(0, str(REPO_ROOT / "tools"))
    import sign_config

    SCOPES_SIG.write_bytes(
        sign_config.sign_detached(
            SCOPES_BIN.read_bytes(), "/etc/zt_cert_scopes.bin", 3, int(datetime.datetime.now().timestamp()), pin_key
        )
    )
```

    add `SCOPES_SIG = STATE_DIR / "zt_cert_scopes.bin.sig"` to the constants, and stage it: after `shutil.copyfile(SCOPES_BIN, STAGING_DIR / "etc" / "zt_cert_scopes.bin")` add `shutil.copyfile(SCOPES_SIG, STAGING_DIR / "etc" / "zt_cert_scopes.bin.sig")`.
  - `tests/python/test_audit_run_llm_azure.py`: add to the class containing `test_staging_writes_parseable_pin_file`:

```python
    def test_staging_signs_pin_file_when_key_given(self) -> None:
        # KEYS-10 (2026-09-29): production pin files carry an NXSC detached
        # signature the kernel verifies against slot 0xD605.
        tmp = pathlib.Path(tempfile.mkdtemp())
        try:
            sys.path.insert(0, str(REPO_ROOT / "tools"))
            try:
                import audit_run_llm_azure
                import sign_config
                from cryptography.hazmat.primitives import serialization
                from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

                key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
                key_path = tmp / "pin.pem"
                key_path.write_bytes(key.private_bytes(
                    serialization.Encoding.PEM,
                    serialization.PrivateFormat.PKCS8,
                    serialization.NoEncryption(),
                ))
                audit_run_llm_azure.BOOT_ROOT = tmp / "boot-root"
                path = audit_run_llm_azure.stage_pin_file(
                    "audit-test.example.com", "a" * 64, strict=True, signing_key_path=key_path
                )
                record = pathlib.Path(str(path) + ".sig").read_bytes()
                counter = sign_config.verify_detached(
                    path.read_bytes(), record, "/etc/agentic/server-pins.conf",
                    sign_config.ROLE_TAGS["pin-manifest"], key.public_key(),
                )
                self.assertGreater(counter, 0)
            finally:
                sys.path.pop(0)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
```

- [ ] **Step 8: Docs.** `HANDBOOK.md:834-835`: replace the two rows with

```markdown
| `/etc/agentic/server-pins.conf` (+ `.sig`) | `<host> <kind> <hex-sha256>`, `strict on` | Applied only with a valid `server-pins.conf.sig` (`tools/sign_config.py sign --role pin-manifest`); `strict off` is refused while HIPAA mode is on. See [§7.4](#74-server-cert-pinning) |
| `/etc/agentic/hipaa-mode-override` | `hipaa_mode=off` | Honoured ONLY by `DEV_FEATURE=dev-config-overrides` builds; every other build refuses and audits it |
```

  `HANDBOOK.md:1000-1004`: change `# Or via boot file (etc/agentic/server-pins.conf):` to `# Or via a SIGNED boot file (etc/agentic/server-pins.conf + .sig — tools/sign_config.py):`. `docs/security/AUDIT_TOOLING.md:154-157`: replace the paragraph with "Dev mode stages `etc/agentic/hipaa-mode-override` and builds with `DEV_FEATURE=dev-config-overrides`; only such builds apply the override (and audit it). Production mode requires `--pin-signing-key`, signs `server-pins.conf`, and bakes the matching public key in via `NEXUSAI_PIN_VERIFY_PUBKEY` (KEYS-10)."

- [ ] **Step 9: Verify.**
  `cargo build --target aarch64-unknown-none`; `cargo build --target aarch64-unknown-none --features dev-config-overrides`; `cargo check --target aarch64-unknown-none --no-default-features` → OK.
  `make test-signed-config` → `signed_config_e2e: PASS`.
  `make test-medical-e2e` → PASS (signed scopes; FHIR 200 still requires the signed scope record).
  `python3 tests/python/test_audit_run_llm_azure.py` → all tests OK; `python3 tests/python/test_sign_config.py` → OK.
  `make test-cli` → PASS.

- [ ] **Step 10: Commit.**

```bash
git add Cargo.toml src/kernel/server_pin.rs src/kernel/session.rs src/kernel/security_config.rs src/main.rs tools/audit_run_llm_azure.py tools/stage_llm_remote_assets.py tools/medical_test_env/provision.py tools/keys_test_env/signed_config_e2e.sh Makefile HANDBOOK.md docs/security/AUDIT_TOOLING.md tests/python/test_audit_run_llm_azure.py
git commit -m "fix(security)!: signed server pins and cert scopes; HIPAA override dev-only

Unsigned plaintext files could switch outbound TLS to permissive mode,
re-target pinned endpoints, grant FHIR scopes and turn HIPAA mode off with no
audit entry. server-pins.conf and zt_cert_scopes.bin now need an NXSC
signature from the pin-manifest key, strict off is refused while HIPAA mode
is on, and the hipaa-mode override is honoured only by dev-config-overrides
builds and audited either way. Staging tools sign what they stage.
Gap review security-crypto-trust-v04, appendix audit-logging-observability-v01,
security-crypto-trust-v03.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-11: Scale the mTLS allow-list and revocation list to 128 entries

Addresses the fleet-scale half of [security-crypto-trust-11]. Persisted manifest counters and CA-anchored chain validation are handed to ROT (see Handoffs).

**Files:**
- Modify: `src/kernel/tls_pinfile.rs:18-20` (doc), `:38-41` (doc), `:60-64` (`MAX_ENTRIES`)
- Modify: `src/kernel/tls.rs:93-98` (caps), `:170`, `:456` (load buffers)
- Modify: `src/kernel/cli.rs:39352`, `:39463` (list buffers)
- Test: `tests/kernel_unit_tests.rs` (append)

**Interfaces:** `tls_pinfile::MAX_ENTRIES: usize = 128` (was 16); `tls::MAX_PINNED_CLIENT_CERTS`/`MAX_REVOKED_CLIENT_CERTS` derive from it.

- [ ] **Step 1: Failing test.** Append to `tests/kernel_unit_tests.rs`:

```rust
mod tls_pinfile_scale_tests {
    //! KEYS-11 (2026-09-29, [security-crypto-trust-11]): a clinical site
    //! pins more than 16 workstation certificates.
    use super::kernel_tls_pinfile::{verify_pin_file_with, MAX_ENTRIES, PIN_MAGIC};
    use ed25519_dalek::{Signer, SigningKey};
    use std::vec::Vec;

    #[test]
    fn full_128_entry_manifest_parses() {
        assert_eq!(MAX_ENTRIES, 128);
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let mut buf = Vec::new();
        buf.extend_from_slice(&PIN_MAGIC);
        buf.push(1u8);
        buf.extend_from_slice(&[0, 0, 0]);
        buf.extend_from_slice(&1u64.to_le_bytes());
        buf.extend_from_slice(&(MAX_ENTRIES as u32).to_le_bytes());
        for i in 0..MAX_ENTRIES {
            buf.extend_from_slice(&[i as u8; 32]);
        }
        let sig = sk.sign(&buf);
        buf.extend_from_slice(&sig.to_bytes());
        let (entries, _) = verify_pin_file_with(&buf, &PIN_MAGIC, 0, &sk.verifying_key())
            .expect("a full manifest must verify");
        assert_eq!(entries.len(), 128);
        assert_eq!(entries[127], [127u8; 32]);
    }
}
```

  Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tls_pinfile_scale_tests` → FAIL: `assertion left == right failed (left: 16, right: 128)`.

- [ ] **Step 2: Implement.**
  - `src/kernel/tls_pinfile.rs`: change `pub const MAX_ENTRIES: usize = 16;` to

```rust
/// KEYS-11 (2026-09-29 gap review [security-crypto-trust-11]): 16 pins made
/// fleet deployment infeasible (every clinical workstation cert is pinned
/// individually).  128 × 32 B keeps each in-kernel table at 4 KiB and the
/// signed file at 20 + 4096 + 64 = 4180 bytes.
pub const MAX_ENTRIES: usize = 128;
```

    and update the module doc lines `- Body bounded by \`MAX_ENTRIES\` (16) — DoS-safe.` → `(128)` and `this is at most \`20 + 512 + 64 = 596 bytes\`.` → `this is at most \`20 + 4096 + 64 = 4180 bytes\`.`
  - `src/kernel/tls.rs`:

```rust
const MAX_PINNED_CLIENT_CERTS: usize = crate::kernel::tls_pinfile::MAX_ENTRIES;
const MAX_REVOKED_CLIENT_CERTS: usize = crate::kernel::tls_pinfile::MAX_ENTRIES;
/// HEADER(20) + MAX_ENTRIES * 32 + SIGNATURE(64) — KEYS-11 (2026-09-29).
const MAX_PIN_FILE_BYTES: usize = 20 + 32 * crate::kernel::tls_pinfile::MAX_ENTRIES + 64;
```

    and in `load_client_cert_pins_from_fs` / `load_revoked_client_certs_from_fs` replace `let mut buf = [0u8; MAX_PIN_FILE_BYTES];` with `let mut buf = alloc::vec![0u8; MAX_PIN_FILE_BYTES]; // 4 KiB: heap, not the boot stack`.
  - `src/kernel/cli.rs`: `let mut pins = [[0u8; 32]; 16];` → `let mut pins = alloc::vec![[0u8; 32]; kernel::tls_pinfile::MAX_ENTRIES];` and `let mut revoked = [[0u8; 32]; 16];` → `let mut revoked = alloc::vec![[0u8; 32]; kernel::tls_pinfile::MAX_ENTRIES];`.

- [ ] **Step 3: Verify.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tls_pinfile` → all pass (the existing `MAX_ENTRIES + 1` rejection test now uses 129). `cargo build --target aarch64-unknown-none` → OK. `make test-medical-e2e` → PASS.

- [ ] **Step 4: Commit.**

```bash
git add src/kernel/tls_pinfile.rs src/kernel/tls.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(mtls): raise pinned and revoked client-cert capacity to 128

Sixteen pins made fleet deployment infeasible. Signed manifests and in-kernel
tables now hold 128 entries; load buffers move to the heap.
Gap review security-crypto-trust-11 (capacity half).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-12: TLS server KeyUpdate, ALPN and SNI

Closes the remainder of [security-crypto-trust-12].

**Files:**
- Modify: `src/kernel/tls.rs` — constants (`:42-79`), `TrafficKeys` (`:612-642`), `TlsSession` fields/`empty`/`reset` (`:654-797`), `handle_client_hello` (EncryptedExtensions, ALPN/SNI), `derive_application_keys`, `decrypt_application_data`, `send_app_data`
- Modify: `src/kernel/https.rs:294`, `src/kernel/grpc.rs:456`
- Modify: `tools/medical_test_env/clients.py` (`suite_fhir`), `tools/medical_test_env/run_e2e.sh` (KeyUpdate probe)

**Interfaces:**
- Consumes: KEYS-3 `tls_hello_ext::{select_alpn, encrypted_extensions, next_traffic_secret, key_update_msg, parse_key_update, HS_KEY_UPDATE, ALPN_NONE, ALPN_HTTPS_LISTENER, ALPN_GRPC_LISTENER}`.
- Produces: `TlsSession::empty_with_alpn(&'static [&'static [u8]]) -> TlsSession` (const), `TlsSession::negotiated_alpn(&self) -> Option<&'static [u8]>`, `TlsSession::server_name(&self) -> Option<&[u8]>`.

- [ ] **Step 1: Failing QEMU checks.** In `tools/medical_test_env/clients.py::suite_fhir`, before `return suite`, add:

```python
    # KEYS-12 (2026-09-29, [security-crypto-trust-12]): ALPN on the HTTPS
    # listener — http/1.1 must be echoed; an h2-only offer must be refused
    # with no_application_protocol (RFC 7301 §3.2).
    try:
        alpn_ctx = make_ctx(cert, key)
        alpn_ctx.set_alpn_protocols(["http/1.1"])
        with connect(host, port, alpn_ctx) as tls:
            suite.check(
                "ALPN http/1.1 negotiated on the HTTPS listener",
                tls.selected_alpn_protocol() == "http/1.1",
                f"got {tls.selected_alpn_protocol()!r}",
            )
    except (OSError, ssl.SSLError) as exc:
        suite.check("ALPN http/1.1 handshake completed", False, str(exc))
    try:
        h2_ctx = make_ctx(cert, key)
        h2_ctx.set_alpn_protocols(["h2"])
        with connect(host, port, h2_ctx) as tls:
            suite.check(
                "ALPN h2-only offer refused on the HTTPS listener",
                False,
                f"handshake succeeded, alpn={tls.selected_alpn_protocol()!r}",
            )
    except ssl.SSLError as exc:
        suite.check(
            "ALPN h2-only offer refused with no_application_protocol",
            "no application protocol" in str(exc).lower()
            or "no_application_protocol" in str(exc).lower(),
            str(exc),
        )
    except OSError as exc:
        suite.check("ALPN h2-only offer refused", False, str(exc))
```

  In `tools/medical_test_env/run_e2e.sh`, directly after the Review-Focus-4 sigalgs probe (KEYS-5), add:

```bash
# KEYS-12: KeyUpdate in both directions mid-session, then application data.
# s_client only recognises its "K" command in interactive mode (no -quiet /
# -ign_eof), so stdin is held open with sleeps.
if openssl version 2>/dev/null | grep -q '^OpenSSL 3'; then
    { sleep 2; printf 'K\n'; sleep 2
      printf 'GET /fhir/metadata HTTP/1.1\r\nHost: nexusai-device\r\nConnection: close\r\n\r\n'
      sleep 5; } | openssl s_client -connect "127.0.0.1:$FHIR_PORT" -tls1_3 -msg \
        -cert "$STATE_DIR/client.crt" -key "$STATE_DIR/client.key" \
        -CAfile "$SERVER_CERT" >"$LOG_DIR/keyupdate-probe.log" 2>&1 || true
    if [ "$(grep -c "KeyUpdate" "$LOG_DIR/keyupdate-probe.log")" -lt 2 ] \
        || ! grep -q "HTTP/1.1 200" "$LOG_DIR/keyupdate-probe.log"; then
        echo "run_e2e: FAIL - KeyUpdate probe (see $LOG_DIR/keyupdate-probe.log)" >&2
        CLIENT_RC=1
    fi
fi
```

  Run `make test-medical-e2e` → **FAIL**: `ALPN http/1.1 negotiated` fails (selected protocol `None`), and with OpenSSL 3 the KeyUpdate probe fails (the server drops the post-handshake message, the next record fails with bad_record_mac).

- [ ] **Step 2: Implement in `src/kernel/tls.rs`.**
  1. Constants: delete `const HS_ENCRYPTED_EXT: u8 = 0x08;` (now built by `tls_hello_ext::encrypted_extensions`); add `const ALERT_ILLEGAL_PARAMETER: u8 = 47;` and `const ALERT_NO_APPLICATION_PROTOCOL: u8 = 120;`; replace the `TLS_SEQ_LIMIT` comment with:

```rust
// Per-direction record-sequence hard cap (RFC 8446 §5.5: rekey before
// 2^24.5 records).  Since KEYS-12 (2026-09-29, [security-crypto-trust-12])
// the server sends KeyUpdate(update_requested) at KEY_UPDATE_THRESHOLD and
// honours client KeyUpdates, so this cap is only reached by a peer that
// refuses to re-key — then we still fail closed rather than reuse a nonce.
const TLS_SEQ_LIMIT: u64 = 1 << 24;
const KEY_UPDATE_THRESHOLD: u64 = 1 << 23;
```

  2. `TrafficKeys`: add fields (and zero them in `new()`):

```rust
    // Current application traffic secrets (RFC 8446 §7.2) — kept so
    // KeyUpdate can derive application_traffic_secret_N+1.  KEYS-12.
    ap_read_secret: [u8; 32],
    ap_write_secret: [u8; 32],
```

  3. `TlsSession`: add fields

```rust
    /// ALPN protocols this listener speaks, in preference order (KEYS-12).
    alpn_protocols: &'static [&'static [u8]],
    negotiated_alpn: Option<&'static [u8]>,
    /// SNI host_name from the ClientHello (RFC 6066), for audit/logging.
    server_name: [u8; 255],
    server_name_len: usize,
```

    rename the body of `pub const fn empty() -> Self` into `pub const fn empty_with_alpn(alpn_protocols: &'static [&'static [u8]]) -> Self` (adding `alpn_protocols, negotiated_alpn: None, server_name: [0; 255], server_name_len: 0,` to the struct literal) and make `empty()`:

```rust
    pub const fn empty() -> Self {
        Self::empty_with_alpn(crate::kernel::tls_hello_ext::ALPN_NONE)
    }
```

    In `reset()` add `self.negotiated_alpn = None; self.server_name = [0; 255]; self.server_name_len = 0;` (keep `alpn_protocols`). Add accessors next to `read_app_data`:

```rust
    pub fn negotiated_alpn(&self) -> Option<&'static [u8]> {
        self.negotiated_alpn
    }

    pub fn server_name(&self) -> Option<&[u8]> {
        (self.server_name_len > 0).then(|| &self.server_name[..self.server_name_len])
    }
```

  4. In `handle_client_hello`, directly after the KEYS-5 signature-scheme `match` block, add:

```rust
        // KEYS-12: ALPN (RFC 7301 §3.2) — only listeners that configured
        // protocols negotiate; an offer with no overlap is refused.
        self.negotiated_alpn = match hello_exts.alpn {
            Some(list) => {
                match crate::kernel::tls_hello_ext::select_alpn(list, self.alpn_protocols) {
                    Ok(selected) => selected,
                    Err(_) => {
                        self.send_alert(2, ALERT_NO_APPLICATION_PROTOCOL);
                        return;
                    }
                }
            }
            None => None,
        };
        if let Some(name) = hello_exts.server_name {
            let n = name.len().min(self.server_name.len());
            self.server_name[..n].copy_from_slice(&name[..n]);
            self.server_name_len = n;
        }
```

    and replace

```rust
        let enc_ext = [HS_ENCRYPTED_EXT, 0x00, 0x00, 0x02, 0x00, 0x00];
```

    with

```rust
        let enc_ext = crate::kernel::tls_hello_ext::encrypted_extensions(self.negotiated_alpn);
```

  5. In `derive_application_keys`, after the four key/iv assignments add:

```rust
        self.keys.ap_read_secret = c_ap_traffic;
        self.keys.ap_write_secret = s_ap_traffic;
```

  6. In `decrypt_application_data`, add a match arm before `_ => {}`:

```rust
            TLS_HANDSHAKE => {
                // KEYS-12: post-handshake messages (RFC 8446 §4.6).  This
                // server issues no tickets and no post-handshake auth, so
                // KeyUpdate is the only legal one.
                self.handle_post_handshake(content);
            }
```

    and add these methods after `handle_alert`:

```rust
    fn handle_post_handshake(&mut self, content: &[u8]) {
        let mut pos = 0usize;
        while pos + 4 <= content.len() {
            let msg_type = content[pos];
            let len = ((content[pos + 1] as usize) << 16)
                | ((content[pos + 2] as usize) << 8)
                | content[pos + 3] as usize;
            let body_start = pos + 4;
            let body_end = body_start + len;
            if body_end > content.len() {
                self.send_alert(2, ALERT_DECODE_ERROR);
                return;
            }
            if msg_type != crate::kernel::tls_hello_ext::HS_KEY_UPDATE {
                self.send_alert(2, ALERT_UNEXPECTED_MSG);
                return;
            }
            let Some(update_requested) =
                crate::kernel::tls_hello_ext::parse_key_update(&content[body_start..body_end])
            else {
                self.send_alert(2, ALERT_ILLEGAL_PARAMETER);
                return;
            };
            // RFC 8446 §5.1: a key change must be at a record boundary.
            if body_end != content.len() {
                self.send_alert(2, ALERT_UNEXPECTED_MSG);
                return;
            }
            // This record was protected by the OLD read key (already
            // consumed); every following record uses the new one.
            self.rotate_read_keys();
            if update_requested {
                self.send_key_update(false);
            }
            pos = body_end;
        }
        if pos != content.len() {
            self.send_alert(2, ALERT_DECODE_ERROR);
        }
    }

    fn rotate_read_keys(&mut self) {
        let next = crate::kernel::tls_hello_ext::next_traffic_secret(&self.keys.ap_read_secret);
        self.keys.ap_read_secret = next;
        self.keys.read_key = expand_label(&next, b"key", &[], 32);
        self.keys.read_iv = expand_label_12(&next, b"iv", &[]);
        self.keys.read_seq = 0;
    }

    fn rotate_write_keys(&mut self) {
        let next = crate::kernel::tls_hello_ext::next_traffic_secret(&self.keys.ap_write_secret);
        self.keys.ap_write_secret = next;
        self.keys.write_key = expand_label(&next, b"key", &[], 32);
        self.keys.write_iv = expand_label_12(&next, b"iv", &[]);
        self.keys.write_seq = 0;
    }

    /// Send KeyUpdate under the CURRENT write key, then switch (RFC 8446 §4.6.3).
    fn send_key_update(&mut self, request_peer_update: bool) {
        let msg = crate::kernel::tls_hello_ext::key_update_msg(request_peer_update);
        self.send_encrypted_handshake(&msg);
        self.rotate_write_keys();
    }
```

  7. In `send_app_data`, after the `if self.state != TlsState::Established { return; }` guard, add:

```rust
        // KEYS-12: re-key well before TLS_SEQ_LIMIT instead of failing the
        // session closed; request the peer to update its sending keys too.
        if self.keys.write_seq >= KEY_UPDATE_THRESHOLD {
            self.send_key_update(true);
        }
```

  8. Listener ALPN: `src/kernel/https.rs:294` → `tls: tls::TlsSession::empty_with_alpn(crate::kernel::tls_hello_ext::ALPN_HTTPS_LISTENER),`; `src/kernel/grpc.rs:456` → `tls: tls::TlsSession::empty_with_alpn(crate::kernel::tls_hello_ext::ALPN_GRPC_LISTENER),` (MLLP/DICOM/11073 keep `empty()` = no ALPN).

- [ ] **Step 3: Verify.** `cargo build --target aarch64-unknown-none`; `cargo check --target aarch64-unknown-none --no-default-features` → OK. `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tls_hello_ext_tests` → still `11 passed`. `make test-medical-e2e` → all suites PASS including both ALPN checks; with Homebrew OpenSSL 3 on PATH `keyupdate-probe.log` shows ≥ 2 `KeyUpdate` lines and `HTTP/1.1 200`.

- [ ] **Step 4: Commit.**

```bash
git add src/kernel/tls.rs src/kernel/https.rs src/kernel/grpc.rs tools/medical_test_env/clients.py tools/medical_test_env/run_e2e.sh
git commit -m "feat(tls): server KeyUpdate, per-listener ALPN and SNI capture

The TLS server failed sessions closed at 2^24 records instead of re-keying,
dropped client KeyUpdates, and ignored ALPN and server_name. It now honours
and initiates KeyUpdate, negotiates ALPN per listener (https http/1.1, grpc
h2, none for MLLP/DICOM/11073) with no_application_protocol on mismatch,
and records the SNI host name. Gap review security-crypto-trust-12.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-13: Per-device MAC on the Orange Pi 5B GMAC

Closes [platform-boot-time-power-16], [networking-v03], APPX:networking-v02.

**Files:**
- Modify: `src/drivers/net_gmac_rk3588.rs` — pure helpers after `mac_addr_usable` (~`:245`), `hw` statics (`:471-480`), probe step 6 (`:886-899`), `write_ring_diagnostics` (`:1030-1043`), re-export (`:1046`)
- Modify: `src/kernel/cli.rs` `net status` output near `:28236` (`up mac=`)
- Modify: `HANDBOOK.md:940-943`
- Test: `tests/kernel_unit_tests.rs` (append)

**Interfaces:**
- Consumes: KEYS-4 `NEXUSAI_GMAC_MAC` (`option_env!`); `key_hierarchy::{require_provisioned_seed, derive_key_32}`.
- Produces: `pub enum MacSource { Unknown, Override, Hardware, SeedDerived, SharedFallback }` + `label()`/`from_u8()`, `pub const fn laa_from_digest([u8; 6]) -> [u8; 6]`, `pub fn parse_mac(&str) -> Option<[u8; 6]>`, `pub const fn select_mac(Option<[u8;6]>, [u8;6], Option<[u8;6]>, [u8;6]) -> ([u8;6], MacSource)`, and (target only) `pub fn mac_source() -> MacSource`.

No RK3588 register or eFuse is touched: the address comes from the provisioned key hierarchy. An OTP cpu-id source (U-Boot's `rockchip_setup_macaddr` approach) is handed to ROT, which owns the OTP driver.

- [ ] **Step 1: Failing host tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
mod gmac_mac_policy_tests {
    //! KEYS-13 (2026-09-29, [platform-boot-time-power-16], [networking-v03]):
    //! every Orange Pi 5B used 02:4E:58:41:49:01 — DHCP leases and switch CAM
    //! entries collided on a shared VLAN.
    use super::net_gmac_rk3588_under_test as gmac;
    use gmac::MacSource;

    const FALLBACK: [u8; 6] = [0x02, 0x4E, 0x58, 0x41, 0x49, 0x01];
    const SEED_MAC: [u8; 6] = [0x06, 0x11, 0x22, 0x33, 0x44, 0x55];

    #[test]
    fn laa_sets_local_bit_and_clears_multicast_bit() {
        assert_eq!(gmac::laa_from_digest([0xFF, 1, 2, 3, 4, 5]), [0xFE, 1, 2, 3, 4, 5]);
        assert_eq!(gmac::laa_from_digest([0x00, 1, 2, 3, 4, 5]), [0x02, 1, 2, 3, 4, 5]);
        let mac = gmac::laa_from_digest([0x5D, 9, 9, 9, 9, 9]);
        assert_eq!(mac[0] & 0x01, 0, "unicast");
        assert_eq!(mac[0] & 0x02, 0x02, "locally administered");
    }

    #[test]
    fn override_wins_over_everything() {
        let o = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
        assert_eq!(
            gmac::select_mac(Some(o), [0x02, 1, 1, 1, 1, 1], Some(SEED_MAC), FALLBACK),
            (o, MacSource::Override)
        );
    }

    #[test]
    fn hardware_mac_beats_seed_derived() {
        let hw = [0x02, 1, 1, 1, 1, 1];
        assert_eq!(
            gmac::select_mac(None, hw, Some(SEED_MAC), FALLBACK),
            (hw, MacSource::Hardware)
        );
    }

    #[test]
    fn seed_derived_when_hardware_unusable() {
        for hw in [[0xFF; 6], [0x00; 6]] {
            assert_eq!(
                gmac::select_mac(None, hw, Some(SEED_MAC), FALLBACK),
                (SEED_MAC, MacSource::SeedDerived)
            );
        }
    }

    #[test]
    fn shared_fallback_only_without_a_seed() {
        assert_eq!(
            gmac::select_mac(None, [0xFF; 6], None, FALLBACK),
            (FALLBACK, MacSource::SharedFallback)
        );
    }

    #[test]
    fn parse_mac_accepts_unicast_only() {
        assert_eq!(gmac::parse_mac("02:4e:58:41:49:07"), Some([0x02, 0x4E, 0x58, 0x41, 0x49, 0x07]));
        assert_eq!(gmac::parse_mac("02:4E:58:41:49:07"), Some([0x02, 0x4E, 0x58, 0x41, 0x49, 0x07]));
        assert_eq!(gmac::parse_mac("03:4e:58:41:49:07"), None, "multicast");
        assert_eq!(gmac::parse_mac("00:00:00:00:00:00"), None);
        assert_eq!(gmac::parse_mac("02:4e:58:41:49"), None);
        assert_eq!(gmac::parse_mac("02:4e:58:41:49:zz"), None);
    }

    #[test]
    fn source_labels_round_trip() {
        for s in [
            MacSource::Override,
            MacSource::Hardware,
            MacSource::SeedDerived,
            MacSource::SharedFallback,
        ] {
            assert_eq!(MacSource::from_u8(s as u8), s);
        }
        assert_eq!(MacSource::SeedDerived.label(), "seed-derived");
    }
}
```

  Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin gmac_mac_policy_tests` → compile error (`laa_from_digest`, `select_mac`, `MacSource` not found).

- [ ] **Step 2: Pure helpers.** In `src/drivers/net_gmac_rk3588.rs`, directly after `pub const fn mac_addr_usable(...) { ... }`, add:

```rust
/// Where the programmed GMAC1 address came from.  KEYS-13 (2026-09-29 gap
/// review [platform-boot-time-power-16], [networking-v03]): every Orange Pi
/// 5B used the same locally-administered FALLBACK_MAC, so two boards on one
/// hospital VLAN flapped the switch CAM table and DHCP handed both the same
/// lease (client-id = MAC).
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MacSource {
    Unknown = 0,
    /// Operator-assigned NEXUSAI_GMAC_MAC (build env, validated by build.rs).
    Override = 1,
    /// Already programmed in MAC_Address0 (e.g. left by U-Boot).
    Hardware = 2,
    /// HKDF("nexusai-gmac1-mac-v1") of the provisioned FS root seed.
    SeedDerived = 3,
    /// Seedless dev build only: the historic shared LAA.
    SharedFallback = 4,
}

impl MacSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Override => "override",
            Self::Hardware => "hardware",
            Self::SeedDerived => "seed-derived",
            Self::SharedFallback => "shared-fallback",
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Override,
            2 => Self::Hardware,
            3 => Self::SeedDerived,
            4 => Self::SharedFallback,
            _ => Self::Unknown,
        }
    }
}

/// KDF output → unicast (I/G bit 0 clear), locally administered (U/L bit 1
/// set) address, IEEE 802-2014 §8.2.
pub const fn laa_from_digest(d: [u8; 6]) -> [u8; 6] {
    [(d[0] & 0xFC) | 0x02, d[1], d[2], d[3], d[4], d[5]]
}

/// Parse "aa:bb:cc:dd:ee:ff" (either case); unicast, non-zero only.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = s.split(':');
    for byte in out.iter_mut() {
        let part = parts.next()?;
        if part.len() != 2 {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    if parts.next().is_some() || !mac_addr_usable(out) {
        return None;
    }
    Some(out)
}

/// Precedence: operator override > address already in the core >
/// seed-derived LAA > shared fallback (seedless dev builds only).
pub const fn select_mac(
    override_mac: Option<[u8; 6]>,
    hardware: [u8; 6],
    seed_derived: Option<[u8; 6]>,
    fallback: [u8; 6],
) -> ([u8; 6], MacSource) {
    if let Some(mac) = override_mac {
        if mac_addr_usable(mac) {
            return (mac, MacSource::Override);
        }
    }
    if mac_addr_usable(hardware) {
        return (hardware, MacSource::Hardware);
    }
    if let Some(mac) = seed_derived {
        return (mac, MacSource::SeedDerived);
    }
    (fallback, MacSource::SharedFallback)
}
```

- [ ] **Step 3: Use it in the probe (`hw` module).** Next to the other `static` counters add `static MAC_SOURCE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);`. Update the `FALLBACK_MAC` doc comment to: `/// Shared LAA, used ONLY on seedless dev builds since KEYS-13 (2026-09-29); /// see select_mac().  02:4E:58:41:49:01 = local bit + "NXAI" + slot 1.` Replace step 6 (`let mac = { let hi = ...; ... FALLBACK_MAC } };`) with:

```rust
        // 6. MAC address (KEYS-13, 2026-09-29): override > core > seed-derived
        //    > shared fallback.  The seed-derived LAA is stable per device
        //    and unique per provisioned seed; only seedless dev builds fall
        //    back to the shared address (boot log + `gmac` show the source).
        let mac = {
            let hardware = mac_addr_from_regs(r32(base, MAC_ADDRESS0_HIGH), r32(base, MAC_ADDRESS0_LOW));
            let override_mac = option_env!("NEXUSAI_GMAC_MAC").and_then(parse_mac);
            let seed_derived = if crate::kernel::key_hierarchy::require_provisioned_seed().is_ok() {
                let mut k = crate::kernel::key_hierarchy::derive_key_32(b"nexusai-gmac1-mac-v1");
                let mac = laa_from_digest([k[0], k[1], k[2], k[3], k[4], k[5]]);
                k.fill(0);
                Some(mac)
            } else {
                None
            };
            let (mac, source) = select_mac(override_mac, hardware, seed_derived, FALLBACK_MAC);
            if source != MacSource::Hardware {
                let (h, l) = mac_addr_to_regs(mac);
                w32(base, MAC_ADDRESS0_HIGH, h);
                w32(base, MAC_ADDRESS0_LOW, l);
            }
            MAC_SOURCE.store(source as u8, Ordering::Relaxed);
            mac
        };
```

  Add after `probe_stage()`:

```rust
    /// Where the programmed MAC came from (KEYS-13).
    pub fn mac_source() -> MacSource {
        MacSource::from_u8(MAC_SOURCE.load(Ordering::Relaxed))
    }
```

  Extend `write_ring_diagnostics`'s format string with ` mac_source={}` and argument `MacSource::from_u8(MAC_SOURCE.load(Ordering::Relaxed)).label()`, and change the re-export to `pub use hw::{mac_source, probe, probe_stage, write_ring_diagnostics, GmacNet};`.

- [ ] **Step 4: Console.** In `src/kernel/cli.rs`, where `net status` prints `up mac=` (~`:28236`), after the MAC bytes are written and inside the existing `#[cfg(...)]`/board context that has the GMAC driver (guard the addition with `#[cfg(all(target_os = "none", feature = "net-gmac-rk3588"))]`), append:

```rust
            #[cfg(all(target_os = "none", feature = "net-gmac-rk3588"))]
            {
                write_bytes(uart, b" mac_source=");
                write_bytes(uart, crate::drivers::net_gmac_rk3588::mac_source().label().as_bytes());
            }
```

- [ ] **Step 5: Documentation.** `HANDBOOK.md:940-943`: replace from `The DWMAC core` through `boards on one segment will collide).` with:

```markdown
  The DWMAC core has no fused MAC address. Since 2026-09-29 (KEYS-13) the
  driver programs, in order: an operator-assigned `NEXUSAI_GMAC_MAC`
  (build env, unicast), an address already present in the core (e.g. left by
  U-Boot), a per-device locally-administered address derived from the
  provisioned FS seed (stable across reboots, unique per seed), and — only on
  seedless dev builds — the shared `02:4E:58:41:49:01`. `gmac` and
  `net status` print `mac_source=`. An OTP/eFuse-derived address is planned
  (ROT workstream).
```

- [ ] **Step 6: Verify.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin gmac_mac_policy_tests` → `7 passed`; `... net_gmac_rk3588_tests` → still pass. `cargo build --target aarch64-unknown-none --features board-orangepi-5b,soc-rk3588` → OK (the MMIO half compiles; QEMU cannot run it — board-verify in the batch below). `cargo check --target aarch64-unknown-none --no-default-features` → OK.

- [ ] **Step 7: Commit.**

```bash
git add src/drivers/net_gmac_rk3588.rs src/kernel/cli.rs HANDBOOK.md tests/kernel_unit_tests.rs
git commit -m "fix(gmac): per-device MAC instead of one shared LAA on every 5B

Every Orange Pi 5B used 02:4E:58:41:49:01. The driver now programs an
operator override, else the address already in the core, else a
locally-administered MAC derived from the provisioned seed, and falls back
to the shared LAA only on seedless dev builds; the source is shown by gmac
and net status. Gap review platform-boot-time-power-16, networking-v03.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task KEYS-14: Key-role documentation, 0xD604 rotation note, gate checklist, UCF truth

Makes every document that described the old identity model true, and records the rotation duty for any device that ran with a real seed in slot 0xD604.

**Files:**
- Create: `docs/security/KEY_ROLES.md`
- Modify: `HANDBOOK.md:113` (boot box), `:812-815` (branding table), `docs/security/PRODUCTION_GATE_CHECKLIST.md:76-96` (§3), `:225-243` (§5), `docs/compliance/KEY_CEREMONY.md` (§7 Revocation Procedure — new subsection), `docs/compliance/UCF_CONTROLS.yaml` (CR-002, CR-007, KEY-002 `current_state`), generated `COMPLIANCE_*_CONTROLS.md` and siblings via `--emit`

- [ ] **Step 1: Write `docs/security/KEY_ROLES.md`:**

```markdown
# Key roles, device identity and signed configuration

Status: implemented by the KEYS workstream (2026-09-29 gap review
[security-crypto-trust-02/-v01/-03/-04/-v04/-11/-12/-15/-16],
[platform-boot-time-power-16]). Plan:
`docs/superpowers/plans/2026-09-29-gap-keys-identity.md`.

## 1. Trusted-key registry (`src/kernel/security.rs`, contract C-KEYROLES)

Every slot answers only lookups that name its role. Slots ship all-zero
(fail closed), are provisioned during boot and the registry is locked
before services start (`keyroles` shows `key-registry locked=yes`).

| Slot | Role | Alg | Material | Dev/test source | Production source |
|---|---|---|---|---|---|
| 0xD604 | ota-verify | Ed25519 | public | `NEXUSAI_OTA_TRUSTED_PUBKEY` | OTP ceremony (ROT) |
| 0xE705 | ota-verify | ECDSA-P256 | public | — | OTP ceremony (ROT) |
| 0xA501 (+0xB502/0xC503 legacy) | ota-state-hmac | HMAC-SHA256 | secret | derived from FS seed | same |
| 0xD605 | pin-manifest-verify | Ed25519 | public | `NEXUSAI_PIN_VERIFY_PUBKEY` | OTP ceremony (ROT) |
| 0xD606 | ssh-admin-pubkey | Ed25519 | public | `NEXUSAI_SSH_ADMIN_PUBKEY` | provisioning |
| 0xD607 | config-verify | Ed25519 | public | `NEXUSAI_CONF_VERIFY_PUBKEY` | OTP ceremony (ROT) |
| 0xD608 | miot-ca-verify | Ed25519 | public | `NEXUSAI_MIOT_CA_PUBKEY` | provisioning |
| 0xA510 | ssh-policy-hmac | HMAC-SHA256 | secret | derived from FS seed | same |
| — | tls-server-identity | Ed25519 / P-256 | **private** | `NEXUSAI_TLS_KEY_PEM_PATH` + `NEXUSAI_TLS_CERT_PEM_PATH` | `tools/provision_device.py` bundle; hardware sealing: ROT |

The TLS server identity is not in the registry: `src/kernel/device_identity.rs`
holds it and only returns signatures. Without it every TLS listener refuses
handshakes (`tls-identity: not-provisioned` at boot, `servers diagnose`).

## 2. SSH identity

Host key: `ssh_host_key` / `NEXUSAI_SSH_HOST_KEY_PATH` (OpenSSH Ed25519, no
passphrase) > HKDF of the provisioned FS seed > ephemeral (WARNING). The boot
log prints `sshd: host key SHA256:<fp> source=<provisioned|seed-derived|ephemeral>`.
Authorized keys: `ssh auth add <hex>` + `ssh auth save` → `/etc/ssh_authkeys.bin`
v2, HMAC-sealed under slot 0xA510 and reloaded at boot; v1 files are refused.
Console password: ≥ 15 characters, stored only as a keyed verifier.

## 3. Signed configuration (contract C-SIGNEDCONF)

`/etc/agentic/server-pins.conf` and `/etc/zt_cert_scopes.bin` are applied only
with a valid detached `<file>.sig` (NXSC record, `src/kernel/signed_conf_format.rs`)
signed by the pin-manifest key; `strict off` is refused while HIPAA mode is on.
Sign with `python3 tools/sign_config.py sign --key K.pem --file F --device-path /etc/... --role pin-manifest`.
`/etc/agentic/hipaa-mode-override` is honoured only by `DEV_FEATURE=dev-config-overrides`
builds. Anti-rollback floors are per boot; persisting them needs the ROT
monotonic counter. No `peer-pins.conf` loader exists in the kernel; any future
loader must use `signed_conf::load_verified`.

## 4. Not consumed

`ca_cert_pem` / `CA_CERT_PEM` is embedded if set but not read (the build
warns). Inbound mTLS trust is the signed pin manifest (up to 128 pins);
CA-anchored client-chain validation needs trusted time (TIME) and is planned
with the hardware root of trust (ROT).

## 5. Rotation duty — slot 0xD604 disclosure (2026-09-29)

Before KEYS-5/KEYS-6 the TLS server placed the 32 bytes of slot 0xD604 in the
certificate it sent to every client and used the same bytes as its
CertificateVerify signing seed; the pin-manifest verifier and the SSH policy
HMAC key were the same bytes too.

- **Any device or environment where 0xD604 held a secret** (for example the
  medical e2e harness before KEYS-6, which set `NEXUSAI_OTA_TRUSTED_PUBKEY` to
  the device seed S, or any build that did the same) must treat that value as
  publicly disclosed:
  1. retire it as a TLS identity; issue a new identity key + certificate and
     remove the old certificate from every client trust store;
  2. generate a new pin-manifest signing key, set `NEXUSAI_PIN_VERIFY_PUBKEY`,
     re-sign `zt_client_pins.bin`, `zt_client_revoked.bin`, `zt_cert_scopes.bin`
     and `server-pins.conf`, and bump their counters;
  3. if the same 32 bytes were ever the seed of an OTA signing key, rotate the
     OTA signing key, re-sign pending manifests and provision the new public
     key into 0xD604 (the OTA role only);
  4. re-save SSH policy (`ssh_acl.bin` v2 files are refused after upgrade) and
     authorized keys (`ssh auth save`);
  5. record the rotation in the anomaly log (COMPLY workstream) and the key
     ceremony record (`docs/compliance/KEY_CEREMONY.md` §7).
- **Devices where 0xD604 held only the committed public test fixture**
  (`tests/fixtures/ota/fixture_ed.pub`, e.g. `make test-ota-delivery` images)
  disclosed nothing secret, but their TLS CertificateVerify was forgeable by
  anyone; such images must never have been deployed and need no key rotation.
```

- [ ] **Step 2: HANDBOOK.** Line 113 → `   │   * SSH host key: provisioned > seed-derived > ephemeral     │` and insert directly after it `   │   * TLS identity: branding key+cert (no fallback)            │` (both exactly 67 characters, matching the box). Replace table rows 812-815 with:

```markdown
| `tls_cert_pem` | Path to the per-device certificate (CA-signed); or `NEXUSAI_TLS_CERT_PEM_PATH`. Without it every TLS listener refuses handshakes |
| `tls_key_pem` | Path to the matching unencrypted PKCS#8/SEC1 key (Ed25519 or P-256); or `NEXUSAI_TLS_KEY_PEM_PATH` |
| `ca_cert_pem` | Reserved — embedded but NOT read; inbound mTLS trust is the signed pin manifest (docs/security/KEY_ROLES.md) |
| `ssh_host_key` | Path to a persistent unencrypted OpenSSH Ed25519 host key; or `NEXUSAI_SSH_HOST_KEY_PATH` (else derived from the FS seed) |
```

  and add a row after `fs_encryption`: `| role public keys | \`NEXUSAI_PIN_VERIFY_PUBKEY\`, \`NEXUSAI_SSH_ADMIN_PUBKEY\`, \`NEXUSAI_CONF_VERIFY_PUBKEY\`, \`NEXUSAI_MIOT_CA_PUBKEY\` (dev/test; production via OTP ceremony) — see docs/security/KEY_ROLES.md |`.

- [ ] **Step 3: Gate checklist.** In `docs/security/PRODUCTION_GATE_CHECKLIST.md` §3, replace step 3 (`Embed the issued cert PEM into \`branding.yaml\`:` and its yaml block) with:

```markdown
3. Point `branding.yaml` at the issued certificate file (the field is a
   PATH, embedded at build time), or pass it per device without editing
   branding: `NEXUSAI_TLS_CERT_PEM_PATH=provisioning/<serial>/tls_cert.pem`.
   The kernel verifies at boot that the certificate's public key matches
   `tls_key_pem` and prints `tls-identity: ready scheme=...`; with no identity
   every TLS listener refuses handshakes (there is no fallback certificate).
```

  In §5 replace step 2 (the yaml block showing an example armored key) with:

```markdown
2. Point `ssh_host_key` at the private key FILE (a path, embedded at build
   time), or pass `NEXUSAI_SSH_HOST_KEY_PATH=provisioning/<serial>/ssh_host_ed25519`.
   The key must be unencrypted (`-N ""`); the boot log prints
   `sshd: host key SHA256:... source=provisioned` — compare it with
   `ssh-keygen -lf host_ed25519.pub`.
```

- [ ] **Step 4: Key ceremony.** In `docs/compliance/KEY_CEREMONY.md` §7 (Revocation Procedure), append a subsection `### 7.x Device key roles and the 2026-09-29 slot-0xD604 disclosure` with two sentences pointing to `docs/security/KEY_ROLES.md` §1 (slot map) and §5 (rotation duty), and stating that the pin-manifest, config and OTA signing keys are distinct ceremony outputs.

- [ ] **Step 5: UCF.** In `docs/compliance/UCF_CONTROLS.yaml`:
  - CR-002 `current_state`: `notes: "TLS 1.3 enforced for webhook transport. Inbound TLS listeners present only the provisioned device identity (branding tls_key_pem/tls_cert_pem, cert/key agreement checked at boot, no fallback certificate) and negotiate the CertificateVerify scheme, ALPN and KeyUpdate (KEYS-5/KEYS-12, 2026-09-29). Hardware sealing of the identity key is pending (CR-006)."` and `references: ["src/kernel/webhook.rs", "src/kernel/device_identity.rs", "docs/security/KEY_ROLES.md"]`.
  - CR-007 `current_state.notes`: append ` RSA is used only to verify outbound TLS server RSA-PSS-SHA256 CertificateVerify, modulus >= 2048 bits (KEYS-1, 2026-09-29).`
  - KEY-002 `current_state`: append to `notes` ` Device key-role slot map and the 2026-09-29 slot-0xD604 rotation duty: docs/security/KEY_ROLES.md.` and set `references: ["docs/compliance/KEY_CEREMONY.md", "docs/security/KEY_ROLES.md"]`.
  Statuses are unchanged (CR-002/CR-007/KEY-002 stay as they are; nothing here upgrades a control).

- [ ] **Step 6: Regenerate and check.** Run `git diff --stat -- COMPLIANCE_*_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md` first; if any of these already carries someone else's uncommitted change, stop and coordinate with TRUTH (owner of the emitter). Otherwise run `python3 tools/compliance/ucf_export.py --emit` then `python3 tools/compliance/ucf_export.py --check` → exit 0.

- [ ] **Step 7: Commit.**

```bash
git add docs/security/KEY_ROLES.md HANDBOOK.md docs/security/PRODUCTION_GATE_CHECKLIST.md docs/compliance/KEY_CEREMONY.md docs/compliance/UCF_CONTROLS.yaml COMPLIANCE_*_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
git commit -m "docs(security): key-role map, 0xD604 rotation duty, truthful identity gates

Documents the role-scoped registry, TLS/SSH identity sources, signed config
and the rotation duty for any device whose slot 0xD604 held a secret; fixes
the production gate checklist (branding identity fields are paths) and the
HANDBOOK; updates UCF CR-002/CR-007/KEY-002 notes and regenerates the
cross-walks. Gap review security-crypto-trust-02/-v01/-03/-04/-11/-16.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Board verification batch

One flash covers every silicon check of this plan. Everything else was verified on the host or in QEMU first. All items are **board-verify**.

**Image recipe (host):**

```bash
# 1. Per-device identity bundle (P-256 TLS key + CA-less self-signed cert,
#    Ed25519 SSH host key, FS seed) — tools/provision_device.py.
python3 tools/provision_device.py self-signed --serial KEYS-5B-01 --hostname nexusai-5b.local
# 2. Bench pin-manifest signing key (keep off the board).
python3 tools/sign_config.py keygen --out .state/keys_bench/pin_signing.pem
# 3. Build + image (release, 5B LLM bundle; no dev features).
NEXUSAI_TLS_KEY_PEM_PATH=provisioning/KEYS-5B-01/tls_key.pem \
NEXUSAI_TLS_CERT_PEM_PATH=provisioning/KEYS-5B-01/tls_cert.pem \
NEXUSAI_SSH_HOST_KEY_PATH=provisioning/KEYS-5B-01/ssh_host_ed25519 \
NEXUSAI_SSH_ADMIN_PUBKEY=$(python3 tools/sign_config.py pubkey-hex --openssh ~/.ssh/id_ed25519.pub) \
NEXUSAI_PIN_VERIFY_PUBKEY=$(python3 tools/sign_config.py pubkey-hex --key .state/keys_bench/pin_signing.pem) \
  make image-orangepi-5b-llm
make flash-orangepi-5b-llm
```

(`image-orangepi-5b-llm` already sets the provisioned FS seed from `.state/fs_key_seed.bin`; the env vars above reach `cargo` through the recipe's `$(MAKE) kernel-bin`.)

**Checks (UART console unless stated; one boot, then one power cycle):**

| # | Command / action | Expected | Failure means |
|---|---|---|---|
| B1 | read the boot log | `key-role ssh-admin-pubkey provisioned (slot 0xd606, build env)`, `key-role pin-manifest-verify provisioned (slot 0xd605, build env)`, `tls-identity: ready scheme=ecdsa_secp256r1_sha256`, `sshd: host key SHA256:<fp> source=provisioned` where `<fp>` = `ssh-keygen -lf provisioning/KEYS-5B-01/ssh_host_ed25519.pub` | env not embedded (check build log) or parser rejects the provisioning tool's key format |
| B2 | `keyroles` | ten `key-role` lines; `ssh-policy-hmac ... provisioned=yes`, `ota-state-hmac slot=0xa501 ... provisioned=yes`, `key-registry locked=yes`, `holder=device_identity status=ready` | registry not locked before services, or seed-derived slots missing (seed gate) |
| B3 | `servers` / `servers diagnose` | `tls-identity: ready`; no `ISSUE tls-identity` | identity lost after boot |
| B4 | LAN host: `openssl s_client -connect <board-ip>:8443 -tls1_3 -CAfile provisioning/KEYS-5B-01/tls_cert.pem </dev/null` | `Verify return code: 0 (ok)`, peer signature type ECDSA; handshake completes on silicon (P-256 signing cost acceptable) | CertificateVerify/cert mismatch on hardware, or HTTPS not started on this image |
| B5 | `sshd start`; LAN host: `ssh -o StrictHostKeyChecking=yes -o UserKnownHostsFile=<file with "<board-ip> " + provisioned host .pub> -o RekeyLimit=4K -v admin@<board-ip> help` | command output; `SSH2_MSG_NEWKEYS received` ≥ 2 in `-v` output; no host-key warning | host key not the provisioned one; re-key broken on silicon |
| B6 | `sshd password short-password` then `sshd password correct-horse-battery-staple` then `sshd password off` | `sshd: password rejected: too-short ...`, `sshd: password updated`, `sshd: password auth disabled` | policy not wired |
| B7 | `net status`, `gmac` | `mac=` is NOT `02:4e:58:41:49:01`; `mac_source=seed-derived`; DHCP lease obtained (router shows the new MAC) | MAC programming order wrong on DWMAC4 (read-back before/after reset) |
| B8 | power-cycle (the `reboot` verb is broken on the 5B — FAULT workstream), repeat B1 fingerprint, B5 (same known_hosts, no warning) and B7 | identical host fingerprint, identical MAC, identical TLS cert fingerprint | stable identity not stable on silicon |
| B9 | `ssh auth add <your 64-hex pubkey>`, `ssh auth save`, power-cycle, `ssh auth list` | key listed after reboot; boot log `nexusai: ssh authorized keys loaded (hmac verified)` | authkeys v2 persistence or boot reload broken on SD-backed EFS2 |

Checks not needing the board (already covered in QEMU): signed-config scenarios (`make test-signed-config`), P-256 and Ed25519 medical listeners, ALPN, KeyUpdate, server-initiated SSH re-key.

## Handoffs and out of scope

- **ROT:** persist the ZTPN/ZTRV manifest counters and C-SIGNEDCONF floors through the hardware monotonic counter (reboot replay of an older signed file is still possible — documented in `signed_conf.rs` and `KEY_ROLES.md`); CA-anchored client-chain validation using `CA_CERT_PEM` + RFC 5280 once TIME exists ([security-crypto-trust-11] remainder); OTP/eFuse-based MAC source (U-Boot `rockchip_setup_macaddr` style cpu-id hash) plugging into `select_mac` as a new `MacSource`; hardware sealing of the TLS/SSH private keys, which are compiled into the per-device image exactly like the FS seed today ([security-crypto-trust-v02]); persisted key revocation (appendix security-crypto-trust-v05); production provisioning of slots 0xD604/0xD605/0xD607 through the OTP ceremony. Note: if ROT changes how the root key is derived, the seed-derived SSH host key and MAC change once — ROT must document that migration.
- **ENT:** add `crate::kernel::rng::require_healthy()?` (C-ENTROPY) to the ephemeral branch of `sshd::load_host_key` and to `sshd::set_password`'s key/salt generation once C-ENTROPY exists.
- **SVC:** SSH idle and pre-auth timeouts ([security-crypto-trust-15] timeout half, [networking-24], [reliability-resilience-13]).
- **EGRESS:** consumes the signed `server-pins.conf` path (KEYS-10) and C-SIGNEDCONF; outbound X.509 path validation ([security-crypto-trust-01]); `baa_signed` default.
- **AGENT / CONSOLE / OTA:** load `/etc/agentic/agent.conf`, console auth config and OTA policy through `signed_conf::load_verified(path, KeyRole::ConfigVerify)`; OTA consumes `KeyRole::OtaVerify`/`OtaStateHmac` (C-KEYROLES).
- **EFS2:** `/etc` write protection for SFTP (`sftp.rs normalize_path` has no confinement) and Python `FsWrite` as defence in depth — signatures already stop policy tampering, but deletion (fail-closed DoS) remains possible.
- **TRUTH:** HANDBOOK claims a `/etc/agentic/peer-pins.conf` loader (lines 871, 1476) that does not exist in `src/`; correct the text (KEYS-14 records the rule that any future loader must be signed). Owns `ucf_export.py --check` (C-UCFCHECK).
- **CI:** add `test-ssh-identity`, `test-ssh-rekey`, `test-signed-config` and `test-medical-e2e` (both `TLS_IDENTITY_ALG`) to the Linux QEMU job, `python3 tests/python/test_sign_config.py` to the Python job, and `fuzz/fuzz_targets/tls_hello_ext.rs` to `fuzz-nightly.yml`. `security.rs` is now mounted for real in the host suite (no audit shim needed).
- **COMPLY:** add a hazard / anomaly-log entry for the slot-0xD604 disclosure and the rotation record.
- **Out of scope, deliberately:** TLS session resumption/0-RTT (not needed), `record_size_limit`, SNI-based certificate selection or enforcement (single identity per device; SNI is captured for audit only), SMART-on-FHIR server-side token validation ([security-crypto-trust-18], MED).

## Open decisions for the owner

1. **Keep 0xD604 as the OTA verify slot?** Recommendation: yes — OTA manifests and `tools/sign_ota_manifest.py`/`sign_boot_image.py` carry `key_id` 0xD604; keeping it avoids re-signing fixtures while every other role moves out.
2. **SSH password verifier: keyed HMAC vs PBKDF2-600k (UCF CR-004).** Recommendation: keyed HMAC (KEYS-8). The password is RAM-only, so PBKDF2 adds no offline-cracking protection, and ~1 s per remote guess on the single cooperative core is an unauthenticated DoS amplifier. Revisit once SVC moves auth off the main loop.
3. **RSA floor 2048 vs 3072.** Recommendation: 2048 for verification (KEYS-1) — Azure OpenAI and most public endpoints present 2048-bit RSA leaves; 3072 remains the rule for any RSA signing key.
4. **`ca_cert_pem`: keep as reserved (build warning) or delete the field.** Recommendation: keep reserved until ROT delivers CA-anchored mTLS; deleting it would break existing provisioning bundles.
5. **HIPAA override: compile-time feature only, or also a signed override on production images.** Recommendation: feature only (KEYS-10) — a signed "HIPAA off" on a clinical image has no legitimate use and would make the signing key a HIPAA kill-switch.
6. **Device-side `zt scope` persistence disabled (must be signed offline, like pins).** Recommendation: accept — scopes grant PHI access (FHIR read) and belong to the same signer as the pin manifest.
7. **Developer QEMU flows (`make run-llm-azure`) now ignore unsigned pin files on the default HIPAA build.** Recommendation: document `DEV_FEATURE=dev-config-overrides` / `NEXUSAI_PIN_SIGNING_KEY` rather than defaulting the dev feature on anywhere, so no default build accepts unsigned policy.
8. **SSH host key with no `ssh_host_key` but a provisioned seed: seed-derived vs refuse to start.** Recommendation: seed-derived (stable, unique per device, no extra provisioning step); `ssh_host_key` remains the production-gate item so the key can be distributed to operators' `known_hosts` before first contact.
