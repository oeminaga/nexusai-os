#!/usr/bin/env python3
"""No new dead inline tests (CI gap plan Task 14, 2026-09-29).

The kernel bin has `test = false`, so a `#[test]` in src/ runs only if some
host test crate (tests/*.rs, fuzz/fuzz_targets/*.rs) #[path]-mounts its file
(directly or as a `mod x;` child of a mounted file).  127 such tests in 20
files never compiled (testing-ci-release-02) while looking like coverage.
This check fails on any NEW unmounted test-bearing file and on stale entries
in tools/ci/dead_inline_tests_allowlist.txt.  IEC 62304 §5.5.5.
"""
from __future__ import annotations

import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOWLIST = os.path.join(REPO_ROOT, "tools", "ci", "dead_inline_tests_allowlist.txt")
PATH_ATTR = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", re.M)
# A `mod x;` whose nearest preceding attribute is `#[cfg(not(test))]` (or any
# cfg mentioning `not(test)`) is compiled OUT of every host test crate, so the
# child file's inline tests are dead even though the parent is mounted
# (gap review 2026-10-10 N4: net_policy/manifest.rs hid 6 tests this way).
CFG_NOT_TEST_MOD = re.compile(
    r"#\[cfg\([^\]]*not\(\s*test\s*\)[^\]]*\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;"
)
CRATE_DIRS = ("tests", "fuzz/fuzz_targets")


def _norm(path: str) -> str:
    return os.path.normpath(path).replace(os.sep, "/")


def reachable(root: str) -> set[str]:
    seen: set[str] = set()

    def visit(rel: str) -> None:
        full = os.path.join(root, rel)
        if rel in seen or not os.path.isfile(full):
            return
        seen.add(rel)
        with open(full, encoding="utf-8", errors="replace") as fh:
            text = fh.read()
        here = os.path.dirname(rel)
        for m in PATH_ATTR.finditer(text):
            visit(_norm(os.path.join(here, m.group(1))))
        if rel.startswith("src/"):
            gated = {m.group(1) for m in CFG_NOT_TEST_MOD.finditer(text)}
            for m in MOD_DECL.finditer(text):
                if m.group(1) in gated:
                    continue
                visit(_norm(os.path.join(here, m.group(1) + ".rs")))
                visit(_norm(os.path.join(here, m.group(1), "mod.rs")))

    for crate_dir in CRATE_DIRS:
        full = os.path.join(root, crate_dir)
        if os.path.isdir(full):
            for name in sorted(os.listdir(full)):
                if name.endswith(".rs"):
                    visit(f"{crate_dir}/{name}")
    return seen


def test_bearing(root: str) -> set[str]:
    out = set()
    for dirpath, _dirs, files in os.walk(os.path.join(root, "src")):
        for name in files:
            if name.endswith(".rs"):
                full = os.path.join(dirpath, name)
                with open(full, encoding="utf-8", errors="replace") as fh:
                    if "#[test]" in fh.read():
                        out.add(_norm(os.path.relpath(full, root)))
    return out


def load_allowlist(path: str) -> dict[str, str]:
    entries: dict[str, str] = {}
    if not os.path.exists(path):
        return entries
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line and not line.startswith("#"):
                rel, _, rest = line.partition(" ")
                entries[rel] = rest.strip()
    return entries


def check(root: str, allowlist: dict[str, str]) -> list[str]:
    dead = test_bearing(root) - reachable(root)
    errs = [
        f"{rel}: #[test]s that no host test crate compiles — mount it (tests/real_modules.rs pattern) "
        f"or add '<path> <OWNER> <reason>' to tools/ci/dead_inline_tests_allowlist.txt"
        for rel in sorted(dead - set(allowlist))
    ]
    errs += [
        f"{rel}: stale allowlist entry (now mounted or no longer has tests) — delete the line"
        for rel in sorted(set(allowlist) - dead)
    ]
    return errs


def main(argv: list[str]) -> int:
    errs = check(REPO_ROOT, load_allowlist(ALLOWLIST))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print("dead inline tests: OK (no new unmounted test-bearing files)")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
