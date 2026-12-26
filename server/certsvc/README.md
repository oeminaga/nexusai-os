# certsvc — NexusAI certificate service

Multi-tenant certificate management for NexusAI boards: one tenant per
hospital, a server-rendered portal (password + TOTP), CSR-only issuance through
OpenBao PKI, two-person approvals, signed NXCB trust bundles for the boards
(online over mTLS or offline as a file), and a per-tenant hash-chained audit.

Design: `docs/superpowers/specs/2026-11-24-certificate-service-design.md`.
Plan: `docs/superpowers/plans/2026-11-24-certsvc.md`. UCF controls: `AC-006`,
`CR-008`, `LOG-006`, open question `PRIV-003` (`docs/compliance/UCF.md`).

**Development stack only.** OpenBao runs in dev mode (in memory, root token,
no seal). Every credential in `.env.example` and in this file is a disposable,
obviously fake development value. A second, hardened test stack (non-dev
OpenBao, TLS, raft, AppRole, least-privilege policy) proves the production
OpenBao rules in host and Docker tests ("OpenBao hardening" below).
Production OpenBao (seal / KMS auto-unseal, HA, backups), the HSM root
ceremony and the production deployment are covered by a separate operations
runbook, not here.

Key custody in one paragraph: certsvc never receives a private key that can
open patient data. Workstation, recovery and board keys are generated on the
customer side; certsvc only signs their CSRs. The bundle ROOT key never touches
the server: an offline ceremony signs the service's signer public keys, and
certsvc holds only the SIGNER key (Ed25519 in OpenBao transit, ML-DSA-65 seed
stored only transit-wrapped).

## Layout

| Path | Role |
|---|---|
| `src/portal.rs`, `src/templates/` | Portal (HTML) and `/portal/api` (JSON), session RBAC, CSRF |
| `src/auth.rs`, `src/rbac.rs` | argon2 + TOTP sign-in, hash-only sessions, tenant scope |
| `src/users.rs`, `src/user_requests.rs`, `src/users_portal.rs`, `src/cli.rs` | Account lifecycle: invites, two-person account changes, break-glass; users portal and `certsvc user` |
| `src/csr.rs`, `src/issuance.rs`, `src/openbao.rs` | CSR checks, quota, approvals, OpenBao PKI |
| `src/bundles.rs`, `src/signer.rs`, `src/scheduler.rs` | NXCB builder, `BundleSigner`, refresh scheduler |
| `src/board_api.rs` | Board mTLS listener: `GET /v1/boards/self/bundle?after=<seq>` |
| `src/audit.rs`, `migrations/0005_audit_chain.sql` | Hash-chained audit, verification, CSV export |
| `migrations/` | Schema; tenant boundaries and immutability are database constraints |
| `tests/` | Integration tests against real PostgreSQL + OpenBao containers |

## Tests

From the repository root:

```bash
make test-certsvc
```

It starts its own disposable Compose project (`certsvc-test`, test-only
credentials), runs every test crate against real PostgreSQL 16 and OpenBao
2.4 — tenant isolation, quota, two-person approval, CSR checks, renewal,
revocation, bundle sequence, audit tamper detection — checks the migrated
service's `/healthz`, and removes the containers and volumes on exit.
`server/certsvc/scripts/test.sh` does the same and additionally asserts the
serving login (README "Database roles"); the test crates get a pool signed in
as `certsvc_serve` (`tests/common`), and SIGTERM must drain cleanly
(`test-certsvc: PASS serving_login=certsvc_serve shutdown=clean`).

