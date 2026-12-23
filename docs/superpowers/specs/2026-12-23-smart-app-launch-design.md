# SMART App Launch on the FHIR listener: design (2026-12-23)

Status: approved by the owner 2026-12-23. Nothing here is built.

Owner request: "implement SMART app launch", then "write the design doc for
paths 1 to 3". Diagrams: the "SMART launch flow" canvas (boards 1 to 3 and
"When something goes wrong"). Background: `reports/US Core gap closure
options.md` and `research_notes/US Core gap closure options/` (local, not
committed).

## Intent

Let SMART apps and services read the patient data this device keeps, with the
hospital's own authorization server deciding who may read. The device never
signs a person in and never issues a token. It says where to sign in, and it
checks every token itself.

The owner has not named a customer or a deadline. The design therefore adds
nothing to a device that does not switch it on.

## The three paths

| Path | Who starts it | Grant at the hospital's server |
|---|---|---|
| 1 | A clinician opens the app | authorization code with PKCE |
| 2 | The patient record system opens the app with a patient in context | authorization code with PKCE and a launch code |
| 3 | A hospital service, no person | client credentials (SMART Backend Services) |

The device does the same work in all three: publish the settings, check the
token, answer the read. It cannot tell path 1 from path 2.

## Goals

1. Serve `/fhir/.well-known/smart-configuration`.
2. Check an access token locally on every patient-data request.
3. Require the client certificate and the token together. Allow only what
   both allow.
4. Stay off by default. With SMART off and no SMART file on the device,
   behaviour is exactly today's.
5. Fail closed on a missing clock, a damaged file or an unknown key.

## Not in scope

- Sign-in page, consent, patient picker, token issuing or refresh on the
  device.
- Browser apps that call the device directly. They need a gateway (path 4).
- `patient/` scopes and search-constrained scopes such as
  `user/Observation.rs?category=...`. The device cannot limit a read to one
  patient yet, so these grant nothing.
- Opaque tokens and token introspection. A site whose server issues only
  opaque tokens cannot use this version.
- Fetching keys from the hospital's server. Keys come in the signed file.
- The remote FHIR client (`smart_auth.rs`, `med_remote_svc`), where this
  device is the client. That is separate work in progress; this design does
  not edit those files.

What must not happen: a token that widens what a certificate allows, a
switch-off that opens a door, or patient data or a token in any log.

## Approaches considered

| Approach | Gains | Costs |
|---|---|---|
| **A. Hospital server issues, device checks (chosen)** | Works with the hospital's accounts. No credentials issued on the device. | Needs a server that issues JWT access tokens. |
| B. Device issues tokens for services only | Needs no hospital server | Second client registry, replay cache, outbound key fetching. Covers path 3 only. |
| C. Full launch on the device | Self-contained | User accounts, login and consent pages, token storage, and no mandatory client certificate. Largest attack surface. |

The owner asked for this document after A was recommended for paths 1 to 3.
The owner approved A on 2026-12-23.

## Decisions

Proposed in the draft, approved by the owner 2026-12-23.

1. **Certificate-only clients.** Clients named in the SMART file always need a
   token. Other clients keep today's certificate access until an Admin turns
   on a second switch, `smart-only`.
2. **Classical signatures on tokens.** Hospital servers sign tokens with RSA or
   ECDSA. The device accepts RS256, RS384 and ES384 for this one check, besides
   ML-DSA-65. This is a scoped exception to the post-quantum default, like the
   802.1X one of 2026-12-17. The TLS connection and the client certificate
   stay post-quantum, so a forged token alone opens nothing.
3. **Who signs the SMART file.** The existing `ConfigVerify` key, as for every
   other signed setting that opens patient data. The cost: a hospital key
   change needs a newly signed file from whoever holds that key.
4. **Hospital has a suitable server.** Accepted as an assumption. No site has been
   checked.

## The SMART file

JSON, at most 32 KiB. An unknown or repeated key refuses the whole file.

