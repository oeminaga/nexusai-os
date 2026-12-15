#!/usr/bin/env python3
"""Release gate: no test-only Cargo feature reaches a shipped bundle.

Expands every board bundle, the default set, `medical-device`, `agentic-os`
and the Makefile's shipped 5B image feature list, and fails when any of them
pulls in a feature that must never ship (AGENTS.md "Danger flags"):
fault injection, halt-on-fault debugging, the lab no-MFA sign-in, the CI
sentinel blobs, or QEMU-only bench transports.  Production gate, SOC 2 CC8.1,
IEC 62304 5.8 (release of a known configuration).
"""
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORBIDDEN = {
    "fault-injection", "fault-halt-debug", "lab-no-mfa",
    "rknpu-stub-blobs", "mali-stub-blobs",
    "safety-link-qemu", "sensor-uart-qemu", "group-peer-qemu",
    "driver-test-device", "kv-host-seed", "rtos-el0-test",
}


def expand(features, name, seen):
    for item in features.get(name, []):
        item = item.split("/")[0].removeprefix("dep:")
        if item in features and item not in seen:
            seen.add(item)
            expand(features, item, seen)
    return seen


def shipped_image_features():
    """The LLM_BOARD_FEATURE default assignment in the Makefile."""
    text = (ROOT / "Makefile").read_text()
    m = re.search(r"^LLM_BOARD_FEATURE\s*\??=\s*(\S+)", text, re.M)
    return m.group(1).split(",") if m else []


def main():
    features = tomllib.loads((ROOT / "Cargo.toml").read_text())["features"]
    roots = ["default", "medical-device", "agentic-os"]
    roots += [f for f in features if f.startswith("board-")]
    bad = []
    for r in roots:
        hit = expand(features, r, {r}) & FORBIDDEN
        if hit:
            bad.append(f"{r}: {sorted(hit)}")
    image = set()
    for f in shipped_image_features():
        image |= expand(features, f, {f})
    if image & FORBIDDEN:
        bad.append(f"LLM_BOARD_FEATURE: {sorted(image & FORBIDDEN)}")
    for line in bad:
        print("test-only feature in a shipped set ->", line)
    if bad:
        return 1
    print(f"ok: {len(roots)} bundles + shipped image, no test-only feature")
    return 0


if __name__ == "__main__":
    sys.exit(main())
