#!/usr/bin/env python3
"""Extract `rng raw:` hex lines from a NexusAI serial log and estimate min-entropy.

Board evidence for UCF RNG-001/RNG-002 (gap review 2026-09-29,
security-crypto-trust-05; plan docs/superpowers/plans/2026-09-29-gap-entropy.md).
Implements the SP 800-90B §6.3.1 Most Common Value estimate plus a chi-square
and Shannon summary.  It is NOT a substitute for the full NIST SP 800-90B
`ea_non_iid` suite; the JSON is the archived evidence and the .bin is the
input for ea_non_iid.
"""
from __future__ import annotations

import argparse
import json
import math
import re
import sys
from pathlib import Path

RAW_RE = re.compile(r"rng raw: ([0-9a-f]{2,64})\s*$")
DONE_RE = re.compile(r"rng raw: done bytes=(\d+) source=(\S+)")


def extract(text: str) -> tuple[bytes, dict]:
    data = bytearray()
    meta: dict = {}
    for line in text.splitlines():
        line = line.strip("\r")
        m = DONE_RE.search(line)
        if m:
            meta = {"declared_bytes": int(m.group(1)), "source": m.group(2)}
            continue
        m = RAW_RE.search(line)
        if m and len(m.group(1)) % 2 == 0:
            data.extend(bytes.fromhex(m.group(1)))
    return bytes(data), meta


def mcv_min_entropy(data: bytes) -> float:
    """SP 800-90B §6.3.1: H = -log2(p_u), p_u = min(1, p̂ + 2.576·sqrt(p̂(1-p̂)/(n-1)))."""
    n = len(data)
    if n < 2:
        return 0.0
    counts = [0] * 256
    for b in data:
        counts[b] += 1
    p_hat = max(counts) / n
    p_u = min(1.0, p_hat + 2.576 * math.sqrt(p_hat * (1.0 - p_hat) / (n - 1)))
    return -math.log2(p_u)


def chi_square_uniform(data: bytes) -> float:
    n = len(data)
    if n == 0:
        return 0.0
    counts = [0] * 256
    for b in data:
        counts[b] += 1
    e = n / 256.0
    return sum((c - e) ** 2 / e for c in counts)


def shannon_bits_per_byte(data: bytes) -> float:
    n = len(data)
    if n == 0:
        return 0.0
    counts = [0] * 256
    for b in data:
        counts[b] += 1
    return -sum((c / n) * math.log2(c / n) for c in counts if c)


def summarize(data: bytes, meta: dict) -> dict:
    declared = meta.get("declared_bytes")
    return {
        "bytes": len(data),
        "declared_bytes": declared,
        "source": meta.get("source"),
        "complete": declared is not None and declared == len(data) and len(data) > 0,
        "mcv_min_entropy_bits_per_byte": round(mcv_min_entropy(data), 4),
        "chi_square_255df": round(chi_square_uniform(data), 2),
        "shannon_bits_per_byte": round(shannon_bits_per_byte(data), 4),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("log", type=Path)
    ap.add_argument("--out", type=Path, help="write the raw bytes here")
    ap.add_argument("--json", type=Path, help="write the summary JSON here")
    args = ap.parse_args(argv)
    data, meta = extract(args.log.read_text(errors="replace"))
    summary = summarize(data, meta)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_bytes(data)
    text = json.dumps(summary, indent=2, sort_keys=True)
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(text + "\n")
    print(text)
    return 0 if summary["complete"] else 1


if __name__ == "__main__":
    sys.exit(main())
