# certsvc production gates — design

Date: 2026-11-27. Scope: `server/certsvc/` (Plan C follow-up, "Plan E").
Evidence class for everything here: **host and Docker tests only**. Nothing is
board-verified and nothing here changes a board.

## Intent

The certificate service works end to end against a dev stack, but six gaps
block a production or pilot deployment (README "Known limitations" and
"Production gates", whole-service review 2026-11-26). This work closes the
ones that can be closed in code and tests, and writes down precisely what
remains for the owner. The reason is the audit story: today one database
login can rewrite the audit chain, accounts can only be made by unaudited SQL,
and a restart can cut a revocation in half. Those three undermine UCF
`AC-006`, `LOG-006` and `CR-008` however good the rest is.

## Goals

1. The serving process cannot bypass the append-only audit triggers.
2. A hardened OpenBao configuration exists, is tested, and certsvc runs on a
   least-privilege token against it.
3. Accounts have a complete, audited lifecycle, including a lost second factor.
4. SIGTERM lets in-flight approvals and revocations finish.
5. `server/certsvc/Cargo.lock` is under `cargo deny` and `cargo audit`.
6. The CI job is as verified as it can be without a runner, and the remaining
   step is one named owner action.

## Non-goals

- PRIV-003 (HIPAA business-associate question), board gates G0–G6, EFS2.
- OpenBao HA, KMS auto-unseal, backups and the HSM root ceremony: these stay
  in the operations runbook (UCF `KEY-002`). We ship a hardened single-node
  reference configuration, not a production cluster.
- Auditing refused attempts (bad CSR, failed sign-in), per-tenant TLS trust
  separation, and the scheduler notes in the README: separate follow-ups.
- Self-service password reset by email. The service sends no email.

## Anti-goals

- A production mode that silently falls back to the owner login, a root
  token, or `http`. Every hardening rule is a startup refusal in
  `CERTSVC_ENV=prod`, never a warning.
- A recovery path that one person can use alone without leaving a trace that
  a second person will see.
- Log or audit rows carrying e-mail addresses in free text beyond what the
  audit schema already stores; operational log lines carry ids and counts.
- Docs that say or imply board verification.

## Constraints

- The root `Makefile`, `AGENTS.md` and `README.md` hold another person's
  uncommitted work and must not be edited. New logic therefore lives in
  scripts under `server/certsvc/scripts/`; CI calls the scripts; the Makefile
  and AGENTS/README text is left paste-ready in the ledger.
- No OpenSSL or native-tls. No secrets committed; test credentials are
  disposable and labelled test-only.
- Docker: only the Compose projects `certsvc-test` and `certsvc-e2e` (and a
  new `certsvc-hardened-test`); never prune, never touch other containers.
- `make test-certsvc` and `make test-cert-sync` must keep passing unchanged
  from the caller's point of view.

## Approaches

**Lost second factor / credential reset** (the one decision put to the owner;
the owner chose "best practice"):

1. *Two-person in the portal plus a break-glass CLI* — chosen. Dual control
   for credential recovery is what NIST SP 800-63B (recovery must not be
   weaker than the authenticator it replaces) and the existing
   `policy_requests` two-person rule imply; break-glass covers the tenant
   with one person left.
2. *Single admin* — rejected: one compromised admin takes over every account
   in the tenant, including approvers, which defeats two-person approval.
3. *CLI only* — rejected as the only path: every reset needs server staff,
   so hospitals would keep shared accounts instead.

**Database role split** (my call): a separate `certsvc migrate` command run
with the owner URL, and serving on a login role that is a member of
`certsvc_app`. Alternatives rejected: `SET ROLE certsvc_app` after connect
(the session can `RESET ROLE`, so it is not a boundary); two URLs inside one
serving process (the owner credential stays in the serving process's memory
and environment).

**OpenBao** (my call): a second Compose file with a real (non-dev) server —
file/raft storage, TLS listener, explicit init and unseal by a test script,
audit device on — plus an HCL policy and AppRole login for certsvc.
Alternative rejected: documentation only; an untested policy file is the
kind of thing that is wrong on the first production start.

## Design

### 1. Serving login

- New command `certsvc migrate`: connects with `CERTSVC_MIGRATE_DATABASE_URL`
  (falls back to `CERTSVC_DATABASE_URL` in dev/test only), runs migrations,
  exits. A new migration makes the `certsvc_app` grants complete and sets
  `ALTER DEFAULT PRIVILEGES` so a later table without an explicit GRANT fails
  a schema test rather than production.
