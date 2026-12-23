#!/usr/bin/env python3
"""Run the Inferno US Core Test Kit against the FHIR listener's real code.

Only the groups for what the device serves are judged: the CapabilityStatement,
Patient, Encounter, Laboratory Result Observation, ServiceRequest,
Organization, Practitioner, Provenance and Specimen.  The other US Core
profiles are not served; the SMART app launch and granular scope groups are NOT run (they
cannot present a client certificate; `make test-smart` covers the tokens), so
a clean result here is not a certification.

Known gaps are listed in `inferno_known.json` with a reason each.  Exit 1 on
a failure that is not listed, and on a listed one that no longer fails.

Needs Docker, git and the network.  Only synthetic data is used.
`--url` tests another endpoint (for example a proxy in front of QEMU).
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.request

import hostserver

ROOT = hostserver.ROOT
SRC = ROOT / ".cache/fhir/inferno"
OUT = ROOT / ".state/fhir_check"
KNOWN = ROOT / "tools/fhir_check/inferno_known.json"
REPO = "https://github.com/inferno-framework/us-core-test-kit"
TAG, COMMIT = "v1.2.1", "5e01e4eb0f3f3c2e57ad5f05862b4ce7cf9e5b80"
IMAGE = f"nexusai-inferno-us-core:{TAG}"
VALIDATOR = ("infernocommunity/inferno-resource-validator"
             "@sha256:39500ba610bafa2d1289d128c4a3724074d6d0b4f589446d6d32b90691f5d102")
SUITE = "us_core_v610"
# The kit hands references from one group to the next only inside one run, so the
# whole API group runs; only the groups of what the device serves are judged.
API = "2"
GROUPS = ("capability_statement", "patient", "encounter", "observation_lab", "service_request",
          "organization", "practitioner", "provenance", "specimen")
MRNS = ("FC100", "FC400")  # the fully described patient, and the one who died


def sh(*cmd: str, **kw) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, check=True, text=True, capture_output=True, **kw)


def image() -> None:
    if subprocess.run(["docker", "image", "inspect", IMAGE], capture_output=True).returncode == 0:
        return
    if not SRC.exists():
        sh("git", "clone", "-q", "--depth", "1", "-b", TAG, REPO, str(SRC))
    head = sh("git", "-C", str(SRC), "rev-parse", "HEAD").stdout.strip()
    if head != COMMIT:
        raise SystemExit(f"{SRC} is at {head}, not the pinned {COMMIT}")
    print("building the Inferno image (once)")
    sh("docker", "build", "-q", "-t", IMAGE, str(SRC))


@contextlib.contextmanager
def validator():
    """Inferno's own resource validator on a private Docker network."""
    net = f"nexusai-fhir-check-{os.getpid()}"
    name = f"{net}-validator"
    sh("docker", "network", "create", net)
    try:
        sh("docker", "run", "-d", "--rm", "--name", name, "--network", net, "--memory", "3g",
           "--network-alias", "hl7_validator_service", VALIDATOR)
        for _ in range(120):
            if "Responding at" in (lambda r: r.stdout + r.stderr)(
                    subprocess.run(["docker", "logs", name], text=True, capture_output=True)):
                break
            time.sleep(1)
        else:
            raise SystemExit("the Inferno validator service did not start")
        yield net
    finally:
        with (OUT / "inferno-validator.log").open("w") as f:
            subprocess.run(["docker", "logs", name], stdout=f, stderr=f)
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)
        subprocess.run(["docker", "network", "rm", net], capture_output=True)


def run_api(net: str, url: str, patient: str) -> list[dict]:
    auth = json.dumps({"auth_type": "public", "access_token": ""})
    cmd = f"mkdir -p data && bundle exec inferno migrate >&2 && bundle exec inferno execute --suite {SUITE} --short-ids \"$SHORT\" " \
          "--inputs \"url:$URL\" \"patient_ids:$PATIENT\" \"smart_auth_info:$AUTH\" --outputter json"
    r = subprocess.run(
        ["docker", "run", "--rm", "--network", net, "-e", "ASYNC_JOBS=false", "-e", f"URL={url}",
         "-e", f"PATIENT={patient}", "-e", f"AUTH={auth}", "-e", f"SHORT={API}",
         IMAGE, "sh", "-c", cmd], text=True, capture_output=True)
    (OUT / f"inferno-api.log").write_text(r.stdout + "\n--- stderr\n" + r.stderr)
    start = r.stdout.find("[\n")
    if start < 0:
        raise SystemExit(f"Inferno gave no result; see {OUT / f'inferno-api.log'}")
    rows = json.loads(r.stdout[start:])
    return rows


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--url", help="FHIR base URL as seen from this host (default: start the host server)")
    args = ap.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)
    image()
    server = contextlib.nullcontext(args.url) if args.url else hostserver.serve(OUT / "inferno-server.log", port=18081)
    with validator() as net, server as base:
        patient = ",".join(hostserver.get(f"{base}/Patient?identifier={m}")[1]["entry"][0]["resource"]["id"]
                           for m in MRNS)
        inner = base.replace("127.0.0.1", "host.docker.internal").replace("localhost", "host.docker.internal")
        rows = run_api(net, inner, patient)
    results = {g: [r for r in rows if re.search(rf"-{SUITE}_{g}-", r.get("test_id") or "")] for g in GROUPS}
    for g, found_rows in results.items():
        if not found_rows:
            raise SystemExit(f"the kit has no results for the group {g}")

    known = json.loads(KNOWN.read_text())["tests"] if KNOWN.exists() else {}
    count: dict[str, int] = {}
    unexpected, seen = [], set()
    for g, rows in results.items():
        for r in rows:
            tid = r.get("test_id")
            if not tid:
                continue
            tid = tid.rsplit("-", 1)[-1]
            opt = " (optional)" if r.get("optional") else ""
            count[r["result"] + opt] = count.get(r["result"] + opt, 0) + 1
            if r["result"] == "pass":
                continue
            seen.add(tid)
            tag = "known" if tid in known else ("     " if opt else "NEW  ")
            if not opt and tid not in known:
                unexpected.append(tid)
            print(f"{r['result']:6}{opt:11} {tag} {g}: {tid}\n        {(r.get('result_message') or '').strip()[:400]}")
    gone = sorted(set(known) - seen)
    for tid in gone:
        print(f"listed as a known gap but it no longer occurs: {tid}")
    print(f"Inferno US Core Test Kit {TAG}, {SUITE}, {len(GROUPS)} groups: "
          + ", ".join(f"{v} {k}" for k, v in sorted(count.items()))
          + f"; {len(unexpected)} not in the known list")
    return 1 if unexpected or gone else 0


if __name__ == "__main__":
    sys.exit(main())
