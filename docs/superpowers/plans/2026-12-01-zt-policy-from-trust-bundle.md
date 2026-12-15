# Zero-trust client policy from the trust bundle — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The board's mTLS client allow-list, scopes and revocations come from the certsvc-signed NXCB bundle; local `zt` edits can only tighten.

**Architecture:** NXCB format v2 adds `clients` and `revoked_fp` sections (crate `nxcert-bundle`). A pure kernel leaf `zt_policy.rs` decides allow/deny/scope from bundle layer + local restrictions + grace; glue `zt_bundle.rs` holds the active layer, is filled by `cert_bundle_svc` on accept, and is consulted first by `tls`/`session` checks. certsvc stores client grants with two-person approval and emits them.

**Tech Stack:** Rust `no_std` kernel + `nxcert-bundle` crate; certsvc (axum, sqlx/PostgreSQL); QEMU harness.

**Spec:** `docs/superpowers/specs/2026-12-01-zt-policy-from-trust-bundle-design.md` (the "Resolved after builder review" section overrides earlier text).

## Global Constraints

- `nxcert-bundle` stays `no_std`, dependency-free, `#![forbid(unsafe_code)]`.
- v2: magic `b"NXCB0002"`, bundle domain `b"NXCB-BUNDLE-v2"`; signer domain stays `b"NXCB-SIGNER-v1"`. v1 still parses.
- `MAX_CLIENTS = 1024`, `MAX_REVOKED_FP = 4096`, `MAX_FILE = 524_288`.
- Client wire entry: `fp[32] | u64 scope_mask | u32 client_id` (44 B), LE. `revoked_fp`: `u16 n, n x fp[32]`. Both appended after `identities`.
- Refusal enum is append-only; new labels: `too-many-clients`, `duplicate-client`, `client-revoked-conflict`, `version-downgrade`.
- Grace after bundle `not_after`: `GRACE_S = 7 * 86_400`; hourly console warning; revocations always apply.
- No names on the board — only `client_id`.
- Effective policy never exceeds the bundle: `scope = bundle_scope & !local_dropped`; local revocations always deny.
- Restriction store `/etc/agentic/zt_restrict.conf`, kernel-written, `end`-terminated.
- `zt unrestrict` requires local console + `user_store` sign-in (password + TOTP); audited.
- certsvc: grant, scope change and revoke are two-person; renewal with unchanged scopes moves the grant without approval (audited).
- One u64 scope namespace: `session::SCOPE_*` bits 0-8, `fhir::SCOPE_FHIR_*` bits 16-18.

## Review Focus

1. Bundle accepted while sessions are live → a newly revoked identity's live HTTPS/gRPC/FHIR/MLLP/DICOM/11073 session must close on its next poll (Task 4 test `revoke_closes_live_session` in QEMU, Task 8).
2. Board clock unset (`now = None`) → grace logic must not deny (treat as valid) but revocations still apply (Task 3 `clock_unset_never_grace_denies`).
3. A v1 bundle replayed after a v2 one, even with higher seq → `version-downgrade` (Task 2 `v1_after_v2_refused`).
4. Restriction file cut short / missing `end` → load refuses and the board keeps the last in-RAM restrictions, never "no restrictions" (Task 3 `truncated_restrictions_rejected`; Task 5 keeps prior on error).
5. Presented cert whose serial matches a bundle revocation but issued by a CA not in the bundle → not serial-revoked (fingerprint rules still apply) (Task 3 `serial_match_needs_bundle_issuer`).

---

### Task 1: NXCB v2 wire format (parse + encode)

**Files:**
- Modify: `crates/nxcert-bundle/src/format.rs`, `parse.rs`, `encode.rs`, `lib.rs`
- Test: `crates/nxcert-bundle/tests/roundtrip.rs`