- Serve no longer migrates in prod. At startup it runs a **privilege
  self-check** on its own login and refuses to start in prod (warns in
  dev/test) when the login: is superuser, has `BYPASSRLS`/`CREATEROLE`, owns
  `audit` or `audit_heads`, or has UPDATE/DELETE/TRUNCATE/TRIGGER on them. It
  also checks the schema is at the expected migration version and refuses if
  not ("run certsvc migrate").
- `bootstrap --dev` and `dev-issuer --dev` keep migrating (dev only).
- The Compose stack creates a login role `certsvc_serve` (member of
  `certsvc_app`) by an init script and adds a one-shot `migrate` service that
  `certsvc` depends on; the certsvc container serves as `certsvc_serve`.
- Tests: the whole integration matrix runs through the restricted login (the
  test harness migrates as owner, then hands tests a `certsvc_serve` pool);
  new tests prove the self-check refuses an owner login in prod mode and that
  the serving login cannot `ALTER TABLE audit DISABLE TRIGGER`, UPDATE,
  DELETE or TRUNCATE.

### 2. OpenBao hardening

- `deploy/openbao/` under `server/certsvc/`: `openbao.hcl` (raft storage,
  TLS listener, `disable_mlock` documented, UI off), `certsvc-policy.hcl`
  granting exactly the paths the code calls (PKI sign and revoke on the
  registered mounts, transit sign on the Ed25519 key, transit encrypt/decrypt
  on the wrapping key, KV read/write at the signer path — derived from
  `src/openbao.rs` and `src/signer.rs`, nothing wildcarded beyond the tenant
  mount prefix), and a `docker-compose.hardened.yml`.
- certsvc gains AppRole login: `CERTSVC_OPENBAO_ROLE_ID` +
  `CERTSVC_OPENBAO_SECRET_ID_FILE`, token renewal before expiry, re-login on
  403. `CERTSVC_OPENBAO_TOKEN` stays for dev/test; prod refuses a static
  token when AppRole is not configured? — no: prod **requires** AppRole and
  refuses `CERTSVC_OPENBAO_TOKEN`, and at startup calls `auth/token/lookup-self`
  and refuses a token carrying the `root` policy.
- `CERTSVC_OPENBAO_CA_FILE` pins the OpenBao server CA (rustls).
- A script `scripts/test-hardened.sh` brings up `certsvc-hardened-test`:
  generates a throwaway CA with the project's own tooling or `rcgen` in a
  test binary (no OpenSSL), inits and unseals, enables audit, writes the
  policy and AppRole, then runs a focused test subset (issue, renew, revoke,
  bundle sign) plus negative tests: the certsvc token cannot read
  `sys/` paths, cannot export the transit key, cannot touch another mount.
- README gains a hardening section and a production checklist; seal/HA/backup
  stay pointers.

### 3. User lifecycle

Roles today: `operator` (no tenant), `hospital_admin`, `hospital_approver`.
E-mail is globally unique. Sessions cascade from users.

- **Creation by invite.** An operator creates tenant admins; a hospital admin
  creates admins and approvers of their own tenant; an operator creates
  operators. Creation stores the user as `invited` with a single-use invite
  token (random 32 bytes, only its SHA-256 stored, 72 h expiry) shown once to
  the creator to pass on out of band. The invitee opens the invite, sets a
  password (existing argon2 rules) and enrols TOTP (secret shown once, must
  confirm one code) — the creator never knows either secret.
- **First operator in production:** CLI `certsvc user create-operator
  <email>` prints the invite token on the server console. This is the only
  way an account appears without another account.
- **Disable / enable.** Admin (own tenant) or operator. Disable deletes the
  user's sessions in the same transaction and voids their pending invites
  and pending requests *as requester*. Rule: a tenant's last active admin
  and the last active operator cannot be disabled or removed (checked under
  a lock, also enforced by a DB trigger).
- **Remove.** Users are referenced by audit rows and requests, so removal is
  a tombstone: `removed_at` set, credentials wiped, e-mail replaced by a
  non-routable placeholder so the address can be re-invited; the row and id
  stay. No hard delete.
- **Role change** (admin ↔ approver within a tenant): revokes sessions.
- **Self-service:** change own password and re-enrol own TOTP while signed
  in, both requiring the current password and a current TOTP code; other
  sessions are revoked.
