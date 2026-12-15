# Management channels

**Frameworks:** SOC2 CC6.1 + CC6.6 + CC6.7, ISO 27001 A.5.16 + A.5.18 + A.8.5,
HIPAA §164.308(a)(3) + §164.312(d), IEC 81001-5-1 §5.4.1 + §5.5.6,
FDA premarket §VI.B + §VI.D.

**Audience:** operators integrating an external medical-device-management
platform (the "miot platform" or any equivalent MDM) with NexusAI OS
devices.

**One-line summary:** every management interaction goes through one of
**three channels**, each authenticated, audit-logged, and RBAC-scoped.
Pick a channel by intent (interactive vs. programmatic vs. fleet-event)
rather than by what is "easiest" to wire — all three share the same
identity primitives so an external MDM can drive any combination.

---

## At-a-glance

| Channel | Module | Auth | RBAC scope | When to use |
|---|---|---|---|---|
| SSH | `src/kernel/sshd.rs` | host key + public key (per the SSH policy) or per-user password (HMAC-PBKDF2) | `Permission::AdminCli` | interactive ops; one-off commands; on-call debugging |
| gRPC over mTLS | `src/kernel/grpc.rs` | client cert (X.509 → trusted CA chain) + RBAC scope bitmask | per-RPC scope (see "Live RPCs") | programmatic platform integration; the miot platform's primary path |
| **REST + GraphQL** | **`src/kernel/mgmt_api.rs`** | **client cert + scope bitmask (same as gRPC)** | **per-route / per-operation scope** | **typed-API MDM integration; OpenAPI-driven client codegen; GraphQL graph queries** — **specified, not served**: `mgmt_api::init()` has no caller yet (AUDIT workstream) |
| miot platform | `src/kernel/miot.rs` | device cert provisioned by `tools/miot-provision` | platform-managed | fleet telemetry + event-driven flows |

The three channels are **not redundant** — they target different
operational modes. Use SSH for human ops, gRPC for an MDM's automated
control plane, and the miot client for device-initiated event reporting.

---

## SSH (`src/kernel/sshd.rs`)

**What it is:** a minimal SSH server that accepts a single privileged
session for live ops. The transport is the vendored `sunset` crate
(`third_party/sunset`). By default the key exchange is the post-quantum
hybrid `mlkem768x25519-sha256` and host and user keys are `ssh-mldsa-65`;
classical Ed25519 is accepted only in a `NEXUSAI_ALLOW_CLASSICAL=1` build
("Security considerations" in `AGENTS.md`; `make test-sshd-pqc`).

**Authentication:**

- **Host key** generated on first boot, persisted via `keystore::wrap`
  (CR-006). The fingerprint is exposed via the gRPC `DeviceInfo/GetStatus`
  RPC so platforms can pin it.
- **User auth** is by public key against the configured SSH policy (a
  trusted key in strict mode, or the authorized list), or by password
  (`sshd::set_password`, a PBKDF2-HMAC-SHA256 hash) when the policy does
  not require a key.

**RBAC:** every authenticated SSH session runs under
`Permission::AdminCli`. The CLI commands the operator can run are gated
by RBAC + the **step-up MFA** check (`auth::step_up::requires_mfa`)
for high-privilege actions (key export, RBAC mutation, OTA install,
device shutdown, audit purge).

**Auth throttle:** failed attempts are tracked in
`sshd::list_auth_throttle` and rate-limited to defeat password
spraying.

**Audit:** every login attempt + every CLI command produces an
`AUDIT_LOG` entry with the user_id and the command CRC32.

**When NOT to use:** programmatic platform integration. SSH's
single-session model + interactive prompt make automation brittle.
Use gRPC instead.

---

## gRPC over mTLS (`src/kernel/grpc.rs`)

**What it is:** an HTTP/2 + gRPC server that accepts mTLS-authenticated
RPC calls. The primary surface for an external management platform.

**Authentication:**

- **Server cert** issued during device provisioning (`miot-provision
  device create` produces it). The matching CA cert sits in the device's
  trusted-CA store.
- **Client cert** issued by the operator's CA. Every connecting client
  must present a cert chain that terminates at a CA the device trusts.
- **Identity binding:** the client cert's CN is mapped to a user_id at
  TLS-handshake time (see `session::SCOPE_*` for the scope bitmask).

**RBAC:** each RPC declares a required scope. Without a matching scope
in the client cert's binding, the call is rejected at the dispatch
layer — before the handler runs.

**Audit:** every RPC invocation produces an `AUDIT_LOG` entry recording
user_id, RPC path, result, and the request CRC32 (never the request
body).

### Live RPCs