```json
{
  "format": "nxsmart/1",
  "seq": 3,
  "base_url": "https://monitor-12.hospital.example:8443/fhir",
  "issuer": "https://login.hospital.example/realms/clinical",
  "authorization_endpoint": "https://login.hospital.example/authorize",
  "token_endpoint": "https://login.hospital.example/token",
  "capabilities": ["launch-standalone", "launch-ehr",
                   "client-confidential-asymmetric", "permission-user",
                   "permission-v2"],
  "grants": ["authorization_code", "client_credentials"],
  "max_token_seconds": 300,
  "keys": [{"kid": "2026-12", "alg": "ES384", "x": "...", "y": "..."}],
  "clients": [{"id": "rounds-app", "certs": ["<sha256 hex>"]}]
}
```

- `base_url` must equal the token's audience. The request's `Host` header is
  never used for this.
- `keys`: 1 to 4, so an old and a new hospital key can overlap. RSA keys have
  2048 to 4096 bits. `kid` values are unique and each key has one algorithm.
- `clients`: 1 to 16, each with 1 to 4 certificate fingerprints. A fingerprint
  belongs to one client only. Two allow a certificate change without a gap.
- `max_token_seconds`: 60 to 3600. The recommended value is 300.
- `capabilities` may name only these: `launch-standalone`, `launch-ehr`,
  `authorize-post`, `client-confidential-symmetric`,
  `client-confidential-asymmetric`, `permission-user`, `permission-offline`,
  `permission-v1`, `permission-v2`. Anything else refuses the file. Left out on
  purpose: `permission-patient` (no per-patient limit), every `context-*` value
  (see Scopes), `sso-openid-connect` (it needs a key address the file does not
  hold) and `client-public` (these apps hold a certificate, so they can keep a
  secret).
- `authorization_endpoint` is required when `authorization_code` is listed.
- `seq` is a whole number up to 2^53.

### Installing and removing it

1. An operator uploads `/var/nxsmart/incoming/smart.conf` and its `.sig`.
2. `medstream smart load --by ...` checks the pair with
   `signed_conf::load_verified_with_cap(.., KeyRole::ConfigVerify, 32 KiB)`,
   parses it, and refuses a `seq` lower than the highest one ever installed.
3. The kernel stores the checked body in `/etc/agentic/medical/smart/`, a folder
   only the kernel can write. That copy is what the device uses and what it
   reads at boot. Installed agent packages work the same way.

A refused load changes nothing, says why, and leaves the installed file in use.
Files in `incoming` are never read at any other time, so nobody can stop reads
or reopen access by writing or deleting there.

`medstream smart remove --by ...` is the only way back to no file. It warns that
the clients named in the file return to certificate-only access. The highest
`seq` is kept in the same folder and survives the removal.

Under the default per-boot file system key all of this is lost at a reboot. The
`medstream` switches are lost with it, so remote reads are off as well.

## Discovery

`GET /fhir/.well-known/smart-configuration` returns the SMART document built
from the file, always with `code_challenge_methods_supported: ["S256"]`.

This is the only FHIR route that needs no client certificate, because SMART
clients read it before they are authorized. It holds addresses and capability
names only. It returns 404 when SMART is off or the file is not valid. The
listener's limits per address and per minute apply.

## Checking a request

All nine patient-data types go through `fhir_uscore_svc::answer`. The order is:

1. Client certificate, session binding and the `FHIR_PATIENT_READ` scope
   (`https.rs`, unchanged).
2. The `medstream enable fhir` switch (unchanged).
3. The SMART decision table below.
4. The token checks.
5. The scope check, before the stores are read. The requested type needs `r` for
   a read by id and `s` for a search. `_include` also needs `Patient` with `r`,
   and `_revinclude` also needs `Provenance` with `r`. Otherwise 403.
6. The stores are read and the answer is built.

Because step 5 comes first, a token without the right scope gets 403 whether or
not the record exists. It cannot be used to probe for patients.

### Who needs a token

| SMART switch | Installed file | Client named in the file | Any other client |
|---|---|---|---|
| Off | none | not applicable | today's access |
| Off | valid | refused, 403 | today's access |
| On | valid | token required | today's access. With `smart-only`: refused, 403 |
| On | none | refused, 503 | refused, 503 |
| Either | damaged | refused, 503 | refused, 503 |

"Damaged" means the kernel's own copy is there but cannot be read. This can only
happen on a device where a file was installed. `smart-only` has no effect while
SMART is off, and `disable smart` says so.

