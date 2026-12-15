#!/usr/bin/env python3
"""THIRD_PARTY.md coverage gate (GPL-2.0-only launch, 2026-10-31).

Every tracked direct child of `assets/` and `third_party/` must be named in
THIRD_PARTY.md so no bundled blob, model or vendored tree ships without its
terms recorded (those files keep their own licenses and are NOT relicensed
under the project's GPL-2.0-only).  ISO 27001 A.5.32 / IEC 62304 §8.1.2.
"""
from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOTS = ("assets", "third_party")
# Whole trees that carry foreign-licensed code outside assets/ and third_party/.
# Whole trees carrying foreign-licensed code outside assets/ and third_party/
# that must be recorded in THIRD_PARTY.md (none at present).
TREES: tuple[str, ...] = ()
DOC = "THIRD_PARTY.md"


def tracked_entries(repo: Path) -> list[str]:
    out = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z", *ROOTS], check=True, capture_output=True
    ).stdout.decode("utf-8", "replace")
    names = {"/".join(p.split("/")[:2]) for p in out.split("\0") if p.count("/") >= 1}
    trees = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z", *TREES], check=True, capture_output=True
    ).stdout.decode("utf-8", "replace")
    names |= {t for t in TREES if t in trees}
    return sorted(names)


def scanned_entries(repo: Path) -> list[str]:
    found = [
        f"{root}/{child.name}"
        for root in ROOTS
        if (repo / root).is_dir()
        for child in (repo / root).iterdir()
    ]
    return sorted(found + [t for t in TREES if (repo / t).is_dir()])


def _covered(doc: str, entry: str) -> bool:
    # The entry must be a whole backticked token in the first cell of a table
    # row: a prose mention or a longer path with the same prefix does not count.
    return re.search(rf"^\|[^|\n]*`{re.escape(entry)}`[^|\n]*\|", doc, re.MULTILINE) is not None


def missing_entries(repo: Path, entries: list[str] | None = None) -> list[str]:
    doc = (repo / DOC).read_text(encoding="utf-8") if (repo / DOC).exists() else ""
    names = scanned_entries(repo) if entries is None else entries
    return [e for e in names if not _covered(doc, e)]


def main() -> int:
    repo = Path(__file__).resolve().parents[2]
    missing = missing_entries(repo, tracked_entries(repo))
    for e in missing:
        print(f"{DOC}: no entry for {e}", file=sys.stderr)
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main())
