# Certificate trust bundle (library + board offline load) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A signed per-hospital trust bundle format shared by server and kernel, and a board that verifies, stores and applies it offline (`cert load`), exposing the recipient list later plans consume.

**Architecture:** New `no_std` workspace crate `crates/nxcert-bundle` (format, encoder behind `alloc`, zero-copy parser, root → signer → bundle verification through a caller-supplied `SigVerify`). A dev CLI example in the crate makes test roots, signer certificates and bundles (the server in plan C reuses the same encoder). Kernel glue `kernel/cert_bundle_svc.rs` verifies with the existing Ed25519 + ML-DSA-65 code, persists under `/etc/agentic`, restores at boot, and serves `cert status|load`.

**Tech Stack:** Rust 1.95 (`no_std` crate, kernel), ed25519-dalek 2, ml-dsa 0.1 (kernel `pqc_sig`), QEMU harness (Python), cargo-fuzz.

**Spec:** `docs/superpowers/specs/2026-11-24-certificate-service-design.md` (sections "Trust bundle", "Delivery → Offline", "Calls made after the builder check" 1, 2, 5, 7). Plan B/C/D follow (see Roadmap).

## Roadmap (one plan each, written after the previous one lands)

- **A (this plan):** `nxcert-bundle` + board offline `cert load`.
- **B:** USB export `cert` mode — `cms_env.rs` (AuthEnvelopedData, AES-256-GCM, RSA-OAEP / P-256 ECDH recipients), `x509_cert_info.rs`, neutral names + `INDEX.p7m`, automatic drive; recipients from plan A's `cert_bundle_svc::recipients()`.
- **C:** `server/certsvc` — tenants, roles, policy, portal, CSR checks, OpenBao signing, bundle builder/signer, board API, docker-compose dev stack.
- **D:** board online check-in (mTLS, 6 h + boot) and the end-to-end QEMU run against the dev stack.

## Global Constraints

- Bundle signature: hybrid Ed25519 + ML-DSA-65 (pure mode, empty context), BOTH must verify; sizes 32/64 and 1952/3309 bytes (`pqc_sig::MLDSA65_*`).
- Trust chain: compiled-in root public keys → signer certificate (validity ≤ 1 year, key id, `revokes_below`) → bundle. Root private key never on the board or the server.
- Board accepts a bundle only if: signatures verify; tenant id AND group id match the provisioned ones; `seq` > stored seq; exactly one recovery recipient; at most 16 recipients; when the clock is set, `issued_at ≤ now + 86400` and `now < not_after`, and the signer certificate is within its validity.
- Signer revocation: board keeps `max(revokes_below)` ever seen and refuses signer key ids below it.
- `issued_at` raises the clock floor (`wallclock::raise_floor`) only when the clock is unset or `issued_at ≤ now + 86400`.
- Limits: bundle file ≤ 256 KiB; certificate DER ≤ 8192 bytes; recipient name 1..=32 UTF-8 bytes, no control characters, unique within a bundle; serial ≤ 20 bytes.
- Crate: `no_std`, `#![forbid(unsafe_code)]`, no dependencies in the library (`alloc` feature only for the encoder), `license = "GPL-2.0-only"`, `publish = false`.
- Store: `/etc/agentic/cert_bundle.bin` and `/etc/agentic/cert_bundle.state`, kernel-written only (operator ACL keeps `/etc` read-only); every accept/refusal is an audit row (`ConfigChange`, resource `cert_bundle`).
- No private key, no PHI on the console: `cert status` prints names, kinds, SHA-256 fingerprints, validity, seq.

## Review Focus

1. `cert load` on a board whose clock is unset — expiry checks skipped, rollback and signatures still enforced, floor raised (Task 4 test `load_with_unset_clock_*`).
2. A garbage or oversized file at `cert load` — refused before any allocation beyond 256 KiB (Task 4 `oversized_file_refused_without_reading`).
3. Power loss between writing state and bundle — boot re-verifies the stored bundle with the stored state and never ends with a lower `revokes_below` (Task 4 `boot_restore_*`).
4. Duplicate recipient names / two recovery entries / 17 recipients — refused with a named reason (Task 2 tests).
5. A bundle for the right tenant but another group — refused `WrongGroup` (Task 2 and the QEMU scenario).

---

### Task 1: Crate, format, encoder, parser

