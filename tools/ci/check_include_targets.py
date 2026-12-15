#!/usr/bin/env python3
"""Fail when kernel source include_bytes!/include_str!s a file git does not track.

CI gap plan Task 2 (2026-09-29).  assets/video_raw.bin was gitignored but
embedded by src/main.rs and src/kernel/video.rs, so the kernel built on the
developer Mac and nowhere else (testing-ci-release-03).  IEC 62304 §8.1.2:
every build input must be under configuration control.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
LITERAL = re.compile(r'include_(?:bytes|str)!\(\s*"([^"]+)"\s*\)')


def tracked_files(root: str) -> set[str]:
    out = subprocess.run(["git", "-C", root, "ls-files", "-z"], check=True, capture_output=True).stdout
    return {p for p in out.decode("utf-8", "replace").split("\0") if p}


def find_untracked_includes(root: str, tracked: set[str]) -> list[tuple[str, str]]:
    bad = []
    src_root = os.path.join(root, "src")
    for dirpath, _dirs, files in os.walk(src_root):
        for name in sorted(files):
            if not name.endswith(".rs"):
                continue
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root)
            with open(path, encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    if line.lstrip().startswith("//"):
                        continue
                    for m in LITERAL.finditer(line):
                        target = os.path.normpath(os.path.join(os.path.dirname(rel), m.group(1)))
                        if target not in tracked:
                            bad.append((rel, target))
    return bad


def main(argv: list[str]) -> int:
    bad = find_untracked_includes(REPO_ROOT, tracked_files(REPO_ROOT))
    for src, target in bad:
        print(f"::error file={src}::embeds untracked file {target} (clean clones cannot build)")
    if not bad:
        print("include targets: OK (every include_bytes!/include_str! literal is tracked)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
