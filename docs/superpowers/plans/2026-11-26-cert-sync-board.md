# Board online check-in (`cert sync`) + end-to-end Implementation Plan — Plan D

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A board that fetches its hospital's trust bundle from `certsvc` by itself — mTLS check-in at boot and every 6 hours, plus a `cert sync` console verb — feeds it through the SAME verify/store path as the offline `cert load`, adopts a renewed identity certificate carried in the bundle, and a local end-to-end run that proves the whole chain: real `certsvc` dev stack → online check-in → USB certificate-mode export decrypted with keys whose certificates the service issued.

**Architecture:** Three kernel pieces and one test harness. (1) `tls_client.rs` learns TLS 1.3 client authentication (answers `CertificateRequest` with the device identity) — it does not today, although the spec assumed it. (2) A pure leaf `kernel/cert_sync_policy.rs` (schedule, back-off, HTTP response classification, request path) plus glue in `cert_bundle_svc.rs` (`sync_now`, `tick`, `cert sync`), which hands the downloaded bytes to the existing verify → state → store → install sequence. (3) `device_identity` gains a persisted renewed-certificate overlay filled from verified bundles. The harness boots the Plan C compose stack, bootstraps a tenant through the real portal/API, builds a kernel provisioned for that tenant, and drives QEMU against it.

**Tech Stack:** Rust 1.95 kernel (`no_std`), existing `tls_client` / `https_client` / `server_pin` / `net_policy` / `device_identity` / `cert_bundle_svc`, `crates/nxcert-bundle` (unchanged format), `server/certsvc` (Plan C, small additions only), QEMU harness (Python), docker compose, OpenSSL 3 CLI on the host for decrypt checks.

**Spec:** `docs/superpowers/specs/2026-11-24-certificate-service-design.md` — sections "Delivery → Online", "Trust bundle", "Testing → QEMU", and calls 2, 4, 5, 10. Plans A (`2026-11-24-cert-bundle-board.md`), B (`2026-11-24-usb-cert-mode.md`) and C (`2026-11-24-certsvc.md`) are LANDED, REVIEWED and PUSHED (`origin/main` `3670bebe`).

## Findings that shape this plan (verified in the tree 2026-11-26)

- `src/kernel/tls_client.rs` ignores `CertificateRequest` (the handshake dispatch falls through `_ => {}`) and never sends client `Certificate` / `CertificateVerify`. The spec's "Boards already: TLS 1.3 client with client certificates" is true only for the SERVER side (`tls.rs`). Task 1 closes this.
- `https_client::CloudRequest` has no port (constant `HTTPS_PORT = 443`) and no client-auth switch. Outbound trust is leaf pinning (`server_pin::verify_handshake_pin`) plus the `net_policy` host allow-list; the client accepts Ed25519 and ECDSA-P-256 server leaves only.
- The device identity is build-embedded (`branding::TLS_KEY_PEM` / `TLS_CERT_PEM`, loaded once by `device_identity::init`). `cert_bundle_svc::identity_for(serial)` exists and has NO caller: a renewed identity in a bundle is not used by anything yet.
- `cert_bundle_svc::load_inner` is path-based (reads a file, then verify → state file → bundle file → install → clock floor). The ML-DSA verify needs the core-0 4 MiB stack ("only the core-0 console and boot call this helper").
- The server contract (Plan C, `server/certsvc/src/board_api.rs`): `GET /v1/boards/self/bundle?after=<seq>` over TLS 1.3 mTLS → `200` raw NXCB bytes with `x-nxcb-seq` / `x-nxcb-not-after`, `204` when `after` equals the latest, `400` malformed or ahead, `403` unknown/inactive/revoked identity, `404` no bundle yet, `503` unavailable. All responses `cache-control: no-store`.

## Global Constraints

