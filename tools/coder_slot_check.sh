#!/usr/bin/env bash
# Coder slot end to end on this Mac (2026-11-29): the real kernel under
# QEMU+HVF with the general primary AND the coder pack as raw disk blobs.
# Proves: `llm coder open|status|unload`, the duplicate-pack refusal, the
# `llm route` line, that a script request is authored inside a coder section
# and that the primary is the live model again afterwards.  Float CPU path -
# the board's NPU-staging and memory questions are NOT answered here.
#
#   tools/coder_slot_check.sh [PRIMARY_PACK] [CODER_PACK]
#   LOG=<file> overrides the transcript path.
# Needs both packs (make pack-qwen25 pack-qwen25-coder15).  Not in CI.
set -euo pipefail
cd "$(dirname "$0")/.."
PACK="${1:-.state/qwen25.nxllm}"
CPACK="${2:-.state/qwen25coder15.nxllm}"
LBA=262144
CLBA=3145728
LOG="${LOG:-.state/coder-slot-check.log}"
[ "$(uname -s)" = Darwin ] || { echo "coder_slot_check: needs macOS (QEMU+HVF)"; exit 1; }
command -v expect >/dev/null || { echo "coder_slot_check: expect not found"; exit 1; }
for f in "$PACK" "$CPACK"; do
  [ -f "$f" ] || { echo "coder_slot_check: missing pack $f"; exit 1; }
done
mkdir -p .state
DISK=.state/coder-slot-disk.$$.img
trap 'rm -f "$DISK"' EXIT
echo "coder_slot_check: building the QEMU image ($PACK @ $LBA, $CPACK @ $CLBA)"
make prepare-llm-real-image LLM_REAL_FLAT_PACK="$PACK" LLM_REAL_FLAT_PACK_LBA="$LBA" >/dev/null
cp -c .state/llm-preloaded-encrypted.img "$DISK" 2>/dev/null \
  || cp .state/llm-preloaded-encrypted.img "$DISK"
python3 tools/append_pack_to_image.py --image "$DISK" --pack "$CPACK" --start-lba "$CLBA" >/dev/null
echo "coder_slot_check: building the kernel"
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_CONSOLE_NOTICES=1 \
CARGO_TARGET_DIR=.state/coder-slot-target \
  cargo build --target aarch64-unknown-none \
  --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device >/dev/null 2>&1
expect tools/coder_slot_check.expect "$DISK" \
  .state/coder-slot-target/aarch64-unknown-none/debug/nexusai "$LOG" "$LBA" "$CLBA"
