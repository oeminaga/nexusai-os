#!/usr/bin/env python3
"""Host tests for tools/compliance/ucf_export.py strict rules (TRUTH, 2026-09-29).

Each test builds a throw-away repo root with a minimal UCF + risks YAML and
the files the fixture controls cite, then calls the rule functions with that
root. Frameworks: SOC2 CC4.1, ISO 27001 9.1, IEC 81001-5-1 §9.5.
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "compliance"))
import ucf_export  # noqa: E402


def control(cid="SDLC-900", status="implemented", automation="automated",
            implementation="As built: tools/x.py runs in CI.",
            evidence=("tools/x.py",), test_procedure="Run tools/x.py.",
            notes="", references=("tools/x.py",)):
    return {
        "id": cid, "title": "t", "family": "f", "type": "preventive",
        "owner": "o", "description": "d", "frameworks": {"soc2": ["CC1.1"]},
        "implementation": implementation, "test_procedure": test_procedure,
        "evidence_artifact": list(evidence), "frequency": "continuous",
        "automation_status": automation, "customer_inheritable": False,
        "current_state": {"status": status, "notes": notes,
                          "references": list(references)},
    }


class Repo:
    def __init__(self, controls, risks=None, files=("tools/x.py",)):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        for rel in files:
            p = self.root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("x\n")
        (self.root / "docs/compliance").mkdir(parents=True, exist_ok=True)
        # Task 5 registers a generated block in READINESS_ASSESSMENT.md;
        # fixture repos carry its markers so emit/check work before and after.
        (self.root / "docs/compliance/READINESS_ASSESSMENT.md").write_text(
            "<!-- BEGIN GENERATED: ucf-status-summary -->\n"
            "<!-- END GENERATED: ucf-status-summary -->\n")
        self.ucf = {"meta": {"version": "t", "reviewed": "2026-09-29"},
                    "controls": controls}
        self.risks = {"risks": risks or []}
        (self.root / ucf_export.UCF_REL).write_text(
            yaml.safe_dump(self.ucf, sort_keys=False))
        (self.root / ucf_export.RISKS_REL).write_text(
            yaml.safe_dump(self.risks, sort_keys=False))

    def write(self, rel, text):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def close(self):
        self._tmp.cleanup()


class StatusRule(unittest.TestCase):
    def test_implemented_with_planned_automation_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(automation="planned")]})
        self.assertTrue(any("automation_status is 'planned'" in e for e in errs), errs)

    def test_implemented_with_planned_prose_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(implementation="Planned: src/kernel/x.rs.")]})
        self.assertTrue(any("implementation text still says 'planned'" in e for e in errs), errs)

    def test_planned_evidence_tag_on_implemented_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(evidence=("src/kernel/x.rs (planned)",))]})
        self.assertTrue(any("tagged (planned)" in e for e in errs), errs)

    def test_partial_control_may_say_planned(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(status="partial", automation="planned",
                                  implementation="Planned: more work.")]})
        self.assertEqual(errs, [])


class EvidenceRule(unittest.TestCase):
    def test_missing_evidence_path_fails(self):
        repo = Repo([control(evidence=("tests/integration/mfa_required.rs",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertIn("SDLC-900: evidence_artifact cites missing path tests/integration/mfa_required.rs", errs)
        finally:
            repo.close()

    def test_named_test_topic_must_exist_in_cited_file(self):
        # TRUTH final review I5 (2026-10-01): CR-004 cited "tests/kernel_unit_tests.rs
        # PBKDF2 test cases" — the file exists, the tests never did.
        repo = Repo([control(evidence=("tests/unit.rs PBKDF2 test cases", "tests/unit.rs HMAC test cases"))],
                    files=("tools/x.py",))
        try:
            repo.write("tests/unit.rs", "fn test_hmac_sha256() {}\n")
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertEqual(errs, ["SDLC-900: evidence_artifact cites PBKDF2 tests in tests/unit.rs, which mentions no PBKDF2"])
        finally:
            repo.close()

    def test_planned_missing_path_allowed_on_partial(self):
        repo = Repo([control(status="partial", automation="planned",
                             evidence=("tools/traceability.py (planned)",))])
        try:
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()

    def test_planned_missing_path_rejected_on_implemented(self):
        repo = Repo([control(evidence=("tools/traceability.py (planned)",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("missing path tools/traceability.py" in e for e in errs), errs)
        finally:
            repo.close()

    def test_planned_tag_on_existing_path_fails(self):
        repo = Repo([control(status="partial", automation="planned",
                             evidence=("tools/x.py (planned)",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("tags existing path tools/x.py as (planned)" in e for e in errs), errs)
        finally:
            repo.close()

    def test_brace_expansion_checks_every_alternative(self):
        repo = Repo([control(notes="src/kernel/sandbox/{capability,manifest}.rs")],
                    files=("tools/x.py", "src/kernel/sandbox/capability.rs"))
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertEqual(errs, ["SDLC-900: current_state.notes cites missing path src/kernel/sandbox/manifest.rs"])
        finally:
            repo.close()

    def test_glob_citation_needs_a_match(self):
        repo = Repo([control(evidence=("fuzz/fuzz_targets/*.rs",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("fuzz/fuzz_targets/*.rs" in e for e in errs), errs)
            repo.write("fuzz/fuzz_targets/a.rs", "x")
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()

    def test_build_outputs_are_not_checked(self):
        repo = Repo([control(evidence=("dist/sbom/*/spdx.json",))])
        try:
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()


class DupKeyRule(unittest.TestCase):
    def test_duplicate_key_detected(self):
        repo = Repo([control()])
        try:
            text = (repo.root / ucf_export.UCF_REL).read_text()
            text = text.replace("  frequency: continuous\n",
                                "  frequency: continuous\n  frequency: quarterly\n", 1)
            repo.write(ucf_export.UCF_REL, text)
            errs = ucf_export.check_duplicate_keys(repo.root)
            self.assertTrue(any("duplicate key 'frequency'" in e for e in errs), errs)
        finally:
            repo.close()


class ViewsRule(unittest.TestCase):
    def test_emit_then_check_is_clean(self):
        repo = Repo([control()])
        try:
            self.assertEqual(ucf_export.emit_views(repo.ucf, repo.risks, repo.root), [])
            self.assertEqual(ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root), [])
        finally:
            repo.close()

    def test_views_survive_the_end_of_file_hook(self):
        # 2026-10-01: ISO27001_SOA.md was rendered with a trailing blank line;
        # pre-commit's end-of-file-fixer trimmed it, so the committed SoA could
        # never match a fresh render and the views rule failed forever.
        repo = Repo([control()])
        try:
            for rel, text in ucf_export.render_views(repo.ucf, repo.risks).items():
                self.assertTrue(text.endswith("\n") and not text.endswith("\n\n"), rel)
        finally:
            repo.close()

    def test_status_summary_counts(self):
        ucf = {"meta": {"reviewed": "2026-09-29"},
               "controls": [control(cid="A-001"), control(cid="A-002", status="partial"),
                            control(cid="A-003", status="partial"), control(cid="A-004", status="gap")]}
        body = ucf_export.render_status_summary(ucf)
        self.assertIn("| implemented | 1 | 25% |", body)
        self.assertIn("| partial | 2 | 50% |", body)
        self.assertIn("| gap | 1 | 25% |", body)
        self.assertIn("| **total** | **4** | |", body)
        self.assertIn(("docs/compliance/READINESS_ASSESSMENT.md", "ucf-status-summary",
                       ucf_export.render_status_summary), ucf_export.GENERATED_BLOCKS)

    def test_hand_edited_view_fails(self):
        repo = Repo([control(status="partial", automation="planned")])
        try:
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            view = repo.root / "docs/compliance/COMPLIANCE_SOC2_CONTROLS.md"
            view.write_text(view.read_text().replace("| partial |", "| implemented |"))
            errs = ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root)
            self.assertTrue(any(e.startswith("docs/compliance/COMPLIANCE_SOC2_CONTROLS.md: differs") for e in errs), errs)
        finally:
            repo.close()

    def test_generated_block_markers_missing_fails(self):
        repo = Repo([control()])
        saved = ucf_export.GENERATED_BLOCKS
        try:
            ucf_export.GENERATED_BLOCKS = (("docs/x.md", "demo", lambda u: "body"),)
            repo.write("docs/x.md", "no markers here\n")
            errs = ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root)
            self.assertTrue(any("missing '<!-- BEGIN GENERATED: demo -->'" in e for e in errs), errs)
            repo.write("docs/x.md", "a\n<!-- BEGIN GENERATED: demo -->\nold\n<!-- END GENERATED: demo -->\nb\n")
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            self.assertIn("\nbody\n", (repo.root / "docs/x.md").read_text())
            self.assertEqual(ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root), [])
        finally:
            ucf_export.GENERATED_BLOCKS = saved
            repo.close()

    def test_splice_block(self):
        text = "x\n<!-- BEGIN GENERATED: n -->\nold\n<!-- END GENERATED: n -->\ny\n"
        self.assertEqual(ucf_export.splice_block(text, "n", "new"),
                         "x\n<!-- BEGIN GENERATED: n -->\nnew\n<!-- END GENERATED: n -->\ny\n")
        self.assertIsNone(ucf_export.splice_block("x\n", "n", "new"))


class IdsRule(unittest.TestCase):
    def _run(self, text):
        repo = Repo([control(cid="SDLC-006"), control(cid="LOG-003")])
        try:
            repo.write("docs/compliance/RISK_FILE_14971.md", text)
            return ucf_export.check_control_id_citations({"SDLC-006", "LOG-003"}, repo.root)
        finally:
            repo.close()

    def test_unknown_control_id_fails(self):
        errs = self._run("| H-03 | TEST-001, LOG-003 |\n")
        self.assertEqual(errs, ["docs/compliance/RISK_FILE_14971.md:1: cites 'TEST-001', which is not a control in UCF_CONTROLS.yaml"])

    def test_non_control_tokens_ignored(self):
        self.assertEqual(self._run("HMAC-SHA-256, AES-256, R-007, H-03, R-KEY-001, REQ-CRYPTO-001, IEC62304-CLASS-001, SDLC-006\n"), [])
        # Curve names (ENT added ECDSA P-256 to the crypto statement, 2026-09-29).
        self.assertEqual(self._run("ECDSA over P-256 and P-384\n"), [])

    def test_multisegment_id_is_one_token(self):
        errs = self._run("ACCESS-REVIEW-001\n")
        self.assertEqual(len(errs), 1)
        self.assertIn("'ACCESS-REVIEW-001'", errs[0])


class RiskXrefRule(unittest.TestCase):
    def test_title_and_flag_must_match_risks_yaml(self):
        risks = [{"id": "R-007", "title": "AES key compromise via memory dump (no HSM, no FDE)",
                  "asset": "a", "threat": "t", "vulnerability": "v", "likelihood": 2,
                  "impact": 3, "inherent": 6, "residual": 4, "treatment": "mitigate",
                  "owner": "o", "status": "open", "patient_safety": False}]
        repo = Repo([control()], risks=risks)
        try:
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — RBAC weakness | false | H-02 |\n")
            errs = ucf_export.check_risk_xref(repo.risks, repo.root)
            self.assertTrue(any("title 'RBAC weakness'" in e for e in errs), errs)
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — AES key compromise via memory dump (no HSM, no FDE) | **true** | H-02 |\n")
            errs = ucf_export.check_risk_xref(repo.risks, repo.root)
            self.assertTrue(any("patient_safety column" in e for e in errs), errs)
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — AES key compromise via memory dump (no HSM, no FDE) | false | H-02 |\n")
            self.assertEqual(ucf_export.check_risk_xref(repo.risks, repo.root), [])
        finally:
            repo.close()


class MainEntry(unittest.TestCase):
    def test_strict_check_exit_codes(self):
        repo = Repo([control(automation="planned")])
        try:
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            self.assertEqual(ucf_export.main(["--check", "--root", str(repo.root)]), 1)
            self.assertEqual(ucf_export.main(["--check", "--strict", "--root", str(repo.root)]), 1)
            self.assertEqual(ucf_export.main(["--check", "--rule", "evidence", "--root", str(repo.root)]), 0)
        finally:
            repo.close()


if __name__ == "__main__":
    unittest.main()
