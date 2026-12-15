# NexusAI OS Management API

**Frameworks:** SOC2 CC6.1 + CC6.6, ISO 27001 A.5.16 + A.8.5,
HIPAA §164.308(a)(3) + §164.312(d), IEC 81001-5-1 §5.4.1, FDA premarket §VI.B.

**For machine readers:** the spec is canonical. Start with
[`openapi.yaml`](openapi.yaml) (or [`openapi.json`](openapi.json) if your
tooling needs JSON), the [GraphQL SDL](schema.graphql), the
[Postman collection](postman_collection.json), or the
[gRPC `.proto` files](proto/).

**For human readers:** keep reading.

---

## What is this?

A typed, mutually-authenticated management surface that an external
medical-device-management platform (MDM, Mobile Device Management,
fleet manager — pick your acronym) uses to query and configure NexusAI
OS devices.

It is **specified but not yet served**: `mgmt_api::init()` has no caller (AUDIT workstream), so today gRPC on port 50051 is the only live management channel ([`../MGMT_CHANNELS.md`](../MGMT_CHANNELS.md)). Once served it is intended as the typed-API integration path because:

- It speaks **OpenAPI 3.1** — almost every MDM has codegen tooling for it.
- It also speaks **GraphQL** — for graph-shaped queries.
- It reuses the same **mTLS + scope-bitmask** auth as the other channels;
  no separate credentials.
- The device serves its own **OpenAPI spec** at `/api/v1/openapi.yaml`,
  so MDM clients can self-discover at runtime.

If you're integrating an MDM platform, start with [QUICKSTART.md](QUICKSTART.md)
for the 5-minute onboarding flow.

---

## Two front doors, one auth model

Every endpoint is served over **mTLS** by the device's HTTPS port (8443).

```
                    ┌──────────────────────────────────┐
                    │  NexusAI OS device                │
   MDM platform     │                                   │
   (operator)       │   ┌─────────────────────────────┐ │
       │            │   │  HTTPS server (mTLS)        │ │
       │            │   │   ↓                         │ │
       │ ───────────┼───┤   ┌──────────┐  ┌─────────┐│ │
       │   client   │   │   │ REST     │  │ GraphQL ││ │
       │   cert     │   │   │ /api/v1  │  │ /graphql││ │
       │            │   │   └──────────┘  └─────────┘│ │
       │            │   │            ↓                │ │
       │            │   │  scope-bitmask RBAC + audit │ │
       │            │   └─────────────────────────────┘ │
       │            └──────────────────────────────────┘
```

Pick whichever front door fits your platform's existing patterns:

| You want… | Use… |
|---|---|
| OpenAPI codegen, fixed paths, HTTP verbs, Swagger UI | **REST** (`/api/v1/*`) |
| Typed graph-shaped queries, batched reads, single endpoint | **GraphQL** (`/graphql`) |
| Both — they coexist with the same client cert | both, no extra cost |

---

## Authentication

mTLS, end of story.

The device's CA was bootstrapped at provisioning time
([`tools/miot-provision`](../../tools/miot-provision)). Operators issue
a client certificate off the same CA. The certificate's CN maps to a
`user_id`; SAN extensions encode the operator's **scope bitmask** (see
[`session.rs`](../../src/kernel/session.rs)). Each endpoint declares the
scope it requires; missing scopes get a `FORBIDDEN`.

