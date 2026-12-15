#!/usr/bin/env bash
# `agent plan bench` on this Mac (QEMU+HVF, real primary model) - see
# tools/plan_bench_mac.expect.  Needs the prepared LLM disk
# (`make prepare-llm-real-image`); it is opened with snapshot=on, so the
# image is never written.  Extra arguments are console commands sent before
# the bench, e.g.:   tools/plan_bench_mac.sh "agent plan-minsteps off"
#   DISK=<img> FS_KEY_SEED=<fs_key_seed.bin> LOG=<file> override the defaults.
set -euo pipefail
cd "$(dirname "$0")/.."
DISK="${DISK:-.state/llm-preloaded-encrypted.img}"
SEED="${FS_KEY_SEED:-.state/fs_key_seed.bin}"
LOG="${LOG:-.state/plan-bench-mac.log}"
[ "$(uname -s)" = Darwin ] || { echo "plan_bench_mac: needs macOS (QEMU+HVF)"; exit 1; }
command -v expect >/dev/null || { echo "plan_bench_mac: expect not found"; exit 1; }
[ -f "$DISK" ] || { echo "plan_bench_mac: missing $DISK (make prepare-llm-real-image)"; exit 1; }
[ -f "$SEED" ] || { echo "plan_bench_mac: missing $SEED"; exit 1; }
mkdir -p .state
echo "plan_bench_mac: building the kernel"
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_FS_KEY_SEED_PATH="$SEED" \
NEXUSAI_CONSOLE_NOTICES=1 \
CARGO_TARGET_DIR=.state/plan-bench-target \
  cargo build --target aarch64-unknown-none \
  --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device >/dev/null 2>&1
expect tools/plan_bench_mac.expect "$DISK" \
  .state/plan-bench-target/aarch64-unknown-none/debug/nexusai "$LOG" "$@"
echo "plan_bench_mac: verdicts"
tr '\r' '\n' < "$LOG" | sed $'s/\x1b\\[[0-9;]*[A-Za-z]//g' \
  | grep -a -E "plan bench (author|pass)|\[[0-9]+/[0-9]+\]|  -> |plan completed from request|^\{\"name\"" || true
