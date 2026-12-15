#!/usr/bin/env python3
"""Workflow policy lint for .github/workflows/*.yml and .github/actions/*/action.yml.

CI gap plan Task 1 (docs/superpowers/plans/2026-09-29-gap-ci-truth.md).
Controls: SOC2 CC8.1 (controlled build toolchain), IEC 62304 §5.1.10 / §8.1.2
(tools used to build the software are identified and under configuration
control), ISO 27001 A.8.25.
Finding testing-ci-release-v01 (2026-09-29): every workflow installed
`dtolnay/rust-toolchain@stable`/`@nightly`, so CI verdicts, coverage and the
signed release binary came from whatever compiler was current that day while
developers used rust-toolchain.toml's 1.95.0.
"""
from __future__ import annotations

import glob
import os
import sys

import yaml

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
FLOATING = "dtolnay/rust-toolchain"
PINNED_ACTION = "./.github/actions/rust-pinned"


def _jobs(doc: dict) -> dict:
    return (doc or {}).get("jobs") or {}


def _steps(job: dict) -> list:
    return (job or {}).get("steps") or []


def check_no_floating_toolchain(doc: dict, name: str) -> list[str]:
    errs = []
    steps_by_owner = [(job_id, _steps(job)) for job_id, job in _jobs(doc).items()]
    runs = (doc or {}).get("runs") or {}
    steps_by_owner.append(("<composite>", runs.get("steps") or []))
    for owner, steps in steps_by_owner:
        for step in steps:
            uses = step.get("uses", "") or ""
            if uses.startswith(FLOATING):
                errs.append(f"{name}:{owner}: floating toolchain action {uses!r}; use {PINNED_ACTION}")
    return errs


def check_cargo_jobs_use_pinned(doc: dict, name: str) -> list[str]:
    errs = []
    for job_id, job in _jobs(doc).items():
        pinned_seen = False
        for step in _steps(job):
            if (step.get("uses", "") or "") == PINNED_ACTION:
                pinned_seen = True
            run = step.get("run", "") or ""
            if ("cargo " in run or "rustup " in run) and not pinned_seen:
                errs.append(f"{name}:{job_id}: step runs cargo before {PINNED_ACTION}")
                break
    return errs


import re

SHA_REF = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$")
# Reusable workflows that MUST be referenced by tag: the SLSA generator
# verifies its own ref is a release tag (slsa-github-generator README,
# "Referencing SLSA builders and generators"); osv-scanner publishes its
# reusable workflow by tag.  Everything else is SHA-pinned (2026-09-29,
# testing-ci-release-20).
TAG_ALLOWED = (
    "slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml@",
    "google/osv-scanner-action/.github/workflows/osv-scanner-reusable.yml@",
)
ARM_RUNNER = "ubuntu-24.04-arm"


def _all_uses(doc: dict):
    for job_id, job in _jobs(doc).items():
        if job.get("uses"):
            yield job_id, job["uses"]
        for step in _steps(job):
            if step.get("uses"):
                yield job_id, step["uses"]
    for step in ((doc or {}).get("runs") or {}).get("steps") or []:
        if step.get("uses"):
            yield "<composite>", step["uses"]


def check_actions_sha_pinned(doc: dict, name: str) -> list[str]:
    errs = []
    for owner, uses in _all_uses(doc):
        uses = uses.split("#")[0].strip()
        if uses.startswith("./") or uses.startswith(TAG_ALLOWED) or SHA_REF.match(uses):
            continue
        errs.append(f"{name}:{owner}: action not pinned to a commit SHA: {uses!r}")
    return errs


def check_host_tests_on_arm(doc: dict, name: str) -> list[str]:
    # The kernel bin is compiled for the host by every integration test and
    # src/arch/aarch64.rs has unconditional aarch64 asm! (2026-09-29).
    errs = []
    for job_id, job in _jobs(doc).items():
        runs = " ".join((s.get("run") or "") for s in _steps(job))
        if "cargo test" in runs or "cargo llvm-cov" in runs:
            runner = job.get("runs-on")
            runners = runner if isinstance(runner, list) else [runner]
            if ARM_RUNNER not in runners:
                errs.append(f"{name}:{job_id}: host tests must run on {ARM_RUNNER}, not {runner!r}")
    return errs


def check_checkout_permissions(doc: dict, name: str) -> list[str]:
    errs = []
    for job_id, job in _jobs(doc).items():
        perms = job.get("permissions")
        uses_checkout = any((s.get("uses") or "").startswith("actions/checkout@") for s in _steps(job))
        if isinstance(perms, dict) and uses_checkout and "contents" not in perms:
            errs.append(f"{name}:{job_id}: job permissions omit contents: read; checkout of a private repo fails")
    return errs


def check_no_disabled_jobs(doc: dict, name: str) -> list[str]:
    return [
        f"{name}:{job_id}: job disabled with `if: false` (placeholder); delete it or implement it"
        for job_id, job in _jobs(doc).items()
        if job.get("if") is False or str(job.get("if")).strip() == "false"
    ]


def check_event_guards_reachable(doc: dict, name: str) -> list[str]:
    on = (doc or {}).get("on", (doc or {}).get(True)) or {}
    events = set(on) if isinstance(on, (dict, list)) else {on}
    errs = []
    for job_id, job in _jobs(doc).items():
        for event in re.findall(r"github\.event_name\s*==\s*'([a-z_]+)'", str(job.get("if") or "")):
            if event not in events:
                errs.append(f"{name}:{job_id}: guarded on {event!r} but the workflow never triggers on it")
    return errs


CHECKS = [check_no_floating_toolchain, check_cargo_jobs_use_pinned, check_actions_sha_pinned, check_host_tests_on_arm, check_checkout_permissions, check_no_disabled_jobs, check_event_guards_reachable]


def policy_files(root: str = REPO_ROOT) -> list[str]:
    files = sorted(glob.glob(os.path.join(root, ".github", "workflows", "*.yml")))
    files += sorted(glob.glob(os.path.join(root, ".github", "actions", "*", "action.yml")))
    return files


def check_file(path: str, root: str = REPO_ROOT) -> list[str]:
    with open(path, encoding="utf-8") as fh:
        doc = yaml.safe_load(fh)
    name = os.path.relpath(path, root)
    errs: list[str] = []
    for check in CHECKS:
        errs.extend(check(doc, name))
    return errs


def main(argv: list[str]) -> int:
    files = policy_files()
    errs: list[str] = []
    for path in files:
        errs.extend(check_file(path))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print(f"workflow policy: OK ({len(files)} files)")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
