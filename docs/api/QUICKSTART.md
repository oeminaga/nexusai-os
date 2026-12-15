# NexusAI OS Management API — 5-minute quickstart

You're integrating an MDM platform with a NexusAI OS device. This is
the shortest path from zero to a successful authenticated call.

> **Status (2026-09-29): specified but not yet served.** `mgmt_api::init()` has no caller, so the REST and GraphQL calls below fail on every current image; use gRPC (port 50051) until the AUDIT workstream wires the routes.

## Prerequisites

- A provisioned NexusAI OS device with a known hostname or IP.
- The device's CA bundle (`ca.crt.pem`) — issued at manufacturing time
  via `tools/miot-provision`.
- The CA's private key (`ca.key.pem`) — needed to mint your operator
  client certificate.

If you don't have these yet, see
[`tools/miot-provision`](../../tools/miot-provision) for the bootstrap
flow.

## Step 1 — mint an operator client certificate

The device is mTLS-only. Issue a client cert off the device's CA:

```bash
# Make a private key for the operator workstation.
openssl genpkey -algorithm Ed25519 -out admin.key.pem

# Build a CSR.  The CN becomes the user_id binding on the device.
openssl req -new -key admin.key.pem -out admin.csr \
  -subj "/CN=fleet-controller-01/O=Hospital Ops"

# Sign with the CA, embedding the SAN extensions that encode the scope
# bitmask the device expects.  Example: SCOPE_DEVICE_STATUS |
# SCOPE_AUDIT_READ = bits 1 + 2 = 0x06.
cat > admin.ext <<'EOF'
extendedKeyUsage = clientAuth
subjectAltName = otherName:1.3.6.1.4.1.99999.1;UTF8:scope=0x06
EOF

openssl x509 -req -in admin.csr -CA ca.crt.pem -CAkey ca.key.pem \
  -CAcreateserial -out admin.crt.pem -days 365 \
  -extfile admin.ext -sha256
```

The OID `1.3.6.1.4.1.99999.1` is a placeholder — your CA may already
have a real OID assigned for scope binding. See
[`session.rs`](../../src/kernel/session.rs) for the binding parser.

## Step 2 — verify connectivity

```bash
# Liveness is served by gRPC on port 50051, not by the HTTPS port.
# From the device console (see README › gRPC Client Example):
grpc call <device-ip>:50051 /grpc.health.v1.Health/Check - /tmp/health.resp
```

If this fails: device is offline, hostname is wrong, or the device's
server cert isn't anchored in `ca.crt.pem`.

## Step 3 — first authenticated call

```bash
curl --cert admin.crt.pem --key admin.key.pem --cacert ca.crt.pem \
     https://sensor-01.local:8443/api/v1/status | jq .
```

Expected response:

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

If you get `403 Forbidden`: your scope bitmask doesn't include
`SCOPE_DEVICE_STATUS`. Re-mint the cert with the correct SAN.

If you get `503 Service Unavailable`: the kernel is running but
`mgmt_api::init()` was not called. Check the boot log; routes are
registered after `https::init()` returns.

## Step 4 — pull the OpenAPI spec from the device itself

```bash
curl --cert admin.crt.pem --key admin.key.pem --cacert ca.crt.pem \
     https://sensor-01.local:8443/api/v1/openapi.yaml > device.openapi.yaml

sha256sum device.openapi.yaml
```

Archive the SHA-256 alongside your kernel image release. Future
audits compare against this hash to detect unauthorised in-place
modification of the API surface.

## Step 5 — generate your MDM client

Pick whichever toolchain you already use:

```bash
# OpenAPI Generator (covers most languages — Python, Go, Java, TS, …).
openapi-generator-cli generate \
  -i device.openapi.yaml \
  -g python \
  -o ./mdm-client-python

# GraphQL codegen — if you prefer the GraphQL channel.
graphql-codegen --config codegen.yaml  # references docs/api/schema.graphql
```

For a working reference implementation in Python without codegen, see
[`tools/compliance/mdm_sample_client.py`](../../tools/compliance/mdm_sample_client.py).