| Script | What | Last line |
|---|---|---|
| `scripts/test.sh` | every test crate, `/healthz`, serving login, prod owner refusal, SIGTERM drain (project `certsvc-test`) | `test-certsvc: PASS ...` |
| `scripts/test-hardened.sh` | non-dev OpenBao: AppRole, policy, TLS 1.3, 13 counted `403`s, sub-CA leg ("OpenBao hardening"; project `certsvc-hardened-test`) | `test-hardened: PASS ...` |
| `scripts/supply-chain.sh` | cargo-deny + cargo-audit, one ignore list (needs both tools; `CARGO_AUDIT_DB=<dir>` where `~/.cargo/advisory-db` is cargo-deny's) | `supply-chain: OK ...` |
| `scripts/ci-local.sh` | the CI job's steps in a pinned ubuntu:24.04 arm64 container against the local Docker daemon (not a GitHub runner; needs several GB in the Docker VM) | `ci-local: PASS all steps` |

The CI job `certsvc` (`.github/workflows/ci.yml`) runs the `nxcert-bundle`
host tests, `cargo fmt --check` and `cargo clippy --locked -- -D
clippy::correctness` here, then the first three scripts. It has not run on
a GitHub runner yet. The test scripts reach the Compose ports on
`CERTSVC_TEST_HOST` (default `127.0.0.1`).

## Development runbook

Everything below was run end to end on the dev stack before the role split
(2026-11-26). The `serve-role` / `migrate` lines of step 1 came with the role
split (2026-11-27); the same sequence runs in `scripts/test.sh`, but this
walk-through was not re-run as written. Commands run from the repository
root unless noted. Keep the work directory (here `.state/certsvc-dev`,
which git ignores) out of the repository.

### 1. Start PostgreSQL and OpenBao (dev mode)

```bash
compose="docker compose --env-file server/certsvc/.env.example -f server/certsvc/docker-compose.yml -p certsvc-dev"
$compose up -d --wait postgres openbao
```

`make certsvc-dev-up` starts the same stack plus a containerised certsvc with
the portal only (no ceremony files are mounted into the container). For the
full flow, run certsvc on the host against the two containers. The schema
owner `certsvc` only migrates; certsvc serves as `certsvc_serve`, which the
postgres container created at first start ("Database roles"):

```bash
$compose up serve-role                                # idempotent; for a volume older than the role split
export CERTSVC_MIGRATE_DATABASE_URL=postgres://certsvc:certsvc-dev-only@127.0.0.1:55432/certsvc
export CERTSVC_DATABASE_URL=postgres://certsvc_serve:certsvc-serve-dev-only@127.0.0.1:55432/certsvc
export CERTSVC_OPENBAO_ADDR=http://127.0.0.1:58200
export CERTSVC_OPENBAO_TOKEN=certsvc-dev-root-token
export CERTSVC_ENV=dev CERTSVC_BUNDLE_SIGNER=openbao
export CERTSVC_LISTEN_ADDR=127.0.0.1:8080
(cd server/certsvc && cargo build --locked)
CERTSVC="$PWD/server/certsvc/target/$(rustc -vV | sed -n 's/^host: //p')/debug/certsvc"
"$CERTSVC" migrate                                    # migrate: schema at version <n>
W=.state/certsvc-dev && mkdir -p $W/ceremony $W/client
```

Serving with the owner URL still works in dev (it prints
`event=serving_privilege_warning violations=<n>`); `CERTSVC_ENV=prod`
refuses it.

### 2. Offline root / signer ceremony (dev: `mkbundle`)

The service exports its signer PUBLIC keys; the root signs them offline; only
the signer certificate and the root PUBLIC keys go back to the service.

```bash
"$CERTSVC" signer-public-keys $W/ceremony/signer      # creates the transit key + wrapped ML-DSA seed on first use
MKBUNDLE="cargo run --locked --quiet -p nxcert-bundle --features alloc --target $(rustc -vV | sed -n 's/^host: //p') --example mkbundle --"
$MKBUNDLE keygen $W/ceremony/root                    # dev root; in production this is the offline HSM ceremony
now=$(date +%s)
$MKBUNDLE signer --root $W/ceremony/root --key $W/ceremony/signer --key-id 1 \
  --not-before $((now - 60)) --not-after $((now + 365*86400)) -o $W/ceremony/signer.bin
```

The signer validity is capped at 366 days by every verifier. `root.ed25519` and
`root.mldsa65` are the root's raw private seeds: they stay with the ceremony,
never on the service host, and certsvc refuses a root path that is not a
`.pub` file. With `CERTSVC_BUNDLE_SIGNER=file` (dev/test only; refused in
`prod`) the signer seeds come from `mkbundle keygen` instead and are passed as
`CERTSVC_BUNDLE_FILE_ED25519_SEED` / `CERTSVC_BUNDLE_FILE_MLDSA65_SEED`.

### 3. First operator, tenant and hospital users

```bash
PW=disposable-dev-password-change-me
SECRET=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP                # public example TOTP secret; dev only
totp() { python3 -c 'import base64,hmac,hashlib,struct,time,sys;k=base64.b32decode(sys.argv[1]);h=hmac.new(k,struct.pack(">Q",int(time.time())//30),hashlib.sha1).digest();o=h[-1]&15;print("%06d"%((struct.unpack(">I",h[o:o+4])[0]&0x7fffffff)%1000000))' "$1"; }
CERTSVC_BOOTSTRAP_EMAIL=operator@example.invalid CERTSVC_BOOTSTRAP_PASSWORD=$PW \
  CERTSVC_BOOTSTRAP_TOTP_SECRET=$SECRET CERTSVC_BOOTSTRAP_ROLE=operator "$CERTSVC" bootstrap --dev

export CERTSVC_BUNDLE_SIGNER_CERT=$W/ceremony/signer.bin
export CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC=$W/ceremony/root.ed25519.pub
export CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC=$W/ceremony/root.mldsa65.pub
export CERTSVC_SCHEDULER_INTERVAL_SECONDS=5          # dev: build bundles quickly
"$CERTSVC" &                                         # portal on 127.0.0.1:8080 + scheduler
until curl -fsS http://127.0.0.1:8080/healthz >/dev/null 2>&1; do sleep 1; done

P=http://127.0.0.1:8080/portal
login() { rm -f "$1"; curl -fsS -c "$1" -o /dev/null -X POST $P/login \
  --data-urlencode "email=$2" --data-urlencode "password=$PW" --data-urlencode "totp=$(totp $SECRET)"; }
csrf() { awk '$6=="certsvc_csrf"{print $7}' "$1"; }

login $W/op.jar operator@example.invalid
curl -fsS -b $W/op.jar -o /dev/null -X POST $P/tenants --data-urlencode "csrf_token=$(csrf $W/op.jar)" \
  -d slug=demo-hospital --data-urlencode "display_name=Demo Hospital" -d plan=standard \
  -d board_quota=10 -d workstation_quota=15
TENANT=$($compose exec -T postgres psql -U certsvc -d certsvc -tAc "SELECT id FROM tenants WHERE slug = 'demo-hospital'")

for who in admin:hospital_admin approver:hospital_approver; do
  CERTSVC_BOOTSTRAP_EMAIL=${who%%:*}@example.invalid CERTSVC_BOOTSTRAP_PASSWORD=$PW \
  CERTSVC_BOOTSTRAP_TOTP_SECRET=$SECRET CERTSVC_BOOTSTRAP_ROLE=${who##*:} \
  CERTSVC_BOOTSTRAP_TENANT_ID=$TENANT "$CERTSVC" bootstrap --dev
done
"$CERTSVC" dev-issuer --dev $TENANT shared           # dev only: disposable OpenBao PKI mounts + roles
```

The operator manages tenants, plans and quotas only; it can never read or
approve a tenant's certificates. The default policy is `approval_mode = all`,
so every request needs a second person (an approver) to approve it. See
"Two-person control" below for what no setting can switch off.

A TOTP code signs a user in once: the server stores the last accepted time
step per user (`users.totp_last_step`) and refuses any code at or below it, so
signing the same user in again needs the next code (wait up to 30 s).

### 4. First CSR → approval → issuance

Keys are made on the customer side; only the CSR goes to the service. The
default group is the whole hospital (group id = tenant id). A bundle needs one
active recovery certificate before it can be built.

```bash
login $W/admin.jar admin@example.invalid; A=$(csrf $W/admin.jar)
BOARD=$(curl -fsS -b $W/admin.jar -H 'content-type: application/json' -X POST $P/api/tenants/$TENANT/boards \
  -d "{\"csrf_token\":\"$A\",\"group_id\":\"$TENANT\",\"board_serial\":\"OPI5B-0001\",\"display_name\":\"Ward 3 board\"}" \
  | python3 -c 'import json,sys;print(json.load(sys.stdin)["board_id"])')

for kind in recovery workstation board; do
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj "/CN=$kind" \
    -keyout $W/client/$kind.key.pem -out $W/client/$kind.csr.pem
  python3 -c 'import json,sys; b={"csrf_token":sys.argv[2],"certificate_kind":sys.argv[3],"group_id":sys.argv[4],"csr":open(sys.argv[1]).read()}; sys.argv[3]=="board" and b.update(board_id=sys.argv[5]); print(json.dumps(b))' \
    $W/client/$kind.csr.pem "$A" $kind $TENANT $BOARD > $W/$kind.req.json
  curl -fsS -b $W/admin.jar -H 'content-type: application/json' -X POST \
    $P/api/tenants/$TENANT/requests/issue --data @$W/$kind.req.json > $W/$kind.out.json   # status "pending"
done

login $W/approver.jar approver@example.invalid; B=$(csrf $W/approver.jar)
for kind in recovery workstation board; do
  REQ=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["request_id"])' $W/$kind.out.json)
  curl -fsS -b $W/approver.jar -H 'content-type: application/json' -X POST \
    $P/api/tenants/$TENANT/requests/$REQ/approve -d "{\"csrf_token\":\"$B\"}" \
    | tee $W/$kind.issued.json; echo   # status "issued" + serial + certificate_id
done
BOARD_CERT=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["certificate_id"])' $W/board.issued.json)
```

The same steps exist as HTML forms in the portal (`/portal/tenants/<id>/requests`).

### 5. Bundle download (offline delivery)

The scheduler builds the group's bundle on its next tick once the recovery
certificate exists; until then the download answers `404`.

```bash
until curl -fsS -b $W/admin.jar -o $W/demo-hospital.nxcb $P/tenants/$TENANT/bundles/latest; do sleep 2; done
```

Copy the file to the board (SFTP to `/var`) and run `cert load` there.

### 6. Board API over mTLS

The board listener needs an ordinary TLS server certificate. It re-reads the
tenants' issuing-CA certificates (its client trust anchors) and the revoked
serials from the database at most once per `TRUST_CACHE_TTL` (2 s,
`src/board_api.rs`; each reload is one read-only database transaction
bounded at the database by `TRUST_RELOAD_DB_TIMEOUT`, 2.5 s `lock_timeout` and
`statement_timeout`, and at the client by `TRUST_RELOAD_TIMEOUT`, 3 s; a
timeout counts as a failed reload), not per connection, so a flood of unauthenticated TCP
connections cannot turn into database load that starves the portal (one
reload at a time; connections in between use the cached snapshot). It can
start before any issuer exists (every client is refused until one does), and
a new tenant issuer is trusted within 2 s without a restart. Revocation
latency: the TLS handshake refuses a revoked certificate at most 2 s after
the revocation commits; every authenticated request additionally re-reads the
certificate's status, issuer and board, so a revoked or retired certificate
gets `403` immediately even inside that window. A database error while
reloading the trust refuses every connection until the next reload attempt
2 s later (fail closed):

Use an ML-DSA-65 key for this listener. Devices built with default settings
accept only the X25519MLKEM768 key exchange and an ML-DSA-65 server
certificate (since 2026-12-03). With an RSA or ECDSA certificate the service
still starts, but logs `event=board_listener_classical_certificate`: only
devices built with `NEXUSAI_ALLOW_CLASSICAL=1` can then connect. The
certificate each board presents is still ECDSA P-256. The commands below need
OpenSSL 3.5 or newer, and a `curl` linked to it (the `curl` of macOS is not):

```bash
openssl req -x509 -newkey ML-DSA-65 -nodes -days 30 \
  -subj /CN=localhost -addext subjectAltName=DNS:localhost \
  -keyout $W/board-service.key.pem -out $W/board-service.crt.pem
kill %1; wait %1 2>/dev/null || true
export CERTSVC_BOARD_TLS_CERTIFICATE=$W/board-service.crt.pem
export CERTSVC_BOARD_TLS_PRIVATE_KEY=$W/board-service.key.pem
export CERTSVC_BOARD_LISTEN_ADDR=127.0.0.1:8443
"$CERTSVC" &
until curl -fsS http://127.0.0.1:8080/healthz >/dev/null 2>&1; do sleep 1; done

# The issued board certificate (public material) from the portal; admins and
# approvers may download it, operators may not.
curl -fsS -b $W/admin.jar -o $W/client/board.crt.pem \
  $P/tenants/$TENANT/certificates/$BOARD_CERT/certificate.pem

curl --cacert $W/board-service.crt.pem --cert $W/client/board.crt.pem --key $W/client/board.key.pem \
  -D - -o $W/board.nxcb "https://localhost:8443/v1/boards/self/bundle?after=0"
```

Responses: `200` with the raw `.nxcb` bytes (`application/octet-stream`,
`X-NXCB-Seq`, `X-NXCB-Not-After` Unix seconds) when the board is behind;
`204` when `after` equals the latest sequence; `400` for a malformed or
ahead-of-server `after`; `404` before any bundle exists; `403` for a client
certificate that is trusted but not a usable board identity (deactivated
board, retired certificate, no stored certificate with exactly these bytes in
the tenant it names, not signed by that tenant's issuer). A missing,
untrusted, expired or revoked client certificate fails the TLS handshake (a
certificate revoked less than `TRUST_CACHE_TTL` ago gets `403` instead).

Renewal hand-off (migrations 0008/0009). Renewing a board certificate retires
the old one, but the board learns its renewed certificate only from a bundle
it fetches with the certificate it holds. The retired predecessor may
therefore still fetch the bundle while ALL of these hold: its successor is
`issued`, the successor has never checked in, and the hand-off has not
expired — `handoff_expires_at`, set at renewal to `RENEWAL_HANDOFF_DAYS`
(7 days, `src/issuance.rs`; a board polls every 6 h with back-off of at most
6 h, so a healthy board closes the hand-off within about 12 h). Otherwise
the predecessor gets `403` (`certificate_retired`). A retired certificate can
be revoked through the normal revocation request (same approval policy and
audit rows); revoking either the predecessor or the successor closes the
hand-off at once. The predecessor receives the same group bundle as any board
of the group — bundles are signed per group, so there is nothing narrower to
serve it. A board certificate that has not checked in yet cannot be renewed
again while its own predecessor's hand-off is open (`409`: the board still
holds only the predecessor and would be stranded); the certificates page
shows "Hand-off open until …" next to the revoke form of such a predecessor,
because revoking it then strands the board too.

**Renewal is not a key rotation.** It re-signs the SAME public key, so a
predecessor and its successor carry one key. Revoking one of them never
removes trust in that key. If a key is suspect (leaked, lost board, copied
card), revoke EVERY certificate that carries it and re-enrol the board or
workstation with a NEW key; never "renew away" from a suspect key. A
revocation request therefore names its scope (migrations 0010/0011):

- `scope=key`: the named certificate and every other non-revoked (issued or
  retired) certificate of the tenant with the same public key, revoked in
  the ONE approved action (same RBAC, tenant scoping and two-person
  approval), one `certificate_revoked` audit row per certificate, AND the key
  is banned in this tenant (`revoked_keys`): it is refused for issuance and
  renewal from then on (`409`, "enrol with a new key"); the device must be
  re-enrolled with a new key. The set is recomputed when the approved
  request executes, so a successor created by a renewal approved in the
  meantime is covered.
- `scope=certificate`: the named certificate only, for example to end a
  hand-off early or to clean up a retired predecessor. Nothing is banned:
  the other certificates on the key keep working and an issued one can
  still be renewed. If the key is still live on another certificate, the
  outcome (`live_key_siblings` in the JSON response) and the audit row
  (outcome `revoked_key_still_live`, details `live_key_siblings`) say so.
- No `scope` (JSON API or form): refused with `400` (naming both values)
  when the key is live on another certificate (issued, or retired with an
  open hand-off) — the two scopes then differ in what keeps working, so the
  caller must choose. With no live sibling, an absent scope means
  `certificate`: "revoke this certificate" revokes exactly that one and
  bans nothing; a ban is always explicit. Revocations filed before 0010
  executed as `certificate`; only executed `key` revocations were
  backfilled into `revoked_keys` by 0011, so a key whose certificate was
  revoked certificate-only is renewable again.

The certificates page lists, for each certificate, the other certificates
with the same public key and always offers both scopes, each label saying
exactly what happens. It preselects "this certificate only" for a retired
certificate whose hand-off is closed (routine cleanup: it authenticates
nowhere) and key scope otherwise. The requests queue and the request page
(and `affected_now` in the request JSON) show the approver which
certificates the revocation would revoke if executed now; the set is
recomputed at execution. The ban check is tenant-scoped and says nothing
about other tenants; it is race-free only because every issuing, renewing
and revoking path takes the tenant's policy row `FOR UPDATE` first.

Partial OpenBao failure. A key-scope revocation calls OpenBao once per
certificate, siblings first and the named certificate LAST, then updates
the database. A certificate that expired more than a day ago (the same
clock-skew margin as the board listener) is revoked in the database only:
it authenticates nowhere, and OpenBao answers `400` "not found" for a
serial `tidy_cert_store` removed. If an OpenBao call (or the database step
after OpenBao) fails, the transaction rolls back — an approved request is
`pending` again, a direct request is not recorded — and a separate
`certificate_revocation_failed` audit row (outcome `openbao_failed`)
records the request id, scope, the serials OpenBao DID revoke and the
failed serial. Retry the approval (or resubmit): OpenBao 2.4.0 answers
`200` with the original revocation time for an already revoked serial, so
the retry converges. Until then those serials are revoked in OpenBao (CRL)
but still trusted by certsvc's own board listener — the audit row is how an
operator sees it.

Deactivate or reactivate a board (hospital admin, CSRF-checked, audited
`board_deactivated` / `board_reactivated`; the HTML form is on the boards
page):

```bash
curl -fsS -b $W/admin.jar -H 'content-type: application/json' -X POST \
  $P/api/tenants/$TENANT/boards/$BOARD/deactivate -d "{\"csrf_token\":\"$A\"}"; echo   # or /reactivate
```

A deactivated board gets `403` at check-in and its identity leaves the next
bundle; its certificates are untouched, so reactivation restores both.
Deactivation is not under the two-person approval policy (`approval_mode`
governs certificate requests; board enrolment is admin-only too) — to end a
board's identity for good, revoke its certificate, which is. A board that
migration 0004 quarantined for an NXCB-unencodable serial cannot be
reactivated (`409`).

Check-ins are audited per board per OUTCOME CHANGE, not per poll: action
`board_checkin`, actor `board:<board-id>`, the client certificate serial, and
outcome `first_seen`, `bundle_served` (a new sequence), `up_to_date`,
`no_bundle` or `refused` (details: board/group id, HTTP status, seq or
reason). The last audited outcome per board lives in `board_checkin_state`
(migration 0007) and is updated in the same transaction as the row; 200 and
204 for the same sequence are one outcome, so a board polling every 6 h with
`204` writes nothing. Auditing is fail-open for this read-only endpoint: if
the row cannot be written the board still gets its response, the failure is
logged (`event=board_checkin_audit_failed`), and the next poll writes the
row. Refusals at the TLS handshake (revoked, expired or untrusted
certificate) are NOT audited per tenant: before authentication completes the
tenant named in the certificate is unverified, so such rows could be forged
into another tenant's chain. The same holds for `403`s where no stored board
certificate matches the presented bytes.

### 7. Audit export

```bash
curl -fsS -b $W/admin.jar -o $W/audit.csv $P/tenants/$TENANT/audit/export.csv
```

Stop with `kill %1` and `$compose down` (add `-v` to drop the dev database).

## Two-person control

Whole-service review C1/I1/I2 (2026-11-26). One hospital admin cannot weaken
approval and then act alone:

- **Policy changes that weaken control are requests.** `policy::update`
  applies a change at once only when it weakens nothing; otherwise it files a
  `policy_requests` row (migration 0012, at most one pending per tenant) that
  takes effect only when an active approver of the tenant other than the
  requester approves it (`/portal/tenants/<id>/policy`, or
  `POST /portal/api/tenants/<id>/policy/requests/<rid>/approve|refuse|withdraw`).
  Weakening (`policy::weakened_fields`):
  - `approval_mode` toward `off` (`all` > `revoke+recovery` > `off`);
  - `issuing_ca`: any change (a trust change, never one person's call);
  - `delivery_mode`: allowing a channel that was not allowed;
  - raising `board_validity_days`, `workstation_validity_days`,
    `recovery_validity_days` or `bundle_lifetime_days`;
  - adding an `allowed_key_types` entry or an `rsa_key_sizes` entry.

  The reverse of each applies at once, as does `renewal_reminder_days` either
  way (a log-line notice, not a control). Quotas and plan are operator-owned
  and never editable by a hospital admin. Approval applies exactly the change
  shown: it is refused (`Stale`) when the live policy changed since the
  request was filed. Approvers can read the policy page, its requests and the
  last 50 policy audit rows. `bootstrap --dev` still writes the initial state
  directly.
- **Recovery always needs a second person,** whatever `approval_mode` says:
  issuing, renewing (replacing) and revoking a recovery certificate are
  always pending requests. **A tenant with only one user (or with no active
  approver) therefore cannot get a recovery certificate**, and cannot weaken
  its policy; both are refused with a message that says why. Add an approver
  account first.
- **Approvers see what they approve** (request list, request page, and the
  same fields in `GET /portal/api/tenants/<id>/requests[/<rid>]`): requester,
  kind, group, board serial, the subject the role assigns, validity, issuer,
  the SHA-256 of the public key (`public_key_sha256`, over the
  SubjectPublicKeyInfo DER), the key algorithm, the target serial of a
  renewal or revocation, the certificates a revocation would revoke now, and
  for a recovery request a warning naming the recovery certificate it
  replaces. Check the fingerprint with the key holder out of band before
  approving a recovery request; the holder computes it from the CSR with
  `openssl req -in recovery.csr.pem -noout -pubkey | openssl pkey -pubin -outform DER | openssl dgst -sha256`.
- **Pending requests can be refused and expire.** An approver other than the
  requester refuses with a reason (`/requests/<rid>/refuse`); the requester
  may withdraw their own request (`/requests/<rid>/withdraw`; withdrawing
  only stops an action that has not happened, so it needs no second person,
  and nobody can withdraw another admin's request). A request pending longer
  than `issuance::PENDING_REQUEST_TTL_DAYS` (7 days) can never execute:
  approval re-checks the age, and the scheduler marks it `expired`. A
  request whose requester was deactivated is not executed. Refusals,
  withdrawals and expiries are audit rows (`request_refused`,
  `request_withdrawn`, `request_expired`, `policy_change_*`); the queue
  shows each request's age and expiry.
- Every revocation attempt first writes a `certificate_revocation_started`
  audit row (targets, before the first OpenBao call, its own transaction,
  bounded to 2 s, best effort). A failure after OpenBao revoked, at any
  later step up to the commit, is a divergence (below).
- A revocation is **retry needed** (column `requests.retry_needed`,
  migration 0013) only when an attempt DIVERGED: OpenBao revoked at least
  one of its serials and the database step then rolled back. A failure with
  nothing revoked (OpenBao down on the first call) leaves an ordinary pending
  request. A retry-needed revocation cannot be refused, withdrawn or expire;
  it stays pending, keeps blocking renewals of its key, and its retry is
  executed even if the requester has been deactivated and converges if
  another request revoked its certificate meanwhile. When the retry cannot
  succeed (target no longer revocable, a sibling unknown to OpenBao after a
  restore), an approver other than the requester closes it with "Close
  unreconciled" and a written reason (`POST .../requests/<rid>/abandon`):
  status `abandoned`, audit row `revocation_abandoned_unreconciled` listing
  the serials OpenBao revoked (`requests.openbao_revoked_serials`) and
  `"reconciled": false`. The operator must then compare those serials with
  OpenBao's revoked list and, for each one certsvc still shows live, file a
  new revocation (OpenBao answers 200 for a serial it already revoked) or
  deactivate and re-enrol the device. Until then certsvc stays inconsistent
  with OpenBao: boards still authenticate with, and bundles still list,
  certificates OpenBao revoked. If OpenBao no longer knows a serial (after a
  restore) a new revocation fails the same way; a board is then deactivated
  and re-enrolled, while a workstation or recovery certificate unknown to
  OpenBao can only leave the bundles by a database change as the owner:
  this is a production gate (no audited "revoke in certsvc only" exists).
- A request never leaves a terminal state (`issued`, `refused`, `withdrawn`,
  `expired`, `abandoned`; policy: `applied`, `refused`, `withdrawn`,
  `expired`): a database trigger refuses the change (migration 0013).
- Workstation certificates are export recipients too: below approval mode
  `all`, one admin issues them alone. The queue and the policy page say so,
  and lowering the mode is itself a change that needs an approver.
- A strengthening change applies alone and can still hurt availability (for
  example `bundle_lifetime_days = 1` strands offline boards sooner).
- A KEY-scope revocation whose targets include a recovery certificate (a
  recovery certificate sharing the named certificate's key) always needs
  approval too, decided on the target set and re-checked at execution.
- Renewal is refused while a certificate-scope revocation of the same key is
  pending (it would carry the suspect key past the revocation), and a board
  certificate is neither issued nor renewed while the board is deactivated.

## Zero-trust clients (bundle v2)

Zero-trust policy plan Task 7 (2026-12-01, migration 0022, `src/zt_clients.rs`;
spec `docs/superpowers/specs/2026-12-01-zt-policy-from-trust-bundle-design.md`).
Every bundle is now `NXCB0002` (v2) and carries a client section the board
enforces on its mTLS listeners:

- **A client is a workstation certificate** of the group. The board sees
  `fp = sha256(certificate DER)`, the scope mask and `client_id` (the
  `zt_clients` row id; the table refuses ids past `u32::MAX`). Scope bits come
  only from `crate::zt_scopes::SCOPES` (generated from
  `crates/nxcert-bundle/zt_scopes.json`); unknown bits are refused when the
  request is filed and again when it is applied.
- **Grant, scope change and revoke are two-person**, with the policy-request
  rules: an admin files a `zt_client_requests` row, an active approver who is
  not the requester and not related to them over invites
  (`users::inviter_related`) applies it; refusal needs a reason; the requester
  may withdraw; pending requests expire after `PENDING_REQUEST_TTL_DAYS`;
  disabling the requester cancels. Portal `/portal/tenants/<id>/zt-clients`
  (list, request forms, decisions); API `GET /portal/api/tenants/<id>/zt-clients`,
  `POST .../zt-clients/requests` (`{"kind":"grant","certificate_id":..,"scopes":["HEALTH"]}`,
  `{"kind":"scope","client_id":..,"scopes":[..]}`, `{"kind":"revoke","client_id":..}`),
  `POST .../zt-clients/requests/<rid>/approve|refuse|withdraw`.
  Audit rows: `zt_client.<grant|scope|revoke>_requested`, `zt_client.grant`,
  `zt_client.scope`, `zt_client.revoke`, `zt_client.request_refused|withdrawn|expired|cancelled`.
- **Renewal carries the grant** with no approval (the scope does not change):
  the record moves to the successor's fingerprint, the predecessor's
  fingerprint is revoked in its group, and a `zt_client.renew_carry` row is
  written in the renewal transaction. This is a **hard cutover**: as soon as
  the next bundle reaches a board, the old certificate is refused there, so
  install the renewed certificate on the workstation before (or right
  after) renewing; there is no overlap window for clients.
- **Revoking a granted certificate** (the ordinary certificate revocation)
  also revokes its grant: the record becomes `revoked`, its fingerprint is
  added to `zt_revoked_fps` (reason `certificate_revoked`), and a history
  row and a `zt_client.revoke` audit row (`cause: certificate_revoked`) are
  written in the revocation transaction.
- **Bundle contents:** `clients` = active grants whose certificate is issued
  and inside its validity. `revoked_fp` = the group's revoked and carried-over
  fingerprints whose certificate's `not_after` is later than
  `now - (bundle_lifetime_days + 7 days)`; an older one is no longer listed
  (every board with a set clock refuses that expired leaf itself, deny
  reason `cert-expired`), while its write-once row stays. Past
  `MAX_CLIENTS` (1024) or `MAX_REVOKED_FP` (4096, counted after that filter)
  the build is refused with a clear error; nothing is dropped early.
- **Expired clients:** each scheduler tick queues a rebuild of every group
  whose latest bundle still lists a client whose certificate has expired
  since (`zt_clients::enqueue_expired_clients`), so certsvc stops vouching
  for it within one scheduler interval plus the build. Until a board has
  that bundle, it refuses the expired leaf on its own when its clock is set
  (`cert-expired`); with the clock unset it falls back to the bundle.
- `zt_client_history` and `zt_revoked_fps` are write-once (trigger and
  insert-only grants); `zt_clients` has a column-level UPDATE grant, so the
  serving role cannot rewrite a client's id, tenant or creation time.

## Device management (`nxmdm 2`)

2026-12-26, migration 0023; `src/mdm.rs` (board side), `src/mdm_admin.rs` and
`src/mdm_portal.rs` (hospital side), formats from `crates/nxmdm`, the crate the
device uses. Guide for the people who use it: `docs/development/mdm.md`.

- **The service holds public keys only.** The hospital signs; the device checks
  and decides. Whoever controls the service can hold a profile back, offer an
  older signed one (which a device refuses) and show wrong pages, but cannot
  make a device do anything the hospital did not sign.
- **Console:** `certsvc mdm-key register <tenant-uuid> <ed25519-hex>
  <mldsa65-public-key-file>` with the serving login. The file has the raw 1952
  bytes. Audited `mdm_key_registered` on the tenant's and the system chain. One
  key never serves two tenants, not even a replaced one.
- **Board listener:** `GET /v1/boards/self/profile?after=<seq>` (200 profile and
  signature, 204 nothing newer, 404 no approved profile) and `POST
  /v1/boards/self/report` (204; 404 when the board has no device id, 400 for a
  report that cannot be read or names another device).
- **Portal:** `/portal/tenants/<id>/devices` and its JSON twins, for admins and
  approvers of the tenant. Upload and withdraw: admin. Approve and refuse: an
  approver other than the uploader; approving also needs independence over
  invites (`users::inviter_related`). There is no tenant setting for it, and the
  table refuses an approval by the uploader.
- **At approval everything is checked again:** device id, signature against the
  key registered now, expiry, the uploader's account, no newer approved one.
- An uploaded profile never changes (trigger and column grants); the reports'
  history is write-once.
- Audit rows: `mdm_key_registered`, `mdm_device_id_set`,
  `mdm_profile_uploaded|approved|refused|withdrawn|expired|cancelled|fetched`,
  `mdm_report` (only when the outcome changed).

Tests: `tests/mdm_admin.rs`, `device_routes_rbac_matrix` in `tests/auth_rbac.rs`,
the board routes in `tests/bundles.rs`, and with a real kernel in QEMU `make
test-mdm-sync` (local, Docker).

## Users

Production gate I6 (built; host and Docker tests: `tests/users.rs`,
`tests/users_portal.rs`). Accounts are never created with a password: the
creator gets a single-use **invite token** (32 random bytes, only its SHA-256
stored, 72 h) to hand over out of band, and the invitee opens
`/portal/invite`, enters the token, chooses a password and enrols TOTP. The
creator never learns either factor. Every change below is an audit row with
ids only (never an address, token, secret or password); operator and console
actions also go on the reserved **system chain** (nil tenant), and an
operator acting on a hospital account writes to both chains. The system chain
holds operator creation, console overrides, break-glass resets and issuer
registrations; no tenant admin can read it. Operators read it on
`/portal/operators/audit` (verified on every view; the latest 500 rows, ids
and actions as stored) and download it from `/portal/operators/audit.csv`
(the same formula-safe CSV with chain head as a tenant export; audited
`audit_exported`). On the server console, with the serving login:
`certsvc audit verify --system` prints `audit: system chain ok rows=<n>
head=<hex>` or the first broken position (non-zero exit), and
`certsvc audit export --system <out.csv>` writes the CSV to a NEW file (mode
0600, never overwrites; audited `audit_exported`, actor `console`) and prints
the same line. There is no portal or console reader of another tenant's
chain beyond that tenant's own admins.

**Who can do what** (portal `/portal/tenants/<id>/users`, the account
requests page `/portal/tenants/<id>/user-requests`, `/portal/operators`, and
the JSON twins under `/portal/api/...`; every POST is CSRF-checked):

| Role | May |
|---|---|
| operator | create the FIRST admin of a tenant alone; request further admins; approve hospital account requests (any tenant) and operator requests of another operator; disable/enable/remove/reset per the table below; request further operators once two are active |
| hospital admin | create approvers of their own tenant alone; request admins; disable or remove approvers alone; request every change to an admin and every credential reset; approve account requests of others in their tenant |
| hospital approver | approve or refuse account requests of their tenant; read the users page; act on no account |
| anyone signed in | change their own password and replace their own authenticator on `/portal/account` (current password + current code; other sessions end) |
| server console | `certsvc user create-operator`, `certsvc user reset <email> --break-glass`, `certsvc user list` (below), `certsvc audit verify --system`, `certsvc audit export --system <out.csv>`; no portal route reaches the account commands |

Nobody acts on their own account through these pages, nobody approves their
own request or one about their own account, and a tenant's last active admin
and the last active operator can never be disabled, removed or demoted
(checked under a lock and by deferred database triggers).

**Two persons** (`users::needs_second_person`): a change that would weaken
two-person control is filed as a request that a SECOND person approves (an
active admin or approver of the tenant, or an operator other than the
requester; operator requests only by another operator). The approver receives
the token of an approved creation or reset.

| Change | Two persons? |
|---|---|
| create an admin | yes, except the first admin of a tenant by an operator |
| create an approver (by an admin) | no |
| create an operator from the portal | yes, always (with one active operator: use the console) |
| any role change of an admin; promoting an approver to admin | yes (an operator promoting the first admin of a tenant with none: no) |
| disable or remove an admin | yes |
| disable or remove an approver | no |
| disable, remove or reset an operator | yes once two or more operators are active |
| enable an admin with credentials | yes, unless an operator enables the only admin of a tenant |
| enable an operator from the portal | yes, always |
| reset credentials | yes, except re-inviting a never-enrolled account its actor could have created alone |
| enable an account without credentials (it gets a fresh invite) | as a reset |

Disabling or removing an account ends its sessions in the same transaction
(the next request goes to the sign-in page) and cancels its pending requests
(status `cancelled`, decided by whoever applied the change). Removal is a
tombstone: credentials wiped, address replaced by `removed+<id>@invalid`, row
and id kept for the audit.

**Independence (inviter relationship).** Whoever held an account's enrolment
token could have chosen its password and TOTP secret, so they are not that
account's second person: an approval is refused when the approver and the
requester were enrolled by each other, or by the same person, transitively
(certificate, policy and account approvals alike; operators approving
hospital requests are exempt, operators never count as a hospital user's
holder). "Enrolled" means EVERY invite the account was ever enrolled with
(the first one and each completed reset; `user_invites.accepted_at`,
migration 0021), so neither a reset nor a reset cycle removes an earlier
holder. A walk deeper than 32 holders reads as related (fail closed). An
account request ABOUT an account (disable, remove, reset, role change) is
also not decided, neither approved nor refused, by anyone related to that
account in the same way: an approver its target enrolled cannot veto the
target's removal. The routes then say: "You cannot approve this request: your
account was enrolled by the requester or by the same person. Ask an
independent approver or an operator." Request lists mark such requests
instead of showing approve (and, for the target rule, refuse) buttons.
Certificate recovery requests and policy weakenings that need a second
person are refused up front (`NoEligibleApprover`, with this recipe) when no
active approver independent of the requester exists. Invite rows are
write-once by trigger (creator, account, token hash, purpose and expiry never
change; `used_at` and `accepted_at` are set once), and refusal reasons go on
the audit chain (`user_request_refused` `details.reason`, 1 to 256 bytes, as
certificate and policy refusals). Consequence: a tenant whose only admin
H1 created all its approvers can complete NO certificate, policy or account
approval. The users page shows an onboarding notice while the tenant has no
active admin with an independent active admin or approver. **Recipe:** H1
requests a second admin on the users page, and an **operator** approves it on
the account requests page; the operator then holds the new admin's invite
token and hands it over. The two admins, and the approvers each creates, can
then approve each other's requests.

**Operators are the trust root.** The first operator comes from the console
(`certsvc user create-operator <email>` prints the invite token once on
stdout), and so does a second one while only one operator is active (server
access is the second factor of control). Once two or more are active,
creating, disabling, removing or resetting an operator needs a second
operator's approval on `/portal/operators`; the console still works but each
use is an audited override (`user_console_override`) with a banner, and the
command prints a one-line notice that it was recorded. An operator who
creates a tenant's first admin holds that admin's invite: hand it over and
keep two operators.

**Break-glass.** `certsvc user reset <email> --break-glass` (server console
only) resets an account when no second person exists (a tenant's only admin,
an operator): credentials wiped, sessions ended, a fresh token printed once on
stdout. It writes `user_break_glass_reset` on the account's chain and the
system chain in the same transaction (it cannot be suppressed) and raises a
banner on the tenant dashboard, users and account requests pages (operators
page: the sum over all tenants) until ANOTHER user acknowledges it; the
person whose account was reset cannot. `certsvc user list` prints ids, roles,
states, tenant ids and addresses on the console only. The commands use the
serving login (`CERTSVC_DATABASE_URL`, as `certsvc` itself); nothing secret
goes to stderr.

**Tokens and TOTP secrets.** A token is rendered once, in the body of the
POST that produced it (HTTP 200, `Cache-Control: no-store`, `Pragma:
no-cache`; JSON twins return `invite_token` once), never in a URL, redirect,
cookie, log line or audit row; reloading the page does not show it again. The
invite page takes the token in a POST body field only (a `token` query
parameter is ignored). The server makes each TOTP secret and shows it once as
text and as an `otpauth://` URI (no external QR service, no script); between
the two form steps it stays in a server-side, short-lived (10 min),
single-use holder bound to the invite token or to the session, and the form
carries only a random handle, so no client can choose a secret for someone
else. The holder is per process: behind several instances the two steps must
reach the same one (sticky routing), otherwise the second step asks to start
again.

**Throttling.** `/portal/invite` (GET and POST) and the POSTs of
`/portal/account` count in the SAME per-source limiter as sign-in: a wrong
invite token, current password or code is a failure for the client source,
and the source gets `429` after the sign-in limit (30 failures per 5 minutes)
for sign-in and these pages alike.

**HIPAA 164.308(a)(3)(ii)(C)** (termination procedures): disabling or
removing a workforce member's account ends access at once (sessions deleted
in the same transaction, invites voided, pending requests cancelled) and is
an audit row naming who did it; an admin's departure needs a second person.
164.308(a)(4) (access authorisation): accounts exist only by audited invite,
and role changes revoke sessions.

**Still missing:** no e-mail delivery (tokens are handed over by people), no
WebAuthn or other phishing-resistant second factor, no self-service recovery
(a lost password or authenticator always needs a reset by a second person or
break-glass), TOTP secrets are still stored in plaintext (below), and a
refused attempt (wrong invite token, forbidden approval) is throttled but not
an audit row.

## Locks and connection pools

Every transaction takes the tenant policy row, then request/certificate rows,
then `bundle_groups` rows, then the tenant audit head (first audit row) last;
no OpenBao call runs while the audit head is held. The invariant is written
down in `src/audit.rs`; `tests/bundles.rs::key_scope_revocation_and_bundle_build_do_not_deadlock`
exercises the case that used to deadlock.

Two database pools (`src/db.rs`): the main pool (10 connections: portal,
scheduler) and the board listener's own pool (4 connections, 2 s acquire
timeout). OpenBao-bound portal requests and bundle signing hold main-pool
connections for up to 30–35 s; board queries are short and never call out.
A slow OpenBao therefore cannot exhaust the board pool's connections, and a
board flood cannot take the portal's. It is not full isolation: a board
statement can still need a row that a main-pool transaction holds across an
OpenBao call (the certificate of a revocation in progress). Board-pool
connections wait at most 1 s for such a lock (`lock_timeout`, statement
bound 5 s): that board's check-in fails and is retried on its next poll,
and the other boards and the trust reload keep their connections.

## Audit chain

Every certificate request, renewal, revocation, approval, board enrollment,
deactivation and reactivation, tenant/quota/policy change, bundle build and
audit export appends one row (and board check-ins one row per outcome change,
see above) —
who (`user:<uuid>` or `system:<component>`), what (action), certificate serial,
outcome — in the same transaction as the change, so a rolled-back change
leaves no row and a committed change always has one.

- **Chain.** Per tenant, `chain_seq` counts 1, 2, 3, … and each row's
  `prev_hash` is the previous row's `hash` (32 zero bytes for row 1). The
  database computes the chain in a `BEFORE INSERT` trigger
  (`migrations/0005_audit_chain.sql`), so no insert path can choose its place,
  hash or timestamp. A per-tenant head row (`audit_heads`) is locked per append,
  which keeps `chain_seq` gapless under concurrency and lets verification
  detect a removed tail.
- **Row hash (v1).** SHA-256 over: `certsvc-audit-v1`, tenant UUID (16
  bytes), `chain_seq` (i64 BE), `created_at` (i64 BE Unix microseconds),
  `L(actor)`, `L(action)`, `O(certificate_serial)`, `L(outcome)`,
  SHA-256(`details` as PostgreSQL `jsonb` text), `prev_hash`. `L(x)` = u32 BE
  byte length + UTF-8 bytes; `O(absent)` = `00`, `O(x)` = `01` + `L(x)`.
- **Refusal.** UPDATE, DELETE and TRUNCATE on `audit` (and any head change
  other than a one-step advance) are refused by triggers for every role. The
  `certsvc_app` role created by migration 0005 additionally has no UPDATE,
  DELETE or TRUNCATE privilege, only SELECT on `audit_heads`, and as a
  non-owner cannot disable or drop the triggers.
- **Verification.** `audit::verify_chain` recomputes every row in Rust from one
  consistent snapshot and checks sequence, links, hashes and the head.
- **CSV export.** Hospital admins download `GET
  /portal/tenants/<id>/audit/export.csv` (operators and other tenants are
  refused). Columns: `record_type, tenant_id, chain_seq, created_at,
  created_at_us, actor, action, certificate_serial, outcome, details_sha256,
  prev_hash, hash`. `details` itself is not exported, its digest is, so every
  row hash can be recomputed from the file alone. The last row has
  `record_type = chain_head`: entry count, head hash and `verified` or
  `broken at <seq>: <reason>`. Keep exported chain heads outside the database:
  a later export must reproduce the same hashes for the same sequence numbers.
- **Formula-injection escaping.** Every cell is double-quoted (RFC 4180, CRLF
  rows). A cell whose first non-space character is `=`, `+`, `-`, `@`, a tab,
  CR, LF, or a full-width `＝ ＋ － ＠` gets a leading `'`; so does a cell that
  already starts with `'`. To recover the stored value, strip exactly one
  leading `'`. Actor/action/outcome with control characters are refused at
  record time.

## Portal HTTPS (production)

The portal listener (`CERTSVC_LISTEN_ADDR`) speaks plain HTTP by design; it must
never be exposed directly. In production:

- Put it behind a TLS-terminating reverse proxy (TLS 1.2+ with modern ciphers;
  TLS 1.3 preferred), bind certsvc to loopback or a private network only, and
  forward only `/portal` and `/healthz`.
- `CERTSVC_LISTEN_ADDR` defaults to `127.0.0.1:8080`; set a private-network
  address explicitly when the proxy runs elsewhere (the Compose file sets
  `0.0.0.0:8080` inside its container).
- `CERTSVC_ENV=prod` refuses to start unless `CERTSVC_TRUSTED_PROXIES` is
  set: the proxy address(es) (comma-separated IPs), or `none` when clients
  connect directly. ONE trusted hop is supported: for a request from a
  trusted proxy the client is the RIGHTMOST `X-Forwarded-For` entry (the one
  the proxy appended; configure it to append the bare address, e.g. nginx
  `$proxy_add_x_forwarded_for`); entries to its left came from the client
  and are ignored, and `X-Forwarded-For` from any other peer is ignored.
  Chained proxies are not supported. A proxy reaching a dual-stack listener
  as `::ffff:a.b.c.d` matches a configured `a.b.c.d`. When the header is
  missing, a line is not ASCII (the whole header is then untrusted), or the
  rightmost value is not a bare IP address (`ip:port`, `unknown`), the
  request is keyed by the proxy address and the fallback is logged
  (`event=login_source_fallback`): all such users share one source budget.
  The dev Compose file does not pass `CERTSVC_TRUSTED_PROXIES` (it runs
  `dev`/`test` only).
- **What the built-in sign-in limiter guarantees.** A durable per-ADDRESS
  limit: 5 attempts per 5-minute window for each normalised e-mail address,
  known or not, counted in `login_throttle` (migration 0014) under
  HMAC-SHA-256 of the address with `CERTSVC_LOGIN_THROTTLE_KEY` (required
  under `prod`, 64 hex digits, the same on every instance; the plain address
  is never stored). Every attempt runs the same upsert before argon2, so the
  database work does not reveal whether an address has an account, and an
  unknown address locks exactly like a known one. A fully successful sign-in
  (password and TOTP) clears the row; expired rows are pruned once a minute
  (up to 500,000 per sweep, independent of the bundle scheduler). The
  window runs on the database clock. It survives restarts and works with
  several instances; no flood of other addresses can reset it. It is a
  fixed window: up to 10 attempts can fall around a window boundary (5 at
  its end, 5 at the next start). Rotating `CERTSVC_LOGIN_THROTTLE_KEY`
  resets every counter; production refuses the public dev key. A locked,
  unknown or wrong-password attempt gets the same status, body and headers.
  A locked address refuses even correct credentials until its window ends:
  targeted lockout of a known address is inherent. Reaching the limit logs
  `event=login_account_locked` (hashed key, source, time); there is no
  tenant audit row on this path (it would differ for known and unknown
  addresses), and sign-in/lockout auditing stays part of the "unaudited
  security events" production gate.
- **What it does not guarantee.** Volumetric and unauthenticated flood
  protection is the reverse proxy's job (rate limits per client, connection
  limits). The in-memory source limiter is best-effort damping only, per
  instance, reset on restart: per IPv4 address or IPv6 /64, 30 failures and
  6 attempts in flight per window; per IPv6 /48, 12 in flight, at most 64
  source entries and 64 known-good entries, and past 300 failures the /48
  refuses every source except one that signed in successfully in the last
  30 days (IPv6 only; at most 1024 known-good sources); 32 attempts in flight
  overall; argon2 at most 4 at a time. When the source table is full (or a
  /48 holds its 64 entries), new sources share 1024 keyed-hash fallback
  buckets: a saturated bucket refuses every new source that maps to it, so a
  large enough flood can refuse ALL new sources until the window ends; the
  proxy's rate limit is the remedy. No source entry is evicted (the
  known-good set does evict: its oldest entry, or the oldest of the same
  /48). During an attack on a /48, a /48 with more than 64 active /64s can
  lose sign-in for some of them (those that fall into saturated buckets),
  and a hot /48 admits only known-good sources. The XFF fallback is
  logged at most once a minute with a count.
