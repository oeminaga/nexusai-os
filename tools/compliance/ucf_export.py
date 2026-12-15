#!/usr/bin/env python3
"""
UCF export tool — single source of truth for compliance cross-walks.

Reads:
    docs/compliance/UCF_CONTROLS.yaml
    docs/compliance/risks.yaml

Writes (when --emit):
    docs/compliance/COMPLIANCE_SOC2_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md
    docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md
    docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md
    docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md
    docs/compliance/ISO27001_SOA.md
    docs/compliance/IEC62304_TRACEABILITY.csv
    docs/compliance/RISK_TREATMENT_PLAN.md
    every block in GENERATED_BLOCKS, spliced between
    `<!-- BEGIN GENERATED: <name> -->` / `<!-- END GENERATED: <name> -->`

Validates (--check exits non-zero on failure):
    baseline (always):
    - YAML schema (required keys present, types correct)
    - Cross-references (every control id referenced in risks.yaml exists in UCF)
    - No duplicate ids
    - current_state.references of implemented controls exist on disk
    strict rules (2026-09-29 truth pass, docs/OS_GAP_REVIEW_2026-09-29.md
    documentation-dx-v01, python-runtime-gui-v03, testing-ci-release-11,
    medical-protocols-compliance-15/17; selected with --strict or --rule):
    - status   : an `implemented` control may not keep automation_status
                 `planned`, 'planned' implementation prose or '(planned)'
                 evidence tags — the UCF had 11/44 controls contradicting
                 themselves and the old check passed all of them.
    - evidence : every repo path cited in evidence_artifact, test_procedure,
                 implementation, current_state.notes/references exists
                 (brace alternatives and globs included). A missing path is
                 tolerated only when tagged '(planned)' on a non-implemented
                 control; '(planned)' on an existing path is stale.
                 `tests/integration/mfa_required.rs` sat in AC-002 as
                 evidence for months because only `references` was checked.
    - dupkeys  : no duplicate mapping keys (PyYAML silently keeps the last).
    - views    : every generated file/block equals a fresh render. On
                 2026-09-29 seven of ten generated files had been hand
                 edited away from the YAML; the only drift gate lived in the
                 path-filtered compliance.yml.
    - ids      : control-shaped ids cited by compliance documents exist in
                 the UCF (the risk file cited nine ids that never existed).
    - riskxref : RISK_FILE_14971.md §10 cyber-risk titles and patient_safety
                 flags match risks.yaml.

Frameworks: SOC2 CC4.1+CC4.2, ISO 27001 9.1+9.2 + A.5.37, IEC 81001-5-1 §9.5,
IEC 62304 §8.1.2 (configuration identification of the evidence set).
"""
from __future__ import annotations

import argparse
import csv
import io
import re
import sys
from pathlib import Path
from typing import Callable

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
UCF_REL = "docs/compliance/UCF_CONTROLS.yaml"
RISKS_REL = "docs/compliance/risks.yaml"
RISK_FILE_REL = "docs/compliance/RISK_FILE_14971.md"
UCF_PATH = REPO_ROOT / UCF_REL
RISKS_PATH = REPO_ROOT / RISKS_REL

REQUIRED_CONTROL_KEYS = {
    "id", "title", "family", "type", "owner", "description",
    "frameworks", "implementation", "test_procedure", "evidence_artifact",
    "frequency", "automation_status", "customer_inheritable", "current_state",
}
REQUIRED_RISK_KEYS = {
    "id", "title", "asset", "threat", "vulnerability",
    "likelihood", "impact", "inherent", "residual",
    "treatment", "owner", "status",
}
VALID_STATUS = {"implemented", "partial", "gap", "n/a"}
VALID_TYPE = {"preventive", "detective", "corrective"}

RULES = ("status", "evidence", "dupkeys", "views", "ids", "riskxref")

