#!/usr/bin/env python3
"""Host tests for tools/py_app.py (2026-12-24, UCF SBX-001).

The tool computes, outside the device, the digest a signed Python app's
manifest carries.  The two FIXTURE constants are also asserted by
`fixtures_match_the_tool` in src/kernel/app_code.rs: if the tool and the
kernel disagree about one byte of the signed text, no signed app starts.
The signatures are checked here with `cryptography`, not with the tool.
"""
from __future__ import annotations

import hashlib
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
import py_app  # noqa: E402
from sign_ota_manifest import mldsa_keygen, mldsa_verify  # noqa: E402
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey  # noqa: E402
from cryptography.hazmat.primitives.serialization import (  # noqa: E402
    Encoding,
    NoEncryption,
    PrivateFormat,
)

TOOL = REPO / "tools" / "py_app.py"
FIXTURES = REPO / "tests" / "fixtures" / "py_app"
ONE = "910f00b97ef38d162af8222ea70a0e8c1e6884c07c7f5879694930fbd60d2a16"
WARD = "27edd27f232818fdc81efd0c31acbb7b825a7e56744f31e138be60d202f384a0"
HELPERS = "fe9cdb791daf9474f31f203747ffdab3cb757966327098d569b122e2d9b19c99"


def _run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, str(TOOL), *args], capture_output=True, text=True)


class _Folder(unittest.TestCase):
    def setUp(self) -> None:
        self._td = tempfile.TemporaryDirectory()
        self.td = pathlib.Path(self._td.name)
        self.app = self.td / "ward"
        self.app.mkdir()

    def tearDown(self) -> None:
        self._td.cleanup()

    def put(self, rel: str, data: bytes = b"x\n") -> pathlib.Path:
        p = self.app / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data)
        return p

    def refused(self, word: str) -> None:
        r = _run("digest", str(self.app))
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "")
        self.assertIn(word, r.stderr)
        self.assertNotIn("Traceback", r.stderr)


class DigestTests(_Folder):
    def test_fixtures_match_the_kernel(self) -> None:
        for name, want in (("one", ONE), ("helpers", HELPERS), ("ward", WARD)):
            r = _run("digest", str(FIXTURES / name))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, want + "\n", name)

    def test_data_files_are_outside_the_digest(self) -> None:
        self.put("main.py", b"a")
        before = _run("digest", str(self.app)).stdout
        self.put("settings.json", b"{}")
        self.put("a picture.png", b"x")
        self.assertEqual(_run("digest", str(self.app)).stdout, before)
        text = "nxapp-py-1\nward\nmain.py 1 %s\n" % hashlib.sha256(b"a").hexdigest()
        self.assertEqual(before, hashlib.sha256(text.encode()).hexdigest() + "\n")

    def test_no_main_is_refused(self) -> None:
        self.put("lib/main.py")
        self.refused("main.py")

    def test_file_count_limit(self) -> None:
        self.put("main.py")
        for i in range(63):
            self.put(f"m{i}.py")
        self.assertEqual(_run("digest", str(self.app)).returncode, 0)
        self.put("one_more.py")
        self.refused("64")

    def test_size_limit(self) -> None:
        self.put("main.py", b"#" * (2 * 1024 * 1024 - 1))
        self.put("b.py", b"#")
        self.assertEqual(_run("digest", str(self.app)).returncode, 0)
        self.put("b.py", b"##")
        self.refused("2 MiB")

    def test_bad_paths(self) -> None:
        self.put("main.py")
        for rel in ("a b.py", "a\nb.py", "a\\b.py", "\u00e9.py", "my lib/x.py",
                    "d" * 200 + "/" + "f" * 60 + ".py"):
            p = self.put(rel)
            self.refused("path")
            p.unlink()

    def test_path_length_limit(self) -> None:
        self.put("main.py")
        self.put("d" * 200 + "/" + "f" * 51 + ".py")
        self.assertEqual(_run("digest", str(self.app)).returncode, 0, "255 bytes")
        shutil.rmtree(self.app / ("d" * 200))
        self.put("d" * 200 + "/" + "f" * 52 + ".py")
        self.refused("path")

    def test_symlinks_are_refused(self) -> None:
        self.put("main.py")
        outside = self.td / "outside.py"
        outside.write_bytes(b"x\n")
        for link, target in (("x.py", outside), ("data.json", outside), ("lib", self.td)):
            os.symlink(target, self.app / link)
            self.refused("symlink")
            (self.app / link).unlink()
        real = self.td / "real"
        shutil.move(str(self.app), str(real))
        os.symlink(real, self.app)
        self.refused("symlink")

    def test_folder_name_is_the_app_name(self) -> None:
        for name in ("Ward", "a.b", "a" * 25):
            self.app = self.td / name
            self.app.mkdir(exist_ok=True)
            self.put("main.py")
            self.refused("name")


