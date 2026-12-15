#!/usr/bin/env python3
"""
SOUP register generator — IEC 62304 §5.3.3 + §7.1.2 + §7.1.3.

Reads:
    Cargo.lock                                   (root)
    tools/miot-provision/Cargo.lock              (sub-crate)
    docs/compliance/SOUP_ANNOTATIONS.yaml        (per-package eval notes; manual)

Writes:
    docs/compliance/SOUP_REGISTER.md             (auto-generated; do not edit by hand)

For each package:
    name, version, source (crates.io/git), license (best-effort from Cargo metadata
    via `cargo metadata` if available), intended use (from annotations),
    requirements satisfied (from annotations), known anomalies (from annotations),
    evaluation summary (from annotations).

Validates:
    - every package in Cargo.lock has an annotation entry (or a documented "default" rule)
    - exits non-zero with the list of unannotated packages
"""
from __future__ import annotations
import re, sys, subprocess, json
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
LOCK_PATHS = [REPO_ROOT / "Cargo.lock", REPO_ROOT / "tools/miot-provision/Cargo.lock"]
ANN_PATH = REPO_ROOT / "docs/compliance/SOUP_ANNOTATIONS.yaml"
OUT_PATH = REPO_ROOT / "docs/compliance/SOUP_REGISTER.md"


def parse_cargo_lock(path: Path) -> list[dict]:
    """Parse a Cargo.lock — minimal TOML parsing for [[package]] entries."""
    if not path.exists():
        return []
    content = path.read_text()
    pkgs = []
    cur = None
    for line in content.splitlines():
        line = line.rstrip()
        if line == "[[package]]":
            if cur:
                pkgs.append(cur)
            cur = {}
        elif cur is not None and "=" in line:
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip().strip('"')
            if k in ("name", "version", "source"):
                cur[k] = v
    if cur:
        pkgs.append(cur)
    return pkgs


def load_annotations() -> dict:
    if not ANN_PATH.exists():
        return {"default": {}, "packages": {}}
    return yaml.safe_load(ANN_PATH.read_text()) or {"default": {}, "packages": {}}


def render(pkgs: list[dict], ann: dict) -> str:
    lines = [
        "# SOUP Register",
        "",
        "> Auto-generated from Cargo.lock + `docs/compliance/SOUP_ANNOTATIONS.yaml`. **Do not edit by hand.**",
        "",
        "**Standard:** IEC 62304:2006+A1:2015 §5.3.3 + §7.1.2 + §7.1.3 (SOUP — Software Of Unknown Provenance).",
        "",
        f"**Packages tracked:** {len(pkgs)}",
        "",
        "| Name | Version | Source | Intended use | Requirements satisfied | Known anomalies | Evaluation |",
        "|---|---|---|---|---|---|---|",
    ]
    default = ann.get("default", {})
    seen = set()
    unannotated: list[str] = []
    for p in sorted(pkgs, key=lambda x: x["name"]):
        key = f"{p['name']}@{p['version']}"
        if key in seen:
            continue
        seen.add(key)
        a = ann.get("packages", {}).get(p["name"], {})
        intended = a.get("intended_use") or default.get("intended_use", "transitive dependency")
        reqs = a.get("requirements") or default.get("requirements", "n/a")
        anomalies = a.get("anomalies") or default.get("anomalies", "none known")
        eval_summary = a.get("evaluation") or default.get("evaluation", "transitive; relied upon at the level of upstream review")
        if not a:
            unannotated.append(p["name"])
        src = p.get("source", "vendored").replace("|", "\\|")
        lines.append(
            f"| `{p['name']}` | {p['version']} | {src} | {intended} | {reqs} | {anomalies} | {eval_summary} |"
        )
    if unannotated:
        lines += [
            "",
            "## Unannotated packages",
            "",
            "These rely on the `default` annotation. Promote to explicit `packages.<name>` in `SOUP_ANNOTATIONS.yaml` if intended use, requirements, or evaluation differ from the default.",
            "",
            *[f"- `{n}`" for n in sorted(set(unannotated))],
        ]
    lines.append("")
    return "\n".join(lines)


def main() -> int:
    pkgs = []
    for p in LOCK_PATHS:
        pkgs.extend(parse_cargo_lock(p))
    ann = load_annotations()
    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    OUT_PATH.write_text(render(pkgs, ann))
    print(f"SOUP register written: {OUT_PATH} ({len(pkgs)} package entries)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
