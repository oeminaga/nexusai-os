#!/usr/bin/env python3
"""Tests for tools/sign_config.py (KEYS-9, 2026-09-29, C-SIGNEDCONF).

The fixed vector below is ALSO asserted by the Rust host test
`signed_conf_format_tests::python_tool_vector_verifies`, so the Python signer
and the kernel verifier cannot drift apart silently.
"""

from __future__ import annotations

import pathlib
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))
import sign_config  # noqa: E402

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey  # noqa: E402

VECTOR_RECORD_HEX = (
    "4e585343010300000700000000000000f96845ea9232f17a88d200dbbb26a8d0eaee560c68080b5be7f3ce9ed5218d"
    "65a522dc0f4c359e9fe74c9b0d3cd7b40908d109745370ad5698a0bd1121ea1e315900000000000000e17558bd57ad"
    "9d7836b0658f1b898f47e68e0203397768328c409ac02baccb74e3337d101f2e109c83b1446d8d193b6e9db39d359e"
    "04e1288ffe391b3367be07"
)
BODY = b"strict on\nexample.org 1 " + b"ab" * 32 + b"\n"
PATH = "/etc/agentic/server-pins.conf"


def has_mldsa() -> bool:
    try:
        res = subprocess.run(["openssl", "list", "-signature-algorithms"], capture_output=True, text=True)
        return res.returncode == 0 and "ML-DSA-65" in res.stdout
    except FileNotFoundError:
        return False


class SignConfigTests(unittest.TestCase):
    def test_fixed_vector(self) -> None:
        key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
        record = sign_config.sign_detached(BODY, PATH, sign_config.ROLE_TAGS["pin-manifest"], 7, key, None, True)
        self.assertEqual(record.hex(), VECTOR_RECORD_HEX)
        self.assertEqual(
            sign_config.verify_detached(BODY, record, PATH, 3, key.public_key(), None, True), 7
        )

    def test_transplant_and_tamper_rejected(self) -> None:
        key = Ed25519PrivateKey.from_private_bytes(b"\x44" * 32)
        record = sign_config.sign_detached(BODY, PATH, 3, 7, key, None, True)
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY, record, "/etc/zt_cert_scopes.bin", 3, key.public_key(), None, True)
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY + b"x", record, PATH, 3, key.public_key(), None, True)
        with self.assertRaises(ValueError):
            sign_config.verify_detached(BODY, record, PATH, 6, key.public_key(), None, True)

    @unittest.skipUnless(has_mldsa(), "OpenSSL >= 3.5 with ML-DSA-65 required")
    def test_cli_keygen_sign_verify(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            key_path = tmp_path / "k.pem"
            pq_path = tmp_path / "pq.pem"
            conf = tmp_path / "server-pins.conf"
            conf.write_bytes(BODY)
            tool = [sys.executable, str(REPO_ROOT / "tools" / "sign_config.py")]
            subprocess.run(tool + ["keygen", "--out", str(key_path)], check=True)
            self.assertEqual(key_path.stat().st_mode & 0o777, 0o600)
            pub = subprocess.run(
                tool + ["pubkey-hex", "--key", str(key_path)],
                check=True, capture_output=True, text=True,
            ).stdout.strip()
            self.assertEqual(len(pub), 64)
            res = subprocess.run(
                tool + ["sign", "--key", str(key_path), "--file", str(conf),
                        "--device-path", PATH, "--role", "pin-manifest", "--counter", "9"],
                capture_output=True, text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("--mldsa-key", res.stderr)
            subprocess.run(
                [sys.executable, str(REPO_ROOT / "tools" / "sign_ota_manifest.py"),
                 "keygen", "--algorithm", "ml-dsa-65", "--out", str(pq_path)],
                check=True,
            )
            subprocess.run(
                tool + ["sign", "--key", str(key_path), "--mldsa-key", str(pq_path),
                        "--file", str(conf), "--device-path", PATH,
                        "--role", "pin-manifest", "--counter", "9"],
                check=True,
            )
            res = subprocess.run(
                tool + ["verify", "--pubkey-hex", pub, "--mldsa-pubkey", str(tmp_path / "pq.pub"),
                        "--file", str(conf), "--device-path", PATH, "--role", "pin-manifest"],
                capture_output=True, text=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn("counter=9", res.stdout)
            self.assertIn("version=2", res.stdout)


if __name__ == "__main__":
    unittest.main()
