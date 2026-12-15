"""tools/bake_server_pins.py: the offline (`host=<hex>`) path and refusals.

No network: fetched entries are exercised by hand (`make flash
SERVER_ANCHORS=...`), the grammar and the refusals are pinned here.
"""
import subprocess
import sys
from pathlib import Path

TOOL = Path(__file__).resolve().parents[2] / "tools" / "bake_server_pins.py"
HEX = "ab" * 32


def run(tmp_path, *args):
    out = tmp_path / "pins.conf"
    proc = subprocess.run(
        [sys.executable, str(TOOL), "--out", str(out), *args],
        capture_output=True, text=True, check=False,
    )
    return proc, out


def test_given_hashes_become_pin_file_lines(tmp_path):
    proc, out = run(tmp_path, "--anchor", f"api.example.org={HEX}",
                    "--pin", f"10.0.0.5={HEX.upper()} api.example.org={HEX}")
    assert proc.returncode == 0, proc.stderr
    # Anchors first, kind 3; pins kind 1; hex lower-cased; one line each.
    assert out.read_text().splitlines() == [
        f"api.example.org 3 {HEX}",
        f"10.0.0.5 1 {HEX}",
        f"api.example.org 1 {HEX}",
    ]
    assert "CA anchor api.example.org" in proc.stdout


def test_bad_entries_are_refused_and_nothing_is_written(tmp_path):
    for bad in ("h=zz", f"h={'0' * 64}", f"bad_host!={HEX}", f"h:99999={HEX}"):
        proc, out = run(tmp_path, "--pin", bad)
        assert proc.returncode == 1, bad
        assert not out.exists(), bad


def test_strict_directive_cannot_be_smuggled_in(tmp_path):
    # A space list is split into entries; `strict` is then just a host name
    # with no hash, and `off` likewise - neither can produce a directive line.
    proc, out = run(tmp_path, "--pin", f"strict=off h={HEX}")
    assert proc.returncode == 1
    assert not out.exists()