# Repo-relative path tokens as they appear in UCF prose. Directory-prefixed
# tokens plus the root-level files the UCF cites by bare name.
PATH_TOKEN_RE = re.compile(
    r"(?<![\w./-])("
    r"(?:\.github|\.cargo|src|docs|tests|tools|scripts|micropython_port|fuzz|boot|"
    r"assets|third_party|dist|target)/[A-Za-z0-9_./*{},-]*[A-Za-z0-9_/*}]"
    r"|(?:Cargo\.toml|Cargo\.lock|Makefile|build\.rs|branding\.yaml|deny\.toml|"
    r"clippy\.toml|\.gitleaks\.toml|\.pre-commit-config\.yaml|rust-toolchain\.toml|"
    r"SECURITY\.md|HANDBOOK\.md|README\.md|CHANGELOG\.md|COMPLIANCE_[A-Z0-9_-]+\.md)"
    r")"
)
# Build outputs are produced per CI run and never tracked.
BUILD_OUTPUT_PREFIXES = ("dist/", "target/")
PLANNED_TAG = "(planned)"
PLANNED_WORD_RE = re.compile(r"\bplanned\b", re.IGNORECASE)
EVIDENCE_FIELDS = ("evidence_artifact", "test_procedure", "implementation")

# Control-shaped ids: one or more upper-case segments then a 3-digit number,
# taken as ONE token so ACCESS-REVIEW-001 / REQ-CRYPTO-001 are not split.
CONTROL_ID_RE = re.compile(
    r"(?<![A-Za-z0-9_-])([A-Z][A-Z0-9]*(?:-[A-Z][A-Z0-9]*)*-\d{3})(?![\w-])")
# First segments that name algorithms, key sizes, hazards (H-), risks (R-),
# groups (G-), threats (T-), test cases (UT-/ST-), requirements (REQ-),
# advisories or document ids — never UCF controls.
NON_CONTROL_ID_PREFIXES = frozenset({
    "AES", "SHA", "HMAC", "PBKDF2", "ECDSA", "KEM", "ML", "REQ", "UCF", "R",
    "H", "G", "T", "UT", "ST", "CVE", "RUSTSEC", "DPIA", "SP", "SP2", "RFC",
    "ISO", "IEC", "IEC62304", "NIST", "CWE", "SIEM", "X",
    "P",  # elliptic-curve names P-256 / P-384 (CRYPTO_MODULE_STATEMENT.md, ENT 2026-09-29)
})
# Documents that cite UCF controls by id. SIEM_ALERT_RULES.md (own rule-id
# namespace AUTH-001…), SOUP_REGISTER.md (REQ- namespace) and the test plan
# (UT-/ST- namespace) are deliberately excluded.
CONTROL_CITING_DOCS = (
    "docs/compliance/RISK_FILE_14971.md",
    "docs/compliance/THREAT_MODEL.md",
    "docs/compliance/READINESS_ASSESSMENT.md",
    "docs/compliance/CRYPTO_MODULE_STATEMENT.md",
    "docs/compliance/KEY_CEREMONY.md",
    "docs/compliance/DPIA_TEMPLATE.md",
    "docs/compliance/INHERITANCE_API_SPEC.md",
    "docs/compliance/ANOMALY_LOG.md",
    "docs/compliance/UCF.md",
    "docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md",
    "docs/compliance/POST_MARKET_SURVEILLANCE.md",
    "docs/compliance/LOG_RETENTION_POLICY.md",
    "docs/compliance/VULN_DISCLOSURE.md",
    "docs/compliance/EVIDENCE_FORMAT.md",
    "docs/compliance/DSR_HANDLING.md",
    "docs/compliance/PRIVACY_NOTICE.md",
    "docs/compliance/RISK_REGISTER.md",
    "SECURITY.md",
    "docs/PRODUCTION_READINESS.md",
)
CONTROL_CITING_GLOBS = ("docs/compliance/specs/*.md",)
RISK_XREF_ROW_RE = re.compile(
    r"^\|\s*(R-\d{3})\s+—\s+(.+?)\s*\|\s*(\*\*true\*\*|true|false)\s*\|", re.M)

