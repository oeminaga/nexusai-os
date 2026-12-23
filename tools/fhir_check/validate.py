#!/usr/bin/env python3
"""Run the official HL7 FHIR validator over what the FHIR listener serves.

Every resource, a search Bundle per type, the CapabilityStatement, the
device's own DeviceDefinition + profile and the refusal bodies are fetched
from the real code (`hostserver.py`) and checked against FHIR R4 and US Core.
Exit 1 on any error or fatal issue; warnings are printed, not hidden.

Needs Java, the network on the first run (packages, terminology server
tx.fhir.org - only synthetic data is sent) and about 200 MB for the jar.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import shutil
import subprocess
import sys
import urllib.request

import hostserver

ROOT = hostserver.ROOT
CACHE = ROOT / ".cache/fhir/dl"
OUT = ROOT / ".state/fhir_check"
VERSION = "7.0.10"
SHA256 = "ffbde7e60e6a949a0bc6f73461732f06f47fad96e2df13bd95094c83e5143e37"
URL = f"https://github.com/hapifhir/org.hl7.fhir.core/releases/download/{VERSION}/validator_cli.jar"
US_CORE = "hl7.fhir.us.core#6.1.0"
TYPES = ("Patient", "Encounter", "Observation", "ServiceRequest", "Practitioner", "Organization",
         "Location", "Specimen", "Provenance")


def jar() -> pathlib.Path:
    path = CACHE / "validator_cli.jar"
    if not path.exists():
        CACHE.mkdir(parents=True, exist_ok=True)
        print(f"fetching {URL}")
        tmp = path.with_suffix(".part")
        with urllib.request.urlopen(URL) as r, tmp.open("wb") as f:
            shutil.copyfileobj(r, f)
        tmp.rename(path)
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    if digest != SHA256:
        raise SystemExit(f"{path}: sha256 {digest} is not the pinned one")
    return path


def fetch(base: str, into: pathlib.Path) -> int:
    shutil.rmtree(into, ignore_errors=True)
    into.mkdir(parents=True)

    def keep(name: str, path: str, want: int = 200) -> dict:
        status, doc = hostserver.get(base + path)
        if status != want:
            raise SystemExit(f"GET {path}: {status}, expected {want}")
        (into / f"{name}.json").write_text(json.dumps(doc, indent=1))
        return doc

    keep("metadata", "/metadata")
    keep("DeviceDefinition", "/DeviceDefinition")
    keep("StructureDefinition", "/StructureDefinition/nexusai-device-definition")
    keep("refused", "/Patient?_nosuch=1", 400)
    keep("notfound", "/Patient/p-0000000000000000", 404)
    n = 0
    for t in TYPES:
        page, path = 0, f"/{t}"
        while path:  # a page ends where the device's TLS buffer does
            doc = keep(f"search-{t}-{page}", path)
            for e in doc.get("entry", []):
                rid = e["resource"]["id"]
                keep(f"{t}-{rid}", f"/{t}/{rid}")
                n += 1
            path = next((x["url"].split("/fhir", 1)[1] for x in doc["link"] if x["relation"] == "next"), None)
            page += 1
    keep("search-include", "/Observation?_include=Observation:patient")
    for t in TYPES[:4]:
        keep(f"search-provenance-{t}", f"/{t}?_revinclude=Provenance:target")
    keep("search-empty", "/Patient?identifier=nobody")
    if n < 10:
        raise SystemExit(f"only {n} resources served: the check would prove little")
    return n


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--warnings", action="store_true", help="fail on warnings too")
    args = ap.parse_args()
    tool = jar()
    served, report = OUT / "served", OUT / "validator.json"
    with hostserver.serve(OUT / "validate-server.log") as base:
        n = fetch(base, served)
    report.unlink(missing_ok=True)
    # The device's own profile is given to the validator from what was served.
    cmd = ["java", "-Dfile.encoding=UTF-8", "-jar", str(tool), str(served), "-version", "4.0.1",
           "-ig", US_CORE, "-ig", str(served / "StructureDefinition.json"), "-output", str(report)]
    with (OUT / "validator.log").open("w") as log:
        subprocess.run(cmd, cwd=OUT, stdout=log, stderr=log, check=False)
    if not report.exists():
        raise SystemExit(f"the validator wrote no report; see {OUT / 'validator.log'}")
    doc = json.loads(report.read_text())
    outcomes = [e["resource"] for e in doc.get("entry", [])] if doc["resourceType"] == "Bundle" else [doc]
    files = len(list(served.glob("*.json")))
    if len(outcomes) != files:
        raise SystemExit(f"{files} files served, {len(outcomes)} judged; see {OUT / 'validator.log'}")
    count = {"fatal": 0, "error": 0, "warning": 0, "information": 0}
    warned: dict[str, int] = {}
    for o in outcomes:
        name = next((x.get("valueString", "") for x in o.get("extension", []) if x["url"].endswith("operationoutcome-file")), "?")
        for i in o.get("issue", []):
            count[i["severity"]] += 1
            text = i.get("details", {}).get("text", i.get("diagnostics", ""))
            if i["severity"] == "warning":
                warned[text] = warned.get(text, 0) + 1
            elif i["severity"] != "information":
                print(f"{i['severity']:8} {pathlib.Path(name).name} {','.join(i.get('expression', []))}: {text}")
    for text, times in sorted(warned.items(), key=lambda kv: -kv[1]):
        print(f"warning  x{times}: {text[:300]}")
    bad = count["fatal"] + count["error"] + (count["warning"] if args.warnings else 0)
    print(f"HL7 validator {VERSION}, {US_CORE}: {n} resources, {files} documents, "
          f"{count['fatal'] + count['error']} errors, {count['warning']} warnings -> {'FAIL' if bad else 'PASS'}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
