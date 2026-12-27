#!/usr/bin/env bash
# End-to-end driver for the NexusAI medical mTLS test environment.
#
#   provision (tools/medical_test_env/provision.py, idempotent)
#   → build the kernel (medical-device + display-virtio-gpu, provisioned FS
#     key, NEXUSAI_OTA_TRUSTED_PUBKEY = hex(device seed S))
#   → boot QEMU virt with the staged EFS2 image + slirp hostfwd for the four
#     medical ports
#   → wait for the CLI banner, then run tools/medical_test_env/clients.py
#   → tear QEMU down and report PASS/FAIL.
#
# macOS-safe (no GNU timeout); all artifacts under .state/medical_test_env/.
set -euo pipefail

cd "$(dirname "$0")/../.."
REPO_ROOT="$(pwd)"
STATE_DIR="$REPO_ROOT/.state/medical_test_env"
LOG_DIR="$STATE_DIR/logs"
mkdir -p "$LOG_DIR"

KERNEL_PROFILE="${KERNEL_PROFILE:-debug}"
KERNEL_ELF="target/aarch64-unknown-none/$KERNEL_PROFILE/nexusai"
QEMU_CPU="${QEMU_CPU:--cpu max}"
BOOT_WAIT_S="${BOOT_WAIT_S:-240}"
TLS_IDENTITY_ALG="${TLS_IDENTITY_ALG:-mldsa65}"   # default: ML-DSA-65; classical = migration only
if [ "$TLS_IDENTITY_ALG" = "p256" ]; then
    TLS_KEY="$STATE_DIR/device_tls_key_p256.pem"
    SERVER_CERT="$STATE_DIR/device_p256.crt"
elif [ "$TLS_IDENTITY_ALG" = "ed25519" ]; then
    TLS_KEY="$STATE_DIR/device_tls_key.pem"
    SERVER_CERT="$STATE_DIR/device.crt"
else
    TLS_KEY="$STATE_DIR/device_tls_key_mldsa65.pem"
    SERVER_CERT="$STATE_DIR/device_mldsa65.crt"
fi
if [ "$TLS_IDENTITY_ALG" = "mldsa65" ] && [ "${E2E_LIVENESS:-0}" != "1" ]; then
    unset NEXUSAI_ALLOW_CLASSICAL
else
    export NEXUSAI_ALLOW_CLASSICAL=1
fi

PYTHON="$REPO_ROOT/.venv/bin/python3"
if [ ! -x "$PYTHON" ]; then
    echo "run_e2e: error: $PYTHON not found (the project venv is required)" >&2
    exit 2
fi
if ! "$PYTHON" -c "import cryptography" 2>/dev/null; then
    echo "run_e2e: error: .venv lacks 'cryptography' — run: .venv/bin/pip install cryptography" >&2
    exit 2
fi
if ! command -v qemu-system-aarch64 >/dev/null 2>&1; then
    echo "run_e2e: error: qemu-system-aarch64 not on PATH (brew install qemu)" >&2
    exit 2
fi

# ── 1. Provision ─────────────────────────────────────────────────────────────
echo "run_e2e: [1/5] provisioning test material"
# Liveness runs the DICOM suite four times on one volume and every pass keeps
# about 10 MiB of images.  On the default 64M the fourth pass met the
# listener's reserved share and was refused, correctly, with 0xA700
# (2026-12-22).
if [ "${E2E_LIVENESS:-0}" = "1" ]; then
    export MEDICAL_TEST_IMAGE_SIZE="${MEDICAL_TEST_IMAGE_SIZE:-128M}"
fi
# 3200 filler files take about 13 MiB of metadata log on their own.
if [ "${E2E_DICOM_FILE_LIMIT:-0}" = "1" ]; then
    export MEDICAL_TEST_IMAGE_SIZE="${MEDICAL_TEST_IMAGE_SIZE:-256M}"
fi
if [ "${E2E_DICOM_TOOLKIT:-0}" = "1" ]; then
    export MEDICAL_TEST_IMAGE_SIZE="${MEDICAL_TEST_IMAGE_SIZE:-128M}"
    TOOLKIT_VENV="$REPO_ROOT/.state/dicom-toolkit-venv"
    REQS="$REPO_ROOT/tools/medical_test_env/dicom_toolkit_requirements.txt"
    if ! cmp -s "$REQS" "$TOOLKIT_VENV/installed.txt"; then
        echo "run_e2e: installing the pinned DICOM toolkit (network, once)"
        "$PYTHON" -m venv "$TOOLKIT_VENV"
        "$TOOLKIT_VENV/bin/pip" install -q -r "$REQS"
        cp "$REQS" "$TOOLKIT_VENV/installed.txt"
    fi
fi
PROVISION_ARGS=()
if [ "${REGEN:-0}" = "1" ]; then
    PROVISION_ARGS=(--regen)
fi
# A fresh volume every run: a kept one fills up with the images of earlier
# runs, and would keep its old size.
rm -f "$STATE_DIR/medical-test.img"
"$PYTHON" tools/medical_test_env/provision.py --tls-alg "$TLS_IDENTITY_ALG" "${PROVISION_ARGS[@]}"
# --regen wipes $STATE_DIR (incl. logs/) — recreate it (found 2026-09-29).
mkdir -p "$LOG_DIR"

