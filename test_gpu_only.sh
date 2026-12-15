#!/bin/bash
# Test GPU only (no network driver involved)

pkill -9 qemu-system-aarch64 2>/dev/null || true
sleep 1

LOG_FILE="/tmp/gpu_test.log"
rm -f "$LOG_FILE"

echo "Testing GPU only..."
qemu-system-aarch64 \
  -M virt \
  -cpu cortex-a53 \
  -smp 4 \
  -m 2048 \
  -display none \
  -device virtio-gpu-pci \
  -serial file:"$LOG_FILE" \
  -kernel target/aarch64-unknown-none/debug/edgeos \
  > /dev/null 2>&1 &

QEMU_PID=$!

for i in {1..30}; do
  if [ -f "$LOG_FILE" ] && grep -q "scheduler loop" "$LOG_FILE"; then
    echo "✓ System booted"
    break
  fi
  sleep 1
done

echo ""
echo "=== GPU Status ==="
if grep -q "Found virtio-gpu on PCI bus" "$LOG_FILE"; then
  echo "✓ GPU device found on PCI"
else
  echo "✗ GPU NOT found on PCI"
fi

if grep -q "Found virtio-gpu MMIO device" "$LOG_FILE"; then
  echo "✓ GPU device found on MMIO"
else
  echo "✗ GPU NOT found on MMIO"
fi

if grep -q "display backend virtio-gpu" "$LOG_FILE"; then
  echo "✓ Using virtio-gpu backend"
else
  echo "✗ NOT using virtio-gpu backend"
fi

if grep -q "Playing raw video demo" "$LOG_FILE"; then
  echo "✓ Video demo playing"
else
  echo "✗ Video NOT playing"
fi

echo ""
echo "=== Display Status Messages ==="
grep -E "display|gpu|video" "$LOG_FILE" | grep -v "^[[:space:]]*$" | tail -8

kill $QEMU_PID 2>/dev/null || true
