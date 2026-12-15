#!/usr/bin/env python3
"""
Smoke tests for `tools/provision_device.py`.

Validates the four production-readiness blockers the tool covers:
  * TLS cert + key (self-signed and CA-signed flows)
  * SSH host key
  * FDE seed
  * branding.yaml mutation

Plus operator-facing safety: idempotency refuse, --force overwrite,
revoke-without-confirm refuse, manifest schema, file permissions.

Runs entirely in a tempdir — no repo state is mutated.  Requires
`openssl` and `ssh-keygen` in PATH (same as the tool itself).
"""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
TOOL = REPO_ROOT / "tools" / "provision_device.py"


def _run_tool(*args: str, expect_fail: bool = False) -> subprocess.CompletedProcess:
    cmd = [sys.executable, str(TOOL), *args]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if expect_fail:
        assert res.returncode != 0, (
            f"expected failure, got success.\n"
            f"cmd: {cmd}\nstdout: {res.stdout}\nstderr: {res.stderr}"
        )
    else:
        assert res.returncode == 0, (
            f"unexpected failure.\ncmd: {cmd}\nstdout: {res.stdout}\nstderr: {res.stderr}"
        )
    return res


def _make_test_ca(tmpdir: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path]:
    """Generate a throwaway P-256 CA for ca-signed-flow testing."""
    ca_dir = tmpdir / "ca"
    ca_dir.mkdir()
    ca_cert = ca_dir / "ca.crt"
    ca_key = ca_dir / "ca.key"
    # `bash -c` so we can use process substitution for `openssl ecparam`.
    subprocess.run(
        ["bash", "-c", (
            f"openssl req -x509 "
            f"-newkey ec:<(openssl ecparam -name prime256v1) -nodes "
            f"-keyout {ca_key} -out {ca_cert} -days 30 "
            f"-subj '/CN=Test CA/O=Test'"
        )],
        check=True, capture_output=True,
    )
    return ca_cert, ca_key


def _has_required_tools() -> bool:
    return all(shutil.which(t) for t in ("openssl", "ssh-keygen"))


@unittest.skipUnless(_has_required_tools(),
                     "openssl + ssh-keygen required")
