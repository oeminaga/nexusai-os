#!/usr/bin/env bash
# Generate the cached-prefix KV vectors ON THIS MAC and write a region seed
# (.state/kv-region.bin) that image-orangepi-5b-llm* splices into the board
# image (2026-10-29, extended 2026-10-30 to the 0.5B planner + gate arms).  The
# real kernel engine/tokenizer/snapshot format run under QEMU + HVF (a
# `kv-host-seed` build) with BOTH models loaded, so every vector is in exactly
# the format the board restores.  They come from the float CPU path while the
# board computes int8 on the NPU - the board accepts them as "host-seeded"
# (small numeric drift, operator-approved); `agent synth warm <arm>` on the
# board can replace any of them with a device-made snapshot.
#
# Arms: plan (plan-serving model = the 0.5B planner), gate-planner (gate on the
# 0.5B), gate-gui (GUI template gate on the 0.5B), gui, plain, gate (gate on the
# 1.5B).
#
#   tools/gen_kv_seed_mac.sh [PACK] [LBA] [PLANNER_PACK] [PLANNER_LBA] [CODER_PACK] [CODER_LBA]
#     PACK/LBA              primary pack + its disk-blob LBA (default
#                           .state/qwen25.nxllm @ 262144 = ORANGEPI5B_LLM_LBA)
#     PLANNER_PACK/LBA      planner pack (default .state/qwen25_05b.nxllm @
#                           6291456 = ORANGEPI5B_PLANNER_LBA)
#     CODER_PACK/LBA        coder-slot pack (default none; the Makefile passes
#                           .state/qwen25coder15.nxllm @ 3145728 =
#                           ORANGEPI5B_CODER_LBA).  When given, the coder is
#                           parked (`llm coder open`) and the two synthesis
#                           arms, gui and plain, are baked on ITS weights.
#   KV_SEED_ARMS="plan gate-planner"  rebuild only these arms; the other slots of
#                           the existing $KV_REGION_SEED are kept as they are.
#
#   One QEMU boot per model, run in parallel (2026-12-04): each arm belongs to
#   one model, and kv_seed_from_serial.py writes one slot at a time, so the
#   coder arms (gui, plain), the planner arms (plan, gate-planner, gate-gui)
#   and the primary arm (gate) are warmed in three concurrent 1-vCPU guests
#   instead of one guest holding all three models.  Wall time is the slowest
#   boot, not the sum, and no 12 GiB guest is needed.
#   Every snapshot is pinned to its model's manifest path "disk-blob:<LBA>", so
#   these MUST equal the board image's LBAs or the board rejects the seed.
set -euo pipefail
cd "$(dirname "$0")/.."
PACK="${1:-.state/qwen25.nxllm}"
LBA="${2:-262144}"
PPACK="${3:-.state/qwen25_05b.nxllm}"
PLBA="${4:-6291456}"
CPACK="${5:-none}"
CLBA="${6:-3145728}"
OUT="${KV_REGION_SEED:-.state/kv-region.bin}"
[ "$(uname -s)" = Darwin ] || { echo "gen_kv_seed_mac: needs macOS (QEMU+HVF)"; exit 1; }
command -v expect >/dev/null || { echo "gen_kv_seed_mac: expect not found"; exit 1; }
[ -f "$PACK" ] || { echo "gen_kv_seed_mac: missing pack $PACK (make pack-qwen25 / set PACK)"; exit 1; }
# PLANNER_PACK=none (2026-11-29): single-model image.  No planner is loaded, the
# `plan` arm is warmed on the primary (the plan-serving model when no planner is
# resident), and the two planner-only arms are not baked: gate-planner has no
# model, and gate-gui on a 1.5B does not fit its 35 MiB raw slot.
[ "$PPACK" = none ] || [ -f "$PPACK" ] || { echo "gen_kv_seed_mac: missing planner pack $PPACK (make pack-qwen25-05b)"; exit 1; }
[ "$CPACK" = none ] || [ -f "$CPACK" ] || { echo "gen_kv_seed_mac: missing coder pack $CPACK (make pack-qwen25-coder15)"; exit 1; }
[ "$CPACK" != none ] || CLBA=none
# At most two resident models per boot now (primary + planner or + coder), so
# the kernel's default 8 GiB map serves every boot.
RAM_GB=8
if [ "$PPACK" = none ]; then ARMS="gui plain gate plan"; PLBA=none; else ARMS="gui plain gate gate-planner gate-gui plan"; fi
if [ -n "${KV_SEED_ARMS:-}" ]; then
  for a in $KV_SEED_ARMS; do
    case " $ARMS " in *" $a "*) ;; *) echo "gen_kv_seed_mac: arm '$a' not in: $ARMS"; exit 1;; esac
  done
  ARMS="$KV_SEED_ARMS"
