# USB export certificate mode + automatic drive (Plan B) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A third USB export mode, `cert`: every released recording becomes one CMS `.p7m` file encrypted to the department / workstation certificates AND the recovery certificate from the board's verified trust bundle, with neutral file names, an encrypted index, and a drive that appears on plug-in with no sign-in. Standard tooling (`openssl cms -decrypt`, OpenSSL 3.0+) opens the files; any registered key or the recovery key opens them.

**Architecture:** Two new pure leaves — `cms_env.rs` (DER encoder for one `ContentInfo { AuthEnvelopedData }` with N recipients, exact total length, GCM keystream at any offset, GHASH tag state fed in order) and `x509_cert_info.rs` (issuer + serial DER, validity, keyUsage, SHA-256 fingerprint; SPKI via the existing `x509_spki`). `usb_export` glue takes recipients ONLY from Plan A's `cert_bundle_svc`, wraps a random per-file content key once per recipient at prepare time, and starts sign-in-free sessions in `cert` mode. Plan A supplies `recipients()`, `revoked_serials()`, `bundle_valid_now()` and the `cert load` path the tests use.

**Tech Stack:** Rust 1.95 (`no_std` kernel), existing crates `rsa` 0.9 (public-key only), `p256` 0.13 (`ecdh`), `aes-gcm` 0.10, `aes` 0.8, `sha2` 0.10, `hkdf` 0.12; `ctr` + `ghash` promoted to direct deps (already in the lockfile via `aes-gcm` — pin to the locked versions). OpenSSL 3 host tooling for fixtures and interop, QEMU harness, cargo-fuzz.

**Spec:** `docs/superpowers/specs/2026-11-24-usb-export-certificate-mode-design.md` (whole), AS AMENDED BY `docs/superpowers/specs/2026-11-24-certificate-service-design.md` sections "Board changes to the USB certificate mode", "Delivery", and "Calls made after the builder check" 2, 5, 6, 7. Plan C (server) / D (online check-in) follow; Plan A (`docs/superpowers/plans/2026-11-24-cert-bundle-board.md`) is LANDED and REVIEWED — build on its real interfaces, do not redesign them.

## Global Constraints

