# cert e2e — host harness for the certsvc dev stack

Host half of Plan D Task 4 (`docs/superpowers/plans/2026-11-26-cert-sync-board.md`):
it brings up the REAL `server/certsvc` Compose stack, bootstraps a tenant
through the real portal/API, and gives the QEMU `cert sync` scenario the
build variables, keys and server-side verbs it needs.  No pre-baked bundle and
no `mkbundle`-made recipients: every certificate is issued by certsvc from a
host-made CSR, and every bundle is built and signed by the certsvc scheduler.
`mkbundle` is used only for the offline root → signer ceremony, as in
`server/certsvc/README.md`.

Python 3 standard library linked to OpenSSL 3.5+ (for ML-DSA-65 server
certificates), the `openssl` CLI (3.5+) and Docker Compose.  Nothing here is product code.

## Scripts

| Script | What it does |
|---|---|
| `stack.py up` | Builds the certsvc image and starts PostgreSQL + OpenBao (dev mode) under Compose project `certsvc-e2e`, with a per-run random database password and OpenBao root token, then runs the one-shot `migrate` service as the schema owner (certsvc serves as `certsvc_serve`, which cannot migrate; server/certsvc README "Database roles"). |
| `stack.py service portal\|full` | (Re)creates the certsvc container: `portal` = portal + bundle scheduler, `full` = also the board mTLS listener (starts with no tenant issuer and re-reads issuer trust per handshake, so `bootstrap.py` starts it once, before any tenant exists). Waits for `/healthz` and the TLS port. |
| `stack.py stop-service` | Stops only the certsvc container (server-down step; frees the board port for the hostile server). |
| `stack.py status` | Containers, ports, health. |
| `stack.py down [--purge]` | Removes this project's containers, volumes and network (and the work directory with `--purge`). Never touches `certsvc-dev`, `certsvc-test` or anything else. |
| `bootstrap.py` | From an empty stack: ceremony, board-service TLS identity, certsvc in full mode, operator, two tenants, admin + approver per tenant, dev issuers, board enrolment with a host-made P-256 device key, workstations `ws1`/`ws2` (RSA-3072) and `ws3` (P-256), recovery (P-256), all approved two-person; waits for the first bundle; downloads every issued certificate from the portal (`.../certificates/<id>/certificate.pem`) and checks the bundle carries exactly it; writes `kernel.env`. |
| `actions.py revoke-recipient <ws1\|ws2\|ws3>` | Revokes a workstation (admin request, approver approval); waits for the bundle without it. |
| `actions.py renew-board-identity` | Renews the board identity (same key, new serial); waits for the bundle carrying it; writes `device/device.renewed-<n>.crt.pem` and `device.current.crt.pem`. |
| `actions.py revoke-board` | Revokes the board identity certificate. |
| `actions.py deactivate-board` / `reactivate-board` | Portal board deactivation / reactivation (admin only; not under two-person approval); waits for the bundle without / with the board identity. A deactivated board gets HTTP 403 at check-in. |
| `actions.py download-bundle <out>` | The portal's offline download (`<out>` a file, or a directory → `<tenant>-<seq>.nxcb`). |
| `actions.py latest-seq` / `wait-seq <n> [--timeout S]` | Latest bundle sequence / wait until it reaches `n`. |
| `hostile_server.py make-files` | `hostile/other-tenant.nxcb` (the second tenant's real bundle), `hostile/rollback.nxcb` (an older real main-tenant bundle saved under `bundles/`), `hostile/badsig.nxcb` (latest real bundle, first byte of the Ed25519 bundle signature flipped), `hostile/mldsa-badsig.nxcb` (same, ML-DSA-65 bundle signature) and `hostile/signer-badsig.nxcb` (same, the root's ML-DSA-65 signature over the signer certificate). Needs one server-side change first so an older sequence exists. |
| `hostile_server.py serve --file other-tenant\|rollback\|badsig\|mldsa-badsig\|signer-badsig\|<path>` | TLS 1.3-only stand-in holding the VALID board-service identity (same leaf/key as the pin), client certificate required (verified against the tenant issuing CA), answers `GET /v1/boards/self/bundle` with the file. Defaults to the board port; stop certsvc first. |
| `selfcheck.py [--keep]` | Proves all of the above without a kernel (below). |

Mutating `actions.py` verbs print `seq <n>` as their last line.  Portal
sessions are kept per user in `users.json`; a TOTP step is never reused for
the same user (a sign-in waits for the next 30 s step when needed).

## Ports and binding

