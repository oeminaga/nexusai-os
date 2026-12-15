#!/usr/bin/env bash
# QEMU e2e for the SSH identity work (KEYS-7/KEYS-8, 2026-09-29 gap review
# [security-crypto-trust-04/-15], appendix -v06):
#   1. the served host key is the PROVISIONED one: StrictHostKeyChecking=yes
#      against a known_hosts line built from the provisioned public key —
#      a regenerated/ephemeral key fails the connection;
#   2. key-required auth works against the SshAdminPubkey slot (0xD606)
#      provisioned from NEXUSAI_SSH_ADMIN_PUBKEY;
#   3. a re-key completes mid-session: client-initiated (mode client, RekeyLimit=2K) or server-initiated (mode server, DEV_FEATURE=ssh-rekey-test, 64-packet threshold);
#   4. the sshd password policy rejects short passwords (KEYS-8).
# Usage: tools/keys_test_env/ssh_identity_e2e.sh [client|server]
set -euo pipefail
cd "$(dirname "$0")/../.."
MODE="${1:-client}"
STATE_DIR=".state/keys_test_env/ssh"
LOG_DIR="$STATE_DIR/logs"
mkdir -p "$LOG_DIR"
PYTHON=python3
[ -x .venv/bin/python3 ] && PYTHON=.venv/bin/python3
KERNEL_PROFILE="${KERNEL_PROFILE:-debug}"
KERNEL_ELF="target/aarch64-unknown-none/$KERNEL_PROFILE/nexusai"
# -cpu max: HIPAA kernels halt without hardware entropy since ENT (2026-09-29).
QEMU_CPU="${QEMU_CPU:--cpu max}"