class ProvisionDeviceTests(unittest.TestCase):

    def setUp(self) -> None:
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="prov-test-"))
        self.out_root = self.tmp / "devices"
        self.branding = self.tmp / "branding.yaml"
        # Minimal branding.yaml that has every field the tool needs.
        self.branding.write_text(
            "device_name: \"TEST\"\n"
            "tls_cert_pem: \"\"\n"
            "tls_key_pem: \"\"\n"
            "ca_cert_pem: \"\"\n"
            "ssh_host_key: \"\"\n"
            "fs_key_persistence_strategy: \"ephemeral-random\"\n"
            "fs_key_seed_path: \"\"\n"
        )

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    # ── self-signed flow ──────────────────────────────────────────────────

    def test_self_signed_creates_full_bundle(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "--branding", str(self.branding),
            "self-signed",
            "--serial", "DEV-001", "--hostname", "dev001.example.com",
        )
        bundle = self.out_root / "DEV-001"
        # Every expected file must be present.
        for name in (
            "tls_cert.pem", "tls_key.pem",
            "ssh_host_ed25519", "ssh_host_ed25519.pub",
            "fs_key_seed.bin", "manifest.json",
        ):
            self.assertTrue((bundle / name).exists(),
                            f"missing {name} in self-signed bundle")
        # FDE seed must be exactly 32 bytes.
        self.assertEqual((bundle / "fs_key_seed.bin").stat().st_size, 32)

    def test_self_signed_manifest_schema(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-002", "--hostname", "dev002.example.com",
        )
        m = json.loads((self.out_root / "DEV-002" / "manifest.json").read_text())
        # Mandatory fields (presence + non-empty for hashes).
        for key in ("serial", "hostname", "flow", "generated_at_utc",
                    "tls_cert_sha256", "tls_cert_pin_hex", "tls_key_sha256",
                    "ssh_host_key_sha256", "ssh_host_key_pub_sha256",
                    "fs_seed_sha256", "organization", "validity_days"):
            self.assertIn(key, m)
        self.assertEqual(m["serial"], "DEV-002")
        self.assertEqual(m["flow"], "self-signed")
        # CA cert is None for self-signed.
        self.assertIsNone(m["ca_cert_sha256"])
        # Pin hex matches the leaf-cert SHA-256.
        self.assertEqual(m["tls_cert_pin_hex"], m["tls_cert_sha256"])
        # 64 hex chars (SHA-256 is 32 bytes).
        self.assertEqual(len(m["tls_cert_sha256"]), 64)

    def test_self_signed_cert_has_san(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-003", "--hostname", "device.example.org",
        )
        cert = self.out_root / "DEV-003" / "tls_cert.pem"
        out = subprocess.run(
            ["openssl", "x509", "-in", str(cert), "-text", "-noout"],
            capture_output=True, text=True, check=True,
        ).stdout
        self.assertIn("DNS:device.example.org", out)
        # OpenSSL 3.0 prints "CN = name", later releases "CN=name".
        self.assertIn("CN=device.example.org", out.replace(" = ", "="))

    def test_idempotency_refuses_overwrite(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-004", "--hostname", "dev004.example.com",
        )
        # Second run on same serial without --force must fail.
        res = _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-004", "--hostname", "dev004.example.com",
            expect_fail=True,
        )
        self.assertIn("already exists", res.stderr)

    def test_force_overwrites(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-005", "--hostname", "dev005.example.com",
        )
        first_seed = (self.out_root / "DEV-005" / "fs_key_seed.bin").read_bytes()
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-005", "--hostname", "dev005.example.com",
            "--force",
        )
        second_seed = (self.out_root / "DEV-005" / "fs_key_seed.bin").read_bytes()
        # Same bytes only with cosmic-rays-level probability.
        self.assertNotEqual(first_seed, second_seed)

    # ── input validation ──────────────────────────────────────────────────

    def test_serial_validation_rejects_metacharacters(self) -> None:
        for bad in ("dev/0001", "dev 0001", "dev;rm", "../../etc"):
            _run_tool(
                "--out-root", str(self.out_root),
                "self-signed",
                "--serial", bad, "--hostname", "x.example.com",
                expect_fail=True,
            )

    def test_hostname_validation_rejects_garbage(self) -> None:
        for bad in ("", "a..b", "-bad.example.com", "label_with_underscore"):
            _run_tool(
                "--out-root", str(self.out_root),
                "self-signed",
                "--serial", "DEV-X", "--hostname", bad,
                expect_fail=True,
            )

    # ── branding.yaml update ──────────────────────────────────────────────

    def test_update_branding_rewrites_paths(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "--branding", str(self.branding),
            "self-signed",
            "--serial", "DEV-006", "--hostname", "dev006.example.com",
            "--update-branding",
        )
        text = self.branding.read_text()
        # All four blocker fields must now be non-empty.
        # The new paths are computed relative to REPO_ROOT — for this
        # test we just verify the field is no longer the empty string.
        for line_prefix in (
            "tls_cert_pem:",
            "tls_key_pem:",
            "ssh_host_key:",
            "fs_key_seed_path:",
        ):
            line = next((l for l in text.splitlines()
                         if l.startswith(line_prefix)), None)
            self.assertIsNotNone(line, f"missing {line_prefix} in branding.yaml")
            self.assertNotIn('""', line, f"{line_prefix} still empty: {line}")
        # fs_key_persistence_strategy flips to provisioned-hmac.
        self.assertIn('fs_key_persistence_strategy: "provisioned-hmac"', text)

    # ── ca-signed flow ────────────────────────────────────────────────────

    def test_ca_signed_chain_validates(self) -> None:
        ca_cert, ca_key = _make_test_ca(self.tmp)
        _run_tool(
            "--out-root", str(self.out_root),
            "ca-signed",
            "--serial", "DEV-007", "--hostname", "dev007.example.com",
            "--ca-cert", str(ca_cert),
            "--ca-key", str(ca_key),
        )
        cert = self.out_root / "DEV-007" / "tls_cert.pem"
        # `openssl verify` returns 0 only when chain is valid.
        res = subprocess.run(
            ["openssl", "verify", "-CAfile", str(ca_cert), str(cert)],
            capture_output=True, text=True,
        )
        self.assertEqual(res.returncode, 0,
                         f"chain validation failed:\n{res.stdout}\n{res.stderr}")
        # Manifest carries ca_cert_sha256.
        m = json.loads((self.out_root / "DEV-007" / "manifest.json").read_text())
        self.assertEqual(m["flow"], "ca-signed")
        self.assertIsNotNone(m["ca_cert_sha256"])

    # ── csr + merge flow ─────────────────────────────────────────────────

    def test_csr_then_merge(self) -> None:
        # Step 1: generate CSR.
        _run_tool(
            "--out-root", str(self.out_root),
            "csr",
            "--serial", "DEV-008", "--hostname", "dev008.example.com",
        )
        bundle = self.out_root / "DEV-008"
        self.assertTrue((bundle / "tls.csr").exists())
        self.assertFalse((bundle / "tls_cert.pem").exists())
        # Manifest reflects pending state.
        m = json.loads((bundle / "manifest.json").read_text())
        self.assertEqual(m["flow"], "csr")
        self.assertIsNone(m["tls_cert_sha256"])

        # Step 2: sign the CSR with our test CA, then merge.
        ca_cert, ca_key = _make_test_ca(self.tmp)
        signed = self.tmp / "signed.pem"
        subprocess.run(
            ["openssl", "x509", "-req",
             "-in", str(bundle / "tls.csr"),
             "-CA", str(ca_cert), "-CAkey", str(ca_key),
             "-CAcreateserial", "-days", "30", "-sha256",
             "-out", str(signed)],
            check=True, capture_output=True,
        )
        _run_tool(
            "--out-root", str(self.out_root),
            "merge-cert",
            "--serial", "DEV-008",
            "--cert", str(signed),
        )
        self.assertTrue((bundle / "tls_cert.pem").exists())
        m2 = json.loads((bundle / "manifest.json").read_text())
        self.assertEqual(m2["flow"], "csr-merged")
        self.assertIsNotNone(m2["tls_cert_sha256"])

    # ── revoke flow ───────────────────────────────────────────────────────

    def test_revoke_requires_confirm(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-009", "--hostname", "dev009.example.com",
        )
        bundle = self.out_root / "DEV-009"
        # Without --confirm: refuse + bundle survives.
        _run_tool(
            "--out-root", str(self.out_root),
            "revoke", "--serial", "DEV-009",
            expect_fail=True,
        )
        self.assertTrue(bundle.exists())
        # With --confirm: succeeds and bundle is gone, revoked.log written.
        _run_tool(
            "--out-root", str(self.out_root),
            "revoke", "--serial", "DEV-009", "--confirm",
        )
        self.assertFalse(bundle.exists())
        self.assertTrue((self.out_root / "revoked.log").exists())

    # ── inspect ──────────────────────────────────────────────────────────

    def test_inspect_round_trips_manifest(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-010", "--hostname", "dev010.example.com",
        )
        res = _run_tool(
            "--out-root", str(self.out_root),
            "inspect", "--serial", "DEV-010",
        )
        m = json.loads(res.stdout)
        self.assertEqual(m["serial"], "DEV-010")
        self.assertEqual(m["hostname"], "dev010.example.com")

    # ── permissions ──────────────────────────────────────────────────────

    @unittest.skipIf(os.name == "nt", "POSIX modes only")
    def test_private_keys_are_chmod_600(self) -> None:
        _run_tool(
            "--out-root", str(self.out_root),
            "self-signed",
            "--serial", "DEV-011", "--hostname", "dev011.example.com",
        )
        bundle = self.out_root / "DEV-011"
        for name in ("tls_key.pem", "ssh_host_ed25519", "fs_key_seed.bin"):
            mode = (bundle / name).stat().st_mode & 0o777
            self.assertEqual(mode, 0o600,
                             f"{name} mode={oct(mode)} expected 0o600")


if __name__ == "__main__":
    unittest.main(verbosity=2)
