#!/bin/bash
cd "$(dirname "$0")/../.."

echo "=== Testing virtio-gpu with MMIO transport (virtio-gpu-device) ==="
echo "This uses the simpler MMIO transport instead of PCI"
echo ""

make build DISPLAY_FEATURES=display-virtio-gpu

echo ""
echo "=== Running QEMU with virtio-gpu-device (MMIO) ==="
echo "Starting QEMU with Cocoa display..."

perl -e 'alarm 10; exec @ARGV' qemu-system-aarch64 \
    -M virt \
    -cpu cortex-a53 \
    -smp 1 \
    -m 2048 \
    -display cocoa,show-cursor=on \
    -device virtio-gpu-device \
    -monitor none \
    -serial stdio \
    -kernel target/aarch64-unknown-none/debug/edgeos

echo ""
echo "=== MMIO test complete ==="
