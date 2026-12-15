# NexusAI certificate service — design

Date: 2026-11-24. Status: draft for operator approval.
Amends `2026-11-24-usb-export-certificate-mode-design.md` (certificates now
arrive from this service, not from a console `cert add`).

## Intent

NexusAI (the vendor) sells **certificate management as a service** to its
customers — hospitals, directly or through resellers.  Each hospital gets its
own account.  The service issues and tracks every certificate a NexusAI
deployment needs — board identities, the department / workstation
certificates the USB export encrypts to, and the recovery certificate — and
gets them onto the boards.  Hospitals stop running their own CA tooling;
NexusAI gets a recurring, billable service.

## Decisions taken with the operator (2026-11-24)

- Central service run by NexusAI; one account (tenant) per hospital.
- **NexusAI never holds a private key that can open patient data.**  Keys are
  made on the customer side; the service signs certificate requests only.
- Customisable per hospital (policy per tenant).  v1 scope: NexusAI CA and a
  per-hospital sub-CA; online and offline delivery; configurable certificate
  rules; recovery certificate required.  Later: bring-your-own CA,
  dedicated / on-site instance.
- Build: own service around a proven CA engine (OpenBao PKI), Rust,
  PostgreSQL, signing keys in KMS / HSM, shared bundle library compiled into
  server and kernel, code in `server/` in this repository.

## Goals

1. Hospital IT admins sign in to a portal scoped to their hospital and can:
   enrol boards, submit workstation / department / recovery CSRs, see expiry,
   renew, revoke, and download offline bundles.
2. Every certificate is signed by the hospital's issuing CA (the shared
   NexusAI issuing CA by default, or a hospital sub-CA).
3. Boards receive a **signed trust bundle** for their hospital — the recipient
   certificates for USB export, the revocation list, and renewals of their own
   identity certificate — online by check-in or offline by file.
4. Per-tenant policy: delivery mode, validity lengths, key types, quotas
   (how many certificates were purchased), approval rules.
5. Full audit history per tenant, hash-chained and exportable.

## Non-goals (v1)

- Holding, escrowing or recovering private keys.  The recovery key is the
  hospital's; the service signs its certificate only.
- Bring-your-own CA, on-site appliance, OIDC single sign-on, billing / payment
  integration (quotas are set by NexusAI staff), ACME, Mac app support.
- Generating board keys on the board (v1 keeps the provisioning host
  generating them, as `make provision` does today).

## Anti-goals

- Any private key that decrypts exports reaching NexusAI systems.
- One hospital seeing or affecting another's certificates.
- A board accepting a bundle from another hospital, an older bundle (rollback)
  or an unsigned one.
- A board left unable to export because the service is unreachable, as long
  as its last bundle is still valid (closed networks are normal).

## Constraints and current state

- Boards already: TLS 1.3 client with client certificates (`https_client`),
  per-device provisioning with a P-256 identity certificate
  (`tools/provision_device.py`, HANDBOOK §10), hybrid Ed25519 + ML-DSA-65
  signature verification (`ota_artifact` NXOTAMF2), clock policy with a
  monotonic floor (`time_service`), FS ACL, audit chain.
- Hospital networks often block outbound connections — offline delivery is a
  first-class path, not a fallback.
- Board clock may be unset; certificate and bundle expiry checks need it.

## Approaches (chosen: 1)

1. **Own service + OpenBao PKI engine** — the service owns tenancy, policy,
   portal, approvals and bundles; OpenBao signs (mount per issuing CA, keys
   sealed by KMS / HSM).  No certificate-signing code of our own.
2. All-Rust including the CA — full control, but the most audited code
   becomes ours.  Rejected.
3. Cloud managed CA (e.g. AWS Private CA) — ~$400/month per sub-CA, cloud
   lock-in, no on-site path.  Rejected.

## Design

### Components

```
 hospital IT ──HTTPS──▶ certsvc (Rust, axum) ──▶ PostgreSQL (tenants, certs, audit)
                           │   │
                           │   └──▶ OpenBao PKI  (issuing CA mounts; keys in KMS/HSM)
                           │
 board ◀──mTLS check-in────┘        offline: portal → bundle file → SFTP → board
```

- `server/certsvc/` — the service: portal (server-rendered HTML), admin API,
  board API, bundle builder, scheduler (expiry reminders, bundle refresh).
- `crates/nxcert-bundle/` — `no_std`, no alloc in the parser, no unsafe:
  bundle encoding + verification.  Used by `certsvc` (build + sign) and by
  the kernel (verify + apply).  Same discipline as `nxsafe-link`.
- OpenBao — one PKI mount per issuing CA.  The NexusAI root CA is offline
  (generated once in an HSM ceremony); it signs the NexusAI issuing CA and
  any hospital sub-CA.
