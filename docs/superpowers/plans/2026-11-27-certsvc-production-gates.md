# certsvc Production Gates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the certificate service's production gates that can be closed in code and tests: restricted serving login, hardened OpenBao, user lifecycle, graceful shutdown, supply-chain gates, and a verified-as-far-as-possible CI job.

**Architecture:** `server/certsvc/` stays one axum binary. Privileged work moves out of the serving process into one-off commands (`migrate`, `openbao-provision`, `issuer register`, `user ...`); the serving process verifies its own least privilege at startup and refuses in `CERTSVC_ENV=prod` when it has too much. Account changes reuse the existing two-person request pattern in a new `user_requests` table and a system audit chain.

**Tech Stack:** Rust 1.95, axum 0.8, sqlx 0.8 (PostgreSQL 16.4), reqwest 0.12 + rustls 0.23 (ring), askama, tokio 1 (+ `signal`, tokio-util `TaskTracker`), OpenBao 2.4.0, Docker Compose, cargo-deny, cargo-audit.

**Spec:** `docs/superpowers/specs/2026-11-27-certsvc-production-gates-design.md` — read it first; its section "Rulings after the builder check" overrides the sections above it.

## Global Constraints

- Work only in the worktree `~/OS-certsvc-gates` (branch `certsvc-gates`, base `b085c24d`). Never work in `/path/to/nexusai-os`: it holds another person's uncommitted work.
- Never edit the root `Makefile`, `AGENTS.md`, `README.md` (the root one), `src/`, `tests/kernel_unit_tests.rs`, `state/`. Text meant for them goes paste-ready into the task report.
- Never push. Never `--no-verify`. Stage by explicit path only (`git add <path>`), never `git add -A`/`.`/`-u`.
- No OpenSSL, no native-tls. No secrets committed; every test credential contains `test-only` or `dev-only`.
- Docker: only Compose projects `certsvc-test`, `certsvc-e2e`, `certsvc-hardened-test`. Never `docker prune` (any form), never touch `sennen-*` containers. Never `cargo clean`.
- Operational log lines (`eprintln!("event=...")`) and audit `details` carry ids and counts only: no e-mail addresses, names, file names, tokens or secrets.
- Every hardening rule is a startup refusal in `CERTSVC_ENV=prod` and a warning line in dev/test.
- Docs say "host and Docker tests"; never "board-verified".
- Every new table gets an explicit `GRANT ... TO certsvc_app` in its migration and a row in the grants test (Task 2).
- Commit trailer: `Co-Authored-By: Claude <noreply@anthropic.com>`.
- Test commands run from `server/certsvc/`. The stack for tests: `scripts/test.sh` (Task 2) once it exists; before that, bring the stack up with the Compose command in Task 1 Step 1.
- Host target: `HOST=$(rustc -vV | sed -n 's/^host: //p')`; cargo runs as `cargo test --locked --target $HOST`.

## Review Focus

1. A serving login that is a *member of a role that owns* `audit` (indirect ownership): the self-check must refuse it, not just direct owners. Test in Task 2.
2. An invite or reset token used twice, or after expiry, or after the user was disabled in between: refused, and the first use's credentials stay. Tests in Task 5.
3. Two admins approving each other's simultaneous requests so that the tenant ends with zero active admins: the last-admin rule must hold under concurrency. Test in Task 6.
4. SIGTERM arriving while a request is *waiting for a pool connection* (not yet in OpenBao): it must either complete or be refused cleanly, never hang past the grace. Test in Task 4.
5. OpenBao token expiring mid-revocation loop with AppRole: re-login happens once, the call is retried once, and a second 403 is a real failure. Test in Task 7.

---

## File Structure

| File | Responsibility |
|---|---|
| `server/certsvc/deny.toml` | cargo-deny config for the certsvc lockfile |
| `server/certsvc/scripts/supply-chain.sh` | run deny + audit locally and in CI |
| `server/certsvc/scripts/test.sh` | the integration matrix (what `make test-certsvc` does, plus serving-role assertions) |
| `server/certsvc/scripts/test-hardened.sh` | hardened OpenBao stack + focused tests |
| `server/certsvc/scripts/ci-local.sh` | run the CI job's steps in an arm64 Linux container |
| `server/certsvc/deploy/postgres/10-serve-role.sh` | init script creating login role `certsvc_serve` |
| `server/certsvc/deploy/openbao/{openbao.hcl,certsvc-policy.hcl}` | hardened server config, serving policy |
| `server/certsvc/docker-compose.hardened.yml` | non-dev OpenBao stack |
| `server/certsvc/src/privilege.rs` | serving-login self-check |
| `server/certsvc/src/shutdown.rs` | signal handling, drain state, task tracker |
| `server/certsvc/src/users.rs` | lifecycle logic (invite, disable, remove, role, reset, requests) |
| `server/certsvc/src/users_portal.rs` | lifecycle routes + templates glue |
| `server/certsvc/src/cli.rs` | argument parsing and the one-off commands (moved out of `main.rs`) |
| `server/certsvc/src/openbao_auth.rs` | AppRole login, renewal, root-token refusal |
| `server/certsvc/migrations/0015..0019` | see tasks |
| `server/certsvc/tests/{privilege,shutdown,users,users_portal,hardened}.rs` | new test crates |
| `server/certsvc/tests/common/mod.rs` | shared test database harness (owner migrates, tests get a `certsvc_serve` pool) |

---

### Task 0: Worktree and ledger

**Files:** none in git.