- certsvc sets no header-read or request timeout: the proxy must bound slow
  clients (client header/body timeouts). A blanket handler timeout is not
  used on purpose: it would cancel a request in the middle of an OpenBao
  revocation, after OpenBao revoked but before the failure row is written.
- Run with `CERTSVC_ENV=prod`: session and CSRF cookies are then `Secure`
  (always `HttpOnly`, `SameSite=Strict`, `Path=/portal`), so they are never
  sent over plain HTTP.
- Send `Strict-Transport-Security` from the proxy; certsvc already sets
  `Cache-Control: no-store`, a no-script CSP, `X-Frame-Options: DENY`,
  `nosniff` and `no-referrer`.
- The board API (`CERTSVC_BOARD_LISTEN_ADDR`) terminates its own TLS 1.3 with
  client-certificate authentication. Do not put a TLS-terminating proxy in
  front of it — the client certificate would be lost; use TCP pass-through.
- Production OpenBao must be reached over `https` (enforced) on a direct,
  active endpoint: redirects (HA standby forwarding) are refused.

## Database roles

Production gate "serving login" (UCF `AC-006`, `LOG-006`; SOC 2
CC6.1/CC6.3, ISO 27001 A.8.2/A.8.15, HIPAA 164.312(b)). The schema owner
migrates; the service serves as a login role that is a member of
`certsvc_app` (migration 0005: no UPDATE/DELETE/TRUNCATE/TRIGGER on
`audit`/`audit_heads`, not the owner, so it cannot disable the append-only
triggers).