**Files:**
- Create: `crates/nxcert-bundle/Cargo.toml`, `crates/nxcert-bundle/src/lib.rs`, `crates/nxcert-bundle/src/format.rs`, `crates/nxcert-bundle/src/encode.rs`, `crates/nxcert-bundle/src/parse.rs`
- Create: `crates/nxcert-bundle/tests/roundtrip.rs`
- Modify: `Cargo.toml` (workspace member, optional dep + feature `cert-bundle = ["dep:nxcert-bundle", "ota-pqc"]`, add `cert-bundle` to `default`)

**Interfaces:**
- Produces (all little-endian, domain-separated):
  - File = `b"NXCB0001"` ‖ `u32 len(signer)` ‖ signer ‖ `u32 len(body)` ‖ body ‖ `ed25519_sig[64]` ‖ `mldsa65_sig[3309]`.
  - Signer = `key_id u32` ‖ `not_before u64` ‖ `not_after u64` ‖ `revokes_below u32` ‖ `ed25519_pk[32]` ‖ `mldsa65_pk[1952]` ‖ `root_ed25519_sig[64]` ‖ `root_mldsa65_sig[3309]`; root signs `b"NXCB-SIGNER-v1" ‖ <the fields before the signatures>`.
  - Body = `tenant[16]` ‖ `group[16]` ‖ `seq u64` ‖ `issued_at u64` ‖ `not_after u64` ‖ `ca: u16 n, n × (u16 len, der)` ‖ `recipients: u8 n, n × (u8 kind {1 workstation, 2 recovery}, u8 name_len, name, u16 len, der)` ‖ `revoked: u16 n, n × (u8 len, serial)` ‖ `identities: u16 n, n × (u8 len, board_serial ascii, u16 len, der)`.
  - Bundle signature message = `b"NXCB-BUNDLE-v1" ‖ key_id u32 ‖ body`.
  - `pub struct SignerFields { key_id: u32, not_before: u64, not_after: u64, revokes_below: u32, ed25519_pk: [u8;32], mldsa65_pk: [u8;1952] }`
  - `pub struct BodyFields<'a> { tenant: [u8;16], group: [u8;16], seq: u64, issued_at: u64, not_after: u64, ca: &'a [&'a [u8]], recipients: &'a [RecipientIn<'a>], revoked: &'a [&'a [u8]], identities: &'a [(&'a str, &'a [u8])] }`, `pub struct RecipientIn<'a> { kind: Kind, name: &'a str, der: &'a [u8] }`, `pub enum Kind { Workstation, Recovery }`
  - `#[cfg(feature = "alloc")] pub fn signer_message(f: &SignerFields) -> Vec<u8>`, `encode_signer(f, root_ed: &[u8;64], root_ml: &[u8;3309]) -> Vec<u8>`, `encode_body(b: &BodyFields) -> Result<Vec<u8>, Refusal>`, `bundle_message(key_id: u32, body: &[u8]) -> Vec<u8>`, `assemble(signer: &[u8], body: &[u8], ed: &[u8;64], ml: &[u8;3309]) -> Vec<u8>`
  - `pub fn parse(file: &[u8]) -> Result<Parsed<'_>, Refusal>` (structure only, no signatures) with `Parsed { signer: Signer<'_>, body: Body<'_>, body_bytes: &[u8], ed_sig: &[u8;64], ml_sig: &[u8;3309] }` and iterators `Body::recipients()`, `ca()`, `revoked()`, `identities()`.
  - `pub enum Refusal { TooLarge, BadMagic, Truncated, Malformed, SignerSig, SignerExpired, SignerRevoked, BundleSig, WrongTenant, WrongGroup, Rollback, Expired, IssuedInFuture, RecoveryCount, TooManyRecipients, DuplicateName, BadName, CertTooLarge }` with `pub fn label(self) -> &'static str` (kebab-case, e.g. `"wrong-group"`).
  - Constants: `MAX_FILE = 262_144`, `MAX_CERT = 8192`, `MAX_RECIPIENTS = 16`, `MAX_NAME = 32`, `MAX_SERIAL = 20`, `FUTURE_SLACK_S = 86_400`.

