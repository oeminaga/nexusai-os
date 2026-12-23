#!/bin/bash
cd "$(dirname "$0")/../.."

echo "=== Building kernel with PCI virtio-gpu support ==="
make build DISPLAY_FEATURES=display-virtio-gpu

echo ""
echo "=== Testing virtio-gpu-pci (High Memory PCI - default virt) ==="
echo "Opening QEMU window + serial console..."
perl -e 'alarm 8; exec @ARGV' qemu-system-aarch64 \
    -M virt \
    -cpu cortex-a53 \
    -smp 1 \
    -m 2048 \
    -display cocoa,show-cursor=on \
    -device virtio-gpu-pci \
    -monitor none \
    -serial stdio \
    -kernel target/aarch64-unknown-none/debug/edgeos 2>&1 | head -50

echo ""
echo "=== Test complete ==="