| RPC path | Scope | Auth | Purpose |
|---|---|---|---|
| `/grpc.health.v1.Health/Check` | (open) | none | gRPC health check (liveness probe) |
| `/nexusai.device.v1.DeviceInfo/GetStatus` | `SCOPE_DEVICE_STATUS` | mTLS | uptime, kernel version, SSH host-key fingerprint, ops-bundle status |
| `/nexusai.audit.v1.AuditLog/GetEntries` | `SCOPE_AUDIT_READ` | mTLS | retrieve audit log entries (HIPAA §164.312(b)) |
| `/nexusai.Metrics/StreamUtilization` | `SCOPE_METRICS_STREAM` | mTLS | server-streaming CPU + NPU utilisation snapshots |
| `/nexusai.Logs/StreamEntries` | `SCOPE_LOGS_STREAM` | mTLS | server-streaming structured log entries |
| `/nexusai.NPU/StreamResults` | `SCOPE_INFERENCE_STREAM` | mTLS | bidirectional inference streaming |

### Planned RPCs (Wave 5 fleet CLI prerequisites)

The following RPC paths are referenced by `tools/compliance/provision_first_boot.sh`
and `tools/miot-provision fleet ...` (Wave 5). They need handlers
registered via `grpc::register_service_scoped()` before the operator-
side CLI tools become non-stub:

| RPC path | Scope | Purpose |
|---|---|---|
| `/nexusai.attest.v1/Pubkey` | `SCOPE_ATTEST_READ` | return platform attestation pubkey (BOOT-001) |
| `/nexusai.attest.v1/Quote` | `SCOPE_ATTEST_READ` | return signed PCR quote with caller-supplied nonce |
| `/nexusai.fde.v1/Provision` | `SCOPE_DEVICE_ADMIN` | first-boot generate + return wrapped FDE master (DP-001) |
| `/nexusai.fde.v1/Unseal` | `SCOPE_DEVICE_ADMIN` | unseal at boot time given operator-stored wrapped blob |
| `/nexusai.policy.v1/InstallNetManifest` | `SCOPE_POLICY_WRITE` | push signed net-policy manifest (NET-001) |
| `/nexusai.policy.v1/InstallSandboxManifest` | `SCOPE_POLICY_WRITE` | push signed sandbox manifest (SBX-001) |
| `/nexusai.ota.v1/Stage` | `SCOPE_OTA_WRITE` | stage a signed kernel artefact into the inactive slot (UPD-001) |
| `/nexusai.ota.v1/MarkPendingBoot` | `SCOPE_OTA_WRITE` | mark the staged slot pending in the boot-control block (the v0.5 `boot-active.txt` design was never implemented; see `docs/deployment/AB_PARTITION_LAYOUT.md`) |
| `/nexusai.ota.v1/Confirm` | `SCOPE_OTA_WRITE` | confirm boot success (or rollback) |
| `/nexusai.audit.v1/StreamEntries` | `SCOPE_AUDIT_READ` | server-streaming audit-log tail |

**Registration:** add the handler in the `init()` flow of each kernel
module (e.g. `attestation::register_grpc_handlers()`) and call from
the kernel boot path. Handlers should follow the existing
`device_status_handler` / `audit_log_handler` pattern in `grpc.rs`.

---

## REST + GraphQL (`src/kernel/mgmt_api.rs`) — added in v0.6

**What it is:** an HTTPS surface served on the existing
[`https`](../src/kernel/https.rs) server with **two** front doors over
the same auth model:

- **REST** at `/api/v1/*` — typed endpoints, fully documented by
  [`docs/api/openapi.yaml`](api/openapi.yaml).  This is the natural
  integration path for any MDM platform whose tooling speaks
  OpenAPI / Swagger / generated clients (most do).
- **GraphQL** at `/graphql` — persisted-query envelope.  Schema in
  [`docs/api/schema.graphql`](api/schema.graphql).  Clients send
  `{"operationName": "...", "variables": {...}}`; the kernel dispatches
  by operation name and returns the typed response shape declared in
  the SDL.  Free-form `query`/`mutation` strings are ignored — the
  device does not host an arbitrary-query GraphQL parser.

**Authentication:** identical to the gRPC channel — the same client
cert + scope-bitmask binding works for HTTPS too, so an MDM that already
provisions a gRPC client cert needs no additional credentials.

**Discovery:** the OpenAPI spec and GraphQL SDL are both served by
the device itself (`/api/v1/openapi.yaml` and `/api/v1/schema.graphql`)
so an MDM can bootstrap its client at runtime without bundling files.