A client named in the file cannot fall back to certificate-only access by
leaving out its token or because SMART is off. Only an Admin removing the file
does that. An `Authorization` header from a client that needs no token is ignored.

### Token checks

The token is a signed JWT of at most 8 KiB in one `Authorization: Bearer`
header. Every check must pass:

| Check | Rule |
|---|---|
| Header | `alg` is on the list and equals the pinned key's algorithm. `kid` names a pinned key. `typ`, if present, is `at+jwt`, `application/at+jwt` or `JWT`. `crit`, `jku`, `jwk` and `x5u` refuse the token. |
| Signature | Valid under that key, checked before any claim is used. |
| `iss` | Equals `issuer` exactly. |
| `aud` | Equals `base_url`, or is a list that contains it. |
| `exp`, `iat` | Both present. Not expired. `iat` not in the future. `exp - iat` within `max_token_seconds`. |
| `nbf` | If present, already reached. |
| Client | `client_id`, else `azp`, names the client whose certificate is on this connection. If both are present they must be equal. |
| `cnf` | If it holds `x5t#S256`, that equals the certificate's SHA-256 fingerprint (RFC 8705). |
| `scope` | Present, a space-separated string. ID tokens have none and are refused. |

The JSON reader must refuse repeated keys and keep whole numbers exact.
`json_lite` cannot be used here: it stores numbers as `f32`, which rounds
today's Unix times to steps of 128 seconds. The new file gets its own small
strict reader, used for the token and for the SMART file. Times with a fraction
are refused.

Clock tolerance is 60 seconds. If `wallclock::now_unix_secs()` returns nothing,
the reply is 503.

The client-to-certificate list ties a token to its certificate even when the
hospital's server cannot issue `cnf`. A token taken from one app is useless
with another app's certificate.

A token is checked on every request and never cached. A revoked token works
until it expires. To stop a client at once, revoke its certificate.

### Scopes

`user/<Type>.<rights>` and `system/<Type>.<rights>`, where the type is one of
the nine or `*`. SMART v2 rights are letters in the order `cruds`; `r` allows a
read by id and `s` allows a search. SMART v1 `.read` and `.*` allow both. Write
rights are ignored. Any scope the device does not understand grants nothing.

`user/` does not mean the device knows the person's own rights. It trusts the
hospital's server for that. Every granted type covers every patient on the
device, as today.

SMART defines the launch patient as an ID on the FHIR server being read. In
path 2 the record system knows only its own patient ID, so the device does not
claim a `context-*` capability. The app takes the hospital number from the
record system and finds the device's patient with
`Patient?identifier=<system>|<hospital number>`. How the app gets that number
depends on the record system and must be settled for each site.

### Replies

| Case | Status | `WWW-Authenticate` |
|---|---|---|
| Token needed and missing | 401 | `Bearer` |
| Token fails a check | 401 | `Bearer error="invalid_token"` |
| Scope does not cover the request | 403 | `Bearer error="insufficient_scope"` |
| Client refused by the table | 403 | none |
| Clock not set, or file missing or damaged | 503 | none |

The body is an `OperationOutcome` with a fixed text. It never says which check
failed. The console and the log do.

`/fhir/metadata` lists the SMART security service and its OAuth addresses only
while SMART is on with a valid file. Otherwise its text stays as it is now.
`metadata`, `DeviceDefinition`, `$graphql` and `$validate` keep today's
certificate rule and take no token, because they return no patient data.

## Operator controls

| Command | Effect |
|---|---|
| `medstream status` | Adds SMART on or off, file state, `seq`, issuer, number of keys and clients, and the last refusal reason |
| `medstream enable\|disable smart --by ...` | SMART on or off |
| `medstream enable\|disable smart-only --by ...` | Refuse clients not named in the file |
| `medstream smart load --by ...` | Check and install the uploaded file |
| `medstream smart remove --by ...` | Remove the installed file, with a warning |

Changes need an Admin at the local console. Agent origin is always refused,
also on a device that holds the vendor's signed agent permission: switching
`smart-only` off widens access.

The two switches are saved in `medstream.conf` as `smart=` and `smart_only=`.
An older file without them loads with both off. An older OS that meets the new
lines refuses the file and turns every medstream switch off, which is safe but
belongs in the release note.