- CMS `AuthEnvelopedData` (RFC 5083) with AES-256-GCM (RFC 5084); acceptance = `openssl cms -decrypt` (OpenSSL 3.0+) for BOTH key types and the recovery key. macOS LibreSSL is accepted not to work (spec "Approaches").
- RSA certificate → `KeyTransRecipientInfo`, RSAES-OAEP with SHA-256 (MGF1-SHA-256, RFC 8017 / RFC 4055), `issuerAndSerialNumber`; modulus 2048–4096 bits; board does PUBLIC-key operations only.
- P-256 certificate → `KeyAgreeRecipientInfo`, ephemeral-static ECDH (`dhSinglePass-stdDH-sha256kdf-scheme`, RFC 5753) + `id-aes256-wrap` (RFC 3394); originator is the ephemeral public key (no originator certificate).
- Every file AND `INDEX.p7m` is encrypted to ALL usable recipients; the recovery recipient is ALWAYS among them — a file no recovery key can open is a failure even if it "works".
- No private key on the board, ever. Per-file random 32-byte content key + 12-byte IV from the kernel RNG, wrapped at prepare time, RAM-only, zeroized at session end (same lifetime discipline as the AE-2 keys; `usb_export` already zeroizes on drop).
- Recipients come ONLY from the verified bundle (`cert_bundle_svc::recipients()`); the earlier spec's `usb export cert add` store (`usb_export_certs.conf`) is DROPPED — a lab-only add path is a non-goal for this plan.
- Session-start recipient filtering: skip recipients whose certificate is expired / not-yet-valid (clock is set in cert mode, so always checked) or whose serial is in `cert_bundle_svc::revoked_serials()`; skipped recipients get a status note; the session is REFUSED if the recovery certificate or EVERY workstation certificate is unusable.
- `usb export mode cert --by <admin> …` is refused unless the clock is set (`wallclock::now_unix_secs().is_some()`), `cert_bundle_svc::bundle_valid_now()`, and the filtered recipient set still has ≥ 1 workstation + exactly 1 recovery. An expired bundle refuses with `bundle expired — load a new bundle` (spec "Delivery"). Note: `raise_floor` alone does NOT set the clock — `now_unix_secs()` stays `None` without a time anchor; cert mode therefore genuinely requires NTP / `time set`.
- Cert mode serves the `released` scope ONLY (same forcing as `Encrypted` today); `rec export` keeps requiring a signed-in Admin or Clinician; `encrypted` and `plain` modes keep their sign-in EXACTLY as today.
- Automatic drive: with sharing enabled + mode `cert` + transport `msc`, plugging a PC starts a session with NO sign-in window; board shows `Sharing encrypted files (certificate mode)`. Session limits unchanged: `IDLE_S = 600`, `MAX_S = 3600`, unplug ends; `PREPARE_MAX_S = 1800` covers the GHASH prepare pass exactly as the AE-2 one (≤ 4 MiB per `tick`).
- Neutral names `NX-0001.p7m`, `NX-0002.p7m`, … plus `INDEX.p7m` (encrypted CSV `file,recording,size,sha256,released_by,released_at`, to the same recipients). Without a registered key a PC sees only neutral names and sizes — no recording names, sha256 values or keys in the clear anywhere on the volume.
- Sizes are known up front (`exfat_view` requirement) and reads are random-access by offset (`zip_aes` requirement) — GCM = CTR + GHASH keeps both; the tag is computed in one ordered prepare pass.
- Certificate DER ≤ 8192 bytes; at most 16 recipients (15 workstation + 1 recovery, from Plan A); `keyUsage`, when present, must allow `keyEncipherment` (RSA) / `keyAgreement` (EC); certificates with other key types are skipped at session start.
- Feature gating: cert mode is compiled only with `all(feature = "usb-mtp", feature = "cert-bundle")`; the `ExportMode::Cert` discriminant and settings codec must exist regardless (settings record `NXUSBX02` gains the new mode value without breaking existing files — add `NXUSBX03` only if the layout changes).
- Audit: mode change is a `ConfigChange` row; every cert-mode session start records `actor=auto(cert)` plus the recipients' SHA-256 fingerprints; all other `USB_EXPORT` rows unchanged. Content keys, content-key halves, and plaintext never appear in any log.

## Review Focus

1. No path produces a file or index without the recovery recipient — including recovery expired/revoked mid-list, or a bundle with only a recovery certificate (must refuse: no workstation).
2. Metadata leakage: a volume read with NO key shows only `NX-*.p7m` names and sizes; `INDEX.p7m` is ciphertext; check directory entries, and that no plaintext name/sha256 leaks into any log line on the PC side.
3. Random-access reads (512-byte sectors, unaligned offsets, reverse order) return byte-identical output to sequential encryption; GHASH tag verifies when the prepare pass is chunked and when the session is interrupted and restarted (prepare restarts cleanly).
4. Session-start filtering: expired workstation skipped with a note, remaining ones still work; expired/revoked recovery → session refused; all workstations expired → refused; serial in the bundle's revoked list → skipped.
5. Sign-in bypass exists ONLY in cert mode: `encrypted`/`plain` still demand sign-in; a cert-mode auto session audits `actor=auto(cert)` + fingerprints; unplug still ends the session and zeroizes keys.
6. CMS interop: OpenSSL decrypts with each workstation key AND the recovery key; a WRONG key fails the GCM tag (no silent garbage plaintext).

---

### Task 1: `cms_env` — DER + GCM streaming

