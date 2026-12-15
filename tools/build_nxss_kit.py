#!/usr/bin/env python3
"""Build the standalone NXSS sensor developer kit (`make nxss-kit`).

Collects the standard, the C header and example, the reference sensor, the
conformance check, a reduced input catalog and the AI-assistant skill into
`dist/nxss-kit/` and `dist/nxss-kit-<version>.zip`, with the repository
paths in the copied texts rewritten to the kit's flat layout, so a vendor
needs nothing else from this repository.

The catalog is reduced on purpose: ids, kinds, units, rates, ranges and
parts only.  Alarm limits and the clinical sign-off stay in the repository.
"""
import json
import os
import re
import shutil
import sys
import zipfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VERSION = "1"  # the NXSS protocol version the kit implements

# source (repo-relative) -> name in the kit
FILES = {
    "tools/nxss_kit/README.md": "README.md",
    "tools/nxss_kit/LICENSE": "LICENSE",
    "docs/architecture/nxss-sensor-protocol.md": "PROTOCOL.md",
    "tools/nxss_kit/nxss_sensor.h": "nxss_sensor.h",
    "tools/nxss_kit/example_oximeter.c": "example_oximeter.c",
    "tools/nxss_ref_sensor.py": "nxss_ref_sensor.py",
    "tools/nxss_check.py": "nxss_check.py",
    ".agents/skills/nxss-sensor/SKILL.md": "skill/SKILL.md",
    "tools/nxss_kit/nxss_new.py": "nxss_new.py",
    "tools/nxss_kit/ai/AGENTS.md": "ai/AGENTS.md",
}
PROMPTS = ".agents/skills/nxss-sensor/prompts"
# Longest first: repository paths in the texts -> kit paths.
REWRITE = [
    ("docs/architecture/nxss-sensor-protocol.md", "PROTOCOL.md"),
    ("docs/development/sensor-developer-framework.md", "README.md"),
    ("tools/nxss_kit/nxss_sensor.h", "nxss_sensor.h"),
    ("tools/nxss_kit/example_oximeter.c", "example_oximeter.c"),
    ("tools/nxss_ref_sensor.py", "nxss_ref_sensor.py"),
    ("tools/nxss_check.py", "nxss_check.py"),
    ("nxss-sensor-protocol.md", "PROTOCOL.md"),
    (".agents/skills/nxss-sensor/", "skill/"),
]
CATALOG_KEYS = ("id", "kind", "unit", "label", "rate_hz", "range", "parts")


def reduced_catalog():
    with open(os.path.join(REPO, ".agents/nexusai/medical/signals.json")) as fh:
        full = json.load(fh)
    signals = [
        {k: s[k] for k in CATALOG_KEYS if k in s}
        for s in full["signals"]
        if s["kind"] in ("numeric", "group", "wave")
    ]
    return {"nxss_version": int(VERSION), "catalog_version": full.get("version"), "signals": signals}


def main():
    out = os.path.join(REPO, "dist", "nxss-kit")
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(os.path.join(out, "skill", "prompts"))
    os.makedirs(os.path.join(out, "ai"))
    files = dict(FILES)
    for name in sorted(os.listdir(os.path.join(REPO, PROMPTS))):
        files[f"{PROMPTS}/{name}"] = f"skill/prompts/{name}"
    for src, dst in files.items():
        with open(os.path.join(REPO, src), encoding="utf-8") as fh:
            text = fh.read()
        # Blocks that only make sense inside the NexusAI repository.
        text = re.sub(r"<!-- repo-only -->.*?<!-- /repo-only -->\n*", "", text, flags=re.S)
        for a, b in REWRITE:
            text = text.replace(a, b)
        with open(os.path.join(out, dst), "w", encoding="utf-8") as fh:
            fh.write(text)
    with open(os.path.join(out, "catalog.json"), "w", encoding="utf-8") as fh:
        json.dump(reduced_catalog(), fh, indent=1)
        fh.write("\n")
    # No path of this repository may be left in the kit.
    leaks = []
    for root, _dirs, names in os.walk(out):
        for n in names:
            with open(os.path.join(root, n), encoding="utf-8") as fh:
                body = fh.read()
            for needle in ("tools/", "docs/", ".agents/", "src/kernel"):
                if needle in body:
                    leaks.append(f"{os.path.relpath(os.path.join(root, n), out)}: {needle}")
    if leaks and "--allow-repo-paths" not in sys.argv:
        print("build_nxss_kit: repository paths left in the kit:\n  " + "\n  ".join(sorted(set(leaks))))
        return 1
    zpath = os.path.join(REPO, "dist", f"nxss-kit-{VERSION}.zip")
    with zipfile.ZipFile(zpath, "w", zipfile.ZIP_DEFLATED) as z:
        for root, _dirs, names in os.walk(out):
            for n in sorted(names):
                full = os.path.join(root, n)
                z.write(full, os.path.join("nxss-kit", os.path.relpath(full, out)))
    print(f"nxss kit: {os.path.relpath(out, REPO)}/ and {os.path.relpath(zpath, REPO)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
