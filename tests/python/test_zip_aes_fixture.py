"""The committed zip_aes fixture opens in pyzipper (independent AE-2 decoder).

2026-11-16, USB MTP recording export plan 2 Task 1.  The fixture is written
by `NEXUSAI_REGEN_FIXTURES=1 cargo test --test zip_aes_tests` and pinned
byte-exact there; this proves the same bytes are a valid WinZip AES archive.
"""
import os
import subprocess
import sys

import pytest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
FIXTURE = os.path.join(ROOT, "tests", "fixtures", "zip_aes", "hello.zip")
PASS = "abcde-fghjk-mnpqr-stvwx-yz012-34567"


def _run(*args):
    return subprocess.run(
        [sys.executable, os.path.join(ROOT, "tools", "zip_aes_check.py"), FIXTURE, *args],
        capture_output=True,
        text=True,
    )


def test_fixture_decrypts(tmp_path):
    pytest.importorskip("pyzipper", reason="pip install pyzipper")
    plain = tmp_path / "plain"
    plain.write_bytes(b"NexusAI zip_aes fixture\n")
    r = _run(PASS, "--expect-file", str(plain))
    assert r.returncode == 0, r.stderr
    assert "zip_aes_check: hello.txt OK 24 bytes" in r.stdout


def test_wrong_passphrase_refused():
    pytest.importorskip("pyzipper", reason="pip install pyzipper")
    r = _run("abcde-fghjk-mnpqr-stvwx-yz012-34568")
    assert r.returncode == 1