Variables:

| Variable | Read by | Login |
|---|---|---|
| `CERTSVC_MIGRATE_DATABASE_URL` | `certsvc migrate` only | the schema owner; required under `CERTSVC_ENV=prod`, dev/test fall back to `CERTSVC_DATABASE_URL` |
| `CERTSVC_DATABASE_URL` | serving and every other command (`bootstrap --dev`, `dev-issuer --dev`, `issuer register`, `user ...`) | a member of `certsvc_app`, never the owner |
| `CERTSVC_SERVE_DATABASE_URL` | Compose only: becomes the certsvc container's `CERTSVC_DATABASE_URL` | default `certsvc_serve` with `CERTSVC_SERVE_PASSWORD` |

Start-up order (production):

1. Create the roles once per cluster, outside the migrations (the login is a
   cluster credential, not schema), as a role that may create roles:

   ```sql
   CREATE ROLE certsvc_app NOLOGIN;   -- skip if migration 0005 already made it
   CREATE ROLE certsvc_serve LOGIN PASSWORD '...' IN ROLE certsvc_app;
   ```

   The owner (`certsvc`) owns the database and schema; `certsvc_serve` gets
   nothing else: no ownership, no CREATE on `public`, no superuser,
   `BYPASSRLS` or `CREATEROLE`.