# ── 2. Build ─────────────────────────────────────────────────────────────────
echo "run_e2e: [2/5] building kernel (medical-device, profile=$KERNEL_PROFILE)"
# NEXUSAI_PIN_VERIFY_PUBKEY = public key of the pin-manifest signer (slot
# 0xD605, KEYS-6). The device TLS identity is embedded via
# NEXUSAI_TLS_*_PATH (KEYS-5). Never echoed.
FEATURES="medical-device"
# E2E_LIVENESS=1: fault-injection = wrong SSH logins from a second address
# (step l); QEMU shows every client of this host as 10.0.2.2.
if [ "${E2E_LIVENESS:-0}" = "1" ]; then FEATURES="medical-device,agent-control,fault-injection"; fi
# E2E_MEDSTREAM=1 (`make test-medstream`, 2026-12-06): the Python message
# channels.  lab-no-mfa = the Admin sign-in of `medstream enable` without a
# TOTP secret; fault-injection = the `fault as-agent` test verb.  Neither is
# ever in a shipped image.
if [ "${E2E_MEDSTREAM:-0}" = "1" ]; then FEATURES="medical-device,lab-no-mfa,fault-injection,agentic-os"; fi
# E2E_SMART=1 (`make test-smart`, 2026-12-23): access tokens from a hospital's
# SMART server; the same test-only features for the same reasons.
if [ "${E2E_SMART:-0}" = "1" ]; then FEATURES="medical-device,lab-no-mfa,fault-injection,agentic-os"; fi
# E2E_RECORD=1 (`make record-medical-listeners`, 2026-12-12): the site
# videos of the four listeners.  lab-no-mfa for the sign-in of the console
# views of received records; never in a shipped image, and every frame of
# the videos says it is a lab build.
if [ "${E2E_RECORD:-0}" = "1" ]; then FEATURES="medical-device,lab-no-mfa"; fi
# E2E_DICOM_TOOLKIT=1 (`make test-dicom-toolkit`, 2026-12-23): the Admin
# sign-in that turns remote reads off, without a TOTP secret.
if [ "${E2E_DICOM_TOOLKIT:-0}" = "1" ]; then FEATURES="medical-device,lab-no-mfa"; fi
# E2E_WORLD_DEVICES=1 (`make test-world-devices-medical`, 2026-12-26): the
# device behaviour recorder while the clients talk to the listeners.
if [ "${E2E_WORLD_DEVICES:-0}" = "1" ]; then FEATURES="medical-device,agentic-os"; fi
# KEYS: the SSH listener stays closed until the ssh-admin role key (slot
# 0xD606) is provisioned at build time; liveness bakes in its test key the
# same way tools/keys_test_env/ssh_identity_e2e.sh does.
if [ "${E2E_LIVENESS:-0}" = "1" ]; then
    [ -f "$STATE_DIR/liveness_ok_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_ok_key"
    # A stock OpenSSH client has no ssh-mldsa-65, and the host key derived
    # from the seed is ML-DSA-65, so the key exchange cannot complete with it.
    # This migration build gets a provisioned Ed25519 host key, as the other
    # SSH tests do.
    [ -f "$STATE_DIR/liveness_host_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_host_key"
    # The agent's SSH block lifts after 15 minutes; step d waits for it.
    export NEXUSAI_SSH_BLOCK_SECS=120
    export NEXUSAI_SSH_HOST_KEY_PATH="$STATE_DIR/liveness_host_key"
    export NEXUSAI_SSH_ADMIN_PUBKEY="$("$PYTHON" -c "import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())" "$STATE_DIR/liveness_ok_key.pub")"
fi
# ML-DSA identities and hybrid policy files need no migration override.
NEXUSAI_TLS_KEY_PEM_PATH="$TLS_KEY" \
NEXUSAI_TLS_CERT_PEM_PATH="$SERVER_CERT" \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_CONSOLE_NOTICES=1 \
NEXUSAI_PIN_VERIFY_PUBKEY="$(tr -d '[:space:]' < "$STATE_DIR/pin_verify_pub.hex")" \
NEXUSAI_PIN_MLDSA65_PUBKEY_PATH="$STATE_DIR/pin_signing_mldsa65.pub" \
NEXUSAI_CONF_VERIFY_PUBKEY="$(tr -d '[:space:]' < "$STATE_DIR/pin_verify_pub.hex")" \
NEXUSAI_CONF_MLDSA65_PUBKEY_PATH="$STATE_DIR/pin_signing_mldsa65.pub" \
    make build NPU_FEATURE="$FEATURES" DISPLAY_FEATURES=display-virtio-gpu \
    > "$LOG_DIR/build.log" 2>&1 || {
        echo "run_e2e: error: kernel build failed (see $LOG_DIR/build.log)" >&2
        exit 1
    }

# ── 3. Pick host ports (pinned defaults with busy-fallback) ──────────────────
pick_port() {
    local base="$1"
    "$PYTHON" - "$base" <<'EOF'
import socket, sys
base = int(sys.argv[1])
for off in range(100):
    port = base + off
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", port))
    except OSError:
        s.close()
        continue
    s.close()
    print(port)
    break
else:
    sys.exit(f"no free port in [{base}, {base + 99}]")
EOF
}

FHIR_PORT="$(pick_port 8443)"
MLLP_PORT="$(pick_port 2575)"
DICOM_PORT="$(pick_port 11112)"
PHD_PORT="$(pick_port 11073)"
# PQC-3 (2026-10-10): the gRPC listener joins the TLS group probes.
GRPC_PORT="$(pick_port 50051)"
SSH_PORT=""
SSH_MOVED_PORT=""  # where step d of the liveness run moves sshd to
if [ "${E2E_LIVENESS:-0}" = "1" ]; then SSH_PORT="$(pick_port 2222)"; SSH_MOVED_PORT="$(pick_port 2322)"; fi
echo "run_e2e: ports fhir=$FHIR_PORT mllp=$MLLP_PORT dicom=$DICOM_PORT phd=$PHD_PORT grpc=$GRPC_PORT"

# ── 4. Boot QEMU ─────────────────────────────────────────────────────────────
SERIAL_LOG="$LOG_DIR/serial.log"
QEMU_LOG="$LOG_DIR/qemu.log"
: > "$SERIAL_LOG"
SERIAL_ARG="file:$SERIAL_LOG"
HOSTFWD="hostfwd=tcp::$FHIR_PORT-:8443,hostfwd=tcp::$MLLP_PORT-:2575,hostfwd=tcp::$DICOM_PORT-:11112,hostfwd=tcp::$PHD_PORT-:11073,hostfwd=tcp::$GRPC_PORT-:50051"
CAT_PID=""
if [ "${E2E_LIVENESS:-0}" = "1" ] || [ "${E2E_MEDSTREAM:-0}" = "1" ] || [ "${E2E_SMART:-0}" = "1" ] || [ "${E2E_RECORD:-0}" = "1" ] || [ "${E2E_DICOM_FILE_LIMIT:-0}" = "1" ] || [ "${E2E_DICOM_TOOLKIT:-0}" = "1" ] || [ "${E2E_WORLD_DEVICES:-0}" = "1" ]; then
    FIFO="$STATE_DIR/serial-fifo"
    rm -f "$FIFO.in" "$FIFO.out"
    mkfifo "$FIFO.in" "$FIFO.out"
    cat "$FIFO.out" > "$SERIAL_LOG" &
    CAT_PID=$!
    SERIAL_ARG="pipe:$FIFO"
    if [ -n "$SSH_PORT" ]; then HOSTFWD="$HOSTFWD,hostfwd=tcp::$SSH_PORT-:22,hostfwd=tcp::$SSH_MOVED_PORT-:2200"; fi
fi
QEMU_PID=""
cleanup() {
    if [ -n "$QEMU_PID" ]; then
        kill "$QEMU_PID" >/dev/null 2>&1 || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
    if [ -n "$CAT_PID" ]; then
        # In braces: `exec ... 2>/dev/null` would silence the script for good.
        { exec 7>&-; } 2>/dev/null || true
        kill "$CAT_PID" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

# An ELF boot hands the kernel no device tree, so it sizes its heap for 4 GiB
# (memory.rs QEMU_VIRT_RAM_SIZE).  The medstream scenario fills that heap, so
# the memory has to be there (2026-12-25); QEMU only takes what is touched.
GUEST_MEM=512M
if [ "${E2E_MEDSTREAM:-0}" = "1" ]; then GUEST_MEM=4096M; fi

echo "run_e2e: [3/5] booting QEMU (serial log: $SERIAL_LOG)"
qemu-system-aarch64 \
    -M virt \
    $QEMU_CPU \
    -smp 4 \
    -m "$GUEST_MEM" \
    -display none \
    -monitor none \
    -device virtio-gpu-pci \
    -drive if=none,file="$STATE_DIR/medical-test.img",format=raw,id=vdisk0 \
    -device virtio-blk-pci,drive=vdisk0 \
    -device virtio-net-pci,netdev=net0 \
    -netdev "user,id=net0,$HOSTFWD" \
    -serial "$SERIAL_ARG" \
    -kernel "$KERNEL_ELF" \
    > "$QEMU_LOG" 2>&1 &
QEMU_PID=$!
if [ -n "$CAT_PID" ]; then exec 7>"$FIFO.in"; fi

echo "run_e2e: [4/5] waiting for the CLI banner (up to ${BOOT_WAIT_S}s)"
elapsed=0
while ! grep -q "NexusAI OS: uart cli ready" "$SERIAL_LOG" 2>/dev/null; do
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        echo "run_e2e: error: QEMU exited before the banner (see $QEMU_LOG, $SERIAL_LOG)" >&2
        exit 1
    fi
    if [ "$elapsed" -ge "$BOOT_WAIT_S" ]; then
        echo "run_e2e: error: boot banner not seen within ${BOOT_WAIT_S}s (see $SERIAL_LOG)" >&2
        exit 1
    fi
    sleep 2
    elapsed=$((elapsed + 2))
done
grep -q "tls-identity: ready" "$SERIAL_LOG" || { echo "run_e2e: error: TLS identity not ready (see $SERIAL_LOG)" >&2; exit 1; }
# The banner precedes network bring-up: clients that connect in the first
# seconds hit a guest whose DHCP/service init is still in flight and stall
# mid-handshake (the 2026-09-12 FHIR read-timeouts).  Wait for the lease and
# let the listener init settle before connecting.
elapsed=0
while ! grep -q "dhcp lease acquired" "$SERIAL_LOG" 2>/dev/null; do
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        echo "run_e2e: error: QEMU exited before DHCP (see $QEMU_LOG, $SERIAL_LOG)" >&2
        exit 1
    fi
    if [ "$elapsed" -ge 90 ]; then
        echo "run_e2e: error: no DHCP lease within 90s (see $SERIAL_LOG)" >&2
        exit 1
    fi
    sleep 2
    elapsed=$((elapsed + 2))
done
sleep 3
grep -q "miot-cert-init" "$SERIAL_LOG" && echo "run_e2e: device cert load logged" || true

# ── 5. Run the client suites ─────────────────────────────────────────────────
guest() { printf '%b' "$1" >&7; }
mark() { wc -c < "$SERIAL_LOG" | tr -d ' '; }
wait_serial() {  # $1 ERE, $2 timeout s, $3 byte offset
    local waited=0
    while [ "$waited" -lt "$2" ]; do
        if tail -c +"$(($3 + 1))" "$SERIAL_LOG" | grep -Eq "$1"; then return 0; fi
        sleep 1; waited=$((waited + 1))
    done
    echo "run_e2e: liveness: timed out waiting for /$1/" >&2
    return 1
}
run_clients() {  # $1 suites csv, $2 extra args
    "$PYTHON" tools/medical_test_env/clients.py --fhir-port "$FHIR_PORT" --mllp-port "$MLLP_PORT" \
        --dicom-port "$DICOM_PORT" --phd-port "$PHD_PORT" --state-dir "$STATE_DIR" \
        --server-cert "$SERVER_CERT" --suites "$1" $2 2>&1 | tee -a "$LOG_DIR/clients.log"
    return "${PIPESTATUS[0]}"
}
ssh_answers() {  # $1 host port; three tries: a starved machine misses one
    local try
    for try in 1 2 3; do
        timeout 60 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
            -o ConnectTimeout=30 -i "$STATE_DIR/liveness_ok_key" -p "$1" root@127.0.0.1 'sshd status' >/dev/null 2>&1 && return 0
        sleep 2
    done
    return 1
}
refused_elsewhere() {
    # Clients without a certificate are refused by the HL7 and FHIR listeners.
    # Before 2026-12-26 the agent counted them as wrong SSH logins and closed
    # SSH: a hospital system set up wrongly did it by reconnecting.
    local m when before after
    for when in idle script; do
        echo "run_e2e: liveness [i] refused HL7 and FHIR clients leave SSH open ($when)"
        m=$(mark); guest 'svc status\n'; wait_serial 'auth_signals=[0-9]+ ' 20 "$m" || return 1
        before=$(tail -c +"$((m + 1))" "$SERIAL_LOG" | sed -n 's/.* auth_signals=\([0-9]*\) .*/\1/p' | tail -n 1)
        if [ "$when" = script ]; then m=$(mark); guest 'python run /var/spin.py\n'; sleep 2; fi
        "$PYTHON" - "$MLLP_PORT" "$FHIR_PORT" <<'EOF' || return 1
import sys, threading, time
sys.path.insert(0, "tools/medical_test_env")
import clients
end = time.time() + 15
def knock(port, data):
    ctx = clients.make_ctx(None, None)
    while time.time() < end:
        try:
            with clients.connect("127.0.0.1", port, ctx) as s:
                s.settimeout(5)
                s.sendall(data)
                while s.recv(4096):
                    pass
        except OSError:
            pass
get = b"GET /fhir/metadata HTTP/1.1\r\nHost: device\r\nConnection: close\r\n\r\n"
jobs = [(int(sys.argv[1]), b"\x0b"), (int(sys.argv[2]), get)] * 2
threads = [threading.Thread(target=knock, args=j) for j in jobs]
[t.start() for t in threads]
[t.join() for t in threads]
EOF
        if [ "$when" = script ]; then guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 20 "$m" || return 1; fi
        m=$(mark); guest 'svc status\n'; wait_serial 'auth_signals=[0-9]+ ' 20 "$m" || return 1
        after=$(tail -c +"$((m + 1))" "$SERIAL_LOG" | sed -n 's/.* auth_signals=\([0-9]*\) .*/\1/p' | tail -n 1)
        echo "run_e2e: liveness [i] refusals the agent saw: $((after - before))"
        if [ "$((after - before))" -lt 10 ]; then
            echo "run_e2e: liveness: too few refusals to say anything" >&2
            return 1
        fi
        m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
        if ! tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'fw list: no rules'; then
            echo "run_e2e: liveness: refused HL7 and FHIR clients made the agent close SSH ($when)" >&2
            return 1
        fi
    done
}
firewall_off() {  # $1 host port of sshd
    # A person's `fw off` holds although the agent blocks SSH, and their rules
    # rest (2026-12-26: the block switched the firewall on, with them).
    local m id p end burst=""
    echo "run_e2e: liveness [k] SSH guessing with the firewall switched off"
    guest 'fw flush\n'; sleep 1
    m=$(mark); guest 'fw add tcp * * dport 9999 allow\n'; sleep 1
    guest 'fw off\n'; wait_serial 'fw: disabled' 20 "$m" || return 1
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    for _ in 1 2 3 4; do
        ( end=$((SECONDS + 20))
          while [ "$SECONDS" -lt "$end" ]; do
              timeout 8 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
                  -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -i "$STATE_DIR/liveness_bad_key" \
                  -p "$1" probe@127.0.0.1 true >/dev/null 2>&1 || true
          done ) &
        burst="$burst $!"
    done
    for p in $burst; do wait "$p" || true; done
    m=$(mark); guest 'fw list\n'; wait_serial 'action=drop # agent-ssh-lockdown' 20 "$m" || return 1
    m=$(mark); guest 'fw status\n'; wait_serial 'fw stats:' 20 "$m" || return 1
    if ! tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'fw enabled: no'; then
        echo "run_e2e: liveness: the agent switched the firewall back on" >&2
        return 1
    fi
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    if timeout 15 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o ConnectTimeout=8 -i "$STATE_DIR/liveness_ok_key" -p "$1" root@127.0.0.1 'sshd status' >/dev/null 2>&1; then
        echo "run_e2e: liveness: SSH is not blocked while the firewall is off" >&2
        return 1
    fi
    # Their only rule allows port 9999: with it in force these would be closed.
    run_clients dicom,fhir "" || return 1
    m=$(mark); guest 'fw flush\n'; wait_serial 'fw flush: ok' 20 "$m" || return 1
    if ! ssh_answers "$1"; then
        echo "run_e2e: liveness: SSH does not answer after the block was removed" >&2
        return 1
    fi
    guest 'fw on\n'; sleep 1
    echo "run_e2e: liveness [k] SSH closed, the rest open, the firewall still off"
}
one_address() {  # $1 host port of sshd
    # SSH closes for the address that guesses, for everyone only when many do,
    # and never for an address a person put on the list (owner, 2026-12-26).
    local m n
    ssh_run() { timeout 60 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null -o ConnectTimeout="$1" -i "$STATE_DIR/$2" -p "$3" root@127.0.0.1 "$4" 2>/dev/null; }
    echo "run_e2e: liveness [l] one address blocked, the others not"
    # Off and on: the wrong logins of the steps before no longer count.
    guest 'agent disable\n'; sleep 1; guest 'agent enable\n'; sleep 1; guest 'agent autonomy staged\n'; sleep 1
    guest 'fw flush\n'; sleep 1
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    m=$(mark)
    for n in 1 2 3; do guest 'fault inject ssh-wrong-login 10.9.9.9\n'; sleep 1; done
    sleep 2
    guest 'fw status\n'; wait_serial 'fw ssh-block: from=10\.9\.9\.9 port=2200 lifts-in=1?[0-9]?[0-9]s' 20 "$m" || return 1
    if ! ssh_answers "$1"; then
        echo "run_e2e: liveness: wrong logins from another address closed SSH for this one" >&2
        return 1
    fi
    ssh_run 30 liveness_ok_key "$1" 'fw ssh-allow add 10.0.2.2' > "$LOG_DIR/ssh-allow.log" || true
    if ! grep -q 'refused - only a person at the local console' "$LOG_DIR/ssh-allow.log"; then
        echo "run_e2e: liveness: the allowed list was not refused over SSH" >&2
        return 1
    fi
    m=$(mark); guest 'fault as-agent fw ssh-allow add 10.0.2.2\n'
    wait_serial 'refused - only a person at the local console' 20 "$m" || return 1
    m=$(mark); guest 'fw ssh-allow\n'; wait_serial 'fw ssh-allow: nobody' 20 "$m" || return 1
    echo "run_e2e: liveness [l] wrong logins from many addresses"
    for n in 1 2 3 4 5 6 7 8 9; do guest "fault inject ssh-wrong-login 10.9.8.$n\n"; sleep 1; done
    sleep 2
    m=$(mark); guest 'fw list\n'; wait_serial 'src=\* dst=\*:2200 action=drop # agent-ssh-lockdown' 20 "$m" || return 1
    if ssh_run 8 liveness_ok_key "$1" 'sshd status' >/dev/null; then
        echo "run_e2e: liveness: SSH still answers although its port is closed for everyone" >&2
        return 1
    fi
    m=$(mark); guest 'fw ssh-allow add 10.0.2.2\n'; wait_serial 'fw ssh-allow: added' 20 "$m" || return 1
    if ! ssh_answers "$1"; then
        echo "run_e2e: liveness: an allowed address was kept out" >&2
        return 1
    fi
    echo "run_e2e: liveness [l] the allowed address got in; now it guesses itself"
    m=$(mark); guest 'fw status\n'; wait_serial 'fw ssh-block: from=everyone port=2200' 20 "$m" || return 1
    for n in 1 2 3 4; do ssh_run 8 liveness_bad_key "$1" true >/dev/null || true; done
    sleep 2
    m=$(mark); guest 'fw list\n'; wait_serial 'src=10\.0\.2\.2/32 dst=\*:2200 action=drop # agent-ssh-lockdown' 20 "$m" || return 1
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    if ssh_run 8 liveness_ok_key "$1" 'sshd status' >/dev/null; then
        echo "run_e2e: liveness: an allowed address that guessed wrong was not blocked" >&2
        return 1
    fi
    m=$(mark); guest 'fw ssh-allow del 10.0.2.2\n'; wait_serial 'fw ssh-allow: removed' 20 "$m" || return 1
    m=$(mark); guest 'fw flush\n'; wait_serial 'fw flush: ok' 20 "$m" || return 1
    if ! ssh_answers "$1"; then
        echo "run_e2e: liveness: SSH does not answer after the blocks were removed" >&2
        return 1
    fi
    echo "run_e2e: liveness [l] done"
}
wrong_passwords() {  # $1 host port
    # Three clients with three wrong passwords each, and none comes back.
    local m id p round clients blocked=0
    echo "run_e2e: liveness [j] wrong passwords, with password logins switched on"
    m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
    id=$(tail -c +"$((m + 1))" "$SERIAL_LOG" | sed -n 's/^id=\([0-9]*\) .*agent-ssh-lockdown.*/\1/p' | head -n 1)
    if [ -n "$id" ]; then guest "fw del $id\n"; sleep 2; fi
    guest 'ssh key off\n'; sleep 1
    guest 'sshd password liveness-lab-only-login\n'; sleep 1
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    m=$(mark); guest 'sshd status\n'; wait_serial 'password=enabled' 20 "$m" || return 1
    sleep 5
    m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules' 20 "$m" || return 1
    printf '#!/bin/sh\necho not-this-one\n' > "$STATE_DIR/askpass.sh"; chmod +x "$STATE_DIR/askpass.sh"
    # A slow machine may need another round.
    for round in 1 2 3 4 5; do
        clients=""
        for _ in 1 2 3; do
            SSH_ASKPASS="$STATE_DIR/askpass.sh" SSH_ASKPASS_REQUIRE=force timeout 60 ssh \
                -o PreferredAuthentications=password -o PubkeyAuthentication=no -o NumberOfPasswordPrompts=3 \
                -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=30 \
                -p "$1" probe@127.0.0.1 true > "$LOG_DIR/ssh-password.log" 2>&1 &
            clients="$clients $!"
        done
        for p in $clients; do wait "$p" || true; done
        sleep 3
        m=$(mark); guest 'svc status\n'; wait_serial 'slow_ssh_guesses=' 20 "$m" || return 1
        m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
        if tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'action=drop # agent-ssh-lockdown'; then blocked=1; break; fi
        m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    done
    guest 'sshd password off\n'; sleep 1
    if [ "$blocked" != 1 ]; then
        echo "run_e2e: liveness: wrong passwords did not make the agent block the SSH port" >&2
        return 1
    fi
    echo "run_e2e: liveness [j] blocked after $round round(s)"
}
liveness() {
    local m
    [ -f "$STATE_DIR/liveness_ok_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_ok_key"
    [ -f "$STATE_DIR/liveness_bad_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_bad_key"
    local ok_hex
    ok_hex=$("$PYTHON" -c "import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())" "$STATE_DIR/liveness_ok_key.pub")
    # KEYS: key-required policy keeps the listener closed until a key is
    # authorized — add it first, then the listener comes up.
    guest "ssh auth add $ok_hex\n"; sleep 2
    m=$(mark); guest 'sshd status\n'; wait_serial 'listening=yes' 20 "$m" || return 1
    guest 'write /var/spin.py while True:\\n    pass\\n\n'; sleep 2
    guest 'write /var/spin20.py import time\\nt = time.ticks_ms()\\nwhile time.ticks_diff(time.ticks_ms(), t) < 20000:\\n    pass\\n\n'; sleep 2
    # The agent is enabled in staged autonomy by default, and steps a and f
    # produce SSH auth denials on purpose (pre-auth and idle deadlines).  At
    # three of them it drops port 22 - correct, but it evicted step e's SSH
    # session mid-script, so its exec never returned and CI hung there
    # (2026-12-15).  Off until step d, which enables it itself.
    guest 'agent disable\n'; sleep 1
    echo "run_e2e: liveness [a] baseline + SSH pre-auth deadline"
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT --ssh-preauth-port $SSH_PORT" || return 1
    echo "run_e2e: liveness [f] SSH idle deadline is not reset by keepalives"
    # SVC final review I4: transport bytes (keepalives, rekeys) used to count
    # as activity, so a session with ServerAliveInterval never idled out.
    m=$(mark); guest 'sshd timeouts 30 60 43200\n'; wait_serial 'idle=60s' 10 "$m" || return 1
    local t0 dt
    t0=$(date +%s)
    # stdin via process substitution: a `sleep | ssh` pipeline would last as
    # long as the sleep regardless of when the server closes the session.
    timeout 120 ssh -tt -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
        -o UserKnownHostsFile=/dev/null -o ServerAliveInterval=3 -o ServerAliveCountMax=100 \
        -i "$STATE_DIR/liveness_ok_key" -p "$SSH_PORT" root@127.0.0.1 \
        < <(sleep 100) >"$LOG_DIR/ssh-idle.log" 2>&1 || true
    dt=$(( $(date +%s) - t0 ))
    m=$(mark); guest 'sshd timeouts 30 900 43200\n'; wait_serial 'idle=900s' 10 "$m" || return 1
    if [ "$dt" -ge 90 ]; then
        echo "run_e2e: liveness: idle SSH session with keepalives survived ${dt}s (idle deadline 60 s)" >&2
        return 1
    fi
    echo "run_e2e: liveness [b] python busy loop"
    m=$(mark); guest 'python run /var/spin.py\n'; sleep 3
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT" || return 1
    guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 20 "$m" || return 1
    echo "run_e2e: liveness [c] GUI session"
    m=$(mark); guest 'gui widgets\n'; wait_serial 'GUI_WIDGET_STAGE run-begin' 300 "$m" || return 1; sleep 3
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT" || return 1
    guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 60 "$m" || return 1
    echo "run_e2e: liveness [e] SSH-launched script (sshd re-entrancy guard)"
    ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o ConnectTimeout=10 -i "$STATE_DIR/liveness_ok_key" -p "$SSH_PORT" root@127.0.0.1 'python run /var/spin20.py' \
        > "$LOG_DIR/ssh-exec.log" 2>&1 &
    local ssh_pid=$!
    sleep 6
    run_clients dicom,fhir "" || return 1
    wait "$ssh_pid" || { echo "run_e2e: liveness: SSH exec failed (see $LOG_DIR/ssh-exec.log)" >&2; guest 'sshd status\n'; sleep 2; tail -n 40 "$LOG_DIR/ssh-exec.log" >&2; tail -n 25 "$SERIAL_LOG" 2>/dev/null >&2; return 1; }
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: sshd reentry_skips=[1-9]' 20 "$m" || return 1
    echo "run_e2e: liveness [d] agent SSH lockdown during a script"
    guest 'agent enable\n'; sleep 1; guest 'agent autonomy staged\n'; sleep 2
    refused_elsewhere || return 1
    # The block closes the port sshd is set to, not always 22 (2026-12-26).
    m=$(mark); guest 'sshd port 2200\n'; wait_serial 'sshd: port set to 2200' 20 "$m" || return 1
    if ! ssh_answers "$SSH_MOVED_PORT"; then
        echo "run_e2e: liveness: SSH does not answer on the port it was moved to" >&2
        return 1
    fi
    # The block needs 3 wrong logins of one address within a minute.  Four
    # clients keep trying for 15 s: a slow machine misses some.
    local burst p round locked=0
    for round in 1 2 3; do
        m=$(mark); guest 'python run /var/spin.py\n'; sleep 3
        burst=""
        for _ in 1 2 3 4; do
            ( end=$((SECONDS + 15))
              while [ "$SECONDS" -lt "$end" ]; do
                  timeout 8 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
                      -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -i "$STATE_DIR/liveness_bad_key" \
                      -p "$SSH_MOVED_PORT" probe@127.0.0.1 true >/dev/null 2>&1 || true
              done ) &
            burst="$burst $!"
        done
        # Only the probes: a bare `wait` would also wait for QEMU and the
        # serial-FIFO reader.
        for p in $burst; do wait "$p" || true; done
        sleep 2
        guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 20 "$m" || return 1
        m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
        if tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'src=10.0.2.2/32 dst=\*:2200 action=drop # agent-ssh-lockdown'; then locked=1; break; fi
    done
    if [ "$locked" != 1 ]; then
        echo "run_e2e: liveness: $round rounds of wrong SSH logins did not make the agent block the SSH port" >&2
        return 1
    fi
    echo "run_e2e: liveness [d] the SSH port (2200) blocked after $round round(s); the other ports must answer"
    if timeout 15 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o ConnectTimeout=8 -i "$STATE_DIR/liveness_ok_key" -p "$SSH_MOVED_PORT" root@127.0.0.1 'sshd status' >/dev/null 2>&1; then
        echo "run_e2e: liveness: SSH still answers although its port is blocked" >&2
        return 1
    fi
    # The block is the first rule of the table, and with it the firewall's
    # default (drop) used to close every other port (2026-12-25).  The probes
    # after this function cover HL7, 11073 and gRPC.
    run_clients dicom,fhir "" || return 1
    # The block lifts by itself (2026-12-26).  sshd's own 5 minute lockout of
    # this address is cleared by hand, so an answer means the port is open.
    local lifted=0 try
    for try in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
        m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
        if tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'fw list: no rules'; then lifted=1; break; fi
        sleep 10
    done
    if [ "$lifted" != 1 ]; then
        echo "run_e2e: liveness: the agent's SSH block did not lift by itself" >&2
        return 1
    fi
    m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
    if ! ssh_answers "$SSH_MOVED_PORT"; then
        echo "run_e2e: liveness: SSH does not answer after its block lifted" >&2
        return 1
    fi
    echo "run_e2e: liveness [d] the block lifted by itself and SSH answers again"
    echo "run_e2e: liveness [g] slow SSH guessing at the idle console"
    # Ten tries, 31 s apart: never three within a minute, which would be the
    # fast count.  sshd's own lockout of the address is lifted by
    # hand before each try, so every one is a real wrong login (2026-12-26).
    local n
    for n in 1 2 3 4 5 6 7 8 9 10; do
        m=$(mark); guest 'sshd throttle clear\n'; wait_serial 'sshd throttle: cleared' 20 "$m" || return 1
        timeout 30 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
            -o UserKnownHostsFile=/dev/null -o ConnectTimeout=20 -i "$STATE_DIR/liveness_bad_key" \
            -p "$SSH_MOVED_PORT" probe@127.0.0.1 true >/dev/null 2>&1 || true
        sleep 31
        if [ "$n" = 9 ]; then
            m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
            if ! tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q 'fw list: no rules'; then
                echo "run_e2e: liveness: SSH was blocked before the tenth slow wrong login" >&2
                return 1
            fi
            m=$(mark); guest 'svc status\n'
            wait_serial 'slow_ssh_guesses=9/10' 20 "$m" || { echo "run_e2e: liveness: the nine slow wrong logins were not counted as nine" >&2; return 1; }
        fi
    done
    m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
    if ! tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q ':2200 action=drop # agent-ssh-lockdown'; then
        echo "run_e2e: liveness: ten slow wrong SSH logins did not make the agent block the SSH port" >&2
        return 1
    fi
    echo "run_e2e: liveness [g] nine left SSH open, the tenth closed it"
    echo "run_e2e: liveness [h] fast SSH guessing at the idle console, after \`fw del\`"
    # Before 2026-12-26 the agent took a block deleted by hand for active, and
    # an idle device counted hundreds of wrong logins without acting.
    local id
    id=$(tail -c +"$((m + 1))" "$SERIAL_LOG" | sed -n 's/^id=\([0-9]*\) .*agent-ssh-lockdown.*/\1/p' | head -n 1)
    guest "fw del $id\n"; sleep 2
    m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules' 20 "$m" || return 1
    guest 'sshd throttle clear\n'; sleep 1
    burst=""
    for _ in 1 2 3 4; do
        ( end=$((SECONDS + 20))
          while [ "$SECONDS" -lt "$end" ]; do
              timeout 8 ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no \
                  -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 -i "$STATE_DIR/liveness_bad_key" \
                  -p "$SSH_MOVED_PORT" probe@127.0.0.1 true >/dev/null 2>&1 || true
          done ) &
        burst="$burst $!"
    done
    for p in $burst; do wait "$p" || true; done
    m=$(mark); guest 'fw list\n'; wait_serial 'fw list: no rules|^id=[0-9]+ ' 20 "$m" || return 1
    if ! tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -q ':2200 action=drop # agent-ssh-lockdown'; then
        echo "run_e2e: liveness: fast wrong SSH logins at the idle console did not bring the block" >&2
        return 1
    fi
    echo "run_e2e: liveness [h] blocked again"
    wrong_passwords "$SSH_MOVED_PORT" || return 1
    firewall_off "$SSH_MOVED_PORT" || return 1
    one_address "$SSH_MOVED_PORT" || return 1
    # Task 15's property: pressure accounting keeps ticking while the script
    # owns core 0.
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: agent pressure_only_ticks=[1-9][0-9]* ' 20 "$m" || return 1
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: sched overruns=' 20 "$m" || return 1
    tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -E '^svc: ' > "$LOG_DIR/svc-status.txt" || true
    return 0
}

world_devices() {
    local m rows="$LOG_DIR/world-devices.rows"
    m=$(mark); guest 'agent world devices on\n'; wait_serial 'device recording on' 20 "$m" || return 1
    sleep 2
    run_clients mllp,dicom,ieee11073 "" || return 1
    sleep 3
    m=$(mark); guest 'agent world devices off\n'; wait_serial 'device recording off, .* 0 lost' 20 "$m" || return 1
    m=$(mark); guest 'agent world devices export\n'; wait_serial 'exported [0-9]+ device rows' 60 "$m" || return 1
    tail -c +"$((m + 1))" "$SERIAL_LOG" > "$rows"
    "$PYTHON" tools/device_model.py build "$rows" --out "$LOG_DIR/world-devices.json" || return 1
    "$PYTHON" - "$rows" <<'EOF'
import sys
sys.path.insert(0, "tools")
import device_model
seqs, bad = device_model.read_sequences([sys.argv[1]])
assert bad == 0 and len(seqs) == 1, (bad, len(seqs))
first, last = seqs[0][0]["facts"], seqs[0][-1]["facts"]
for peer in ("hl7", "dicom", "ieee11073"):
    assert first[f"peer({peer}).state"] == "listening", (peer, first)
    a, b = int(first[f"peer({peer}).received"]), int(last[f"peer({peer}).received"])
    assert b > a, (peer, a, b)
    print(f"world-devices: {peer} received {a} -> {b}")
EOF
}

echo "run_e2e: [5/5] running client suites"
if [ "${E2E_ADVERSARIAL:-0}" = "1" ]; then
    set +e
    "$PYTHON" tools/clininject/lab/qemu_adversarial.py \
        --fhir-port "$FHIR_PORT" --mllp-port "$MLLP_PORT" \
        --dicom-port "$DICOM_PORT" --phd-port "$PHD_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" \
        --output "$LOG_DIR/adversarial-results.json" 2>&1 | tee "$LOG_DIR/adversarial.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
elif [ "${E2E_LIVENESS:-0}" = "1" ]; then
    set +e; liveness; CLIENT_RC=$?; set -e
elif [ "${E2E_WORLD_DEVICES:-0}" = "1" ]; then
    set +e; world_devices; CLIENT_RC=$?; set -e
elif [ "${E2E_RECORD:-0}" = "1" ]; then
    set +e
    "$PYTHON" tools/site/record_medical_listeners.py capture \
        --fifo-in "$FIFO.in" --serial-log "$SERIAL_LOG" \
        --fhir-port "$FHIR_PORT" --mllp-port "$MLLP_PORT" \
        --dicom-port "$DICOM_PORT" --phd-port "$PHD_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" \
        --transcript "$STATE_DIR/listeners-transcript.json" 2>&1 | tee "$LOG_DIR/record.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
elif [ "${E2E_DICOM_FILE_LIMIT:-0}" = "1" ]; then
    set +e
    "$PYTHON" tools/medical_test_env/dicom_file_limit_e2e.py \
        --fifo-in "$FIFO.in" --serial-log "$SERIAL_LOG" --dicom-port "$DICOM_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" 2>&1 | tee "$LOG_DIR/dicom-file-limit.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
elif [ "${E2E_SMART:-0}" = "1" ]; then
    set +e
    "$PYTHON" tools/medical_test_env/smart_e2e.py \
        --fifo-in "$FIFO.in" --serial-log "$SERIAL_LOG" \
        --fhir-port "$FHIR_PORT" --mllp-port "$MLLP_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" 2>&1 | tee "$LOG_DIR/smart.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
elif [ "${E2E_DICOM_TOOLKIT:-0}" = "1" ]; then
    set +e
    "$TOOLKIT_VENV/bin/python" tools/medical_test_env/dicom_toolkit_e2e.py \
        --fifo-in "$FIFO.in" --serial-log "$SERIAL_LOG" \
        --dicom-port "$DICOM_PORT" --mllp-port "$MLLP_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" 2>&1 | tee "$LOG_DIR/dicom-toolkit.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
elif [ "${E2E_MEDSTREAM:-0}" = "1" ]; then
    set +e
    "$PYTHON" tools/medical_test_env/medstream_e2e.py \
        --fifo-in "$FIFO.in" --serial-log "$SERIAL_LOG" \
        --mllp-port "$MLLP_PORT" --phd-port "$PHD_PORT" --fhir-port "$FHIR_PORT" \
        --dicom-port "$DICOM_PORT" \
        --state-dir "$STATE_DIR" --server-cert "$SERVER_CERT" 2>&1 | tee "$LOG_DIR/medstream.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
else
    set +e
    "$PYTHON" tools/medical_test_env/clients.py \
        --fhir-port "$FHIR_PORT" \
        --mllp-port "$MLLP_PORT" \
        --dicom-port "$DICOM_PORT" \
        --phd-port "$PHD_PORT" \
        --grpc-port "$GRPC_PORT" \
        --state-dir "$STATE_DIR" \
        --server-cert "$SERVER_CERT" 2>&1 | tee "$LOG_DIR/clients.log"
    CLIENT_RC=${PIPESTATUS[0]}
    set -e
fi

# KEYS-5 Review Focus 4: a client that cannot verify our scheme must get an
# alert before ServerHello (P-256 identity vs an ed25519-only client).
if [ "${E2E_ADVERSARIAL:-0}" != "1" ] && [ "$TLS_IDENTITY_ALG" = "p256" ] && openssl version 2>/dev/null | grep -q '^OpenSSL 3'; then
    if openssl s_client -connect "127.0.0.1:$FHIR_PORT" -tls1_3 -sigalgs ed25519 \
        </dev/null >"$LOG_DIR/sigalgs-probe.log" 2>&1; then
        echo "run_e2e: FAIL - ed25519-only client completed a handshake with a P-256 identity" >&2
        CLIENT_RC=1
    elif ! grep -qi "handshake failure" "$LOG_DIR/sigalgs-probe.log"; then
        echo "run_e2e: FAIL - sigalgs probe did not end in handshake_failure ($LOG_DIR/sigalgs-probe.log)" >&2
        CLIENT_RC=1
    fi
fi

# KEYS-12: KeyUpdate in both directions mid-session, then application data.
# s_client only recognises its "K" command in interactive mode (no -quiet /
# -ign_eof), so stdin is held open with sleeps.
if [ "${E2E_ADVERSARIAL:-0}" != "1" ] && openssl version 2>/dev/null | grep -q '^OpenSSL 3'; then
    # No request line may start with Q, C, R or K: s_client can hand its input
    # over line by line and treats those letters as commands, so a
    # "Connection: close" header made it reconnect (CI, 2026-12-15).
    # The request must follow soon after the connection opens (the server
    # closes an idle HTTPS connection), and the reply can take many seconds
    # under emulation, so the wait is after the request.
    { sleep 3; printf 'K\n'; sleep 3
      printf 'GET /fhir/metadata HTTP/1.1\r\nHost: nexusai-device\r\n\r\n'
      sleep 30; } | openssl s_client -connect "127.0.0.1:$FHIR_PORT" -tls1_3 -msg \
        -cert "$STATE_DIR/client.crt" -key "$STATE_DIR/client.key" \
        -CAfile "$SERVER_CERT" >"$LOG_DIR/keyupdate-probe.log" 2>&1 || true
    if [ "$(grep -c "KeyUpdate" "$LOG_DIR/keyupdate-probe.log")" -lt 2 ] \
        || ! grep -q "HTTP/1.1 200" "$LOG_DIR/keyupdate-probe.log"; then
        echo "run_e2e: FAIL - KeyUpdate probe (see $LOG_DIR/keyupdate-probe.log)" >&2
        grep -n 'KEYUPDATE\|KeyUpdate\|HTTP/\|DONE\|ERROR\|[Aa]lert\|errno\|closed' "$LOG_DIR/keyupdate-probe.log" | tail -n 20 >&2 || true
        tail -n 30 "$LOG_DIR/keyupdate-probe.log" >&2 || true
        CLIENT_RC=1
    fi
fi

# Require hybrid key agreement by default. Classical identities use migration
# mode and additionally exercise X25519; the default image refuses X25519.
if [ "${E2E_ADVERSARIAL:-0}" != "1" ] && openssl version 2>/dev/null | grep -qE '^OpenSSL (3\.([5-9]|[1-9][0-9])|[4-9])'; then
    for entry in "fhir:$FHIR_PORT" "mllp:$MLLP_PORT" "dicom:$DICOM_PORT" "phd:$PHD_PORT" "grpc:$GRPC_PORT"; do
        name="${entry%%:*}"; port="${entry##*:}"
        groups=(X25519MLKEM768)
        if [ "$TLS_IDENTITY_ALG" != "mldsa65" ]; then groups+=(X25519); fi
        for grp in "${groups[@]}"; do
            probe="$LOG_DIR/pqc-probe-$name-$grp.log"
            alpn=(); [ "$name" = "grpc" ] && alpn=(-alpn h2)
            openssl s_client -connect "127.0.0.1:$port" -tls1_3 -groups "$grp" "${alpn[@]}" \
                -cert "$STATE_DIR/client.crt" -key "$STATE_DIR/client.key" -CAfile "$SERVER_CERT" \
                </dev/null >"$probe" 2>&1 || true
            sleep 1
            if ! grep -qE "Negotiated TLS1.3 group: $grp\$|(Peer|Server) Temp Key: $grp," "$probe"; then
                echo "run_e2e: FAIL - $name:$port did not negotiate $grp (see $probe)" >&2
                CLIENT_RC=1
            fi
        done
        # The liveness build allows classical groups, so the refusal is only
        # checked on the default image.
        if [ "$TLS_IDENTITY_ALG" = "mldsa65" ] && [ "${E2E_LIVENESS:-0}" != "1" ]; then
            probe="$LOG_DIR/pqc-probe-$name-X25519.log"
            openssl s_client -connect "127.0.0.1:$port" -tls1_3 -groups X25519 \
                -cert "$STATE_DIR/client.crt" -key "$STATE_DIR/client.key" -CAfile "$SERVER_CERT" \
                </dev/null >"$probe" 2>&1 || true
            if grep -qE "Negotiated TLS1.3 group: X25519$|(Peer|Server) Temp Key: X25519," "$probe"; then
                echo "run_e2e: FAIL - $name:$port negotiated classical X25519 in the default image" >&2
                CLIENT_RC=1
            fi
        fi
    done
elif [ "${E2E_ADVERSARIAL:-0}" != "1" ]; then
    # Loud, not silent: a runner with OpenSSL < 3.5 (ubuntu-24.04 ships 3.0)
    # produces no post-quantum evidence at all.
    echo "run_e2e: SKIP - PQC-3 group probes need host OpenSSL >= 3.5 (have: $(openssl version 2>/dev/null))" >&2
fi

# A failed liveness run asks the guest before it is stopped: a console that
# answers while the listeners do not is another fault than a guest that hangs.
if [ "$CLIENT_RC" -ne 0 ] && [ "${E2E_LIVENESS:-0}" = "1" ]; then
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        echo "run_e2e: after the failure: QEMU has exited (see $QEMU_LOG)" >&2
    else
        m=$(mark); guest 'svc status\nnet status\nsshd status\n'
        if wait_serial 'svc: fs format' 30 "$m"; then
            echo "run_e2e: after the failure: the console answers" >&2
        else
            echo "run_e2e: after the failure: the console does NOT answer" >&2
        fi
        sleep 3
    fi
    echo "run_e2e: end of the serial log:" >&2
    tail -n 80 "$SERIAL_LOG" >&2
fi

cleanup
QEMU_PID=""

if [ "$CLIENT_RC" -eq 0 ]; then
    echo "run_e2e: PASS"
else
    echo "run_e2e: FAIL (clients rc=$CLIENT_RC; logs in $LOG_DIR)" >&2
fi
exit "$CLIENT_RC"