fi
# Split the arms by the model that serves them.
# Walk the arms in the expect script's historical order, never in $ARMS order
# (2026-12-04): an export only works while the model's live KV cache holds
# that arm's prefix, and `llm planner open` leaves the plan prefix there - so
# plan must be exported before gate-planner / gate-gui overwrite the cache.
# Run last, its warm found the RAM snapshot, skipped the forward pass, and the
# export failed with "no warmed snapshot".
P_ARMS=""; C_ARMS=""; G_ARMS=""
for a in plan gate-planner gate-gui gui plain gate; do
  case " $ARMS " in *" $a "*) ;; *) continue;; esac
  case "$a" in
    plan) if [ "$PPACK" = none ]; then G_ARMS="$G_ARMS $a"; else P_ARMS="$P_ARMS $a"; fi ;;
    gate-planner|gate-gui) P_ARMS="$P_ARMS $a" ;;
    gui|plain) if [ "$CPACK" = none ]; then G_ARMS="$G_ARMS $a"; else C_ARMS="$C_ARMS $a"; fi ;;
    gate) G_ARMS="$G_ARMS $a" ;;
  esac
done

mkdir -p .state/tests
# Single-instance lock (2026-10-31): two overlapping runs shared the clone and the
# .state/tests/kv-seed-*.log captures - doubled logs, a 1-byte header mismatch and
# QEMUs dying mid-warm.  mkdir is atomic; a lock whose owner is gone is reclaimed.
# Taken before the builds (2026-11-02): a `make flash` blocked here used to rebuild
# the shared kernel and image underneath the run that held the lock.
LOCK=.state/gen-kv-seed.lock
if ! mkdir "$LOCK" 2>/dev/null; then
  OWNER=$(cat "$LOCK/pid" 2>/dev/null || true)
  if [ -n "$OWNER" ] && kill -0 "$OWNER" 2>/dev/null; then
    echo "gen_kv_seed_mac: another run is active (pid $OWNER) - wait for it or stop it first"; exit 1
  fi
  rm -rf "$LOCK"; mkdir "$LOCK"
fi
echo $$ > "$LOCK/pid"
SEED_DISK_PREFIX=.state/kv-seed-disk.$$
PIDS=""
cleanup() {
  for p in $PIDS; do kill "$p" 2>/dev/null || true; done
  rm -f "$SEED_DISK_PREFIX".*.img; rm -rf "$LOCK"
}
trap cleanup EXIT

echo "gen_kv_seed_mac: building the QEMU LLM image: $PACK @ disk-blob:$LBA + $PPACK @ disk-blob:$PLBA + coder $CPACK @ disk-blob:$CLBA"
make prepare-llm-real-image LLM_REAL_FLAT_PACK="$PACK" LLM_REAL_FLAT_PACK_LBA="$LBA" >/dev/null
[ "$PPACK" = none ] || python3 tools/append_pack_to_image.py --image .state/llm-preloaded-encrypted.img \
  --pack "$PPACK" --start-lba "$PLBA" >/dev/null
[ "$CPACK" = none ] || python3 tools/append_pack_to_image.py --image .state/llm-preloaded-encrypted.img \
  --pack "$CPACK" --start-lba "$CLBA" >/dev/null

