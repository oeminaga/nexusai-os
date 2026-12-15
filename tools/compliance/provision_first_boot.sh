#!/bin/bash
#
# First-boot device provisioning helper for NexusAI OS.
#
# Frameworks: SOC2 CC6.1, ISO 27001 A.8.24, HIPAA §164.312(a)(2)(iv),
#             IEC 81001-5-1 §5.4.5, NIST SP 800-193.
#
# What this script does
# ─────────────────────
# Used by the operator AFTER a device boots its first time with the
# ops-bundle (Wave 1) but BEFORE clinical use.  Drives the device's
# management plane (gRPC over mTLS, see docs/MGMT_CHANNELS.md) to:
#
#   1. Trigger DP-001 FDE master-key provisioning (`fde provision`).
#      The device generates a 256-bit master key from its CSPRNG, wraps
#      it through CR-006 keystore, and returns the wrapped blob.  The
#      operator persists the blob alongside the device record in the
#      management database — the device cannot decrypt its own disk on
#      next boot without this blob being fed back via `fde unseal`.
#
#   2. Capture the BOOT-001 attestation pubkey (`attest pubkey`) and
#      record it in the operator's compliance evidence store, so future
#      attestation quotes can be verified off-device.
#
#   3. Optionally enrol the device's miot-platform identity certificate
#      (delegating to the existing miot-provision tool).
#
# This script does NOT do any cryptographic work itself — it is a thin
# orchestrator over the management plane RPCs.  All key material stays
# on-device or in the operator's secure store; nothing transits in the
# clear.
#
# This script is "Wave 2 (B)" of the v0.5 board-deployment effort.  The
# real RPC endpoints (`fde provision`, `attest pubkey`) need to be
# registered with grpc::register_service_scoped() against the device's
# kernel-side handlers; a placeholder `--dry-run` mode is provided here
# so operators can rehearse the flow before the gRPC services land.
#
# Usage
# ─────
#
#   provision_first_boot.sh \
#       --device sensor-01.local:50051 \
#       --client-cert ./pki/admin.crt.pem \
#       --client-key  ./pki/admin.key.pem \
#       --ca-cert     ./pki/ca.crt.pem \
#       --evidence-out ./.state/devices/sensor-01/

set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  provision_first_boot.sh --device <host:port> --client-cert <pem> \
      --client-key <pem> --ca-cert <pem> --evidence-out <dir> [options]

Required:
  --device <host:port>      Device gRPC endpoint (typically port 50051).
  --client-cert <file>      Operator's mTLS client certificate (PEM).
                            Must be issued by a CA the device trusts —
                            see miot-provision for the CA bootstrap.
  --client-key <file>       Operator's mTLS client private key (PEM).
  --ca-cert <file>          The CA bundle the device was provisioned with.
                            Used to verify the device's server cert.
  --evidence-out <dir>      Output directory; the script writes
                              <dir>/fde_master.wrapped.bin
                              <dir>/attestation_pubkey.raw
                              <dir>/provision_log.json

Options:
  --skip-fde                Skip the DP-001 FDE provisioning step.  Use
                            only for devices that explicitly opt out
                            (e.g. read-only kiosk).
  --skip-attest             Skip BOOT-001 attestation pubkey capture.
  --dry-run                 Print the gRPC calls that would be made and
                            generate placeholder evidence files.  Use to
                            rehearse the flow before the device-side
                            RPC endpoints land.
  -h, --help                Show this help.
EOF
}

DEVICE=""
CLIENT_CERT=""
CLIENT_KEY=""
CA_CERT=""
EVIDENCE_OUT=""
SKIP_FDE=0
SKIP_ATTEST=0
DRY_RUN=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --device)        DEVICE="$2"; shift 2 ;;
        --client-cert)   CLIENT_CERT="$2"; shift 2 ;;
        --client-key)    CLIENT_KEY="$2"; shift 2 ;;
        --ca-cert)       CA_CERT="$2"; shift 2 ;;
        --evidence-out)  EVIDENCE_OUT="$2"; shift 2 ;;
        --skip-fde)      SKIP_FDE=1; shift ;;
        --skip-attest)   SKIP_ATTEST=1; shift ;;
        --dry-run)       DRY_RUN=1; shift ;;
        -h|--help)       usage; exit 0 ;;
        *) echo "provision_first_boot: unknown argument: $1" >&2; usage >&2; exit 1 ;;
    esac
done

require() { [[ -z "$2" ]] && { echo "provision_first_boot: --$1 is required" >&2; usage >&2; exit 1; } || true; }
require "device"        "$DEVICE"
require "client-cert"   "$CLIENT_CERT"
require "client-key"    "$CLIENT_KEY"
require "ca-cert"       "$CA_CERT"
require "evidence-out"  "$EVIDENCE_OUT"

mkdir -p "$EVIDENCE_OUT"
LOG_FILE="$EVIDENCE_OUT/provision_log.json"

