#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# rknpu_capture_int4.sh — capture RKNPU2 INT4 (mode 10) matmul regcmd
# streams from the closed librknnrt.so on a real RK3588 board, AND
# auto-discover the input/weight/output address patch-offsets via a
# two-pass differential diff.
#
# This is the HARDWARE step for NexusAI's INT4 NPU offload. It does NOT
# require knowing the (unpublished) INT4 proc_precision constant — the
# closed runtime emits the stream and we snapshot the bytes the kernel
# receives. The differential diff then tells the kernel WHERE the baked
# input/weight/output DMA addresses live so it can patch them at runtime
# (their byte offsets differ from the open INT8 generator's 170/242/458).
#
#   ┌─ Orange Pi 5 (RK3588), Ubuntu/Armbian, as root ──────────────────┐
#   │  sudo tools/rknpu_capture_int4.sh                                 │
#   └───────────────────────────────────────────────────────────────────┘
#   Produces, per geometry:
#     assets/rknpu_matvec/<rows>x<cols>x<row_bytes>_m10.rknnblob   (template)
#     assets/rknpu_matvec/<rows>x<cols>x<row_bytes>_m10.offsets    ("in wt out")
#   Then: scp assets/rknpu_matvec/*_m10.* back to the dev host; build.rs
#   (after the INT4-capture-wire plan lands) bakes both.
#
# Capture mechanism: the kprobe kernel module at
# tools/rknpu_capture_regcmd_mod/ snapshots the regcmd buffer in-kernel
# at each DRM_IOCTL_RKNPU_SUBMIT and exposes it via debugfs
# (/sys/kernel/debug/rknpu_capture/{last_regcmd,stats}). This avoids the
# CONFIG_STRICT_DEVMEM problem of the /dev/mem path entirely.
#
# Requirements (Ubuntu/Armbian on RK3588):
#   sudo apt install build-essential linux-headers-$(uname -r) python3
#   # plus librknnrt.so reachable (rockchip-rknpu2 pkg or rknn-toolkit2),
#   # and CONFIG_KPROBES=y (default on Radxa/Armbian images).
#
# NOTE: This tool can only be validated on actual RK3588 silicon. Run it
# on the board; if the kprobe symbol or struct offsets differ on your
# kernel, see the TROUBLESHOOTING section at the bottom.

set -euo pipefail

# ── Config ────────────────────────────────────────────────────────────
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MOD_DIR="${REPO_ROOT}/tools/rknpu_capture_regcmd_mod"
HARNESS="${REPO_ROOT}/tools/rknpu_compile_matvec.py"
OUT_DIR="${REPO_ROOT}/assets/rknpu_matvec"
PASS2_DIR="${RKNPU_PASS2_DIR:-/tmp/rknpu_capture_int4_pass2}"
MARKER_FILE="${RKNPU_CAPTURE_MARKER:-/tmp/rknpu_capture_marker}"
DEBUGFS="/sys/kernel/debug/rknpu_capture"
MODE_FILTER="${RKNPU_MODE:-10}"          # 10 = RKNN_INT4_MM_INT4_TO_INT16
MODEL_FILTER="${MODEL:-}"                # optional, e.g. tinyllama-1.1b
SEQ_WAIT_MS="${RKNPU_SEQ_WAIT_MS:-8000}" # per-geometry timeout for a submit

log() { printf '\033[1;36m[int4-capture]\033[0m %s\n' "$*"; }
err() { printf '\033[1;31m[int4-capture] ERROR:\033[0m %s\n' "$*" >&2; }

# ── Preflight ───────────────────────────────────────────────────────────
if [ "$(id -u)" -ne 0 ]; then
    err "must run as root (kprobes + insmod need CAP_SYS_ADMIN)"; exit 1
fi
if ! grep -qi rk3588 /proc/device-tree/compatible 2>/dev/null; then
    err "this board doesn't look like an RK3588 (/proc/device-tree/compatible)."
    err "INT4 capture only makes sense on RK3588/RK3588S (Orange Pi 5, Rock 5...)."; exit 1
fi
# A prebuilt .ko (baked by the flash-image pipeline, built against matching
# kernel source) lets us skip the on-board toolchain+headers entirely — the
# 26.5.1 headers deb is broken for out-of-tree builds, so this is the norm.
PREBUILT_KO="${MOD_DIR}/rknpu_capture_regcmd.ko"
if [ ! -f "${PREBUILT_KO}" ]; then
    for tool in make python3 awk; do
        command -v "$tool" >/dev/null 2>&1 || { err "missing '$tool' (apt install build-essential python3)"; exit 1; }
    done
    if [ ! -d "/lib/modules/$(uname -r)/build" ] && [ ! -d "/usr/src/linux-headers-$(uname -r)" ]; then
        err "kernel headers missing — apt install linux-headers-\$(uname -r)"; exit 1
    fi