- **Reset (lost password or second factor) — two-person.** New table
  `user_requests` shaped like `policy_requests` (requested_by, decided_by,
  CHECK decided_by <> requested_by, pending/applied/refused/withdrawn/
  expired, one pending per target). An admin requests "reset credentials of
  user X"; a *different* active admin or approver of the same tenant approves
  (for operators: a different operator). Nobody approves a reset of their own
  account. On approval the target's credentials are wiped, sessions deleted,
  and a fresh invite token is shown once to the **approver**. The target then
  re-enrols as on invite. The same two-person rule covers: creating or
  enabling an admin, role change to admin, and disabling/removing an admin —
  account changes that weaken two-person control. Creating an approver or
  disabling an approver is single-admin (it does not grant the power to
  request).
- **Break-glass CLI:** `certsvc user reset <email> --break-glass`, on the
  server only. Works when no second person exists. Writes an audit row
  `user_break_glass_reset` that cannot be suppressed and shows a banner on
  the tenant dashboard (and operator page) until another user acknowledges
  it. Prints the invite token to the console.
- **Audit.** Every action above is an audit row with ids only. Operator-level
  actions have no tenant, and the chain is per tenant: add a reserved system
  chain (nil-UUID tenant row `system`, created by migration, invisible in
  tenant lists) so operator and CLI actions are hash-chained and exportable
  like the rest. Invite tokens and TOTP secrets never reach audit or logs.
- Portal: a Users page per tenant and an Operators page, server-rendered
  with the existing templates, CSRF-checked, same RBAC helpers.

### 4. Graceful shutdown

- SIGTERM and SIGINT: stop accepting on the portal and board listeners
  (`axum::serve(...).with_graceful_shutdown`, the board listener's own
  accept loop), stop the scheduler between groups (never mid-signature
  abort: it finishes or times out the current one), then wait for the
  detached issuance/renewal/approval/revocation tasks.
- Those tasks are registered in a `TaskTracker` held in app state; shutdown
  closes the tracker and waits up to `CERTSVC_SHUTDOWN_GRACE_SECONDS`
  (default 45: above the 30 s OpenBao timeout plus the 2 s started-row
  bound, below a typical 60 s orchestrator kill). After the grace it exits
  non-zero and logs the count of tasks abandoned; those end exactly like a
  process death today, with the `certificate_revocation_started` row as the
  trace. A second signal exits at once.
- During drain `/healthz` answers 503 so a proxy stops routing.
- Compose sets `stop_grace_period: 60s`. Tests: a revocation against a
  deliberately slow OpenBao stub completes when SIGTERM arrives mid-call; a
  new request during drain is refused; the grace expiry path is exercised.

### 5. Supply chain

- `server/certsvc/deny.toml`, starting from the root file with the same
  OpenSSL/native-tls bans, advisories and `yanked = "deny"`. Licence
  allow-list: the root list. **If certsvc's graph contains Apache-2.0-only
  crates** (the root list bans bare Apache-2.0 for GPL-2.0 linkage reasons),
  that is reported to the owner with the crate list rather than silently
  allowed: certsvc is a separate host program and the owner decides whether
  the root rule applies to it. Until decided the check lists them as
  explicit, named exceptions with a comment, so the gate is green and every
  exception is visible.
- CI: `cargo deny check` and `cargo audit` with `--manifest-path`/working
  directory for certsvc in the existing `cargo-deny`, `cargo-audit` and
  nightly jobs; the SBOM script covers the second lockfile. Any current
  advisory hit is fixed by a lockfile bump where possible, otherwise listed
  with a dated justification.
- `scripts/supply-chain.sh` runs the same locally.

### 6. CI job

- Verify `openbao/openbao:2.4.0` and `postgres:16.4-bookworm` publish
  linux/arm64 manifests; pin both by digest in Compose.
- Run the job's steps in a clean `ubuntu:24.04` linux/arm64 container on the
  Apple Silicon host with the Docker socket mounted, from a clean clone, and
  keep the log as evidence. This is not a runner run and the docs say so.
- CI job updated to call the scripts (role split, hardened stack, supply
  chain). Remaining owner action, recorded in the ledger and
  `docs/PRODUCTION_READINESS.md`: restore Actions billing and watch the
  first `certsvc` run.

### Documentation and controls

