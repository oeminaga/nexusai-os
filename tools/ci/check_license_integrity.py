#!/usr/bin/env python3
"""Licence-integrity gate: the project's license is GPL-2.0-only.

Fails CI when LICENSE no longer matches the pinned GPL-2.0 text
(LICENSE_SHA256) or Cargo.toml `license` is not "GPL-2.0-only", so a licence
change is always a deliberate, visible edit of this file (CODEOWNERS-protected).
SOC 2 CC8.1, ISO 27001 A.5.32 / A.8.32.
"""
from __future__ import annotations

import hashlib
import re
import sys
from pathlib import Path

# SHA-256 of the unmodified GNU GPL v2 text shipped as LICENSE (2026-10-31).
LICENSE_SHA256 = "edaef632cbb643e4e7a221717a6c441a4c1a7c918e6e4d56debc3d8739b233f6"


def check(repo: Path, license_sha256: str = LICENSE_SHA256) -> list[str]:
    errs: list[str] = []
    lic = repo / "LICENSE"
    if not lic.exists() or hashlib.sha256(lic.read_bytes()).hexdigest() != license_sha256:
        errs.append("LICENSE is missing or no longer matches the pinned GPL-2.0 text")
    cargo = (repo / "Cargo.toml").read_text(encoding="utf-8") if (repo / "Cargo.toml").exists() else ""
    if not re.search(r'^license\s*=\s*"GPL-2\.0-only"\s*$', cargo, re.MULTILINE):
        errs.append('Cargo.toml: license must be "GPL-2.0-only"')
    return errs


def main() -> int:
    repo = Path(__file__).resolve().parents[2]
    errs = check(repo)
    for e in errs:
        print(e, file=sys.stderr)
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())