# Rebuild the kernel with the seed feature into the same target dir the image
# expects (same FS key seed + strategy as prepare-llm-real-image).
echo "gen_kv_seed_mac: building kv-host-seed kernel"
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_CONSOLE_NOTICES=1 \
NEXUSAI_RAM_GB="$RAM_GB" \
CARGO_TARGET_DIR=.state/llm-target-enc \
  cargo build --target aarch64-unknown-none \
  --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device,kv-host-seed >/dev/null

for a in $ARMS; do rm -f ".state/tests/kv-seed-$a.log"; done
# Private disk per boot (2026-10-31): QEMU allows one writer per image, and the
# shared .state/llm-preloaded-encrypted.img is also opened by other LLM QEMU
# scenarios.  An APFS clone (`cp -c`) is instant and copy-on-write.
KERNEL=.state/llm-target-enc/aarch64-unknown-none/debug/nexusai
start_boot() { # <tag> <planner-lba|none> <coder-lba|none> <arms>
  local disk="$SEED_DISK_PREFIX.$1.img"
  cp -c .state/llm-preloaded-encrypted.img "$disk" 2>/dev/null \
    || cp .state/llm-preloaded-encrypted.img "$disk"
  echo "gen_kv_seed_mac: boot $1:$4"
  expect tools/gen_kv_seed_mac.expect "$disk" "$KERNEL" .state/tests "$2" "$3" "${4# }" "seed-$1" \
    > ".state/tests/kv-seed-boot-$1.console" &
  echo "gen_kv_seed_mac:   console: tail -f .state/tests/kv-seed-boot-$1.console"
  PIDS="$PIDS $!"
}
# At most two guests at once (2026-12-04): planner + primary + coder started
# together (6 + 6 + 8 GiB on a 24 GiB Mac) made the coder's QEMU exit before
# the first console line.  The coder boot starts when the primary boot (one
# arm, shortest) finishes; with no primary arms it waits for the planner boot.
FAILED=0
[ -z "$P_ARMS" ] || start_boot planner "$PLBA" none "$P_ARMS"
PLANNER_PID=${PIDS# }
if [ -n "$G_ARMS" ]; then
  start_boot primary none none "$G_ARMS"
  wait "${PIDS##* }" || FAILED=1
elif [ -n "$C_ARMS" ] && [ -n "$PLANNER_PID" ]; then
  wait "$PLANNER_PID" || FAILED=1
  PLANNER_PID=""
fi
[ -z "$C_ARMS" ] || [ "$FAILED" != 0 ] || start_boot coder none "$CLBA" "$C_ARMS"
for p in $(jobs -p); do wait "$p" || FAILED=1; done
PIDS=""
[ "$FAILED" = 0 ] || { echo "gen_kv_seed_mac: a boot failed - $OUT left unchanged"; exit 1; }

# Write into a copy so a failed slot never leaves a half-updated seed.  A full
# run starts from an empty region; a KV_SEED_ARMS run keeps the other slots.
TMP_OUT="$OUT.tmp.$$"
rm -f "$TMP_OUT"
if [ -n "${KV_SEED_ARMS:-}" ] && [ -f "$OUT" ]; then cp "$OUT" "$TMP_OUT"; fi
for arm in $ARMS; do
  python3 tools/kv_seed_from_serial.py --log ".state/tests/kv-seed-$arm.log" --slot "$arm" --region "$TMP_OUT" \
    || { rm -f "$TMP_OUT"; exit 1; }
done
mv "$TMP_OUT" "$OUT"
[ -z "${KV_SEED_ARMS:-}" ] || echo "gen_kv_seed_mac: WARNING partial run ($ARMS): the stamp below covers the whole prompt tree; the other slots are only fresh if their prompts did not change"
python3 tools/reserve_kv_region.py --stamp-seed "$OUT" --pack-lba "$LBA" >/dev/null
echo "gen_kv_seed_mac: wrote $OUT - 'make flash' (image-orangepi-5b-llm*) will splice it in (KV_REGION_SEED)"