**Interfaces:**
- Produces: `format::{MAGIC_V2, BUNDLE_DOMAIN_V2, MAX_CLIENTS, MAX_REVOKED_FP}`; `#[derive(Clone,Copy,Debug,PartialEq,Eq)] pub enum Version { V1, V2 }`; `pub struct ClientIn { pub fp: [u8;32], pub scope_mask: u64, pub client_id: u32 }`; `BodyFields` gains `version: Version, clients: &'a [ClientIn], revoked_fp: &'a [[u8;32]]`; `Parsed.version: Version`; `Body::clients() -> impl Iterator<Item = ClientIn>`, `Body::revoked_fp() -> impl Iterator<Item = &'a [u8;32]>`; `encode::bundle_message(version: Version, key_id: u32, body: &[u8])`, `encode::assemble(version: Version, ...)`; new `Refusal::{TooManyClients, DuplicateClient, ClientRevokedConflict, VersionDowngrade}`.

- [ ] **Step 1: Failing tests** in `roundtrip.rs`:
  - `v2_roundtrip_clients_and_revoked_fp`: encode V2 with 2 clients `{fp:[1;32],scope:0x6,id:7}`, `{fp:[2;32],scope:0x10000,id:9}` and `revoked_fp=[[3;32]]`; parse; assert `parsed.version == Version::V2`, clients equal in order, `revoked_fp` == `[[3;32]]`.
  - `v1_still_parses_and_has_no_clients`: a V1 encode parses with `clients().count()==0`.
  - `v1_with_clients_is_malformed`: encode V1 with a client → `Err(Refusal::Malformed)`.
  - `duplicate_client_refused`, `client_also_revoked_refused` (`ClientRevokedConflict`), `too_many_clients_refused` (1025), and the labels `"too-many-clients"`, `"duplicate-client"`, `"client-revoked-conflict"`, `"version-downgrade"`.
  - `v2_bundle_message_uses_v2_domain`: `bundle_message(Version::V2, 1, b"x")` starts with `b"NXCB-BUNDLE-v2"`.
- [ ] **Step 2:** `cargo test -p nxcert-bundle --target $(rustc -vV | sed -n 's/host: //p')` → FAIL (missing items).
- [ ] **Step 3:** Implement. Parser checks `MAX_FILE` first, selects layout by magic, rejects duplicates/conflicts with a sorted scratch-free O(n²) pass bounded by the caps (no alloc in parse). Update existing callers of `bundle_message`/`assemble` (kernel `cert_bundle_svc.rs`, `verify.rs`, `mkbundle`, certsvc `bundles.rs`) to pass the version.
- [ ] **Step 4:** Tests PASS; `cargo build -p nxcert-bundle --target aarch64-unknown-none` clean.
- [ ] **Step 5:** Commit `feat(nxcert-bundle): v2 client policy sections`.

### Task 2: Downgrade guard + persisted min version

**Files:**
- Modify: `crates/nxcert-bundle/src/verify.rs`, `src/kernel/cert_bundle_svc.rs:59-90`
- Test: `crates/nxcert-bundle/tests/verify.rs`, `tests/kernel_unit_tests.rs` (state codec)

**Interfaces:**
- Consumes: `Version` (Task 1).
- Produces: `verify::State { seq, revokes_below, min_version: Version }`; kernel `STATE_BYTES = 13`, `decode_state` accepts 12 bytes as `min_version = V1`.

- [ ] **Step 1: Failing tests:** `v1_after_v2_refused` (state `min_version: V2`, v1 bundle with higher seq → `Err(VersionDowngrade)`); `v2_raises_min_version` (`next_state.min_version == V2`); kernel `decode_state_legacy_12_bytes` and `state_roundtrip_13_bytes`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement; `next_state.min_version = max(state.min_version, parsed.version)`; byte 12 = 1 or 2, other values → `decode_state` returns `None`.
- [ ] **Step 4:** PASS (`cargo test --locked --target host-tuple --test kernel_unit_tests state_` and crate tests).
- [ ] **Step 5:** Commit `feat(cert-bundle): refuse v1 after v2`.

### Task 3: Pure policy leaf `zt_policy.rs`

**Files:**
- Create: `src/kernel/zt_policy.rs` (pure, `alloc` only)
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs` (`#[path]` mount, module `zt_policy_tests`)

