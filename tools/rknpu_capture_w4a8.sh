#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# Capture RKNPU2 W4A8 (mode 11 = RKNN_INT8_MM_INT4_TO_INT32) regcmd streams
# from Rockchip's closed librknnrt.so on real RK3588 hardware.
#
# Default is intentionally small: MODEL=selftest captures only the 64x64
# validation blob used by `npu int4-selftest` / `npu int4-onehot-trace`.
# Use MODEL=tinyllama-1.1b to capture TinyLlama W4A8 LLM shapes.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MOD_DIR="${REPO_ROOT}/tools/rknpu_capture_regcmd_mod"
HARNESS="${REPO_ROOT}/tools/rknpu_compile_matvec.py"
GEOMETRIES="${RKNPU_GEOMETRIES:-${REPO_ROOT}/tools/rknpu_int8_geometries.json}"
OUT_DIR="${REPO_ROOT}/assets/rknpu_matvec"
PASS2_DIR="${RKNPU_PASS2_DIR:-/tmp/rknpu_capture_w4a8_pass2}"
MARKER_FILE="${RKNPU_CAPTURE_MARKER:-/tmp/rknpu_capture_marker}"
DEBUGFS="/sys/kernel/debug/rknpu_capture"
MODEL_FILTER="${MODEL:-selftest}"
SEQ_WAIT_MS="${RKNPU_SEQ_WAIT_MS:-8000}"

log() { printf '\033[1;36m[w4a8-capture]\033[0m %s\n' "$*"; }
err() { printf '\033[1;31m[w4a8-capture] ERROR:\033[0m %s\n' "$*" >&2; }

if [ "$(id -u)" -ne 0 ]; then
    err "must run as root (kprobes + insmod need CAP_SYS_ADMIN)"; exit 1
fi
if ! grep -qi rk3588 /proc/device-tree/compatible 2>/dev/null; then
    err "this board doesn't look like an RK3588 (/proc/device-tree/compatible)"; exit 1
fi
for tool in make python3 awk; do
    command -v "$tool" >/dev/null 2>&1 || { err "missing '$tool'"; exit 1; }
done
if [ ! -d "/lib/modules/$(uname -r)/build" ] && [ ! -d "/usr/src/linux-headers-$(uname -r)" ]; then
    err "kernel headers missing: apt install linux-headers-\$(uname -r)"; exit 1
fi
[ -f "${HARNESS}" ] || { err "harness not found: ${HARNESS}"; exit 1; }
[ -f "${GEOMETRIES}" ] || { err "geometry file not found: ${GEOMETRIES}"; exit 1; }
mkdir -p "${OUT_DIR}" "${PASS2_DIR}"

log "building capture kernel module..."
make -C "${MOD_DIR}" >/tmp/rknpu_mod_build.log 2>&1 || {
    err "module build failed; see /tmp/rknpu_mod_build.log"
    tail -20 /tmp/rknpu_mod_build.log >&2
    exit 1
}

rmmod rknpu_capture_regcmd 2>/dev/null || true
log "loading rknpu_capture_regcmd.ko ..."
insmod "${MOD_DIR}/rknpu_capture_regcmd.ko" || {
    err "insmod failed (is rknpu_submit kprobe-able? dmesg | tail)"
    exit 1
}
cleanup() { rmmod rknpu_capture_regcmd 2>/dev/null || true; }
trap cleanup EXIT

mount | grep -q debugfs || mount -t debugfs none /sys/kernel/debug 2>/dev/null || true
[ -r "${DEBUGFS}/stats" ] || {
    err "debugfs interface missing at ${DEBUGFS}"
    dmesg | tail -5 >&2
    exit 1
}

mod_seq() { awk -F'[= ]' '{print $4}' "${DEBUGFS}/stats" 2>/dev/null || echo 0; }
mod_len() { awk -F'[= ]' '{print $2}' "${DEBUGFS}/stats" 2>/dev/null || echo 0; }
read_regcmd() { cat "${DEBUGFS}/last_regcmd" > "$1"; }

run_pass() {
    local dest="$1"; mkdir -p "$dest"
    echo "idle" > "${MARKER_FILE}"

    log "launching W4A8 harness → ${dest} (filter=${MODEL_FILTER})"
    RKNPU_CAPTURE_MARKER="${MARKER_FILE}" ${RKNPU_LIBRT:+RKNPU_LIBRT="${RKNPU_LIBRT}"} \
        python3 "${HARNESS}" \
            --force \
            --geometry-file "${GEOMETRIES}" \
            --mode 11 \
            --row-bytes half \
            --filter "${MODEL_FILTER}" \
        >/tmp/rknpu_w4a8_harness.log 2>&1 &
    local hpid=$!

    local cur="" seq_at_begin captured
    while kill -0 "${hpid}" 2>/dev/null || [ "$(cat "${MARKER_FILE}" 2>/dev/null)" != "idle" ]; do
        local marker phase blob
        marker="$(cat "${MARKER_FILE}" 2>/dev/null || echo idle)"
        phase="${marker%% *}"; blob="${marker#* }"
        if [ "${phase}" = "begin" ] && [ "${blob}" != "${cur}" ]; then
            cur="${blob}"; seq_at_begin="$(mod_seq)"; captured=0
            local waited=0
            while [ "$waited" -lt "${SEQ_WAIT_MS}" ]; do
                if [ "$(mod_seq)" != "${seq_at_begin}" ] && [ "$(mod_len)" -gt 0 ]; then
                    read_regcmd "${dest}/${cur}"
                    log "  captured ${cur} ($(mod_len) bytes)"
                    captured=1; break
                fi
                [ "$(cat "${MARKER_FILE}" 2>/dev/null)" = "end ${cur}" ] && break
                sleep 0.02; waited=$((waited + 20))
            done
            [ "$captured" -eq 0 ] && err "  no submit captured for ${cur}"
        fi
        sleep 0.01
    done
    wait "${hpid}" 2>/dev/null || err "harness exited non-zero; see /tmp/rknpu_w4a8_harness.log"
}

log "=== PASS 1 (template blobs) ==="
run_pass "${OUT_DIR}"
log "=== PASS 2 (differential addresses) ==="
run_pass "${PASS2_DIR}"

log "=== discovering address patch-offsets (diff pass1 vs pass2) ==="
shopt -s nullglob
for blob in "${OUT_DIR}"/*_m11.rknnblob; do
    name="$(basename "${blob}")"
    b2="${PASS2_DIR}/${name}"
    [ -f "${b2}" ] || { err "  ${name}: no pass-2 capture, skipping"; continue; }
    off_base="${OUT_DIR}/${name%.rknnblob}.offsets"
    if offsets="$(python3 "${REPO_ROOT}/tools/rknpu_diff_offsets.py" "$blob" "$b2" 2>/tmp/rknpu_diff_err)"; then
        echo "${offsets}" > "${off_base}"
        log "  ${name}: patch offsets (in wt out) = ${offsets}"
    else
        err "  ${name}: $(cat /tmp/rknpu_diff_err)"
        err "         inspect manually before trusting this blob"
    fi
done

n_blob=$(ls "${OUT_DIR}"/*_m11.rknnblob 2>/dev/null | wc -l | tr -d ' ')
n_off=$(ls "${OUT_DIR}"/*_m11.offsets 2>/dev/null | wc -l | tr -d ' ')
log "done: ${n_blob} W4A8 blob(s), ${n_off} with offsets, in ${OUT_DIR}"
log "next: copy *_m11.* back to the dev host and rebuild NexusAI."
rm -rf "${PASS2_DIR}"
