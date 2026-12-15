#!/usr/bin/env python3
"""Tracked-file hygiene (CI gap plan Task 19, 2026-09-29; testing-ci-release-16).

~120 one-off artefacts were tracked (patch_*/fix* scripts, a screenshot with
a U+202F filename inside src/, Python inside src/kernel, scratch dot files,
root test harnesses) and semgrep/SBOM/auditors scanned them as product.
This check fails on any tracked path in a stray class unless it is listed
in tools/ci/hygiene_allowlist.txt (grandfathered), and on stale allowlist
entries.  ISO 27001 A.8.32 / IEC 62304 §8.1.2 configuration items.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOWLIST = os.path.join(REPO_ROOT, "tools", "ci", "hygiene_allowlist.txt")
# Assembly is source too: the reset entry and the QEMU EL0 RTOS fixture.
SRC_ALLOWED_NON_RS = {"src/boot.S", "src/kernel/rtos_el0_test.S"}
RULES = [
    (re.compile(r"^patch_[^/]*\.py$"), "one-off patch script at repo root"),
    (re.compile(r"^fix[^/]*\.(py|patch|sed)$"), "one-off fix script at repo root"),
    (re.compile(r"^\.[^/]+\.(txt|c|h)$"), "scratch dot file at repo root"),
    (re.compile(r"(^|/)\.DS_Store$"), "macOS metadata"),
    (re.compile(r"\.(orig|rej|bak|swp)$"), "editor/patch backup"),
    (re.compile(r"^[^/]+\.(png|jpe?g|gif)$"), "image at repo root"),
    (re.compile(r"^[^/]+\.expect$|^test_[^/]*\.sh$"), "test harness at repo root (belongs under tests/)"),
]


def violations(paths: list[str]) -> list[tuple[str, str]]:
    out = []
    for p in paths:
        reason = None
        for rx, why in RULES:
            if rx.search(p):
                reason = why
                break
        if reason is None and re.match(r"^[^/]+\.rs$", p) and p != "build.rs":
            reason = "scratch Rust file at repo root"
        if reason is None and p.startswith("src/") and not p.endswith(".rs") and p not in SRC_ALLOWED_NON_RS:
            reason = "non-Rust artefact under src/"
        if reason is None and (re.search(r"\s", p) or not p.isascii()):
            reason = "whitespace or non-ASCII in path"
        if reason:
            out.append((p, reason))
    return out


def tracked(root: str) -> list[str]:
    out = subprocess.run(["git", "-C", root, "ls-files", "-z"], check=True, capture_output=True).stdout
    return [p for p in out.decode("utf-8", "replace").split("\0") if p]


def load_allowlist(path: str) -> set[str]:
    if not os.path.exists(path):
        return set()
    with open(path, encoding="utf-8") as fh:
        return {l.rstrip("\n") for l in fh if l.strip() and not l.startswith("#")}


def check(paths: list[str], allowlist: set[str]) -> list[str]:
    bad = violations(paths)
    errs = [f"{p}: {why}" for p, why in bad if p not in allowlist]
    flagged = {p for p, _ in bad}
    errs += [f"{p}: stale allowlist entry (no longer tracked or no longer a violation)" for p in sorted(allowlist - flagged)]
    return errs


def main(argv: list[str]) -> int:
    paths = tracked(REPO_ROOT)
    if "--write-allowlist" in argv:
        with open(ALLOWLIST, "w", encoding="utf-8") as fh:
            fh.write("# Grandfathered stray paths (CI gap plan Task 19). Do not add lines; move or delete files instead.\n")
            for p, _ in sorted(violations(paths)):
                fh.write(p + "\n")
        print(f"hygiene allowlist written ({ALLOWLIST})")
        return 0
    errs = check(paths, load_allowlist(ALLOWLIST))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print("tree hygiene: OK")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
