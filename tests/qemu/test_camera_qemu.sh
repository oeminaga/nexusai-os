#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."

echo "=== Building EdgeOS with default (TestPattern) camera ==="
# No hardware camera feature -> falls back to TestPattern backend
make build

STATE_DIR="target/state"
rm -f /tmp/edgecam.in /tmp/edgecam.out $STATE_DIR/cam-serial.log
mkdir -p $STATE_DIR
mkfifo /tmp/edgecam.in /tmp/edgecam.out

cat /tmp/edgecam.out > $STATE_DIR/cam-serial.log &
outpid=$!

echo "=== Starting QEMU ==="
qemu-system-aarch64 \
    -M virt \
    -cpu cortex-a53 \
    -smp 1 \
    -m 2048 \
    -display none \
    -monitor none \
    -serial pipe:/tmp/edgecam \
    -kernel target/aarch64-unknown-none/debug/edgeos &
qpid=$!

sleep 2

echo "=== Sending Python commands to EdgeCLI ==="

# Sending all commands in one go so QEMU doesn't see an early EOF and close the pipe
printf 'python import camera\npython c = camera.VideoCapture()\npython print("QEMU_CAM_OPEN:", c.isOpened())\npython ret, frame = c.read()\npython print("QEMU_CAM_RET:", ret)\n' > /tmp/edgecam.in

sleep 4

kill $qpid >/dev/null 2>&1 || true
kill $outpid >/dev/null 2>&1 || true

echo "=== Test Results ==="
cat $STATE_DIR/cam-serial.log | grep QEMU_CAM || true

if grep -q "QEMU_CAM_OPEN: True" $STATE_DIR/cam-serial.log && grep -q "QEMU_CAM_RET: True" $STATE_DIR/cam-serial.log; then
    echo "SUCCESS: Inside QEMU real tests passed!"
    exit 0
else
    echo "FAILURE: Could not verify outputs."
    exit 1
fi
