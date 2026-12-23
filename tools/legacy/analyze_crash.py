#!/usr/bin/env python3
"""Analyze the crash address 0x402F9BC8 in the kernel ELF."""
import pathlib
import subprocess
import sys

BINARY = str(pathlib.Path(__file__).resolve().parents[2] / "target/aarch64-unknown-none/debug/nexusai")
CRASH_X0 = 0x402F9BC8
CRASH_ELR = 0x402F9BE0
READELF = "/opt/homebrew/bin/aarch64-elf-readelf"
OBJDUMP = "/opt/homebrew/bin/aarch64-elf-objdump"

# 1. Find symbols containing crash address
print("=== Symbols containing / near crash address ===")
result = subprocess.run(
    [READELF, "-sW", BINARY],
    capture_output=True, text=True
)
lines = result.stdout.splitlines()

symbols = []
for line in lines:
    parts = line.strip().split()
    if len(parts) < 8:
        continue
    try:
        addr = int(parts[1], 16)
        size = int(parts[2])
        sym_type = parts[3]
        binding = parts[4]
        name = parts[7]
        symbols.append((addr, size, sym_type, binding, name))
    except:
        pass

symbols.sort()

# Find enclosing or nearest symbols
for addr, size, sym_type, binding, name in symbols:
    contains = size > 0 and addr <= CRASH_X0 < addr + size
    near = abs(addr - CRASH_X0) < 0x2000 or abs(addr - CRASH_ELR) < 0x2000
    if contains or (near and 0x402F8000 <= addr <= 0x402FC000):
        marker = ""
        if addr <= CRASH_X0 < addr + size:
            marker = " <<< CONTAINS X0"
        elif addr == CRASH_X0:
            marker = " <<< IS X0"
        elif addr == CRASH_ELR:
            marker = " <<< IS ELR"
        elif addr <= CRASH_ELR < addr + size:
            marker = " <<< CONTAINS ELR"
        print(f"  {addr:#018x} size={size:8d} {sym_type:8s} {binding:8s} {name}{marker}")

print()

# 2. Hexdump around crash address
print("=== Hexdump at 0x402F9B80 - 0x402FA040 ===")
result = subprocess.run(
    [OBJDUMP, "-s", f"--start-address=0x402f9b80", f"--stop-address=0x402fa040", BINARY],
    capture_output=True, text=True
)
for line in result.stdout.splitlines():
    parts = line.strip().split()
    if not parts:
        continue
    try:
        addr = int(parts[0], 16)
        if 0x402f9b80 <= addr <= 0x402fa040:
            marker = ""
            if addr <= CRASH_X0 < addr + 16:
                offset = CRASH_X0 - addr
                marker = f"  <<< X0 at offset +{offset}"
            if addr <= CRASH_ELR < addr + 16:
                offset = CRASH_ELR - addr
                marker += f"  <<< ELR at offset +{offset}"
            print(line.rstrip() + marker)
    except:
        print(line.rstrip())

print()

# 3. Disassemble around crash (treating as code to see what the CPU would execute)
print("=== Disassembly at ELR=0x402F9BE0 (as code, even though it's .rodata) ===")
result = subprocess.run(
    [OBJDUMP, "--disassemble", f"--start-address=0x402f9bc0", f"--stop-address=0x402f9c10", BINARY],
    capture_output=True, text=True
)
print(result.stdout[:3000] if result.stdout else "(no output)")

# 4. Look for what comes BEFORE 0x402F9B80 (the preceding section)
print("=== Symbols just BEFORE 0x402F9B80 ===")
near_before = [(addr, size, sym_type, binding, name) for addr, size, sym_type, binding, name in symbols
               if 0x402F8000 <= addr <= 0x402F9B80]
if near_before:
    for addr, size, sym_type, binding, name in near_before[-5:]:
        print(f"  {addr:#018x} size={size:8d} {sym_type:8s} {binding:8s} {name}")