**Files:**
- Create: `src/kernel/cms_env.rs`, `tests/cms_env_tests.rs`
- Modify: `Cargo.toml` (direct deps `ctr`, `ghash` pinned to the lockfile versions; `[[test]] cms_env_tests` with `required-features = ["host-unit-tests"]` mirroring `barcode_tests`), `src/kernel/mod.rs` (`#[cfg(feature = "usb-mtp")] pub mod cms_env;`)

**Interfaces:**
- Produces:
  - `pub struct RecipientInfo { pub der: Vec<u8> }` — an opaque, already-encoded `RecipientInfo` (Task 2 builds these; cms_env never does recipient crypto).
  - `pub struct Layout { pub header_len: u64, pub content_start: u64, pub tag_start: u64, pub total_len: u64 }`
  - `pub fn layout(plain_len: u64, recipients: &[RecipientInfo]) -> Option<Layout>` — exact total size from `(plaintext_len, recipients)`, DER length-of-length included.
  - `pub fn header(plain_len: u64, recipients: &[RecipientInfo]) -> Vec<u8>` — everything before the ciphertext: `ContentInfo`, `AuthEnvelopedData` (originatorInfo absent), all `RecipientInfo`s, `EncryptedContentInfo` with `id-aes256-GCM` + `GCMParameters` (12-byte nonce, tag length 16).
  - Review interface amendment (2026-11-24): `header(plain_len, recipients, iv: &[u8; 12])` encodes the IV directly (no nonce patching) and returns an empty Vec for an invalid recipient set, `plain_len > MAX_CONTENT_LEN`, or size overflow.
  - `pub fn apply_keystream(key: &[u8; 32], iv: &[u8; 12], offset: u64, buf: &mut [u8])` — GCM CTR at ANY plaintext offset (counter starts at 2 for content, J0 = IV ‖ 1).
  - `pub struct TagState` — `new(key, iv)`, `update(&mut self, ciphertext: &[u8])` in order, `finish(self) -> [u8; 16]` (GHASH over ciphertext + lengths block, masked with E(K, J0)).
  - `pub fn tag(key: &[u8; 32], iv: &[u8; 12], ciphertext: &[u8]) -> [u8; 16]` convenience wrapper.
- No FS, no RNG, no recipient key handling in this module.

- [x] **Step 1: Write `tests/cms_env_tests.rs`** — `layout_accounts_for_der_length_of_length` (boundary plaintext lengths 0, 1, 255, 256, 65535, 65536 and 1 vs 16 recipients); `header_is_golden` (one fixed 2-recipient fixture, exact byte compare against an OpenSSL-produced AuthEnvelopedData header); `random_access_matches_sequential` (encrypt 1 MiB sequentially vs 512-byte / 4096-byte / unaligned / reverse-order offset reads of the same stream); `tag_over_chunked_feeds_matches_whole` (every split point of a 4 KiB ciphertext); `empty_plaintext_tag_is_gcm_of_empty` (known-answer from the `aes-gcm` crate).
- [x] **Step 2:** `cargo test --locked --target <host> --test cms_env_tests` → FAIL.
- [x] **Step 3: Implement** `cms_env.rs` per the Interfaces block. Share the CTR seek approach with `zip_aes::ctr_apply` (same `ctr` crate idiom); GHASH via the `ghash` crate. Keep the module `no_std` + `alloc`, no unsafe.
- [x] **Step 4:** same command → PASS; `cargo check --target aarch64-unknown-none --features usb-mtp` and `--no-default-features` → OK; `cargo fmt --check`.
- [x] **Step 5: Commit** `usb: cms_env — AuthEnvelopedData DER + GCM streaming`.

### Task 2: `x509_cert_info` + recipient wrapping + OpenSSL interop

**Files:**
- Create: `src/kernel/x509_cert_info.rs`, `tools/cms_check.py`, `tests/x509_cert_info_tests.rs`
- Modify: `src/kernel/mod.rs`, `Cargo.toml` (`[[test]] x509_cert_info_tests`), `crates/nxcert-bundle` NOTHING (Plan A stays untouched)