2. `CERTSVC_ENV=prod CERTSVC_MIGRATE_DATABASE_URL=<owner url> certsvc
   migrate`: applies the migrations and exits, printing
   `migrate: schema at version <n>` (currently 20). Run it before every
   upgrade; the serving process never migrates under prod.
3. Serve with `CERTSVC_DATABASE_URL=<certsvc_serve url>`. The process checks
   its own login first (`src/privilege.rs`), before any other production
   check.

Refusals under `CERTSVC_ENV=prod` (the process exits non-zero, the message
carries codes and versions, never a URL):

- `CERTSVC_MIGRATE_DATABASE_URL is required and must not be empty` (from
  `certsvc migrate`);
- `serving login is over-privileged: <codes>; serve as a member of
  certsvc_app (README "Database roles")`, with the codes `superuser`,
  `bypassrls`, `createrole`, `owns_audit_table` (directly or through role
  membership), `owns_schema_or_database`, `owns_audit_function` (one of the
  chain trigger functions), `can_create_in_schema` (CREATE on `public`),
  `can_mutate_audit` (UPDATE/DELETE/TRUNCATE on `audit`/`audit_heads`),
  `can_alter_triggers` (TRIGGER privilege or ownership),
  `not_member_of_certsvc_app`;
- `schema version <a>, expected <b>: run certsvc migrate`.