[ -f .state/fs_key_seed.bin ] || "$PYTHON" -c "import os; open('.state/fs_key_seed.bin','wb').write(os.urandom(32))"
[ -f "$STATE_DIR/host_ed25519" ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-host -f "$STATE_DIR/host_ed25519"
[ -f "$STATE_DIR/admin_ed25519" ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-admin -f "$STATE_DIR/admin_ed25519"
ADMIN_PUB_HEX="$("$PYTHON" -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' "$STATE_DIR/admin_ed25519.pub")"
DEV_FEATURE_ARG=""
[ "$MODE" = "server" ] && DEV_FEATURE_ARG="DEV_FEATURE=ssh-rekey-test"

echo "ssh_identity_e2e[$MODE]: building"
# NEXUSAI_CONSOLE_NOTICES=1 (2026-10-27 console-notices gate): this script
# waits on `dhcp lease acquired` and greps the `sshd: host key` fingerprint
# line from the serial log — both are log-only by default now.
# An Ed25519 host key and admin key are the classical migration path; the
# default image takes only ML-DSA-65 identities.
NEXUSAI_ALLOW_CLASSICAL=1 \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_CONSOLE_NOTICES=1 \
NEXUSAI_SSH_HOST_KEY_PATH="$STATE_DIR/host_ed25519" \
NEXUSAI_SSH_ADMIN_PUBKEY="$ADMIN_PUB_HEX" \
    make build DISPLAY_FEATURES=display-virtio-gpu $DEV_FEATURE_ARG >"$LOG_DIR/build-$MODE.log" 2>&1

SSH_PORT="$("$PYTHON" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
echo "[127.0.0.1]:$SSH_PORT $(cut -d' ' -f1,2 "$STATE_DIR/host_ed25519.pub")" >"$STATE_DIR/known_hosts"
SERIAL="$LOG_DIR/serial-$MODE.log"
: >"$SERIAL"
PIPE="$STATE_DIR/qemu-serial"
rm -f "$PIPE.in" "$PIPE.out"
mkfifo "$PIPE.in" "$PIPE.out"
cat "$PIPE.out" >"$SERIAL" &
CAT_PID=$!
exec 3<>"$PIPE.in"
qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
    -device virtio-gpu-pci \
    -device virtio-net-pci,netdev=net0 -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22" \
    -serial "pipe:$PIPE" -kernel "$KERNEL_ELF" >"$LOG_DIR/qemu-$MODE.log" 2>&1 &
QEMU_PID=$!
cleanup() {
    kill "$QEMU_PID" 2>/dev/null || true
    kill "$CAT_PID" 2>/dev/null || true
    exec 3>&- 2>/dev/null || true
    rm -f "$PIPE.in" "$PIPE.out"
}
trap cleanup EXIT
wait_for() {
    local pattern="$1" limit="$2" waited=0
    while ! grep -q "$pattern" "$SERIAL"; do
        if ! kill -0 "$QEMU_PID" 2>/dev/null || [ "$waited" -ge "$limit" ]; then
            echo "ssh_identity_e2e: timeout waiting for '$pattern' (see $SERIAL)" >&2
            # The log is not kept by CI, so show its end here.
            tail -n 40 "$SERIAL" >&2 || true
            exit 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
}
wait_for "NexusAI OS: uart cli ready" 240
wait_for "dhcp lease acquired" 90
printf 'sshd start\nsshd status\nsshd password short-password\nsshd password correct-horse-battery-staple\nsshd password off\n' >&3
wait_for "sshd: password auth disabled" 120
sleep 4

SSH_OPTS=(-i "$STATE_DIR/admin_ed25519" -p "$SSH_PORT"
    -o StrictHostKeyChecking=yes -o UserKnownHostsFile="$STATE_DIR/known_hosts"
    -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=30
    -o PreferredAuthentications=publickey)
[ "$MODE" = "client" ] && SSH_OPTS+=(-o RekeyLimit=2K)
set +e
# Interactive session (not exec): the device echoes every keystroke as its
# own SSH packet, so 20 short commands carry well over the client's 2K
# RekeyLimit and the server's 64-packet test threshold.  A single large exec
# reply is not used: sshd drops the channel with "runner progress error:
# NoRoom" on big exec output (pre-existing; handed to SVC, 2026-09-29).
{ for _ in $(seq 1 20); do printf 'uname\n'; sleep 0.2; done; printf 'exit\n'; } \
    | ssh -v -tt "${SSH_OPTS[@]}" admin@127.0.0.1 >"$LOG_DIR/ssh-$MODE.out" 2>"$LOG_DIR/ssh-$MODE.err"
SSH_RC=$?
set -e

fail=0
EXPECTED_FP="$(ssh-keygen -lf "$STATE_DIR/host_ed25519.pub" | awk '{print $2}')"
grep -q "sshd: host key $EXPECTED_FP source=provisioned" "$SERIAL" \
    || { echo "FAIL: boot fingerprint is not the provisioned key ($EXPECTED_FP)"; fail=1; }
grep -q "key-role ssh-admin-pubkey provisioned" "$SERIAL" \
    || { echo "FAIL: SshAdminPubkey slot not provisioned"; fail=1; }
# The shell closes on `exit` without an exit-status message, so an
# interactive session ends with rc 255; success = commands actually ran.
if [ "$SSH_RC" -ne 0 ] && ! grep -q "NexusAI-OS" "$LOG_DIR/ssh-$MODE.out"; then
    echo "FAIL: ssh exited $SSH_RC with no command output (see $LOG_DIR/ssh-$MODE.err)"; fail=1
fi
if grep -q "Host key verification failed" "$LOG_DIR/ssh-$MODE.err"; then
    echo "FAIL: served host key differs from the provisioned one"
    fail=1
fi
[ -s "$LOG_DIR/ssh-$MODE.out" ] || { echo "FAIL: empty exec output"; fail=1; }
grep -q "sshd: password rejected: too-short" "$SERIAL" || { echo "FAIL: short password accepted"; fail=1; }
grep -q "sshd: password updated" "$SERIAL" || { echo "FAIL: policy-compliant password refused"; fail=1; }
NEWKEYS="$(grep -c "SSH2_MSG_NEWKEYS received" "$LOG_DIR/ssh-$MODE.err" || true)"
[ "$NEWKEYS" -ge 2 ] || { echo "FAIL: no re-key observed (NEWKEYS received x$NEWKEYS)"; fail=1; }
if [ "$fail" -ne 0 ]; then
    echo "ssh_identity_e2e[$MODE]: FAIL (logs in $LOG_DIR)"
    exit 1
fi
echo "ssh_identity_e2e[$MODE]: PASS"
