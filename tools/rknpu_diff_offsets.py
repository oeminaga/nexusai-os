#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0
"""
rknpu_diff_offsets.py — discover the input/weight/output address patch
offsets of an RKNPU2 matmul regcmd blob by differential diff.

`tools/rknpu_capture_int4.sh` captures the SAME geometry twice with
DIFFERENT buffer allocations. The two captures are byte-identical EXCEPT at
the 3 baked absolute DMA addresses (input activations, weight tile, output
buffer). This tool finds the 4-byte-aligned words that differ between the
two and prints them as an `.offsets` line ("in wt out") — the sidecar
build.rs bakes into each blob's `in_off/wt_off/out_off`.

The capture script already does this diff inline; this standalone tool is
for re-deriving offsets from two saved captures, or verifying a sidecar.

Usage:
    python3 tools/rknpu_diff_offsets.py <blobA> <blobB>
    python3 tools/rknpu_diff_offsets.py --self-test

Ascending order = CNA feature (input) < CNA weight < DPU dst (output),
which is the order build.rs expects. When the number of differing fields is
not exactly 3, the tool warns and lists them all rather than guessing — some
geometries bake extra addresses (bias/scratch buffers) that must be
inspected by hand before trusting the sidecar.

IMPORTANT — do NOT snap to a 4-byte grid. The baked address fields are NOT
4-byte aligned: the open INT8 generator puts each 32-bit value at NPUOP
`op*8 + 2` (bytes 170/242/458, i.e. 2 mod 4), straddling the aligned-word
boundary. Snapping to `(i//4)*4` splits each address across TWO aligned
words and yields 6 "fields" (AMBIG) instead of 3. Coalescing CONTIGUOUS
differing bytes into runs recovers the true unaligned field offset.

CAVEAT — page-aligned buffers: if librknnrt hands both capture passes
page-aligned DMA buffers, the LOW byte(s) of an address are 0 in BOTH passes
and don't differ, so a run can start a byte or two late. Always cross-check
the reported offsets against the known INT8 anchors (170/242/458): a real
address field is a 4-byte run, so round a reported start DOWN if it lands 1-2
bytes past an expected `op*8+2` position.
"""

import sys

# Max equal-byte gap bridged inside one address field. Distinct address
# fields are ≥8 bytes apart (NPUOP stride), so bridging ≤3 equal interior
# bytes never merges two real fields but does join a 4-byte field whose
# middle byte coincidentally matched across passes.
_BRIDGE_GAP = 3


def diff_offsets(a: bytes, b: bytes):
    """Return the start offset of each maximal run of differing bytes between
    `a` and `b` (bridging gaps of ≤ _BRIDGE_GAP equal bytes so a single 4-byte
    address stays one run). Raises ValueError on empty/unequal-length input."""
    if len(a) != len(b):
        raise ValueError(f"length mismatch: {len(a)} vs {len(b)}")
    if len(a) == 0:
        raise ValueError("empty buffers")
    diffs = [i for i in range(len(a)) if a[i] != b[i]]
    runs = []
    for i in diffs:
        if runs and i - runs[-1][1] <= _BRIDGE_GAP + 1:
            runs[-1][1] = i
        else:
            runs.append([i, i])
    return [start for start, _end in runs]


def main(argv):
    if len(argv) == 2 and argv[1] == "--self-test":
        return self_test()
    if len(argv) != 3:
        print(__doc__)
        print("ERROR: expected two blob paths (or --self-test)", file=sys.stderr)
        return 2
    with open(argv[1], "rb") as f:
        a = f.read()
    with open(argv[2], "rb") as f:
        b = f.read()
    try:
        words = diff_offsets(a, b)
    except ValueError as e:
        print(f"ERROR: {e}", file=sys.stderr)
        return 1
    if len(words) == 3:
        print("%d %d %d" % (words[0], words[1], words[2]))
        return 0
    print(
        f"WARNING: expected 3 differing 4-byte fields, found {len(words)}: "
        + ",".join(map(str, words)),
        file=sys.stderr,
    )
    print(
        "  (some geometries bake extra addresses — inspect before trusting)",
        file=sys.stderr,
    )
    return 1


def self_test():
    """Build two synthetic 896-byte buffers identical except for 4-byte
    regions at 170/242/458 and confirm recovery."""
    n = 896
    a = bytearray(i % 251 for i in range(n))
    b = bytearray(a)
    for off, (va, vb) in ((170, (0x11, 0x22)), (242, (0x33, 0x44)), (458, (0x55, 0x66))):
        for k in range(4):
            a[off + k] = (va + k) & 0xFF
            b[off + k] = (vb + k) & 0xFF
    words = diff_offsets(bytes(a), bytes(b))
    if words == [170, 242, 458]:
        print("recovered: %d %d %d" % (words[0], words[1], words[2]))
        return 0
    print(f"SELF-TEST FAILED: got {words}, expected [170, 242, 458]", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