dev and test migrate a stale schema when the login can, and print
`event=serving_privilege_warning violations=<n>` instead of refusing. A
serving login cannot run sqlx's migration bookkeeping, so on a fresh dev
database run `certsvc migrate` (or the Compose `migrate` service) first.

- Every table's grant to `certsvc_app` is explicit in its migration and
  listed in `tests/privilege.rs` (`EXPECTED`); migration 0015 removes default
  privileges and CREATE on `public`, so a table without a GRANT is
  unreachable and fails that test.
- Compose: `deploy/postgres/10-serve-role.sh` creates `certsvc_app` and
  `certsvc_serve` (`CERTSVC_SERVE_PASSWORD`, default `certsvc-serve-dev-only`)
  as an init script on a fresh volume and again, idempotently, as the
  one-shot `serve-role` service on every `up` (so an existing dev volume
  gains it; an existing role keeps its password). The one-shot `migrate`
  service migrates as the owner; the `certsvc` container depends on it,
  serves as `certsvc_serve` from `CERTSVC_SERVE_DATABASE_URL` and ignores a
  caller's `CERTSVC_DATABASE_URL`. A `run --no-deps certsvc ...` skips
  `migrate`: run `docker compose ... run --rm migrate` first
  (`tools/cert_e2e/stack.py up` does).
- Evidence: `tests/privilege.rs` (13 tests: the owner, an indirect owner,
  schema/database/function owners and schema CREATE are refused; the serve
  login cannot touch the audit tables or replace the chain function; the
  grants equal `EXPECTED`) and `scripts/test.sh` (the running container's
  sessions are `certsvc_serve`, no privilege warning, no CREATE on
  `public`, and `prod` with the owner login is refused as over-privileged).
  Host and Docker tests; not deployed.

## OpenBao hardening

Production gate I8 (UCF `CR-008`; SOC 2 CC6.1/CC6.6/CC6.7, ISO 27001
A.5.17/A.8.24). Under `CERTSVC_ENV=prod` every rule below is a start-up
refusal; there is no fallback to a static or root token or to `http`.

Configuration:

| Variable | Meaning |
|---|---|
| `CERTSVC_OPENBAO_ROLE_ID` | AppRole role id (required under prod) |
| `CERTSVC_OPENBAO_SECRET_ID_FILE` | File holding the secret id; re-read at every login, so it rotates without a restart |
| `CERTSVC_OPENBAO_APPROLE_MOUNT` | AppRole mount, default `approle` |
| `CERTSVC_OPENBAO_CA_FILE` | PEM with the OpenBao server CA(s); when set, ONLY these CAs validate (public roots off) |
| `CERTSVC_OPENBAO_TOKEN` | Static token, dev/test only; refused under prod; setting it together with the role id is an error everywhere |
| `CERTSVC_OPENBAO_PROVISION_TOKEN` | Privileged token, read by `certsvc openbao-provision` only |
| `CERTSVC_ENFORCE_PROD_CHECKS=1` | Test only (refused under dev and prod): the OpenBao prod refusals without the prod ceremony inputs; used by the hardened test stack |

- **AppRole** (`src/openbao_auth.rs`): login on first use, renewal of the
  token at 2/3 of its TTL (lazily, on use), a fresh login when renewal is
  refused or the token expired. A `403` drops the token, logs in once and
  re-sends the request once (JSON bodies are replayable); a second `403` is
  the real answer. The bundle signer has its own login (two tokens). Logs
  name events and HTTP statuses only; `Debug` redacts tokens and role ids.
- **Start-up self-check**: `auth/token/lookup-self`; a token carrying the
  `root` policy is refused (`openbao_auth::refuse_root`). It also proves the
  credential works before anything listens.
- **Provisioning is separate from serving** (ruling 1). `certsvc
  openbao-provision` creates the transit and KV v2 mounts, the Ed25519 key,
  the wrapping key and the wrapped ML-DSA seed (idempotent), with
  `CERTSVC_OPENBAO_PROVISION_TOKEN`, read for that command only. Under prod
  the serving process (and `signer-public-keys`) only verifies these objects
  (`InitMode::VerifyOnly`) and refuses to start naming what is missing, for
  example `bundle signer transit Ed25519 key transit/keys/... is missing
  or not readable`. dev/test keep the automatic path.
- **Issuers** (ruling 2): under prod an issuer uses `pki-shared` or
  `pki-tenant/<tenant uuid, no dashes>` (nested: OpenBao's ACL `+` matches
  whole path segments only, so the tenant id must be its own segment) and the roles
  `t<tenant>-{board,workstation,recovery}`; `register_external_issuer`
  refuses other names. The administrator creates the mount, CA and roles in
  OpenBao, then runs `certsvc issuer register <tenant-uuid> <shared|sub-ca>`:
  it reads `<mount>/ca/pem` with the serving credential, checks it is a CA,
  stores it and writes an `issuer_registered` audit row (issuer id,
  selection, mount, `replaced`) on the tenant's chain and on the system
  chain (with the tenant id) in the same transaction. It creates nothing in
  OpenBao.
- **Policy**: `deploy/openbao/certsvc-policy.hcl`, attached with
  `token_no_default_policy=true`. Each path is a request site of the serving
  process:

  | Request site | Path | Capability |
  |---|---|---|
  | `openbao.rs` `OpenBaoClient::sign` | `pki-shared/sign/+`, `pki-tenant/+/sign/+` | update |
  | `openbao.rs` `OpenBaoClient::revoke` | `pki-shared/revoke`, `pki-tenant/+/revoke` | update |
  | `openbao.rs` `register_issuer` | `pki-shared/ca/pem`, `pki-tenant/+/ca/pem` | read |
  | `signer.rs` `BundleSigner::sign` | `transit/sign/certsvc-bundle-ed25519` | update |
  | `signer.rs` `ed25519_public_key`, `verify_provisioned` | `transit/keys/certsvc-bundle-ed25519` | read |
  | `signer.rs` `unwrapped_seed` | `transit/decrypt/certsvc-bundle-seed-wrap` | update |
  | `signer.rs` `stored_ciphertext` | `certsvc-bundle/data/signer` | read |
  | `openbao_auth.rs` `refuse_root` | `auth/token/lookup-self` | read |
  | `openbao_auth.rs` `TokenSource::token` (renewal) | `auth/token/renew-self` | update |

  Not granted, because only `openbao-provision` (or the dev path) does it:
  `sys/mounts`, transit key creation, `transit/encrypt/...`, KV writes, PKI
  mount and role creation. Never granted: transit export or key config,
  `sys/policies`, other mounts. Rename a transit key or the KV path and the
  policy must follow (the defaults of `CERTSVC_BUNDLE_TRANSIT_*`).
- **Server configuration** example: `deploy/openbao/openbao.hcl` (raft, TLS
  listener with `tls_min_version = "tls13"`, `ui = false`, `disable_mlock`
  with its reason).

Provisioning order (what `scripts/test-hardened.sh` runs):

1. Start OpenBao with the TLS listener; `bao operator init`, unseal.
2. An audit device, declared in the server configuration (OpenBao 2.4
   refuses `bao audit enable` over the API; see `deploy/openbao/openbao.hcl`).
3. Create the PKI mount(s), the CA and the three roles per tenant.
4. `bao auth enable approle`; `bao policy write certsvc deploy/openbao/certsvc-policy.hcl`;
   `bao write auth/approle/role/certsvc token_policies=certsvc
   token_no_default_policy=true token_ttl=... token_max_ttl=...`; read the
   role id, write a secret id into the file certsvc reads.
