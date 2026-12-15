#!/usr/bin/env python3
"""Host tests for tools/docs/doc_truth.py (TRUTH, 2026-09-29).

Every check runs against a throw-away repo root so the tests do not depend
on the state of the real docs. Frameworks: IEC 62304 §5.8.8, ISO 13485 §4.2.4.
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "docs"))
import doc_truth  # noqa: E402


class Root:
    def __init__(self, files: dict[str, str]):
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name)
        for rel, text in files.items():
            self.write(rel, text)

    def write(self, rel, text):
        p = self.path / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()


class StaleClaims(unittest.TestCase):
    def setUp(self):
        self._stale, self._req = doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS

    def tearDown(self):
        doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS = self._stale, self._req

    def test_stale_claim_regression_fails(self):
        doc_truth.STALE_CLAIMS = [("SECURITY.md", r"No DNS support", "documentation-dx-04")]
        doc_truth.REQUIRED_CLAIMS = []
        with Root({"SECURITY.md": "ok\n| No DNS support | x |\n"}) as r:
            errs = doc_truth.check_stale_claims(r.path)
        self.assertEqual(len(errs), 1)
        self.assertTrue(errs[0].startswith("SECURITY.md:2: corrected claim re-introduced (documentation-dx-04)"), errs)

    def test_required_claim_missing_fails(self):
        doc_truth.STALE_CLAIMS = []
        doc_truth.REQUIRED_CLAIMS = [("HANDBOOK.md", r"_audit\.export\(", "audit-logging-observability-12")]
        with Root({"HANDBOOK.md": "Use `audit tail`.\n"}) as r:
            errs = doc_truth.check_stale_claims(r.path)
            self.assertEqual(len(errs), 1)
            r.write("HANDBOOK.md", "Use `_audit.export(n)`.\n")
            self.assertEqual(doc_truth.check_stale_claims(r.path), [])


class MakeTargets(unittest.TestCase):
    def test_make_target_missing_fails(self):
        files = {
            "Makefile": "KERNEL_PROFILE ?= debug\nbuild:\n\t@echo b\nimage-%: build\n\t@echo i\n",
            "HANDBOOK.md": "Run `make build` then `make test-host`.\n"
                           "To make the image run `make image-orangepi-5b` or `make flash-<board>`.\n"
                           "```sh\nmake -C micropython_port all\n# make it pass\ncd openssl && sudo make install\n```\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_make_targets(r.path)
        self.assertEqual(errs, ["HANDBOOK.md:1: `make test-host` — no such Makefile target"])


class PrivatePaths(unittest.TestCase):
    def test_private_path_fails(self):
        files = {
            "HANDBOOK.md": "Memory files in `~/.claude/projects/-Users-x-OS/memory/`\n",
            "docs/ondevice_handbook/a.md": "see [/memories/p.md](/memories/p.md)\n",
            "docs/agent-resources/b.md": "clean\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_private_paths(r.path)
        self.assertEqual(len(errs), 2, errs)
        self.assertTrue(errs[0].startswith("HANDBOOK.md:1:"), errs)


class Links(unittest.TestCase):
    def test_broken_link_fails(self):
        files = {
            "README.md": "[ok](docs/a.md) [web](https://x.org) [anchor](#top) [bad](docs/missing.md)\n"
                         "```\n[fenced](nope.md)\n```\n",
            "docs/a.md": "[up](../README.md#x) [abs](/memories/p.md)\n",
            "docs/superpowers/plans/p.md": "[ignored](../../nothing.md)\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_links(r.path)
        self.assertEqual(sorted(errs), [
            "README.md:1: broken link docs/missing.md",
            "docs/a.md:1: broken link /memories/p.md",
        ])


class GrpcPaths(unittest.TestCase):
    def test_grpc_path_not_served_fails(self):
        files = {
            "src/kernel/grpc.rs": 'const A: &[u8] = b"/nexusai.device.v1.DeviceInfo/GetStatus";\n',
            "README.md": "- `/nexusai.device.v1.DeviceInfo/GetStatus`\n- `/root.device.v1.DeviceInfo/GetStatus`\n",
            "docs/MGMT_CHANNELS.md": "### Planned RPCs\n| `/nexusai.ota.v1/Stage` | x |\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_grpc_paths(r.path)
        self.assertEqual(errs, ["README.md:2: gRPC path /root.device.v1.DeviceInfo/GetStatus is not served by src/kernel/grpc.rs"])


class OpenApi(unittest.TestCase):
    YAML = ("openapi: 3.1.0\ninfo:\n  title: t\n  version: 1.0.0\n  x-nexusai-served: false\n"
            "paths:\n  /a:\n    get: {}\n  /b:\n    x-status: planned\n    post: {}\n  /c:\n    post: {}\n")

    def _files(self, json_text):
        return {
            "docs/api/openapi.yaml": self.YAML,
            "docs/api/openapi.json": json_text,
            "src/kernel/mgmt_api.rs": 'let r = &[(b"GET", b"/a")];\npub fn init() {}\n',
            "src/main.rs": "fn kmain() {}\n",
        }

    def test_openapi_drift_and_planned_paths(self):
        import yaml
        good = json.dumps(yaml.safe_load(self.YAML), indent=2) + "\n"
        with Root(self._files(good)) as r:
            errs = doc_truth.check_openapi(r.path)
            self.assertEqual(errs, ["docs/api/openapi.yaml: path /c is not in the mgmt_api.rs route table and lacks `x-status: planned`"])
            r.write("docs/api/openapi.json", "{}\n")
            self.assertIn("docs/api/openapi.json differs from docs/api/openapi.yaml — run: python3 tools/docs/doc_truth.py --emit",
                          doc_truth.check_openapi(r.path))
            r.write("src/main.rs", "fn kmain() { kernel::mgmt_api::init(); }\n")
            errs = doc_truth.check_openapi(r.path)
            self.assertTrue(any("x-nexusai-served" in e for e in errs), errs)

    def test_emit_writes_openapi_json(self):
        with Root(self._files("{}\n")) as r:
            doc_truth.emit(r.path)
            import yaml
            self.assertEqual(json.loads((r.path / "docs/api/openapi.json").read_text()), yaml.safe_load(self.YAML))


class FfiAttrs(unittest.TestCase):
    C = ("static const mp_rom_map_elem_t agent_module_globals_table[] = {\n"
         "    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__agent) },\n"
         "    { MP_ROM_QSTR(MP_QSTR_run), MP_ROM_PTR(&agent_run_obj) },\n};\n"
         "MP_REGISTER_MODULE(MP_QSTR__agent, mp_module_agent);\n")

    def test_ffi_attr_missing_fails(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/agent-resources/recipes.md": "_agent.run('x')\n_agent.record_action(1)\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
        self.assertEqual(errs, ["docs/agent-resources/recipes.md:2: _agent.record_action is not registered in micropython_port/nexusai_mp.c"])

    def test_ffi_module_missing_fails(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/python_api/cellular.md": "- **Native FFI:** `_cellular` (modem)\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
        self.assertEqual(errs, ["docs/python_api/cellular.md:1: FFI module _cellular is not registered in micropython_port/nexusai_mp.c"])

    def test_attr_of_unregistered_module_fails(self):
        # TRUTH final review I2 (2026-10-01): `_cellular.chipset()` passed
        # because only attributes of REGISTERED modules were checked.
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "micropython_port/cam.py": "import _agent as _ag\n",
                 "docs/python_api/cellular.md": "the kernel's `_cellular` native module\n_cellular.chipset()\n_ag.run('x')\n_ag.nope()\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
        self.assertEqual(errs, [
            "docs/python_api/cellular.md:2: FFI module _cellular is not registered in micropython_port/nexusai_mp.c",
            "docs/python_api/cellular.md:4: _ag.nope is not registered in micropython_port/nexusai_mp.c",
        ])

    def test_ffi_block_emit_and_drift(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/agent-resources/kernel-api.md": "intro\n<!-- BEGIN GENERATED: ffi-surface -->\nold\n<!-- END GENERATED: ffi-surface -->\n",
                 "docs/api/openapi.yaml": "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths: {}\n",
                 "docs/api/openapi.json": "{}\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
            self.assertIn("docs/agent-resources/kernel-api.md: generated ffi-surface block is stale — run: python3 tools/docs/doc_truth.py --emit", errs)
            doc_truth.emit(r.path)
            self.assertIn("| `_agent` | `run` |", (r.path / "docs/agent-resources/kernel-api.md").read_text())
            self.assertEqual(doc_truth.check_ffi_attrs(r.path), [])


class SiemSchema(unittest.TestCase):
    def test_siem_unknown_action_fails(self):
        files = {
            "src/kernel/audit.rs": "pub enum AuditAction {\n    AuthAttempt = 0,\n    AuthFailure = 2,\n}\n",
            "src/kernel/logging.rs": "macro_rules! klog_real { () => {} }\n",
            "docs/compliance/SIEM_ALERT_RULES.md": 'action=AuthFailure\n"action": "KeyExport"\nuse `klog_info!` and `format!`\n',
        }
        with Root(files) as r:
            errs = doc_truth.check_siem_schema(r.path)
        self.assertEqual(errs, [
            "docs/compliance/SIEM_ALERT_RULES.md:2: action 'KeyExport' is not an AuditAction variant",
            "docs/compliance/SIEM_ALERT_RULES.md:3: macro 'klog_info!' does not exist in src/",
        ])


class SiemRuleTables(unittest.TestCase):
    def test_rule_rows_must_name_real_actions(self):
        # TRUTH final review I3 (2026-10-01): rule rows said `Login` although
        # only action=… was checked; AuditResult names stay allowed.
        files = {
            "src/kernel/audit.rs": "pub enum AuditAction {\n    AuthFailure = 2,\n    AuthSuccess = 1,\n}\npub enum AuditResult {\n    Success = 0,\n    Failure = 1,\n}\n",
            "docs/compliance/SIEM_ALERT_RULES.md": "| AUTH-001 | P2 | ≥5 `Failure` results on `Login` action |\n| AUTH-003 | P3 | `role=Admin` `AuthSuccess` off-hours |\n| AUTH-009 | P3 | `Login Success` |\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_siem_schema(r.path)
        self.assertEqual(errs, [
            "docs/compliance/SIEM_ALERT_RULES.md:1: rule cites `Login`, which is not an AuditAction or AuditResult variant",
            "docs/compliance/SIEM_ALERT_RULES.md:3: rule cites `Login Success`, which is not an AuditAction or AuditResult variant",
        ])


class Version(unittest.TestCase):
    def test_version_identity(self):
        files = {
            "Cargo.toml": '[package]\nname = "nexusai"\nversion = "0.7.0"\n\n[dependencies]\nx = { version = "1" }\n',
            "CHANGELOG.md": "# Changelog\n\n## [0.6.1] — 2026-06-01\n",
            "branding.yaml": 'version: "1.0"\nfirmware_version: "DigiCyst-1.0.0-medical"\n',
        }
        with Root(files) as r:
            errs = doc_truth.check_version(r.path)
            self.assertEqual(len(errs), 3, errs)
            r.write("CHANGELOG.md", "# Changelog\n\n## [0.7.0] — Unreleased\n\n## [0.6.1] — 2026-06-01\n")
            r.write("branding.yaml", 'version: "{cargo_version}"\nfirmware_version: "DigiCyst-{cargo_version}-medical"\n')
            self.assertEqual(doc_truth.check_version(r.path), [])


class Main(unittest.TestCase):
    def test_main_exit_codes(self):
        with Root({"SECURITY.md": "No DNS support\n"}) as r:
            saved = doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS
            try:
                doc_truth.STALE_CLAIMS = [("SECURITY.md", r"No DNS support", "documentation-dx-04")]
                doc_truth.REQUIRED_CLAIMS = []
                self.assertEqual(doc_truth.main(["--check", "--only", "stale-claims", "--root", str(r.path)]), 1)
                r.write("SECURITY.md", "DNS resolver present\n")
                self.assertEqual(doc_truth.main(["--check", "--only", "stale-claims", "--root", str(r.path)]), 0)
            finally:
                doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS = saved


class LlmVerbs(unittest.TestCase):
    CLI = ('const LLM_HELP: &[(&str, &str)] = &[\n    ("llm status", "runtime state"),\n'
           '    (\n        "llm quant [int8|smooth [on|off]|status]",\n        "quantization paths",\n    ),\n];\n')

    def test_llm_verb_block(self):
        files = {"src/kernel/cli.rs": self.CLI,
                 "docs/architecture/llm-runtime.md": "x\n<!-- BEGIN GENERATED: llm-verbs -->\n<!-- END GENERATED: llm-verbs -->\n",
                 "docs/api/openapi.yaml": "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths: {}\n",
                 "docs/api/openapi.json": "{}\n"}
        with Root(files) as r:
            self.assertEqual(doc_truth.check_llm_verbs(r.path),
                             ["docs/architecture/llm-runtime.md: generated llm-verbs block is stale — run: python3 tools/docs/doc_truth.py --emit"])
            doc_truth.emit(r.path)
            text = (r.path / "docs/architecture/llm-runtime.md").read_text()
            self.assertIn("| `llm quant [int8|smooth [on|off]|status]` | quantization paths |", text.replace("\\|", "|"))
            self.assertEqual(doc_truth.check_llm_verbs(r.path), [])


if __name__ == "__main__":
    unittest.main()
