#!/usr/bin/env bash
# Build and run real LLM/agent benchmarks on a local QEMU edge image.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT="$(pwd)"
DISK="${DISK:-$ROOT/.state/llm-preloaded-encrypted.img}"
SEED="${FS_KEY_SEED:-$ROOT/.state/fs_key_seed.bin}"
OUT="${OUT:-$ROOT/.state/edgebench}"
TARGET="${CARGO_TARGET_DIR:-$ROOT/.state/edgebench-target}"
MODELS="${MODELS:-primary,planner}"
QUICK="${QUICK:-1}"
MEM_MB="${EDGEBENCH_MEM_MB:-4096}"

if [ ! -f "$DISK" ]; then
    echo "edgebench: missing $DISK (run: make prepare-llm-real-image)" >&2
    exit 1
fi
if [ ! -f "$SEED" ]; then
    echo "edgebench: missing $SEED (provision the FS key seed first)" >&2
    exit 1
fi
if ! command -v qemu-system-aarch64 >/dev/null 2>&1; then
    echo "edgebench: qemu-system-aarch64 not found" >&2
    exit 1
fi
PLANNER_DISK="${PLANNER_DISK:-$ROOT/.state/edgebench-planner.img}"
if [ ! -f "$PLANNER_DISK" ]; then
    if [ ! -f "$ROOT/.state/qwen25_05b.nxllm" ]; then
        echo "edgebench: missing .state/qwen25_05b.nxllm (run: make pack-qwen25-05b)" >&2
        exit 1
    fi
    echo "edgebench: preparing planner-bearing copy of the model image"
    cp "$DISK" "$PLANNER_DISK"
    PYTHON="$ROOT/.venv/bin/python3"
    if [ ! -x "$PYTHON" ]; then PYTHON=python3; fi
    "$PYTHON" tools/append_pack_to_image.py \
        --image "$PLANNER_DISK" --pack "$ROOT/.state/qwen25_05b.nxllm" --start-lba 6291456
fi
DISK="$PLANNER_DISK"
mkdir -p "$OUT"
if [ -z "${KERNEL:-}" ]; then
    echo "edgebench: building current kernel (agentic-os,qemu-hvf,medical-device)"
    NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
    NEXUSAI_FS_KEY_SEED_PATH="$SEED" \
    NEXUSAI_CONSOLE_NOTICES=1 \
    CARGO_TARGET_DIR="$TARGET" \
        cargo build --target aarch64-unknown-none \
        --features agentic-os,qemu-hvf,medical-device \
        > "$OUT/build.log" 2>&1 || {
            echo "edgebench: kernel build failed (see $OUT/build.log)" >&2
            exit 1
        }
    KERNEL="$TARGET/aarch64-unknown-none/debug/nexusai"
else
    echo "edgebench: using existing kernel $KERNEL"
fi
ARGS=(--models "$MODELS")
if [ "$QUICK" = "1" ]; then ARGS+=(--quick); fi
export EDGEBENCH_MEM_MB="$MEM_MB"
python3 tools/edgebench/qemu_edgebench.py \
    --kernel "$KERNEL" --disk "$DISK" --log "$OUT/serial.log" \
    --output "$OUT/raw.json" "${ARGS[@]}"
python3 tools/edgebench/analyze.py \
    --input "$OUT/raw.json" --output "$OUT/RESULTS.json" --markdown "$OUT/RESULTS.md"
echo "edgebench: results in $OUT/RESULTS.json and $OUT/RESULTS.md"
