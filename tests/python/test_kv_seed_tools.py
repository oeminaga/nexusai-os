"""Tests for the Mac KV-seed pipeline: tools/kv_seed_from_serial.py (serial
capture -> region seed) and tools/reserve_kv_region.py --seed (seed -> image).

Host-only pytest file (see HOST_ONLY_TESTS in run_python_tests.sh).
"""

from __future__ import annotations

import hashlib
import importlib.util
import os
import pathlib
import struct
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
SECTOR = 512
REGION = 786_432 * SECTOR


def _load(name: str):
    spec = importlib.util.spec_from_file_location(name, REPO / "tools" / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


seed = _load("kv_seed_from_serial")


def _capture(payload: bytes) -> str:
    lines = [f"KVSEED BEGIN {len(payload)} {hashlib.sha256(payload).hexdigest()}"]
    for i in range(0, len(payload), 96):
        lines.append("KVSEED " + payload[i : i + 96].hex())
    lines.append("KVSEED END")
    return "boot noise\n" + "\n".join(lines) + "\nroot@x ~ % \n"


def test_crc32c_raw_matches_standard_crc32c():
    # Standard CRC-32C("123456789") = 0xE3069283 (init/xorout 0xFFFFFFFF); the
    # kernel's raw hardware form has neither inversion.
    raw = seed.crc32c_raw(b"123456789", 0xFFFFFFFF)
    assert raw ^ 0xFFFFFFFF == 0xE3069283


def test_slot_header_layout_matches_kernel():
    h = seed.slot_header(123456)
    assert h[0:8] == b"NXKVRAW1"
    assert struct.unpack_from("<I", h, 8)[0] == 1
    assert struct.unpack_from("<Q", h, 12)[0] == 123456
    assert struct.unpack_from("<I", h, 20)[0] == seed.crc32c_raw(h[0:20])
    assert len(h) == SECTOR


def test_parse_capture_roundtrip_and_corruption_detected():
    payload = bytes(range(256)) * 7 + b"tail"
    assert seed.parse_capture(_capture(payload)) == payload
    bad = _capture(payload).replace("KVSEED END", "")
    with pytest.raises(SystemExit):
        seed.parse_capture(bad)
    flipped = _capture(payload).replace("KVSEED 00", "KVSEED 01", 1)
    with pytest.raises(SystemExit):
        seed.parse_capture(flipped)


def test_region_then_image_splice(tmp_path):
    payload = b"\xab" * 5000
    log = tmp_path / "cap.log"
    log.write_text(_capture(payload))
    region = tmp_path / "region.bin"
    subprocess.run(
        [sys.executable, str(REPO / "tools/kv_seed_from_serial.py"), "--log", str(log), "--slot", "gui", "--region", str(region)],
        check=True,
        capture_output=True,
    )
    data = region.read_bytes()
    assert len(data) == REGION and data[:SECTOR] == seed.RESERVE
    off = seed.SLOTS["gui"][0] * SECTOR
    assert data[off + SECTOR : off + SECTOR + len(payload)] == payload
    img = tmp_path / "img.bin"
    img.write_bytes(b"x" * 4096)
    subprocess.run(
        [sys.executable, str(REPO / "tools/reserve_kv_region.py"), "--image", str(img), "--seed", str(region)],
        check=True,
        capture_output=True,
    )
    base = (8_388_608 - 786_432) * SECTOR
    assert img.read_bytes()[base : base + REGION] == data


def test_payload_file_from_a_board_is_wrapped_like_a_capture(tmp_path):
    payload = b"KVS1" + b"\x07" * 3000
    f = tmp_path / "snap.bin"
    f.write_bytes(payload)
    region = tmp_path / "r.bin"
    subprocess.run(
        [sys.executable, str(REPO / "tools/kv_seed_from_serial.py"), "--payload", str(f), "--slot", "plain", "--region", str(region)],
        check=True,
        capture_output=True,
    )
    data = region.read_bytes()
    off = seed.SLOTS["plain"][0] * SECTOR
    assert data[off + SECTOR : off + SECTOR + len(payload)] == payload
    assert struct.unpack_from("<Q", data, off + 12)[0] == len(payload)
    bad = tmp_path / "bad.bin"
    bad.write_bytes(b"nope" * 10)
    r = subprocess.run(
        [sys.executable, str(REPO / "tools/kv_seed_from_serial.py"), "--payload", str(bad), "--region", str(region)],
        capture_output=True,
    )
    assert r.returncode == 1


def test_stale_seed_is_refused_and_fresh_seed_is_spliced(tmp_path):
    tool = str(REPO / "tools/reserve_kv_region.py")
    region = tmp_path / "region.bin"
    log = tmp_path / "c.log"
    log.write_text(_capture(b"\x01" * 1000))
    subprocess.run([sys.executable, str(REPO / "tools/kv_seed_from_serial.py"), "--log", str(log), "--region", str(region)], check=True, capture_output=True)
    subprocess.run([sys.executable, tool, "--stamp-seed", str(region), "--pack-lba", "262144"], check=True, capture_output=True)
    img = tmp_path / "i.img"
    img.write_bytes(b"x" * 4096)
    ok = subprocess.run([sys.executable, tool, "--image", str(img), "--seed", str(region)], capture_output=True)
    assert ok.returncode == 0, ok.stderr
    # Tamper with the stamp: now it claims a different prompt.
    import json

    meta = tmp_path / "region.bin.meta.json"
    m = json.loads(meta.read_text())
    m["prompt_sha256"] = "0" * 64
    meta.write_text(json.dumps(m))
    img2 = tmp_path / "i2.img"
    img2.write_bytes(b"x" * 4096)
    bad = subprocess.run([sys.executable, tool, "--image", str(img2), "--seed", str(region)], capture_output=True, text=True)
    assert bad.returncode == 1 and "DIFFERENT agentic seed data" in bad.stderr
    forced = subprocess.run([sys.executable, tool, "--image", str(img2), "--seed", str(region)], capture_output=True, env={**__import__("os").environ, "KV_SEED_ALLOW_STALE": "1"})
    assert forced.returncode == 0


def _stub(bin_dir: pathlib.Path, name: str, body: str) -> None:
    path = bin_dir / name
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)


def test_blocked_seed_run_builds_nothing(tmp_path):
    # 2026-11-02: the lock sat after the build steps, so a `make flash` blocked by
    # a live run still rebuilt the shared kernel and image underneath that run.
    (tmp_path / "tools").mkdir()
    script = tmp_path / "tools" / "gen_kv_seed_mac.sh"
    script.write_text((REPO / "tools" / "gen_kv_seed_mac.sh").read_text())
    lock = tmp_path / ".state" / "gen-kv-seed.lock"
    lock.mkdir(parents=True)
    (lock / "pid").write_text(str(os.getpid()))
    (tmp_path / "primary.nxllm").write_bytes(b"x")
    (tmp_path / "planner.nxllm").write_bytes(b"x")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    built = tmp_path / "built"
    _stub(bin_dir, "uname", "echo Darwin")
    _stub(bin_dir, "expect", "exit 0")
    _stub(bin_dir, "make", f'touch "{built}"')
    _stub(bin_dir, "cargo", f'touch "{built}"')
    r = subprocess.run(
        ["bash", str(script), "primary.nxllm", "262144", "planner.nxllm", "6291456"],
        capture_output=True,
        text=True,
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
    )
    assert r.returncode == 1
    assert f"another run is active (pid {os.getpid()})" in r.stdout
    assert not built.exists(), "a blocked run must not touch the shared build outputs"
    assert (lock / "pid").read_text() == str(os.getpid()), "the live owner's lock must survive"