**Interfaces:**
- Produces:
  - `pub const GRACE_S: u64 = 7 * 86_400;`
  - `pub struct ClientGrant { pub fp: [u8;32], pub scope_mask: u64, pub client_id: u32 }`
  - `pub struct BundlePolicy { pub clients: Vec<ClientGrant> /*sorted by fp*/, pub revoked_fp: Vec<[u8;32]> /*sorted*/, pub revoked_serials: Vec<Vec<u8>>, pub ca_issuer_hashes: Vec<[u8;32]>, pub not_after: u64 }` with `pub fn new(...) -> Self` that sorts.
  - `pub struct Restrictions { pub revoked: Vec<[u8;32]>, pub dropped: Vec<([u8;32], u64)> }`; `pub fn parse(text: &str) -> Result<Restrictions, RestrictError>`; `pub fn render(&self) -> String`; `pub fn revoke(&mut self, fp)`, `pub fn drop_scope(&mut self, fp, mask)`, `pub fn lift(&mut self, fp) -> bool`.
  - `pub struct Presented<'a> { pub fp: &'a [u8;32], pub serial: &'a [u8], pub issuer_hash: &'a [u8;32] }`
  - `pub enum Grace { Valid, InGrace { remaining_s: u64 }, Over }`; `pub fn grace(not_after: u64, now: Option<u64>) -> Grace` (`None` → `Valid`).
  - `pub enum DenyReason { NotGranted, BundleRevoked, SerialRevoked, LocallyRevoked, GraceOver }` with `label()` = `not-granted|bundle-revoked|serial-revoked|locally-revoked|grace-over`.
  - `pub enum Decision { Allow { scope: u64, client_id: u32 }, Deny(DenyReason) }`
  - `pub fn decide(p: &BundlePolicy, r: &Restrictions, c: &Presented, now: Option<u64>) -> Decision` — order: locally revoked, bundle fp revoked, serial revoked (only if `issuer_hash ∈ ca_issuer_hashes`), not granted, grace over; else `Allow { scope: grant & !dropped }`.
  - `pub fn verb_allowed(verb: &str, bundle_active: bool) -> bool` — when active, only `status list rev-list scope-list rev-add scope-drop unrestrict`.

Restriction file format (one per line, `end` last):
```text
rev <64hex>
drop <64hex> <hexmask>
end
```

- [ ] **Step 1: Failing tests:** `grant_allows_with_scope`; `local_drop_narrows_scope` (0x6 & !0x4 == 0x2); `local_revoke_beats_grant`; `bundle_fp_revoked_denied`; `serial_revoked_with_bundle_issuer`; `serial_match_needs_bundle_issuer`; `not_granted_denied`; `grace_in_window_allows` (now = not_after + 3600 → Allow); `grace_over_denies` (now = not_after + GRACE_S → `GraceOver`); `clock_unset_never_grace_denies`; `restrictions_roundtrip`; `truncated_restrictions_rejected` (no `end` → Err); `verb_allowed_matrix` (every verb in the spec, both states).
- [ ] **Step 2:** `cargo test --locked --target host-tuple --test kernel_unit_tests zt_policy` → FAIL.
- [ ] **Step 3:** Implement (binary search on sorted vecs).
- [ ] **Step 4:** PASS.
- [ ] **Step 5:** Commit `feat(zt): pure bundle policy decision leaf`.

### Task 4: Kernel glue — bundle layer consulted by TLS and scope checks

**Files:**
- Create: `src/kernel/zt_bundle.rs`
- Modify: `src/kernel/cert_bundle_svc.rs` (on accept + boot restore), `src/kernel/tls.rs:1593-1605` (handshake), `tls.rs:585` area, `src/kernel/session.rs:219`, listener call sites of `client_identity_is_revoked` (`https.rs:588`, `grpc.rs:762`, `fhir.rs`, `mllpd.rs`, `dicom_scp.rs`, `ieee11073d.rs`)

