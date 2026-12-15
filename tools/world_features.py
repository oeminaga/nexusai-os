"""Host mirror of src/kernel/world_features.rs (2026-12-02).

Feature layout + encoding of an agent world-model snapshot, and the W1
transition-row parser, for the NexusWM training track
(docs/superpowers/plans/2026-12-02-world-model-training-track.md).  The
layout is DERIVED from .agents/nexusai/world/facts.json exactly as the kernel
derives it; tests/fixtures/world/features/ pins both sides.

    python3 tools/world_features.py --fixture    # (re)write the fixture
    python3 tools/world_features.py --check      # compare with the fixture
"""

from __future__ import annotations

import argparse
import json
import os
import sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
FACTS = os.path.join(ROOT, ".agents", "nexusai", "world", "facts.json")
FIXTURE_DIR = os.path.join(ROOT, "tests", "fixtures", "world", "features")


def keys(vocab: dict) -> list[tuple[str, dict]]:
    out = []
    for f in vocab["facts"]:
        k = f["key"]
        if "(*)" in k:
            pre, suf = k.split("(*)", 1)
            for p in f.get("params", []):  # open parameters are not featurised
                out.append((f"{pre}({p}){suf}", f))
        else:
            out.append((k, f))
    return out


def layout(vocab: dict) -> list[str]:
    names = []
    for key, f in keys(vocab):
        t = f["type"]
        if t == "text":
            continue
        if t == "bool":
            names.append(f"{key}:true")
        elif t == "enum":
            names += [f"{key}:{v}" for v in f["values"]]
        elif t == "count":
            names.append(f"{key}:log2p1")
        names.append(f"{key}:unknown")
    return names


def squash(n: int) -> float:
    v = n + 1
    e = v.bit_length() - 1
    base = 1 << e
    return e + (v - base) / base


def encode(vocab: dict, snap: dict[str, str]) -> list[float]:
    vec: list[float] = []
    for key, f in keys(vocab):
        t = f["type"]
        if t == "text":
            continue
        val = snap.get(key, "unknown")
        unknown = val == "unknown"
        if t == "bool":
            vec.append(1.0 if val == "true" else 0.0)
        elif t == "enum":
            vec += [1.0 if val == v else 0.0 for v in f["values"]]
        elif t == "count":
            vec.append(0.0 if unknown else squash(int(val)))
        vec.append(1.0 if unknown else 0.0)
    return vec


def parse_canonical(text: str) -> dict[str, str]:
    return dict(line.split("=", 1) for line in text.splitlines() if line)


def parse_row(line: str) -> dict:
    """W1 row -> {'ms','tool','arg','out','dur','pre':{..},'post':{..}}."""
    head, pre, chg = line.rstrip("\n").split(" |", 2)
    parts = head.split()
    if parts[0] != "W1":
        raise ValueError(f"not a W1 row: {parts[0]!r}")
    row = dict(p.split("=", 1) for p in parts[1:])
    row["ms"], row["dur"] = int(row["ms"]), int(row["dur"])
    row["pre"] = dict(t.split("=", 1) for t in pre.split())
    post = dict(row["pre"])
    post.update(dict(t.split("=", 1) for t in chg.split()))
    row["post"] = post
    return row


def render(vocab: dict, snap: dict[str, str]) -> str:
    return "".join(f"{n} {x:.6f}\n" for n, x in zip(layout(vocab), encode(vocab, snap)))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--fixture", action="store_true")
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    vocab = json.load(open(FACTS))
    snap_path = os.path.join(FIXTURE_DIR, "snapshot.txt")
    exp_path = os.path.join(FIXTURE_DIR, "expected.txt")
    snap = parse_canonical(open(snap_path).read())
    got = render(vocab, snap)
    if a.fixture:
        open(exp_path, "w").write(got)
        print(f"wrote {exp_path} ({len(layout(vocab))} dims)")
        return 0
    if got != open(exp_path).read():
        print("world_features: Python encoding differs from the fixture", file=sys.stderr)
        return 1
    print(f"world_features: fixture OK ({len(layout(vocab))} dims)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