- [x] **Step 1: Write `tests/roundtrip.rs`** — `encode_then_parse_returns_every_field` (two CA certs, 1 workstation + 1 recovery recipient, 2 revoked serials, 1 identity; every field equal after `parse`), `trailing_byte_is_malformed`, `every_truncation_is_truncated` (each prefix length of a valid file → `Truncated` or `Malformed`, never panic), `file_over_max_is_too_large` (`MAX_FILE + 1` zero bytes → `TooLarge` before any other check), `encoder_refuses` 17 recipients / name of 33 bytes / name with `\n` / duplicate names / cert of 8193 bytes (`TooManyRecipients`, `BadName`, `BadName`, `DuplicateName`, `CertTooLarge`).
- [x] **Step 2:** `cargo test -p nxcert-bundle --features alloc --target <host>` → FAIL (crate missing).
- [x] **Step 3: Implement** the crate per the Interfaces block. Parser: bounds-checked cursor over `&[u8]`, no allocation; the parser enforces the same name/cert/count limits as the encoder (`RecoveryCount` is checked in Task 2's verify, not here).
- [x] **Step 4:** same command → PASS; `cargo build -p nxcert-bundle --target aarch64-unknown-none` (no `alloc`) → OK.
- [x] **Step 5: Commit** `nxcert-bundle: trust bundle format, encoder and parser`.

### Task 2: Verification

**Files:**
- Create: `crates/nxcert-bundle/src/verify.rs`, `crates/nxcert-bundle/tests/verify.rs`
- Modify: `crates/nxcert-bundle/Cargo.toml` (dev-deps `ed25519-dalek = { version = "2", features = ["rand_core"] }`, `ml-dsa = "0.1"`, `rand = "0.8"` — same versions as the kernel)

**Interfaces:**
- Consumes: Task 1 types.
- Produces:
  - `pub trait SigVerify { fn ed25519(&self, pk: &[u8;32], msg: &[u8], sig: &[u8;64]) -> bool; fn mldsa65(&self, pk: &[u8;1952], msg: &[u8], sig: &[u8;3309]) -> bool; }`
  - `pub struct RootKey<'a> { pub ed25519: &'a [u8;32], pub mldsa65: &'a [u8;1952] }`
  - `pub struct Pinned { pub tenant: [u8;16], pub group: [u8;16] }`
  - `pub struct State { pub seq: u64, pub revokes_below: u32 }` (`State { seq: 0, revokes_below: 0 }` = fresh board)
  - `pub fn verify<'a, V: SigVerify>(v: &V, file: &'a [u8], root: &RootKey, pin: &Pinned, state: &State, now: Option<u64>) -> Result<Verified<'a>, Refusal>`; `Verified { parsed: Parsed<'a>, next_state: State }` with `next_state.revokes_below = max(state.revokes_below, signer.revokes_below)`.
  - Order of checks (fixed, tests pin it): size → structure → root signatures on signer → `key_id < state.revokes_below` (`SignerRevoked`) → signer validity when `now` is `Some` (`SignerExpired`) → bundle signatures → tenant → group → `seq <= state.seq` (`Rollback`) → recovery count == 1 → when `now` is `Some`: `issued_at > now + FUTURE_SLACK_S` (`IssuedInFuture`), `now >= not_after` (`Expired`).

- [x] **Step 1: Write `tests/verify.rs`** with a test `Dalek` verifier and a fixture builder that generates root + signer keys per test. Tests: `valid_bundle_verifies_and_raises_revokes_below`, `ed25519_half_tampered_is_bundle_sig`, `mldsa_half_tampered_is_bundle_sig`, `signer_signed_by_other_root_is_signer_sig`, `signer_key_below_revokes_below_is_signer_revoked`, `expired_signer_refused_only_when_clock_set`, `other_tenant_is_wrong_tenant`, `other_group_is_wrong_group`, `equal_and_lower_seq_are_rollback`, `zero_and_two_recovery_are_recovery_count`, `issued_more_than_a_day_ahead_is_issued_in_future`, `expired_bundle_refused_only_when_clock_set`, `bundle_with_only_recovery_recipient_is_valid`.
- [x] **Step 2:** `cargo test -p nxcert-bundle --features alloc --target <host> --test verify` → FAIL.
- [x] **Step 3: Implement `verify`** in the fixed order above.
- [x] **Step 4:** same command → PASS.
- [x] **Step 5: Commit** `nxcert-bundle: root -> signer -> bundle verification`.
- Review follow-up: signer validity windows over 366*86400 seconds (leap-day-tolerant one-year cap) are refused as `SignerExpired` even when the clock is unset; revocation remains ordered first.

### Task 3: Dev CLI (`mkbundle`)

**Files:**
- Create: `crates/nxcert-bundle/examples/mkbundle.rs`, `crates/nxcert-bundle/tests/mkbundle_cli.rs`

**Interfaces:**
- Consumes: Task 1 encoder, Task 2 `verify`.
- Produces (subcommands; keys are raw files: `*.ed25519` 32-byte seed, `*.ed25519.pub` 32 bytes, `*.mldsa65` 32-byte seed, `*.mldsa65.pub` 1952 bytes):
  - `mkbundle keygen <out-prefix>` → `<prefix>.ed25519[.pub]`, `<prefix>.mldsa65[.pub]`
  - `mkbundle signer --root <prefix> --key <prefix> --key-id N --not-before S --not-after S [--revokes-below N] -o signer.bin`
  - `mkbundle bundle --signer signer.bin --key <prefix> --spec bundle.json -o out.nxcb` where `bundle.json` = `{ "tenant": "<32 hex>", "group": "<32 hex>", "seq": N, "issued_at": S, "not_after": S, "ca": ["a.der"], "recipients": [{"kind": "workstation"|"recovery", "name": "...", "cert": "x.der"}], "revoked": ["<hex>"], "identities": [{"serial": "...", "cert": "y.der"}] }` (paths relative to the json file).
  - Example deps (dev-dependencies only): `serde`, `serde_json`, `hex`, plus Task 2's.

- [x] **Step 1: Write `tests/mkbundle_cli.rs`** — `cli_keygen_signer_bundle_verifies` runs the three subcommands in a temp dir (`cargo run --example mkbundle` via `env!("CARGO")`), then `verify` with the generated root → OK and recipients match the json.
- [x] **Step 2:** run it → FAIL.
- [x] **Step 3: Implement** `mkbundle` (ML-DSA keys from a 32-byte seed via `MlDsa65::key_gen_internal`).
- [x] **Step 4:** → PASS.
- [x] **Step 5: Commit** `nxcert-bundle: mkbundle dev CLI`.

### Task 4: Kernel glue, store, console

**Files:**
- Create: `src/kernel/cert_bundle_svc.rs`
- Modify: `src/kernel/mod.rs` (`#[cfg(feature = "cert-bundle")] pub mod cert_bundle_svc;`), `build.rs` (embed `NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH`, `NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH` → `CERT_ROOT_ED25519_PUBKEY`, `CERT_ROOT_MLDSA65_PUBKEY`: `Option<&[u8]>`; `NEXUSAI_CERT_TENANT`, `NEXUSAI_CERT_GROUP` → 32-hex `Option<&str>`), `src/main.rs` (boot restore after the user store load), `src/kernel/cli.rs` (dispatch `cert`, add `b"cert"` to the command word list)
- Test: `tests/real_modules.rs` (mount `cert_bundle_svc`'s pure helpers via `#[path]`)

**Interfaces:**
- Consumes: `nxcert_bundle::{verify, State, Pinned, RootKey, Refusal, SigVerify}`; `pqc_sig::verify_mldsa65`; `ed25519_dalek::VerifyingKey::verify_strict`; `wallclock::{now_unix_secs, raise_floor}`; `fs::{read_file_path, upsert_file_path}`.
- Produces (plan B relies on these):
  - `pub struct Recipient { pub name: String, pub kind: nxcert_bundle::Kind, pub cert_der: Vec<u8> }`
  - `pub fn recipients() -> Vec<Recipient>` (empty when no bundle), `pub fn revoked_serials() -> Vec<Vec<u8>>`, `pub fn issuing_cas() -> Vec<Vec<u8>>`, `pub fn identity_for(serial: &str) -> Option<Vec<u8>>`, `pub fn bundle_valid_now() -> bool`
  - `pub fn load_file(path: &str) -> Result<Summary, LoadError>`; `pub enum LoadError { NotProvisioned, Read, Refused(Refusal), Store }`; `pub struct Summary { pub seq: u64, pub recipients: usize, pub not_after: u64 }`
  - `pub fn boot_restore(uart: &mut Uart)` prints `cert: bundle seq N, R recipients, valid until <ISO>` | `cert: no bundle` | `cert: not provisioned` | `cert: stored bundle refused (<label>)`
  - Pure helper (host-tested): `pub fn next_floor(issued_at: u64, now: Option<u64>) -> Option<u64>` — `Some(issued_at)` when `now` is `None` or `issued_at <= now + 86400`, else `None`.
  - State file = `seq u64 LE ‖ revokes_below u32 LE`; write order: state first, then bundle (both `upsert_file_path`); boot verifies the stored bundle against `State { seq: stored.seq - 1, revokes_below: state.revokes_below }` and never lowers `revokes_below`.
  - Console (local console only; status also over SSH): `cert status` (seq, tenant/group short ids, validity, each recipient `name kind sha256:<first 16 hex>`), `cert load <path>` → `cert: loaded bundle seq N (R recipients)` | `cert: refused (<label>)`.

- [x] **Step 1: Write host tests** in `tests/real_modules.rs`: `next_floor_raises_when_clock_unset`, `next_floor_raises_within_a_day`, `next_floor_ignores_more_than_a_day_ahead`, `state_codec_roundtrip_and_short_file_is_none`.
- [x] **Step 2:** `cargo test --locked --target <host> --test real_modules cert_bundle` → FAIL.
- [x] **Step 3: Implement** `cert_bundle_svc.rs` (read at most `MAX_FILE + 1` bytes, refuse larger before parsing), build.rs embedding, boot restore, console verbs, audit rows (`audit_log(u32::MAX, ConfigChange, "cert_bundle", Success|Denied, crc32(label))`).
- [x] **Step 4:** host tests PASS; `cargo check --target aarch64-unknown-none` (default features) and `--no-default-features` → OK; `cargo fmt --check`.
- [x] **Step 5: Commit** `kernel: cert_bundle_svc — verify, store and apply trust bundles; cert status|load`.

Review follow-up (2026-11-24): Task 4 scope extends to `fs_write_policy.rs` so both bundle files (and their ancestors) are unconditionally kernel-only, and to `build_support/pure.rs` for provisioning-validation tests. `cert load` canonicalizes once with `fs::normalize_path` and uses that same path for its ACL check, metadata stat and read; malformed tenant/group IDs and wrong-length root keys fail the build.

### Task 5: QEMU scenario, fuzz target, docs

**Files:**
- Create: `tools/qemu_harness/scenarios/cert_bundle.py`, `fuzz/fuzz_targets/cert_bundle.rs`
- Modify: `Makefile` (`test-cert-bundle`), `fuzz/Cargo.toml` (`[[bin]] cert_bundle`, path dep on the crate), `HANDBOOK.md` (one short "Certificate bundle" paragraph: `cert status`, `cert load`, refusals), `AGENTS.md` (crate + test entries)

**Interfaces:**
- Consumes: `mkbundle` (Task 3), `cert` verbs (Task 4), `tools/stage_nexusai_fs_image.py --source-dir <dir> --guest-dir /var/certtest`.

- [x] **Step 1: Write the scenario.** `make test-cert-bundle` generates root/signer keys and five bundles in `.state/cert-test/` with `mkbundle`: `good1` (seq 1), `good2` (seq 2), `rollback` (seq 1 again), `othergroup` (seq 3, other group), `badsig` (seq 3, one byte of the ML-DSA signature flipped); builds the kernel with the test root keys and tenant/group env; stages the files to `/var/certtest`. Boot 1 asserts: `cert: no bundle` at boot; `cert load /var/certtest/good1.nxcb` → `loaded bundle seq 1`; `good2` → seq 2; `rollback` → `refused (rollback)`; `othergroup` → `refused (wrong-group)`; `badsig` → `refused (bundle-sig)`; `cert status` lists both recipient names; `log show event` has `cert_bundle` rows. Boot 2 (same disk) asserts `cert: bundle seq 2` at boot.
- [x] **Step 2:** `make test-cert-bundle` → FAIL before the target exists, PASS after.
- [x] **Step 3: Fuzz target** `cert_bundle`: `parse` then `verify` with a verifier that returns true; must never panic. `cd fuzz && cargo fuzz run cert_bundle -- -max_total_time=60` → no crash.
- [x] **Step 4: Docs** as listed; `cargo test --locked --target <host> --test kernel_unit_tests handbook` (RAG budget) → PASS.
- [x] **Step 5: Commit** `cert bundle: QEMU scenario, fuzz target, docs`.

Integration follow-up (2026-11-24): Task 5 also modifies `src/kernel/cert_bundle_svc.rs`. The first QEMU runs showed that its accept/refusal rows reached only `audit.chain`, while the required `log show event` assertion reads the separate structured event log. `cert_bundle_svc::audit` now emits the same outcome and label to both sinks; the hash-chain entry is unchanged. Fixture timestamps are generated relative to the current time so the signer remains within the 366-day cap and valid at the QEMU clock.
