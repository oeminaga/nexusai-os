"""Tests for `tools/append_pack_to_image.py` — embeds a flat pack or a raw
GGUF blob at a fixed LBA inside a virtio-blk disk image.

Covers:
- Pack-mode path: NXLLMPK1BLOB magic + u64 size header
- GGUF-mode path (--gguf): NXGGUFBLOB\0\0 magic + same u64 size semantics
- The --gguf path refuses a non-GGUF blob (defends against mis-flagged invocations)

Host-only pytest file (uses subprocess + the host Python). See
`tests/python/run_python_tests.sh`'s HOST_ONLY_TESTS array.
"""

from __future__ import annotations

import pathlib
import struct
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
TOOL = REPO / "tools" / "append_pack_to_image.py"

SECTOR_SIZE = 512
PACK_MAGIC = b"NXLLMPK1BLOB"
GGUF_MAGIC = b"NXGGUFBLOB\x00\x00"


def _make_image(path: pathlib.Path, size_bytes: int = 1 * 1024 * 1024) -> None:
    path.write_bytes(b"\x00" * size_bytes)


def _run_tool(*args) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(TOOL), *args],
        capture_output=True, text=True, cwd=REPO,
    )


def test_append_pack_to_image_pack_mode(tmp_path):
    """Backward-compat: the legacy pack flow still writes NXLLMPK1BLOB magic."""
    img = tmp_path / "disk.img"
    _make_image(img)

    pack = tmp_path / "model.nxllm"
    payload = b"NXLLMPK1" + b"\x00" * 1016  # 1024 bytes; starts with pack magic
    pack.write_bytes(payload)

    lba = 1024
    result = _run_tool(
        "--image", str(img),
        "--pack", str(pack),
        "--start-lba", str(lba),
    )
    assert result.returncode == 0, f"stderr={result.stderr}"

    out = img.read_bytes()
    sector = out[lba * SECTOR_SIZE : (lba + 1) * SECTOR_SIZE]
    assert sector[:12] == PACK_MAGIC
    size = struct.unpack("<Q", sector[16:24])[0]
    assert size == len(payload)


def test_append_pack_to_image_gguf_flag(tmp_path):
    """--gguf swaps the header magic and accepts a `GGUF`-prefixed blob."""
    img = tmp_path / "disk.img"
    _make_image(img)

    blob = tmp_path / "in.gguf"
    # GGUF files begin with ASCII "GGUF" followed by a u32 version. We don't
    # need a fully-valid file here — the tool only sanity-checks the 4-byte
    # magic before writing.
    payload = b"GGUF" + b"\x00" * 1020  # 1024 bytes
    blob.write_bytes(payload)

    lba = 1024
    result = _run_tool(
        "--image", str(img),
        "--blob", str(blob),
        "--lba", str(lba),
        "--gguf",
    )
    assert result.returncode == 0, f"stderr={result.stderr}"

    out = img.read_bytes()
    sector = out[lba * SECTOR_SIZE : (lba + 1) * SECTOR_SIZE]
    assert sector[:12] == GGUF_MAGIC, (
        f"expected GGUF magic, got {sector[:12]!r}"
    )
    size = struct.unpack("<Q", sector[16:24])[0]
    assert size == len(payload)

    # Body bytes immediately follow at start_lba+1.
    body_offset = (lba + 1) * SECTOR_SIZE
    assert out[body_offset : body_offset + 4] == b"GGUF"


def test_append_pack_to_image_gguf_rejects_non_gguf(tmp_path):
    """--gguf refuses a blob that doesn't start with the GGUF magic — keeps a
    misuse from silently corrupting the disk image."""
    img = tmp_path / "disk.img"
    _make_image(img)

    bogus = tmp_path / "not.gguf"
    bogus.write_bytes(b"NXLLMPK1" + b"\x00" * 1016)

    result = _run_tool(
        "--image", str(img),
        "--blob", str(bogus),
        "--lba", "1024",
        "--gguf",
    )
    assert result.returncode != 0
    assert "GGUF" in result.stderr