## Step 6 — try a GraphQL persisted query

```bash
curl --cert admin.crt.pem --key admin.key.pem --cacert ca.crt.pem \
     -H 'Content-Type: application/json' \
     -d '{"operationName":"DeviceStatus"}' \
     https://sensor-01.local:8443/graphql | jq .
```

The kernel ignores the `query` string in the envelope — only
`operationName` matters. See [`schema.graphql`](schema.graphql) for the
catalogue of supported operations.

## Step 7 — explore interactively

Open [`index.html`](index.html) in a browser (Swagger UI) or
[`redoc.html`](redoc.html) (ReDoc). Both load the local
`openapi.yaml` so you can browse the full surface, including endpoints
that are catalogued but not yet wired.

For a hosted experience that points at a live device, run:

```bash
python3 tools/compliance/serve_api_docs.py --device sensor-01.local:8443 \
    --client-cert admin.crt.pem --client-key admin.key.pem \
    --ca-cert ca.crt.pem --port 8080
```

Then open <http://localhost:8080/>. The local server proxies the device
spec into Swagger UI's "Try it out" feature so you can fire requests
from your browser against the device.

## Step 8 — wire it into your MDM platform

Recommended pattern:

1. **Liveness:** poll `/grpc.health.v1.Health/Check` per-device every 30s.
2. **Status:** `GET /api/v1/status` per-device every 5min for inventory.
3. **Audit:** `GET /api/v1/audit?count=N` on-demand into your SIEM.
4. **Mutations:** neither channel serves them yet. The REST handlers and
   the matching gRPC handlers are both TODO
   ([README.md "Mutations: TODO"](README.md#mutations-todo)).

For a complete reference flow including FDE provisioning + attestation
capture, run:

```bash
bash tools/compliance/provision_first_boot.sh \
    --device sensor-01.local:8443 \
    --client-cert admin.crt.pem --client-key admin.key.pem \
    --ca-cert ca.crt.pem \
    --evidence-out ./.state/devices/sensor-01
```

## Common errors

| Symptom | Likely cause |
|---|---|
| `SSL: CERTIFICATE_VERIFY_FAILED` | `--cacert` doesn't include the device's CA |
| `SSL: certificate verify failed: certificate signature failure` | Wrong CA chain on device side; reprovision |
| `403 Forbidden` | Client cert SAN scope doesn't cover the endpoint |
| `STEP_UP_REQUIRED` | Privileged endpoint; supply `X-MFA-Code` header |
| `503 Service Unavailable` | Kernel up but HTTPS server not initialised; check boot log |
| `Connection refused` | Device down, port wrong, or HTTPS server stopped |
| `404 Not Found` on a mutation path | Mutation handlers TODO (REST and gRPC) |
| `503` from `/graphql` with `NOT_IMPLEMENTED` | Mutation operation not yet wired; see README |

## Troubleshooting checklist

1. Can you `tcp_connect` to the device's HTTPS port? `nc -vz hostname 8443`.
2. Does `curl --cacert` (no client cert) see a server-cert error?
   That's CA-chain misconfiguration, not auth.
3. Does `curl --cert/--key/--cacert` to `/grpc.health.v1.Health/Check`
   work? If yes, transport is fine — the issue is scope/auth.
4. Pull `/api/v1/openapi.yaml` and confirm the endpoint you expect to
   call is in the spec the device is actually serving (not just the
   one in your repo).
5. Check the device's audit log via `/api/v1/audit?count=20` — the
   denied call should appear with `result: DENIED`.

## Where to go next

- [`README.md`](README.md) — narrative reference + auth model deep-dive.
- [`../MGMT_CHANNELS.md`](../MGMT_CHANNELS.md) — when to pick which channel.
- [`schema.graphql`](schema.graphql) — GraphQL operation catalogue.
- [`postman_collection.json`](postman_collection.json) — drag into Postman.
- [`proto/`](proto/) — gRPC `.proto` files for the gRPC channel.