| Service | Host port | Guest (QEMU slirp) |
|---|---|---|
| PostgreSQL | 127.0.0.1:55452 | — |
| OpenBao (dev) | 127.0.0.1:58212 | — |
| Portal (HTTP) | 127.0.0.1:58092 | — |
| Board mTLS API | 127.0.0.1:58453 | `10.0.2.2:58453` |

Override with `CERT_E2E_{POSTGRES,OPENBAO,HTTP,BOARD}_PORT` (then `down
--purge` first).  The numbers avoid `certsvc-dev` (55432/58200/58080/58443)
and `certsvc-test` (25442/28202/28082, board port left at the base default
58443).

Every port is published on 127.0.0.1 only (the base compose file already does
so).  QEMU user-mode networking forwards the guest's connections to the
gateway alias `10.0.2.2` to the host's loopback, so the guest reaches the
board listener without it being exposed on any LAN interface.  Hence
`NEXUSAI_CERT_SYNC_HOST=10.0.2.2` (an IPv4 literal; the board-service leaf
carries `IP:10.0.2.2`, `IP:127.0.0.1` and `DNS:localhost`, although the kernel
trusts the pin, not names).

## Work directory (`.state/cert-e2e/`, git-ignored via `.state/`)

Override with `CERT_E2E_DIR` (an empty value counts as unset; the Makefile
passes the same value).  Every secret in it is generated per run and is
disposable; `stack.py down --purge` deletes it.

Safety (2026-11-26 harness review C1/I1/I2): `stack.py up` creates the
directory 0700 with a `.cert-e2e-workdir` marker naming it; `--purge`
removes only a directory carrying that marker, and never `/`, `$HOME`, the
checkout or an ancestor of either (`test_workdir_guard.py`, temp dirs only,
also run first by `selfcheck.py`).  Files are 0600 (umask 077, keys written
unlink-then-create with `O_NOFOLLOW`); the certsvc container runs as the
host user, `to-service/` is mounted read-only except for the one-shot
`signer-public-keys` run.  A lock file `.cert-e2e.lock` next to the
directory names the owning run (`CERT_E2E_OWNER_PID`, the Makefile recipe
shell); another live run, or a `certsvc-e2e` project started from another
checkout, makes `up`/`down`/`service`/`stop-service` refuse.  The lock is
created with `O_EXCL` (two simultaneous `up`s cannot both win); a dead
owner's lock is taken over, and if a reused pid keeps a stale lock alive
the refusal prints the `rm` that clears it.  A work directory left by the
harness before the marker existed is refused with the exact `rm -rf` to run
by hand; it is never deleted automatically (2026-11-26).

A failed `make test-cert-sync` keeps the QEMU disk image and every boot's
serial log in `.state/cert-sync-failed-<time>/` and prints that path.  Each
boot ends with the guest's own `shutdown` (powers off between filesystem
operations), never a bare SIGTERM.

```
stack.json            db password, OpenBao root token, ports (per run)
users.json            portal users: email, password, TOTP secret, last step, session cookies
state.json            tenant/group/other-tenant ids, board id + serial, certificate ids,
                      serials and bundle recipient names
kernel.env            NEXUSAI_CERT_* (+ NEXUSAI_TLS_*) build variables, make/sh includable
kernel.json           the same as JSON
ceremony/             root.{ed25519,mldsa65}[.pub] (dev root; private seeds never mounted),
                      signer.{ed25519,mldsa65}.pub, signer.bin
to-service/           the ONLY directory mounted into the container (/e2e): signer.bin,
                      root .pub files, board-service cert + key, signer .pub output
service/              board-service-ca.{key,crt}.pem, board-service.{key,crt}.pem,
                      board-service.crt.der, board-service.pin.sha256,
                      issuing-ca-<i>.crt.pem, issuing-cas.pem (tenant issuing CA, from the bundle)
device/               device.key.pem (P-256, PKCS#8), device.csr.pem,
                      device.provisioned.crt.pem (what the kernel is built with),
                      device.renewed-<n>.crt.pem, device.current.crt.pem
recipients/           ws1/ws2 (RSA-3072), ws3 (P-256), recovery (P-256): .key.pem .csr.pem .crt.pem
other/                second tenant's workstation + recovery keys
bundles/              every bundle seen, <tenant>-<seq>.nxcb
hostile/              other-tenant.nxcb, rollback.nxcb, badsig.nxcb, mldsa-badsig.nxcb,
                      signer-badsig.nxcb, manifest.json
```

