# Zero Trust Usage Guide

How NexusAI OS decides which client certificates may connect, and how an
operator uses the `zt` command set. Status: QEMU and host tested only;
**board-unverified** (see section 9).

Policy has two layers:

1. **Bundle-managed** (preferred): the certificate service (certsvc) signs
   the client policy into the NXCB v2 trust bundle that the board already
   syncs. certsvc is the policy decision point; the board listeners are the
   enforcement points (NIST SP 800-207).
2. **Legacy local manifests**: signed `/etc/zt_client_pins.bin`,
   `zt_client_revoked.bin` and `zt_cert_scopes.bin`, edited with `zt add`,
   `zt scope-set` and friends. Used only while no active bundle carries
   client policy.

## 1. What is enforced

On every protected listener (HTTPS, gRPC, FHIR 8443, MLLP 2575, DICOM 11112,
IEEE 11073):

- Identity: SHA-256 of the client certificate DER (the fingerprint), proven by
  TLS 1.3 client authentication.
- Session binding: the identity is bound to the connection and checked for
  drift. A client that becomes revoked has its live sessions terminated.
- Authorization: a scope mask per client (section 6).
- Fail closed: no verified identity, a missing scope, or any state in section 5
  denies. A denied certificate does not abort the handshake; the route answers
  401 (QEMU test observation).

## 2. Bundle-managed mode

Bundle-managed mode switches on when the active NXCB v2 bundle carries
`clients` or `revoked_fp`. From that moment:

- Only the bundle's clients may connect. Legacy pins and legacy scopes are
  ignored. Legacy revocations still apply (they can only tighten).
- Serial revocations in the bundle also apply to client certificates, but only
  for leaves issued by a CA that is in the bundle.
- There is no board-side switch; the cutover is the first bundle certsvc signs
  with a client section, and it happens once. The board persists that it has
  enforced a bundle client policy (a latch in `/etc/agentic/cert_bundle.state`)
  and from then on never returns to the legacy pins: a later bundle with no
  clients and no revoked fingerprints is an empty allowlist that refuses every
  client, and `zt` verbs stay in bundle-managed mode.
- `zt status` shows the bundle sequence, client and revoked counts and the
  grace state.

The restriction store `/etc/agentic/zt_restrict.conf` holds local tightening
only (section 3). Nothing local can grant access that certsvc did not sign:

```
allowed(fp) = bundle_grants(fp) and not bundle_revoked(fp or serial)
              and not local_revoked(fp)
scope(fp)   = bundle_scope(fp) and not local_scope_dropped(fp)
```

## 3. Operator verbs while a bundle is active

Tighten (no sign-in needed, audited as `zt_restrict`):

```text
zt rev-add <64-hex>
zt scope-drop <64-hex> <non-zero mask>
```

Lift (local UART console only, Admin sign-in with password and TOTP; refused
over SSH, when the line comes from an agent, and while the UART is captured
by a pipeline, SSH exec or the agent bridge):

```text
zt unrestrict <64-hex> --by <user> <password> <code>
zt restrict-reset --by <user> <password> <code>
```

Read only:

```text
zt status
zt list
zt rev-list
zt scope-list
```

Everything else (`add`, `del`, `clear`, `strict`, `scope-set`, `scope-del`,
`scope-clear`, `rev-del`, `rev-clear`, `reload`) is refused with:

```text
zt: refused — client policy is managed by the trust bundle (<seq>)
```

A bundle never lifts a local restriction. Fingerprints are exactly 64 hex
characters; audit rows carry only the first 16.

## 4. Expiry and grace

When a bundle passes its `not_after`, the board keeps enforcing its grants for
7 days (build constant), prints a warning every hour and shows the state in
`zt status`. After 7 days bundle-managed clients are denied. Revocations
always apply. A board whose clock is not set never denies for grace. The grace
also survives a reboot: a stored bundle refused at boot only because it is past
`not_after` still installs its client policy (re-verified as of its own
`not_after`), so the board does not drop to deny-all inside the 7 days.

## 5. Fail-closed states

- The restrictions file is unreadable, cut short or oversized: every client is
  refused (while a bundle policy is active) until `zt restrict-reset` (status
  prints `zt restrict POISONED`).