- **One acceptance path.** Bytes from the network enter exactly the code a `cert load` file enters: `nxcert_bundle::verify` with the compiled-in root, tenant + group pins, stored state, clock rules, then state-first persistence. No second verifier, no relaxed rule for "it came over mTLS". The network is untrusted transport; the bundle signature is the trust (spec call 2).
- **Fail closed, keep working.** Any sync failure (DNS, TCP, TLS, pin, HTTP status, oversize body, refusal) leaves the stored bundle, state and identity untouched; USB certificate mode keeps working until the stored bundle's `not_after` (spec anti-goal: a board must not lose export because the service is unreachable). A response body is bounded by `nxcert_bundle::MAX_FILE` BEFORE it is buffered.
- **Client authentication is opt-in per connection.** Only the check-in sends the device certificate. Every other outbound HTTPS user (LLM remote, cloud storage, weather, webhook, OTA, HTTP/3) must behave byte-for-byte as before: a `CertificateRequest` from a server that the caller did not opt in for is answered with an EMPTY certificate list, never with the identity (privacy: the device certificate names the board).
- **The private key never leaves `identity_material` / `device_identity`.** No key bytes in logs, audit rows, console output or the persisted overlay; the overlay stores a certificate only, and only one whose public key equals the provisioned key (`identity_material::cert_matches_key`).
- **Schedule:** one attempt at boot once the network has an address, then every 6 hours; failures retry with capped exponential back-off (starts 1 min, cap 6 h) and never busy-loop. Runs on core 0 from the main loop (4 MiB stack), never on a secondary core, never from the GUI/Python chain, and must pet the watchdog and stay abortable the way other `https_client` users are. A sync never starts while one is running (`try_lock`, no blocking lock on the tick path).
- **Outbound destination is configuration, not code:** host, port and server leaf pin come from build env (`NEXUSAI_CERT_SYNC_HOST`, `NEXUSAI_CERT_SYNC_PORT` default 443, `NEXUSAI_CERT_SYNC_PIN_SHA256`), validated in `build.rs`; absent host = sync disabled ("cert: sync not configured"), offline `cert load` unaffected. The host is added to the `net_policy` allow-list and the pin to `server_pin` at boot; no permissive-pin fallback for this host.
- **Audit:** every sync outcome is an audit row through the existing `cert_bundle_svc` audit helper (accepted seq, `up-to-date`, each refusal label, each transport failure class). Scheduled no-change polls must not flood the chain: log state CHANGES (first success, first failure of a streak, recovery), not every identical 204.
- `cert sync` is local-console-only and refused from agent-originated scripts, exactly like `cert load`; `cert status` gains last-sync time, result and next attempt.
- Feature gating: everything under `cert-bundle` (default-on); no new default feature. HVF builds (`hvf-runtime`) and `--no-default-features` must still build. No `unsafe` beyond what the touched modules already have. `clippy.toml` bans stay (`from_utf8_unchecked`, `CStr::from_ptr`).
- Testing layers as AGENTS.md: pure logic gets host tests in `tests/real_modules.rs` / `tests/kernel_unit_tests.rs` by mounting the REAL module (`#[path]`), never a replica; host cargo commands use `--target <host>`; QEMU behaviour through `tools/qemu_harness`.
- The online e2e (`make test-cert-sync`) is LOCAL-only, not in `test-qemu-ci` (spec call 10): it needs Docker. `make test-cert-bundle` (Plan A, offline, CI) must stay green and unchanged in meaning.
- Plan A/B/C runner rules carry over: fresh implementer + fresh independent reviewer per task, review gates the next task; one commit per task; other people's dirty files (`Makefile`, `AGENTS.md`, `README.md`, more) are staged by own-hunks-only with `git diff --cached` proof; `$(HOST_TARGET)` in Makefile recipes; SDD ledger `.superpowers/sdd/2026-11-26-cert-sync-board/`; no push until every review approves.

## Out of scope (recorded so nobody assumes it)

- Using the bundle's issuing-CA certificates and revoked serials in the board's INBOUND mTLS listeners (spec call 2, second sentence). Listeners keep their pin registry; a later plan wires them.
- Generating board keys on the board, ACME, bring-your-own CA, production OpenBao, running the certsvc CI job on a runner.
- Fixing Plan C's parked items (DB-owner login, scheduler budget, audit of refused attempts) — except the one named in Task 4.

## Review Focus