**Interfaces:**
- Produces:
  - `pub struct CertInfo { pub issuer_der: Vec<u8>, pub serial: Vec<u8>, pub not_before: u64, pub not_after: u64, pub key_usage: Option<u16>, pub fingerprint: [u8; 32], pub spki: Spki }`
  - `pub enum Spki { Rsa { modulus: Vec<u8>, exponent: u32 }, P256 { point: [u8; 65] } }`
  - `pub fn parse(cert_der: &[u8]) -> Option<CertInfo>` — DER only, ≤ 8192 bytes, bounds-checked, no panics; SPKI extraction via the existing `x509_spki::{parse_rsa_spki, parse_p256_spki}`.
  - `pub fn key_usage_allows(info: &CertInfo) -> bool` — absent keyUsage = allowed; present must carry `keyEncipherment` (RSA) or `keyAgreement` (P-256).
  - `pub fn rsa_wrap(recipient: &CertInfo, content_key: &[u8; 32], rng: &mut impl RngCore) -> Option<RecipientInfo>` — RSAES-OAEP-SHA-256, `issuerAndSerialNumber` from the cert.
  - `pub fn p256_wrap(recipient: &CertInfo, content_key: &[u8; 32], rng: &mut impl RngCore) -> Option<RecipientInfo>` — ephemeral-static ECDH → X9.63/SP-800-56A single-step SHA-256 KDF over `ECC-CMS-SharedInfo` → AES-256 key wrap (RFC 3394, on the `aes` crate).
  - Both live in a new `src/kernel/cms_recipients.rs` (pure leaf + `alloc`; the RNG is caller-supplied so host tests are deterministic and the kernel passes `rng::getrandom`).
- `tools/cms_check.py` — builds a full `.p7m` for an RSA recipient, a P-256 recipient and a recovery recipient (mixed list), then `openssl cms -decrypt` with EACH private key; asserts plaintext equality and that a wrong key fails. Fixture keys/certs are generated with the host `openssl` CLI into a temp dir.

- [x] **Step 1: Write the tests** — `x509_cert_info_tests.rs`: `parse_openssl_fixtures` (RSA-2048, RSA-4096, P-256 certs made by `tools/cms_check.py --fixtures-only`); `validity_and_key_usage_extracted` (UTCTime AND GeneralizedTime forms); `oversized_and_garbage_der_is_none`; `key_usage_gate` (RSA without keyEncipherment refused, EC without keyAgreement refused, absent allowed). Recipient tests (in `tests/cms_env_tests.rs` or a new `cms_recipients` section of `x509_cert_info_tests.rs`): `rsa_wrap_openssl_roundtrip`, `p256_wrap_openssl_roundtrip` driven through `tools/cms_check.py`.
- [x] **Step 2:** `cargo test --locked --target <host> --test x509_cert_info_tests` → FAIL.
- [x] **Step 3: Implement** `x509_cert_info.rs` + `cms_recipients.rs`.
- [x] **Step 4:** tests PASS; `python3 tools/cms_check.py` (full interop: RSA + P-256 + recovery + wrong-key) → PASS; bare-metal checks with `--features usb-mtp,cert-bundle` and `--no-default-features` → OK; `cargo fmt --check`.
- [x] **Step 5: Commit** `usb: x509_cert_info + RSA-OAEP / P-256 ECDH recipient wrapping (OpenSSL interop)`.

