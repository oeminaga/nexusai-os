#!/bin/bash
cd "$(dirname "$0")/../.."
make build
echo "=== Testing with ramfb device ==="
perl -e 'alarm 4; exec @ARGV' qemu-system-aarch64 -M virt -cpu cortex-a53 -smp 1 -m 2048 -nographic -device ramfb -kernel target/aarch64-unknown-none/debug/edgeos 2>&1
echo "=== Test complete ==="