FRAMEWORK_VIEWS = (
    ("soc2", "SOC2", "docs/compliance/COMPLIANCE_SOC2_CONTROLS.md"),
    ("iso_27001", "ISO/IEC 27001:2022", "docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md"),
    ("iso_27701", "ISO/IEC 27701:2019", "docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md"),
    ("iso_13485", "ISO 13485:2016", "docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md"),
    ("iec_62304", "IEC 62304:2006+A1:2015", "docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md"),
    ("iec_81001_5_1", "IEC 81001-5-1:2021", "docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md"),
    ("hipaa", "HIPAA", "docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md"),
)
# (relpath, block name, renderer(ucf) -> body). Registered by later tasks.


def load_yaml(path: Path) -> dict:
    with path.open() as f:
        return yaml.safe_load(f)


# ── baseline ────────────────────────────────────────────────────────────────

def validate_ucf(ucf: dict, root: Path = REPO_ROOT) -> list[str]:
    errors: list[str] = []
    seen_ids: set[str] = set()
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        missing = REQUIRED_CONTROL_KEYS - set(ctrl.keys())
        if missing:
            errors.append(f"{cid}: missing keys {missing}")
        if cid in seen_ids:
            errors.append(f"duplicate id: {cid}")
        seen_ids.add(cid)
        if ctrl.get("type") not in VALID_TYPE:
            errors.append(f"{cid}: invalid type {ctrl.get('type')}")
        cs = ctrl.get("current_state", {})
        if cs.get("status") not in VALID_STATUS:
            errors.append(f"{cid}: invalid current_state.status {cs.get('status')}")
        for ref in cs.get("references", []) or []:
            if not (root / ref).exists():
                if cs.get("status") == "implemented":
                    errors.append(f"{cid}: implemented but missing reference {ref}")
    return errors


def validate_risks(risks: dict, ucf_ids: set[str]) -> list[str]:
    errors: list[str] = []
    seen: set[str] = set()
    for risk in risks.get("risks", []):
        rid = risk.get("id", "<missing>")
        missing = REQUIRED_RISK_KEYS - set(risk.keys())
        if missing:
            errors.append(f"{rid}: missing keys {missing}")
        if rid in seen:
            errors.append(f"duplicate id: {rid}")
        seen.add(rid)
        for ref in risk.get("controls_planned", []) or []:
            if ref not in ucf_ids:
                errors.append(f"{rid}: controls_planned references unknown UCF id {ref}")
        try:
            li = int(risk["likelihood"]); im = int(risk["impact"])
            if not (1 <= li <= 5 and 1 <= im <= 5):
                errors.append(f"{rid}: likelihood/impact out of [1,5]")
            if int(risk["inherent"]) != li * im:
                errors.append(f"{rid}: inherent != likelihood*impact")
        except Exception as e:  # malformed numerics
            errors.append(f"{rid}: numeric validation failed: {e}")
    return errors


# ── rule: status ────────────────────────────────────────────────────────────

def check_status_consistency(ucf: dict) -> list[str]:
    errors: list[str] = []
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        if ctrl.get("current_state", {}).get("status") != "implemented":
            continue
        if ctrl.get("automation_status") == "planned":
            errors.append(f"{cid}: status implemented but automation_status is 'planned'")
        if PLANNED_WORD_RE.search(ctrl.get("implementation") or ""):
            errors.append(
                f"{cid}: status implemented but implementation text still says 'planned' "
                "— describe the as-built control; remaining work goes to remediation/notes")
        for ev in ctrl.get("evidence_artifact") or []:
            if PLANNED_TAG in str(ev).lower():
                errors.append(f"{cid}: status implemented but evidence item is tagged (planned): {ev}")
    return errors


# ── rule: evidence ──────────────────────────────────────────────────────────

def _expand_braces(token: str) -> list[str]:
    m = re.search(r"\{([^{}]*)\}", token)
    if not m:
        return [token]
    out: list[str] = []
    for alt in m.group(1).split(","):
        out.extend(_expand_braces(token[: m.start()] + alt + token[m.end():]))
    return out


def _path_exists(root: Path, rel: str) -> bool:
    if any(ch in rel for ch in "*?["):
        return any(root.glob(rel))
    return (root / rel).exists()


