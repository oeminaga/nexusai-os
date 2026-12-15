#!/usr/bin/env python3
"""Compile the cargo feature configurations that ship (C-FEATUREMATRIX).

CI gap plan Task 6 (2026-09-29): no board-*, medical-device or agentic-os
configuration had ever been compiled by CI (board-support-v02,
medical-protocols-compliance-08), so a cfg break in the one board that ships
surfaced only at `make image-*` on the developer Mac.  SOC2 CC8.1,
IEC 62304 §5.8.2 (build of each released configuration).
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
MATRIX_PATH = os.path.join(REPO_ROOT, "tools", "ci", "feature_matrix.json")
DANGER = {"npu-high-dram-model-heap", "smp-secondary-tasks", "rknpu-stub-blobs", "mali-stub-blobs"}


def load_entries(path: str = MATRIX_PATH) -> list[dict]:
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)["entries"]


def entry_features(entry: dict) -> set[str]:
    args = entry["args"]
    feats: set[str] = set()
    for i, arg in enumerate(args):
        if arg == "--features" and i + 1 < len(args):
            feats |= {f for f in args[i + 1].split(",") if f}
    return feats


def cargo_argv(entry: dict) -> list[str]:
    return ["cargo", entry["mode"], "--locked", "--target", "aarch64-unknown-none", *entry["args"]]


def run(entry: dict) -> int:
    if entry_features(entry) & DANGER:
        print(f"feature-matrix: {entry['id']} enables a danger flag; refusing", file=sys.stderr)
        return 2
    argv = cargo_argv(entry)
    print(f"feature-matrix: [{entry['id']}] {' '.join(argv)}", flush=True)
    return subprocess.run(argv, cwd=REPO_ROOT).returncode


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    group = ap.add_mutually_exclusive_group(required=True)
    group.add_argument("--list", action="store_true")
    group.add_argument("--id")
    group.add_argument("--all", action="store_true")
    args = ap.parse_args(argv)
    entries = load_entries()
    if args.list:
        print(json.dumps([e["id"] for e in entries]))
        return 0
    if args.id:
        match = [e for e in entries if e["id"] == args.id]
        if not match:
            print(f"feature-matrix: unknown id {args.id}", file=sys.stderr)
            return 2
        return run(match[0])
    for entry in entries:
        rc = run(entry)
        if rc != 0:
            return rc
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
