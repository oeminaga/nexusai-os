#!/bin/bash
#
# Build a NexusAI compliance ops-bundle directory ready to feed into
#   `scripts/package_boot_media.sh --ops-bundle <dir>`.
#
# Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4.
#
# Layout produced (matches src/kernel/ops_bundle.rs):
#
#   <out>/manifest.toml              - bundle metadata (version, signer ID, build date)
#   <out>/keys/net_policy.pub.raw    - 32-byte ed25519 trust anchor (NET-001)
#   <out>/keys/sandbox.pub.raw       - 32-byte ed25519 trust anchor (SBX-001)
#   <out>/manifests/net_policy.bin   - first signed allow-list manifest (optional)
#   <out>/manifests/sandbox/         - per-script signed sandbox manifests (optional)
#
# All trust anchors are mandatory; manifests are optional (a partial bundle
# is fine — controls without a manifest stay default-deny).
#
# Usage:
#   build_ops_bundle.sh \
#       --net-policy-pub  ./pki/net_policy.pub \
#       --sandbox-pub     ./pki/sandbox.pub \
#       [--net-policy-manifest ./manifests/net_policy_v1.bin] \
#       [--sandbox-manifest ./manifests/default.bin] \
#       --signer-id 'org.example.fleet.signer.v1' \
#       --bundle-version 1 \
#       --out  ./.state/ops-bundle

set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  build_ops_bundle.sh --net-policy-pub <file> --sandbox-pub <file> \
      --signer-id <id> --bundle-version <n> --out <dir> \
      [--net-policy-manifest <file>] [--sandbox-manifest <file>]

Required:
  --net-policy-pub <file>           Path to the net-policy ed25519 public key.
                                    Accepted formats: PEM, or raw 32 bytes (.raw).
  --sandbox-pub <file>              Path to the sandbox ed25519 public key.
  --signer-id <string>              Free-form identifier for the signing
                                    authority (e.g. "org.example.fleet.v1").
  --bundle-version <n>              Bundle metadata version (advisory only —
                                    the kernel does not enforce, this is for
                                    operator audit trails).
  --out <dir>                       Output bundle directory (created if absent;
                                    contents are NOT cleaned, so re-runs replace
                                    only the files listed here).

Optional:
  --net-policy-manifest <file>      Pre-signed net-policy manifest blob (built
                                    by tools/compliance/sign_net_policy_manifest.py
                                    or equivalent).
  --sandbox-manifest <file>         Pre-signed sandbox manifest blob.
  -h, --help                        Show this help.

Trust-anchor expectations:
  Public keys must be ed25519, in either:
   - PEM (-----BEGIN PUBLIC KEY----- ...) — the script extracts the 32 raw
     bytes via `openssl pkey -pubout -outform DER` and trims the SubjectPublicKeyInfo
     prefix.
   - Raw 32-byte form (filename usually ends in .raw).
  The kernel-side reader (src/kernel/ops_bundle.rs) accepts ONLY the raw form,
  which this script is responsible for producing.

Manifest expectations:
  Net-policy manifest format:  see src/kernel/net_policy/manifest.rs
                               and tools/compliance/sign_net_policy_manifest.py
  Sandbox  manifest format:    see src/kernel/sandbox/manifest.rs (NSMF magic)

EOF
}

NET_POLICY_PUB=""
SANDBOX_PUB=""
NET_POLICY_MANIFEST=""
SANDBOX_MANIFEST=""
SIGNER_ID=""
BUNDLE_VERSION=""
OUT_DIR=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --net-policy-pub)        NET_POLICY_PUB="$2"; shift 2 ;;
        --sandbox-pub)           SANDBOX_PUB="$2"; shift 2 ;;
        --net-policy-manifest)   NET_POLICY_MANIFEST="$2"; shift 2 ;;
        --sandbox-manifest)      SANDBOX_MANIFEST="$2"; shift 2 ;;
        --signer-id)             SIGNER_ID="$2"; shift 2 ;;
        --bundle-version)        BUNDLE_VERSION="$2"; shift 2 ;;
        --out)                   OUT_DIR="$2"; shift 2 ;;
        -h|--help)               usage; exit 0 ;;
        *) echo "build_ops_bundle: unknown argument: $1" >&2; usage >&2; exit 1 ;;
    esac
done

require() {
    local var_value="$1" var_name="$2"
    if [[ -z "$var_value" ]]; then
        echo "build_ops_bundle: --$var_name is required" >&2
        usage >&2
        exit 1
    fi
}

require "$NET_POLICY_PUB"  "net-policy-pub"
require "$SANDBOX_PUB"     "sandbox-pub"
require "$SIGNER_ID"       "signer-id"
require "$BUNDLE_VERSION"  "bundle-version"
require "$OUT_DIR"         "out"

