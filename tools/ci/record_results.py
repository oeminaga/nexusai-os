#!/usr/bin/env python3
"""CI evidence recorder / merger / query (C-EVIDENCE).

CI gap plan Task 4 (2026-09-29).  The production-readiness gate passed on
string markers and on the SBOM generator's own filename (testing-ci-release-14,
APPX:testing-ci-release-v01).  Every CI job now writes a part describing what
it EXECUTED; parts merge into dist/evidence/ci-results.json, which the gate
queries.  Controls: IEC 62304 §5.6.7/§5.7.5 (test records), SOC2 CC7.1.
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import sys

SCHEMA = "nexusai-ci-evidence/1"
TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)\b")
RUNNING = re.compile(r"^\s*Running .*?\(.*?([A-Za-z0-9_]+)-[0-9a-f]{8,}\)\s*$")


def parse_libtest(text: str) -> list[dict]:
    crate = "unknown"
    tests = []
    for line in text.splitlines():
        m = RUNNING.match(line)
        if m:
            crate = m.group(1)
            continue
        m = TEST_LINE.match(line)
        if m:
            tests.append({"name": f"{crate}::{m.group(1)}", "status": m.group(2).lower()})
    return tests


def _counts(tests: list[dict]) -> dict:
    return {
        "passed": sum(t["status"] == "ok" for t in tests),
        "failed": sum(t["status"] == "failed" for t in tests),
        "ignored": sum(t["status"] == "ignored" for t in tests),
    }


def make_part(suite: str, status: str, tests: list[dict], log: str) -> dict:
    if status not in ("pass", "fail"):
        raise ValueError(f"bad status {status!r}")
    return {
        "schema": SCHEMA,
        "suites": [{"name": suite, "status": status, "counts": _counts(tests), "log": log}],
        "tests": tests,
    }


def libtest_part(suite: str, text: str, exit_code: int, log: str) -> dict:
    tests = parse_libtest(text)
    counts = _counts(tests)
    ok = exit_code == 0 and counts["failed"] == 0 and counts["passed"] > 0
    return make_part(suite, "pass" if ok else "fail", tests, log)


def merge(parts: list[dict], commit: str) -> dict:
    suites, tests, seen = [], [], set()
    for part in parts:
        if part.get("schema") != SCHEMA:
            raise ValueError(f"unexpected schema {part.get('schema')!r}")
        for suite in part["suites"]:
            if suite["name"] in seen:
                raise ValueError(f"duplicate suite {suite['name']}")
            seen.add(suite["name"])
            suites.append(suite)
        tests.extend(part["tests"])
    return {
        "schema": SCHEMA,
        "commit": commit,
        "generated_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "suites": suites,
        "tests": tests,
    }


def query_suite(evidence: dict, name: str) -> bool:
    return any(s["name"] == name and s["status"] == "pass" for s in evidence.get("suites", []))


def query_test(evidence: dict, substr: str) -> bool:
    matches = [t for t in evidence.get("tests", []) if substr in t["name"]]
    return bool(matches) and any(t["status"] == "ok" for t in matches) and not any(
        t["status"] == "failed" for t in matches
    )


def _write(path: str, doc: dict) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    lt = sub.add_parser("libtest")
    mk = sub.add_parser("make")
    for p in (lt, mk):
        p.add_argument("--suite", required=True)
        p.add_argument("--log", required=True)
        p.add_argument("--exit-code", type=int, required=True)
        p.add_argument("--out", required=True)
    mg = sub.add_parser("merge")
    mg.add_argument("parts", nargs="+")
    mg.add_argument("--commit", required=True)
    mg.add_argument("--out", required=True)
    q = sub.add_parser("query")
    q.add_argument("--evidence", required=True)
    group = q.add_mutually_exclusive_group(required=True)
    group.add_argument("--suite")
    group.add_argument("--test")
    # 2026-10-01 (CI final review I4): evidence only vouches for the commit it
    # names; --commit makes a mismatch exit 3 instead of answering.
    q.add_argument("--commit")
    args = ap.parse_args(argv)

    if args.cmd == "libtest":
        with open(args.log, encoding="utf-8", errors="replace") as fh:
            text = fh.read()
        _write(args.out, libtest_part(args.suite, text, args.exit_code, os.path.basename(args.log)))
        return 0
    if args.cmd == "make":
        status = "pass" if args.exit_code == 0 else "fail"
        _write(args.out, make_part(args.suite, status, [], os.path.basename(args.log)))
        return 0
    if args.cmd == "merge":
        parts = []
        for path in args.parts:
            with open(path, encoding="utf-8") as fh:
                parts.append(json.load(fh))
        _write(args.out, merge(parts, args.commit))
        return 0
    if not os.path.exists(args.evidence):
        return 2
    with open(args.evidence, encoding="utf-8") as fh:
        evidence = json.load(fh)
    if args.commit and evidence.get("commit") != args.commit:
        return 3
    ok = query_suite(evidence, args.suite) if args.suite else query_test(evidence, args.test)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
