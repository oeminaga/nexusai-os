#!/usr/bin/env python3
"""Generate a tiny H.264 Constrained-Baseline IDR test vector + its expected
NV12 decode + CRC, for RKVDEC Phase 1 verification. Requires ffmpeg.

Output: .state/rkvdec/idr.h264 (Annex-B bitstream), idr.nv12 (expected output),
idr.meta (W H crc32) — bundled into the kernel image for Phase 1's pixel/CRC check.
"""
import subprocess
import pathlib
import zlib

OUT = pathlib.Path(".state/rkvdec")
OUT.mkdir(parents=True, exist_ok=True)
W, H = 320, 240

# 1 frame, constrained baseline, single IDR, CAVLC, yuv420p.
h264 = OUT / "idr.h264"
subprocess.run([
    "ffmpeg", "-y", "-f", "lavfi", "-i", f"testsrc=size={W}x{H}:rate=1",
    "-frames:v", "1", "-c:v", "libx264", "-profile:v", "baseline",
    "-x264-params", "cabac=0:ref=0:bframes=0:aud=1", "-pix_fmt", "yuv420p",
    "-bsf:v", "h264_mp4toannexb", "-f", "h264", str(h264),
], check=True)

# Expected NV12 (semi-planar) decode of that same frame.
nv12 = OUT / "idr.nv12"
subprocess.run([
    "ffmpeg", "-y", "-i", str(h264), "-pix_fmt", "nv12", "-f", "rawvideo", str(nv12),
], check=True)

data = nv12.read_bytes()
crc = zlib.crc32(data) & 0xFFFFFFFF
(OUT / "idr.meta").write_text(f"{W} {H} 0x{crc:08x}\n")
print(f"wrote {h264} ({h264.stat().st_size} B), {nv12} ({len(data)} B), crc=0x{crc:08x}")
