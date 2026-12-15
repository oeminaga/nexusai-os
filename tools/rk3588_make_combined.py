#!/usr/bin/env python3
"""Build the RK3588 combined OS payload: [skeleton][zero-pad][kernel @ 0x480000].

The RKNS-v2 OS payload is loaded to DRAM 0x0. We place kernel.bin at file offset
0x480000 so it lands exactly at the kernel link address; the skeleton then just
ERETs to 0x480000 (no copy). The skeleton must be smaller than 0x480000.
"""
import sys

KERNEL_OFF = 0x480000  # MUST equal the kernel link address (linker_rk3588.ld)


def main() -> int:
    if len(sys.argv) != 4:
        print("usage: rk3588_make_combined.py <skeleton.bin> <kernel.bin> <out.bin>",
              file=sys.stderr)
        return 2
    skel_path, kernel_path, out_path = sys.argv[1:4]
    with open(skel_path, "rb") as f:
        skel = f.read()
    with open(kernel_path, "rb") as f:
        kernel = f.read()
    if len(skel) >= KERNEL_OFF:
        print(f"ERROR: skeleton {len(skel)} bytes >= kernel offset {KERNEL_OFF:#x}; "
              f"skeleton/.bss/stack would clobber the kernel", file=sys.stderr)
        return 1
    with open(out_path, "wb") as f:
        f.write(skel)
        f.write(b"\x00" * (KERNEL_OFF - len(skel)))
        f.write(kernel)
    total = KERNEL_OFF + len(kernel)
    print(f"combined: {out_path} = {total} bytes "
          f"(skeleton {len(skel)} B, kernel {len(kernel)} B @ {KERNEL_OFF:#x})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
