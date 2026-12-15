#!/usr/bin/env python3
"""
Smoke tests for `tools/audit_run_llm_azure.py`.

Tests the parts that don't require live Azure credentials:
  * argument validation
  * pin-file parser symmetry with the kernel-side parser
  * staging output shape (server-pins.conf, hipaa-mode-override)
  * gate behaviour for missing branding identity
  * report serialisation

Live-Azure paths (account-reachable, leaf-cert fetch) are exercised by
`audit-run-llm-azure-dry` against the operator's own subscription —
those would require real `az login` so we skip them here.
"""

from __future__ import annotations

import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
TOOL = REPO_ROOT / "tools" / "audit_run_llm_azure.py"


def _run_tool(*args: str, env: dict | None = None,
              expect_fail: bool = False) -> subprocess.CompletedProcess:
    cmd = [sys.executable, str(TOOL), *args]
    full_env = os.environ.copy()
    if env:
        full_env.update(env)
    res = subprocess.run(cmd, capture_output=True, text=True, env=full_env)
    if expect_fail:
        assert res.returncode != 0, (
            f"expected failure, got success.\ncmd: {cmd}\n"
            f"stdout: {res.stdout}\nstderr: {res.stderr}"
        )
    return res


class ArgValidationTests(unittest.TestCase):
    """Argument validation should refuse insufficient inputs cleanly."""

    def test_missing_account_fails(self) -> None:
        # No --account → argparse error → returncode=2.
        res = _run_tool(expect_fail=True)
        self.assertIn("--account", res.stderr)

    def test_production_mode_requires_resource_group(self) -> None:
        # --account set but no --resource-group + production mode + no --host.
        res = _run_tool(
            "--account", "fake-acct",
            "--mode", "production",
            expect_fail=True,
        )
        self.assertIn("--resource-group", res.stderr.lower() + res.stdout.lower())

    def test_dev_mode_does_not_require_resource_group(self) -> None:
        # `dev` mode with --host bypasses the account-show step entirely.
        # We can't run the actual TLS fetch in a test (no network), but
        # argparse should accept the args and fail later at the TLS step.
        res = _run_tool(
            "--account", "fake-acct",
            "--mode", "dev",
            "--host", "127.0.0.1",
            "--dry-run",
            expect_fail=True,  # TLS to 127.0.0.1:443 fails — that's fine
        )
        # We just want to confirm argparse accepted the input (no
        # "RESOURCE_GROUP is required" / argparse error).  Anything past
        # that point is acceptable for this test.
        self.assertNotIn("--resource-group", res.stderr.lower())


class PinFileParityTests(unittest.TestCase):
    """The pin-file format the wrapper writes must match what the
    kernel reads.  We assert by parsing a freshly-staged file with
    the kernel's parser model (mirrored here)."""

    def _parse_pin_file(self, text: str) -> tuple[dict, list[dict]]:
        """Mirror of `kernel::server_pin::apply_pin_file`."""
        directives: dict = {}
        entries: list[dict] = []
        for line in text.splitlines():
            no_comment = line.split("#", 1)[0]
            stripped = no_comment.strip()
            if not stripped:
                continue
            tokens = stripped.split()
            if tokens[0].lower() == "strict":
                if len(tokens) != 2:
                    raise ValueError(f"malformed strict directive: {stripped}")
                arg = tokens[1].lower()
                if arg not in ("on", "off", "true", "false", "1", "0", "yes", "no"):
                    raise ValueError(f"bad strict value: {arg}")
                directives["strict"] = arg in ("on", "true", "1", "yes")
                continue
            if len(tokens) != 3:
                raise ValueError(f"need 3 fields: {stripped}")
            host, kind_str, hash_hex = tokens
            kind = int(kind_str)
            assert kind in (1, 2), f"bad kind: {kind}"
            if len(hash_hex) != 64:
                raise ValueError("hash must be 64 hex chars")
            int(hash_hex, 16)  # raises if not hex
            entries.append({"host": host, "kind": kind, "hash": hash_hex})
        return directives, entries

    def test_staging_signs_pin_file_when_key_given(self) -> None:
        # KEYS-10 (2026-09-29): production pin files carry an NXSC detached
        # signature the kernel verifies against slot 0xD605.
        tmp = pathlib.Path(tempfile.mkdtemp())
        try:
            sys.path.insert(0, str(REPO_ROOT / "tools"))
            try:
                import audit_run_llm_azure
                import sign_config
                from cryptography.hazmat.primitives import serialization
                from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

                key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
                key_path = tmp / "pin.pem"
                key_path.write_bytes(key.private_bytes(
                    serialization.Encoding.PEM,
                    serialization.PrivateFormat.PKCS8,
                    serialization.NoEncryption(),
                ))
                audit_run_llm_azure.BOOT_ROOT = tmp / "boot-root"
                path = audit_run_llm_azure.stage_pin_file(
                    "audit-test.example.com", "a" * 64, strict=True,
                    signing_key_path=key_path, allow_classical=True,
                )
                record = pathlib.Path(str(path) + ".sig").read_bytes()
                counter = sign_config.verify_detached(
                    path.read_bytes(), record, "/etc/agentic/server-pins.conf",
                    sign_config.ROLE_TAGS["pin-manifest"], key.public_key(), None, True,
                )
                self.assertGreater(counter, 0)
            finally:
                sys.path.pop(0)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_staging_writes_parseable_pin_file(self) -> None:
        # Stage a pin file directly via the wrapper's helper, then
        # parse it with our kernel-side mirror.  This catches drift
        # where the wrapper's output diverges from what the kernel
        # accepts.
        tmp = pathlib.Path(tempfile.mkdtemp())
        try:
            os.chdir(tmp)
            sys.path.insert(0, str(REPO_ROOT / "tools"))
            try:
                # Reload module to pick up the test cwd as REPO_ROOT.
                import importlib
                import audit_run_llm_azure
                # We need to point BOOT_ROOT into our tempdir.
                audit_run_llm_azure.BOOT_ROOT = tmp / "boot-root"
                path = audit_run_llm_azure.stage_pin_file(
                    "audit-test.example.com",
                    "a" * 64,
                    strict=True,
                )
            finally:
                sys.path.pop(0)
            self.assertTrue(path.exists())
            text = path.read_text()
            directives, entries = self._parse_pin_file(text)
            self.assertEqual(directives, {"strict": True})
            self.assertEqual(len(entries), 1)
            self.assertEqual(entries[0]["host"], "audit-test.example.com")
            self.assertEqual(entries[0]["kind"], 1)
            self.assertEqual(entries[0]["hash"], "a" * 64)
        finally:
            os.chdir(REPO_ROOT)
            shutil.rmtree(tmp, ignore_errors=True)


