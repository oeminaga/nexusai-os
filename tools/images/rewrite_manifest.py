#!/usr/bin/env python3
"""Point a community manifest at the hosted copies (run by mirror-image.yml).

    rewrite_manifest.py MANIFEST.json IMAGE_URL SOURCE_URL
"""
from __future__ import annotations

import json
import sys
from pathlib import Path


def rewrite_manifest(path: Path, image_url: str, source_url: str) -> None:
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    data["download_url"] = image_url
    data["source_url"] = source_url
    Path(path).write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: rewrite_manifest.py MANIFEST.json IMAGE_URL SOURCE_URL")
    rewrite_manifest(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
