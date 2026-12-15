#!/usr/bin/env python3
"""test_inventory.py — execution status of docs/compliance/COMPLIANCE_TEST_PLAN.md derived
from the real test inventory (TRUTH workstream, 2026-09-29).

The plan reported "125/125 PASS" for tests run with `cargo test --lib`
(there is no lib target) and 39 of its 42 named tests did not exist
(testing-ci-release-05). For every UT-/ST- case this tool reports whether
the named test exists, whether its module is compiled by a host test crate,
and whether CI runs that crate, and splices the table between
`<!-- BEGIN GENERATED: test-status -->` / `<!-- END GENERATED: test-status -->`.

--check fails when the block is stale or the plan claims executions
("N/N ✅", `cargo test --lib`, tarpaulin); --emit rewrites the block;
--inventory prints crate / make-target / python-test counts.

Frameworks: IEC 62304 §5.6.7 + §5.7.5 (test records) + §8.1.2,
ISO 13485 §7.3.6.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PLAN_REL = "docs/compliance/COMPLIANCE_TEST_PLAN.md"
BLOCK = "test-status"
CASE_RE = re.compile(r"^#### ((?:UT|ST)-\d{3}): (.+)$", re.M)
EVIDENCE_RE = re.compile(r"^\*\*Evidence:\*\*\s*(.+)$", re.M)
TEST_NAME_RE = re.compile(r"\b(test_[a-z0-9_]+)")
FN_RE = re.compile(r"\bfn\s+(test_[a-z0-9_]+)\s*\(")
TEST_ATTR_RE = re.compile(r"#\[test\]")
PATH_ATTR_RE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
CI_TEST_RE = re.compile(r"--test\s+([A-Za-z0-9_]+)")
# `cargo test ... --tests` runs every [[test]] crate (CI's `test` job since the
# CI plan, 2026-09-29); recorded as the wildcard "*" (TRUTH final review I1).
CI_ALL_TESTS_RE = re.compile(r"cargo test\b[^\n]*--tests\b")
MAKE_TEST_TARGET_RE = re.compile(r"^(test-[A-Za-z0-9_.-]+)\s*:(?!=)", re.M)
FORBIDDEN_RE = re.compile(r"\d+/\d+\s*✅|✅\s*\d+/\d+|cargo test --lib|tarpaulin")
# #[path] values are relative to the including file (and, inside inline
# modules, to the module directory); the repo-relative tail is what matters.
ANCHORS = ("src/", "boot/", "tools/", "micropython_port/")


def _read(p: Path) -> str:
    return p.read_text(errors="replace")


def splice(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i, j = text.find(begin), text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def _repo_rel(path_attr: str) -> str | None:
    for anchor in ANCHORS:
        i = path_attr.find(anchor)
        if i >= 0:
            return path_attr[i:]
    return None


def mounted_sources(root: Path) -> set[str]:
    out: set[str] = set()
    for crate in sorted((root / "tests").glob("*.rs")):
        for p in PATH_ATTR_RE.findall(_read(crate)):
            rel = _repo_rel(p)
            if rel:
                out.add(rel)
    return out


def ci_test_crates(root: Path) -> set[str]:
    out: set[str] = set()
    wf = root / ".github" / "workflows"
    if wf.exists():
        for y in sorted(wf.glob("*.yml")):
            text = _read(y)
            out.update(CI_TEST_RE.findall(text))
            if CI_ALL_TESTS_RE.search(text):
                out.add("*")
    return out


def runs_in_ci(crate: str, ci: set[str]) -> bool:
    return "*" in ci or crate in ci


def test_index(root: Path) -> dict[str, list[str]]:
    index: dict[str, list[str]] = {}
    files = sorted((root / "tests").glob("*.rs"))
    if (root / "src").exists():
        files += sorted((root / "src").rglob("*.rs"))
    for f in files:
        rel = f.relative_to(root).as_posix()
        for name in FN_RE.findall(_read(f)):
            index.setdefault(name, []).append(rel)
    return index


def plan_cases(plan_text: str) -> list[tuple[str, str, list[str]]]:
    cases: list[tuple[str, str, list[str]]] = []
    matches = list(CASE_RE.finditer(plan_text))
    for i, m in enumerate(matches):
        end = matches[i + 1].start() if i + 1 < len(matches) else len(plan_text)
        ev = EVIDENCE_RE.search(plan_text[m.end():end])
        names = sorted(set(TEST_NAME_RE.findall(ev.group(1)))) if ev else []
        cases.append((m.group(1), m.group(2).strip(), names))
    return cases


def case_status(names: list[str], index: dict[str, list[str]], mounted: set[str], ci: set[str]) -> tuple[str, str]:
    if not names:
        return "—", "MANUAL — no automated test named"
    for n in names:
        for f in index.get(n, []):
            where = f"`{f}::{n}`"
            if f.startswith("tests/"):
                if runs_in_ci(Path(f).stem, ci):
                    return where, "EXISTS, RUN IN CI — not yet linked as evidence"
                return where, "EXISTS, NOT RUN IN CI"
            if f in mounted:
                return where, "EXISTS, COMPILED BY A HOST TEST CRATE — not yet linked as evidence"
            return where, "EXISTS, NEVER COMPILED (module not mounted by any host test crate)"
    return "—", "NOT IMPLEMENTED — named test does not exist"


def render_status_block(root: Path, plan_text: str) -> str:
    index, mounted, ci = test_index(root), mounted_sources(root), ci_test_crates(root)
    rows: list[str] = []
    counts: dict[str, int] = {}
    for cid, title, names in plan_cases(plan_text):
        where, status = case_status(names, index, mounted, ci)
        counts[status] = counts.get(status, 0) + 1
        named = ", ".join(f"`{n}`" for n in names) or "—"
        rows.append(f"| {cid} | {title} | {named} | {where} | {status} |")
    lines = [
        "Generated by `python3 tools/compliance/test_inventory.py --emit`; do not edit by hand.",
        "",
        "**Execution status: NOT EXECUTED.** No UT/ST case below has an execution record. "
        "A case counts as executed only when a named, existing test runs in CI and its "
        "result is archived as release evidence.",
        "",
        "| Status | Cases |",
        "|---|---:|",
    ]
    lines += [f"| {s} | {counts[s]} |" for s in sorted(counts)]
    lines += ["", "| Case | Title | Named test(s) | Found at | Status |", "|---|---|---|---|---|"]
    lines += rows
    return "\n".join(lines)


def check(root: Path) -> list[str]:
    text = _read(root / PLAN_REL)
    errors: list[str] = []
    spliced = splice(text, BLOCK, render_status_block(root, text))
    if spliced is None:
        errors.append(f"{PLAN_REL}: missing '<!-- BEGIN GENERATED: {BLOCK} -->' markers")
    elif spliced != text:
        errors.append(f"{PLAN_REL}: generated test-status block is stale — run: python3 tools/compliance/test_inventory.py --emit")
    for lineno, line in enumerate(text.splitlines(), 1):
        m = FORBIDDEN_RE.search(line)
        if m:
            errors.append(f"{PLAN_REL}:{lineno}: claims an execution that has no record ({m.group(0)!r})")
    return errors


def emit(root: Path) -> None:
    path = root / PLAN_REL
    text = _read(path)
    spliced = splice(text, BLOCK, render_status_block(root, text))
    if spliced is not None:
        path.write_text(spliced)


def inventory(root: Path) -> str:
    ci = ci_test_crates(root)
    out = ["Host test crates:"]
    for crate in sorted((root / "tests").glob("*.rs")):
        n = len(TEST_ATTR_RE.findall(_read(crate)))
        out.append(f"  {crate.relative_to(root).as_posix()}: {n} #[test] fns in the crate file; CI: {'yes' if runs_in_ci(crate.stem, ci) else 'no'}")
    make = root / "Makefile"
    targets = sorted(set(MAKE_TEST_TARGET_RE.findall(_read(make)))) if make.exists() else []
    out.append(f"Make test targets ({len(targets)}): " + " ".join(targets))
    py = root / "tests" / "python"
    out.append(f"Python test scripts: {len(list(py.glob('test_*.py'))) if py.exists() else 0}")
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true")
    p.add_argument("--emit", action="store_true")
    p.add_argument("--inventory", action="store_true")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    if args.inventory:
        print(inventory(args.root))
        return 0
    if args.emit:
        emit(args.root)
    errors = check(args.root)
    if errors:
        print("Test-plan truth errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    print("OK: docs/compliance/COMPLIANCE_TEST_PLAN.md execution status matches the test inventory.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