def _cited_strings(ctrl: dict):
    for field in EVIDENCE_FIELDS:
        value = ctrl.get(field)
        for item in (value if isinstance(value, list) else [value]):
            if item:
                yield field, str(item)
    cs = ctrl.get("current_state", {}) or {}
    if cs.get("notes"):
        yield "current_state.notes", str(cs["notes"])
    for ref in cs.get("references") or []:
        yield "current_state.references", str(ref)


# "<file> <TOPIC> test(s|cases)" evidence must name a topic the cited file
# actually mentions (TRUTH final review I5, 2026-10-01: CR-004 cited PBKDF2
# tests in a file that has none).
TOPIC_TEST_RE = re.compile(r"\b((?:tests|src)/[\w./-]+\.rs)\s+([A-Za-z0-9][A-Za-z0-9-]*)\s+tests?\b(?:\s+cases)?")


def check_evidence_paths(ucf: dict, root: Path) -> list[str]:
    errors: list[str] = []
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        status = ctrl.get("current_state", {}).get("status")
        for field, text in _cited_strings(ctrl):
            for m in PATH_TOKEN_RE.finditer(text):
                token = m.group(1).rstrip(".,;:)")
                planned = text[m.end():].lstrip().lower().startswith(PLANNED_TAG)
                for rel in _expand_braces(token):
                    if rel.startswith(BUILD_OUTPUT_PREFIXES):
                        continue
                    exists = _path_exists(root, rel)
                    if exists and planned:
                        errors.append(f"{cid}: {field} tags existing path {rel} as (planned) — drop the tag")
                    elif not exists and not (planned and status != "implemented"):
                        errors.append(f"{cid}: {field} cites missing path {rel}")
            for m in TOPIC_TEST_RE.finditer(text):
                rel, topic = m.group(1), m.group(2)
                path = root / rel
                if path.is_file() and topic.lower() not in path.read_text(errors="replace").lower():
                    errors.append(f"{cid}: {field} cites {topic} tests in {rel}, which mentions no {topic}")
    return errors


# ── rule: dupkeys ───────────────────────────────────────────────────────────

class _DupKeyLoader(yaml.SafeLoader):
    """SafeLoader that records duplicate mapping keys (PyYAML keeps the last)."""

    def __init__(self, stream):
        super().__init__(stream)
        self.duplicates: list[tuple[str, int]] = []


def _construct_mapping_recording_dups(loader: _DupKeyLoader, node, deep=False):
    seen: set = set()
    for key_node, _ in node.value:
        key = loader.construct_object(key_node, deep=True)
        if key in seen:
            loader.duplicates.append((str(key), key_node.start_mark.line + 1))
        seen.add(key)
    return loader.construct_mapping(node, deep=True)


_DupKeyLoader.add_constructor(
    yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _construct_mapping_recording_dups)


