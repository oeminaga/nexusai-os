#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0
#
# rknpu_capture_regcmd.sh — capture RKNPU2 regcmd buffers as the kernel
# receives them via DRM_IOCTL_RKNPU_SUBMIT, attribute them to LLM matvec
# geometries via the marker file written by rknpu_compile_matvec.py,
# and write each as a .rknnblob the NexusAI build will bundle.
#
# Where this fits:
#   Orange Pi 5 (RK3588):
#     Terminal 1:  sudo tools/rknpu_capture_regcmd.sh
#     Terminal 2:  sudo python3 tools/rknpu_compile_matvec.py
#   Then copy assets/rknpu_matvec/*.rknnblob back to the dev host and
#   `cargo build` — build.rs picks them up and bakes them into the kernel.
#
# Requirements:
#   * Linux 5.10+ on RK3588 / RK3588S (rockchip-linux kernel branch)
#   * CONFIG_KPROBES=y, CONFIG_KPROBE_EVENTS=y (default on Radxa images)
#   * Either bpftrace (apt install bpftrace) OR the dynamic ftrace
#     kprobe interface at /sys/kernel/debug/tracing/kprobe_events
#   * root (kprobes require CAP_SYS_ADMIN; reading regcmd buffers from
#     the running rknn-server / harness process needs ptrace_attach)
#
# The capture strategy:
#   1. kprobe the kernel's rknpu_submit() function (or
#      rknpu_job_subcore_commit_pc() — fallback) to learn (a) the PA of
#      the regcmd buffer and (b) its size in bytes.
#   2. Use /dev/mem (with strict-devmem off) or /proc/<pid>/pagemap +
#      /proc/<pid>/mem to read those bytes back to userspace.
#   3. Poll the marker file written by the Python harness to learn
#      which geometry the just-captured buffer belongs to.
#   4. Write assets/rknpu_matvec/<basename>.rknnblob.
#
# This script implements the bpftrace primary path.  If bpftrace is
# unavailable, see the FALLBACK section near the bottom.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUTPUT_DIR="${REPO_ROOT}/assets/rknpu_matvec"
MARKER_FILE="${RKNPU_CAPTURE_MARKER:-/tmp/rknpu_capture_marker}"
BPFTRACE_OUT="${BPFTRACE_OUT:-/tmp/rknpu_capture.bt.log}"
TMP_REGCMD="${TMP_REGCMD:-/tmp/rknpu_capture.regcmd}"

# ── Preflight ─────────────────────────────────────────────────────────

if [ "$(id -u)" -ne 0 ]; then
    echo "error: must run as root (kprobes + reading remote process mem)" >&2
    exit 1
fi

if ! grep -q "rk3588" /proc/device-tree/compatible 2>/dev/null; then
    echo "warn: /proc/device-tree/compatible doesn't mention rk3588 — capture"
    echo "      will run anyway but you almost certainly want this on an"
    echo "      RK3588 / RK3588S board (Orange Pi 5, Radxa Rock 5, etc.)"
fi

if ! command -v bpftrace >/dev/null 2>&1; then
    cat >&2 <<'EOF'
error: bpftrace not installed.

  On Ubuntu/Debian:   sudo apt install bpftrace
  On Armbian:         sudo apt install bpftrace
  On Rockchip stock:  build from source — https://github.com/iovisor/bpftrace

  If you can't install bpftrace, see the FALLBACK section at the bottom
  of this script for instructions on using raw ftrace kprobe_events
  instead.
EOF
    exit 1
fi

mkdir -p "${OUTPUT_DIR}"

# Reset marker and temp files.
echo "idle" > "${MARKER_FILE}"
: > "${BPFTRACE_OUT}"
rm -f "${TMP_REGCMD}"

# ── bpftrace program ──────────────────────────────────────────────────
#
# We kprobe rknpu_submit() — the entry point that the DRM ioctl
# dispatcher calls.  Its second argument is a `struct rknpu_submit *`
# (data field from drm_ioctl).  We pull the first task's regcmd_addr
# and regcfg_amount, print them, and userspace below pulls the bytes
# from /dev/mem.
#
# Field offsets (kept in sync with rknpu-ioctl.h):
#   struct rknpu_submit
#     u64 task_obj_addr   at offset 0x18
#     u32 task_number     at offset 0x0c
#   struct rknpu_task (one element of the task array)
#     u32 regcfg_amount   at offset 0x18
#     u64 regcmd_addr     at offset 0x20
#
# Important: rknpu_submit's signature in older kernel versions takes
# (drm_device, data, drm_file) like a DRM ioctl handler, so the
# rknpu_submit pointer is arg1, not arg0.  Newer kernels may wrap it.
# We probe both candidate functions and key off whichever fires.

BPFTRACE_SCRIPT="${BPFTRACE_SCRIPT:-/tmp/rknpu_capture.bt}"
cat > "${BPFTRACE_SCRIPT}" <<'BT'
BEGIN
{
    printf("rknpu_capture: bpftrace armed, waiting for ioctl...\n");
}

kprobe:rknpu_submit
/comm != "bpftrace"/
{
    $submit = (uint64)arg1;
    $task_obj_addr = *((uint64 *)($submit + 0x18));
    $task_number = *((uint32 *)($submit + 0x0c));
    $first_task = $task_obj_addr;
    $regcfg_amount = *((uint32 *)($first_task + 0x18));
    $regcmd_addr = *((uint64 *)($first_task + 0x20));
    printf("REGCMD pid=%d comm=%s task_n=%u regcfg_amount=%u regcmd_addr=0x%lx\n",
           pid, comm, $task_number, $regcfg_amount, $regcmd_addr);
}

