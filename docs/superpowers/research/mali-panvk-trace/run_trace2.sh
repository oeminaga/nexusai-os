#!/bin/bash
set -x
exec > /work/run_trace2.log 2>&1
cd /work
MESA=/work/mesa/build
ICD=$MESA/src/panfrost/vulkan/panfrost_devenv_icd.aarch64.json
SHIM=$MESA/src/panfrost/drm-shim/libpanfrost_noop_drm_shim.so
rm -f /work/trace.txt /work/pandecode.dump
echo "=== run with PANVK_DEBUG=trace,cs ==="
VK_ICD_FILENAMES="$ICD" \
LD_PRELOAD="$SHIM" \
PAN_GPU_ID=a867 \
PANVK_DEBUG=trace \
PAN_MESA_DEBUG=trace \
./tri > /work/trace.txt 2>&1
echo "tri exit=$?"
echo "=== trace.txt lines: $(wc -l < /work/trace.txt) ==="
echo "=== any pandecode.dump? ==="; ls -la /work/*.dump 2>/dev/null; find / -name "pandecode*.dump" 2>/dev/null | head
echo "=== trace head (60) ==="; head -60 /work/trace.txt