else
    command -v python3 >/dev/null 2>&1 || { err "missing 'python3'"; exit 1; }
fi
[ -f "${HARNESS}" ] || { err "harness not found: ${HARNESS}"; exit 1; }
mkdir -p "${OUT_DIR}" "${PASS2_DIR}"

# ── Build (if needed) + load the capture module ──────────────────────────
if [ -f "${PREBUILT_KO}" ]; then
    log "using prebuilt capture kernel module (skipping on-board build)"
else
    log "building capture kernel module..."
    make -C "${MOD_DIR}" >/tmp/rknpu_mod_build.log 2>&1 || { err "module build failed — see /tmp/rknpu_mod_build.log"; tail -20 /tmp/rknpu_mod_build.log >&2; exit 1; }
fi

# Reload cleanly if already present.
rmmod rknpu_capture_regcmd 2>/dev/null || true
log "loading rknpu_capture_regcmd.ko ..."
insmod "${MOD_DIR}/rknpu_capture_regcmd.ko" || { err "insmod failed (is rknpu_submit kprobe-able? dmesg | tail)"; exit 1; }
cleanup() { rmmod rknpu_capture_regcmd 2>/dev/null || true; }
trap cleanup EXIT

mount | grep -q debugfs || mount -t debugfs none /sys/kernel/debug 2>/dev/null || true
[ -r "${DEBUGFS}/stats" ] || { err "debugfs interface missing at ${DEBUGFS} (module load problem?)"; dmesg | tail -5 >&2; exit 1; }
dmesg | tail -1 | grep -q "kprobe armed on rknpu_submit" && log "kprobe armed ✓" || log "module loaded (check 'dmesg | tail' for the armed message)"

# ── debugfs helpers ──────────────────────────────────────────────────────
mod_seq() { awk -F'[= ]' '{print $4}' "${DEBUGFS}/stats" 2>/dev/null || echo 0; }   # "len=N seq=N drops=N" → field for seq
mod_len() { awk -F'[= ]' '{print $2}' "${DEBUGFS}/stats" 2>/dev/null || echo 0; }
read_regcmd() { cat "${DEBUGFS}/last_regcmd" > "$1"; }   # read fop returns exactly `len` bytes

# ── One capture pass: run the harness, correlate markers→seq→regcmd ──────
# Args: $1 = output dir for this pass.
run_pass() {
    local dest="$1"; mkdir -p "$dest"
    echo "idle" > "${MARKER_FILE}"

    # Launch the harness (writes "begin <name>"/"end <name>" markers around
    # each rknn_matmul_run, which triggers the submit the module captures).
    # The harness reads geometries from tools/rknpu_geometries.json — all
    # mode 10 (INT4) — so no mode flag is needed; --filter narrows by model.
    # --inter-geometry-pause (default 0.5s) gives this reader time to flush.
    log "launching harness → ${dest}${MODEL_FILTER:+  (--filter ${MODEL_FILTER})}"
    # RKNPU_LIBRT, if set, is already in this process's environment (it
    # arrived via the `sudo RKNPU_LIBRT=... script.sh` prefix or an export),
    # so python3 inherits it automatically — no need to re-assign it here.
    # (A previous `${RKNPU_LIBRT:+RKNPU_LIBRT="${RKNPU_LIBRT}"}` prefix tried
    # to do this dynamically, but bash only recognizes NAME=value as an env
    # prefix when it's written that way literally, not when it's the *result*
    # of expanding another variable — so that expansion became a bogus first
    # word that bash tried to execute as a command, failing with "No such
    # file or directory".)
    RKNPU_CAPTURE_MARKER="${MARKER_FILE}" \
        python3 "${HARNESS}" ${MODEL_FILTER:+--filter "${MODEL_FILTER}"} \
        >/tmp/rknpu_harness.log 2>&1 &
    local hpid=$!

    local cur="" seq_at_begin captured
    while kill -0 "${hpid}" 2>/dev/null || [ "$(cat "${MARKER_FILE}" 2>/dev/null)" != "idle" ]; do
        local marker phase blob
        marker="$(cat "${MARKER_FILE}" 2>/dev/null || echo idle)"
        phase="${marker%% *}"; blob="${marker#* }"
        if [ "${phase}" = "begin" ] && [ "${blob}" != "${cur}" ]; then
            cur="${blob}"; seq_at_begin="$(mod_seq)"; captured=0
            # Wait (bounded) for the submit that this geometry triggers.
            local waited=0
            while [ "$waited" -lt "${SEQ_WAIT_MS}" ]; do
                if [ "$(mod_seq)" != "${seq_at_begin}" ] && [ "$(mod_len)" -gt 0 ]; then
                    read_regcmd "${dest}/${cur}"
                    # v10: the blob is ALL tasks concatenated. Snapshot stats
                    # (which carries "tasks=N len0=.. len1=..") into a sidecar
                    # so the concatenated blob can be split back per task.
                    cat "${DEBUGFS}/stats" > "${dest}/${cur%.rknnblob}.tasklens" 2>/dev/null || true
                    log "  captured ${cur} ($(mod_len) bytes, $(awk -F'tasks=' '{print $2}' "${DEBUGFS}/stats" 2>/dev/null | awk '{print $1}') tasks)"
                    captured=1; break
                fi
                # bail early if harness already moved past this geometry
                [ "$(cat "${MARKER_FILE}" 2>/dev/null)" = "end ${cur}" ] && break
                sleep 0.02; waited=$((waited + 20))
            done
            [ "$captured" -eq 0 ] && err "  no submit captured for ${cur} (timeout) — kprobe/marker mismatch?"
        fi
        sleep 0.01
    done
    wait "${hpid}" 2>/dev/null || err "harness exited non-zero — see /tmp/rknpu_harness.log"
}