kprobe:rknpu_job_subcore_commit_pc
/comm != "bpftrace"/
{
    // Fallback target if rknpu_submit isn't probable in this build.
    // Signature: (rknpu_device *, rknpu_job *, subcore_idx).
    // job->first_task is at a build-dependent offset; left as guidance.
    printf("FALLBACK_HIT pid=%d comm=%s\n", pid, comm);
}
BT

# ── Launch bpftrace in the background ─────────────────────────────────

echo "starting bpftrace (script: ${BPFTRACE_SCRIPT}, log: ${BPFTRACE_OUT})"
bpftrace "${BPFTRACE_SCRIPT}" > "${BPFTRACE_OUT}" 2>&1 &
BPFTRACE_PID=$!
trap 'kill ${BPFTRACE_PID} 2>/dev/null || true' EXIT

# Wait for bpftrace to arm.
for _ in $(seq 1 50); do
    if grep -q "armed" "${BPFTRACE_OUT}" 2>/dev/null; then
        break
    fi
    sleep 0.1
done

# ── Polling loop ──────────────────────────────────────────────────────
#
# Tail the bpftrace log line-by-line; each REGCMD line gives us a PA +
# size.  Read those bytes from /dev/mem and write them to the output
# blob whose basename comes from the marker file.

echo "watching ${BPFTRACE_OUT} and ${MARKER_FILE}"
echo "→ run \`sudo python3 tools/rknpu_compile_matvec.py\` in another terminal."
echo

current_blob=""
last_marker=""

# Poll every 50ms; cheap.
while true; do
    # Refresh the marker.
    if [ -r "${MARKER_FILE}" ]; then
        marker="$(cat "${MARKER_FILE}" 2>/dev/null || true)"
        if [ "${marker}" != "${last_marker}" ]; then
            last_marker="${marker}"
            # Expect "begin <basename>" or "end <basename>" or "idle".
            phase="${marker%% *}"
            blob="${marker#* }"
            if [ "${phase}" = "begin" ]; then
                current_blob="${blob}"
            elif [ "${phase}" = "end" ]; then
                current_blob=""
            fi
        fi
    fi

    # Consume any new REGCMD lines from bpftrace.
    if [ -s "${BPFTRACE_OUT}" ]; then
        # tail -n +1 always grabs from the start; we use awk to find
        # unprocessed lines via a sentinel line we drop in after each
        # capture.
        new_lines=$(awk '/^REGCMD/{print; exit_done=1} END{}' "${BPFTRACE_OUT}" || true)
        if [ -n "${new_lines}" ]; then
            while IFS= read -r line; do
                # Parse: REGCMD pid=N comm=X task_n=N regcfg_amount=N regcmd_addr=0xHEX
                pid=$(echo "${line}" | sed -n 's/.*pid=\([0-9]*\).*/\1/p')
                amount=$(echo "${line}" | sed -n 's/.*regcfg_amount=\([0-9]*\).*/\1/p')
                addr=$(echo "${line}" | sed -n 's/.*regcmd_addr=0x\([0-9a-f]*\).*/\1/p')
                if [ -z "${addr}" ] || [ -z "${amount}" ]; then
                    continue
                fi

                # regcfg_amount is a count of 32-bit words.
                size=$((amount * 4))

                if [ -z "${current_blob}" ]; then
                    echo "  (no marker — drop) addr=0x${addr} size=${size}"
                    continue
                fi

                out_path="${OUTPUT_DIR}/${current_blob}"
                echo "  capture pid=${pid} addr=0x${addr} size=${size} → ${current_blob}"

                # Try /dev/mem first (works when CONFIG_STRICT_DEVMEM=n
                # or the address is in an exempt region — DMA-coherent
                # NPU buffers usually are).  Fall back to /proc/pid/mem
                # via a virt addr lookup, but that requires pagemap
                # plumbing — left as a future improvement.
                if [ -e /dev/mem ]; then
                    dd if=/dev/mem bs=1 \
                       skip=$((16#${addr})) \
                       count="${size}" \
                       of="${out_path}" \
                       status=none 2>/dev/null && {
                        echo "    wrote ${size} bytes"
                    } || {
                        echo "    /dev/mem read failed (strict-devmem?), see FALLBACK section" >&2
                    }
                else
                    echo "    /dev/mem missing, see FALLBACK section" >&2
                fi

                # Truncate the bpftrace log so we don't re-process.
                : > "${BPFTRACE_OUT}"
            done <<< "${new_lines}"
        fi
    fi

    sleep 0.05
done

# ── FALLBACK: kernel module ───────────────────────────────────────────
#
# If bpftrace + /dev/mem fails on your board (CONFIG_STRICT_DEVMEM=y,
# bpftrace missing, or rknpu_submit isn't probable in your kernel
# build), use the drop-in kernel module at
# tools/rknpu_capture_regcmd_mod/.  It does the same kprobe + memcpy
# but inside the kernel, then exposes the captured buffer via debugfs.
#
#   # On the Orange Pi 5:
#   sudo apt install linux-headers-$(uname -r)
#   cd tools/rknpu_capture_regcmd_mod
#   make
#   sudo insmod rknpu_capture_regcmd.ko
#   # Verify:
#   dmesg | tail -1     # → "kprobe armed on rknpu_submit; ..."
#   ls /sys/kernel/debug/rknpu_capture/
#
# Then either:
#   - poll /sys/kernel/debug/rknpu_capture/stats for seq increments
#     between Python harness iterations, OR
#   - run a small reader loop that copies last_regcmd to the right
#     .rknnblob after each marker transition (left as a small follow-up
#     wrapping this script's polling loop to read from debugfs instead
#     of /dev/mem)
#
# To unload:  sudo rmmod rknpu_capture_regcmd