- A bundle client policy was enforced once, and at boot the bundle is missing
  or refused: deny-all until a valid bundle loads (`zt bundle deny-all`). The
  legacy pins do not take over again. A board that only ever had bundles
  without a client section keeps its legacy pins in this case.
- A bundle client policy was enforced once, and a newer bundle has no clients
  and no revoked fingerprints: every client is refused (`not-granted`).
- A v1 bundle after a v2 one is refused with `version-downgrade`.
- A client certificate outside its notBefore/notAfter (clock set) is denied as
  `cert-expired`.

## 6. Scopes

The scope vocabulary is one list, `crates/nxcert-bundle/zt_scopes.json`
(session bits 0-8, FHIR bits 16-18, `DICOM_QUERY` bit 19: C-FIND on the
DICOM listener; C-ECHO and C-STORE need no scope; `FHIR_PATIENT_READ` bit 20:
the patient-data FHIR routes and, together with bit 19, the DICOM worklist
and C-GET; C-GET also needs the operator's `medstream enable dicom-get`, the
others `medstream enable fhir`). `make gen-zt-scopes` regenerates the
certsvc table, `make lint-zt-scopes` fails on drift against the kernel
`SCOPE_*` constants. The list is append-only: masks travel in signed bundles.

## 7. certsvc side

- A new client grant, a scope change and a revocation are each a two-person
  approval, recorded on the tenant audit chain.
- A renewal with unchanged scope carries the grant to the new fingerprint with
  no new approval (audited). This is a hard cutover: the old fingerprint stops
  being granted when the new bundle lands.
- Revoked fingerprints are pruned from the bundle once
  the certificate has been expired for longer than the bundle lifetime plus
  7 days.
- Revoking a granted certificate also revokes its grant, with no separate
  approval (cause `certificate_revoked`).
- Expired clients trigger a bundle rebuild within one scheduler interval.
- Runbook: `server/certsvc/README.md`.

## 8. Typical workflows

Grant a client: request in the certsvc portal, second approver approves, the
board gets it on the next check-in (every 6 h, or `cert sync` from the
console). Verify with `zt status` and `zt list`.

Emergency revoke during a certsvc outage:

```text
zt rev-add <fingerprint>
```

Live sessions of that identity are closed. Lift later with `zt unrestrict`
(signed in) once certsvc has the matching revocation or the client is cleared.

Poisoned restrictions: `zt restrict-reset --by <user> <pw> <code>` clears all
local restrictions, then re-apply the ones still needed.

## 9. Testing and limits

`make test-cert-bundle` (QEMU, real ML-DSA-65 mTLS clients against FHIR 8443)
covers: grant, ungranted client refused, `zt add` refused with the bundle line,
revoke by fingerprint with a live keep-alive session closed, revoke by serial,
local `zt rev-add`, `zt unrestrict` refused without sign-in, `version-downgrade`,
and reboot restore of the bundle and restrictions.

Not covered in the bundle scenario: listeners other than FHIR (the
`DICOM_QUERY` refusal is covered in legacy mode by `make test-medical-e2e`), `zt scope-drop`, grace expiry, a
successful signed-in `zt unrestrict`. Nothing here is board-verified.

## 10. Legacy mode (no client policy in the bundle)

Legacy mode applies only to a board that has NEVER enforced a bundle client
policy (no bundle, v1 bundles, or v2 bundles without a client section so far).
Once a board has enforced one it never returns here (section 2); an empty
policy then refuses every client. On such a board `zt status` still prints the
legacy counts, labelled `zt legacy (inactive)`. Until then the previous
behavior stands:

```text
zt status | list | add <64hex> | del <64hex> | clear
zt strict on|off
zt scope-list | scope-set <64hex> <mask> | scope-del <64hex> | scope-clear
zt rev-list | rev-add <64hex> | rev-del <64hex> | rev-clear
zt reload
```

Boot loads the three signed manifests from `/etc`; an invalid file logs a
security failure. Strict mode accepts only pinned fingerprints; revocation
beats pinning. With no bundle active, `zt rev-add` writes the legacy signed
revocation table. Only `scope-drop`, `unrestrict` and `restrict-reset` store a
restriction (the console prints a note) that is kept for when a bundle is
active.
