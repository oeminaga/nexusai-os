#!/usr/bin/env python3
"""Host tests for tools/sign_sandbox_manifest.py (2026-11-04, UCF SBX-001).

The signer produces the NSMF v1 manifest that grants a Wasm app (or a
script) its capabilities on the device.  The layout must match
src/kernel/sandbox/manifest.rs byte for byte, and the capability names must
map to the bit order of `Capability` in src/kernel/sandbox/capability.rs.
The signature is checked here independently with `cryptography`, not with
the tool's own verify, so a tool that agrees with itself but not with the
device would still fail.
"""
from __future__ import annotations

import hashlib
import pathlib
import re
import struct
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "tools"))
import sign_sandbox_manifest
from sign_ota_manifest import mldsa_verify
from cryptography.hazmat.primitives.serialization import load_pem_private_key

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "sign_sandbox_manifest.py"


def _run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, str(TOOL), *args], capture_output=True, text=True, cwd=REPO)


@unittest.skipUnless(
    subprocess.run(["openssl", "list", "-signature-algorithms"], capture_output=True, text=True).stdout.find("ML-DSA-65") >= 0,
    "OpenSSL >= 3.5 with ML-DSA-65 required",
)
class SignSandboxManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.td = pathlib.Path(self._td.name)
        self.priv = self.td / "k.priv"
        self.pub = self.td / "k.pub.raw"
        self.pq = self.td / "pq.pem"
        self.pqpub = self.td / "pq.pub"
        r = _run("keygen", "--priv-out", str(self.priv), "--pub-out", str(self.pub))
        self.assertEqual(r.returncode, 0, r.stderr)
        r = subprocess.run(
            [sys.executable, str(REPO / "tools" / "sign_ota_manifest.py"),
             "keygen", "--algorithm", "ml-dsa-65", "--out", str(self.pq)],
            capture_output=True, text=True, cwd=REPO,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.module = self.td / "hello.wasm"
        self.module.write_bytes(b"\0asm\x01\0\0\0" + bytes(range(200)))
        self.out = self.td / "hello.nsmf"
        r = _run("sign", "--priv", str(self.priv), "--mldsa-key", str(self.pq), "--script-id", "40", "--version", "3",
                 "--caps", "fs-read,fs-write", "--module", str(self.module), "--out", str(self.out))
        self.assertEqual(r.returncode, 0, r.stderr)

    def tearDown(self) -> None:
        self._td.cleanup()

    def test_layout_matches_kernel_manifest_rs(self) -> None:
        b = self.out.read_bytes()
        self.assertEqual(len(b), 52 + 64 + 3309)
        self.assertEqual(b[0:4], b"NSMF")
        self.assertEqual(struct.unpack_from("<HHIII", b, 4), (2, 0, 3, 40, 0b1100))
        self.assertEqual(b[20:52], hashlib.sha256(self.module.read_bytes()).digest())

    def test_signature_is_ed25519_over_sha256_of_header(self) -> None:
        b = self.out.read_bytes()
        sk = load_pem_private_key(self.priv.read_bytes(), password=None)
        sk.public_key().verify(b[52:116], hashlib.sha256(b[:52]).digest())
        self.assertTrue(mldsa_verify(self.pqpub.read_bytes(), hashlib.sha256(b[:52]).digest(), b[116:]))
        self.assertEqual(len(self.pub.read_bytes()), 32)

    def test_verify_accepts_then_rejects_a_flipped_module_byte(self) -> None:
        r = _run("verify", "--pub", str(self.pub), "--mldsa-pubkey", str(self.pqpub), "--manifest", str(self.out), "--module", str(self.module))
        self.assertEqual(r.returncode, 0, r.stderr)
        data = bytearray(self.module.read_bytes())
        data[-1] ^= 1
        self.module.write_bytes(bytes(data))
        r = _run("verify", "--pub", str(self.pub), "--mldsa-pubkey", str(self.pqpub), "--manifest", str(self.out), "--module", str(self.module))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("hash", r.stderr + r.stdout)

    def test_caps_names_follow_capability_bit_order(self) -> None:
        names = ["network-out", "network-in", "fs-read", "fs-write", "phi-read", "phi-write",
                 "key-export", "audit-write", "rbac-change"]
        for bit, name in enumerate(names):
            out = self.td / f"{name}.nsmf"
            r = _run("sign", "--priv", str(self.priv), "--mldsa-key", str(self.pq), "--script-id", "41", "--version", "1",
                     "--caps", name, "--module", str(self.module), "--out", str(out))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(struct.unpack_from("<I", out.read_bytes(), 16)[0], 1 << bit, name)

    def test_caps_are_exactly_the_kernel_enum(self) -> None:
        # 2026-12-24: a name with a wrong bit would sign another right.
        rs = (REPO / "src/kernel/sandbox/capability.rs").read_text()
        body = re.search(r"pub enum Capability \{(.*?)\n\}", rs, re.S)[1]
        enum = {re.sub(r"(?<!^)(?=[A-Z])", "-", n).lower(): int(v)
                for n, v in re.findall(r"^    ([A-Z]\w*) = (\d+),$", body, re.M)}
        self.assertEqual(sign_sandbox_manifest.CAPS, enum)
        for name, bit in (("records-ask", 14), ("results-send", 15), ("results-unattended", 16),
                          ("records-search", 17)):
            self.assertEqual(enum.get(name), bit)

    def test_unknown_cap_and_zero_script_id_are_refused(self) -> None:
        r = _run("sign", "--priv", str(self.priv), "--mldsa-key", str(self.pq), "--script-id", "40", "--version", "1",
                 "--caps", "fs-everything", "--module", str(self.module), "--out", str(self.out))
        self.assertNotEqual(r.returncode, 0)
        r = _run("sign", "--priv", str(self.priv), "--mldsa-key", str(self.pq), "--script-id", "0", "--version", "1",
                 "--caps", "fs-read", "--module", str(self.module), "--out", str(self.out))
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
