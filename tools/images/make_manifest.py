#!/usr/bin/env python3
"""Build the manifest for an official NexusAI OS image (run by images.yml).

    make_manifest.py --board orangepi-5b --tag v0.7.0 --image FILE \
        --repo-url https://github.com/oeminaga/nexusai-os --out images/orangepi-5b/NAME.json
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from datetime import date
from pathlib import Path


def _slug(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def make_manifest(board: str, version: str, image_path: Path, repo_url: str, tag: str,
                  created: str | None = None) -> dict:
    h = hashlib.sha256(); size = 0
    with open(image_path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk); size += len(chunk)
    base = f"{repo_url}/releases/download/{tag}/{image_path.name}"
    owner = repo_url.rstrip("/").split("/")[-2]
    return {
        "name": _slug(f"nexusai-{board}-{version}")[:49].rstrip("-"),
        "board": board, "base_version": tag, "tier": "official",
        "author": {"name": "AI VOBIS LLC and Okyaz Eminaga", "github": owner},
        "description": f"Official NexusAI OS image for {board}",
        "changes": "None: official build from the tagged source.",
        "source_url": f"{repo_url}/archive/refs/tags/{tag}.tar.gz",
        "build_recipe_url": f"{repo_url}/blob/{tag}/docs/deployment/FLASHING.md",
        "download_url": base, "size": size, "sha256": h.hexdigest(),
        "signature_url": base + ".sig", "license": "GPL-2.0-only",
        "created": created or date.today().isoformat(),
    }


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--board", required=True); ap.add_argument("--tag", required=True)
    ap.add_argument("--image", required=True, type=Path); ap.add_argument("--repo-url", required=True)
    ap.add_argument("--out", required=True, type=Path)
    a = ap.parse_args(argv)
    m = make_manifest(a.board, a.tag, a.image, a.repo_url, a.tag)
    a.out.parent.mkdir(parents=True, exist_ok=True)
    a.out.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")
    print(a.out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
