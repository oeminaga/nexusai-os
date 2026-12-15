#!/usr/bin/env python3
"""
Aggregator for the NexusAI internal audit toolkit.

Runs every audit-relevant check the repo can perform locally — Rust
property tests, differential X.509 tests, the production-readiness
gate, the GPT-5 request regression, and the provisioning-tool smoke
suite — collects pass/fail/duration per stage, and emits a single
JSON + Markdown report.

The report is what an external auditor reviews first.  If every stage
passes, the auditor's day-1 effort drops from "find the bugs" to
"verify the proof" — that's the value of running this regularly.

Usage:
    python3 tools/audit_runner.py
    python3 tools/audit_runner.py --output state/audit/report.json --markdown state/audit/report.md
    python3 tools/audit_runner.py --skip differential   # any stage name
    python3 tools/audit_runner.py --only property,production-readiness
    python3 tools/audit_runner.py --regenerate-fixtures # refresh X.509 fixture before running

Exit codes:
    0  every stage passed
    1  one or more stages failed (mechanical or test-level)
    2  invalid invocation
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, asdict, field
from typing import Optional

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_REPORT_DIR = REPO_ROOT / "state" / "audit"

# ─── stage definitions ────────────────────────────────────────────────────────
#
# Each stage has:
#   * `name`        — short identifier (used by --skip / --only)
#   * `desc`        — human-readable description
#   * `runner`      — function returning (success: bool, summary: str,
#                                          details: list[str])
#
# The aggregator never short-circuits on stage failure — every stage runs
# so the operator gets a complete picture of what's broken.


@dataclass
class StageResult:
    name: str
    desc: str
    success: bool
    summary: str
    details: list[str] = field(default_factory=list)
    duration_ms: int = 0
    started_at_utc: str = ""


def _run(cmd: list[str], cwd: Optional[pathlib.Path] = None,
         timeout: int = 600) -> tuple[bool, str, str]:
    """Run `cmd`; return (success, stdout, stderr)."""
    try:
        res = subprocess.run(
            cmd,
            cwd=cwd or REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        return res.returncode == 0, res.stdout, res.stderr
    except subprocess.TimeoutExpired:
        return False, "", f"<timeout after {timeout}s>"
    except FileNotFoundError as e:
        return False, "", f"<command not found: {e.filename}>"


def _cargo_path() -> str:
    """Resolve cargo binary, including the user-install case where it's
    in ~/.cargo/bin but not on the audit-runner's PATH (Makefile sets
    that up; bare invocations of this script may not have it)."""
    if cargo := shutil.which("cargo"):
        return cargo
    user_cargo = pathlib.Path.home() / ".cargo" / "bin" / "cargo"
    if user_cargo.is_file():
        return str(user_cargo)
    return "cargo"


# ── stage runners ────────────────────────────────────────────────────────────


def stage_audit_property() -> tuple[bool, str, list[str]]:
    """Rust audit-property tests: x509_spki random-input fuzz, pin-registry
    invariants, constant-time eq, hostname validation."""
    cargo = _cargo_path()
    ok, out, err = _run([
        cargo, "test", "--target", "aarch64-apple-darwin",
        "--", "audit_tooling_tests",
    ])
    summary = _summarise_cargo_output(out, err)
    details = [out.strip(), err.strip()]
    return ok, summary, details


def stage_audit_differential() -> tuple[bool, str, list[str]]:
    """Differential X.509 tests against the python-cryptography fixture."""
    cargo = _cargo_path()
    fixture = REPO_ROOT / "tests" / "audit" / "x509_fixtures.json"
    if not fixture.exists():
        return (
            False,
            "fixture missing — run `python3 tools/audit_differential.py generate`",
            [f"expected: {fixture}"],
        )
    ok, out, err = _run([
        cargo, "test", "--target", "aarch64-apple-darwin",
        "--", "audit_differential_tests",
    ])
    summary = _summarise_cargo_output(out, err)
    details = [out.strip(), err.strip()]
    return ok, summary, details


def stage_full_test_suite() -> tuple[bool, str, list[str]]:
    """The full host-side cargo test suite — every audit-relevant module
    that compiles on the host target, including pin registries, MRO,
    iter, generators, builtins, etc."""
    cargo = _cargo_path()
    ok, out, err = _run([
        cargo, "test", "--target", "aarch64-apple-darwin",
    ], timeout=900)
    summary = _summarise_cargo_output(out, err)
    details = [out.strip()[-4000:], err.strip()[-2000:]]  # cap noise
    return ok, summary, details


def stage_production_readiness() -> tuple[bool, str, list[str]]:
    """Project's own production-readiness gate.

    Distinguishes two outcomes the gate's own exit code conflates:
      * **Mechanical FAILs** — code-level issues we can fix.  Failing
        here makes the audit run fail.
      * **Release blockers** — operator-action items (external TLS
        audit, per-device cert/key, SSH host key, FDE seed strategy).
        These are tracked separately; the audit run reports them as a
        warning in the summary but does NOT fail on them, because the
        codebase itself is audit-ready independent of operator
        deployment state.
    """
    script = REPO_ROOT / "scripts" / "production-readiness-checks.sh"
    if not script.is_file():
        return False, "script missing", [str(script)]
    # The script's --allow-blockers flag returns success when only
    # release blockers are present; that's exactly the audit semantic
    # we want.  Mechanical failures still produce non-zero exit.
    ok, out, err = _run(["bash", str(script), "--run-build", "--allow-blockers"])
    status_line = ""
    for ln in out.splitlines():
        if ln.startswith("STATUS:"):
            status_line = ln.strip()
            break
    passed = _grep_count(out, r"^Passed:\s*(\d+)")
    failed = _grep_count(out, r"^Failures:\s*(\d+)")
    blockers = _grep_count(out, r"^Release blockers:\s*(\d+)")
    if blockers > 0:
        summary = (
            f"audit-clean (passed={passed}, failed={failed}); "
            f"{blockers} operator-action blocker(s) pending — "
            f"see docs/security/PRODUCTION_GATE_CHECKLIST.md"
        )
    else:
        summary = (
            f"{status_line or 'PASS'} "
            f"(passed={passed}, failed={failed}, blockers=0)"
        )
    audit_ok = ok and failed == 0
    details = [out.strip(), err.strip()]
    return audit_ok, summary, details


def stage_gpt5_request_regression() -> tuple[bool, str, list[str]]:
    """Check the Azure GPT-5 request construction matches expectations."""
    script = REPO_ROOT / "scripts" / "check-azure-gpt5-request.sh"
    if not script.is_file():
        return False, "script missing", [str(script)]
    ok, out, err = _run(["bash", str(script)])
    summary = (out.strip() or err.strip()).splitlines()[-1] if (out or err) else "no output"
    return ok, summary, [out.strip(), err.strip()]


def stage_provisioning_smoke() -> tuple[bool, str, list[str]]:
    """End-to-end smoke for the per-device provisioning tool — covers the
    operator-facing identity-injection workflow."""
    test = REPO_ROOT / "tests" / "python" / "test_provision_device.py"
    if not test.is_file():
        return False, "smoke-test missing", [str(test)]
    ok, out, err = _run([sys.executable, str(test)])
    last = ""
    combined = (err or "") + "\n" + (out or "")
    for ln in combined.splitlines():
        if ln.startswith("OK") or ln.startswith("FAILED"):
            last = ln.strip()
    return ok, last or ("OK" if ok else "FAILED"), [out.strip(), err.strip()]


def stage_audit_llm_smoke() -> tuple[bool, str, list[str]]:
    """Smoke-test the `audit_run_llm_azure.py` wrapper.

    Covers offline gates (arg validation, pin-file parity with the
    kernel parser, HIPAA-posture gate, branding-identity gate, override
    staging shape).  Live-Azure paths run separately via
    `make audit-run-llm-azure-dry`.
    """
    test = REPO_ROOT / "tests" / "python" / "test_audit_run_llm_azure.py"
    if not test.is_file():
        return False, "test missing", [str(test)]
    ok, out, err = _run([sys.executable, str(test)])
    last = ""
    combined = (err or "") + "\n" + (out or "")
    for ln in combined.splitlines():
        if ln.startswith("OK") or ln.startswith("FAILED"):
            last = ln.strip()
    return ok, last or ("OK" if ok else "FAILED"), [out.strip(), err.strip()]


def stage_no_default_features_build() -> tuple[bool, str, list[str]]:
    """Build the kernel without `micropython` so the fallback Python
    interpreter gets compiled too — defends against `#[cfg(not(feature
    = "micropython"))]` bitrot, which would otherwise survive every
    default-feature CI run."""
    cargo = _cargo_path()
    ok, out, err = _run([
        cargo, "check", "--no-default-features",
        "--features", "video-vpu,npu-rk3588,npu-rk3588s",
    ], timeout=600)
    summary = "clean" if ok else "build failed"
    return ok, summary, [out.strip(), err.strip()]


# ── output formatters ────────────────────────────────────────────────────────


def _summarise_cargo_output(stdout: str, stderr: str) -> str:
    """Pull the `test result: ok. N passed; M failed; ...` line."""
    for ln in (stdout + "\n" + stderr).splitlines():
        if "test result:" in ln:
            return ln.strip()
    return "no test-result line found"


def _grep_count(text: str, pattern: str) -> int:
    m = re.search(pattern, text, flags=re.MULTILINE)
    return int(m.group(1)) if m else 0


def write_markdown_report(out: pathlib.Path, results: list[StageResult],
                          overall_ok: bool) -> None:
    out.parent.mkdir(parents=True, exist_ok=True)
    lines: list[str] = []
    status = "PASS" if overall_ok else "FAIL"
    lines.append(f"# NexusAI Audit Report — {status}")
    lines.append("")
    lines.append(f"- Generated: {_dt.datetime.now(_dt.timezone.utc).isoformat()}")
    lines.append(f"- Host: {platform.platform()}")
    lines.append(f"- Stages run: {len(results)}")
    lines.append(f"- Stages passing: {sum(1 for r in results if r.success)}")
    lines.append(f"- Total duration: "
                 f"{sum(r.duration_ms for r in results) / 1000:.1f}s")
    lines.append("")
    lines.append("## Stage results")
    lines.append("")
    lines.append("| Stage | Status | Duration | Summary |")
    lines.append("|-------|--------|---------:|---------|")
    for r in results:
        st = "✅ pass" if r.success else "❌ fail"
        dur = f"{r.duration_ms / 1000:.1f}s"
        summary = r.summary.replace("|", "\\|")
        lines.append(f"| `{r.name}` | {st} | {dur} | {summary} |")
    lines.append("")
    if not overall_ok:
        lines.append("## Failure details")
        for r in results:
            if r.success:
                continue
            lines.append("")
            lines.append(f"### `{r.name}` — {r.desc}")
            lines.append("")
            lines.append("```")
            for d in r.details:
                if d:
                    lines.append(d)
            lines.append("```")
    out.write_text("\n".join(lines) + "\n")


# ── CLI ──────────────────────────────────────────────────────────────────────


STAGES = [
    ("property",            "Rust audit-property tests",
     "audit-property fuzz + invariant tests",       stage_audit_property),
    ("differential",        "Differential X.509 vs python-cryptography",
     "x509_spki agrees with reference",             stage_audit_differential),
    ("full-tests",          "Full cargo test-host suite",
     "every host-runnable test in the repo",        stage_full_test_suite),
    ("production-readiness", "Production-readiness gate",
     "scripts/production-readiness-checks.sh",      stage_production_readiness),
    ("gpt5-regression",     "Azure GPT-5 request shape",
     "scripts/check-azure-gpt5-request.sh",         stage_gpt5_request_regression),
    ("provisioning",        "Per-device provisioning smoke",
     "tests/python/test_provision_device.py",       stage_provisioning_smoke),
    ("audit-llm",           "audit-run-llm-azure wrapper smoke",
     "tests/python/test_audit_run_llm_azure.py",    stage_audit_llm_smoke),
    ("no-default-build",    "Built-in interpreter feature config",
     "cargo check --no-default-features",           stage_no_default_features_build),
]


def main(argv: Optional[list[str]] = None) -> int:
    p = argparse.ArgumentParser(
        prog="audit_runner.py",
        description="Aggregate every local audit-relevant check into one report.",
    )
    p.add_argument("--output", type=pathlib.Path,
                   default=DEFAULT_REPORT_DIR / "audit-report.json",
                   help="JSON report path")
    p.add_argument("--markdown", type=pathlib.Path,
                   default=DEFAULT_REPORT_DIR / "audit-report.md",
                   help="Markdown report path")
    p.add_argument("--skip", default="",
                   help="comma-separated stage names to skip")
    p.add_argument("--only", default="",
                   help="comma-separated stage names to run exclusively")
    p.add_argument("--regenerate-fixtures", action="store_true",
                   help="run audit_differential.py generate before the audit")
    p.add_argument("--quiet", action="store_true",
                   help="don't echo per-stage summaries to stdout")
    args = p.parse_args(argv)

    if args.regenerate_fixtures:
        ok, out, err = _run([
            sys.executable,
            str(REPO_ROOT / "tools" / "audit_differential.py"),
            "generate",
        ])
        if not ok:
            print("audit_runner: failed to regenerate fixtures", file=sys.stderr)
            print(err, file=sys.stderr)
            return 2

    skip = set(s.strip() for s in args.skip.split(",") if s.strip())
    only = set(s.strip() for s in args.only.split(",") if s.strip())
    if only and skip:
        print("audit_runner: --skip and --only are mutually exclusive",
              file=sys.stderr)
        return 2

    results: list[StageResult] = []
    overall_ok = True
    for name, desc, _hint, runner in STAGES:
        if name in skip:
            continue
        if only and name not in only:
            continue
        if not args.quiet:
            print(f"\n[audit] running stage: {name} — {desc}")
        started = _dt.datetime.now(_dt.timezone.utc).isoformat()
        t0 = time.monotonic()
        try:
            ok, summary, details = runner()
        except Exception as e:
            ok, summary, details = False, f"crashed: {type(e).__name__}: {e}", []
        dur_ms = int((time.monotonic() - t0) * 1000)
        results.append(StageResult(
            name=name, desc=desc, success=ok, summary=summary,
            details=details, duration_ms=dur_ms, started_at_utc=started,
        ))
        if not ok:
            overall_ok = False
        if not args.quiet:
            mark = "PASS" if ok else "FAIL"
            print(f"[audit] {mark} {name} ({dur_ms / 1000:.1f}s) — {summary}")

    # Persist machine-readable + human-readable reports.
    args.output.parent.mkdir(parents=True, exist_ok=True)
    summary_blob = {
        "overall": "pass" if overall_ok else "fail",
        "generated_at_utc": _dt.datetime.now(_dt.timezone.utc).isoformat(),
        "host": platform.platform(),
        "stages": [asdict(r) for r in results],
    }
    args.output.write_text(json.dumps(summary_blob, indent=2, sort_keys=True) + "\n")
    write_markdown_report(args.markdown, results, overall_ok)

    if not args.quiet:
        print()
        print(f"audit-runner: report written to "
              f"{args.markdown.relative_to(REPO_ROOT) if args.markdown.is_relative_to(REPO_ROOT) else args.markdown}")
        print(f"              json:           "
              f"{args.output.relative_to(REPO_ROOT) if args.output.is_relative_to(REPO_ROOT) else args.output}")
        print(f"              overall result: "
              f"{'PASS' if overall_ok else 'FAIL'}")

    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