1. Client-auth leak: the identity certificate or a `CertificateVerify` sent to any server other than the configured check-in host; client auth offered when not opted in; transcript/Finished computed wrongly so a handshake "works" only against our own server.
2. Acceptance bypass: any path where network bytes are installed, persisted, or raise the clock floor without the full `verify`; a second copy of the acceptance logic; state/bundle write order differing from `cert load` (power-cut rollback).
3. Resource and liveness: unbounded response buffering, a sync that blocks the console or starves the watchdog, a retry storm, a tick that takes a blocking lock, ML-DSA verify reachable on a small stack.
4. Identity overlay: adopting a certificate for a different key or a different board serial, an overlay surviving `format fs` incorrectly, a corrupt overlay bricking TLS (must fall back to the build-embedded identity), the overlay changing listeners' behaviour mid-handshake.
5. Pin and policy: sync possible to an unpinned or non-allow-listed host, pin compared against the wrong certificate, port taken from an untrusted source, redirects followed.
6. End-to-end honesty: the e2e must use the REAL compose stack and REAL issued certificates — no pre-baked bundle, no `mkbundle`-made recipients standing in for service output (the root → signer ceremony itself is `mkbundle`, as in Plan C's runbook).

---

### Task 1: TLS 1.3 client authentication in the kernel TLS client

**Files:**
- Modify: `src/kernel/tls_client.rs`, `src/kernel/https_client.rs`, `src/kernel/device_identity.rs` (read-only accessor reuse; no key exposure), `tests/real_modules.rs` (or the crate that already mounts `tls_client`)
- Create: host test fixtures only if needed under `tests/fixtures/tls_client_auth/`

**Interfaces:**
- `TlsClient::set_client_auth(bool)` (default false). When the server sends `CertificateRequest` (RFC 8446 §4.3.2): record its `certificate_request_context` and `signature_algorithms`; after the server `Finished`, send `Certificate` (context echoed; the device certificate when opted in AND `device_identity` is ready AND its scheme is offered by the server, otherwise an EMPTY list), then `CertificateVerify` (context string "TLS 1.3, client CertificateVerify", via `device_identity::sign_cert_verify`) only when a certificate was sent, then client `Finished` — with the transcript hash and the application-traffic-secret derivation covering the right messages (RFC 8446 §4.4.1: the client's `Certificate`/`CertificateVerify` are in the transcript for the client `Finished` and the resumption master secret, NOT in the one for the application traffic secrets).
- `https_client`: a request-level way to set the TCP port and opt in to client auth (extend `CloudRequest` or add `https_request_mtls`; existing call sites compile unchanged and behave unchanged).
- QUIC (`new_quic`) path: unchanged behaviour; client auth not offered there.

- [ ] **Step 1: Write failing host tests** — `client_auth_sends_identity_when_opted_in`, `client_auth_empty_list_when_not_opted_in`, `client_auth_empty_when_scheme_not_offered`, `client_auth_transcript_matches_rfc8448_style_vector` (drive the client against a scripted server flight or the repo's own `tls.rs` server in mTLS mode inside the host test crate), `no_certificate_request_handshake_unchanged`.
- [ ] **Step 2:** run → FAIL for the right reason.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Interop proof** — a host test or a documented one-off run showing the client completes an mTLS handshake against an INDEPENDENT stack (rustls, i.e. the `certsvc` board listener, or `openssl s_server -Verify 1 -tls1_3`); record the evidence in the ledger. `cargo test --locked --target <host> --tests` for the touched crates, `cargo fmt --check`, bare-metal `cargo check --target aarch64-unknown-none --no-default-features` and default features, clippy correctness gate.
- [ ] **Step 5: Commit** `tls client: TLS 1.3 client-certificate authentication (opt-in)`.

### Task 2: `cert sync` — policy leaf, service glue, schedule, console

**Files:**
- Create: `src/kernel/cert_sync_policy.rs` (pure leaf, host-tested)
- Modify: `src/kernel/cert_bundle_svc.rs`, `src/kernel/mod.rs`, `src/main.rs` (tick + boot hook), `build.rs` (`NEXUSAI_CERT_SYNC_HOST|PORT|PIN_SHA256`), `src/kernel/branding.rs` or wherever build constants land, `tests/real_modules.rs` / `tests/kernel_unit_tests.rs`

**Interfaces:**
- `cert_sync_policy`: `request_path(after_seq) -> heapless/alloc string` (`/v1/boards/self/bundle?after=<seq>`); `classify(status, body_len) -> Outcome { Bundle, UpToDate, NotYet (404), Refused (403), BadRequest (400), Unavailable (5xx), Unexpected }`; `Schedule { next_due(now_ticks), on_success, on_failure }` with 6 h period, 1 min → 6 h capped doubling, boot attempt gated on "network has an address"; `should_audit(prev, new) -> bool` (state-change rule).
- `cert_bundle_svc`: refactor `load_inner` into `accept_bytes(file: Vec<u8>, origin: Origin::{File, Sync})` used by BOTH paths (same order: verify → state file → bundle file → install → clock floor); `sync_now() -> Result<SyncResult, SyncError>` (configured? identity ready? → mTLS GET with `after` = stored seq → classify → `accept_bytes`); `tick(now_ticks)` (non-blocking decision, runs the sync on core 0); `cert sync` verb; `cert status` lines for last sync / next attempt; boot registration of allow-list host + pin.
- Response body cap = `nxcert_bundle::MAX_FILE`, enforced through `https_request_with_limits` (or equivalent) so an oversize body is cut off, not buffered. Redirects are not followed. `x-nxcb-*` headers are informational only — never trusted over the parsed bundle.

- [ ] **Step 1: Write failing host tests** — policy: `path_encodes_after`, `classify_matrix`, `backoff_doubles_and_caps`, `success_resets_to_six_hours`, `boot_attempt_waits_for_address`, `audit_only_on_state_change`; service (real module, shimmed FS/HTTP as the existing `cert_bundle_svc` tests do): `sync_accepts_newer_bundle_same_as_load`, `sync_204_changes_nothing`, `sync_refusal_keeps_stored_bundle` (other tenant, rollback, bad signature, expired), `sync_oversize_body_refused`, `sync_not_configured`, `sync_requires_ready_identity`, `load_and_sync_share_state_order`.
- [ ] **Step 2:** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** host tests PASS; `make test-cert-bundle` (Plan A offline scenario) still PASS; bare-metal builds (default, `--no-default-features`, `qemu-hvf`); fmt + clippy gate.
- [ ] **Step 5: Commit** `cert bundle: online check-in (cert sync), 6 h schedule, shared acceptance path`.

### Task 3: Renewed identity adoption

**Files:**
- Modify: `src/kernel/device_identity.rs`, `src/kernel/cert_bundle_svc.rs`, `src/main.rs` (ordering), host tests
- Persisted: `/etc/agentic/tls_identity_cert.der` (kernel-written, certificate only)

**Interfaces:**
- After a bundle is accepted (either origin) and at `boot_restore`: `identity_for(<own board serial>)`; if present, differs from the served certificate, `identity_material::cert_matches_key(cert, provisioned key)` holds, and it is not older than the current one (later `notAfter`) → `device_identity::adopt_renewed(cert_der)`: persist, then switch the served certificate for NEW handshakes (client and listeners). A corrupt or non-matching persisted overlay is ignored with one audit row and the build-embedded certificate stays in force.
- The board's own serial is the provisioned device serial already used elsewhere (the value `certsvc` enrolment stores as the board's stable serial, 1–32 printable ASCII) — name its single source in the ledger; do not introduce a second one.
- `cert status` shows identity `notAfter` and whether it is the provisioned or a renewed certificate. `IdentityCell`'s "written exactly once" safety comment must be made true again for the new design (e.g. a lock-protected overlay), not left stale.

- [ ] **Step 1: Write failing host tests** — `adopts_renewal_for_same_key`, `refuses_other_key`, `refuses_other_serial`, `refuses_older_certificate`, `corrupt_overlay_falls_back`, `overlay_restored_at_boot`, `adoption_audited_once`.
- [ ] **Step 2:** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** host tests PASS; `make test-cert-bundle` and `make test-medical-e2e` (listeners still serve a valid identity) PASS; builds + fmt + clippy.
- [ ] **Step 5: Commit** `device identity: adopt renewed certificate from verified bundles`.

### Task 4: End-to-end harness against the certsvc dev stack

**Files:**
- Create: `tools/cert_e2e/` (host scripts: stack up/down, ceremony, tenant/board/recipient bootstrap through the real portal + API as in `server/certsvc/README.md`, board-service TLS certificate, kernel build env emission), `tools/qemu_harness/scenarios/cert_sync.py`
- Modify: `Makefile` (`test-cert-sync`, own hunks only), `server/certsvc` only where the e2e exposes a real gap (expected: none beyond the audit row below)

**Interfaces:**
- `make test-cert-sync` (local-only, needs Docker; skips with a clear message when Docker is absent): compose project `certsvc-e2e` → `mkbundle` root/signer ceremony → tenant, admin, approver, board enrolment with the test device identity's public key, three workstation recipients + one recovery (keys made on the host with OpenSSL: RSA and P-256) → kernel built with `NEXUSAI_CERT_ROOT_*`, `NEXUSAI_CERT_TENANT|GROUP`, `NEXUSAI_CERT_SYNC_HOST|PORT|PIN_SHA256` → QEMU (user-mode net; the board reaches the host listener through the slirp gateway — bind the board listener accordingly and keep it off public interfaces) → scenario.
- Scenario, in order: boot sync installs seq N (`cert status`); `cert sync` again → up to date, no new state write; server-side change (revoke one workstation certificate) → next `cert sync` installs seq N+1 without that recipient; identity renewal on the server → adopted after sync, and the NEXT check-in succeeds with the renewed certificate; refusals: a bundle for another tenant, a rollback (older seq), and a bad signature served by a small hostile stand-in server holding a VALID pinned TLS identity → each refused with the right label, stored bundle intact; board revoked on the server → `403`, stored bundle still usable; server down → failure audited once, export still works; offline `cert load` of a portal-downloaded `<tenant>-<seq>.nxcb` still works on the same board; finally the Plan B USB cert-mode loopback, with exported files decrypted on the host by the three workstation keys and the recovery key.
- Server addition (parked from the Plan C review, now needed as evidence): one audit row per board check-in outcome change (first seen / bundle served / refused), tenant-scoped, through `audit::record` — not one row per poll.

- [ ] **Step 1: Write the scenario and bootstrap** so it FAILS on the first missing behaviour.
- [ ] **Step 2: Make it pass**; fix what it exposes in Tasks 1–3 code with regression host tests.
- [ ] **Step 3:** run `make test-cert-sync` twice from a clean state (no leftover containers, volumes or state between runs); `make test-certsvc`, `make test-cert-bundle`, `make test-usb-cert` still PASS.
- [ ] **Step 4: Commit** `cert sync: end-to-end QEMU run against the certsvc dev stack`.

### Task 5: Docs, compliance, hygiene

**Files:**
- Modify: `AGENTS.md` (cert sync, `make test-cert-sync`, the TLS client-auth note; own hunks), `HANDBOOK.md` (operator: provisioning the sync host + pin, `cert sync|status`, offline fallback, what a failed sync means — mind the handbook's RAG size budget), `README.md` (own hunks), `server/certsvc/README.md` (board side of the runbook), `docs/compliance/UCF.md` + regenerated views (`python3 tools/compliance/ucf_export.py --emit`), `docs/security/` or `SECURITY.md` threat-model line for the new outbound connection, `docs/PRODUCTION_READINESS.md` (board-verify item: check-in on real hardware is NOT done)
- Create: `docs/evidence/board/2026-11-26-cert-sync-g6.md` (board gate G6, board-pending: steps for a real 5B against a reachable certsvc)

- [ ] **Step 1:** write docs; every command in them is run once and matches real behaviour.
- [ ] **Step 2:** `python3 tools/compliance/ucf_export.py --check`, `python3 tools/ci/check_tree_hygiene.py`, `python3 tools/ci/check_workflow_policy.py`, the handbook/doc tests the repo already has, `cargo fmt --check`.
- [ ] **Step 3: Commit** `docs: board online check-in — handbook, UCF, board gate G6`.

## Notes for the runner

- Task order is binding: 2 needs 1's client auth, 3 needs 2's acceptance hook, 4 needs all three. No parallel implementers; no concurrent cargo builds.
- Left to the builder, recorded in the ledger with cost-if-wrong: the exact `https_client` API shape for port + client auth; whether the sync host is a DNS name or may be an IPv4 literal (QEMU needs the slirp gateway); how `tick` hands the work to core 0 without blocking the console; the persisted overlay's file format; the hostile stand-in server's implementation language.
- If Task 1 shows that the kernel TLS server's own client-auth verification (`tls.rs`) and the new client disagree on the handshake, the RFC decides — fix the wrong side and say so in the ledger.
- Nothing here is board-verified. Every claim in docs says "QEMU" until gate G6 is run on a 5B.
