#!/usr/bin/env python3
"""
Audit-ready wrapper for `make run-llm-azure`.

Sits in front of the regular `run-llm-azure` Make target and does the
work an external auditor would otherwise list as findings on day 1:

  1. Verify HIPAA posture is consistent.  HIPAA mode is ON by default;
     the LLM-remote path refuses to ship prompts off-device unless
     `validate_hipaa()` passes (`baa_signed=true`, encryption-at-rest,
     audit-logging on, etc).  We confirm BAA is signed (or refuse to
     launch in production mode), or — for dev runs with `--dev` — we
     stage a `hipaa-mode-off` directive into the boot image so the
     kernel runs without the gate.

  2. Verify Azure CLI login + reachable account.  Surface clean
     errors instead of letting `az` half-fail mid-stage.

  3. Resolve the Azure host, fetch the live leaf certificate over a
     real TLS handshake, and compute its SHA-256.  This is the value
     the kernel's `server_pin::SERVER_PIN_REGISTRY` must hold for the
     handshake to pass in strict mode.

  4. Stage the pin into `etc/agentic/server-pins.conf` of the boot
     image — the kernel reads this file at boot and pre-populates the
     registry, so the very first outbound TLS call already has the
     correct pin.

  5. Verify the per-device branding identity is in place (TLS cert,
     TLS key, SSH host key, FDE seed) — the same blockers the
     production-readiness gate enforces.  Refuses to launch in
     `--mode production` if any are missing; `--mode dev` overrides
     and prints a banner.

  6. Hand off to `make run-llm-azure` (or `--dry-run` for CI).

  7. Emit a JSON + Markdown audit report at
     `state/audit/llm-azure-prelaunch.{json,md}`.

Usage:
    # Production launch (default mode):
    python3 tools/audit_run_llm_azure.py \
        --account my-azure-openai-account \
        --resource-group my-rg \
        --deployment gpt-4o-mini

    # Developer run (relaxes HIPAA + identity checks):
    python3 tools/audit_run_llm_azure.py --mode dev \
        --account ... --deployment gpt-4o-mini

    # Resolve the pin only, don't launch:
    python3 tools/audit_run_llm_azure.py pin-only \
        --account ... --resource-group ...

    # Dry-run for CI: do everything except actually start QEMU.
    python3 tools/audit_run_llm_azure.py --dry-run --account ...

Exit codes:
    0  — all gates green; QEMU launched (or dry-run completed)
    1  — pre-flight failure (gate refused; nothing launched)
    2  — bad CLI invocation
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import pathlib
import re
import shutil
import socket
import ssl
import subprocess
import sys
from dataclasses import dataclass, asdict, field
from typing import Optional

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_REPORT_DIR = REPO_ROOT / "state" / "audit"
BOOT_ROOT = REPO_ROOT / ".state" / "run-llm-boot-root"
PIN_FILE_REL = "etc/agentic/server-pins.conf"
HIPAA_MODE_FILE_REL = "etc/agentic/hipaa-mode-override"

# Azure-side defaults — match the Makefile's variables one-for-one so the
# wrapper and the bare `make run-llm-azure` produce identical config.
AZURE_HOST_SUFFIX_DEFAULT = "openai.azure.com"
AZURE_API_VERSION_DEFAULT = "2024-12-01-preview"
AZURE_DEPLOYMENT_DEFAULT = "gpt-4o-mini"

DEFAULT_DEV_HIPAA_MODE = "off"  # only used when --mode=dev


# ─── data classes ────────────────────────────────────────────────────────────


@dataclass
class GateResult:
    name: str
    success: bool
    detail: str
    blocker: bool = True  # if False, only a warning


@dataclass
class PrelaunchReport:
    mode: str  # "production" | "dev"
    account: str
    deployment: str
    api_version: str
    host: str
    pin_sha256: Optional[str]
    gates: list[GateResult] = field(default_factory=list)
    started_at_utc: str = ""
    completed_at_utc: str = ""

    def overall_ok(self) -> bool:
        return all(g.success or not g.blocker for g in self.gates)


# ─── infrastructure helpers ──────────────────────────────────────────────────


def _run(cmd: list[str], *, env: Optional[dict] = None,
         timeout: int = 60) -> tuple[bool, str, str]:
    try:
        res = subprocess.run(cmd, capture_output=True, text=True,
                             timeout=timeout, env=env, cwd=REPO_ROOT)
        return res.returncode == 0, res.stdout, res.stderr
    except subprocess.TimeoutExpired:
        return False, "", f"<timeout after {timeout}s>"
    except FileNotFoundError as e:
        return False, "", f"<command not found: {e.filename}>"


def say(prefix: str, msg: str) -> None:
    print(f"[audit-llm] {prefix}: {msg}")


# ─── gate implementations ────────────────────────────────────────────────────


def gate_az_cli_present() -> GateResult:
    """`az` CLI must be installed; the credential fetch needs it."""
    if shutil.which("az"):
        return GateResult("az-cli-present", True, "azure CLI on PATH")
    return GateResult(
        "az-cli-present",
        False,
        "azure CLI ('az') not found on PATH; install via "
        "`brew install azure-cli` or `apt install azure-cli`.",
    )


def gate_az_logged_in() -> GateResult:
    """`az account show` must succeed — the operator has a usable token."""
    ok, out, err = _run(["az", "account", "show", "-o", "json"], timeout=20)
    if ok:
        try:
            acct = json.loads(out)
            return GateResult(
                "az-logged-in", True,
                f"logged in as '{acct.get('user', {}).get('name', '?')}' "
                f"(tenant {acct.get('tenantId', '?')[:8]}…)",
            )
        except json.JSONDecodeError:
            return GateResult("az-logged-in", True, "logged in (account info opaque)")
    return GateResult(
        "az-logged-in",
        False,
        "az not logged in; run `az login` and retry.",
    )


def gate_branding_identity(mode: str) -> GateResult:
    """Production mode requires per-device cert/key/SSH host/seed.

    These are the four blockers `production-readiness-checks.sh` tracks.
    Re-checking here so we fail fast at launch time rather than after the
    image build (which would otherwise log a fallback identity).
    """
    branding = (REPO_ROOT / "branding.yaml").read_text()
    fields = ("tls_cert_pem", "tls_key_pem", "ssh_host_key", "fs_key_seed_path")
    missing: list[str] = []
    for f in fields:
        m = re.search(rf'^{re.escape(f)}\s*:\s*"([^"]*)"', branding,
                      flags=re.MULTILINE)
        if not m or not m.group(1).strip():
            missing.append(f)
    if not missing:
        return GateResult("branding-identity", True,
                          "all per-device fields populated")
    msg = (
        f"branding.yaml has empty: {', '.join(missing)}; "
        "run `make provision SERIAL=... HOSTNAME=... CA_CERT=... CA_KEY=...`"
    )
    if mode == "dev":
        return GateResult("branding-identity", True,
                          f"DEV mode — accepting empty: {', '.join(missing)}",
                          blocker=False)
    return GateResult("branding-identity", False, msg)


def gate_hipaa_consistent(mode: str) -> GateResult:
    """HIPAA gate consistency check.

    Default posture: HIPAA mode ON, BAA must be signed.  The LLM-remote
    path refuses to ship prompts off-device unless `validate_hipaa()`
    passes — we surface that here at launch time so the operator
    doesn't see a runtime `hipaa-not-configured` error after boot.

    `--mode dev`: stages a `hipaa-mode-override` file in the boot
    image so the kernel runs with HIPAA off; for benches/CI only.
    """
    branding = (REPO_ROOT / "branding.yaml").read_text()
    # branding.yaml has no explicit hipaa toggles — those live in
    # `security_config::SecurityConfig` defaults (hipaa_mode=true,
    # baa_signed=false).  In production mode we therefore can't tell
    # from branding alone whether BAA is signed; require the operator
    # to pass --baa-signed to attest, or use `--mode dev` to bypass.
    if mode == "dev":
        return GateResult(
            "hipaa-posture",
            True,
            "DEV mode — HIPAA gate will be staged off via "
            "`/etc/agentic/hipaa-mode-override`",
            blocker=False,
        )
    # Production mode: require explicit attestation.  `--baa-signed`
    # is the only way to assert it without running the kernel and
    # using the `hipaa baa-sign` console command — which would happen
    # too late (the LLM call would already have failed).
    if os.environ.get("AUDIT_LLM_BAA_SIGNED") == "1":
        return GateResult(
            "hipaa-posture",
            True,
            "BAA signed (per AUDIT_LLM_BAA_SIGNED=1)",
        )
    return GateResult(
        "hipaa-posture",
        False,
        "production mode requires BAA attestation. Either:\n"
        "    * run with `--baa-signed` (export AUDIT_LLM_BAA_SIGNED=1) once "
        "you have a paper Business Associate Agreement in place, OR\n"
        "    * re-run with `--mode dev` for non-clinical use.",
    )


def fetch_azure_leaf_cert(host: str, port: int = 443,
                          timeout: int = 10) -> tuple[Optional[bytes], str]:
    """Open a real TLS connection to `host`, capture the server's leaf
    cert in DER form.  Used to compute the SHA-256 we'll pin against.

    Note: we deliberately use `ssl._create_unverified_context()` here —
    we are NOT relying on a CA bundle to vouch for the server.  We are
    extracting the cert bytes so we can pin them as the source of
    truth for the kernel.  In the production handshake the kernel
    enforces the pin; this Python pre-flight only resolves the pin
    value.
    """
    ctx = ssl._create_unverified_context()  # nosemgrep: python.lang.security.unverified-ssl-context.unverified-ssl-context -- operator-run audit probe; certificate checks are what it reports on
    try:
        with socket.create_connection((host, port), timeout=timeout) as sock:
            with ctx.wrap_socket(sock, server_hostname=host) as ssock:
                der = ssock.getpeercert(binary_form=True)
        if not der:
            return None, "TLS handshake produced no certificate"
        return der, "ok"
    except (socket.gaierror, socket.timeout, OSError) as e:
        return None, f"TLS connect to {host}:{port} failed: {e!r}"


def gate_azure_pin(host: str) -> tuple[GateResult, Optional[str]]:
    """Resolve the pin: fetch leaf cert, compute SHA-256."""
    der, why = fetch_azure_leaf_cert(host)
    if der is None:
        return GateResult("azure-cert-pin-resolve", False, why), None
    sha = hashlib.sha256(der).hexdigest()
    return (
        GateResult(
            "azure-cert-pin-resolve",
            True,
            f"leaf cert sha256={sha[:16]}…{sha[-8:]} ({len(der)} bytes)",
        ),
        sha,
    )


def gate_az_account_reachable(account: str, rg: str) -> tuple[GateResult, str]:
    """Verify the Azure account exists, return its endpoint host.

    Uses `az cognitiveservices account show` rather than the keys-list
    call (less destructive — doesn't surface secret material).
    """
    ok, out, err = _run([
        "az", "cognitiveservices", "account", "show",
        "-g", rg, "-n", account, "-o", "json",
    ])
    if not ok:
        return GateResult(
            "azure-account-reachable",
            False,
            f"`az cognitiveservices account show -g {rg} -n {account}` "
            f"failed: {err.strip()[-300:]}",
        ), ""
    try:
        info = json.loads(out)
    except json.JSONDecodeError as e:
        return GateResult("azure-account-reachable", False,
                          f"unparseable account info: {e}"), ""
    endpoint = info.get("properties", {}).get("endpoint", "")
    if not endpoint:
        return GateResult("azure-account-reachable", False,
                          "account info has no endpoint"), ""
    # Endpoint looks like `https://my-account.openai.azure.com/`.
    host = endpoint.rstrip("/").replace("https://", "").replace("http://", "")
    return GateResult(
        "azure-account-reachable",
        True,
        f"endpoint {host}",
    ), host


# ─── staging ─────────────────────────────────────────────────────────────────


def stage_pin_file(
    host: str,
    sha256_hex: str,
    *,
    strict: bool,
    signing_key_path: Optional[pathlib.Path] = None,
    mldsa_key_path: Optional[pathlib.Path] = None,
    allow_classical: bool = False,
) -> pathlib.Path:
    """Write `etc/agentic/server-pins.conf` into the boot root.

    Format documented in `src/kernel/server_pin.rs::apply_pin_file`.
    Always emits a `strict on|off` directive plus the resolved pin —
    so the registry's strict mode is explicit (rather than inferred
    from `security_config.hipaa_mode`, which is what the boot path
    falls back to when this file is absent).
    """
    out = BOOT_ROOT / PIN_FILE_REL
    out.parent.mkdir(parents=True, exist_ok=True)
    contents: list[str] = [
        "# Auto-generated by tools/audit_run_llm_azure.py",
        f"# Generated at {_dt.datetime.now(_dt.timezone.utc).isoformat()}",
        "#",
        "# Format: <host> <kind> <hex-sha256>     (kind 1 = leaf-cert SHA-256)",
        "#",
        f"strict {'on' if strict else 'off'}",
        f"{host} 1 {sha256_hex}",
        "",
    ]
    out.write_text("\n".join(contents))
    if signing_key_path is not None:
        # KEYS-10 (2026-09-29): the kernel ignores an unsigned pin file on
        # every non-dev build; sign it for slot 0xD605 (pin-manifest role).
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import sign_config

        key = sign_config.load_private_key(signing_key_path)
        record = sign_config.sign_detached(
            out.read_bytes(),
            "/etc/agentic/server-pins.conf",
            sign_config.ROLE_TAGS["pin-manifest"],
            int(_dt.datetime.now(_dt.timezone.utc).timestamp()),
            key,
            mldsa_key_path,
            allow_classical,
        )
        pathlib.Path(str(out) + ".sig").write_bytes(record)
    return out


def stage_hipaa_off_marker() -> pathlib.Path:
    """Write a marker file telling the kernel to run with HIPAA off.

    Only used in `--mode dev`.  Only honoured by builds with the
    dev-config-overrides feature; other builds refuse and audit it (KEYS-10).
    """
    out = BOOT_ROOT / HIPAA_MODE_FILE_REL
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(
        "# Auto-generated by tools/audit_run_llm_azure.py --mode dev\n"
        "# Tells the kernel to run with HIPAA-mode OFF for this boot.\n"
        "# Production images MUST NOT contain this file.\n"
        "hipaa_mode=off\n"
    )
    return out


# ─── reporting ───────────────────────────────────────────────────────────────


def write_reports(report: PrelaunchReport, report_dir: pathlib.Path) -> None:
    report_dir.mkdir(parents=True, exist_ok=True)
    json_path = report_dir / "llm-azure-prelaunch.json"
    md_path = report_dir / "llm-azure-prelaunch.md"

    json_path.write_text(json.dumps(asdict(report), indent=2, sort_keys=True) + "\n")

    lines: list[str] = []
    overall = "PASS" if report.overall_ok() else "FAIL"
    lines.append(f"# LLM-Azure Pre-launch Audit — {overall}")
    lines.append("")
    lines.append(f"- Mode: `{report.mode}`")
    lines.append(f"- Started: {report.started_at_utc}")
    lines.append(f"- Completed: {report.completed_at_utc}")
    lines.append(f"- Account: `{report.account}`")
    lines.append(f"- Deployment: `{report.deployment}`")
    lines.append(f"- API version: `{report.api_version}`")
    lines.append(f"- Host: `{report.host}`")
    if report.pin_sha256:
        lines.append(f"- Resolved pin: `{report.pin_sha256}`")
    lines.append("")
    lines.append("## Gates")
    lines.append("")
    lines.append("| Gate | Status | Severity | Detail |")
    lines.append("|------|--------|----------|--------|")
    for g in report.gates:
        st = "✅ pass" if g.success else "❌ fail"
        sev = "BLOCKER" if g.blocker else "warning"
        detail = g.detail.replace("|", "\\|").replace("\n", "<br>")
        lines.append(f"| `{g.name}` | {st} | {sev} | {detail} |")
    md_path.write_text("\n".join(lines) + "\n")
    print(f"[audit-llm] report: {md_path.relative_to(REPO_ROOT)}")


# ─── orchestration ───────────────────────────────────────────────────────────


def run_prelaunch(args: argparse.Namespace) -> tuple[PrelaunchReport, bool]:
    started = _dt.datetime.now(_dt.timezone.utc).isoformat()
    host = args.host or f"{args.account}.{args.host_suffix}"
    report = PrelaunchReport(
        mode=args.mode,
        account=args.account,
        deployment=args.deployment,
        api_version=args.api_version,
        host=host,
        pin_sha256=None,
        started_at_utc=started,
    )

    # Gate 1: az CLI present + logged in.
    g = gate_az_cli_present()
    say(g.name, ("ok" if g.success else "FAIL") + ": " + g.detail)
    report.gates.append(g)
    if g.success:
        g = gate_az_logged_in()
        say(g.name, ("ok" if g.success else "FAIL") + ": " + g.detail)
        report.gates.append(g)

    # Gate 2: account is reachable + endpoint resolves.
    if all(x.success for x in report.gates):
        gate_acct, resolved_host = gate_az_account_reachable(
            args.account, args.resource_group
        )
        say(gate_acct.name, ("ok" if gate_acct.success else "FAIL")
            + ": " + gate_acct.detail)
        report.gates.append(gate_acct)
        if resolved_host:
            host = resolved_host
            report.host = host

    # Gate 3: HIPAA posture.
    g = gate_hipaa_consistent(args.mode)
    say(g.name, ("ok" if g.success else "FAIL") + ": " + g.detail)
    report.gates.append(g)

    # Gate 4: branding identity in place (for production mode only).
    g = gate_branding_identity(args.mode)
    say(g.name, ("ok" if g.success else "FAIL") + ": " + g.detail)
    report.gates.append(g)

    # Gate 5: resolve Azure pin.  Run only if earlier gates didn't fail —
    # a TLS connection to a misconfigured host would be slow + noisy.
    if all(x.success or not x.blocker for x in report.gates):
        gate_pin, sha = gate_azure_pin(host)
        say(gate_pin.name, ("ok" if gate_pin.success else "FAIL")
            + ": " + gate_pin.detail)
        report.gates.append(gate_pin)
        if sha:
            report.pin_sha256 = sha

    overall = report.overall_ok()
    report.completed_at_utc = _dt.datetime.now(_dt.timezone.utc).isoformat()
    return report, overall


def stage_boot_artifacts(
    report: PrelaunchReport,
    mode: str,
    signing_key_path=None,
    mldsa_key_path=None,
    allow_classical: bool = False,
) -> None:
    """Write the boot-image side files our gates produced."""
    if report.pin_sha256:
        # Strict mode = production mode (or any mode where HIPAA is on).
        strict = mode != "dev"
        path = stage_pin_file(
            report.host,
            report.pin_sha256,
            strict=strict,
            signing_key_path=signing_key_path,
            mldsa_key_path=mldsa_key_path,
            allow_classical=allow_classical,
        )
        say("stage", f"pin file → {path.relative_to(REPO_ROOT)} (strict={strict})")
    if mode == "dev":
        path = stage_hipaa_off_marker()
        say("stage", f"hipaa override → {path.relative_to(REPO_ROOT)}")


def cmd_run(args: argparse.Namespace) -> int:
    """Pre-flight + (optionally) launch."""
    report, ok = run_prelaunch(args)
    write_reports(report, args.report_dir)

    if not ok:
        say("prelaunch", "FAIL — refusing to launch QEMU")
        return 1

    signing_key = pathlib.Path(args.pin_signing_key) if args.pin_signing_key else None
    mldsa_key = pathlib.Path(args.pin_mldsa_key) if args.pin_mldsa_key else None
    if args.mode == "production" and not args.dry_run and signing_key is None:
        say("stage", "FAIL — production mode needs --pin-signing-key: the kernel ignores unsigned server-pins.conf (KEYS-10)")
        return 1
    if signing_key is not None and mldsa_key is None and not args.allow_classical:
        say("stage", "FAIL — hybrid pin signing needs --pin-mldsa-key (or explicit --allow-classical migration)")
        return 1
    stage_boot_artifacts(
        report,
        args.mode,
        signing_key,
        mldsa_key,
        args.allow_classical,
    )

    if args.dry_run:
        say("dry-run", "all gates passed; not launching QEMU")
        return 0

    # Hand off to make.  Pass through the resolved host so we don't
    # re-do the suffix concat.
    say("launch", "handing off to `make run-llm-azure`")
    cmd = [
        "make", "run-llm-azure",
        f"LLM_AZURE_ACCOUNT={args.account}",
        f"LLM_AZURE_RESOURCE_GROUP={args.resource_group}",
        f"LLM_AZURE_DEPLOYMENT={args.deployment}",
        f"LLM_AZURE_API_VERSION={args.api_version}",
    ]
    print("$", " ".join(cmd))
    env = dict(os.environ)
    if signing_key is not None:
        sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
        import sign_config

        env["NEXUSAI_PIN_VERIFY_PUBKEY"] = sign_config.pubkey_hex_from_private(
            sign_config.load_private_key(signing_key)
        )
    if mldsa_key is not None:
        env["NEXUSAI_PIN_MLDSA65_PUBKEY_PATH"] = str(mldsa_key.with_suffix(".pub"))
    if args.allow_classical:
        env["NEXUSAI_ALLOW_CLASSICAL"] = "1"
    if args.mode == "dev":
        # The hipaa-mode override is only honoured by dev-config-overrides builds.
        cmd.append("DEV_FEATURE=dev-config-overrides")
    res = subprocess.run(cmd, cwd=REPO_ROOT, env=env)
    return res.returncode


def cmd_pin_only(args: argparse.Namespace) -> int:
    """Resolve and stage the pin, but don't run any HIPAA / branding /
    QEMU steps.  Useful for CI provisioning where the launch happens
    elsewhere (or not at all).
    """
    started = _dt.datetime.now(_dt.timezone.utc).isoformat()
    host = args.host or f"{args.account}.{args.host_suffix}"

    g_acct, resolved = gate_az_account_reachable(
        args.account, args.resource_group
    )
    say(g_acct.name, ("ok" if g_acct.success else "FAIL") + ": " + g_acct.detail)
    if g_acct.success and resolved:
        host = resolved
    if not g_acct.success and not args.host:
        return 1

    g_pin, sha = gate_azure_pin(host)
    say(g_pin.name, ("ok" if g_pin.success else "FAIL") + ": " + g_pin.detail)
    if not g_pin.success or not sha:
        return 1

    path = stage_pin_file(host, sha, strict=True)
    say("stage", f"pin file → {path.relative_to(REPO_ROOT)} (strict=on)")

    completed = _dt.datetime.now(_dt.timezone.utc).isoformat()
    report = PrelaunchReport(
        mode="pin-only",
        account=args.account,
        deployment="(n/a)",
        api_version="(n/a)",
        host=host,
        pin_sha256=sha,
        gates=[g_acct, g_pin],
        started_at_utc=started,
        completed_at_utc=completed,
    )
    write_reports(report, args.report_dir)
    return 0


# ─── argparse ────────────────────────────────────────────────────────────────


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="audit_run_llm_azure.py",
        description="Audit-ready pre-flight wrapper for `make run-llm-azure`.",
    )
    p.add_argument("--account", required=True,
                   help="Azure OpenAI account name")
    p.add_argument("--resource-group", default="",
                   help="Azure resource group (required for account-show)")
    p.add_argument("--deployment", default=AZURE_DEPLOYMENT_DEFAULT,
                   help=f"deployment id (default {AZURE_DEPLOYMENT_DEFAULT})")
    p.add_argument("--api-version", default=AZURE_API_VERSION_DEFAULT,
                   help=f"API version (default {AZURE_API_VERSION_DEFAULT})")
    p.add_argument("--host-suffix", default=AZURE_HOST_SUFFIX_DEFAULT,
                   help=f"host suffix (default {AZURE_HOST_SUFFIX_DEFAULT})")
    p.add_argument("--host", default="",
                   help="resolved host override; skip account lookup")
    p.add_argument("--mode", choices=("production", "dev"), default="production",
                   help="production: strict gates (default); dev: relaxed for benches/CI")
    p.add_argument("--pin-signing-key", default="", help="Ed25519 PKCS#8 key that signs server-pins.conf (tools/sign_config.py keygen); required in production mode")
    p.add_argument("--pin-mldsa-key", default="", help="ML-DSA-65 PKCS#8 key; default hybrid signing requires its raw 1952-byte .pub beside it")
    p.add_argument("--allow-classical", action="store_true", help="explicit N-1 migration: permit classical NXSC and TLS/SSH paths")
    p.add_argument("--baa-signed", action="store_true",
                   help="attest BAA is signed (sets AUDIT_LLM_BAA_SIGNED=1)")
    p.add_argument("--dry-run", action="store_true",
                   help="run pre-flight but don't launch QEMU")
    p.add_argument("--report-dir", type=pathlib.Path, default=DEFAULT_REPORT_DIR,
                   help="audit-report output dir")
    sub = p.add_subparsers(dest="cmd", required=False)

    sp_pin = sub.add_parser("pin-only",
                            help="resolve + stage the Azure cert pin only")
    sp_pin.set_defaults(func=cmd_pin_only)
    return p


def main(argv: Optional[list[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    # Validate combinations.
    if args.mode == "production" and not args.resource_group and not args.host:
        print("audit_run_llm_azure: --resource-group is required for "
              "production mode (or pass --host to skip account lookup).",
              file=sys.stderr)
        return 2
    if args.baa_signed:
        os.environ["AUDIT_LLM_BAA_SIGNED"] = "1"
    func = getattr(args, "func", cmd_run)
    return func(args)


if __name__ == "__main__":
    sys.exit(main())