**RBAC:** every endpoint declares a required scope bitmask
(`SCOPE_DEVICE_STATUS`, `SCOPE_AUDIT_READ`, `SCOPE_POLICY_WRITE`,
`SCOPE_OTA_WRITE`, `SCOPE_DEVICE_ADMIN` — the latter three added in v0.6).
A request whose mTLS-bound scopes don't cover the endpoint's
requirement is rejected at dispatch time before any handler runs.

**Live endpoints (v0.6):**

| Method | Path | Scope | Purpose |
|---|---|---|---|
| GET | `/api/v1/openapi.yaml` | `SCOPE_DEVICE_STATUS` | Serve the OpenAPI spec |
| GET | `/api/v1/schema.graphql` | `SCOPE_DEVICE_STATUS` | Serve the GraphQL SDL |
| GET | `/api/v1/status` | `SCOPE_DEVICE_STATUS` | Device status (uptime, kernel, ops-bundle) |
| GET | `/api/v1/audit?count=N` | `SCOPE_AUDIT_READ` | Recent audit entries |
| GET | `/api/v1/attest/pubkey` | `SCOPE_DEVICE_STATUS` | Attestation pubkey (hex) |
| POST | `/graphql` | per-operation | Persisted-query GraphQL |

**Catalogued but TODO** (require multipart/octet-stream body handling
on the HTTPS server side; tracked as a follow-up — the equivalent gRPC
RPCs can be exercised today via `miot-provision fleet ...`):

- `POST /api/v1/manifests/net-policy` (NET-001 install)
- `POST /api/v1/manifests/sandbox` (SBX-001 install)
- `POST /api/v1/attest/quote` (signed quote with caller nonce — partially live via `/graphql`)
- `POST /api/v1/ota/{stage,mark-pending,confirm}` (UPD-001)

**GraphQL operation catalogue:** see the SDL.  v0.6 ships the
read-side queries (`DeviceStatus`, `AuditEntries`, `AttestationPubkey`,
`AttestationQuote`); mutation operations are documented in the SDL but
return `NOT_IMPLEMENTED` until the corresponding REST POST routes land.

**When to use REST:** your MDM platform has codegen tooling for
OpenAPI clients (most do), or your team prefers fixed URL paths +
HTTP verbs.  REST is also the easier integration path if the MDM
already speaks Swagger UI / Postman / similar.

**When to use GraphQL:** you want a typed query language with
graph-shaped results, your MDM batches multiple field reads in one
network round-trip, or your team standardised on GraphQL across other
device-management surfaces.

**Sample client:** [`tools/compliance/mdm_sample_client.py`](../tools/compliance/mdm_sample_client.py)
demonstrates both paths with the same mTLS cert.

**Human-readable docs:**
- [`docs/api/README.md`](api/README.md) — narrative reference + auth deep-dive.
- [`docs/api/QUICKSTART.md`](api/QUICKSTART.md) — 5-minute MDM developer onboarding.
- [`docs/api/index.html`](api/index.html) — Swagger UI (interactive "Try it out").
- [`docs/api/redoc.html`](api/redoc.html) — ReDoc renderer (printable / audit-friendly).
- [`tools/compliance/serve_api_docs.py`](../tools/compliance/serve_api_docs.py) — local
  doc server that can also proxy authenticated requests to a live device.

**Machine-readable artefacts:**
- [`docs/api/openapi.yaml`](api/openapi.yaml) / [`openapi.json`](api/openapi.json) — OpenAPI 3.1.
- [`docs/api/schema.graphql`](api/schema.graphql) — GraphQL SDL.
- [`docs/api/postman_collection.json`](api/postman_collection.json) — drop-in Postman/Insomnia/Bruno collection.
- [`docs/api/proto/`](api/proto/) — gRPC `.proto` files (9 services).

---

## miot platform (`src/kernel/miot.rs`)

**What it is:** an outbound client that connects the device to the
operator's miot fleet platform, intended for telemetry, event reporting,
and platform-initiated configuration pushes (the miot platform sends
the device a payload; the device acts on it).

**Current state (2026-10-10):** only the device-certificate half runs.
`init_cert_from_fs` loads the provisioned cert at boot; the channel
poller (`MiotChannel::poll_once`) and the cert-update packet handling
are present but never invoked, so certificates do not rotate in the
field and nothing below is implemented yet.

**Authentication:** device-side X.509 client cert provisioned by
`tools/miot-provision`. The CA bundle is shipped with the device's
manufacturing image.

**Provisioning:** see `tools/miot-provision` — produces per-device
identity blobs, certificates, and YAML manifests embedded into images
at manufacturing time. The `register` feature additionally registers
the device with the miot platform's `/devices` endpoint.

