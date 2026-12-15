#!/bin/bash
#
# One-command ops-bundle generator.
#
# Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4.
#
# Wraps the four-step v0.6 flow into a single command:
#   1. keygen  — net-policy + sandbox trust-anchor keypairs
#   2. sign    — net-policy manifest with allow-list hosts/CIDRs
#   3. assemble — build_ops_bundle.sh
#   4. report  — print next steps for flashing
#
# Default behaviour: reuse keys from .state/ops-keys/ across runs and
# auto-increment the manifest version (the kernel rejects replays).
# Pass --rotate-keys to force a new keypair (operators MUST persist
# the public key in their compliance evidence store; rotating keys
# means every fielded device needs to be re-flashed with the new
# trust anchor).
#
# Usage
# ─────
#
#   # Sensible defaults — allow-list a couple of LLM endpoints, build
#   # bundle into .state/ops-bundle, persist keys at .state/ops-keys.
#   bash tools/compliance/quick_ops_bundle.sh \
#       --signer-id digicyst.fleet.v1
#
#   # Custom allow-list
#   bash tools/compliance/quick_ops_bundle.sh \
#       --signer-id digicyst.fleet.v1 \
#       --hosts api.anthropic.com,api.openai.com,time.cloudflare.com \
#       --cidrs 10.0.0.0/8
#
#   # Override output / key locations
#   bash tools/compliance/quick_ops_bundle.sh \
#       --signer-id digicyst.fleet.v1 \
#       --keys-dir /secure/ops-keys \
#       --out      /secure/ops-bundles/sensor-01

set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  quick_ops_bundle.sh --signer-id <id> [options]

Required:
  --signer-id <string>      Identifier for the signing authority (e.g.
                            "org.example.fleet.v1").  Recorded in the
                            bundle's manifest.toml for audit-trail.

Optional:
  --hosts <csv>             Comma-separated allow-list hostnames.
                            Default: api.anthropic.com,api.openai.com
  --cidrs <csv>             Comma-separated IPv4 CIDR allow-list.
                            Default: empty.
  --keys-dir <dir>          Persisted keypair location.
                            Default: .state/ops-keys
  --out <dir>               Output bundle directory.
                            Default: .state/ops-bundle
  --bundle-version <n>      Override the auto-incremented version.
  --rotate-keys             Force regenerate the trust-anchor keypairs.
                            DANGER: invalidates every fielded device's
                            existing trust anchor.
  --quiet                   Suppress per-step status output.
  -h, --help                Show this help.

Output layout
─────────────
  <keys-dir>/np.priv             ed25519 net-policy signing key (mode 0600)
  <keys-dir>/np.pub              ed25519 net-policy verifying key (PEM)
  <keys-dir>/np.pub.raw          32-byte raw form (kernel ingests this)
  <keys-dir>/sb.priv             sandbox signing key
  <keys-dir>/sb.pub              sandbox verifying key (PEM)
  <keys-dir>/sb.pub.raw          32-byte raw form
  <keys-dir>/last-version        last-issued manifest version (auto-bumped)
  <out>/manifest.toml            bundle metadata
  <out>/keys/{net_policy,sandbox}.pub.raw
  <out>/manifests/net_policy.bin signed manifest

The keys-dir contents are sensitive — store on an offline workstation
or in an HSM.  Only the .pub.raw files travel to the device (via the
ops-bundle); private keys stay with the operator.
EOF
}

SIGNER_ID=""
HOSTS="api.anthropic.com,api.openai.com"
CIDRS=""
KEYS_DIR=".state/ops-keys"
OUT_DIR=".state/ops-bundle"
BUNDLE_VERSION=""
ROTATE_KEYS=0
QUIET=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --signer-id)        SIGNER_ID="$2"; shift 2 ;;
        --hosts)            HOSTS="$2"; shift 2 ;;
        --cidrs)            CIDRS="$2"; shift 2 ;;
        --keys-dir)         KEYS_DIR="$2"; shift 2 ;;
        --out)              OUT_DIR="$2"; shift 2 ;;
        --bundle-version)   BUNDLE_VERSION="$2"; shift 2 ;;
        --rotate-keys)      ROTATE_KEYS=1; shift ;;
        --quiet)            QUIET=1; shift ;;
        -h|--help)          usage; exit 0 ;;
        *) echo "quick_ops_bundle: unknown argument: $1" >&2; usage >&2; exit 1 ;;
    esac
done

if [[ -z "$SIGNER_ID" ]]; then
    echo "quick_ops_bundle: --signer-id is required" >&2
    usage >&2
    exit 1
