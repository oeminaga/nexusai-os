#!/usr/bin/env python3
"""doc_truth.py — documentation-vs-code drift gate (TRUTH workstream, 2026-09-29).

docs/OS_GAP_REVIEW_2026-09-29.md found the operator and compliance docs
describing a device that does not exist ("No DNS support", "ping works on
the 5B", `audit tail`, `_agent.record_action`, `/root.device.v1`, HTTPS on
443, "125/125 tests") and nothing failed. Each check turns one class of
those defects into a CI failure.

Checks (python3 tools/docs/doc_truth.py --check [--only NAME ...] [--all]):
  stale-claims  STALE_CLAIMS regexes must not match; REQUIRED_CLAIMS must match
  make-targets  every `make <target>` in inline code or fenced blocks of the
                operator docs is a target of the top-level Makefile
  private-paths docs compiled into the image (HANDBOOK.md via handbook.rs,
                docs/ondevice_handbook, docs/agent-resources) carry no
                developer-private paths
  links         relative Markdown links in the operator docs resolve
  grpc-paths    gRPC method paths in operator docs are served by
                src/kernel/grpc.rs unless the line or its heading says planned
  openapi       docs/api/openapi.json equals openapi.yaml; yaml paths absent
                from the mgmt_api.rs route table carry `x-status: planned`;
                info.x-nexusai-served tracks whether mgmt_api::init() is called
  ffi-attrs     `_module.attr` references and FFI module names in agent,
                python and on-device docs exist in micropython_port/nexusai_mp.c
  siem-schema   AuditAction names and macros cited by SIEM_ALERT_RULES.md exist
  version       Cargo.toml version == newest CHANGELOG.md heading; branding.yaml
                derives firmware_version/version from it via {cargo_version}

--emit regenerates docs/api/openapi.json from docs/api/openapi.yaml.

Frameworks: IEC 62304 §5.8.8 (release documentation) + §8.1.2 (configuration
identification), ISO 13485 §4.2.4 (control of documents), SOC2 CC2.2,
IEC 81001-5-1 §7.2 (accuracy of security documentation).
"""
from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import sys
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]

CHECKS = ("stale-claims", "make-targets", "private-paths", "links", "grpc-paths",
          "openapi", "ffi-attrs", "siem-schema", "version", "llm-verbs")
# Checks run by a bare --check. Each doc-fix task appends the check it makes
# pass, so CI coverage grows with the fixes (Tasks 8-19 of the TRUTH plan).
DEFAULT_CHECKS: tuple[str, ...] = ("stale-claims", "make-targets", "private-paths", "links", "grpc-paths", "openapi", "ffi-attrs", "llm-verbs", "siem-schema", "version")

