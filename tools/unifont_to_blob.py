#!/usr/bin/env python3
"""Convert a GNU Unifont .hex file to the kernel's compact glyph blob.

Output format (little-endian), loaded by `src/kernel/unifont.rs`:

    Header (16 bytes):
        magic              "NXUF"          (4 bytes)
        version            u32 = 1
        glyph_data_offset  u32             (== 16 + 65536*4)
        reserved           u32 = 0
    Index (65536 * u32 = 262144 bytes):
        index[cp] = absolute byte offset of the glyph for codepoint cp,
                    or 0 when the codepoint has no glyph.
    Glyph data (variable):
        per glyph: width:u8 (8 or 16) followed by 16 rows
                   width==8  -> 16 bytes (one u8 per row)
                   width==16 -> 32 bytes (one u16 LE per row)

Bit convention: bit c of a row == column c counting from the LEFT (LSB = left),
matching the kernel's hand-authored ASCII `FONT_DATA`.  Unifont stores rows
MSB-first (MSB = left), so every row is bit-reversed here.

Only the Basic Multilingual Plane (U+0000..U+FFFF) is kept.
"""
import struct
import sys


def rev8(b):
    r = 0
    for i in range(8):
        if b & (1 << (7 - i)):
            r |= 1 << i
    return r


def rev16(v):
    r = 0
    for i in range(16):
        if v & (1 << (15 - i)):
            r |= 1 << i
    return r


def main():
    if len(sys.argv) != 3:
        print("usage: unifont_to_blob.py <unifont.hex> <out.bin>", file=sys.stderr)
        return 1
    src, out = sys.argv[1], sys.argv[2]

    glyphs = {}  # cp -> (width, payload_bytes)
    with open(src, "r") as f:
        for line in f:
            line = line.strip()
            if not line or ":" not in line:
                continue
            cp_s, hexs = line.split(":", 1)
            try:
                cp = int(cp_s, 16)
            except ValueError:
                continue
            if cp > 0xFFFF:
                continue
            data = bytes.fromhex(hexs)
            if len(data) == 16:  # 8x16 half-width
                payload = bytes(rev8(b) for b in data)
                glyphs[cp] = (8, payload)
            elif len(data) == 32:  # 16x16 full-width (16 rows * u16 BE)
                payload = bytearray()
                for r in range(16):
                    hi = data[r * 2]
                    lo = data[r * 2 + 1]
                    row = rev16((hi << 8) | lo)
                    payload += struct.pack("<H", row)
                glyphs[cp] = (16, bytes(payload))

    HEADER = 16
    INDEX = 65536 * 4
    base = HEADER + INDEX
    index = [0] * 65536
    blob = bytearray()
    for cp in sorted(glyphs):
        width, payload = glyphs[cp]
        index[cp] = base + len(blob)
        blob.append(width)
        blob += payload

    with open(out, "wb") as f:
        f.write(b"NXUF")
        f.write(struct.pack("<I", 1))
        f.write(struct.pack("<I", base))
        f.write(struct.pack("<I", 0))
        for cp in range(65536):
            f.write(struct.pack("<I", index[cp]))
        f.write(blob)

    total = HEADER + INDEX + len(blob)
    print(
        "unifont blob: %d glyphs (%d half + %d full), %d bytes -> %s"
        % (
            len(glyphs),
            sum(1 for w, _ in glyphs.values() if w == 8),
            sum(1 for w, _ in glyphs.values() if w == 16),
            total,
            out,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