# ── Pass 1 → real output dir ; Pass 2 → temp dir (different DMA addrs) ────
log "=== PASS 1 (template blobs) ==="
run_pass "${OUT_DIR}"
log "=== PASS 2 (differential — fresh buffer addresses) ==="
run_pass "${PASS2_DIR}"

# ── Differential offset discovery ────────────────────────────────────────
# Two captures of the SAME geometry differ ONLY in the baked input/weight/
# output DMA addresses. The 4-byte-aligned byte ranges that differ are the
# address patch-sites. Emit "<in> <wt> <out>" to <name>.offsets.
log "=== discovering address patch-offsets (diff pass1 vs pass2) ==="
shopt -s nullglob
for blob in "${OUT_DIR}"/*_m10.rknnblob; do
    name="$(basename "${blob}")"
    b2="${PASS2_DIR}/${name}"
    [ -f "${b2}" ] || { err "  ${name}: no pass-2 capture, skipping offsets"; continue; }
    # Single source of truth for the differential diff — coalesces CONTIGUOUS
    # differing bytes into runs (the address fields are 4-byte values at
    # unaligned offsets op*8+2, so 4-byte-word snapping would split each into
    # two "fields" and falsely report AMBIG). Prints "in wt out" on success,
    # a WARNING (rc≠0) otherwise. See tools/rknpu_diff_offsets.py --self-test.
    off_base="${OUT_DIR}/${name%.rknnblob}.offsets"
    if offsets="$(python3 "${REPO_ROOT}/tools/rknpu_diff_offsets.py" "$blob" "$b2" 2>/tmp/rknpu_diff_err)"; then
        echo "${offsets}" > "${off_base}"
        log "  ${name}: patch offsets (in wt out) = ${offsets} → ${name%.rknnblob}.offsets"
    else
        err "  ${name}: $(cat /tmp/rknpu_diff_err)"
        err "         (not exactly 3 address fields — inspect manually before trusting)"
    fi
done

# ── Summary ──────────────────────────────────────────────────────────────
n_blob=$(ls "${OUT_DIR}"/*_m10.rknnblob 2>/dev/null | wc -l | tr -d ' ')
n_off=$(ls "${OUT_DIR}"/*_m10.offsets 2>/dev/null | wc -l | tr -d ' ')
log "done: ${n_blob} INT4 blob(s), ${n_off} with discovered offsets, in ${OUT_DIR}"
log "next: scp ${OUT_DIR}/*_m10.* back to the dev host, then build (after the"
log "      INT4-capture-wire plan lands so build.rs bakes the .offsets sidecar)."
rm -rf "${PASS2_DIR}"

# ── TROUBLESHOOTING ───────────────────────────────────────────────────────
# * insmod fails / no "kprobe armed": your kernel may not export
#   `rknpu_submit`. Check `sudo cat /proc/kallsyms | grep rknpu_submit`.
#   If absent, the symbol name differs — edit `.symbol_name` in
#   tools/rknpu_capture_regcmd_mod/rknpu_capture_regcmd.c.
# * "no submit captured (timeout)": the harness isn't reaching the int4
#   path. Check /tmp/rknpu_harness.log — librknnrt must expose
#   RKNN_INT4_MM_INT4_TO_INT16 (mode 10); update librknnrt.so if old.
# * struct offsets: rknpu_task_min/rknpu_submit_min field offsets in the
#   module mirror rknpu-ioctl.h; if your kernel's struct differs the
#   captured bytes will be garbage — verify against your kernel's
#   drivers/rknpu/include/rknpu_ioctl.h.
# * AMBIG offsets: the int4 regcmd baked >3 distinct addresses that move
#   between passes (e.g. a scratch/bias buffer). Inspect the listed word
#   offsets; the input/weight/output are typically the 3 that also appear
#   in the int8 stream's CNA_FEATURE_DATA_ADDR / CNA_DCOMP_ADDR0 /
#   DPU_DST_BASE_ADD positions. Cross-check with a single-geometry run.