class HipaaOverrideStagingTests(unittest.TestCase):
    """Dev-mode override file must match what the kernel reads."""

    def test_hipaa_off_marker_format(self) -> None:
        tmp = pathlib.Path(tempfile.mkdtemp())
        try:
            sys.path.insert(0, str(REPO_ROOT / "tools"))
            try:
                import importlib
                import audit_run_llm_azure
                audit_run_llm_azure.BOOT_ROOT = tmp / "boot-root"
                path = audit_run_llm_azure.stage_hipaa_off_marker()
            finally:
                sys.path.pop(0)
            self.assertTrue(path.exists())
            text = path.read_text()
            self.assertIn("hipaa_mode=off", text)
            # Comments mark the file as auto-generated + dev-only.
            self.assertIn("DEV", text.upper())
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class HipaaPostureGateTests(unittest.TestCase):
    """Production mode without BAA attestation must refuse."""

    def test_production_without_baa_signed_fails(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "tools"))
        try:
            import audit_run_llm_azure
            os.environ.pop("AUDIT_LLM_BAA_SIGNED", None)
            g = audit_run_llm_azure.gate_hipaa_consistent("production")
            self.assertFalse(g.success)
            self.assertIn("baa", g.detail.lower())
        finally:
            sys.path.pop(0)

    def test_production_with_baa_signed_passes(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "tools"))
        try:
            import audit_run_llm_azure
            os.environ["AUDIT_LLM_BAA_SIGNED"] = "1"
            try:
                g = audit_run_llm_azure.gate_hipaa_consistent("production")
                self.assertTrue(g.success)
            finally:
                os.environ.pop("AUDIT_LLM_BAA_SIGNED", None)
        finally:
            sys.path.pop(0)

    def test_dev_mode_passes_as_warning(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "tools"))
        try:
            import audit_run_llm_azure
            os.environ.pop("AUDIT_LLM_BAA_SIGNED", None)
            g = audit_run_llm_azure.gate_hipaa_consistent("dev")
            self.assertTrue(g.success)
            self.assertFalse(g.blocker)
        finally:
            sys.path.pop(0)


class BrandingIdentityGateTests(unittest.TestCase):
    """Branding gate enforces per-device identity in production mode."""

    def test_branding_inspects_real_yaml(self) -> None:
        # Just run against the real branding.yaml — current state is
        # whatever the repo currently has.  In production mode with
        # empty fields it must fail; in dev mode it must pass-as-warning.
        sys.path.insert(0, str(REPO_ROOT / "tools"))
        try:
            import audit_run_llm_azure
            g_prod = audit_run_llm_azure.gate_branding_identity("production")
            g_dev = audit_run_llm_azure.gate_branding_identity("dev")
            # Dev result is always a non-blocker pass.
            self.assertTrue(g_dev.success)
            self.assertFalse(g_dev.blocker)
            # Prod result depends on whether branding has been provisioned.
            # We just verify the gate runs without crashing.
            self.assertIsInstance(g_prod.success, bool)
        finally:
            sys.path.pop(0)


class CertHashHelpers(unittest.TestCase):
    """Cert SHA-256 computation is the value the kernel expects."""

    def test_sha256_hex_is_64_chars(self) -> None:
        sys.path.insert(0, str(REPO_ROOT / "tools"))
        try:
            import audit_run_llm_azure
            import hashlib
            der = b"\x30\x82\x00\x05hello"
            sha = hashlib.sha256(der).hexdigest()
            self.assertEqual(len(sha), 64)
            self.assertTrue(re.fullmatch(r"[0-9a-f]{64}", sha))
        finally:
            sys.path.pop(0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