Task 2 implementation notes (orchestrator rulings, 2026-11-24):
- `CertInfo.serial` contains only the canonical certificate serial INTEGER's content octets; `issuer_der` is the complete issuer Name TLV. `cms_recipients` re-wraps the serial as a DER INTEGER and uses the issuer TLV verbatim.
- The Rust tests assemble complete `.p7m` objects with `cms_env` and the recipient wrappers. `tools/cms_check.py --fixtures-only <dir>` generates all keys/certificates into a caller-owned temporary directory; `--decrypt-only <dir>` performs the OpenSSL success/wrong-key assertions. With no arguments the tool creates a temporary fixture directory and drives `mixed_recipient_openssl_interop` through `cargo test --locked --target aarch64-apple-darwin` (`CMS_CHECK_HOST_TARGET` overrides the host triple). No private key is committed.
- Both wrap functions require `RngCore + CryptoRng`, as the RSA and P-256 crates require; host tests use seeded `StdRng`. Direct `rand_core = 0.6.4` and dev `rand = 0.8.6` match the lockfile.
- `aes256_wrap_rfc3394_known_answer` pins the RFC 3394 256-bit-KEK vector. The parser is `no_std` + `alloc`, forbids unsafe code, bounds every DER access, and is fuzz-ready for Task 5.
- The interop tool selects OpenSSL 3 explicitly (`CMS_CHECK_OPENSSL`, Homebrew `openssl@3`, then PATH); it rejects LibreSSL and other major versions.

### Task 3: `usb_export` cert mode — recipients from the bundle, session gating

**Files:**
- Modify: `src/kernel/usb_export_rules.rs` (`ExportMode::Cert`, settings codec, `cert` scope = Released), `src/kernel/usb_export.rs` (mode gate, recipient filtering, per-file key wrapping at prepare, zeroize), `src/kernel/usb_export_cli.rs` (`usb export mode cert` + refusal texts), `src/kernel/usb_role.rs` / `usb_role_svc.rs` (auto-start hook where the sign-in window is triggered today — find it, do not invent a second path)
- Test: `tests/real_modules.rs` (mount the new pure rules/filter helpers via `#[path]`)

**Interfaces:**
- Consumes: `cert_bundle_svc::{recipients, revoked_serials, bundle_valid_now, Recipient}`; Task 1 `cms_env`; Task 2 `x509_cert_info` + `cms_recipients`.
- Produces:
  - `ExportMode::Cert`; `usb export mode cert` refuses with named reasons: `cert mode needs the clock set`, `no trust bundle — cert load first`, `bundle expired — load a new bundle`, `no usable workstation certificate`, `no usable recovery certificate`.
  - Pure helper (host-tested): `pub fn usable_recipients(all: &[Recipient], revoked: &[Vec<u8>], now: u64) -> (Vec<UsableRecipient>, Vec<SkipNote>)` where `UsableRecipient { name, kind, info: CertInfo, fingerprint: [u8; 32] }` and `SkipNote { name, reason: Expired | NotYetValid | Revoked | KeyUsage | Unsupported }`; exactly-one-recovery and ≥1-workstation enforced by the caller's gate on this result.
  - Session preparation: for each released file, `content_key`/`iv` drawn once, `layout()` + `header()` computed, per-recipient `RecipientInfo` wrapped ONCE at prepare time and reused for every read; content keys zeroized at session end (extend the existing drop/zeroize path).
  - Review constraint (2026-11-24): session preparation must refuse files larger than `cms_env::MAX_CONTENT_LEN` early, before recipient wrapping or CMS preparation.
  - Session-start audit: `USB_EXPORT` row with `actor=auto(cert)` (auto sessions) and every recipient fingerprint (first 16 hex, same shape as `cert status`).

- [x] **Step 1: Write host tests** in `tests/real_modules.rs`: `usable_recipients_skips_expired_revoked_bad_usage` (each `SkipNote` reason), `usable_recipients_requires_one_recovery_and_one_workstation` (recovery-only list, workstation-only list, empty list), `bundle_expired_refusal_text`, `settings_codec_roundtrip_with_cert_mode` (old `NXUSBX02` files still load).
- [x] **Step 2:** `cargo test --locked --target <host> --test real_modules usb_cert` → FAIL.
- [x] **Step 3: Implement** the mode gate, filtering, prepare-time wrapping, zeroize, audit.
- [x] **Step 4:** host tests PASS; full `real_modules` no regressions; bare-metal checks with `--features usb-mtp,cert-bundle` and `--no-default-features` → OK; `cargo fmt --check`.
- [x] **Step 5: Commit** `usb export: cert mode — bundle recipients, session gating, per-file CMS wrapping`.

