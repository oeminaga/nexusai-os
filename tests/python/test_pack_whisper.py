"""Round-trip the .nxstt packer's synthetic pack (2026-12-01)."""
import pathlib
import struct
import subprocess
import sys
import tempfile

import numpy as np

ROOT = pathlib.Path(__file__).resolve().parents[2]


def test_synthetic_round_trip():
    with tempfile.TemporaryDirectory() as d:
        out = pathlib.Path(d) / "s.nxstt"
        subprocess.run([sys.executable, str(ROOT / "tools/pack_whisper.py"), "--synthetic",
                        "--out", str(out)], check=True)
        b = out.read_bytes()
        assert b[:8] == b"NXSTTPK1"
        f = struct.unpack_from("<11I", b, 8)
        count, dir_off, data_off = f[6], f[7], f[8]
        assert count == 3
        sys.path.insert(0, str(ROOT / "tools"))
        from pack_whisper import fnv1a32
        for i in range(count):
            h, rank, dt, d0, d1, d2, d3, off, n = struct.unpack_from("<IBBxx4IQQ", b, dir_off + 40 * i)
            if h == fnv1a32(b"decoder.embed_tokens.weight"):
                arr = np.frombuffer(b[data_off + off:data_off + off + n], "<f2").reshape(d0, d1)
                assert (arr == np.arange(24).reshape(3, 8)).all()
                return
        raise AssertionError("tensor not found")
