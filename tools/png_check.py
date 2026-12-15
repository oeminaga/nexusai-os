#!/usr/bin/env python3
"""Independent PNG check for NexusAI captures (2026-11-30): walks chunks,
verifies every CRC, inflates IDAT with zlib and checks the raw size.
Stdlib only.  Usage: png_check.py FILE... -> prints `ok WxH FILE`."""
import struct
import sys
import zlib


def check(path):
    data = open(path, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("signature")
    i, idat, w, h = 8, b"", 0, 0
    while i < len(data):
        (n,) = struct.unpack(">I", data[i:i + 4])
        ty, body = data[i + 4:i + 8], data[i + 8:i + 8 + n]
        (crc,) = struct.unpack(">I", data[i + 8 + n:i + 12 + n])
        if zlib.crc32(ty + body) != crc:
            raise ValueError(f"crc {ty!r}")
        if ty == b"IHDR":
            w, h = struct.unpack(">II", body[:8])
        elif ty == b"IDAT":
            idat += body
        i += 12 + n
    raw = zlib.decompress(idat)
    if len(raw) != h * (w * 3 + 1):
        raise ValueError("raw size")
    return w, h


def main():
    bad = 0
    for p in sys.argv[1:]:
        try:
            w, h = check(p)
            print(f"ok {w}x{h} {p}")
        except Exception as e:  # noqa: BLE001 - report and continue
            print(f"FAIL {p}: {e}")
            bad += 1
    sys.exit(1 if bad or len(sys.argv) < 2 else 0)


if __name__ == "__main__":
    main()