## Records

- Every refusal writes one `MED_STREAM` row with resource
  `fhir/smart/<reason>` from a fixed list.
- Every answered read keeps its existing row with type and count.
- The structured log gets the client's `id` from the file and, for a `user/`
  scope, the first 8 bytes of SHA-256 over issuer and `sub`. The site can match
  that value to a person with its own server's log. It is a pseudonym, not
  anonymous data.
- Never recorded: the token, any part of it, `sub`, names, search values.
- The request buffer bytes that held a token are zeroed when the request is
  consumed. Today `consume_request` leaves old bytes behind.

## Code layout

| File | Work |
|---|---|
| `src/kernel/smart_rs.rs` (new, pure) | Strict JSON reader, file parser, discovery document, JWT parsing and claim checks, scopes, decision table. Signature check passed in by the caller. |
| `src/kernel/smart_rs_svc.rs` (new, glue) | Install, remove, `seq` state, clock, signature check, audit rows |
| `src/kernel/https.rs` | Verified certificate fingerprint on `HttpRequest`; buffer zeroing |
| `src/kernel/fhir_uscore_svc.rs` | The gate in `answer`, before the stores are read |
| `src/kernel/fhir_uscore.rs` | A function that names the types and rights a request needs, from its parsed parameters |
| `src/kernel/fhir.rs` | Discovery route and capability text |
| `med_chan.rs`, `med_chan_svc.rs`, `cli.rs` | Switches and verbs |
| `fs_write_policy.rs` | `/etc/agentic/medical/smart` writable by the kernel only; `/var/nxsmart` closed to agent writes |

The new code is behind the existing feature `smart-on-fhir`, which
`medical-device` already includes. `rsa`, `p384` and `ml-dsa` are already
dependencies. `fhir_uscore.rs` has uncommitted edits from other work today, so
start after those land.

Left to the builder: function names, the exact refusal words, the split into
commits, and how the QEMU test makes its tokens.

## Testing

1. **Host tests** for the pure file: each row of every table above, with one
   changed field per refused token. Cases to include: `alg: none`, an algorithm
   that differs from the key's, two `Authorization` headers, repeated JSON
   keys, an ID token, times one second either side of each limit, `_include` of
   an uncovered type, and an uncovered token asking for a record that does not
   exist.
2. **Fuzz target** `smart_token` for the JWT and file parsers.
3. **QEMU** `make test-smart`: real client certificates and test-signed tokens.
   Paths 1 and 2 look the same to the device, so it runs one `user/` token and
   one `system/` token, both switches, a refused load that keeps the old
   file, an older `seq`, deleting the uploaded file, removal, an unset clock and
   an agent-origin refusal. `make test-medical-e2e` must pass
   unchanged with SMART off.
4. **A real server**: a Keycloak container issues tokens, and a host test runs
   them through the pure checks and the real signature code with a given
   certificate fingerprint. This shows that the checks accept tokens this
   project did not write. It does not test TLS or the listener; step 3 does.
5. **US Core checks**: `test-fhir-validator` and `test-fhir-inferno` again.
   Inferno's launch groups cannot present a client certificate, so they are not
   evidence for this work.

Not covered until someone does it: a real EHR launch, a real hospital server
and the board.

## Compliance

- UCF: a new access control entry beside `AC-015`, then regenerate the
  cross-walks.
- Risk `R-041`: add tokens as a control. The all-patients weakness remains and
  stays open.
- New risk: the hospital's signing key is stolen or its server misissues.
  Controls: certificate required, client list, short tokens, `ConfigVerify`.
- `CRYPTO_MODULE_STATEMENT.md`: the scoped exception from decision 2.
- Site and docs may say "accepts access tokens from the hospital's SMART
  authorization server". They must not say "certified", "conformant" or that
  the device provides SMART App Launch by itself.

## Done when

- A listed client reads with a good token and certificate, and every bad
  combination in this document is refused.
- With SMART off and no file, the existing listener tests pass unchanged.
- No token appears in the console log, audit log or interaction log after the
  QEMU run.
- Guide, handbook, UCF, risk register and crypto statement are updated.
