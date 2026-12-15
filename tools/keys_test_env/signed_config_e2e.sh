#!/usr/bin/env bash
# QEMU e2e for signed security config (KEYS-10, 2026-09-29 gap review
# [security-crypto-trust-v04], appendix audit-logging-observability-v01 and
# security-crypto-trust-v03).  One default (non-dev) build, three FS images:
#   A unsigned server-pins.conf with "strict off" + an unsigned
#     hipaa-mode-override=off   → both ignored, strict pinning stays on
#   B server-pins.conf signed by the pin-manifest key, still containing
#     "strict off"               → pin installed, strict-off refused (HIPAA)
#   C zt_cert_scopes.bin with the server-pins .sig transplanted onto it
#                                → rejected (path binding)
set -euo pipefail
cd "$(dirname "$0")/../.."
STATE_DIR=".state/keys_test_env/signed_config"
LOG_DIR="$STATE_DIR/logs"
mkdir -p "$LOG_DIR"
PYTHON=python3
[ -x .venv/bin/python3 ] && PYTHON=.venv/bin/python3
KERNEL_PROFILE="${KERNEL_PROFILE:-debug}"
KERNEL_ELF="target/aarch64-unknown-none/$KERNEL_PROFILE/nexusai"
# -cpu max: HIPAA kernels halt without hardware entropy since ENT (2026-09-29).
QEMU_CPU="${QEMU_CPU:--cpu max}"
FS_KEY_SEED=".state/fs_key_seed.bin"
[ -f "$FS_KEY_SEED" ] || "$PYTHON" -c "import os; open('$FS_KEY_SEED','wb').write(os.urandom(32))"
SIGNING_KEY="$STATE_DIR/pin_signing.pem"
[ -f "$SIGNING_KEY" ] || "$PYTHON" tools/sign_config.py keygen --out "$SIGNING_KEY"
MLDSA_KEY="$STATE_DIR/pin_signing_mldsa65.pem"
if [ ! -f "$MLDSA_KEY" ]; then
    "$PYTHON" tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out "$MLDSA_KEY" >/dev/null
fi
PIN_PUB="$("$PYTHON" tools/sign_config.py pubkey-hex --key "$SIGNING_KEY")"
PIN_LINE="example.org 1 $(printf 'ab%.0s' $(seq 1 32))"

echo "signed_config_e2e: building (pin verify key baked in, no dev features)"
NEXUSAI_FS_KEY_SEED_PATH="$FS_KEY_SEED" \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_PIN_VERIFY_PUBKEY="$PIN_PUB" \
NEXUSAI_CONSOLE_NOTICES=1 \
NEXUSAI_PIN_MLDSA65_PUBKEY_PATH="${MLDSA_KEY%.pem}.pub" \
    make build DISPLAY_FEATURES=display-virtio-gpu >"$LOG_DIR/build.log" 2>&1

stage() { # $1 source dir, $2 image
    "$PYTHON" tools/stage_nexusai_fs_image.py --image "$2" --image-size 64M \
        --source-dir "$1" --guest-dir / --fs-encryption true \
        --fs-key-persistence-strategy provisioned-hmac --fs-key-seed "$FS_KEY_SEED" >/dev/null
}
boot() { # $1 image, $2 serial log
    : >"$2"
    qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
        -device virtio-gpu-pci \
        -drive if=none,file="$1",format=raw,id=vdisk0 -device virtio-blk-pci,drive=vdisk0 \
        -serial "file:$2" -kernel "$KERNEL_ELF" >"$LOG_DIR/qemu.log" 2>&1 &
    local pid=$! waited=0
    while ! grep -q "NexusAI OS: uart cli ready" "$2" 2>/dev/null; do
        if ! kill -0 "$pid" 2>/dev/null || [ "$waited" -ge 240 ]; then
            kill "$pid" 2>/dev/null || true
            echo "signed_config_e2e: boot failed (see $2)" >&2
            return 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
fail=0
expect() { # $1 log, $2 pattern, $3 message
    grep -q "$2" "$1" || { echo "FAIL: $3 (pattern '$2' not in $1)"; fail=1; }
}

A="$STATE_DIR/scenario_a"; rm -rf "$A"; mkdir -p "$A/etc/agentic"
printf 'strict off\n%s\n' "$PIN_LINE" >"$A/etc/agentic/server-pins.conf"
printf 'hipaa_mode=off\n' >"$A/etc/agentic/hipaa-mode-override"
stage "$A" "$STATE_DIR/a.img"; boot "$STATE_DIR/a.img" "$LOG_DIR/serial-a.log"
expect "$LOG_DIR/serial-a.log" "server-pins: REJECTED signature-missing" "unsigned pin file applied"
expect "$LOG_DIR/serial-a.log" "hipaa-mode override IGNORED: build lacks dev-config-overrides" "override applied on a non-dev build"
expect "$LOG_DIR/serial-a.log" "server-pin strict mode enabled (HIPAA)" "strict pinning not on"

B="$STATE_DIR/scenario_b"; rm -rf "$B"; mkdir -p "$B/etc/agentic"
printf 'strict off\n%s\n' "$PIN_LINE" >"$B/etc/agentic/server-pins.conf"
"$PYTHON" tools/sign_config.py sign --key "$SIGNING_KEY" --mldsa-key "$MLDSA_KEY" \
    --file "$B/etc/agentic/server-pins.conf" \
    --device-path /etc/agentic/server-pins.conf --role pin-manifest >/dev/null
stage "$B" "$STATE_DIR/b.img"; boot "$STATE_DIR/b.img" "$LOG_DIR/serial-b.log"
expect "$LOG_DIR/serial-b.log" "server-pins: applied installed=1" "signed pin not installed"
expect "$LOG_DIR/serial-b.log" "server-pins: strict-off directive refused (hipaa_mode on)" "strict off honoured in HIPAA mode"
expect "$LOG_DIR/serial-b.log" "server-pin strict mode enabled (HIPAA)" "strict pinning not on"

C="$STATE_DIR/scenario_c"; rm -rf "$C"; mkdir -p "$C/etc"
"$PYTHON" -c "import sys; sys.stdout.buffer.write(bytes([0x5A])*32 + (0x50000).to_bytes(8,'big'))" >"$C/etc/zt_cert_scopes.bin"
cp "$B/etc/agentic/server-pins.conf.sig" "$C/etc/zt_cert_scopes.bin.sig"
stage "$C" "$STATE_DIR/c.img"; boot "$STATE_DIR/c.img" "$LOG_DIR/serial-c.log"
expect "$LOG_DIR/serial-c.log" "zt-scopes: REJECTED path-mismatch" "transplanted signature accepted"

if [ "$fail" -ne 0 ]; then
    echo "signed_config_e2e: FAIL (logs in $LOG_DIR)"
    exit 1
fi
echo "signed_config_e2e: PASS"