# (relpath, regex, finding id). A match means a corrected claim came back.
# (relpath, regex, finding id). The corrected wording must stay present.
STALE_CLAIMS: list[tuple[str, str, str]] = [
    # compliance corpus (Tasks 3-4)
    ("docs/compliance/RISK_FILE_14971.md", r"^  2\. Watchdog and panic-handler that captures", "platform-boot-time-power-v01"),
    ("docs/compliance/THREAT_MODEL.md", r"tls_verify_cert: true", "documentation-dx-v02"),
    ("docs/compliance/THREAT_MODEL.md", r"AEAD tag rejects modified ciphertext", "medical-protocols-compliance-v01"),
    # HANDBOOK.md (compiled into the image)
    ("HANDBOOK.md", r"page-table-per-process design", "python-runtime-gui-22"),
    ("HANDBOOK.md", r"TTBR0 = per-process page table", "python-runtime-gui-22"),
    ("HANDBOOK.md", r"Every privileged operation lands a hash-chained", "critic table: audit chain"),
    ("HANDBOOK.md", r"ChaCha20 \+ per-block keys", "critic table: per-block keys"),
    ("HANDBOOK.md", r"`audit tail`|audit_log_export\(\)", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"/var/log/audit\.log", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"default release build", "documentation-dx-13"),
    ("HANDBOOK.md", r"7700\+ lines", "documentation-dx-13"),
    ("HANDBOOK.md", r"live under\s+`docs/compliance/`", "documentation-dx-13"),
    ("HANDBOOK.md", r"The five blockers", "documentation-dx-13"),
    ("HANDBOOK.md", r"Local LLM \(TinyLlama", "documentation-dx-13"),
    ("HANDBOOK.md", r"`ping <ip>` works as on QEMU", "networking-01 / critic table"),
    ("HANDBOOK.md", r"Out of the box, `validate_hipaa\(\)` requires", "ai-runtime-v01 / critic table"),
    ("HANDBOOK.md", r"hostname allow-list AND a resolved", "networking-10 / critic table"),
    ("SECURITY.md", r"No DNS support", "documentation-dx-04"),
    ("SECURITY.md", r"(?i)no untrusted code execution", "agent-control-plane-10"),
    ("SECURITY.md", r"OTA state not encrypted at rest", "documentation-dx-04 (verifier)"),
    ("SECURITY.md", r"add mTLS integration tests", "testing-ci-release-21"),
    ("SECURITY.md", r"HIPAA §164\.312\(a\)\(2\)\(iv\) compliant", "medical-protocols-compliance-v01"),
    ("docs/PRODUCTION_DEPLOY.md", r"ota show-error|ota show-log|ota verify --dry-run|OTA_ROLLBACK|audit log ", "APPX documentation-dx-v04"),
    ("docs/PRODUCTION_DEPLOY.md", r"^\*\*Version:\*\*", "documentation-dx-06"),
    ("README.md", r"MVP Bootstrap", "documentation-dx-01"),
    ("docs/REFERENCE.md", r"MVP Bootstrap", "documentation-dx-01"),
    ("README.md", r"fixed inode/dir-entry tables|fixed-capacity kernel filesystem", "documentation-dx-01"),
    ("docs/REFERENCE.md", r"fixed inode/dir-entry tables|fixed-capacity kernel filesystem", "documentation-dx-01"),
    ("README.md", r"current state per framework", "documentation-dx-16"),
    ("docs/REFERENCE.md", r"current state per framework", "documentation-dx-16"),
    ("README.md", r"Multi-target NPU backends", "documentation-dx-15"),
    ("docs/REFERENCE.md", r"Multi-target NPU backends", "documentation-dx-15"),
    ("README.md", r"^- SMS send/receive support", "documentation-dx-15"),
    ("docs/REFERENCE.md", r"^- SMS send/receive support", "documentation-dx-15"),
    ("README.md", r"DNS resolution is not implemented yet", "documentation-dx-04"),
    ("docs/REFERENCE.md", r"DNS resolution is not implemented yet", "documentation-dx-04"),
    ("README.md", r"\bthe RK3588 Synopsys DW-HDMI-RX is brought up with", "drivers-hardware-04"),
    ("docs/REFERENCE.md", r"\bthe RK3588 Synopsys DW-HDMI-RX is brought up with", "drivers-hardware-04"),
    ("README.md", r"`gmac` diagnostics, `ping`, SSH", "networking-01"),
    ("docs/REFERENCE.md", r"`gmac` diagnostics, `ping`, SSH", "networking-01"),
    ("AGENTS.md", r"`net status`, `ping`, SSH", "networking-01"),
    ("docs/architecture/system-overview.md", r"System Overview \(MVP\)|Allocation-free kernel filesystem", "documentation-dx-01"),
    ("docs/wifi-implementation.md", r"comprehensive WiFi support", "documentation-dx-15"),
    ("docs/api/README.md", r"primary integration path\*\* because", "documentation-dx-03"),
    ("docs/api/README.md", r"default 443", "documentation-dx-03"),
    ("docs/api/README.md", r"all generated from / aligned with", "documentation-dx-v03"),
    ("docs/api/QUICKSTART.md", r":443\b", "documentation-dx-03"),
    ("docs/api/openapi.yaml", r'default: "443"|\(default 443\)', "documentation-dx-03"),
    ("docs/api/postman_collection.json", r'"value": "443"', "documentation-dx-03"),
    ("docs/api/index.html", r":443/", "documentation-dx-03"),
    ("docs/python_api/README.md", r"builtins \(`json`, `struct`", "python-runtime-gui-08"),
    ("docs/development/APP_DEVELOPMENT.md", r"Plus standard MicroPython: `json`", "python-runtime-gui-08"),
    ("docs/ondevice_handbook/python.md", r"`camera`, `audio`, `cellular`", "APPX python-runtime-gui-v02"),
    ("docs/agent-resources/policy.md", r"See memory:", "documentation-dx-13 (private note reference)"),
    ("docs/agent-resources/policy.md", r"All outbound traffic is denied unless", "networking-10"),
    ("docs/agent-resources/recipes.md", r"_openvino", "ai-runtime-03 (fake results)"),
    ("HANDBOOK.md", r"IANA dicom-tls\)", "medical-protocols-compliance-v05"),
    ("docs/medical-protocols.md", r"IANA dicom-tls port", "medical-protocols-compliance-v05"),
    ("docs/ondevice_handbook/medical.md", r"DIMSE PDU support: C-ECHO \(verification\), C-STORE, C-FIND", "documentation-dx-14"),
    ("docs/architecture/llm-runtime.md", r"Sampling is greedy only|vendor-firmware mailbox backend, which can expose", "ai-runtime-12"),
    ("docs/deployment/AB_PARTITION_LAYOUT.md", r"boot-active\.txt|writes the new slot's kernel", "storage-fs-ota-20"),
    ("src/kernel/ota.rs", r"TODO\(bootloader\)", "storage-fs-ota-20"),
    ("docs/deployment/VERIFIED_BOOT_PER_BOARD.md", r"TPM-2\.0-equivalent interface via the|\(Renesas R-Car\)|1 day of work|~1 day", "board-support-19"),
    ("src/drivers/hdptx_rk3588.rs", r"STATUS — M1, work in progress", "drivers-hardware-11"),
    ("src/drivers/vop2_rk3588.rs", r"STATUS — M1 WIP", "drivers-hardware-11"),
    ("src/drivers/usb_uvc.rs", r"no resolution switching after claim", "drivers-hardware-11"),
    ("docs/compliance/SIEM_ALERT_RULES.md", r"Login Failure|level=fatal|13-name whitelist|CRY-001|DLP-001|AUD-001", "audit-logging-observability-15"),
    ("AGENTS.md", r"`third_party/micropython` submodule", "testing-ci-release-21"),
]
REQUIRED_CLAIMS: list[tuple[str, str, str]] = [
    ("HANDBOOK.md", r"_audit\.export\(", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"The authoritative, numbered list is \[docs/PRODUCTION_READINESS\.md\]", "documentation-dx-13"),
    ("HANDBOOK.md", r"The local UART console is the exception", "critic table: every privileged action"),
    ("SECURITY.md", r"Code execution is in scope", "agent-control-plane-10"),
    ("docs/PRODUCTION_READINESS.md", r"Status:\*\* Blocked", "scripts/production-readiness-checks.sh"),
    ("docs/PRODUCTION_READINESS.md", r"^15\. Real-boot-medium OTA", "APPX networking-v05 / top-15 gaps"),
    ("docs/api/README.md", r"specified but not yet served", "audit-logging-observability-03/14"),
    ("docs/api/QUICKSTART.md", r"specified but not yet served", "audit-logging-observability-03/14"),
    ("docs/MGMT_CHANNELS.md", r"specified, not served", "audit-logging-observability-03/14"),
    ("docs/python_api/README.md", r"`datetime` or `threading`, raises ImportError", "python-runtime-gui-08"),
    ("docs/python_api/README.md", r"not in the device image", "APPX python-runtime-gui-v02"),
    ("docs/agent-resources/policy.md", r"There is no Python-reachable consent or step-up primitive", "agent-control-plane-17"),
    ("docs/deployment/VERIFIED_BOOT_PER_BOARD.md", r"^## Orange Pi 5B", "storage-fs-ota-20 / board-support-19"),
    # The maturity legend (docs/REFERENCE.md since 2026-12-15, the README
    # before) makes untagged bullets 5B claims (TRUTH final
    # review I4, 2026-10-01): board-pending features must say so.
    ("docs/REFERENCE.md", r"^- \*\*\[QEMU\]\*\* Defined fault response.*5B verification pending", "platform-boot-time-power-v05"),
    ("docs/REFERENCE.md", r"HYM8563 on the Orange Pi 5B[^\n]*5B verification pending", "platform-boot-time-power-01"),
]