**Interfaces:**
- Consumes: Task 3 types; `x509_cert_info::parse(der) -> Option<CertInfo>` (`serial`, `issuer_der`).
- Produces:
  - `zt_bundle::install(policy: BundlePolicy)` (atomic swap under a spinlock; audit `zt_bundle` ConfigChange with clients/revoked counts), `zt_bundle::active() -> bool` (true iff installed policy has ≥1 client or ≥1 revoked_fp), `zt_bundle::check(c: &Presented) -> Option<Decision>` (`None` when not active), `zt_bundle::restrictions_mut<R>(f: impl FnOnce(&mut Restrictions) -> R) -> Result<R, &'static str>` (persists; on load/persist error keeps prior RAM copy), `zt_bundle::load_restrictions()` at boot.
  - `TlsSession` gains `client_serial: [u8; 20]`, `client_serial_len: usize`, `client_issuer_hash: [u8; 32]`.
  - `pub fn tls::session_is_revoked(s: &TlsSession) -> bool` — replaces `client_identity_is_revoked` at every listener call site (legacy table still checked too).
  - `session::identity_has_required_scope` uses `zt_bundle::check` scope when active; otherwise legacy table.

- [ ] **Step 1: Failing host test** in `tests/kernel_unit_tests.rs`: `policy_from_verified_bundle` — a pure fn `zt_bundle_build::policy_from(parsed: &nxcert_bundle::Parsed, issuer_hash: impl Fn(&[u8]) -> Option<[u8;32]>) -> BundlePolicy` (put this fn in `zt_policy.rs` if mounting `zt_bundle.rs` is impractical) maps clients, revoked_fp, serials, CA subject hashes, not_after.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement. CA issuer hash = sha256 of each CA cert's **subject** DER (compare with leaf `issuer_der`). In the handshake, `client_cert_allowed = match zt_bundle::check(..) { Some(Allow{..}) => true, Some(Deny(_)) => false, None => client_cert_hash_allowed(..) }`. `cert_bundle_svc` calls `install` after every accepted bundle and on boot restore.
- [ ] **Step 4:** Host test PASS; `cargo check --target aarch64-unknown-none --no-default-features` and `cargo build --target aarch64-unknown-none --features medical-device` clean.
- [ ] **Step 5:** Commit `feat(zt): enforce bundle client policy on mTLS listeners`.

### Task 5: `zt` console verbs, status and grace warning

**Files:**
- Modify: `src/kernel/cli.rs` (zt dispatch near `:52736`), `src/kernel/zt_bundle.rs`
- Test: QEMU in Task 8; host coverage via `verb_allowed_matrix` (Task 3)

**Interfaces:**
- Consumes: `zt_policy::verb_allowed`, `zt_bundle::{active, restrictions_mut}`, `user_store` sign-in prompt used by `usb share` (`--by <user> <pw> <code>` form).
- Produces: verbs `zt scope-drop <64hex> <mask>`, `zt unrestrict <64hex> --by <user> <pw> <code>` (local console only; refused over SSH/agent origin); refusal line exactly `zt: refused — client policy is managed by the trust bundle (seq <n>)`; `zt status` adds `zt bundle clients=<n> revoked_fp=<n> seq=<n> grace=<valid|in-grace <h>h|over>` and `zt restrict revoked=<n> dropped=<n>`; `zt_bundle::tick(now)` called from the main loop prints `zt: trust bundle expired, grace ends in <h>h` at most hourly.

- [ ] **Step 1:** Implement verbs behind `verb_allowed`; each successful tighten/lift writes an audited `zt_restrict` ConfigChange row (actor, verb, fp prefix 16 hex).
- [ ] **Step 2:** `cargo build --target aarch64-unknown-none` clean; `make test-cli` still PASS.
- [ ] **Step 3:** Commit `feat(zt): tighten-only console verbs under bundle policy`.

### Task 6: Shared scope table

**Files:**
- Create: `crates/nxcert-bundle/zt_scopes.json` (name, bit, label for the 12 existing bits), `tools/gen_zt_scope_table.py`, generated `server/certsvc/src/zt_scopes.rs`
- Modify: `Makefile` (`gen-zt-scopes`, `lint-zt-scopes`), `.pre-commit-config.yaml`
- Test: `lint-zt-scopes` (drift check)

**Interfaces:**
- Produces: `certsvc::zt_scopes::SCOPES: &[(&str /*name*/, u64 /*bit mask*/, &str /*label*/)]`.