def check_duplicate_keys(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in (UCF_REL, RISKS_REL):
        with (root / rel).open() as f:
            loader = _DupKeyLoader(f)
            try:
                loader.get_single_data()
            finally:
                loader.dispose()
        for key, line in loader.duplicates:
            errors.append(f"{rel}:{line}: duplicate key {key!r} (PyYAML keeps only the last value)")
    return errors


# ── rendering ───────────────────────────────────────────────────────────────

def render_per_framework(ucf: dict, framework_key: str, header: str) -> str:
    lines = [
        f"# {header} — Control Cross-Walk",
        "",
        f"> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**",
        "",
        "| UCF id | Title | Citations | Status | Evidence |",
        "|---|---|---|---|---|",
    ]
    for ctrl in ucf.get("controls", []):
        cites = ctrl.get("frameworks", {}).get(framework_key, []) or []
        if not cites:
            continue
        cs = ctrl.get("current_state", {})
        evid = "<br>".join(f"`{e}`" for e in (ctrl.get("evidence_artifact") or [])[:3])
        lines.append(
            f"| `{ctrl['id']}` | {ctrl['title']} | "
            f"{', '.join(cites)} | {cs.get('status', '?')} | {evid} |"
        )
    return "\n".join(lines) + "\n"


def render_traceability_csv(ucf: dict) -> str:
    buf = io.StringIO()
    # LF terminator matches the repo line-ending policy (mixed-line-ending hook).
    w = csv.writer(buf, lineterminator="\n")
    w.writerow([
        "ucf_id", "title", "iec_62304_section", "iec_81001_5_1_section",
        "implementation_ref", "test_procedure", "evidence", "status",
    ])
    for ctrl in ucf.get("controls", []):
        fw = ctrl.get("frameworks", {})
        if not (fw.get("iec_62304") or fw.get("iec_81001_5_1")):
            continue
        cs = ctrl.get("current_state", {})
        w.writerow([
            ctrl["id"], ctrl["title"],
            "; ".join(fw.get("iec_62304", []) or []),
            "; ".join(fw.get("iec_81001_5_1", []) or []),
            "; ".join(cs.get("references", []) or []),
            (ctrl.get("test_procedure") or "").replace("\n", " ").strip()[:200],
            "; ".join(ctrl.get("evidence_artifact") or [])[:200],
            cs.get("status", "?"),
        ])
    return buf.getvalue()


def render_iso27001_soa(ucf: dict) -> str:
    a_to_ucf: dict[str, list[dict]] = {}
    for ctrl in ucf.get("controls", []):
        for a_id in ctrl.get("frameworks", {}).get("iso_27001", []) or []:
            a_to_ucf.setdefault(a_id, []).append(ctrl)
    lines = [
        "# ISO/IEC 27001:2022 — Statement of Applicability",
        "",
        "> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml`. **Do not edit by hand.**",
        "",
        "Per ISO/IEC 27001:2022 §6.1.3.d. For each Annex A control (5/6/7/8 themes, 93 controls), the applicability decision is recorded with the implementing UCF control(s) and current status.",
        "",
        "Applicability legend: **Y** applicable | **N** not applicable (with rationale) | **(planned)** applicable but not yet implemented",
        "",
        "## Annex A coverage",
        "",
        "| A id | Title | UCF impl | Status | Applicability |",
        "|---|---|---|---|---|",
    ]

    def sort_key(s: str):
        try:
            return tuple(int(p) for p in s.replace("A.", "").split("."))
        except Exception:
            return (999,)

    for a_id in sorted(a_to_ucf.keys(), key=sort_key):
        ucf_ids = ", ".join(sorted({c["id"] for c in a_to_ucf[a_id]}))
        statuses = [c.get("current_state", {}).get("status", "?") for c in a_to_ucf[a_id]]
        if "implemented" in statuses and all(s == "implemented" for s in statuses):
            status = "implemented"
        elif "implemented" in statuses or "partial" in statuses:
            status = "partial"
        elif statuses and all(s == "n/a" for s in statuses):
            status = "n/a"
        else:
            status = "gap"
        lines.append(f"| {a_id} | (see UCF) | {ucf_ids} | {status} | Y |")
    lines += [
        "",
        "## Annex A controls not addressed by UCF (as of this generation)",
        "",
        "These ISO 27001:2022 Annex A controls have no UCF citation. Either the control is not applicable to NexusAI OS scope (justify below) or the UCF needs an entry. Items below should be reviewed at the next quarterly UCF revision and either added to UCF (with implementation plan) or formally documented as not-applicable in this section with rationale.",
        "",
        "(Auditors: see ISO 27001:2022 §6.1.3.d — every Annex A control must have an explicit applicability decision. The UCF-driven approach above covers the controls explicitly cited; controls not cited fall into one of two states above.)",
        "",
    ]
    return "\n".join(lines) + "\n"


def render_treatment_plan(risks: dict) -> str:
    lines = [
        "# Risk Treatment Plan",
        "",
        "> Auto-generated from `docs/compliance/risks.yaml`. **Do not edit by hand.**",
        "",
        "Generated for ISO 27001 §6.1.3.e and ISO/IEC 27005 risk-treatment evidence.",
        "",
        "| Risk | Treatment | Controls planned | Owner | Target | Status |",
        "|---|---|---|---|---|---|",
    ]
    for r in risks.get("risks", []):
        lines.append(
            f"| `{r['id']}` {r['title']} | {r.get('treatment', '?')} "
            f"| {', '.join(r.get('controls_planned', []) or []) or '—'} "
            f"| {r.get('owner', '?')} | {r.get('target_date', '?')} | {r.get('status', '?')} |"
        )
    return "\n".join(lines) + "\n"



def render_status_summary(ucf: dict) -> str:
    """Control-status table spliced into READINESS_ASSESSMENT.md so its
    counts can never again drift from the YAML (it said 27/44 implemented
    while the YAML said 31/44 — medical-protocols-compliance-17)."""
    controls = ucf.get("controls", [])
    total = len(controls)
    counts: dict[str, int] = {}
    for c in controls:
        s = c.get("current_state", {}).get("status", "gap")
        counts[s] = counts.get(s, 0) + 1
    reviewed = ucf.get("meta", {}).get("reviewed", "?")
    lines = [
        f"Control status generated from `docs/compliance/UCF_CONTROLS.yaml` (reviewed {reviewed}) by `tools/compliance/ucf_export.py --emit`.",
        "",
        "| Status | Controls | Share |",
        "|---|---:|---:|",
    ]
    for s in ("implemented", "partial", "gap", "n/a"):
        n = counts.get(s, 0)
        share = round(100 * n / total) if total else 0
        lines.append(f"| {s} | {n} | {share}% |")
    lines.append(f"| **total** | **{total}** | |")
    return "\n".join(lines)


GENERATED_BLOCKS: tuple[tuple[str, str, Callable[[dict], str]], ...] = (
    ("docs/compliance/READINESS_ASSESSMENT.md", "ucf-status-summary", render_status_summary),
)

def render_views(ucf: dict, risks: dict) -> dict[str, str]:
    views = {rel: render_per_framework(ucf, key, header) for key, header, rel in FRAMEWORK_VIEWS}
    views["docs/compliance/IEC62304_TRACEABILITY.csv"] = render_traceability_csv(ucf)
    views["docs/compliance/RISK_TREATMENT_PLAN.md"] = render_treatment_plan(risks)
    views["docs/compliance/ISO27001_SOA.md"] = render_iso27001_soa(ucf)
    # Exactly one trailing newline (2026-10-01): pre-commit's end-of-file-fixer
    # rewrites anything else, and a committed view must equal a fresh render.
    return {rel: text.rstrip("\n") + "\n" for rel, text in views.items()}


def splice_block(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i = text.find(begin)
    j = text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def render_generated_blocks(ucf: dict, root: Path) -> tuple[dict[str, str], list[str]]:
    rendered: dict[str, str] = {}
    errors: list[str] = []
    for rel, name, renderer in GENERATED_BLOCKS:
        current = rendered.get(rel)
        if current is None:
            path = root / rel
            current = path.read_text() if path.exists() else ""
        spliced = splice_block(current, name, renderer(ucf))
        if spliced is None:
            errors.append(f"{rel}: missing '<!-- BEGIN GENERATED: {name} -->' / "
                          f"'<!-- END GENERATED: {name} -->' markers")
            continue
        rendered[rel] = spliced
    return rendered, errors


def emit_views(ucf: dict, risks: dict, root: Path) -> list[str]:
    views = render_views(ucf, risks)
    blocks, errors = render_generated_blocks(ucf, root)
    if errors:
        return errors
    views.update(blocks)
    for rel, text in views.items():
        (root / rel).write_text(text)
    return []


# ── rule: views ─────────────────────────────────────────────────────────────

def check_generated_views(ucf: dict, risks: dict, root: Path) -> list[str]:
    errors: list[str] = []
    expected = render_views(ucf, risks)
    blocks, block_errors = render_generated_blocks(ucf, root)
    errors.extend(block_errors)
    expected.update(blocks)
    for rel, text in sorted(expected.items()):
        path = root / rel
        if not path.exists():
            errors.append(f"{rel}: generated view missing — run: python3 tools/compliance/ucf_export.py --emit")
        elif path.read_text() != text:
            errors.append(f"{rel}: differs from a fresh render of UCF_CONTROLS.yaml/risks.yaml "
                          "(hand edit or stale emit) — run: python3 tools/compliance/ucf_export.py --emit")
    return errors


# ── rule: ids ───────────────────────────────────────────────────────────────

def check_control_id_citations(ucf_ids: set[str], root: Path) -> list[str]:
    errors: list[str] = []
    rels = list(CONTROL_CITING_DOCS)
    for pattern in CONTROL_CITING_GLOBS:
        rels.extend(sorted(str(p.relative_to(root)) for p in root.glob(pattern)))
    for rel in rels:
        path = root / rel
        if not path.exists():
            continue
        for lineno, line in enumerate(path.read_text().splitlines(), 1):
            for m in CONTROL_ID_RE.finditer(line):
                token = m.group(1)
                if token in ucf_ids or token.split("-")[0] in NON_CONTROL_ID_PREFIXES:
                    continue
                errors.append(f"{rel}:{lineno}: cites '{token}', which is not a control in UCF_CONTROLS.yaml")
    return errors


# ── rule: riskxref ──────────────────────────────────────────────────────────

def check_risk_xref(risks: dict, root: Path) -> list[str]:
    path = root / RISK_FILE_REL
    if not path.exists():
        return []
    by_id = {r.get("id"): r for r in risks.get("risks", [])}
    errors: list[str] = []
    for m in RISK_XREF_ROW_RE.finditer(path.read_text()):
        rid, title, flag = m.group(1), m.group(2).strip(), m.group(3)
        risk = by_id.get(rid)
        if risk is None:
            errors.append(f"{RISK_FILE_REL}: §10 cites {rid}, which is not in risks.yaml")
            continue
        if title != str(risk.get("title", "")).strip():
            errors.append(f"{RISK_FILE_REL}: §10 {rid} title '{title}' != risks.yaml '{risk.get('title')}'")
        want = bool(risk.get("patient_safety", False))
        if (flag.strip("*") == "true") != want:
            errors.append(f"{RISK_FILE_REL}: §10 {rid} patient_safety column '{flag}' != risks.yaml {want}")
    return errors


def run_rules(selected: set[str], ucf: dict, risks: dict, root: Path) -> list[str]:
    ucf_ids = {c["id"] for c in ucf.get("controls", [])}
    errors: list[str] = []
    if "status" in selected:
        errors += check_status_consistency(ucf)
    if "evidence" in selected:
        errors += check_evidence_paths(ucf, root)
    if "dupkeys" in selected:
        errors += check_duplicate_keys(root)
    if "views" in selected:
        errors += check_generated_views(ucf, risks, root)
    if "ids" in selected:
        errors += check_control_id_citations(ucf_ids, root)
    if "riskxref" in selected:
        errors += check_risk_xref(risks, root)
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true", help="validate only, do not emit")
    p.add_argument("--emit", action="store_true", help="generate cross-walk views")
    p.add_argument("--strict", action="store_true", help="run every strict rule")
    p.add_argument("--rule", action="append", choices=RULES, default=[],
                   help="run only the named strict rule (repeatable)")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    root = args.root

    ucf = load_yaml(root / UCF_REL)
    risks = load_yaml(root / RISKS_REL)
    ucf_ids = {c["id"] for c in ucf.get("controls", [])}

    # 2026-09-29: every strict rule is on by default; --rule narrows the set
    # for debugging, --strict is kept as an accepted no-op for old callers.
    selected = set(args.rule) if args.rule else set(RULES)
    if args.emit:
        selected.discard("views")  # about to regenerate them
    errors = validate_ucf(ucf, root) + validate_risks(risks, ucf_ids)
    errors += run_rules(selected, ucf, risks, root)
    if errors:
        print("UCF validation errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1

    if args.emit:
        emit_errors = emit_views(ucf, risks, root)
        if emit_errors:
            print("UCF emit errors:", file=sys.stderr)
            for e in emit_errors:
                print(f"  {e}", file=sys.stderr)
            return 1
        print("Emitted cross-walk views.")
    else:
        rules = ", ".join(sorted(selected)) or "baseline"
        print(f"OK: {len(ucf_ids)} controls, {len(risks.get('risks', []))} risks validated ({rules}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