### Task 4: Automatic drive + neutral names + encrypted index

**Files:**
- Modify: `src/kernel/usb_export.rs` (auto session start from the plug-in path, neutral naming, `INDEX.p7m` generation, `actor=auto(cert)`), `src/kernel/exfat_view.rs` (only if the neutral-name mapping needs it), `src/kernel/usb_msc_transport.rs` (only if the auto-start readiness path needs it), `src/kernel/usb_share_ui.rs` (skip the sign-in window in cert mode ONLY)
- Test: `tests/real_modules.rs`

**Interfaces:**
- Produces:
  - Auto-start: with `sharing_enabled && mode() == Cert && transport == Msc`, the plug-in path starts a session with NO `VerifiedUser` / sign-in window; board line `Sharing encrypted files (certificate mode)`; any failure of the session gate leaves the drive ABSENT and writes a status note + Denied audit row (fail closed, no unencrypted fallback).
  - Naming: `NX-0001.p7m`, `NX-0002.p7m`, … in manifest order, plus `INDEX.p7m`; pure helper (host-tested) `pub fn neutral_name(index: usize) -> String` and `pub fn index_csv(entries: &[IndexEntry]) -> String` with RFC-4180 quoting (fields: `file,recording,size,sha256,released_by,released_at`).
  - `INDEX.p7m` is built with the SAME recipient set and the same prepare/zeroize discipline as the recordings.
  - `encrypted` / `plain` modes: the sign-in window and session flow are byte-for-byte unchanged.
  - Review ruling (binding): only cert+MSC auto-starts without sign-in. Cert+MTP sessions keep the authenticated sign-in flow, so Task 3's blanket cert attach suppression MUST be narrowed in this task to the MSC path only.

- [x] **Step 1: Write host tests**: `neutral_names_are_sequential_and_stable`, `index_csv_escapes_commas_quotes_newlines`, `cert_mode_auto_session_needs_no_user`, `other_modes_still_require_sign_in`.
- [x] **Step 2:** → FAIL.
- [x] **Step 3: Implement.**
- [x] **Step 4:** host tests PASS; bare-metal checks → OK; `cargo fmt --check`.
- [x] **Step 5: Commit** `usb export: automatic cert-mode drive, neutral names, encrypted INDEX.p7m`.

### Task 5: QEMU scenario, fuzz target, docs

**Files:**
- Create: `tools/qemu_harness/scenarios/usb_cert.py`, `fuzz/fuzz_targets/x509_cert_info.rs`, `docs/evidence/board/2026-11-xx-usb-cert-g5.md`
- Modify: `Makefile` (`test-usb-cert`), `fuzz/Cargo.toml` (`[[bin]] x509_cert_info`), `.github/workflows/fuzz-nightly.yml` (if it enumerates targets), `HANDBOOK.md` (cert mode + the lost-certificate recovery procedure), `AGENTS.md` (new leaves + `make test-usb-cert` + fuzz target)

**Interfaces:**
- Consumes: Plan A's `mkbundle` + `cert load` (the bundle carries the test recipients), Task 3/4 cert mode, the `test-usb-msc` in-kernel Bulk-Only loopback idioms, `tools/cms_check.py` OpenSSL decrypt helpers.
- Task 4 review follow-up: cert+MTP `open_object`/`stream_object` failure arms must prove manifest-known recording and `INDEX.p7m` failures tear down with an object-named note + Denied row, while arbitrary UNKNOWN host handles retain ordinary invalid-handle behavior and leave the session live.