**Intended use cases (not implemented):**

- Heartbeat / liveness reporting.
- Telemetry (utilisation, model performance, audit-log digests).
- Event reporting (RBAC denials, network policy denies, anomaly log
  entries).
- Receiving platform-pushed config changes (e.g. updated allow-list
  manifest published via the platform — the device pulls and installs
  it).

**When to use:** anything that should follow the device's existing
fleet-management lifecycle. The miot client is the natural integration
point because device identity + cert rotation + platform-side ACLs are
already handled.

---

## Identity model — how all three share the same primitives

Every channel resolves a connecting principal to a `user_id` (1-127)
and a scope bitmask. From there, RBAC + step-up MFA + audit emission
are channel-agnostic:

```
SSH login          ──┐
gRPC mTLS handshake──┼─→ user_id + scope bitmask ──→ RBAC check ──→ step-up MFA (if requires_mfa) ──→ AUDIT_LOG
miot client conn   ──┘
```

This means an external MDM platform's audit pipeline can correlate a
single `user_id` across all three channels without bridging different
identity stores.

---

## RBAC + step-up MFA cheat sheet

| Action | RBAC | Step-up MFA |
|---|---|---|
| Read device status | `SCOPE_DEVICE_STATUS` | no |
| Read audit log | `SCOPE_AUDIT_READ` | no |
| Stream metrics | `SCOPE_METRICS_STREAM` | no |
| Push net-policy manifest | `SCOPE_POLICY_WRITE` | yes |
| Push sandbox manifest | `SCOPE_POLICY_WRITE` | yes |
| Provision FDE master | `SCOPE_DEVICE_ADMIN` | yes |
| Unseal FDE master | `SCOPE_DEVICE_ADMIN` | yes |
| Stage OTA | `SCOPE_OTA_WRITE` | yes |
| Mark pending boot | `SCOPE_OTA_WRITE` | yes |
| Trigger rollback | `SCOPE_OTA_WRITE` | yes |
| Audit-log purge | (denied) | (denied) |
| Export key material | `SCOPE_KEY_EXPORT` | yes |

The "yes" rows are the high-privilege operations enumerated in
`auth::step_up::requires_mfa()`. The platform's CLI / SDK must surface
the second-factor prompt when it sees a `STEP_UP_REQUIRED` response
code.

---

## Integration recipe for an external MDM

```
1. Provision the device's CA + per-device server cert via
   `miot-provision device create` at manufacturing time.

2. On the operator workstation, generate a client cert chain off the
   same CA for the platform's automated identity ("fleet-controller").
   Encode the platform's required scopes in the client cert's SAN
   extensions per session.rs's binding rules.

3. Use `grpcurl` (or your SDK of choice) with mTLS to call the RPCs
   listed above.  Live RPCs work today; planned RPCs need the
   handlers registered (Wave 5 follow-up).

4. For events the device should push to your platform (heartbeat,
   audit events, denied egress), wire the miot client to your fleet
   endpoint via the YAML manifest at provisioning time.

5. For human ops (debugging, one-off resets), use SSH with an
   authorized public key (or the per-user password set via
   `sshd::set_password` when the policy allows it).

6. Audit-log every action your platform takes through the AuditLog
   gRPC stream so the platform-side audit trail and the device-side
   audit trail can be cross-referenced.
```

---

## Implementation status (v0.5; SSH and gRPC rows re-checked against the code 2026-12-13)

Not covered by this page: signed management profiles (`nxmdm 1`, a signed
text file applied on the device without a server or network check-in), see
`docs/development/mdm.md`.

| Channel | Status |
|---|---|
| SSH server | live (auth, throttle, RBAC integration) |
| gRPC server + mTLS + scope-bitmask RBAC | live (the 6 RPCs in the table above, health check included) |
| miot platform client | **partial** — device-cert loading only (`miot::init_cert_from_fs` at boot); `MiotChannel::poll_once` / cert-update packets have no caller, and no heartbeat or telemetry code exists (gap review 2026-10-10, N8). `miot-provision` covers host-side provisioning. |
| Planned gRPC RPCs (attest / fde / policy install / ota stage) | **handlers TODO** — Wave 5 of the deployment effort |
| Pubkey-based SSH auth | live (ML-DSA-65 by default; QEMU-tested with a host OpenSSH client, `make test-sshd-pqc`) |
| Per-RPC step-up MFA enforcement at dispatch layer | TODO (currently RBAC-only; step-up is plumbed but not yet inserted into the gRPC dispatch path) |

Operator-facing CLI (`miot-provision fleet ...` subcommands) lands
alongside the planned RPCs in Wave 5.
