"""Host test for tools/nxsr_to_mp4.py (2026-11-30)."""
import os
import struct
import subprocess
import sys
import tempfile

TOOL = os.path.join(os.path.dirname(__file__), "..", "..", "tools", "nxsr_to_mp4.py")


def test_frames_dir_keeps_complete_frames():
    data = b"NXSR0001" + struct.pack("<IIHH", 4, 2, 2, 0)
    for t, body in [(0, b"PNG0"), (500, b"PNG1"), (1000, b"PNG2")]:
        data += struct.pack("<II", t, len(body)) + body
    data = data[:-2]  # truncated last frame
    with tempfile.TemporaryDirectory() as d:
        src = os.path.join(d, "r.nxsr")
        open(src, "wb").write(data)
        out = os.path.join(d, "f")
        subprocess.run([sys.executable, TOOL, src, "--frames-dir", out], check=True)
        assert sorted(os.listdir(out)) == ["frame-00000.png", "frame-00001.png"]
        assert open(os.path.join(out, "frame-00001.png"), "rb").read() == b"PNG1"