`kernel.env` holds `NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH`,
`NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH`, `NEXUSAI_CERT_TENANT`,
`NEXUSAI_CERT_GROUP` (32 hex, the default group = tenant id),
`NEXUSAI_CERT_SYNC_HOST=10.0.2.2`, `NEXUSAI_CERT_SYNC_PORT=58453`,
`NEXUSAI_CERT_SYNC_PIN_SHA256` and `NEXUSAI_TLS_CERT_PEM_PATH` /
`NEXUSAI_TLS_KEY_PEM_PATH` (the device identity), plus
`CERT_E2E_BOARD_SERIAL` (not a kernel variable yet).

The pin is SHA-256 over the board-service **leaf certificate DER**, lowercase
hex — what `server_pin::verify_handshake_pin` hashes
(`ServerPinKind::LeafCertSha256`, `src/kernel/server_pin.rs`), not the SPKI.
The leaf is ML-DSA-65 (a default kernel accepts no other server key), issued by a per-run dev CA.

## selfcheck

`selfcheck.py` runs `down --purge` → `up` → `bootstrap.py`, then with Python's
TLS client as the board: check-in `after=0` → 200 NXCB (parsed; root → signer → bundle
Ed25519 + ML-DSA-65 re-verified with OpenSSL; tenant, group, 3 workstations +
1 recovery, board identity), `after=<seq>` → 204, `after=<seq+1>` → 400;
`latest-seq`, `download-bundle` (bytes equal the check-in), `revoke-recipient
ws1` (seq +1, bundle drops ws1, lists its serial as revoked), `wait-seq`,
`renew-board-identity` (seq +1, check-in with the renewed certificate works,
the retired one gets 403); hostile server on the real board port with certsvc
stopped (TLS 1.2 refused, no client certificate refused, each file served
byte-exact over TLS 1.3; other-tenant and rollback validly signed, badsig
fails exactly the Ed25519 bundle signature, mldsa-badsig exactly the ML-DSA-65
bundle signature, signer-badsig exactly the root ML-DSA-65 signature over the
signer), nothing listening → check-in
fails; `deactivate-board` (seq +1, check-in 403), `reactivate-board` (seq +1,
check-in 200 then 204); the portal's audit CSV export (chain head
`verified`) carries exactly the `board_checkin` rows `first_seen`,
`bundle_served` ×2, `refused` (retired certificate), `refused` (inactive
board), `bundle_served`, and does not grow on three more 204 polls;
`revoke-board` (seq +1, the board is refused at the TLS handshake — return
code 35/56 with a TLS alert, a dead listener fails — and no audit row is written);
then `down --purge`.
About 40 s on a warm Docker build cache.

The bundle re-check in `nxcb.py` is a harness cross-check only; the board's
acceptance decision is the kernel's `nxcert_bundle::verify`.

## How the QEMU scenario uses it

1. `stack.py up && bootstrap.py`; build the kernel with `set -a; .
   "$CERT_E2E_DIR/kernel.env"; set +a` (plus the scenario's usual FS seed
   variables).
2. Boot with user-mode networking; boot sync installs `actions.py
   latest-seq`; `cert sync` again → up to date.
3. `actions.py revoke-recipient ws1` → `cert sync` installs the printed seq.
4. `actions.py renew-board-identity` → `cert sync` adopts the identity; the
   next check-in authenticates with it.
5. `stack.py stop-service`, then `hostile_server.py make-files` and one
   `hostile_server.py serve --file <name> --max-requests 1` per refusal
   (other-tenant → wrong tenant, rollback, badsig / mldsa-badsig → bundle
   signature, signer-badsig → signer signature); the
   stored bundle must stay; `stack.py service full` afterwards.
6. `actions.py deactivate-board` → `cert sync` gets 403 (refused, stored
   bundle kept); `actions.py reactivate-board` → the next sync installs the
   printed seq.  `actions.py revoke-board` → the board is refused (see the
   note below); `stack.py stop-service` → server down, failure audited once.
7. `actions.py download-bundle <dir>/` → stage the `<tenant>-<seq>.nxcb` for
   an offline `cert load`; `recipients/*.key.pem` decrypt the USB cert-mode
   exports on the host.
8. `stack.py down --purge`.

Note: a REVOKED board certificate is refused by the board listener during
the TLS handshake (`certificate_revoked` alert), not with HTTP 403, and that
refusal is not a tenant audit row (the tenant is unauthenticated at that
point); 403 is what a retired (pre-renewal) certificate or a deactivated
board gets, audited once per outcome change.  The scenario must expect a TLS
failure class for the revoked board.