fi

# Resolve repo root (script location → ../..).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
cd "$REPO_ROOT"

PY="${PYTHON:-python3}"
if [[ -x .venv/bin/python3 ]]; then
    PY=".venv/bin/python3"
fi

say() { [[ "$QUIET" -eq 1 ]] || echo "$@"; }

# ── 1. Trust-anchor keypairs ────────────────────────────────────────────────
mkdir -p "$KEYS_DIR"
chmod 700 "$KEYS_DIR" 2>/dev/null || true

generate_keypair_if_missing() {
    local label="$1"  # np or sb
    local priv="$KEYS_DIR/${label}.priv"
    local pub="$KEYS_DIR/${label}.pub"

    if [[ "$ROTATE_KEYS" -eq 1 || ! -f "$priv" ]]; then
        if [[ "$ROTATE_KEYS" -eq 1 && -f "$priv" ]]; then
            say "[$label] rotating keypair (old key archived to ${priv}.bak)"
            cp "$priv" "${priv}.bak"
            cp "$pub" "${pub}.bak" 2>/dev/null || true
        fi
        say "[$label] generating ed25519 keypair → $priv / $pub(.raw)"
        "$PY" tools/compliance/sign_net_policy_manifest.py keygen \
            --priv-out "$priv" --pub-out "$pub" >/dev/null
    else
        say "[$label] reusing existing keypair at $priv"
    fi
}

generate_keypair_if_missing "np"
generate_keypair_if_missing "sb"

# ── 2. Manifest version ─────────────────────────────────────────────────────
VERSION_FILE="$KEYS_DIR/last-version"

if [[ -z "$BUNDLE_VERSION" ]]; then
    if [[ -f "$VERSION_FILE" ]]; then
        BUNDLE_VERSION="$(($(cat "$VERSION_FILE") + 1))"
    else
        BUNDLE_VERSION=1
    fi
fi
say "[manifest] version = $BUNDLE_VERSION"

# ── 3. Sign the net-policy manifest ─────────────────────────────────────────
NP_MANIFEST="$KEYS_DIR/np_v${BUNDLE_VERSION}.bin"
sign_args=(
    sign
    --priv "$KEYS_DIR/np.priv"
    --version "$BUNDLE_VERSION"
    --hosts "$HOSTS"
    --out "$NP_MANIFEST"
)
if [[ -n "$CIDRS" ]]; then
    sign_args+=(--cidrs "$CIDRS")
fi
say "[manifest] signing $NP_MANIFEST (hosts=$HOSTS${CIDRS:+ cidrs=$CIDRS})"
"$PY" tools/compliance/sign_net_policy_manifest.py "${sign_args[@]}" >/dev/null

# ── 4. Assemble the ops-bundle ──────────────────────────────────────────────
say "[bundle] assembling at $OUT_DIR"
bash tools/compliance/build_ops_bundle.sh \
    --net-policy-pub "$KEYS_DIR/np.pub" \
    --sandbox-pub    "$KEYS_DIR/sb.pub" \
    --net-policy-manifest "$NP_MANIFEST" \
    --signer-id "$SIGNER_ID" \
    --bundle-version "$BUNDLE_VERSION" \
    --out "$OUT_DIR" >/dev/null

# Persist the issued version so subsequent runs auto-bump.
echo "$BUNDLE_VERSION" > "$VERSION_FILE"

# ── 5. Summary ──────────────────────────────────────────────────────────────
cat <<EOF
quick_ops_bundle: complete.

  signer_id        $SIGNER_ID
  manifest_version $BUNDLE_VERSION
  hosts            $HOSTS
${CIDRS:+  cidrs            $CIDRS
}  keys-dir         $KEYS_DIR
  bundle           $OUT_DIR

Next steps:
  1. Flash a board with this bundle:
       bash scripts/prepare_board_media.sh \\
           --board <board> --mount-point /Volumes/<name> \\
           --ops-bundle $OUT_DIR

     Or use the make wrapper:
       make ops-bundle-flash BOARD=<board> MOUNT=/Volumes/<name>

  2. Archive the bundle SHA-256 in your compliance evidence store:
       (cd $OUT_DIR && find . -type f | sort | xargs shasum -a 256)

  3. Keep $KEYS_DIR offline.  The .priv files are the operator's
     master key — losing them means re-flashing every device with
     a new trust anchor.

Audit:
  After the device boots with this bundle, hit
    GET /api/v1/audit?count=20
  and grep for resource = "ops_bundle_*" to confirm the trust anchors
  + first-boot manifest installed cleanly.
EOF