ROOT_OPERATOR_DOCS = ("README.md", "HANDBOOK.md", "AGENTS.md", "SECURITY.md", "CHANGELOG.md")
# Internal planning notes and the frozen gap review are not operator docs.
EXCLUDED_DOC_PREFIXES = ("docs/superpowers/",)
EXCLUDED_DOC_GLOBS = ("docs/OS_GAP_REVIEW_*.md",)

FENCE_RE = re.compile(r"^(```|~~~)")
INLINE_CODE_RE = re.compile(r"`([^`\n]+)`")
MAKE_TARGET_LINE_RE = re.compile(r"^([A-Za-z0-9_.%/$(){}-][^:=#\t]*?)\s*::?(?!=)", re.M)
MAKE_CMD_RE = re.compile(
    r"(?<![\w-])make\s+((?:-\S+\s+|[A-Z_][A-Z0-9_]*=\S*\s+)*)([a-z][a-z0-9_.-]*)(?=[\s`'\";|)&]|$)")
PRIVATE_PATH_RE = re.compile(r"~/\.claude|\.claude/projects|/Users/[A-Za-z0-9_.-]+/|(?<![\w.])/memories/")
LINK_RE = re.compile(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
GRPC_SERVED_RE = re.compile(r'b"(/[A-Za-z0-9_.]+/[A-Za-z0-9_]+)"')
GRPC_DOC_RE = re.compile(r"(?<![\w/.])(/(?:grpc|nexusai|root)\.[A-Za-z0-9_.]*/[A-Za-z0-9_]+)")
ROUTE_RE = re.compile(r'b"(/[A-Za-z0-9_./$-]+)"')
MP_TABLE_RE = re.compile(r"static const mp_rom_map_elem_t (\w+)_globals_table\[\]\s*=\s*\{(.*?)\};", re.S)
MP_NAME_RE = re.compile(r"MP_QSTR___name__\)\s*,\s*MP_ROM_QSTR\(MP_QSTR_(\w+)\)")
MP_KEY_RE = re.compile(r"\{\s*MP_ROM_QSTR\(MP_QSTR_(\w+)\)\s*,")
MP_REGISTER_RE = re.compile(r"MP_REGISTER_MODULE\(MP_QSTR_(\w+)")
FFI_ATTR_RE = re.compile(r"(?<![\w.])(_[a-z][a-z0-9_]*)\.([A-Za-z_]\w*)")
FFI_MODULE_RE = re.compile(r"`(_[a-z][a-z0-9_]*)`\s*(?:FFI|module)|Native FFI:\*\*\s*`(_[a-z][a-z0-9_]*)`")
AUDIT_ENUM_RE = re.compile(r"pub enum AuditAction\s*\{(.*?)\n\}", re.S)
VARIANT_RE = re.compile(r"^\s*([A-Z][A-Za-z0-9]*)\s*=\s*\d+\s*,", re.M)
SIEM_ACTION_RE = re.compile(r"""action"?\s*[=:]\s*["'`]?([A-Z][A-Za-z]+)""")
SIEM_MACRO_RE = re.compile(r"`([a-z_][a-z0-9_]*)!`")
RUST_STD_MACROS = frozenset({"format", "println", "write", "writeln", "vec", "assert", "assert_eq",
                             "panic", "include_str", "env", "matches", "concat", "cfg", "debug_assert"})
SIEM_REL = "docs/compliance/SIEM_ALERT_RULES.md"


def _read(path: Path) -> str:
    return path.read_text(errors="replace")


def operator_docs(root: Path) -> list[str]:
    rels = [r for r in ROOT_OPERATOR_DOCS if (root / r).exists()]
    docs = root / "docs"
    if docs.exists():
        for p in sorted(docs.rglob("*.md")):
            rel = p.relative_to(root).as_posix()
            if rel.startswith(EXCLUDED_DOC_PREFIXES) or any(fnmatch.fnmatch(rel, g) for g in EXCLUDED_DOC_GLOBS):
                continue
            rels.append(rel)
    return rels


def on_device_docs(root: Path) -> list[str]:
    rels = ["HANDBOOK.md"] if (root / "HANDBOOK.md").exists() else []
    for d in ("docs/ondevice_handbook", "docs/agent-resources"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    return rels


def code_fragments(text: str):
    """Yield (lineno, code) for fenced-block lines and inline code spans."""
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if FENCE_RE.match(line.lstrip()):
            in_fence = not in_fence
            continue
        if in_fence:
            yield lineno, line
        else:
            for m in INLINE_CODE_RE.finditer(line):
                yield lineno, m.group(1)


def prose_lines(text: str):
    """Yield (lineno, line) outside fenced blocks, inline code removed."""
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if FENCE_RE.match(line.lstrip()):
            in_fence = not in_fence
            continue
        if not in_fence:
            yield lineno, INLINE_CODE_RE.sub("", line)


# ── stale-claims ────────────────────────────────────────────────────────────

def check_stale_claims(root: Path) -> list[str]:
    errors: list[str] = []
    for rel, pattern, fid in STALE_CLAIMS:
        path = root / rel
        if not path.exists():
            errors.append(f"{rel}: missing (stale-claim rule {fid})")
            continue
        text = _read(path)
        for m in re.finditer(pattern, text, re.M):
            line = text.count("\n", 0, m.start()) + 1
            errors.append(f"{rel}:{line}: corrected claim re-introduced ({fid}): {m.group(0)[:80]!r}")
    for rel, pattern, fid in REQUIRED_CLAIMS:
        path = root / rel
        if not path.exists() or not re.search(pattern, _read(path), re.M):
            errors.append(f"{rel}: required corrected wording missing ({fid}): /{pattern}/")
    return errors


# ── make-targets ────────────────────────────────────────────────────────────

def makefile_targets(root: Path) -> tuple[set[str], list[re.Pattern]]:
    names: set[str] = set()
    patterns: list[re.Pattern] = []
    for m in MAKE_TARGET_LINE_RE.finditer(_read(root / "Makefile")):
        for tok in m.group(1).split():
            if tok.startswith(".") or "$" in tok:
                continue
            if "%" in tok:
                patterns.append(re.compile(re.escape(tok).replace("%", ".+") + "$"))
            else:
                names.add(tok)
    return names, patterns


def check_make_targets(root: Path) -> list[str]:
    names, patterns = makefile_targets(root)
    errors: list[str] = []
    for rel in operator_docs(root):
        for lineno, code in code_fragments(_read(root / rel)):
            if code.lstrip().startswith("#"):
                continue  # shell comment
            for m in MAKE_CMD_RE.finditer(code):
                before = code[: m.start()]
                if re.search(r"(^|\s)-[Cf]\s", m.group(1)) or re.search(r"\bcd\s", before) \
                        or before.rstrip().endswith("sudo"):
                    continue  # another project's Makefile
                target = m.group(2)
                if target in names or any(p.match(target) for p in patterns):
                    continue
                errors.append(f"{rel}:{lineno}: `make {target}` — no such Makefile target")
    return errors


# ── private-paths ───────────────────────────────────────────────────────────

def check_private_paths(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in on_device_docs(root):
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            m = PRIVATE_PATH_RE.search(line)
            if m:
                errors.append(f"{rel}:{lineno}: developer-private path {m.group(0)!r} in a document compiled into the image")
    return errors


# ── links ───────────────────────────────────────────────────────────────────

def check_links(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in operator_docs(root):
        base = (root / rel).parent
        for lineno, line in prose_lines(_read(root / rel)):
            for m in LINK_RE.finditer(line):
                url = m.group(1)
                if re.match(r"^[a-z][a-z0-9+.-]*:", url) or url.startswith(("#", "<")):
                    continue
                target = url.split("#")[0]
                if not target:
                    continue
                if target.startswith("/"):
                    resolved = root / target.lstrip("/")
                else:
                    resolved = Path(os.path.normpath(base / target))
                if not resolved.exists():
                    errors.append(f"{rel}:{lineno}: broken link {url.split('#')[0]}")
    return errors


# ── grpc-paths ──────────────────────────────────────────────────────────────

def check_grpc_paths(root: Path) -> list[str]:
    served = set(GRPC_SERVED_RE.findall(_read(root / "src/kernel/grpc.rs")))
    rels = [r for r in ("README.md", "HANDBOOK.md", "docs/MGMT_CHANNELS.md") if (root / r).exists()]
    for d in ("docs/api", "docs/ondevice_handbook"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    errors: list[str] = []
    for rel in rels:
        heading = ""
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            if line.startswith("#"):
                heading = line
            for m in GRPC_DOC_RE.finditer(line):
                path = m.group(1)
                if path in served or "planned" in heading.lower() or "planned" in line.lower():
                    continue
                errors.append(f"{rel}:{lineno}: gRPC path {path} is not served by src/kernel/grpc.rs")
    return errors


# ── openapi ─────────────────────────────────────────────────────────────────

def _mgmt_init_called(root: Path) -> bool:
    for p in (root / "src").rglob("*.rs"):
        if p.name == "mgmt_api.rs":
            continue
        if "mgmt_api::init(" in _read(p):
            return True
    return False


def check_openapi(root: Path) -> list[str]:
    spec = yaml.safe_load(_read(root / "docs/api/openapi.yaml"))
    errors: list[str] = []
    try:
        as_json = json.loads(_read(root / "docs/api/openapi.json"))
    except json.JSONDecodeError:
        as_json = None
    if as_json != spec:
        errors.append("docs/api/openapi.json differs from docs/api/openapi.yaml — run: python3 tools/docs/doc_truth.py --emit")
    routes = set(ROUTE_RE.findall(_read(root / "src/kernel/mgmt_api.rs")))
    for path, item in (spec.get("paths") or {}).items():
        if path in routes or (isinstance(item, dict) and item.get("x-status") == "planned"):
            continue
        errors.append(f"docs/api/openapi.yaml: path {path} is not in the mgmt_api.rs route table and lacks `x-status: planned`")
    served_flag = (spec.get("info") or {}).get("x-nexusai-served")
    called = _mgmt_init_called(root)
    if not called and served_flag is not False:
        errors.append("docs/api/openapi.yaml: mgmt_api::init() has no caller, so info.x-nexusai-served must be false")
    if called and served_flag is not True:
        errors.append("docs/api/openapi.yaml: mgmt_api::init() is now called — set info.x-nexusai-served: true and drop the not-served banners")
    return errors


def emit(root: Path) -> None:
    spec = yaml.safe_load(_read(root / "docs/api/openapi.yaml"))
    (root / "docs/api/openapi.json").write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n")
    block_path = root / FFI_BLOCK_REL
    if block_path.exists():
        spliced = splice(_read(block_path), FFI_BLOCK_NAME, render_ffi_block(root))
        if spliced is not None:
            block_path.write_text(spliced)
    llm_path = root / LLM_BLOCK_REL
    if llm_path.exists() and (root / "src/kernel/cli.rs").exists():
        spliced = splice(_read(llm_path), "llm-verbs", render_llm_verbs(root))
        if spliced is not None:
            llm_path.write_text(spliced)


# ── ffi-attrs ───────────────────────────────────────────────────────────────

def ffi_surface(root: Path) -> dict[str, set[str]]:
    c = _read(root / "micropython_port/nexusai_mp.c")
    mods: dict[str, set[str]] = {m: set() for m in MP_REGISTER_RE.findall(c)}
    for m in MP_TABLE_RE.finditer(c):
        name = MP_NAME_RE.search(m.group(2))
        if not name:
            continue
        mods.setdefault(name.group(1), set()).update(
            k for k in MP_KEY_RE.findall(m.group(2)) if k != "__name__")
    return mods


FFI_BLOCK_REL = "docs/agent-resources/kernel-api.md"
FFI_BLOCK_NAME = "ffi-surface"


def splice(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i, j = text.find(begin), text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def render_ffi_block(root: Path) -> str:
    mods = ffi_surface(root)
    lines = [
        "Generated from `micropython_port/nexusai_mp.c` by `python3 tools/docs/doc_truth.py --emit`.",
        "These are the only names the `_`-prefixed FFI modules export; any other attribute raises AttributeError.",
        "",
        "| Module | Exported names |",
        "|---|---|",
    ]
    for name in sorted(m for m in mods if m.startswith("_")):
        names = ", ".join(f"`{a}`" for a in sorted(mods[name])) or "—"
        lines.append(f"| `{name}` | {names} |")
    return "\n".join(lines)


SHIM_ALIAS_RE = re.compile(r"^\s*import\s+(_[a-z][a-z0-9_]*)\s+as\s+(_[a-z][a-z0-9_]*)", re.M)


def shim_aliases(root: Path) -> dict[str, str]:
    """`import _camera as _cam` in a device shim makes `_cam.x` a reference
    to the registered `_camera` module (TRUTH final review I2, 2026-10-01)."""
    out: dict[str, str] = {}
    mp = root / "micropython_port"
    if mp.exists():
        for f in sorted(mp.glob("*.py")):
            for real, alias in SHIM_ALIAS_RE.findall(_read(f)):
                out.setdefault(alias, real)
    return out


def check_ffi_attrs(root: Path) -> list[str]:
    mods = ffi_surface(root)
    aliases = shim_aliases(root)
    rels: list[str] = []
    for d in ("docs/agent-resources", "docs/python_api", "docs/ondevice_handbook"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    errors: list[str] = []
    for rel in rels:
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            for m in FFI_ATTR_RE.finditer(line):
                mod, attr = m.groups()
                real = mod if mod in mods else aliases.get(mod)
                if real is None:
                    # An attribute of a module the image does not register at
                    # all (`_cellular.chipset()`), however the prose words it.
                    errors.append(f"{rel}:{lineno}: FFI module {mod} is not registered in micropython_port/nexusai_mp.c")
                elif attr not in mods.get(real, ()):
                    errors.append(f"{rel}:{lineno}: {mod}.{attr} is not registered in micropython_port/nexusai_mp.c")
            for m in FFI_MODULE_RE.finditer(line):
                name = m.group(1) or m.group(2)
                if name not in mods:
                    errors.append(f"{rel}:{lineno}: FFI module {name} is not registered in micropython_port/nexusai_mp.c")
    block_path = root / FFI_BLOCK_REL
    if block_path.exists():
        text = _read(block_path)
        spliced = splice(text, FFI_BLOCK_NAME, render_ffi_block(root))
        if spliced is None:
            errors.append(f"{FFI_BLOCK_REL}: missing ffi-surface generated-block markers")
        elif spliced != text:
            errors.append(f"{FFI_BLOCK_REL}: generated ffi-surface block is stale — run: python3 tools/docs/doc_truth.py --emit")
    return errors


# ── siem-schema ─────────────────────────────────────────────────────────────

SIEM_RULE_ROW_RE = re.compile(r"^\|\s*[A-Z]+-\d+\s*\|\s*P\d\s*\|")
SIEM_RULE_TOKEN_RE = re.compile(r"`([A-Z][a-z]+[A-Za-z]*(?: [A-Z][a-z]+)?)`")
AUDIT_RESULT_RE = re.compile(r"pub enum AuditResult\s*\{(.*?)\n\}", re.S)


def check_siem_schema(root: Path) -> list[str]:
    audit_src = _read(root / "src/kernel/audit.rs")
    m = AUDIT_ENUM_RE.search(audit_src)
    variants = set(VARIANT_RE.findall(m.group(1))) if m else set()
    rm = AUDIT_RESULT_RE.search(audit_src)
    results = set(VARIANT_RE.findall(rm.group(1))) if rm else set()
    macros: set[str] = set()
    for p in (root / "src").rglob("*.rs"):
        macros.update(re.findall(r"macro_rules!\s*([a-z_][a-z0-9_]*)", _read(p)))
    errors: list[str] = []
    for lineno, line in enumerate(_read(root / SIEM_REL).splitlines(), 1):
        for a in SIEM_ACTION_RE.finditer(line):
            if a.group(1) not in variants:
                errors.append(f"{SIEM_REL}:{lineno}: action '{a.group(1)}' is not an AuditAction variant")
        # Rule rows name actions in prose too (`Login` action), not only as
        # action=… (TRUTH final review I3, 2026-10-01).
        if SIEM_RULE_ROW_RE.match(line):
            for tok in SIEM_RULE_TOKEN_RE.findall(line):
                if tok not in variants and tok not in results:
                    errors.append(f"{SIEM_REL}:{lineno}: rule cites `{tok}`, which is not an AuditAction or AuditResult variant")
        for mac in SIEM_MACRO_RE.finditer(line):
            if mac.group(1) not in macros and mac.group(1) not in RUST_STD_MACROS:
                errors.append(f"{SIEM_REL}:{lineno}: macro '{mac.group(1)}!' does not exist in src/")
    return errors


# ── version ─────────────────────────────────────────────────────────────────

def cargo_version(root: Path) -> str | None:
    text = _read(root / "Cargo.toml")
    start = text.find("[package]")
    if start < 0:
        return None
    section = text[start:]
    nxt = re.search(r"^\[", section[1:], re.M)
    if nxt:
        section = section[: nxt.start() + 1]
    m = re.search(r'^version\s*=\s*"([^"]+)"', section, re.M)
    return m.group(1) if m else None


def check_version(root: Path) -> list[str]:
    errors: list[str] = []
    ver = cargo_version(root)
    changelog = root / "CHANGELOG.md"
    if not changelog.exists():
        errors.append("CHANGELOG.md missing (IEC 62304 §8.3 configuration status accounting)")
    else:
        h = re.search(r"^## \[([^\]]+)\]", _read(changelog), re.M)
        if not h or h.group(1) != ver:
            errors.append(f"CHANGELOG.md newest heading {h.group(1) if h else None!r} != Cargo.toml version {ver!r}")
    branding = yaml.safe_load(_read(root / "branding.yaml")) or {}
    for key in ("firmware_version", "version"):
        if "{cargo_version}" not in str(branding.get(key, "")):
            errors.append(f"branding.yaml {key} must contain the {{cargo_version}} placeholder (single version identity)")
    return errors


# ── llm-verbs ─────────────────────────────────────────────────────────────

LLM_HELP_RE = re.compile(r'\(\s*"(llm [^"]*)"\s*,\s*"([^"]*)"\s*,?\s*\)')
LLM_BLOCK_REL = "docs/architecture/llm-runtime.md"


def render_llm_verbs(root: Path) -> str:
    rows: list[tuple[str, str]] = []
    for verb, desc in LLM_HELP_RE.findall(_read(root / "src/kernel/cli.rs")):
        if verb not in [v for v, _ in rows]:
            rows.append((verb, desc))
    lines = ["Generated from the console help table in `src/kernel/cli.rs` by `python3 tools/docs/doc_truth.py --emit`.",
             "", "| Verb | Help text |", "|---|---|"]
    for verb, desc in rows:
        # string concatenation, not an f-string: a backslash inside f-string
        # braces is a syntax error before Python 3.12 (CI uses 3.11)
        lines.append("| `" + verb.replace("|", "\\|") + "` | " + desc.replace("|", "\\|") + " |")
    return "\n".join(lines)


def check_llm_verbs(root: Path) -> list[str]:
    path = root / LLM_BLOCK_REL
    if not path.exists():
        return [f"{LLM_BLOCK_REL}: missing"]
    text = _read(path)
    spliced = splice(text, "llm-verbs", render_llm_verbs(root))
    if spliced is None:
        return [f"{LLM_BLOCK_REL}: missing llm-verbs generated-block markers"]
    if spliced != text:
        return [f"{LLM_BLOCK_REL}: generated llm-verbs block is stale — run: python3 tools/docs/doc_truth.py --emit"]
    return []


CHECK_FUNCS = {
    "stale-claims": check_stale_claims,
    "make-targets": check_make_targets,
    "private-paths": check_private_paths,
    "links": check_links,
    "grpc-paths": check_grpc_paths,
    "openapi": check_openapi,
    "ffi-attrs": check_ffi_attrs,
    "siem-schema": check_siem_schema,
    "version": check_version,
    "llm-verbs": check_llm_verbs,
}


def run_checks(root: Path, only: set[str] | None = None) -> list[str]:
    names = only if only else set(DEFAULT_CHECKS)
    errors: list[str] = []
    for name in CHECKS:
        if name in names:
            errors += CHECK_FUNCS[name](root)
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true", help="run the checks (default when --emit absent)")
    p.add_argument("--emit", action="store_true", help="regenerate docs/api/openapi.json")
    p.add_argument("--only", action="append", choices=CHECKS, default=[])
    p.add_argument("--all", action="store_true", help="run every check, enabled or not")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    if args.emit:
        emit(args.root)
        print("Emitted docs/api/openapi.json.")
    only = set(CHECKS) if args.all else (set(args.only) or None)
    errors = run_checks(args.root, only)
    if errors:
        print("Documentation truth errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    ran = sorted(only) if only else sorted(DEFAULT_CHECKS)
    print(f"OK: doc truth ({', '.join(ran) or 'no checks enabled'}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
