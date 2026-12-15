#!/usr/bin/env python3
"""Honest coverage gate (CI gap plan Task 13, 2026-09-29).

testing-ci-release-04: the old gate applied one `totals.lines.percent >= 70`
to the kernel_unit_tests binary.  llvm-cov totals include the test crates
themselves (tests/*.rs is ~100 % covered by construction) and only the part
of src/ that some test #[path]-mounts is instrumented at all (22.7 % of src
lines on 2026-09-29), so "70 %" meant roughly 16 % of the kernel.  This gate
(1) computes line coverage over src/ files only, (2) reports and ratchets the
fraction of src/ code lines that any test instruments ("reachable"), and
(3) enforces per-file floors — UCF SDLC-006's crypto.rs floor (measured 76 %, target 80 %).
2026-10-01 (CI final review I2/I3): the ratchet is on the SET of instrumented
src files (a percentage of all src/ failed whenever untested code was added),
and with --lcov per-line data the lines of #[cfg(test)] items inside src/
are excluded — revived inline test modules are ~100 % covered and inflated
the per-file floors.
Controls: IEC 62304 §5.5.5 / §5.6.2, SOC2 CC7.1, UCF SDLC-006.
"""
from __future__ import annotations

import argparse
import json
import os
import posixpath
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def code_lines(path: str) -> int:
    n = 0
    with open(path, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            s = line.strip()
            if s and not s.startswith("//"):
                n += 1
    return n


def src_rs_files(root: str) -> list[str]:
    out = []
    for dirpath, _dirs, files in os.walk(os.path.join(root, "src")):
        for name in files:
            if name.endswith(".rs"):
                out.append(os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/"))
    return sorted(out)


def normalise(filename: str, root: str, known: set[str]) -> str | None:
    # Fold `tests/../src/…` (the path a test crate mounted the file under).
    f = filename.replace("\\", "/")
    f = posixpath.normpath(f) if f else f
    root_n = os.path.abspath(root).replace("\\", "/").rstrip("/") + "/"
    if f.startswith(root_n):
        rel = f[len(root_n):]
    elif not f.startswith("/"):
        rel = f
    else:
        idx = f.rfind("/src/")
        rel = f[idx + 1:] if idx >= 0 else ""
    return rel if rel in known else None


def _strip_literals(line: str) -> str:
    """Drop string/char literals and // comments so braces inside them don't count."""
    out, i, n = [], 0, len(line)
    while i < n:
        c = line[i]
        if c == "/" and line.startswith("//", i):
            break
        if c == '"':
            i += 1
            while i < n and line[i] != '"':
                i += 2 if line[i] == "\\" else 1
            i += 1
            continue
        if c == "'" and i + 2 < n and (line[i + 2] == "'" or line[i + 1] == "\\"):
            j = line.find("'", i + 2 if line[i + 1] != "\\" else i + 3)
            i = j + 1 if j > 0 else n
            continue
        out.append(c)
        i += 1
    return "".join(out)


def test_item_lines(src_lines: list[str]) -> set[int]:
    """1-based line numbers of items gated by #[cfg(test)] (attribute through
    the item's closing brace or semicolon)."""
    out: set[int] = set()
    i, n = 0, len(src_lines)
    while i < n:
        if src_lines[i].strip() != "#[cfg(test)]":
            i += 1
            continue
        start = i
        i += 1
        while i < n and src_lines[i].strip().startswith("#["):
            i += 1
        depth, opened = 0, False
        while i < n:
            s = _strip_literals(src_lines[i])
            for ch in s:
                if ch == "{":
                    depth += 1
                    opened = True
                elif ch == "}":
                    depth -= 1
            if (opened and depth <= 0) or (not opened and s.rstrip().endswith(";")):
                break
            i += 1
        out.update(range(start + 1, min(i, n - 1) + 2))
        i += 1
    return out


def load_lcov(path: str, root: str, known: set[str]) -> dict[str, tuple[int, int]]:
    """Per-file (instrumented, covered) lines from an LCOV export, union over
    the per-test-binary records, minus #[cfg(test)] item lines."""
    hits: dict[str, dict[int, int]] = {}
    rel = None
    with open(path, encoding="utf-8", errors="replace") as fh:
        for raw in fh:
            line = raw.strip()
            if line.startswith("SF:"):
                rel = normalise(line[3:], root, known)
            elif line.startswith("DA:") and rel is not None:
                num, cnt = line[3:].split(",")[:2]
                d = hits.setdefault(rel, {})
                d[int(num)] = max(d.get(int(num), 0), int(cnt))
            elif line == "end_of_record":
                rel = None
    out: dict[str, tuple[int, int]] = {}
    for rel, d in hits.items():
        with open(os.path.join(root, rel), encoding="utf-8", errors="replace") as fh:
            excluded = test_item_lines(fh.read().split("\n"))
        keep = {k: v for k, v in d.items() if k not in excluded}
        if keep:
            out[rel] = (len(keep), sum(1 for v in keep.values() if v > 0))
    return out


def load_cov(path: str, root: str, known: set[str]) -> dict[str, tuple[int, int]]:
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    out: dict[str, tuple[int, int]] = {}
    for f in data["data"][0]["files"]:
        rel = normalise(f["filename"], root, known)
        if rel is None:
            continue
        lines = f["summary"]["lines"]
        cur = (int(lines["count"]), int(lines["covered"]))
        if rel not in out or cur[0] > out[rel][0]:
            out[rel] = cur
    return out


def evaluate(cov, all_src, root, thresholds, baseline) -> tuple[bool, list[str]]:
    lines: list[str] = []
    ok = True
    count = sum(c for c, _ in cov.values())
    covered = sum(v for _, v in cov.values())
    instrumented = 100.0 * covered / count if count else 0.0
    total_code = sum(code_lines(os.path.join(root, f)) for f in all_src)
    reach_code = sum(code_lines(os.path.join(root, f)) for f in cov)
    reachable = 100.0 * reach_code / total_code if total_code else 0.0
    lines.append(f"coverage: {len(cov)}/{len(all_src)} src files instrumented = {reachable:.1f}% of src code lines")
    lines.append(f"coverage: line coverage over instrumented src = {instrumented:.1f}% ({covered}/{count})")
    lines.append(f"coverage: effective whole-src line coverage ~ {instrumented * reachable / 100.0:.1f}%")
    floor = thresholds["min_instrumented_src_line_pct"]
    if instrumented + 1e-9 < floor:
        ok = False
        lines.append(f"FAIL: instrumented src line coverage {instrumented:.1f}% < {floor}%")
    present = set(all_src)
    for rel in baseline.get("instrumented_src_files", []):
        if rel in present and rel not in cov:
            ok = False
            lines.append(f"FAIL: {rel} is no longer instrumented (a test crate or mount was dropped)")
    for rel, rule in sorted(thresholds.get("per_file", {}).items()):
        c = cov.get(rel)
        pct = 100.0 * c[1] / c[0] if c and c[0] else 0.0
        tag = "enforced" if rule["enforce"] else f"tracked, owner {rule['owner']}"
        if pct + 1e-9 >= rule["min_line_pct"]:
            lines.append(f"ok: {rel} {pct:.1f}% >= {rule['min_line_pct']}% [{tag}]")
        elif rule["enforce"]:
            ok = False
            lines.append(f"FAIL: {rel} {pct:.1f}% < {rule['min_line_pct']}% [{tag}]")
        else:
            lines.append(f"WARN: {rel} {pct:.1f}% < {rule['min_line_pct']}% [{tag}]")
    return ok, lines


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--json", required=True)
    ap.add_argument("--lcov", help="LCOV export of the same run: per-line data, #[cfg(test)] items excluded")
    ap.add_argument("--root", default=REPO_ROOT)
    ap.add_argument("--thresholds", default=os.path.join(REPO_ROOT, "tools/ci/coverage_thresholds.json"))
    ap.add_argument("--baseline", default=os.path.join(REPO_ROOT, "tools/ci/coverage_baseline.json"))
    ap.add_argument("--write-baseline", action="store_true")
    ap.add_argument("--allow-decrease", action="store_true")
    args = ap.parse_args(argv)
    with open(args.thresholds, encoding="utf-8") as fh:
        thresholds = json.load(fh)
    with open(args.baseline, encoding="utf-8") as fh:
        baseline = json.load(fh)
    all_src = src_rs_files(args.root)
    cov = load_lcov(args.lcov, args.root, set(all_src)) if args.lcov else load_cov(args.json, args.root, set(all_src))
    ok, lines = evaluate(cov, all_src, args.root, thresholds, baseline)
    print("\n".join(lines))
    if args.write_baseline:
        present = set(all_src)
        dropped = sorted(f for f in baseline.get("instrumented_src_files", []) if f in present and f not in cov)
        if dropped and not args.allow_decrease:
            print("refusing to drop instrumented files without --allow-decrease: " + ", ".join(dropped))
            return 1
        baseline = {"instrumented_src_files": sorted(cov)}
        with open(args.baseline, "w", encoding="utf-8") as fh:
            json.dump(baseline, fh, indent=2, sort_keys=True)
            fh.write("\n")
        print(f"baseline written: {len(cov)} instrumented src files")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