Step-up MFA is required for high-privilege operations (manifest
install, OTA, key export). The device returns `STEP_UP_REQUIRED`; your
client surfaces a second-factor prompt and retries with a fresh MFA
token. See [the MFA section](#step-up-mfa) below.

There is **no API-key, no Bearer token, no OAuth flow**. Medical-device
threat models reject shared-secret auth; mTLS gives the operator
revocable, per-identity credentials anchored in their own CA.

### Scopes at a glance

| Scope | Bit | Read or write? |
|---|---:|---|
| `SCOPE_HEALTH` | `1<<0` | health probes only (no auth) |
| `SCOPE_DEVICE_STATUS` | `1<<1` | device status, attestation pubkey, OpenAPI/SDL discovery |
| `SCOPE_AUDIT_READ` | `1<<2` | HIPAA audit log |
| `SCOPE_METRICS_STREAM` | `1<<3` | streaming CPU + NPU utilisation |
| `SCOPE_LOGS_STREAM` | `1<<4` | streaming structured logs |
| `SCOPE_INFERENCE_STREAM` | `1<<5` | streaming inference results |
| `SCOPE_POLICY_WRITE` | `1<<6` | install signed NET-001 / SBX-001 manifests |
| `SCOPE_OTA_WRITE` | `1<<7` | UPD-001 stage / mark-pending / confirm |
| `SCOPE_DEVICE_ADMIN` | `1<<8` | FDE provision, attestation backend swap |

Encode the union of scopes you grant to a client into the SAN
extensions of the cert. The device parses the SAN at TLS handshake
time and binds the bitmask to the connection.

### Step-up MFA

Endpoints that mutate state (manifests, OTA, key export) additionally
require a recent MFA verification. The device tracks per-user
`last_used_counter` (see [`auth/step_up.rs`](../../src/kernel/auth/step_up.rs))
so a TOTP code can't be replayed inside the drift window.

The MFA flow:

1. Operator's client tries the privileged endpoint without an MFA header.
2. Device responds `STEP_UP_REQUIRED`.
3. Operator's client surfaces the TOTP prompt to the human user.
4. Client retries with `X-MFA-Code: <6-digit>` header.
5. Device verifies the code against the per-user secret (anchored in
   the keystore) and proceeds — or returns `STEP_UP_REQUIRED` again on
   replay/expired.

---

## Read-side endpoints (implemented in `mgmt_api.rs`, not yet served)

These handlers exist in the kernel route table, but nothing registers them
at boot yet (see above), so a device does not answer them today.

### `GET /api/v1/status`

Returns a `DeviceStatus` object.

```json
{
  "device_id": "DigiCyst/1.0",
  "kernel_version": "0.6.0",
  "uptime_secs": 12847,
  "ssh_host_key_fp": "",
  "ops_bundle_status": "installed",
  "attestation_pubkey_present": true
}
```

`ssh_host_key_fp` is currently empty because the SSH host-key
fingerprint is not yet exposed via the `SshdStatus` accessor. Tracked
as a follow-up; once landed it'll be a `SHA256:...` string.

### `GET /api/v1/audit?count=N`

Returns up to `N` (capped at 4096) recent audit-log entries. Each entry
carries no PHI — `data_hash` is a CRC32, never the raw payload.

```json
{
  "entries": [
    {
      "timestamp": 12839,
      "user_id": 0,
      "action": "CONFIG_CHANGE",
      "resource": "ops_bundle_load",
      "result": "SUCCESS",
      "data_hash": 1234567890
    }
  ]
}
```

### `GET /api/v1/attest/pubkey`

Returns the platform attestation public key (32-byte raw Ed25519, hex).
Use for offline verification of attestation quotes.

```json
{ "pubkey_hex": "5f3a8d…" }
```

### `GET /api/v1/openapi.yaml` / `GET /api/v1/schema.graphql`

The device serves its own spec + SDL. Useful for:

- MDM clients that bootstrap their schema at runtime.
- Verifying that a fielded device matches the spec your tooling targets
  (compare hashes; mismatch implies an unauthorised in-place
  modification).
- Variants — operators that ship customised devices can carry their own
  spec on the device.

### `POST /graphql`

Persisted-query envelope. See [Why persisted-query](#why-persisted-query)
below.

```bash
curl --cert admin.crt --key admin.key --cacert ca.crt \
     -H 'Content-Type: application/json' \
     -d '{"operationName":"DeviceStatus"}' \
     https://sensor-01.local/graphql
```

Operations the dispatcher implements (read-side):

| Operation | Returns |
|---|---|
| `DeviceStatus` | `DeviceStatus` |
| `AuditEntries(count)` | `[AuditEntry!]!` |
| `AttestationPubkey` | `String!` (hex) |
| `AttestationQuote(nonceHex)` | `AttestationQuote!` |

Mutation operations (`InstallNetPolicy`, `InstallSandboxManifest`,
`OtaStage`, `OtaMarkPending`, `OtaConfirm`) are catalogued in the SDL
but return `NOT_IMPLEMENTED` until the corresponding REST POST routes
land — see [Mutations: TODO](#mutations-todo).

---

## Why persisted-query

We expose a real GraphQL endpoint, but the kernel does **not** parse
arbitrary GraphQL queries. Instead we accept the standard GraphQL HTTP
envelope and dispatch by **operation name** — the
[Apollo Persisted Queries](https://www.apollographql.com/docs/apollo-server/performance/apq/)
pattern. The free-form `query`/`mutation` string in the envelope is
ignored.

Two reasons:

1. **Attack surface.** Hosting a full GraphQL parser in a no_std
   bare-metal kernel running in a medical device is a 2k+ LOC
   undertaking. Persisted queries shrink the parser to ~100 LOC because
   the kernel only matches a known operation name.
2. **Auditability.** Every executable operation is enumerated in
   [`schema.graphql`](schema.graphql) at build time. There's no way for
   a misbehaving client to construct a novel query that the device
   then runs — an auditor can cross-reference the schema against the
   kernel's dispatch table to prove only documented operations are
   reachable.

Tradeoff: clients can't send "give me arbitrary fields of any type"
queries. They have to use one of the catalogued operations. For
device-management workloads (which usually have a fixed set of "what
the platform can ask for"), this is the right default.

If you need a free-form query against richer device state, two options:

- File a request to add the operation to `schema.graphql` and the
  dispatcher in `mgmt_api.rs`.
- Use the REST endpoints for read-side, then aggregate client-side.

---

## Mutations: TODO

Mutation routes are **catalogued but not yet wired**:

- `POST /api/v1/manifests/net-policy` (NET-001 install)
- `POST /api/v1/manifests/sandbox` (SBX-001 install)
- `POST /api/v1/ota/stage` (UPD-001)
- `POST /api/v1/ota/mark-pending`
- `POST /api/v1/ota/confirm`
- `POST /api/v1/attest/quote`

The blocker is multipart/octet-stream body parsing in the HTTPS server.
The equivalent gRPC RPCs (attestation, FDE, policy install, OTA) are planned
too: `miot-provision fleet ...` has the client side, but the kernel registers
no handler for them yet (see [`proto/README.md`](proto/README.md) and
"Planned RPCs" in [`../MGMT_CHANNELS.md`](../MGMT_CHANNELS.md)). The gRPC
services served today are health, device status, audit entries and the
metrics, logs and NPU streams.

---

## Discovery

```bash
# Get the OpenAPI spec the device is serving.
curl --cert admin.crt --key admin.key --cacert ca.crt \
     https://sensor-01.local/api/v1/openapi.yaml > device.openapi.yaml

# Compare against the version your tooling targets.  Mismatches imply
# either an old kernel image or unauthorised modification.
sha256sum device.openapi.yaml docs/api/openapi.yaml
```

The same pattern works for `/api/v1/schema.graphql`.

---

## Health checks

The gRPC health endpoint at `/grpc.health.v1.Health/Check` is the
standard cross-platform liveness probe. It returns instantly without
auth and is suitable for fleet-orchestrator polling.

For a richer status you'd typically:

1. Hit `/grpc.health.v1.Health/Check` (no auth, fast) for liveness.
2. Hit `/api/v1/status` (mTLS) for readiness — uptime, kernel version,
   ops-bundle status.

---

## Audit trail

Every API call produces an `AUDIT_LOG` entry. The log is tamper-evident
(SHA-256 hash chain — see UCF LOG-003 in
[`READINESS_ASSESSMENT.md`](../compliance/READINESS_ASSESSMENT.md)).

A typical request emits two entries:

1. The TLS handshake / scope check (`AuthSuccess` / `AuthFailure`).
2. The endpoint handler (`DataRead`, `ConfigChange`, etc.) with the
   resource string and `data_hash` correlation key.

Pull recent entries via `GET /api/v1/audit?count=N`. For continuous
streaming, use the gRPC `/nexusai.Logs/StreamEntries` server-stream.

---

## How to render this for humans

- **Swagger UI** ([`index.html`](index.html)) — interactive HTML
  renderer. Open in a browser; it lets you fire authenticated requests
  against a live device.
- **ReDoc** ([`redoc.html`](redoc.html)) — read-only typeset rendering;
  preferred for compliance audits and printable hand-offs.
- **This README** — the narrative summary you're reading.

For MDM-platform-side integration, see
[`tools/compliance/mdm_sample_client.py`](../../tools/compliance/mdm_sample_client.py)
for working REST + GraphQL examples.

---

## How to render this for machines

| Artifact | Tool / use |
|---|---|
| [`openapi.yaml`](openapi.yaml) | most OpenAPI codegen tools (openapi-generator, swagger-codegen, oapi-codegen) |
| [`openapi.json`](openapi.json) | tools that prefer JSON (Stoplight Studio, some legacy validators) |
| [`schema.graphql`](schema.graphql) | GraphQL codegen (graphql-codegen, async-graphql) — schema-first |
| [`postman_collection.json`](postman_collection.json) | Postman / Insomnia / Bruno — drag and drop; tests run immediately |
| [`proto/`](proto/) | gRPC codegen (protoc, buf) for the gRPC channel |

Pick the artifact your platform's pipeline already speaks. `openapi.json` is generated from `openapi.yaml` by `python3 tools/docs/doc_truth.py --emit` and CI fails when they differ; `schema.graphql`, the Postman collection and `proto/` are hand-maintained, and `doc_truth.py --check` (checks `openapi` and `grpc-paths`) compares the spec and the gRPC docs with the kernel route tables.

---

## Where things live in the repo

| Path | Purpose |
|---|---|
| [`docs/api/`](.) | this directory — public API surface |
| [`src/kernel/mgmt_api.rs`](../../src/kernel/mgmt_api.rs) | kernel-side dispatcher (read-side complete; mutations TODO) |
| [`src/kernel/grpc.rs`](../../src/kernel/grpc.rs) | gRPC server (read-side services and streams live; mutation handlers TODO) |
| [`src/kernel/https.rs`](../../src/kernel/https.rs) | HTTPS server + mTLS termination |
| [`src/kernel/session.rs`](../../src/kernel/session.rs) | scope bitmask + connection-bound identity |
| [`tools/compliance/mdm_sample_client.py`](../../tools/compliance/mdm_sample_client.py) | working REST + GraphQL Python sample |
| [`tools/miot-provision/src/fleet.rs`](../../tools/miot-provision/src/fleet.rs) | day-to-day operator CLI driving the gRPC channel |

---

## Versioning

API version follows semver:

- The path prefix `/api/v1/` is the major version.
- Backward-compatible additions (new endpoints, new optional fields)
  bump the minor in `info.version` of the OpenAPI spec.
- Breaking changes get a new major (`/api/v2/`) and the old paths
  remain available for one full deprecation window.

The device serves the spec it actually implements, so a fielded fleet
running mixed kernel versions can be discovered and adapted to without
out-of-band notification.

---

## Compliance audit trail

For an audit, the artefacts to point at:

- [`openapi.yaml`](openapi.yaml) — formal API contract.
- [`schema.graphql`](schema.graphql) — formal GraphQL contract.
- [`../MGMT_CHANNELS.md`](../MGMT_CHANNELS.md) — channel + RBAC overview.
- [`src/kernel/mgmt_api.rs`](../../src/kernel/mgmt_api.rs) — implementation.
- The device's own AUDIT_LOG (HIPAA §164.312(b)) — every call recorded.
- The matching cert chain in your CA's logs — every operator action traceable.

Cross-reference the device's served `/api/v1/openapi.yaml` SHA-256
against the version archived alongside the release. Drift is detectable
and meaningful.