@unittest.skipUnless(
    "ML-DSA-65" in subprocess.run(["openssl", "list", "-signature-algorithms"],
                                  capture_output=True, text=True).stdout,
    "OpenSSL >= 3.5 with ML-DSA-65 required",
)
class SignTests(_Folder):
    def setUp(self) -> None:
        super().setUp()
        self.put("main.py", b"print(1)\n")
        self.sk = Ed25519PrivateKey.generate()
        self.key = self.td / "k.pem"
        self.key.write_bytes(self.sk.private_bytes(Encoding.PEM, PrivateFormat.PKCS8, NoEncryption()))
        self.pq = self.td / "pq.pem"
        self.pqpub = mldsa_keygen(self.pq, None)
        self.out = self.td / "ward.py.nsmf"

    def sign(self, caps: str = "fs-read,audit-write", script_id: int = 40) -> subprocess.CompletedProcess:
        return _run("sign", str(self.app), "--key", str(self.key), "--pq-key", str(self.pq),
                    "--script-id", str(script_id), "--version", "3", "--caps", caps, "--out", str(self.out))

    def not_signed(self, word: str, **kw) -> None:
        r = self.sign(**kw)
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("py_app:", r.stderr)
        self.assertIn(word, r.stderr)
        self.assertNotIn("Traceback", r.stderr)
        self.assertFalse(self.out.exists())

    def test_manifest_binds_the_digest(self) -> None:
        r = self.sign("fs-read,audit-write")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stderr, "")
        b = self.out.read_bytes()
        self.assertEqual(len(b), 52 + 64 + 3309)
        self.assertEqual(struct.unpack_from("<HHIII", b, 4), (2, 0, 3, 40, (1 << 2) | (1 << 7)))
        digest = _run("digest", str(self.app)).stdout.strip()
        self.assertEqual(b[20:52].hex(), digest)
        header = hashlib.sha256(b[:52]).digest()
        self.sk.public_key().verify(b[52:116], header)
        self.assertTrue(mldsa_verify(self.pqpub, header, b[116:]))

    def test_missing_rights_are_warned_about(self) -> None:
        r = self.sign("fs-write")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("fs-read", r.stderr)
        self.assertIn("audit-write", r.stderr)

    def test_names_of_os_modules_are_warned_about(self) -> None:
        self.put("json.py")  # built into the interpreter
        self.put("lib/audio.py")  # a module of the OS image, also in a folder
        self.put("time/clock.py")  # a package is hidden the same way
        self.put("jsonx.py")
        self.put("data/re.txt")
        r = self.sign("fs-read,audit-write")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.out.exists())
        lines = r.stderr.splitlines()
        self.assertEqual(len(lines), 3, r.stderr)
        for line, (rel, name) in zip(lines, (("json.py", "json"), ("lib/audio.py", "audio"),
                                             ("time/clock.py", "time"))):
            self.assertIn(f"warning: {rel}: ", line)
            self.assertIn(f"`{name}`", line)
            self.assertIn("the OS module", line)

    def test_os_module_names_are_those_of_the_interpreter(self) -> None:
        port = (REPO / "micropython_port" / "nexusai_mp.c").read_text(encoding="utf-8")
        embedded = re.findall(r'^    VMOD(?:_FS_FIRST)?\("(\w+)"', port, re.M)
        native = re.findall(r"^MP_REGISTER_(?:EXTENSIBLE_)?MODULE\(MP_QSTR_(\w+),", port, re.M)
        self.assertGreater(len(embedded), 50)
        self.assertGreater(len(native), 30)
        native = [n for n in native if not n.startswith("_")]
        want = {n for n in embedded if not n.startswith("_")} | set(native)
        want.discard("app")  # an app's own app.py goes first, also in a signed app
        self.assertEqual(py_app.OS_MODULES - py_app.STOCK_MODULES, want - py_app.STOCK_MODULES)

    def test_script_id_range(self) -> None:
        for script_id in (1, 31, 64):
            self.not_signed("32..63", script_id=script_id)
        for script_id in (32, 63):
            self.assertEqual(self.sign(script_id=script_id).returncode, 0)

    def test_what_the_file_system_cannot_hold_is_not_signed(self) -> None:
        # src/kernel/fs.rs: MAX_NAME_LEN 32, MAX_PATH_LEN 192 with the
        # leading "/"; "/sandbox/ward/" is 14 bytes.
        self.put("m" * 29 + ".py")
        self.assertEqual(self.sign().returncode, 0, "a name of 32 bytes")
        self.out.unlink()
        long = self.put("m" * 30 + ".py")
        self.not_signed("32")
        self.assertEqual(_run("digest", str(self.app)).returncode, 0)
        long.unlink()
        folder = "/".join(["d" * 32] * 5) + "/"  # 165 bytes
        self.put(folder + "f" * 10 + ".py")  # 14 + 165 + 13 = 192
        self.assertEqual(self.sign().returncode, 0, "a path of 192 bytes")
        self.out.unlink()
        self.put(folder + "f" * 11 + ".py")
        self.not_signed("192")

    def test_bad_key_file(self) -> None:
        good = self.key.read_bytes()
        for data in (b"no key", b"\xff\x00", good[:60]):
            self.key.write_bytes(data)
            self.not_signed("--key")

    def test_unknown_right_and_bad_folder_write_nothing(self) -> None:
        r = self.sign("fs-read,fly")
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(self.out.exists())
        (self.app / "main.py").unlink()
        r = self.sign("fs-read,audit-write")
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