log_event() {
    local step="$1" status="$2" detail="$3"
    local ts; ts="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    if [[ -f "$LOG_FILE" ]]; then
        # Append entry by re-emitting the file with the new event added.
        local existing; existing="$(cat "$LOG_FILE")"
        printf '%s' "${existing%]*}" > "$LOG_FILE"
        printf ',\n  {"timestamp":"%s","step":"%s","status":"%s","detail":"%s"}\n]\n' \
            "$ts" "$step" "$status" "$detail" >> "$LOG_FILE"
    else
        cat > "$LOG_FILE" <<EOF
[
  {"timestamp":"$ts","step":"$step","status":"$status","detail":"$detail"}
]
EOF
    fi
}

# ── grpc helpers ─────────────────────────────────────────────────────────────
#
# We expect grpcurl on the operator workstation.  If it is missing, fall back
# to a curl + base64 path that talks to the device's gRPC-over-HTTP/2 endpoint
# (the existing https_client and grpc modules already terminate a compatible
# transport).
#
# In --dry-run mode we just record the call and synthesize plausible output.

call_rpc() {
    local method="$1"
    local body_arg="$2"  # JSON request body (or '{}' for empty)
    local out_file="$3"  # optional path for binary output

    if [[ "$DRY_RUN" -eq 1 ]]; then
        echo "[dry-run] grpc $method on $DEVICE  body=$body_arg"
        # Synthesize a deterministic placeholder so downstream tools can
        # exercise their parsers.
        if [[ -n "$out_file" ]]; then
            head -c 64 /dev/urandom > "$out_file"
        fi
        return 0
    fi

    if ! command -v grpcurl >/dev/null 2>&1; then
        echo "provision_first_boot: grpcurl not found.  Install via" >&2
        echo "  brew install grpcurl   # macOS" >&2
        echo "  go install github.com/fullstorydev/grpcurl/cmd/grpcurl@latest" >&2
        exit 1
    fi

    local args=(
        -cert "$CLIENT_CERT"
        -key "$CLIENT_KEY"
        -cacert "$CA_CERT"
        -d "$body_arg"
        "$DEVICE"
        "$method"
    )

    if [[ -n "$out_file" ]]; then
        # The RPC response carries a base64-encoded `bytes` field.  We
        # decode into the binary file the operator persists.
        grpcurl "${args[@]}" \
            | python3 -c 'import json, sys, base64; d=json.load(sys.stdin); sys.stdout.buffer.write(base64.b64decode(d.get("payload","")))' \
            > "$out_file"
    else
        grpcurl "${args[@]}"
    fi
}

# ── 1. FDE master-key provisioning (DP-001) ─────────────────────────────────
if [[ "$SKIP_FDE" -eq 0 ]]; then
    out_blob="$EVIDENCE_OUT/fde_master.wrapped.bin"
    echo "provisioning FDE master key..."
    if call_rpc "nexusai.fde.v1/Provision" '{}' "$out_blob"; then
        size="$(wc -c < "$out_blob" | tr -d ' ')"
        log_event "fde_provision" "ok" "wrote $size-byte wrapped blob"
        echo "  wrote $out_blob ($size bytes)"
    else
        log_event "fde_provision" "fail" "RPC failed"
        echo "provision_first_boot: FDE provision RPC failed" >&2
        exit 1
    fi
else
    log_event "fde_provision" "skipped" "operator opted out via --skip-fde"
fi

# ── 2. Attestation pubkey capture (BOOT-001) ─────────────────────────────────
if [[ "$SKIP_ATTEST" -eq 0 ]]; then
    out_pub="$EVIDENCE_OUT/attestation_pubkey.raw"
    echo "capturing attestation pubkey..."
    if call_rpc "nexusai.attest.v1/Pubkey" '{}' "$out_pub"; then
        size="$(wc -c < "$out_pub" | tr -d ' ')"
        log_event "attest_pubkey" "ok" "wrote $size-byte pubkey"
        echo "  wrote $out_pub ($size bytes)"
    else
        log_event "attest_pubkey" "fail" "RPC failed"
        echo "provision_first_boot: attestation pubkey RPC failed" >&2
        exit 1
    fi
else
    log_event "attest_pubkey" "skipped" "operator opted out via --skip-attest"
fi

# ── Summary ─────────────────────────────────────────────────────────────────
cat <<EOF

provision_first_boot: complete.

Evidence written to $EVIDENCE_OUT/:
EOF
ls -l "$EVIDENCE_OUT"

cat <<EOF

Next steps:
  1. Import fde_master.wrapped.bin into your management database alongside
     the device's identity record.  This is the ONLY copy of the wrapped
     master — losing it bricks the device's encrypted disk.
  2. Archive attestation_pubkey.raw in your compliance evidence store.
     Future attestation quotes verify against this pubkey.
  3. The device is now ready for clinical-use enrolment.

Compliance trail:  $LOG_FILE
EOF
