#!/bin/bash
# Quick SSH test for EdgeOS

echo "Building EdgeOS..."
cargo build --release 2>&1 | tail -3

echo ""
echo "Starting EdgeOS with SSH forwarding..."
# Start QEMU in background with SSH port forwarding
qemu-system-aarch64 \
    -machine virt,gic-version=3 \
    -cpu cortex-a72 \
    -m 256M \
    -nographic \
    -kernel target/aarch64-unknown-none/release/edgeos \
    -device virtio-net-device,netdev=net0 \
    -netdev user,id=net0,hostfwd=tcp::2222-:22 \
    > /tmp/edgeos_boot.log 2>&1 &

QEMU_PID=$!
echo "QEMU started with PID: $QEMU_PID"

echo "Waiting 3 seconds for boot..."
sleep 3

echo ""
echo "Boot log:"
tail -20 /tmp/edgeos_boot.log

echo ""
echo "Testing SSH connection..."
ssh -o "StrictHostKeyChecking=no" -o "ConnectTimeout=2" -p 2222 edgeos@127.0.0.1 "echo SSH_TEST_OK" 2>&1 || echo "SSH connection failed!"

echo ""
echo "Killing QEMU..."
kill $QEMU_PID 2>/dev/null
wait $QEMU_PID 2>/dev/null

echo "Test complete."