5. `CERTSVC_OPENBAO_PROVISION_TOKEN=... certsvc openbao-provision`.
6. Revoke the root token (`bao token revoke -self`); keep no privileged
   token on the certsvc host.
7. `certsvc migrate`, then `certsvc issuer register <tenant> shared` per tenant.
8. Serve with the AppRole variables and `CERTSVC_OPENBAO_CA_FILE`.

Production checklist:

- [ ] Seal / KMS auto-unseal and unseal-key custody: operations runbook, UCF `KEY-002`.
- [ ] HA (multi-node raft): operations runbook, UCF `KEY-002`.
- [ ] Backups (raft snapshots) and restore drill: operations runbook, UCF `KEY-002`.
- [ ] An audit device enabled before the first certsvc request.
- [ ] Root token revoked after provisioning; no privileged token on the certsvc host.
- [ ] certsvc on AppRole with `deploy/openbao/certsvc-policy.hcl` only
  (`token_no_default_policy=true`), short `token_ttl`, secret id in a file
  readable only by the certsvc user, `CERTSVC_OPENBAO_CA_FILE` set.

Hardened test stack: `server/certsvc/scripts/test-hardened.sh` (Compose
project `certsvc-hardened-test`, `docker-compose.hardened.yml`, loopback
ports 25470 / 28230 / 28110, overridable with
`CERTSVC_HARDENED_{POSTGRES,OPENBAO,HTTP}_PORT`). It generates a throwaway CA
and server certificate with `cargo run --example gen_test_pki` (rcgen, no
OpenSSL) into a temp directory, inits OpenBao with ONE unseal share (test
only), provisions, revokes the root token, registers the shared issuer and a
nested sub-CA (`pki-tenant/<tenant>`, intermediate signed by the shared CA),
checks the start-up refusals (static token, `http`, the enforcement switch
under dev), serves under `CERTSVC_ENV=test` + `CERTSVC_ENFORCE_PROD_CHECKS=1`,
and runs the `#[ignore]` tests of `tests/hardened.rs`: issue, renew, revoke
and bundle signing across a 60 s token expiry, issue and revoke on the
sub-CA, a token renewal against the real server (the script requires a
successful `auth/token/renew-self` in the OpenBao audit log), exactly 13
`403`s (`sys/mounts`, transit export and key config, another mount, policy
writes, transit encrypt, KV writes, the sub-CA mount's roles and config,
...), refusal of plain `http` and of a server certificate from another CA.
It prints `test-hardened: PASS ...` and removes the stack, its volumes and the
temp directory on exit. Host and Docker tests only.

## Production pointers (out of scope here)

- OpenBao seal / KMS auto-unseal, HA, backups and the HSM root ceremony: the
  operations runbook (Plan C design call 9) and UCF `KEY-002`.

## Production gates

State on 2026-11-27 (plan `docs/superpowers/plans/2026-11-27-certsvc-production-gates.md`).
Evidence is host and Docker tests; nothing is deployed, and the CI job
`certsvc` has not yet run on a GitHub runner (Actions billing; the local
replay `scripts/ci-local.sh` runs the same steps in an arm64 Linux
container, which is not a runner).

Built (host and Docker tests):

- **Serving login** (`AC-006`, `LOG-006`): "Database roles";
  `tests/privilege.rs`, `scripts/test.sh`.