`server/certsvc/README.md` (limitations and gates rewritten to the new
state), UCF entries `AC-006`, `CR-008`, `LOG-006` and the generated
cross-walks via `ucf_export.py --emit` (only if those generated files are not
among the locked paths; otherwise paste-ready), `docs/PRODUCTION_READINESS.md`.
All wording: host/Docker evidence.

## Rulings after the builder check (2026-11-27)

These override the sections above where they differ. All are my calls unless
marked.

1. **Signer provisioning is a separate privileged step.** In prod the
   serving process never calls `sys/mounts` or creates keys: the
   `ensure_*` calls in `OpenBaoBundleSigner::initialize` become
   verify-only (missing object = startup refusal naming it). A new command
   `certsvc openbao-provision` does the mount, key and wrapped-seed creation
   and is run once by an administrator with a privileged token that certsvc
   never stores. The serving policy additionally grants read on
   `transit/keys/<ed25519 key>` (public half). Dev/test keep the automatic
   path.
2. **PKI policy and issuer registration.** Production mounts must follow the
   existing names: `pki-shared` or `pki-tenant-<uuid>`, roles
   `t<tenant>-{board,workstation,recovery}`. `register_external_issuer`
   enforces that in prod. The serving policy is static: `sign` and `revoke`
   on `pki-shared/*` and `pki-tenant-+/*` for those role names only. A new
   audited command `certsvc issuer register <tenant> <shared|sub-ca>`
   records an issuer that the administrator already created in OpenBao; it
   verifies the CA is readable and valid but creates nothing there.
3. **Second person for admins and operators.**
   - An operator creating the **first** admin of a tenant is single-person
     (no second person can exist) and audited on both chains.
   - Any further admin of a tenant: requested by an admin or operator,
     approved by a different active admin or approver of that tenant, or by
     an operator other than the requester.
   - Operators: the first comes from the CLI. While exactly one operator
     exists, further operators come from the same CLI (server access is the
     second factor of control). Once two or more exist, creating, disabling,
     removing or resetting an operator needs a second operator's approval in
     the portal, and the CLI path becomes break-glass (banner + audit).
4. **Shutdown grace and multi-target revocation.** The revocation loop gets
   an overall deadline of 40 s; when it would start another OpenBao call
   past the deadline, or when shutdown has begun, it stops *between*
   targets and takes the existing abandoned-revocation path
   (`openbao_revoked_serials`, migration 0013), which already converges on
   retry. So a drain never cuts a call in half, and the 45 s grace holds.
5. **Default privileges: the opposite reading is right.** No blanket
   default grant. `ALTER DEFAULT PRIVILEGES ... REVOKE ALL ... FROM
   certsvc_app` (and PUBLIC), plus a schema test with an explicit table →
   expected-privileges list that fails when a table is missing from the list
   or differs. Per-table grants stay deliberate.
6. **Disabled requester.** New terminal status `cancelled` on `requests`,
   `policy_requests` and `user_requests`: `decided_by` is the user who
   disabled the requester, never the requester. Constraint migration, CSV
   export and request pages updated. Reusing `refused`/`expired` would make
   the audit trail say something that did not happen.
7. **System chain.** A real `tenants` row with the nil UUID and
   `is_system = true`; a single `tenants_visible` helper/view is the only
   way tenant-iterating code (list page, scheduler, quotas, policies) reads
   tenants, and a test asserts the system row appears in none of them and
   cannot own users, boards or certificates (CHECK/trigger). Operator-level
   actions go on the system chain. Actions on a hospital user go on that
   tenant's chain. A break-glass reset or an operator acting on a tenant
   user goes on **both**, and the banner is driven by the tenant row.
8. **Variable names.** `CERTSVC_DATABASE_URL` keeps meaning "the serving
   login". The locked Makefile exports the owner URL under that name, so
   Compose stops reading it for the serving container: it uses
   `CERTSVC_SERVE_DATABASE_URL` and `CERTSVC_MIGRATE_DATABASE_URL` with
   in-file defaults, and the tests assert the running container's
   `current_user` is `certsvc_serve`, so a silent owner fallback fails a
   test.

## Order

5 (supply chain) → 1 (role split) → 4 (shutdown) → 3 (lifecycle) → 2
(OpenBao) → 6 (CI) → docs. Supply chain first so later dependency additions
are gated; role split before lifecycle so the new tables are born with the
right grants.

## Left to the builder

Table and column names, route paths, template layout, exact test names, how
the slow OpenBao stub is built, and whether AppRole renewal is a task or
lazy on use.