- [x] **Step 1: Write the scenario.** `make test-usb-cert` generates in `.state/usb-cert-test/`: an RSA-2048 workstation keypair+cert, a P-256 workstation keypair+cert, a recovery keypair+cert (host `openssl`), root/signer bundle keys via `mkbundle`, and a bundle whose recipients are those three certificates (workstation/workstation/recovery); builds the kernel with the test root + tenant/group env (Plan A idiom, `$(HOST_TARGET)` for mkbundle); stages the bundle and two recordings. Boot asserts: `usb export mode cert` BEFORE `cert load` is refused; after `cert load` it succeeds; `rec export` still demands a signed-in user; the auto session starts with no sign-in; the drive exposes ONLY `NX-0001.p7m`, `NX-0002.p7m`, `INDEX.p7m`; the loopback dumps the three files to the host; host `openssl cms -decrypt` opens EVERY file with EACH of the three private keys (9 decryptions) and the plaintext matches the staged recordings; `INDEX.p7m` decrypts to CSV rows naming the two recordings with size/sha256; audit shows `actor=auto(cert)` + fingerprints and the release rows. Negative arm: a fourth, unregistered key fails decryption (GCM tag).
- [x] **Step 2:** `make test-cert-bundle` (Plan A) still PASSES; `make test-usb-cert` → FAIL before, PASS after.
- [x] **Step 3: Fuzz target** `x509_cert_info`: `parse` on arbitrary bytes, never panics; `cd fuzz && cargo fuzz run x509_cert_info -- -max_total_time=60` → no crash.
- [x] **Step 4: Docs** — HANDBOOK cert-mode paragraph + recovery procedure (offline recovery key, re-copy originals to a newly enrolled certificate, retired recovery keys kept); AGENTS.md entries; G5 checklist doc (Mac + Windows + Linux decrypt, lost-key drill — all board-pending, marked as such); `cargo test --locked --target <host> --test kernel_unit_tests handbook` → PASS.
- [x] **Step 5: Commit** `usb cert mode: QEMU scenario, fuzz target, docs`.

Task 5 implementation notes (2026-11-25): fault-injection-only hooks in
`usb_export.rs`/`usb_export_cli.rs` drive the real attach, direct MTP
open/stream, CMS-object-loss, unplug and SCSI-eject paths in QEMU; they are
never in default images. The scenario checks both audit.log generations and
asserts the sanitized `auto_cert_` serialized actor plus the canonical
`auto(cert)` live-session owner. exFAT keeps its established sorted directory
layout; the assertions pin NX numbering in recording-manifest order instead.
The clock-unset gate is host-test-only here because PL031 supplies a valid RTC
anchor. Unhooked FS/GHASH/exFAT fault and long-timer arms, interrupted
preparation and reverse reads remain explicitly recorded host-test/source
review coverage gaps in the scenario and SDD ledger, not claimed QEMU evidence.


## Notes for the runner (from Plan A's execution)

- The tree carries other people's uncommitted work (GUI entries in `Makefile` / `AGENTS.md` and more) — stage only your own hunks; `Makefile` recipes must use `$(HOST_TARGET)`, never a literal triple.
- Plan A's SDD ledger is `.superpowers/sdd/2026-11-24-cert-bundle-board/progress.md`; keep Plan B's own `.superpowers/sdd/2026-11-24-usb-cert-mode/` the same way (briefs, RED/GREEN logs, review verdicts, rulings with cost-if-wrong).
- Plan A rulings that bind this plan too: bundle files are kernel-only (`fs_write_policy::KERNEL_ONLY_PATHS` incl. rename/delete); any new operator read/write verb gates through `fs_acl`; `cert_bundle_svc::verify` stack scratch is core-0-only — CMS prepare/wrap runs on the same core-0 console/pump paths, keep it there.
- Board gates G1–G4 of the USB drive work are already board-pending; G5 (this plan) is board-pending by construction — do not claim board verification in any doc.
