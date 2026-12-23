#!/bin/bash
cd "$(dirname "$0")/../.."

echo "=== Low-Memory PCI Fallback Configuration ==="
echo "This uses highmem=off to place PCI ECAM at 0x3F000000"
echo ""

# Temporarily modify PCI_ECAM_BASE to use low memory
echo "=== Patching PCI driver for low-memory ECAM ==="
sed -i.bak 's/const PCI_ECAM_BASE: usize = 0x4010000000;/const PCI_ECAM_BASE: usize = 0x3F000000;/' src/drivers/pci.rs

echo "=== Building with display-virtio-gpu feature ==="
make build DISPLAY_FEATURES=display-virtio-gpu

echo ""
echo "=== Testing with QEMU virt,highmem=off ==="
perl -e 'alarm 8; exec @ARGV' qemu-system-aarch64 \
    -M virt,highmem=off \
    -cpu cortex-a53 \
    -smp 1 \
    -m 2048 \
    -display cocoa,show-cursor=on \
    -device virtio-gpu-pci \
    -monitor none \
    -serial stdio \
    -kernel target/aarch64-unknown-none/debug/edgeos 2>&1 | head -60

# Restore original
echo ""
echo "=== Restoring high-memory PCI configuration ==="
mv src/drivers/pci.rs.bak src/drivers/pci.rs

echo "=== Low-memory test complete ==="
