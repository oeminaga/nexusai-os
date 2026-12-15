# gRPC `.proto` files

Schema-first definitions of the gRPC services exposed by NexusAI OS.
Use these for client codegen via `protoc`, [`buf`](https://buf.build),
or `grpcio-tools`.

These map 1:1 to the services registered in
[`src/kernel/grpc.rs`](../../../src/kernel/grpc.rs)
(`register_service_scoped` calls).  When the kernel adds a service
that's not in this directory, the canonical reference is the live
`/api/v1/openapi.yaml` and `mgmt_api.rs`'s registration table.

## Files

| File | Service | Status |
|---|---|---|
| `nexusai_device_v1.proto` | DeviceInfo (`/GetStatus`) | live |
| `nexusai_audit_v1.proto` | AuditLog (`/GetEntries`) | live |
| `nexusai_metrics.proto` | Metrics streaming (`/StreamUtilization`) | live |
| `nexusai_logs.proto` | Logs streaming (`/StreamEntries`) | live |
| `nexusai_npu.proto` | NPU bidi inference (`/StreamResults`) | live |
| `nexusai_attest_v1.proto` | Attestation (`/Pubkey`, `/Quote`) | handler TODO |
| `nexusai_fde_v1.proto` | FDE (`/Provision`, `/Unseal`) | handler TODO |
| `nexusai_policy_v1.proto` | Policy install (`InstallNetManifest`, `InstallSandboxManifest`) | handler TODO |
| `nexusai_ota_v1.proto` | OTA (`/Stage`, `/MarkPendingBoot`, `/Confirm`) | handler TODO |

## Codegen

```bash
# Python
python3 -m grpc_tools.protoc -I docs/api/proto \
    --python_out=./client \
    --grpc_python_out=./client \
    docs/api/proto/*.proto

# Go
protoc -I docs/api/proto \
    --go_out=./client --go_opt=paths=source_relative \
    --go-grpc_out=./client --go-grpc_opt=paths=source_relative \
    docs/api/proto/*.proto

# TypeScript (via ts-proto)
protoc -I docs/api/proto \
    --plugin=./node_modules/.bin/protoc-gen-ts_proto \
    --ts_proto_out=./client \
    docs/api/proto/*.proto

# Buf (recommended modern toolchain)
buf generate
```

## Auth model

Every gRPC RPC requires the same mTLS + scope-bitmask binding
documented in [`../../MGMT_CHANNELS.md`](../../MGMT_CHANNELS.md).  The
required scope per RPC is documented inline in each `.proto` file's
service comment.

The standard gRPC `health` service is also registered at
`/grpc.health.v1.Health/Check` for liveness probes (no auth).