- [ ] **Step 1:** Generator emits the Rust table; `--check` regenerates in memory and also greps `src/kernel/session.rs` / `fhir.rs` `pub const SCOPE_* : u64` values and fails on any mismatch.
- [ ] **Step 2:** `make lint-zt-scopes` PASS; edit a kernel bit locally → FAIL; revert.
- [ ] **Step 3:** Commit `feat(zt): shared scope table with drift check`.

### Task 7: certsvc — client grants, approvals, renewal carry-over, bundle emission

**Files:**
- Create: `server/certsvc/migrations/0022_zt_clients.sql`, `server/certsvc/src/zt_clients.rs`
- Modify: `bundles.rs` (emit V2 `clients` + `revoked_fp`), `issuance.rs` (renewal hook), `portal.rs` + templates (client list, request grant/scope change/revoke), `rbac.rs`, `audit.rs` action names
- Test: `server/certsvc/scripts/test.sh` cases + Rust integration tests

**Interfaces:**
- Consumes: Task 1 `ClientIn`, `Version::V2`; Task 6 `SCOPES`; existing two-person approval machinery (`policy.rs`/approvals used for revocation).
- Produces: table `zt_clients(id serial, tenant_id, group_id, fingerprint bytea unique per group, scope_mask bigint, cert_id, state {active, revoked}, created_at)`; write-once history table; actions `zt_client.grant|scope|revoke|renew_carry` on the tenant chain.

- [ ] **Step 1: Failing tests:** `grant_requires_second_approver`; `scope_change_requires_second_approver`; `revoke_requires_second_approver` and lands fp in next bundle's `revoked_fp`; `renewal_same_scope_moves_fp_without_approval` (old fp leaves `clients`, appears in `revoked_fp`); `bundle_is_v2_and_reverifies`; `tenant_isolation_zt_clients`.
- [ ] **Step 2:** `make test-certsvc` → new cases FAIL.
- [ ] **Step 3:** Implement. Unknown scope bits (not in `SCOPES`) rejected at request time.
- [ ] **Step 4:** `make test-certsvc` and `make test-certsvc-hardened` PASS.
- [ ] **Step 5:** Commit `feat(certsvc): zero-trust client grants in the trust bundle`.

### Task 8: QEMU end-to-end + mkbundle

**Files:**
- Modify: `crates/nxcert-bundle` `mkbundle` (`--client <fp>:<mask>:<id>`, `--revoke-fp <fp>`, `--v1`), `tools/qemu_harness` scenario for `make test-cert-bundle`, `fuzz/fuzz_targets/cert_bundle.rs` (seed a v2 corpus file)
- Test: `make test-cert-bundle`

- [ ] **Step 1:** Extend scenario: seq 3 (v2) grants the test client → mTLS FHIR GET 200; `zt add` refused with the exact line; seq 4 revokes by fp → open session closes, new handshake refused (`revoke_closes_live_session`); seq 5 revokes by serial; `zt rev-add` of the seq-5-granted client denies; `zt unrestrict` without sign-in refused; v1 seq 6 → `version-downgrade`; reboot restores seq 5 + restrictions.
- [ ] **Step 2:** `make test-cert-bundle` PASS; `cd fuzz && cargo fuzz run cert_bundle -- -max_total_time=120` no crash.
- [ ] **Step 3:** Commit `test(zt): bundle client policy end to end`.

### Task 9: Docs and compliance

**Files:**
- Modify: `docs/security/ZERO_TRUST_USAGE.md` (rewrite: bundle-managed mode, tighten-only verbs, grace, legacy mode), `HANDBOOK.md` pointer line only (RAG budget), `docs/compliance/UCF.md` sources (zero-trust client authorization + revocation propagation controls, NIST SP 800-207 mapping), `AGENTS.md` one entry under Security, `README.md` CLI rows
- Test: `python3 tools/compliance/ucf_export.py --emit` then `--check` PASS; handbook chunk test PASS

- [ ] **Step 1:** Write docs; regenerate cross-walks.
- [ ] **Step 2:** Run checks above.
- [ ] **Step 3:** Commit `docs(zt): bundle-managed zero-trust client policy`.