- [ ] **Step 1:** `cd /path/to/nexusai-os && git fetch origin && git worktree add ~/OS-certsvc-gates -b certsvc-gates b085c24d`. Expected: worktree created; `git -C /path/to/nexusai-os status --short` unchanged from before.
- [ ] **Step 2:** Copy the two untracked documents into the worktree and commit them there: `docs/superpowers/specs/2026-11-27-certsvc-production-gates-design.md`, `docs/superpowers/plans/2026-11-27-certsvc-production-gates.md`. Commit message `docs: certsvc production gates design and plan`. Then delete the two copies from `/path/to/nexusai-os` (they are this work's files).
- [ ] **Step 3:** Create the ledger `/path/to/nexusai-os/.superpowers/sdd/2026-11-27-certsvc-gates/progress.md` with base commit, worktree path and the locked-file list.

### Task 1: Supply-chain gates for the certsvc lockfile

**Files:**
- Create: `server/certsvc/deny.toml`, `server/certsvc/scripts/supply-chain.sh`
- Modify: `.github/workflows/ci.yml` (jobs `cargo-deny`, `cargo-audit`), `.github/workflows/security-nightly.yml`, `tools/compliance/generate_sbom.sh`, `server/certsvc/Cargo.lock` (only if an advisory forces a bump)

**Interfaces:**
- Produces: `scripts/supply-chain.sh` — exit 0 when `cargo deny check` and `cargo audit` both pass for `server/certsvc`; prints `supply-chain: OK deny=<n crates> audit=<n advisories ignored>`.

- [ ] **Step 1: Baseline.** `cd server/certsvc && cargo deny --version && cargo audit --version` (install with `cargo install --locked cargo-deny cargo-audit` if absent). Run `cargo deny --manifest-path Cargo.toml check --config ../../deny.toml 2>&1 | tail -40` and `cargo audit 2>&1 | tail -40`; save both outputs to the ledger as `task-1-baseline.log`. Expected: failures are possible; they define the work.
- [ ] **Step 2: Write `deny.toml`.** Copy the root file's `[advisories]`, `[bans]` (OpenSSL / native-tls bans verbatim) and `[sources]`; `[graph] all-features = true`, targets `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`. `[licenses] allow` = the root list. Header comment cites SOC2 CC7.1, ISO 27001 A.8.8 + A.8.30, IEC 81001-5-1 §5.4.4 and says the file governs a separate host program.
- [ ] **Step 3: Licences.** For each crate the allow-list rejects: if it is Apache-2.0-only, add it under `[[licenses.exceptions]]` with `# OWNER DECISION PENDING (2026-11-27): bare Apache-2.0, certsvc is a separate host program` and list crate + version in the task report. Any other rejected licence (GPL, AGPL, unknown): stop and report, do not except it.
- [ ] **Step 4: Advisories.** For each `cargo audit` / deny advisory: `cargo update -p <crate> --precise <fixed>` if a compatible fix exists; re-run `cargo test --locked --target $HOST --no-run`. Only if no fix exists, add to `ignore` with id, date and one-line reason. Yanked crates: bump.
- [ ] **Step 5: Script.** `scripts/supply-chain.sh`: `set -euo pipefail`, cd to the crate, run `cargo deny check` then `cargo audit --deny warnings` (with the same ignores via `--ignore`, read from one list in the script), print the OK line.
- [ ] **Step 6: CI.** In `cargo-deny` add step `run: cargo deny --manifest-path server/certsvc/Cargo.toml check --config server/certsvc/deny.toml`; in `cargo-audit` and nightly add `cargo audit --file server/certsvc/Cargo.lock --json > audit-certsvc.json` and upload it. In `generate_sbom.sh` add the certsvc manifest as a second SBOM output next to the existing one, same tool and format. Run `python3 tools/ci/check_workflow_policy.py`; expected: pass.
- [ ] **Step 7: Verify.** `server/certsvc/scripts/supply-chain.sh` → `supply-chain: OK ...`. Negative check: temporarily add `openssl = "0.10"` to `[dependencies]`, `cargo generate-lockfile`-free check via `cargo deny check bans` → FAIL naming openssl; revert with `git checkout -- Cargo.toml Cargo.lock`.
- [ ] **Step 8: Commit** the files above: `certsvc: lockfile under cargo deny and cargo audit (gate I7)`.

### Task 2: Restricted serving login

**Files:**
- Create: `src/privilege.rs`, `src/cli.rs`, `migrations/0015_serving_role.sql`, `deploy/postgres/10-serve-role.sh`, `scripts/test.sh`, `tests/privilege.rs`, `tests/common/mod.rs`
- Modify: `src/main.rs`, `src/lib.rs`, `src/db.rs`, `src/config.rs`, `docker-compose.yml`, `.env.example`, `tests/{audit,auth_rbac,bundles,issuance,schema}.rs` (harness only), `.github/workflows/ci.yml` (certsvc job calls `server/certsvc/scripts/test.sh`)

**Interfaces:**
- Produces:
  - `certsvc migrate` (CLI): migrates with `CERTSVC_MIGRATE_DATABASE_URL`; in dev/test falls back to `CERTSVC_DATABASE_URL`; in prod the variable is required. Prints `migrate: schema at version <n>`.
  - `pub async fn privilege::check(pool: &PgPool) -> Result<PrivilegeReport, sqlx::Error>`; `pub struct PrivilegeReport { pub login: String, pub violations: Vec<Violation> }`; `pub enum Violation { Superuser, BypassRls, CreateRole, OwnsAuditTable, CanMutateAudit, CanAlterTriggers, NotMemberOfApp }` with `Display` (no secrets).
  - `pub async fn db::schema_version(pool) -> Result<i64, sqlx::Error>` and `pub const db::EXPECTED_SCHEMA_VERSION: i64` (derived from the embedded migrator's last version).
  - `tests/common/mod.rs`: `pub struct TestDb { pub pool: PgPool /* certsvc_serve */, pub owner: PgPool, pub name: String }`, `pub async fn TestDb::new() -> TestDb`. Every later task's tests use `TestDb`.
  - Compose variables: `CERTSVC_SERVE_DATABASE_URL`, `CERTSVC_MIGRATE_DATABASE_URL`, `CERTSVC_SERVE_PASSWORD` (default `certsvc-serve-dev-only`). The certsvc container's `CERTSVC_DATABASE_URL` is set from `CERTSVC_SERVE_DATABASE_URL`, never from the caller's `CERTSVC_DATABASE_URL`.

- [ ] **Step 1: Stack up for tests** (until `scripts/test.sh` exists): `docker compose --env-file .env.example -f docker-compose.yml -p certsvc-test up -d postgres openbao` with `CERTSVC_POSTGRES_PORT=55442 CERTSVC_OPENBAO_PORT=58202 CERTSVC_POSTGRES_PASSWORD=certsvc-test-only CERTSVC_OPENBAO_TOKEN=certsvc-test-root-token`; tests use `CERTSVC_TEST_DATABASE_URL=postgres://certsvc:certsvc-test-only@127.0.0.1:55442/certsvc`, `CERTSVC_TEST_OPENBAO_ADDR=http://127.0.0.1:58202`, `CERTSVC_TEST_OPENBAO_TOKEN=certsvc-test-root-token`. Tear down with `down -v --remove-orphans` on that project only.
- [ ] **Step 2: Failing tests** in `tests/privilege.rs`:
  - `owner_login_is_refused`: `privilege::check(&db.owner)` violations contain `OwnsAuditTable` and `CanAlterTriggers`.
  - `serve_login_is_clean`: `privilege::check(&db.pool).violations.is_empty()`.
  - `indirect_owner_is_refused` (Review Focus 1): create role `x_<rand>` LOGIN, `GRANT certsvc TO x_<rand>` (owner role membership), connect as it → `OwnsAuditTable`.
  - `serve_login_cannot_touch_audit`: each of `ALTER TABLE audit DISABLE TRIGGER ALL`, `UPDATE audit SET action='x'`, `DELETE FROM audit`, `TRUNCATE audit`, `DROP TRIGGER ... ON audit`, `UPDATE audit_heads SET ...` on `db.pool` fails with SQLSTATE `42501`.
  - `grants_match_expected_table`: a `const EXPECTED: &[(&str, &str)]` of every public table → sorted privilege string for `certsvc_app` (e.g. `("audit","INSERT,SELECT")`, `("revoked_keys","INSERT,SELECT")`, `("policy_requests","INSERT,SELECT,UPDATE")`); the test fails when a table exists that is not in the list or differs. Read the current grants from migrations 0005–0014 to fill the list.
  - `new_table_gets_no_default_grant`: as owner `CREATE TABLE zz_probe(id int)`; `has_table_privilege('certsvc_app','zz_probe','SELECT')` is false.
  - `stale_schema_is_detected`: `db::schema_version` on a database migrated only to 0014 ≠ `EXPECTED_SCHEMA_VERSION`.
- [ ] **Step 3:** Run `cargo test --locked --target $HOST --test privilege`; expected: compile failure (`privilege` not found).
- [ ] **Step 4: Migration 0015.** `ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM PUBLIC` and `... FROM certsvc_app`; same for SEQUENCES and FUNCTIONS; `REVOKE CREATE ON SCHEMA public FROM PUBLIC, certsvc_app`; `REVOKE TRIGGER, REFERENCES ON ALL TABLES IN SCHEMA public FROM certsvc_app`. Does not create the login role (cluster credential, not schema). Header cites SOC 2 CC6.1/CC6.3, ISO 27001 A.8.2/A.8.15, HIPAA 164.312(b).
- [ ] **Step 5: `privilege.rs`.** One query over `pg_roles` (`rolsuper`, `rolbypassrls`, `rolcreaterole` for `current_user`), `pg_has_role(current_user, tableowner, 'MEMBER')` for `audit` and `audit_heads`, `has_table_privilege(current_user, t, p)` for p in UPDATE, DELETE, TRUNCATE, TRIGGER on both, and `pg_has_role(current_user,'certsvc_app','MEMBER')`.
- [ ] **Step 6: `cli.rs` + `main.rs`.** Move `Command` parsing into `cli.rs`; add `Migrate`. Serve path: dev/test — migrate if the login can (keep today's behaviour) then run the check and print `event=serving_privilege_warning violations=<n>` when non-empty; prod — never migrate, refuse with `serving login is over-privileged: <violations>; serve as a member of certsvc_app (README "Database roles")` or `schema version <a>, expected <b>: run certsvc migrate`. Both pools (`connect`, `connect_board`) use the serving URL.
- [ ] **Step 7: Compose.** Mount `deploy/postgres/10-serve-role.sh` into `/docker-entrypoint-initdb.d/` (creates `certsvc_app NOLOGIN` if absent and `certsvc_serve LOGIN PASSWORD $CERTSVC_SERVE_PASSWORD IN ROLE certsvc_app`); add one-shot service `migrate` (same image, `command: ["migrate"]`, owner URL, `restart: "no"`); `certsvc` gets `depends_on: migrate: condition: service_completed_successfully` and the serve URL. Add the new variables to `.env.example`.
- [ ] **Step 8: Harness.** `tests/common/mod.rs::TestDb::new`: owner connects with `CERTSVC_TEST_DATABASE_URL`, `CREATE DATABASE`, migrate, ensure role `certsvc_serve` exists (idempotent, guarded by an advisory lock because tests run in parallel), `GRANT CONNECT`, return a pool connected as `certsvc_serve`. Replace the five test files' private harnesses with it; tests that need owner powers (tamper tests in `tests/audit.rs`) use `db.owner` explicitly. Remove the now-redundant `SET LOCAL ROLE certsvc_app` blocks only where the pool already is the serve role.
- [ ] **Step 9:** `cargo test --locked --target $HOST`; expected: all pass. Any existing test that fails because the code path needs a privilege `certsvc_app` lacks is a real finding: fix the grant in 0015 only if the service legitimately needs it, and record it in the report.
- [ ] **Step 10: `scripts/test.sh`.** Same behaviour as the Makefile target (ports 55442/58202/58082, project `certsvc-test`, cleanup trap, `/healthz` wait), plus: `docker compose exec postgres psql -U certsvc -Atc "select usename from pg_stat_activity where application_name='certsvc' limit 1"` equals `certsvc_serve` (set `application_name=certsvc` in `db::connect*`), and a run of the container with `CERTSVC_ENV=prod` + owner URL exits non-zero with `over-privileged` in its output. Ends with `test-certsvc: PASS serving_login=certsvc_serve`.
- [ ] **Step 11:** `scripts/test.sh` → PASS line. Then, from the worktree root, `make test-certsvc` (the unmodified Makefile target) → still passes: proves the locked Makefile keeps working and now serves as `certsvc_serve`.
- [ ] **Step 12: Commit** `certsvc: serve as certsvc_serve, migrate as a separate step, startup privilege check (AC-006, LOG-006)`.

### Task 3: README and e2e alignment for the role split

**Files:**
- Modify: `server/certsvc/README.md` (sections "Database roles", "Known limitations" first bullet, runbook start-up steps), `tools/cert_e2e/*` only if it starts certsvc with an owner URL.

- [ ] **Step 1:** `grep -rn "CERTSVC_DATABASE_URL\|certsvc bootstrap\|compose" tools/cert_e2e Makefile | head -40`; decide whether `make test-cert-sync` still starts. If the e2e passes the owner URL to the container, it keeps working through the Compose defaults (Task 2 ruling 8); change `tools/cert_e2e` only if it bypasses Compose.
- [ ] **Step 2:** README: document `certsvc migrate`, the three variables, the role creation SQL for production (`CREATE ROLE certsvc_serve LOGIN PASSWORD ... IN ROLE certsvc_app;`), the refusal messages, and replace the limitation bullet with what remains: a database superuser can still rewrite the chain; keep exported heads elsewhere.
- [ ] **Step 3: Verify e2e.** `CERT_SYNC_REQUIRE=1 make test-cert-sync` from the worktree root (about 14 minutes; needs the kernel build in the worktree). Expected: its existing pass line. If the worktree cannot build the kernel for reasons unrelated to this work, record the exact error in the report and mark this step "not run" — do not claim it.
- [ ] **Step 4: Commit** `certsvc: document the role split`.

### Task 4: Graceful shutdown

**Files:**
- Create: `src/shutdown.rs`, `tests/shutdown.rs`
- Modify: `src/main.rs`, `src/lib.rs` (healthz), `src/portal.rs` (`detached`, `AppState`), `src/board_api.rs` (accept loop), `src/scheduler.rs`, `src/issuance.rs` (revocation loop deadline), `src/config.rs`, `Cargo.toml` (tokio `signal`; `tokio-util` with `rt`), `docker-compose.yml` (`stop_grace_period: 60s`), README.

**Interfaces:**
- Produces:
  - `pub struct shutdown::Shutdown` (Clone): `new() -> Self`, `begin(&self)`, `is_draining(&self) -> bool`, `draining(&self) -> impl Future<Output=()>` (resolves once begun), `tracker(&self) -> &tokio_util::task::TaskTracker`, `async fn wait(&self, grace: Duration) -> usize` (returns tasks still running after grace).
  - `pub async fn shutdown::signal() ` — resolves on SIGTERM or SIGINT.
  - `AppState::with_shutdown(self, Shutdown) -> Self`; `detached` spawns on `tracker()` and returns `IssuanceError::ShuttingDown` (new variant → HTTP 503 with `Retry-After: 5`) when `is_draining()` at entry.
  - `pub const issuance::REVOCATION_LOOP_DEADLINE: Duration = 40 s`; `Config::shutdown_grace() -> Duration` from `CERTSVC_SHUTDOWN_GRACE_SECONDS`, default 45, range 5..=300.
  - `Scheduler::run(self, interval, shutdown: Shutdown)`; `BoardApi::serve(self, listener, shutdown: Shutdown)`.

- [ ] **Step 1: Failing tests** in `tests/shutdown.rs` (use a local slow OpenBao stub: a tokio TCP server answering the PKI revoke/sign JSON after a configurable delay; `tests/issuance.rs` already has stub patterns to copy):
  - `revocation_in_flight_completes_after_drain_begins`: stub delay 2 s; start a revocation through the router; after 300 ms `shutdown.begin()`; the request answers 200, the certificate row is `revoked`, `shutdown.wait(10 s) == 0`.
  - `new_work_is_refused_while_draining`: after `begin()`, an approve request answers 503 with `Retry-After`, and no `certificate_revocation_started` row was written.
  - `healthz_is_503_while_draining`.
  - `grace_expiry_reports_abandoned_count`: stub delay 5 s, `wait(500 ms)` returns 1; the `certificate_revocation_started` row exists.
  - `multi_target_revocation_stops_between_targets`: key-scope revocation with 3 targets, stub delay 1 s, `begin()` after the first call returns; exactly one or two serials are in `openbao_revoked_serials`, the request is in the abandoned-revocation state of migration 0013, and a retry after "restart" (new state, no drain) completes all three.
  - `revocation_loop_deadline_stops_before_next_call`: with the deadline injected as 1 s and stub delay 700 ms, the loop stops after the second target.
  - `request_waiting_for_pool_does_not_hang` (Review Focus 4): pool of 1 connection held by the test; start an approve; `begin()`; `wait(3 s)`; release the connection only afterwards; the request ended (200 or 503) and `wait` returned within the grace.
- [ ] **Step 2:** Run `--test shutdown`; expected: compile failure.
- [ ] **Step 3: Implement** `shutdown.rs` (watch channel + `TaskTracker`), wire `main.rs`: `tokio::select!` on `signal()` → `begin()`; `axum::serve(...).with_graceful_shutdown(shutdown.draining())`; board accept loop stops accepting on `draining()` and lets open connections finish their current request; scheduler checks `is_draining()` between groups; after the listeners stop, `let left = shutdown.wait(grace).await;` → `eprintln!("event=shutdown_complete abandoned={left}")`, exit code 0 when `left == 0`, else 1. A second signal → immediate `std::process::exit(1)`. Background prune task is aborted as today.
- [ ] **Step 4: Revocation loop.** Pass a `deadline: Instant` and the `Shutdown` into the multi-target loop in `issuance.rs`; before each OpenBao call after the first, if `Instant::now() >= deadline || shutdown.is_draining()` take the existing failure path that records `openbao_revoked_serials` and audits `certificate_revocation_failed` with `reason = "interrupted"` and the counts.
- [ ] **Step 5:** `cargo test --locked --target $HOST --test shutdown` → pass; then the whole suite → pass.
- [ ] **Step 6: Process-level check** appended to `scripts/test.sh`: `docker compose kill -s TERM certsvc`, wait for exit, assert exit code 0 and `event=shutdown_complete abandoned=0` in its logs.
- [ ] **Step 7:** README: replace the "no graceful shutdown" sentences with the new behaviour, the grace variable, and what an abandoned task leaves behind. Update the `detached` doc comment.
- [ ] **Step 8: Commit** `certsvc: graceful shutdown drains approvals and revocations (CR-008)`.

### Task 5: Users — schema, system chain, invites, self-service

**Files:**
- Create: `migrations/0016_user_lifecycle.sql`, `migrations/0017_system_chain.sql`, `src/users.rs`, `tests/users.rs`
- Modify: `src/auth.rs` (login refuses non-active states; password/TOTP helpers made reusable), `src/audit.rs` (system chain constant), `src/model.rs`, every tenant-iterating query (`src/portal.rs:715` tenant list, `src/scheduler.rs`, `src/policy.rs`, `src/bundles.rs`) to go through the visible-tenants view, `tests/privilege.rs` (grants list), `tests/schema.rs`.

**Interfaces:**
- Produces (all in `users.rs`; `Actor` is the existing `AuthenticatedUser` or `Actor::Console` for CLI):
  - `pub const SYSTEM_TENANT: Uuid = Uuid::nil();`
  - `pub enum UserState { Invited, Active, Disabled, Removed }` — column `users.state text` replacing the meaning of `is_active` (`is_active` kept as a generated column `state = 'active'` so existing queries stay correct).
  - `pub struct InviteToken(String)` — 32 random bytes, base64url; `Debug` prints `<redacted>`; only `sha256` stored in `user_invites(user_id, token_hash, purpose ['invite','reset'], expires_at, used_at, created_by)`; TTL `pub const INVITE_TTL: Duration = 72 h`.
  - `pub async fn create_user(pool, actor: &Actor, tenant: Option<TenantScope>, email: &str, role: Role) -> Result<(Uuid, InviteToken), UserError>` — single-person cases only (ruling 3: approver by admin; first admin of a tenant by operator; operator by `Actor::Console`). Other cases return `UserError::NeedsApproval`.
  - `pub async fn accept_invite(pool, token: &str, password: &str, totp_secret: &str, totp_code: &str, now: u64) -> Result<Uuid, UserError>`; `pub fn new_totp_secret() -> String`.
  - `pub async fn change_own_password(pool, user: &AuthenticatedUser, current_password, totp_code, new_password) -> Result<(), UserError>`; `pub async fn reenrol_own_totp(pool, user, current_password, current_code, new_secret, new_code) -> Result<(), UserError>` — both delete the user's other sessions.
  - `pub enum UserError { NotFound, Forbidden, NeedsApproval, InvalidInvite, WeakPassword, BadCredentials, LastAdmin, LastOperator, EmailTaken, Conflict, Database }`.
  - Audit actions (ids only in `details`): `user_invited`, `user_enrolled`, `user_password_changed`, `user_totp_reenrolled`.
  - View `tenants_visible` (`WHERE NOT is_system`); `tenants.is_system boolean NOT NULL DEFAULT false`; system row inserted by 0017.

- [ ] **Step 1: Failing tests** in `tests/users.rs`:
  - `invite_then_enrol_then_login`: operator creates the first admin of a tenant → `(id, token)`; `accept_invite` with a confirmed TOTP code; `auth::login` succeeds; audit has `user_invited` on tenant **and** system chain, `user_enrolled` on tenant chain; no row's `details` contains the e-mail, the token or the secret.
  - `invited_user_cannot_log_in`.
  - `invite_is_single_use_and_expires` (Review Focus 2): second `accept_invite` → `InvalidInvite` and the first password still logs in; an invite with `expires_at` in the past → `InvalidInvite`; an invite for a user disabled in between → `InvalidInvite`.
  - `invite_requires_valid_totp_confirmation`: wrong code → `BadCredentials`, invite stays usable.
  - `admin_creates_approver_alone_but_not_admin`: second admin → `NeedsApproval`.
  - `approver_cannot_create_users` → `Forbidden`; `admin_cannot_create_in_other_tenant` → `Forbidden`/`NotFound`.
  - `change_own_password_revokes_other_sessions`; `reenrol_totp_needs_current_code`.
  - `system_tenant_is_invisible`: after creating two tenants, the tenant-list query, the scheduler's group enumeration and the policy enumeration return exactly those two; `INSERT INTO boards`/`certificates`/`users (hospital roles)` with the nil tenant fails (CHECK or trigger).
  - `operator_actions_chain_on_system_tenant`: `audit::verify_chain(SYSTEM_TENANT)` is OK after an operator invite.
  - `email_is_globally_unique_across_states`: inviting an address held by an invited/active/disabled user → `EmailTaken`.
- [ ] **Step 2:** Run `--test users`; expected: compile failure.
- [ ] **Step 3: Migrations.** 0016: `users.state` + backfill from `is_active` + generated `is_active`; `password_hash`/`totp_secret` nullable with CHECK (`state IN ('invited','removed')` ⇔ both NULL allowed, `active`/`disabled` ⇒ both NOT NULL); `removed_at`; `user_invites` table; grants `SELECT, INSERT, UPDATE` on `user_invites` to `certsvc_app`. 0017: `tenants.is_system`, the nil-UUID row, `tenants_visible`, CHECK/trigger keeping boards/certificates/requests/hospital users off the system tenant, `GRANT SELECT ON tenants_visible`. Compliance header: SOC 2 CC6.1/CC6.2/CC6.3, ISO 27001 A.5.16/A.5.18, HIPAA 164.308(a)(3)(ii)(C), 164.308(a)(4).
- [ ] **Step 4: Implement** `users.rs`; point tenant-iterating queries at `tenants_visible`; `auth::login` requires `state = 'active'` (same generic failure, same timing path as an unknown address).
- [ ] **Step 5:** `--test users` → pass; whole suite → pass (update the grants list in `tests/privilege.rs`).
- [ ] **Step 6: Commit** `certsvc: user states, invites and a system audit chain (gate I6, part 1)`.

### Task 6: Users — disable, remove, role change, two-person requests, break-glass

**Files:**
- Create: `migrations/0018_user_requests.sql`
- Modify: `src/users.rs`, `src/issuance.rs` + `src/policy.rs` (status `cancelled`), `src/portal.rs` (CSV export column values, request pages show `cancelled`), `tests/users.rs`, `tests/privilege.rs`.

**Interfaces:**
- Consumes: Task 5's `users.rs` items.
- Produces:
  - `pub enum UserAction { Create { email: String, role: Role }, Enable, Disable, Remove, ChangeRole(Role), ResetCredentials }`.
  - `pub fn needs_second_person(action: &UserAction, target_role: Option<Role>, operators_active: i64) -> bool` — pure; true for: any `ResetCredentials`; `Create`/`Enable`/`ChangeRole` *to* admin (except the first admin of a tenant by an operator); `Disable`/`Remove` of an admin; any operator action when `operators_active >= 2`.
  - `pub async fn act(pool, actor, tenant: Option<TenantScope>, target: Option<Uuid>, action: UserAction) -> Result<ActOutcome, UserError>`; `pub enum ActOutcome { Done { invite: Option<InviteToken> }, Requested(Uuid) }`.
  - `pub async fn decide_request(pool, actor, request_id: Uuid, decision: Decision /* Approve | Refuse(String) */) -> Result<ActOutcome, UserError>`; `pub async fn withdraw_request(pool, actor, request_id)`; `pub async fn expire_user_requests(pool) -> Result<u64, _>` (TTL = `issuance::PENDING_REQUEST_TTL_DAYS`, called from the scheduler tick).
  - `pub async fn break_glass_reset(pool, email: &str) -> Result<InviteToken, UserError>` (console only); `pub async fn pending_break_glass(pool, tenant: Uuid) -> Result<i64, _>`; `pub async fn acknowledge_break_glass(pool, actor, tenant: Uuid)` — the acknowledger must not be the reset user.
  - Table `user_requests(id, tenant_id /* system tenant for operators */, target_user, action text, payload jsonb, requested_by, decided_by, status ['pending','applied','refused','withdrawn','expired','cancelled'], refusal_reason, requested_at, decided_at)` with the same two-person CHECK as `policy_requests` and a unique partial index on `(target_user) WHERE status='pending'`.
  - Audit actions: `user_disabled`, `user_enabled`, `user_removed`, `user_role_changed`, `user_request_created|approved|refused|withdrawn|expired|cancelled`, `user_credentials_reset`, `user_break_glass_reset`, `user_break_glass_acknowledged`.
  - Approver rule: an active admin or approver of the same tenant other than the requester and other than the target, or an operator other than the requester; for system-tenant requests an operator other than requester and target.

- [ ] **Step 1: Failing tests** added to `tests/users.rs`:
  - `needs_second_person_table`: a table-driven test of the pure function covering every row of ruling 3.
  - `disable_revokes_sessions_and_cancels_requests`: the user's session token stops authenticating; their pending certificate request, policy request and user request become `cancelled` with `decided_by` = the disabler; approving the cancelled certificate request fails.
  - `disable_approver_is_single_admin`; `disable_admin_needs_second_person`.
  - `last_admin_cannot_be_disabled_or_removed` → `LastAdmin`; same for the last operator → `LastOperator`; also enforced when attempted by raw SQL as `certsvc_serve` (trigger).
  - `cross_disable_race_keeps_one_admin` (Review Focus 3): two admins A and B, a third C; pending requests "disable A" (by B) and "disable B" (by A); C and an operator approve both concurrently (`tokio::join!`) after C is disabled so that A and B are the only admins → exactly one approval succeeds, the other returns `LastAdmin`, one active admin remains.
  - `reset_is_two_person_and_token_goes_to_approver`: `act(ResetCredentials)` → `Requested`; the requester approving → `Forbidden`; the target approving → `Forbidden`; a second admin approving → `Done { invite: Some(_) }`; the old password and TOTP no longer log in; sessions gone; `accept_invite` with the new token works.
  - `remove_tombstones_and_frees_email`: row and id remain, `state='removed'`, credentials NULL, e-mail is `removed+<uuid>@invalid`; the original address can be invited again; audit rows of the removed user still verify.
  - `role_change_revokes_sessions`.
  - `request_refuse_withdraw_expire`: each terminal state, and none can later be approved.
  - `break_glass_reset_audits_on_both_chains_and_raises_banner`: `pending_break_glass(tenant) == 1` until a different user acknowledges; the reset user acknowledging → `Forbidden`.
  - `operators_single_until_two_exist`: with one operator, `Actor::Console` creates the second without a request; with two, an operator creating a third → `Requested`, and the console path writes `user_break_glass_reset`-class audit (`user_console_override`).
- [ ] **Step 2:** Run; expected: compile failure.
- [ ] **Step 3: Migration 0018**: `user_requests`; add `cancelled` to the status CHECKs and shape CHECKs of `requests` and `policy_requests` (`cancelled` ⇒ `decided_by IS NOT NULL AND decided_by <> requested_by`); triggers `users_keep_one_admin` / `users_keep_one_operator` (deferred constraint triggers, counting `state='active'` under `FOR UPDATE` on the tenant row / system row); break-glass marker columns or table. Grants: `SELECT, INSERT, UPDATE` on `user_requests`.
- [ ] **Step 4: Implement.** All state changes in one transaction that first locks the tenant row (system row for operators) `FOR UPDATE`, so the last-admin count is serialised.
- [ ] **Step 5:** `--test users` and the whole suite → pass.
- [ ] **Step 6: Commit** `certsvc: two-person account changes, tombstone removal, break-glass reset (gate I6, part 2)`.

### Task 7: Users — portal pages and CLI

**Files:**
- Create: `src/users_portal.rs`, `src/templates/{users,operators,invite,account,user_requests}.html`, `tests/users_portal.rs`
- Modify: `src/portal.rs` (merge router, nav links, dashboard banner), `src/cli.rs`, `src/main.rs`, README ("Users" section; remove gate I6 from "Production gates").

**Interfaces:**
- Consumes: Task 5/6 `users::*`.
- Produces routes (all POSTs CSRF-checked with the existing helper; HTML forms plus the JSON `/portal/api/...` twins following the existing boards pattern):
  - `GET /portal/tenants/{tenant_id}/users`, `POST .../users` (create), `POST .../users/{user_id}/{disable|enable|remove|role|reset}`
  - `GET /portal/tenants/{tenant_id}/user-requests`, `POST .../user-requests/{id}/{approve|refuse|withdraw}`
  - `POST /portal/tenants/{tenant_id}/break-glass/acknowledge`
  - `GET /portal/operators` + the same actions under `/portal/operators/...` (operator role only)
  - `GET|POST /portal/invite` (public; token in a POST body field, never in a URL or log), `GET|POST /portal/account` (own password / TOTP)
  - CLI: `certsvc user create-operator <email>`, `certsvc user reset <email> --break-glass`, `certsvc user list` (ids, roles, states, tenant ids; e-mail shown only here on the console).
- An invite or reset token is rendered exactly once in the response to the action that created it, with `Cache-Control: no-store`.

- [ ] **Step 1: Failing tests** in `tests/users_portal.rs` (drive the router with `tower::ServiceExt::oneshot`, as `tests/auth_rbac.rs` does):
  - `full_invite_flow_over_http`: operator creates tenant admin → response body contains a token; `POST /portal/invite` enrols; sign-in works.
  - `rbac_matrix`: for each route × role (operator, admin, approver, other-tenant admin, anonymous) the expected status (200/303, 403, 404, 303→login); table-driven.
  - `posts_without_csrf_are_refused` for every new POST route.
  - `token_response_is_no_store_and_shown_once`: reloading the users page does not show it.
  - `invite_page_is_throttled`: wrong tokens from one address hit the existing per-source limiter (429 after the limit).
  - `disabled_user_session_dies_mid_session`: next request → redirect to login.
  - `banner_shows_until_acknowledged`.
  - `approver_can_approve_reset_but_not_request_one`.
  - CLI: `cli::parse` table test for the three commands and bad usages; `create-operator` in prod with two existing operators writes `user_console_override`.
- [ ] **Step 2:** Run; expected: compile failure.
- [ ] **Step 3: Implement** routes, templates (plain forms in the existing style; every user-supplied string escaped by askama), CLI. `event=` log lines carry user ids only.
- [ ] **Step 4:** `--test users_portal` and the whole suite → pass; `cargo clippy --locked -- -D clippy::correctness` and `cargo fmt --check` → clean.
- [ ] **Step 5:** README: users section (who can do what, the two-person table, break-glass, first operator), HIPAA 164.308(a)(3)(ii)(C) note; delete I6 from the gates list; list what is still missing (no e-mail delivery, no WebAuthn).
- [ ] **Step 6: Commit** `certsvc: users portal and console commands (gate I6, part 3)`.

### Task 8: OpenBao hardening

**Files:**
- Create: `deploy/openbao/openbao.hcl`, `deploy/openbao/certsvc-policy.hcl`, `docker-compose.hardened.yml`, `scripts/test-hardened.sh`, `src/openbao_auth.rs`, `tests/hardened.rs`, `tests/support/gen_test_pki.rs` (or an `examples/` binary) producing a throwaway CA + server certificate with `rcgen`
- Modify: `src/openbao.rs`, `src/signer.rs`, `src/config.rs`, `src/cli.rs`, `src/main.rs`, README.

**Interfaces:**
- Produces:
  - Config: `CERTSVC_OPENBAO_ROLE_ID`, `CERTSVC_OPENBAO_SECRET_ID_FILE`, `CERTSVC_OPENBAO_CA_FILE`, `CERTSVC_OPENBAO_APPROLE_MOUNT` (default `approle`). Prod: AppRole required, `CERTSVC_OPENBAO_TOKEN` refused, address `https` (already enforced).
  - `pub enum openbao_auth::Credential { Static(String), AppRole { mount, role_id, secret_id_file } }`; `pub struct TokenSource` with `async fn token(&self) -> Result<String, OpenBaoError>` (login on first use, renew at 2/3 of TTL, re-login when renew fails) and `async fn invalidate(&self)`.
  - `OpenBaoClient::with_credential(address, Credential, ca_file: Option<&Path>, environment)`; on a 403 the client invalidates, logs in once and retries the request once (only for requests whose body is replayable; revoke and sign are).
  - `pub async fn openbao_auth::refuse_root(client) -> Result<(), OpenBaoError>` — `auth/token/lookup-self`; error when `policies` contains `root`. Called at prod startup.
  - `certsvc openbao-provision` — does what `OpenBaoBundleSigner::initialize`'s `ensure_*` calls do today, using `CERTSVC_OPENBAO_PROVISION_TOKEN` read from the environment for this command only. `OpenBaoBundleSigner::initialize(..., mode: InitMode /* Provision | VerifyOnly */)`; prod serve uses `VerifyOnly` and fails naming the missing mount/key (no secret values).
  - `certsvc issuer register <tenant-uuid> <shared|sub-ca>` — wraps `register_external_issuer`, audited `issuer_registered` on tenant and system chains; in prod enforces mounts `pki-shared` / `pki-tenant-<uuid>` and role names `t<tenant>-{board,workstation,recovery}`.
  - Policy file paths (exact): `pki-shared/sign/+`, `pki-shared/revoke`, `pki-tenant-+/sign/+`, `pki-tenant-+/revoke`, read on the CA cert paths the code fetches, `transit/sign/<ed25519>`, `transit/keys/<ed25519>` (read), `transit/encrypt/<wrap>`, `transit/decrypt/<wrap>`, KV v2 `data` read/create/update at the signer path, `auth/token/lookup-self`, `auth/token/renew-self`. Derive each from the request sites in `src/openbao.rs` and `src/signer.rs` and list site → path in the task report.

- [ ] **Step 1: Failing unit tests** (stub server, in `src/openbao_auth.rs` `#[cfg(test)]` and `tests/hardened.rs` unit part):
  - `approle_login_then_request_uses_client_token`; `token_is_renewed_before_expiry`; `static_token_refused_in_prod_config`; `root_policy_token_is_refused`.
  - `one_relogin_on_403_then_real_failure` (Review Focus 5): stub answers 403 once then 200 → success with exactly two logins; stub answering 403 always → error after exactly one retry.
  - `secret_id_file_is_reread_on_relogin` (rotation without restart); `Debug` of `Credential` redacts.
  - `verify_only_names_missing_key`: against a stub with no transit key → error text contains the key name and no token.
  - `issuer_register_enforces_prod_names`.
- [ ] **Step 2:** Run; expected: compile failure.
- [ ] **Step 3: Implement** `openbao_auth.rs`, client changes, `InitMode`, the two commands.
- [ ] **Step 4: Hardened stack.** `openbao.hcl`: `storage "raft"`, `listener "tcp" { tls_cert_file, tls_key_file, tls_min_version = "tls13" }`, `ui = false`, `disable_mlock` commented with the reason. Compose: OpenBao as a normal server (no `-dev`), PostgreSQL, `migrate`, `certsvc` with AppRole env and `CERTSVC_OPENBAO_CA_FILE`; images pinned as in Task 9. `scripts/test-hardened.sh` (project `certsvc-hardened-test`, cleanup trap `down -v`): generate PKI with the rcgen helper into a temp dir; `bao operator init -key-shares=1 -key-threshold=1 -format=json` (test only, said so in a comment), unseal, `bao audit enable file`, enable `pki`, `transit`, `kv-v2`, `approle`; write the policy; create the role with `token_ttl=60s token_max_ttl=5m secret_id_num_uses=0`; run `certsvc openbao-provision` with the init root token, then **revoke the root token**; create a dev tenant issuer with `bao` commands and `certsvc issuer register`; start certsvc with `CERTSVC_ENV=prod`-equivalent hardening checks on (a `CERTSVC_ENV=test` + `CERTSVC_ENFORCE_PROD_CHECKS=1` switch is acceptable if prod needs unrelated ceremony inputs; document it).
- [ ] **Step 5: Integration tests** `tests/hardened.rs` (`#[ignore]`, run by the script with `--ignored`): issue, renew, revoke, bundle sign all succeed across a token expiry (sleep past 60 s once); with the certsvc AppRole token: `GET sys/mounts` → 403, `GET transit/export/...` → 403, `POST pki-other/sign/x` → 403, `PUT transit/keys/<ed25519>/config` → 403, `POST sys/policies/acl/x` → 403; `http://` address refused; a server certificate from a different CA refused.
- [ ] **Step 6:** `scripts/test-hardened.sh` → `test-hardened: PASS`; `scripts/test.sh` → still PASS (dev path unchanged).
- [ ] **Step 7:** README: "OpenBao hardening" (the config, the policy, AppRole, provisioning order, production checklist: seal/auto-unseal, HA, backups, audit device, root token revoked — the first three stay pointers to the runbook and `KEY-002`); rewrite the affected limitation bullets.
- [ ] **Step 8: Commit** `certsvc: AppRole, least-privilege policy and a hardened OpenBao test stack (CR-008)`.

### Task 9: CI job verification and image pinning

**Files:**
- Create: `server/certsvc/scripts/ci-local.sh`
- Modify: `server/certsvc/docker-compose.yml`, `docker-compose.hardened.yml`, `Dockerfile` (digests), `.github/workflows/ci.yml` (job `certsvc`).

- [ ] **Step 1:** `docker manifest inspect openbao/openbao:2.4.0`, `postgres:16.4-bookworm`, `rust:1.95.0-bookworm`, `debian:bookworm-slim`; record for each the index digest and whether `linux/arm64` **and** `linux/amd64` are listed. If the openbao tag has no arm64 manifest: stop, report, and propose the nearest tag that has one — do not change the version silently.
- [ ] **Step 2:** Pin every image as `name:tag@sha256:<index digest>`.
- [ ] **Step 3: CI job.** Steps: nxcert-bundle host tests (unchanged); fmt + clippy; `server/certsvc/scripts/supply-chain.sh`; `server/certsvc/scripts/test.sh`; `server/certsvc/scripts/test-hardened.sh`. `timeout-minutes: 90`. `python3 tools/ci/check_workflow_policy.py` → pass.
- [ ] **Step 4: `ci-local.sh`.** `git clone --local` the worktree HEAD into a temp dir; run `docker run --rm --platform linux/arm64 -v /var/run/docker.sock:/var/run/docker.sock -v <clone>:<same absolute path> -w <same path> ubuntu:24.04@sha256:<digest> bash -c '<install curl, build-essential, docker CLI + compose plugin, rustup with the pinned toolchain; run the job steps in order>'`. The clone is mounted at the same absolute path inside and outside so Compose bind mounts resolve on the host daemon. Compose ports stay on 127.0.0.1 of the host: the inner test commands reach them through `host.docker.internal` (`--add-host=host.docker.internal:host-gateway`); make the scripts take `CERTSVC_TEST_HOST` (default `127.0.0.1`) for that.
- [ ] **Step 5:** Run `scripts/ci-local.sh 2>&1 | tee <ledger>/task-9-ci-local.log`. Expected: every step's pass line. Write in the report, verbatim: "This is an arm64 Linux container on an Apple Silicon host, not a GitHub runner."
- [ ] **Step 6: Commit** `certsvc: pin images by digest; CI job runs supply-chain, role-split and hardened gates`.

### Task 10: Controls, readiness and paste-ready text

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml` (`AC-006`, `CR-008`, `LOG-006`; `CR-009` only if its evidence text names a changed path), generated cross-walks via `python3 tools/compliance/ucf_export.py --emit`, `docs/PRODUCTION_READINESS.md` (certsvc paragraph), `server/certsvc/README.md` (final pass of "Known limitations" / "Production gates").
- Create: `<ledger>/paste-ready.md` with the text for the locked files: root `Makefile` (targets `test-certsvc` → `scripts/test.sh`, new `test-certsvc-hardened`, `certsvc-supply-chain`), `AGENTS.md` (`server/certsvc/` paragraph and Testing list), root `README.md` if it mentions certsvc.

- [ ] **Step 1:** Update each control's implementation and evidence fields to the new state; evidence = test names and scripts; status wording "host and Docker tests; not deployed; CI runner run pending".
- [ ] **Step 2:** `python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check` → clean. If `--emit` rewrites a file in the locked list, revert that file and put its diff in `paste-ready.md`.
- [ ] **Step 3:** `PRODUCTION_READINESS.md`: what closed (with evidence commands), what remains: first CI runner run (owner: restore Actions billing), Apache-2.0 exception decision (owner), PRIV-003 (owner), OpenBao seal/HA/backup runbook, refused-attempt auditing, superuser chain rewrite.
- [ ] **Step 4:** Final verification from the worktree root: `server/certsvc/scripts/supply-chain.sh`, `scripts/test.sh`, `scripts/test-hardened.sh`, `make test-certsvc`, `cargo fmt --check` and clippy in `server/certsvc`, `python3 tools/ci/check_tree_hygiene.py`. All pass lines go into the ledger.
- [ ] **Step 5: Commit** `docs: certsvc production gates state (AC-006, CR-008, LOG-006)`.

---

## After the last task

One whole-branch review by a fresh reviewer (security focus: privilege self-check bypasses, invite/reset token handling, two-person rule bypasses, shutdown races, policy file vs code paths). Then report to the owner. Merging `certsvc-gates` into `main` and pushing happen only on the owner's explicit word, after `git fetch` and a check that `origin/main` is still an ancestor.
