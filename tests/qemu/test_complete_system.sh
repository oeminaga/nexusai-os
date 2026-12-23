#!/bin/bash
# Test complete system: network + video

set -e

cd "$(dirname "$0")/../.."

echo "=== Building EdgeOS ==="
cargo build 2>&1 | grep -E "Finished|error" || true

echo ""
echo "=== Starting QEMU (headless) ==="
pkill -9 qemu-system-aarch64 2>/dev/null || true
sleep 1

LOG_FILE="/tmp/edgeos_complete_test.log"
rm -f "$LOG_FILE"

# Start with display disabled for testing
qemu-system-aarch64 \
  -M virt \
  -cpu cortex-a53 \
  -smp 4 \
  -m 2048 \
  -display none \
  -device virtio-gpu-pci \
  -device virtio-net-pci,netdev=net0 \
  -netdev user,id=net0,hostfwd=tcp::2222-:22 \
  -serial file:"$LOG_FILE" \
  -kernel target/aarch64-unknown-none/debug/edgeos \
  > /dev/null 2>&1 &

QEMU_PID=$!
echo "QEMU PID: $QEMU_PID"
echo ""

echo "=== Waiting for system to boot (max 40s) ==="
for i in {1..40}; do
  if [ -f "$LOG_FILE" ] && grep -q "sshd listening" "$LOG_FILE"; then
    echo "✓ Boot complete!"
    break
  fi
  if [ $((i % 5)) -eq 0 ]; then
    echo "  ... $i seconds"
  fi
  sleep 1
done

echo ""
echo "=== SYSTEM STATUS ==="

echo ""
echo "GPU/Display:"
if grep -q "Found virtio-gpu on PCI bus" "$LOG_FILE"; then
  echo "  ✓ GPU device found"
else
  echo "  ✗ GPU device NOT found"
fi

if grep -q "Playing raw video demo" "$LOG_FILE"; then
  echo "  ✓ Video playback started"
else
  echo "  ✗ Video NOT playing"
fi

echo ""
echo "Network:"
if grep -q "probe_pci: found virtio-net" "$LOG_FILE"; then
  echo "  ✓ NET device found"
else
  echo "  ✗ NET device NOT found"
fi

if grep -q "sshd listening" "$LOG_FILE"; then
  echo "  ✓ SSH daemon running"
  SSH_MSG=$(grep "sshd listening" "$LOG_FILE")
  echo "    $SSH_MSG"
else
  echo "  ✗ SSH daemon NOT running"
fi

if grep -q "grpc server listening" "$LOG_FILE"; then
  echo "  ✓ gRPC server running"
else
  echo "  ✗ gRPC NOT running"
fi

echo ""
echo "SSH Connectivity:"
if timeout 2 nc -zv localhost 2222 > /dev/null 2>&1; then
  echo "  ✓ SSH port 2222 is open and listening"
else
  echo "  ✗ SSH port 2222 is NOT responding"
fi

echo ""
echo "=== KEY BOOT MESSAGES ==="
grep -E "Found virtio|Playing|sshd listening|scheduler loop" "$LOG_FILE" 2>/dev/null || echo "  (messages not yet in log)"

echo ""
echo "=== FINAL SUMMARY ==="
echo "Test log: $LOG_FILE"

# Count successful boots
GPU_OK=$(grep -c "Found virtio-gpu" "$LOG_FILE" 2>/dev/null || echo 0)
NET_OK=$(grep -c "found virtio-net" "$LOG_FILE" 2>/dev/null || echo 0)
VIDEO_OK=$(grep -c "Playing raw video demo" "$LOG_FILE" 2>/dev/null || echo 0)
SSH_OK=$(grep -c "sshd listening" "$LOG_FILE" 2>/dev/null || echo 0)

echo ""
if [ "$GPU_OK" -gt 0 ] && [ "$NET_OK" -gt 0 ] && [ "$VIDEO_OK" -gt 0 ] && [ "$SSH_OK" -gt 0 ]; then
  echo "✓✓✓ COMPLETE SUCCESS ✓✓✓"
  echo "  - GPU detected and initialized"
  echo "  - Video playback active"
  echo "  - Network device detected"
  echo "  - SSH daemon running"
else
  echo "⚠ Some components may not be initialized:"
  echo "  GPU: $([ "$GPU_OK" -gt 0 ] && echo 'OK' || echo 'FAIL')"
  echo "  NET: $([ "$NET_OK" -gt 0 ] && echo 'OK' || echo 'FAIL')"
  echo "  VIDEO: $([ "$VIDEO_OK" -gt 0 ] && echo 'OK' || echo 'FAIL')"
  echo "  SSH: $([ "$SSH_OK" -gt 0 ] && echo 'OK' || echo 'FAIL')"
fi

echo ""
echo "Cleaning up..."
kill $QEMU_PID 2>/dev/null || true
sleep 1