- Kernel: `cert_bundle_svc.rs` (glue: online check-in, offline load, store
  under `/etc/agentic/cert_bundle.bin`, kernel-written), console
  `cert status|load <path>|sync`.

### Tenants, roles, policy

- Tenant = one hospital.  Roles: **NexusAI operator** (creates tenants, sets
  quotas and plan, cannot approve a tenant's certificates), **hospital
  admin** (manages the tenant), **hospital approver** (approves when the
  policy asks for two people).
- Portal sign-in: password + TOTP (WebAuthn later).
- Policy (per tenant): issuing CA (`shared` | `sub-ca`); delivery (`online` |
  `offline` | `both`); validity per certificate kind; allowed key types (RSA
  2048–4096, P-256); quotas (boards, workstation certificates); two-person
  approval (off | revoke + recovery | all); renewal reminder lead time;
  bundle lifetime (default 90 days).

### Certificate kinds

| Kind | Who makes the key | Used for |
|---|---|---|
| board identity | provisioning host (v1) | mTLS check-in; existing listeners |
| workstation / department | the hospital, on that machine | USB export recipient |
| recovery | the hospital, offline | USB export recipient (always) |

Every issuance comes from a CSR; the service checks the CSR's
proof-of-possession signature, key type and size against policy, the quota,
and approval, then asks OpenBao to sign.  Renewal re-signs the same public key
(no new CSR needed), so offline boards get renewed identities in a bundle.

### Trust bundle

Contents (canonical encoding defined in `nxcert-bundle`):
- tenant id, bundle sequence number (strictly increasing), issued-at,
  not-after (issued-at + policy lifetime);
- the tenant's issuing-CA certificate;
- export recipients: (name, kind workstation|recovery, certificate DER);
- revoked serials;
- renewed board identity certificates (keyed by board serial).

Signed with the service's bundle-signing key — hybrid Ed25519 + ML-DSA-65,
the same pair the kernel already verifies for OTA — held in KMS / HSM.
Boards are provisioned with the bundle-signing public key and their tenant id.

A board accepts a bundle only if: the signature verifies; the tenant id
matches; the sequence is greater than the stored one; exactly one recovery
recipient is present; and, when the clock is set, now < not-after.  The
issued-at raises the board's clock floor.  Every accept or refusal is an
audit row.

### Delivery

- **Online:** the board checks in over TLS 1.3 with its identity certificate
  every 6 hours and on boot (`GET /v1/boards/self/bundle?after=<seq>`);
  outbound host on the NetPolicy allow-list.
- **Offline:** the hospital admin downloads `<tenant>-<seq>.nxcb` from the
  portal, copies it to the board (SFTP to `/var`), and runs `cert load
  /var/<file>` at the console.
- A board whose bundle expired keeps working for USB export only until the
  stored bundle's not-after; then `cert` mode refuses with "bundle expired —
  load a new bundle".

### Board changes to the USB certificate mode

- The recipient store is filled ONLY from verified bundles; `usb export cert
  add` from the earlier spec is dropped (a lab-only build may keep it).
- Revoked or expired recipients are skipped at session start.

### Audit and compliance

- Service: append-only, hash-chained audit table per tenant (who, what,
  certificate serial, outcome); export as CSV + chain head.
- NexusAI holds public certificates, its CA keys (HSM / KMS) and account
  data, never keys that open PHI.  Whether that keeps NexusAI outside a
  HIPAA business-associate role is a question for legal review, recorded in
  the UCF.
- Map to UCF controls (key management, change management, access control).

### Testing

- `nxcert-bundle`: host tests (round trip, every refusal, fuzz target
  `cert_bundle`).
- `certsvc`: integration tests against an OpenBao dev container +
  PostgreSQL (tenant isolation, quota, two-person approval, CSR checks,
  renewal, revocation, bundle sequence).
- QEMU: `make test-cert-bundle` — online check-in against a local `certsvc`,
  offline `cert load`, refusals (other tenant, rollback, bad signature),
  then the USB cert-mode loopback decrypting with keys whose certificates the
  service issued.

## Calls made while writing

- Bundle signed with the OTA hybrid pair (reuse the verified kernel code).
- 90-day default bundle lifetime; 6-hour online check-in.
- Server-rendered portal (no SPA) for a smaller attack surface.
- Board keys still made on the provisioning host in v1.

## Calls made after the builder check (2026-11-24)

1. **Signing-key rotation (TUF-style delegation).** Boards are provisioned
   with the NexusAI root public key (hybrid Ed25519 + ML-DSA-65), compiled
   into the image the way the OTA key is.  The root stays offline and signs
   only a short **signer certificate** (signer public key, key id, validity
   ≤ 1 year).  Every bundle carries its signer certificate; the board checks
   root → signer → bundle.  Planned rotation = a new signer certificate, no
   re-flash.  A compromised signer is listed by key id in a root-signed
   revocation carried in later bundles.  Re-flashing is needed only if the
   ROOT is compromised.
2. **No X.509 path validation on the board.** The bundle signature is the
   trust: the service lists only valid, unrevoked recipients.  The issuing-CA
   certificates and revoked serials in the bundle are used by the board's
   mTLS listeners (client-certificate checks) and shown by `cert status`.
3. **Existing boards** (local-CA certificates from `make provision`):
   re-enrolled — their existing public key is uploaded to the portal and
   re-signed by the hospital's issuing CA.  No boards are deployed at
   customers yet, so there is no live migration.
4. **Expired board identity:** renewals ride in bundles well before expiry
   (policy reminder lead time); once expired, the offline `cert load` is the
   recovery.  The server never accepts an expired identity.
5. **Rollback after a wipe:** the sequence lives with the FS; after `format
   fs` any validly signed, unexpired bundle is accepted (rollback window ≤ one
   bundle lifetime).  Issued-at raises the clock floor only when it is not
   more than 24 h ahead of a set clock.
6. **Recovery rotation:** a new recovery certificate replaces the old one in
   the next bundle (two-person approval if the policy says so).  Files already
   exported stay encrypted to the OLD recovery key — the hospital keeps every
   retired recovery key; the portal lists them with their validity windows.
7. **Recipient cap and board groups:** a bundle is per **board group**
   (default group = the whole hospital; groups = departments).  Hard cap 16
   recipients per group bundle (15 workstation + 1 recovery).  Quotas count
   issued certificates, not recipients.
8. **Policy flip shared → sub-ca:** new issuances come from the sub-CA;
   existing certificates stay valid until renewal; the bundle carries every
   issuing-CA certificate still in use.
9. **Scope:** this plan builds the app plus a docker-compose dev stack
   (certsvc + PostgreSQL + OpenBao dev mode).  Production OpenBao (HA, KMS
   auto-unseal, backups) is an operations runbook, separate.  The HIPAA
   business-associate question is recorded in the UCF; it blocks selling, not
   building.
10. **Tests:** `certsvc` integration tests run against OpenBao in dev mode
   (container); the QEMU `test-cert-bundle` runs locally against the dev
   stack, not in CI; CI covers `nxcert-bundle` host tests and `certsvc`
   tests.

## Hosting (operator, 2026-11-24: "agnostic, open to all")

- No cloud-specific code in `certsvc`.  It runs as a container (OCI image)
  with PostgreSQL and OpenBao next to it; docker-compose for dev, any
  orchestrator in production.
- Key protection is chosen per deployment through OpenBao's seal: AWS KMS,
  Azure Key Vault, GCP Cloud KMS, or an on-site HSM over PKCS#11.  CA keys
  never leave OpenBao.
- The bundle-signing key sits behind a `BundleSigner` trait in `certsvc`:
  backends `openbao` (Ed25519 half in OpenBao transit; ML-DSA-65 half
  generated by certsvc and stored only wrapped by OpenBao transit, unwrapped
  in memory for signing) and `file` (dev/tests only).  A PKCS#11 backend is
  a later addition when an HSM with ML-DSA support is in use.

## Left to the builder

- Database schema, API paths beyond the board API above, portal page design.
- OpenBao mount layout and role names.
- Exact bundle field encoding (inside `nxcert-bundle`).

## Deviations and decisions after implementation (2026-11-27)

The sections above are the design as agreed on 2026-11-24 and are left as
written. The built service (`server/certsvc/`, as of af86b04f) differs as
follows; `server/certsvc/README.md` is the reference for the current
behaviour. Evidence for all of it is `make test-certsvc` against local
PostgreSQL + OpenBao containers and the QEMU `make test-cert-sync`; nothing
here is board-verified, and the certsvc CI job has not run on a hosted
runner.

- **Renewal re-signs the same key and needs a hand-off.** "Renewal re-signs
  the same public key" (Certificate kinds) holds, but it is therefore NOT key
  rotation: a predecessor and its successor carry one key. Because the board
  learns its renewed certificate only from a bundle it fetches with the
  certificate it holds, the retired predecessor may keep checking in while the
  successor is issued and has never checked in, for at most 7 days
  (`RENEWAL_HANDOFF_DAYS`, migrations 0008/0009). Revoking either certificate
  closes the hand-off at once. Why: without it every renewed online board
  would be locked out by its own renewal; the bound keeps a lost board's old
  certificate from living on indefinitely.
- **Revocation has a scope, and key scope bans the key.** The spec has one
  "revoke". Since the same key sits on several certificates after a renewal,
  a revocation names `certificate` (that certificate only, nothing banned) or
  `key` (every non-revoked certificate of the tenant with that public key,
  in one approved action, and the key is banned in the tenant: refused for
  issuance and renewal, the device must be re-enrolled with a new key;
  migrations 0010/0011). A request without a scope is refused while the key
  is live on another certificate. Why: revoking one certificate of a suspect
  key left the key trusted through its sibling.
- **Recovery always needs two people.** Call 6 says "two-person approval if
  the policy says so". Built: issuing, renewing and revoking a recovery
  certificate (and a key-scope revocation that reaches one) are always pending
  requests that an active approver other than the requester must approve,
  whatever `approval_mode` says. A tenant with no such approver cannot get a
  recovery certificate, and therefore no bundle. Why: the recovery key opens
  every export of the tenant; one admin must not be able to replace it alone
  (whole-service review C1, 2026-11-26).
- **Weakening the policy is a request.** The spec lets the hospital admin set
  the policy. Built: a change that weakens control (approval mode toward
  `off`, any issuing-CA change, a newly allowed delivery channel, longer
  validity or bundle lifetime, a newly allowed key type or RSA size) is filed
  as a policy request and applies only when another approver approves that
  exact change (migration 0012); strengthening changes apply at once. Why:
  otherwise one admin could switch approval off and then act alone (review
  C1).
- **Requests can be refused, withdrawn, and expire.** Not in the spec. An
  approver other than the requester refuses with a reason, the requester may
  withdraw, and a request pending longer than 7 days can never execute
  (`PENDING_REQUEST_TTL_DAYS`); each is an audit row. Approvers see what they
  approve, including the SHA-256 of the public key. Why: a pending request
  should not stay approvable forever, and an approver must be able to say no
  on the record (review I2; what approvers see is review I1).
- **Partial OpenBao failure is a tracked state.** Not in the spec. A
  revocation that OpenBao partly executed before the database step rolled
  back is marked retry-needed, audited (`certificate_revocation_started`
  before the first OpenBao call, `certificate_revocation_failed` after), and
  can only be closed unreconciled (`abandoned`) by a second approver; the
  operator then reconciles against OpenBao by hand. Approve and revoke run
  detached from the HTTP connection so a client disconnect cannot cancel
  them midway.
- **Sign-in throttling is in the database.** The spec names password + TOTP
  only. Built: a durable per-e-mail-address limit (5 attempts per 5 minutes)
  in `login_throttle` (migration 0014), keyed by HMAC-SHA-256 under
  `CERTSVC_LOGIN_THROTTLE_KEY` (required under `prod`, the plain address is
  never stored), plus best-effort in-memory per-source damping;
  `CERTSVC_TRUSTED_PROXIES` is required under `prod` and the portal binds
  loopback by default. Why: an in-memory per-account limit was reset by a
  restart or flooded away by other addresses. Volumetric protection stays
  the reverse proxy's job.
- **The board listener is separated from the portal.** Not in the spec. It
  has its own database pool (4 connections) and re-reads its trust anchors
  and revoked serials at most every 2 s instead of per connection, so a
  revoked board is refused in the TLS handshake up to 2 s after the
  revocation commits (and gets `403` meanwhile). An unknown identity answers
  `403`, not `404`. Why: a board flood or a slow OpenBao must not starve the
  other side.
- **The kernel TLS client did not have client certificates.** "Boards
  already: TLS 1.3 client with client certificates (`https_client`)"
  (Constraints) was wrong: only the server side (`tls.rs`) handled client
  certificates. The board plan (`docs/superpowers/plans/2026-11-26-cert-sync-board.md`,
  Task 1) added opt-in client authentication to `tls_client.rs`, sent only
  to the build-pinned check-in host.
- **Inbound listeners do not use the bundle's CAs and revocations yet.**
  Call 2 says the issuing-CA certificates and revoked serials in the bundle
  are used by the board's mTLS listeners. Deferred by decision: the listeners
  keep their pin registry, and `cert status` only shows both (board plan,
  "Out of scope"; `docs/architecture/cert-sync.md`, Known limitations).
- **Testing.** Call 10 and the Testing section name `make test-cert-bundle`
  for the online check-in; that target is the offline acceptance gate, and
  the check-in against the dev stack is `make test-cert-sync` (local only,
  needs Docker, not in CI).
- **Open production gates** (not built, `server/certsvc/README.md`): no
  audited user lifecycle outside `bootstrap --dev`; the crate's lockfile is
  outside cargo-deny, cargo-audit and the SBOM; OpenBao CA-file and token
  handling; the service logs in as the database owner (UCF `LOG-006`);
  sign-in, logout and downloads are not audited; TOTP secrets are stored in
  plaintext; database TLS is not enforced; no graceful shutdown.
