#!/usr/bin/env python3
"""Clippy warning ratchet (CI gap plan Task 20, 2026-09-29; testing-ci-release-15).

Phase 1 blocks only clippy::correctness; suspicious/perf/pedantic plus
unsafe_op_in_unsafe_fn and clippy::undocumented_unsafe_blocks (2,529
`unsafe` tokens, 316 `static mut` on 2026-09-29) are warnings.  This ratchet
fails when any lint's warning count rises above tools/ci/lint_baseline.json,
so the debt can only shrink.  Lower the baseline with --update after fixing.
Controls: SOC2 CC8.1, IEC 62304 §5.5.3 (coding standard), IEC 81001-5-1 §5.5.4.
"""
from __future__ import annotations

import argparse
import json
import sys
from typing import Iterable


def _is_build_generated(message: dict) -> bool:
    """True when the warning's primary span points under target/ — build-script
    output (e.g. the RKNPU blob tables generated from gitignored local
    assets/*.rknnblob captures, local-vs-CI skew 2026-10-20). Generated code is
    not source debt; counting it makes local runs diverge from a clean CI
    checkout."""
    for span in message.get("spans") or []:
        if span.get("is_primary"):
            name = (span.get("file_name") or "").replace("\\", "/")
            return name.startswith("target/") or "/target/" in name
    return False


def count_lints(lines: Iterable[str]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for line in lines:
        try:
            doc = json.loads(line)
        except ValueError:
            continue
        if doc.get("reason") != "compiler-message":
            continue
        message = doc.get("message") or {}
        if message.get("level") != "warning":
            continue
        if _is_build_generated(message):
            continue
        code = (message.get("code") or {}).get("code") or "<uncoded>"
        counts[code] = counts.get(code, 0) + 1
    return counts


def increases(current: dict[str, int], baseline: dict[str, int]) -> list[str]:
    return [f"{k}: {baseline.get(k, 0)} -> {v}" for k, v in sorted(current.items()) if v > baseline.get(k, 0)]


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--clippy-json", required=True)
    ap.add_argument("--baseline", required=True)
    ap.add_argument("--update", action="store_true")
    ap.add_argument("--allow-increase", action="store_true")
    args = ap.parse_args(argv)
    with open(args.clippy_json, encoding="utf-8", errors="replace") as fh:
        current = count_lints(fh)
    with open(args.baseline, encoding="utf-8") as fh:
        baseline = json.load(fh).get("counts", {})
    up = increases(current, baseline)
    total = sum(current.values())
    print(f"lint ratchet: {total} warnings across {len(current)} lints (baseline {sum(baseline.values())})")
    if args.update:
        if up and not args.allow_increase:
            print("refusing to raise the baseline without --allow-increase:\n  " + "\n  ".join(up))
            return 1
        with open(args.baseline, "w", encoding="utf-8") as fh:
            json.dump({"counts": dict(sorted(current.items()))}, fh, indent=2)
            fh.write("\n")
        print("lint baseline updated")
        return 0
    for line in up:
        print(f"::error::new clippy warnings — {line}")
    return 1 if up else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
