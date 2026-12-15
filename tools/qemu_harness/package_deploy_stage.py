#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Write the guest files `make test-package-deploy` stages onto its disk:
what `nxdev package push` would upload (canonical JSON and its signature
under /var/nxpackages/incoming/) plus files the device must refuse.

    package_deploy_stage.py <root-dir> <config-signing-key.pem>

The key is a throwaway made by the Makefile target for this run.
"""
import copy
import json
import pathlib
import shutil
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import nxpackage  # noqa: E402

INCOMING = "/var/nxpackages/incoming"


def sign(key: str, host_file: pathlib.Path, device_path: str) -> None:
    subprocess.run(
        [sys.executable, str(REPO / "tools" / "sign_config.py"), "sign", "--key", key,
         "--file", str(host_file), "--device-path", device_path, "--role", "config",
         "--allow-classical", "--counter", "1"],
        check=True, stdout=subprocess.DEVNULL)


def main(root_text: str, key: str) -> None:
    root = pathlib.Path(root_text)
    incoming = root / "var" / "nxpackages" / "incoming"
    tests = root / "var" / "pktest"
    incoming.mkdir(parents=True, exist_ok=True)
    tests.mkdir(parents=True, exist_ok=True)

    example = REPO / "examples" / "nxpackages" / "acme-ward-kit" / "acme-ward-kit.nxpackage.json"
    full = nxpackage.load(example)
    nxpackage.validate(full, stem="acme-ward-kit", tools=nxpackage.nxworkflow.seed_tools(REPO),
                       skills=nxpackage.seed_skills(REPO))
    canonical = nxpackage.canonical_json(full)
    good = incoming / "acme-ward-kit.json"
    good.write_bytes(canonical)
    sign(key, good, f"{INCOMING}/acme-ward-kit.json")

    # The same bytes with no signature; and moved (a signature is bound to
    # the path it was made for).
    (tests / "unsigned.json").write_bytes(canonical)
    (tests / "moved.json").write_bytes(canonical)
    shutil.copy(str(good) + ".sig", str(tests / "moved.json.sig"))
    # A signature over other bytes.
    tampered = incoming / "tamper.json"
    tampered.write_bytes(canonical.replace(b"time status", b"format fs CONFIRM"))
    assert tampered.read_bytes() != canonical
    shutil.copy(str(good) + ".sig", str(tampered) + ".sig")

    def variant(name, mutate):
        doc = copy.deepcopy(json.loads(canonical))
        mutate(doc)
        (tests / name).write_text(json.dumps(doc) + "\n")

    variant("v2.json", lambda d: d.__setitem__("format", "nxpackage/2"))

    looks = {
        "format": "nxpackage/1", "name": "os-looks", "version": "0.2.0",
        "publisher": "acme-medical", "description": "Two read-only looks at the device",
        "workflows": [
            {"name": "os-look", "description": "Show the OS status",
             "steps": [{"id": "os", "cmd": "status"}]},
            {"name": "disk-look", "description": "Show storage",
             "steps": [{"id": "st", "cmd": "storage_status"}]},
        ],
    }
    nxpackage.validate(looks, tools=nxpackage.nxworkflow.seed_tools(REPO))
    # Skills only, unsigned, but under the signed package's name.
    (tests / "samename.json").write_bytes(
        nxpackage.canonical_json(dict(looks, name="acme-ward-kit")))
    (incoming / "os-looks.json").write_bytes(nxpackage.canonical_json(looks))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
