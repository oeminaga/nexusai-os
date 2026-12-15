#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0
"""
rknpu_scan_task_offsets.py — discover per-task address patch offsets in a
multi-task RKNPU2 regcmd capture by scanning for KNOWN register IDs,
instead of differentially diffing two captures (tools/rknpu_diff_offsets.py).

Why this exists (docs/npu/captured-regcmd-2026-07-14/,
docs/npu/captured-regcmd-2026-07-15-multitask/): a real int4 (type-10)
matmul is a MULTI-TASK submit — N "CNA-only" chunk-load tasks followed by
one final task whose DPU epilogue carries the actual output address. The
existing single-task diff-offsets tool has no notion of task boundaries and
assumes exactly 3 differing address fields in the whole blob. Since we now
know the EXACT register IDs that carry each baked address, we can find them
directly — per task — without a second capture to diff against:

  0x1070  CNA_FEATURE_DATA_ADDR   — input
  0x1110  CNA_DCOMP_ADDR0         — weight
  0x4020  DPU_DST_BASE_ADD        — output (only present in the task(s)
                                    with a DPU epilogue)

Each RKNPU2 regcmd entry is an 8-byte NPUOP: op(16b)<<48 | value(32b)<<16 |
reg(16b), little-endian. So a register's 32-bit value lives at byte offset
`entry_index*8 + 2` within whichever task it appears in — and there is no
ambiguity/heuristic needed the way the diff tool has (unaligned-field
bridging, page-alignment caveats): the register ID says exactly what the
field is.

Usage:
    python3 rknpu_scan_task_offsets.py <blob> <tasklens-or-lengths...>
    python3 rknpu_scan_task_offsets.py --self-test

<tasklens-or-lengths> is either a path to a `.tasklens` sidecar (as written
by tools/rknpu_capture_int4.sh / the v10 capture module's `stats` debugfs
file — "len=... seq=... drops=... objs=... tasks=N len0=.. len1=..") or a
literal comma-separated list of per-task byte lengths (e.g. "432,504").
Zero-length tasks are skipped.

Output: one line per task, in the blob-relative byte order, each of the
form:
    task<i> base=<byte_off> len=<n> in=<off_or_-1> wt=<off_or_-1> out=<off_or_-1>

`in`/`wt`/`out` are BYTE OFFSETS WITHIN THE WHOLE BLOB (not task-relative),
matching the convention build.rs already bakes for single-task blobs, so a
multi-task consumer can slice `regcmd[base:base+len]` and separately know
where within the WHOLE buffer to patch each address, or subtract `base` for
a task-relative offset.
"""

import re
import struct
import sys

REG_INPUT = 0x1070
REG_WEIGHT = 0x1110
REG_OUTPUT = 0x4020


def parse_task_lengths(spec: str) -> list[int]:
    """Accept either a `.tasklens` file path or a literal "432,504" list
    (a bare "432" is also accepted as a single-task length)."""
    if re.fullmatch(r"\d+(,\d+)*", spec):
        return [int(x) for x in spec.split(",")]
    with open(spec) as f:
        content = f.read()
    lens = []
    i = 0
    while True:
        m = re.search(rf"len{i}=(\d+)", content)
        if not m:
            break
        lens.append(int(m.group(1)))
        i += 1
    if not lens:
        raise ValueError(f"no len0=, len1=, ... fields found in {spec!r}")
    return lens


def scan_task(data: bytes, base: int, length: int) -> dict:
    """Return {reg: byte_offset_within_blob} for every known register found
    in data[base:base+length]. Byte offset is (entry_index*8 + 2) + base."""
    found = {}
    n = length // 8
    for i in range(n):
        entry = struct.unpack_from("<Q", data, base + i * 8)[0]
        reg = entry & 0xFFFF
        if reg in (REG_INPUT, REG_WEIGHT, REG_OUTPUT):
            found[reg] = base + i * 8 + 2
    return found


def scan_blob(data: bytes, task_lengths: list[int]) -> list[dict]:
    """Return a list of per-task dicts: {base, len, in, wt, out} (offsets -1
    if that register wasn't found in this task). Skips zero-length tasks but
    keeps them out of the returned list entirely (nothing to patch there)."""
    out = []
    base = 0
    for length in task_lengths:
        if length == 0:
            continue
        if base + length > len(data):
            raise ValueError(
                f"task at base={base} len={length} exceeds blob size {len(data)}"
            )
        found = scan_task(data, base, length)
        out.append(
            {
                "base": base,
                "len": length,
                "in": found.get(REG_INPUT, -1),
                "wt": found.get(REG_WEIGHT, -1),
                "out": found.get(REG_OUTPUT, -1),
            }
        )
        base += length
    return out


def main(argv):
    if len(argv) == 2 and argv[1] == "--self-test":
        return self_test()
    if len(argv) != 3:
        print(__doc__)
        print("ERROR: expected <blob> <tasklens-or-lengths> (or --self-test)", file=sys.stderr)
        return 2
    blob_path, lens_spec = argv[1], argv[2]
    with open(blob_path, "rb") as f:
        data = f.read()
    task_lengths = parse_task_lengths(lens_spec)
    total = sum(task_lengths)
    if total != len(data):
        print(
            f"WARNING: sum(task_lengths)={total} != blob size {len(data)} "
            "— lengths may not match this blob",
            file=sys.stderr,
        )
    tasks = scan_blob(data, task_lengths)
    for i, t in enumerate(tasks):
        print(
            f"task{i} base={t['base']} len={t['len']} "
            f"in={t['in']} wt={t['wt']} out={t['out']}"
        )
    return 0


def self_test():
    """Build a synthetic 2-task blob: task0 = CNA-only (in+wt, no out),
    task1 = CNA+DPU (in+wt+out), and confirm the scanner finds exactly the
    expected offsets in each."""

    def make_entry(op, value, reg):
        e = ((op & 0xFFFF) << 48) | ((value & 0xFFFFFFFF) << 16) | (reg & 0xFFFF)
        return struct.pack("<Q", e)

    # task0: 4 filler entries + input@entry2 + weight@entry3
    task0 = b"".join(
        [
            make_entry(0x0201, 0xAAAA, 0x1040),
            make_entry(0x0201, 0xBBBB, 0x100C),
            make_entry(0x0201, 0xFFFFD000, REG_INPUT),
            make_entry(0x0201, 0xFFFFC000, REG_WEIGHT),
            make_entry(0x0801, 0x0601, 0x3010),
        ]
    )
    # task1: filler + input + weight + DPU output
    task1 = b"".join(
        [
            make_entry(0x0201, 0xAAAA, 0x1040),
            make_entry(0x0201, 0xFFFFB000, REG_INPUT),
            make_entry(0x0201, 0xFFFFA000, REG_WEIGHT),
            make_entry(0x0801, 0x0601, 0x3010),
            make_entry(0x1001, 0xFF969000, REG_OUTPUT),
        ]
    )
    blob = task0 + task1
    tasks = scan_blob(blob, [len(task0), len(task1)])
    assert len(tasks) == 2, tasks
    assert tasks[0]["out"] == -1, tasks[0]
    assert tasks[0]["in"] == 2 * 8 + 2, tasks[0]
    assert tasks[0]["wt"] == 3 * 8 + 2, tasks[0]
    assert tasks[1]["out"] == len(task0) + 4 * 8 + 2, tasks[1]
    assert tasks[1]["in"] == len(task0) + 1 * 8 + 2, tasks[1]
    assert tasks[1]["wt"] == len(task0) + 2 * 8 + 2, tasks[1]
    print("self-test PASS:", tasks)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