- **OpenBao hardening, I8** (`CR-008`): "OpenBao hardening";
  `tests/hardened.rs`, `scripts/test-hardened.sh`. Still open: the serving
  token can decrypt the ML-DSA wrapping key (bundle signing needs the seed
  in certsvc's memory); seal, HA and backups stay with the runbook
  (`KEY-002`).
- **User lifecycle, I6** (`AC-006`): "Users"; `tests/users.rs`,
  `tests/users_portal.rs`.
- **Graceful shutdown** (`CR-008`): "Known limitations" (the drain);
  `tests/shutdown.rs`, the SIGTERM check of `scripts/test.sh`.
- **Supply chain, I7**: `deny.toml` (the root OpenSSL/native-tls ban,
  licences, sources, advisories) and `scripts/supply-chain.sh` (cargo-deny
  plus cargo-audit with ONE ignore list, drift-checked against `deny.toml`;
  prints `supply-chain: OK deny=<n> crates audit=6 advisories ignored`);
  CI jobs `cargo-deny`, `cargo-audit` and `certsvc`, the nightly security
  job, and `tools/compliance/generate_sbom.sh` (a certsvc SBOM). Licences
  (owner decision 2026-11-28: certsvc is HOSTED ONLY -- NexusAI runs it and
  never ships a binary or image; the GPL's conditions attach to
  distribution, not to running a server). The DEFAULT build uses aws-lc-rs
  as the TLS provider (`src/tls.rs`, feature `tls-aws-lc`; ring before
  2026-12-25, which has no post-quantum algorithms). `aws-lc-sys` is partly
  Apache-2.0-only, acceptable only because nothing ships: one commented
  deny exception, which also covers the dev-dependency rcgen. For when
  certsvc must be shipped, a ring-free build exists:
  `cargo build --no-default-features --features tls-rustcrypto` (Docker:
  `--build-arg CERTSVC_CARGO_FLAGS="--no-default-features --features
  tls-rustcrypto"`). It uses the `rustls-rustcrypto` provider (see Known
  limitations), x509-parser without `verify` in both builds (issuer
  signatures go through the provider, `tls::verify_issued_by`), and a
  vendored sqlx-core 0.8.6 with one provider-less rustls feature
  (`third_party/sqlx-core`, TLS provider selection only, every change marked
  `NexusAI patch:`; rebase it by hand on every sqlx update; upstream sqlx
  0.8.6 and 0.9.1 offer rustls only with ring or aws-lc-rs).
  `scripts/ring-free-check.sh` (CI job `certsvc`, `ci-local.sh`) builds and
  compiles the tests of both variants and fails if ring, aws-lc-rs or
  aws-lc-sys is in the normal graph of the ring-free one. `sync_wrapper` is our own
  clean-room crate (`third_party/sync_wrapper`) in both builds.
  `webpki-roots` (CDLA-Permissive-2.0) is a permissive data licence, no
  GPL conflict. Six advisory ignores
  (RUSTSEC-2026-0374 basic-toml, RUSTSEC-2026-0387 crypto-bigint,
  RUSTSEC-2023-0071 rsa 0.9 Marvin: certsvc's own rsa 0.9 code holds no
  RSA private key and only verifies RSA signatures; an RSA board-listener
  key, if configured, is signed with by the TLS provider -- aws-lc-rs by default,
  the patched rsa 0.10.0 in the ring-free build, RUSTSEC-2025-0134 rustls-pemfile,
  RUSTSEC-2026-0459 libsqlite3-sys, lockfile-only, RUSTSEC-2024-0436
  paste unmaintained: a build-time proc-macro of rustls-rustcrypto, in the
  lockfile through the optional `tls-rustcrypto` feature only).
  Follow-up: the rsa 0.10
  / p256 0.14 migration of the CSR checks. `generate_sbom.sh` has a
  pre-existing flaw (cargo-cyclonedx 0.5 rejects its output flags, on the
  root line too); it was not run end to end.
- **CI job** `certsvc`: nxcert-bundle host tests, fmt + clippy correctness,
  `scripts/ring-free-check.sh` (both TLS provider variants),
  `scripts/supply-chain.sh`, `scripts/test.sh`, `scripts/test-hardened.sh`;
  images pinned by multi-arch index digest.

Still open (these block a production or pilot deployment):

- **First CI runner run** (owner: restore GitHub Actions billing).
- **Unaudited security events.** Successful and failed sign-in, lockout and
  logout, portal certificate and bundle downloads, issuer registration or
  replacement through the library API `register_external_issuer`
  (`insert_issuer` replaces silently; `certsvc issuer register` audits it on
  the tenant and system chains), scheduler build failures (stderr only), and
  refused attempts (Known limitations) write no audit row.
- **TOTP secrets are stored in plaintext** (`users.totp_secret`); anyone
  with database read access can mint codes. Encrypt them (for example with
  OpenBao transit).
- **Database transport.** `CERTSVC_DATABASE_URL` is used as given; sqlx's
  default `sslmode=prefer` silently falls back to plaintext and verifies
  nothing. Production must use `sslmode=verify-full` (not enforced under
  `prod` yet).
- **No e-mail delivery, no WebAuthn** ("Users", Still missing).
- **HIPAA business associate** question `PRIV-003` (owner).

## Known limitations

- **TLS provider.** The default build runs every TLS link -- the board
  mTLS listener, the OpenBao client, a TLS PostgreSQL link -- on
  aws-lc-rs (hosted only, see "Supply chain"). The opt-in ring-free build
  (`--no-default-features --features tls-rustcrypto`) runs them on
  `rustls-rustcrypto` 0.1.0-pre.0 (pinned exactly), whose README states,
  verbatim: "USE THIS AT YOUR OWN RISK! DO NOT USE THIS IN PRODUCTION" and
  "Not only that this is incomplete that only few selected TLS suites
  implemented (it should be well enough to cover 70% of the usage), but the
  elephant in the room is that neither did rustls nor RustCrypto packages
  were formally verified and certified with FIPS compliance." Two confirmed
  deviations from RFC 8446 in it: no check for an all-zero X25519 shared
  secret (§7.4.2, a MUST; low impact in TLS 1.3, where the signed
  transcript stops a man-in-the-middle from using it), and
  `confidentiality_limit: u64::MAX` on every AEAD suite, so rustls never
  forces a key update (§5.5 limits AES-GCM to 2^24.5 records). It has
  no post-quantum algorithms (no X25519MLKEM768, no ML-DSA), so since
  2026-12-25 the whole service refuses to start while `CERTSVC_BOARD_TLS_*`
  is set; without them it serves the portal only. It also does not refuse RSA signature keys below 2048
  bits on verification, and it does not accept the RSA PKCS#1 algorithm
  identifiers with absent NULL parameters. The board listener accepts a
  PEM private key: ML-DSA-65 in PKCS#8 form (what default devices need), and
  for migration devices RSA, ECDSA P-256/P-384 or Ed25519 in PKCS#8, PKCS#1
  (RSA) or SEC1 (EC) form.
- **PostgreSQL TLS** was tested against a fake SSLRequest/TLS server only
  (`tests/db_tls.rs`); the Compose PostgreSQL runs without TLS.
- **`verify-full` also trusts public CAs** (pre-existing, upstream sqlx
  behaviour): the PostgreSQL client trusts the pinned `sslrootcert` PLUS
  the public webpki-roots set, so it also accepts a publicly issued server
  certificate for the host name.
- A database superuser, or whoever holds the schema owner's credential
  (the `certsvc migrate` login), can still disable the audit triggers and
  rewrite the whole chain consistently (the chain has no secret key). The
  service no longer serves as the owner and `prod` refuses to (README
  "Database roles"); keep the owner credential off the service host and
  keep the exported chain heads (the `chain_head` row of the audit CSV
  export, "Audit chain") somewhere the database administrators cannot
  write.
- Decisions are audited (approval, refusal, withdrawal, expiry, policy
  requests), but refused ATTEMPTS are not: a bad CSR, a forbidden approval,
  a banned key offered for issuance or renewal, a revocation without a
  required scope, a weakening change refused for lack of an approver and
  failed sign-in are not audit rows yet; a revocation that fails at OpenBao
  is (`certificate_revocation_failed`).
- Disaster recovery edge (scoped review m4): a key-scope revocation fails
  while any unexpired certificate on the key is unknown to OpenBao (database
  restored against a rebuilt OpenBao, or a mount moved): OpenBao answers
  "not found", which stays fatal for live targets, and because siblings are
  revoked first the named certificate is then revoked nowhere. Until that
  sibling expires, revoke the other certificates with certificate scope and
  deactivate the board; the unknown sibling keeps authenticating at the
  board listener, which trusts the database. Reconcile against OpenBao's
  revoked list after any restore.
- A process death during a revocation's OpenBao phase leaves OpenBao
  revocations that certsvc never recorded as such; the only trace is the
  `certificate_revocation_started` audit row written before the first
  OpenBao call (its `targets`; reconcile them against OpenBao). SIGTERM or
  SIGINT starts a graceful drain instead (CR-008): both listeners stop
  accepting, `/healthz` answers `503 {"status":"draining"}`, new issuance,
  renewal, approval and revocation requests get `503` with `Retry-After: 5`,
  the scheduler stops after the bundle group it is building, and the
  approvals and revocations already running get up to
  `CERTSVC_SHUTDOWN_GRACE_SECONDS` (default 45, 5 to 300; Compose
  `stop_grace_period: 60s`) to finish. A multi-target (key-scope) revocation
  stops only BETWEEN its OpenBao calls, when the drain began or its 40 s loop
  deadline passed, and audits `certificate_revocation_failed` with `reason`
  `interrupted` and the counts. The request is then pending and
  retry-needed with the serials OpenBao revoked, a direct one (no approval
  required) included: approving it again converges, or it is closed
  unreconciled (`abandoned`) like any retry-needed revocation. Who may
  finish it (`issuance::approve_with`, `issuance::abandon`): approving the
  retry needs an active `hospital_approver` of the tenant (not an admin,
  not an operator) who is not the requester and is independent of them
  ("Users", inviter relationship); abandoning it needs an active approver
  other than the requester (no independence check). A tenant with
  approvals off and no approver must create one first, which an admin can
  do alone; but an approver the REQUESTING admin created is not independent
  of that admin, so it can abandon the parked revocation but not retry it:
  for the retry the approver must come from another admin (or the
  operator recipe in "Users"). An operation admitted before the drain but still waiting for
  a connection or a lock never starts its first OpenBao call after the
  drain began: it is refused with the same `503` and changes nothing. The
  process logs `event=shutdown_complete abandoned=<n>` and
  exits 0 only when nothing was left; a task still running when the grace
  expires (or at a second signal, which exits at once with status 1) ends
  like a process death, with the started row as its trace. A client or
  proxy disconnect does NOT cancel a running operation: issuance, renewal,
  approval and revocation run in a detached task that always completes its
  own failure handling (merge-gate review I-1). The started row is best effort, bounded to 2 s.
- Workstation and recovery `group_id`s must be the tenant's default group
  (the tenant id), a group with an enrolled board, or a group that already
  has a certificate (groups have no table of their own). Board check-ins are
  audited per outcome change, except handshake-level refusals and
  unauthenticated `403`s (no verified tenant to attribute them to).
- Issuers are created in OpenBao by an administrator and recorded with
  `certsvc issuer register` (audited, production names enforced); the
  dev command `dev-issuer --dev` still creates disposable PKI mounts and
  roles in dev only.
- Never enable a secrets engine at the flat path `pki-tenant` itself (from
  OpenBao's mount rules; not tested here): the
  tenant sub-CA mounts are NESTED (`pki-tenant/<tenant uuid, no dashes>`,
  "OpenBao hardening"), and OpenBao refuses a mount below an existing
  mount, so a `pki-tenant` mount would block every sub-CA mount.
  `pki-tenant/` must stay a bare path prefix.
- Operators are the platform trust root: an operator who bootstraps a
  tenant's first admin holds that admin's invite token and could complete a
  hospital two-person action alone (audited on the system chain). This is
  inherent in single-operator tenant bootstrap; the mitigation is
  organisational: keep two operators and hand tokens over ("Users").
- A tenant needs two independent roots before any certificate, policy or
  account approval can complete: approvers an admin creates alone can
  approve other people's requests but never their creator's. Onboarding
  recipe in "Users" (a second admin approved by an operator).
- Residual risks of the user lifecycle (final whole-branch review,
  2026-11-27): whoever receives an invite token is the identity proofer (an
  honest approver who hands a token to an address the requester controls
  creates an "independent" account; nothing fixes this without verified
  delivery); the database guards (terminal states, last admin, write-once
  invites, the audit chain) are defence in depth against a compromised
  service, which can still forge audit rows (the chain proves order, not
  truth); `openbao_auth::refuse_root` matches only the policy named `root`
  (a broad custom policy passes); blocking signer calls (30 s) can outlive
  the 45 s shutdown grace when the runtime drops (Compose allows 60 s);
  `user_requests.payload` keeps a removed account's address; TOTP secrets
  are stored in plaintext; `sslmode=verify-full` is not enforced; sign-ins
  and refused attempts are not audited. Invites accepted before migration
  0021 other than each account's current one cannot be told apart from
  voided ones and are not holders.
- The TOTP enrolment holder (the secret between the two form steps) lives in
  the memory of one process: with several instances, route both steps of
  `/portal/invite` and `/portal/account` to the same one (sticky routing);
  otherwise the second step asks to start again.
- `make test-cert-sync` (the QEMU board check-in against this stack,
  `tools/cert_e2e`) passed on 2026-11-28 against the production-gate
  changes at 8e228e0f: 27 steps, `test-cert-sync: PASS` (QEMU and Docker on
  one host; no board). The role split had broken it; `tools/cert_e2e/stack.py`
  now runs the one-shot `migrate` service, and this run exercised that fix.
  The run used the shared-CA issuer, so the nested sub-CA mount is covered
  by `scripts/test-hardened.sh` only. The kernel under test was built from a
  checkout that also held unrelated uncommitted GUI/display edits.
- The board listener's client trust anchors are the union of every tenant's
  issuing CAs (re-read at most every `TRUST_CACHE_TTL`); the tenant is then decided by the exact
  stored certificate DER and that tenant's own issuer, so another tenant's
  issuer never authenticates a board, but the TLS layer itself does not
  separate tenants.
- One shared offline signing identity for all tenants; isolation comes from
  the signed tenant/group pins.
- Low notes carried from the Task 4 review (not fixed here):
  - `serde_json::to_vec` in `src/signer.rs` grows its buffer by reallocation,
    so freed intermediate buffers that held the base64 seed JSON are not wiped.
  - The transit encrypt body is a non-replayable reader, so a 307 redirect from
    an OpenBao HA standby cannot be followed, and a `403` there is not
    retried after a re-login (seed creation in `openbao-provision` or the
    dev path only; fails closed).
  - 32 refresh slots per tick: at the default 3600 s interval a signer rotation
    or revocation floor across N groups takes ceil(N/32) hours (about 32 h for
    1000 groups); idle refresh slots are not lent to dirty work. Plan for this
    in compromise response.
  - A fleet-wide refresh failure (for example a signer whose `not_before` is in
    the future) puts every group into dirty backoff; after the cause clears,
    rebuilding can take up to 6 h unless the groups are re-enqueued.
  - If `mark_retryable` itself fails (database unhealthy), a failed refresh row
    stays non-dirty and is re-picked every tick.
  - Concurrent schedulers may rebuild the same group more than once (no gaps;
    the deployment runs one scheduler).
  - Board serials are not trimmed (`"abc"` and `"abc "` are different boards);
    a `bundle_lifetime_days` below the 7-day refresh window rebuilds every
    tick; the OpenBao mount/key GET-then-CREATE sequence can race on first
    initialization (now `openbao-provision` and the dev/test serve path).
- Notes carried from the second Task 4 review (2026-11-26, not fixed here):
  - While the board listener's trust state is down, every refused connection
    logs one `event=board_connection_failed` line, so an unauthenticated flood
    during a database outage produces unbounded log volume (M9).
  - The bundle's own revoked-serial list (`bundles::load_revoked`) is not
    filtered by expiry; it is capped at 65535 entries by the NXCB format.
  - Test gaps: the A→B→C renewal chain beyond the M3 refusal, the migration
    0009 backfill, and `handoff_expires_at` staying NULL on a recovery
    replacement have no dedicated test; `tests/bundles.rs` still drives the
    hand-off matrix through SQL replicas of the issuance updates
    (`renew_in_db`/`revoke_in_db`) besides the real-path tests (M8).
- Final-fix3 review items left (2026-11-26): m-4 (the 2 s login statement
  timeout answers 5xx under database contention; it now applies to every
  address alike), m-6 (the refuse-versus-failure race test is
  probabilistic; its assertions hold either way), N-6 (each sign-in prunes
  the source tables in full), N-7 (`set_board_active` locking beyond the
  policy row is unchanged), N-10 (no further README line). The source
  limiter is flood damping; further findings on it are production gates.
- Development databases: migrations 0013 and 0014 were edited in place on
  the `certsvc-final` branch before merge. A dev or e2e database that
  applied an earlier version refuses to start (sqlx checksum mismatch);
  recreate it (`docker compose ... down -v`).
- Notes carried from the third Task 4 review (2026-11-26, not fixed here):
  - `BoardApi::with_trust_ttl` / `force_trust_reload` are public library API
    used only by tests; production uses the 2 s default (N6).
  - A partial OpenBao failure is recorded and retryable but not repaired
    automatically: until the retry, the serials in
    `certificate_revocation_failed.revoked_in_openbao` are on OpenBao's CRL
    while certsvc still lists them as issued/retired.
  - Only the 0011 backfill rule is documented; it has no dedicated test.
- Whether operating this service makes NexusAI a HIPAA business associate is
  an open legal question (UCF `PRIV-003`). It blocks selling a hosted service,
  not building it.
