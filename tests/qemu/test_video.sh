#!/bin/bash

# Kill any existing QEMU processes
pkill -9 qemu-system-aarch64 2>/dev/null
sleep 1

# Setup logging
LOG_FILE="/tmp/video_test_$(date +%s).log"
echo "Test log: $LOG_FILE"

# Start QEMU with display
echo "Starting QEMU..."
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

# Wait for boot
echo "Waiting for system to boot..."
for i in {1..40}; do
  if [ -f "$LOG_FILE" ] && grep -q "sshd listening" "$LOG_FILE"; then
    echo "✓ System ready!"
    break
  fi
  if [ $((i % 10)) -eq 0 ]; then
    echo "  ... waiting ($i/40)..."
  fi
  sleep 1
done

# Check results
echo ""
echo "=== SYSTEM STATUS ==="
if grep -q "sshd listening" "$LOG_FILE"; then
  echo "✓ SSH daemon running"
  grep "sshd listening" "$LOG_FILE"
else
  echo "✗ SSH daemon NOT ready"
fi

echo ""
echo "=== DISPLAY STATUS ==="
if grep -q "Playing raw video demo" "$LOG_FILE"; then
  echo "✓ Video playback started"
  grep "Playing\|display" "$LOG_FILE" | tail -3
else
  echo "✗ Video playback NOT started"
fi

echo ""
echo "=== NETWORK STATUS ==="
if timeout 3 nc -zv localhost 2222 2>&1 | grep -q "succeeded"; then
  echo "✓ SSH port 2222 is open"
else
  echo "✗ SSH port 2222 is not responding"
fi

echo ""
echo "=== FULL BOOT LOG ==="
tail -50 "$LOG_FILE"

# Kill QEMU
kill $QEMU_PID 2>/dev/null
sleep 1

echo ""
echo "Test complete. Log saved to: $LOG_FILE"