# ── Convert PEM → raw 32 bytes if needed ─────────────────────────────────────
extract_raw_pubkey() {
    local input="$1" output="$2"
    if [[ ! -f "$input" ]]; then
        echo "build_ops_bundle: pubkey file not found: $input" >&2
        exit 1
    fi
    local size
    size="$(wc -c < "$input" | tr -d ' ')"
    if [[ "$size" == "32" ]]; then
        cp "$input" "$output"
        return
    fi
    # Try PEM extraction.  Ed25519 SubjectPublicKeyInfo has a 12-byte
    # ASN.1 header followed by the 32 raw key bytes.  `openssl pkey -outform
    # DER -pubout` produces exactly that 44-byte sequence.
    if command -v openssl >/dev/null 2>&1; then
        local der
        der="$(mktemp)"
        if openssl pkey -in "$input" -pubin -outform DER -out "$der" 2>/dev/null; then
            local der_size
            der_size="$(wc -c < "$der" | tr -d ' ')"
            if [[ "$der_size" == "44" ]]; then
                tail -c 32 "$der" > "$output"
                rm -f "$der"
                return
            fi
            rm -f "$der"
        fi
    fi
    echo "build_ops_bundle: $input is neither raw-32 nor a recognised PEM ed25519 pubkey" >&2
    exit 1
}

# ── Build the bundle ─────────────────────────────────────────────────────────
mkdir -p "$OUT_DIR/keys" "$OUT_DIR/manifests"

extract_raw_pubkey "$NET_POLICY_PUB" "$OUT_DIR/keys/net_policy.pub.raw"
extract_raw_pubkey "$SANDBOX_PUB"    "$OUT_DIR/keys/sandbox.pub.raw"

if [[ -n "$NET_POLICY_MANIFEST" ]]; then
    if [[ ! -f "$NET_POLICY_MANIFEST" ]]; then
        echo "build_ops_bundle: net-policy manifest not found: $NET_POLICY_MANIFEST" >&2
        exit 1
    fi
    cp "$NET_POLICY_MANIFEST" "$OUT_DIR/manifests/net_policy.bin"
fi

if [[ -n "$SANDBOX_MANIFEST" ]]; then
    if [[ ! -f "$SANDBOX_MANIFEST" ]]; then
        echo "build_ops_bundle: sandbox manifest not found: $SANDBOX_MANIFEST" >&2
        exit 1
    fi
    mkdir -p "$OUT_DIR/manifests/sandbox"
    cp "$SANDBOX_MANIFEST" "$OUT_DIR/manifests/sandbox/default.bin"
fi

# ── Bundle metadata (TOML for operator audit trails — NOT consumed by kernel) ─
build_date="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat > "$OUT_DIR/manifest.toml" <<EOF
# NexusAI ops-bundle metadata.
#
# Consumed by:           operators (audit trail) and CI replay tooling.
# NOT consumed by:       the kernel — src/kernel/ops_bundle.rs reads the
#                        keys/ and manifests/ directories directly.
#
# Bundles are build-deterministic given the inputs above; this file plus
# the SHA-256 of the bundle directory should be archived alongside the
# release in the operator's compliance evidence store.

[bundle]
version       = $BUNDLE_VERSION
build_date    = "$build_date"
signer_id     = "$SIGNER_ID"

[contents]
net_policy_pubkey   = "keys/net_policy.pub.raw"
sandbox_pubkey      = "keys/sandbox.pub.raw"
EOF

if [[ -n "$NET_POLICY_MANIFEST" ]]; then
    echo "net_policy_manifest = \"manifests/net_policy.bin\"" >> "$OUT_DIR/manifest.toml"
fi
if [[ -n "$SANDBOX_MANIFEST" ]]; then
    echo "sandbox_manifest    = \"manifests/sandbox/default.bin\"" >> "$OUT_DIR/manifest.toml"
fi

# ── Summary ──────────────────────────────────────────────────────────────────
cat <<EOF
build_ops_bundle: wrote $OUT_DIR
  manifest.toml                 (metadata)
  keys/net_policy.pub.raw       ($(wc -c < "$OUT_DIR/keys/net_policy.pub.raw" | tr -d ' ') bytes)
  keys/sandbox.pub.raw          ($(wc -c < "$OUT_DIR/keys/sandbox.pub.raw" | tr -d ' ') bytes)
EOF

if [[ -f "$OUT_DIR/manifests/net_policy.bin" ]]; then
    echo "  manifests/net_policy.bin      ($(wc -c < "$OUT_DIR/manifests/net_policy.bin" | tr -d ' ') bytes)"
fi
if [[ -f "$OUT_DIR/manifests/sandbox/default.bin" ]]; then
    echo "  manifests/sandbox/default.bin ($(wc -c < "$OUT_DIR/manifests/sandbox/default.bin" | tr -d ' ') bytes)"
fi

cat <<EOF

Next steps:
  1. Archive a SHA-256 of this directory in your compliance evidence store.
  2. Pass the bundle to package_boot_media:
       scripts/prepare_board_media.sh --board <name> \\
         --mount-point /Volumes/NXAI_TI \\
         --ops-bundle $OUT_DIR
  3. The kernel reads the bundle at boot via src/kernel/ops_bundle.rs.
     Audit log entries appear with resource = "ops_bundle_*" so the
     management plane can verify successful provisioning.
EOF
