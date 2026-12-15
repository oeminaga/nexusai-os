#!/usr/bin/env python3
"""Convert a TTF/OTF typeface into an NXFP0001 font pack for NexusAI OS.

The device never parses font files or rasterizes outlines: this host tool
renders every glyph with FreeType (through Pillow) at the fixed line-box
heights the GUI uses and writes the bounded pack format read by
`src/kernel/font_pack.rs` (layout table in that file's header — keep this
writer, the `--check` reader below and the kernel parser in step).

    font_to_pack.py Inter-Regular.ttf --family inter --weight regular -o inter-regular.nxf
    font_to_pack.py --check inter-regular.nxf [--dump out.txt]

`--check` re-reads a pack with a Python mirror of the kernel parser and
exits non-zero with the same FPnn code the device would print
(`font: refused FP05`).

Design notes (spec docs/superpowers/specs/2026-11-28-font-library-design.md):
  * Strikes are named by LINE BOX height (16/32/48/64/96 = Edge Neo scale
    1/2/3/4/6) so pack text sits in the rows the builtin font uses.  For each
    box the em is the largest whose capitals and descenders fit Edge Neo's
    (10/16 and 4/16 of the box), on Edge Neo's baseline (row 12 of 16).
  * Coverage is 4 bits per pixel (16 levels), high nibble = left pixel.
  * Digits are tabular (the font's `tnum` feature when it has one, padded to
    the widest digit otherwise) so a changing number does not jitter.
  * Pair kerning covers printable ASCII only, largest adjustments first, at
    most 4096 pairs per strike.

Needs Pillow built with FreeType (the repo `.venv` has it).  Output depends
on the FreeType version; the committed test fixture records the one used.
"""

from __future__ import annotations

import argparse
import struct
import sys

MAGIC = b"NXFP0001"
HEADER_LEN = 64
STRIKE_ENTRY_LEN = 24
GLYPH_ENTRY_LEN = 16
KERN_ENTRY_LEN = 12
MAX_PACK_BYTES = 4 * 1024 * 1024
MAX_STRIKES = 12
MAX_GLYPHS_PER_STRIKE = 4096
MAX_GLYPH_DIM = 128
MAX_FAMILY_LEN = 23
MAX_KERN_PAIRS = 4096
BOX_HEIGHTS = (16, 32, 48, 64, 96)

# Basic Latin, Latin-1, Latin Extended-A, general punctuation, and the
# symbols the GUI templates use (per mille, guillemets, euro, trademark,
# arrows, minus, <= >=).
DEFAULT_RANGES = (
    (0x0020, 0x007E),
    (0x00A0, 0x017F),
    (0x2010, 0x2027),
    (0x2030, 0x2030),
    (0x2039, 0x203A),
    (0x20AC, 0x20AC),
    (0x2122, 0x2122),
    (0x2190, 0x2193),
    (0x2212, 0x2212),
    (0x2264, 0x2265),
)


# ---------------------------------------------------------------------------
# CRC-32C (Castagnoli), the pack checksum.
# ---------------------------------------------------------------------------

def _crc_table():
    table = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
        table.append(c)
    return table


_CRC_TABLE = _crc_table()


def crc32c(data: bytes) -> int:
    crc = 0xFFFFFFFF
    table = _CRC_TABLE
    for b in data:
        crc = table[(crc ^ b) & 0xFF] ^ (crc >> 8)
    return crc ^ 0xFFFFFFFF


def pack_crc(data: bytes) -> int:
    return crc32c(bytes(data[:12]) + b"\x00\x00\x00\x00" + bytes(data[16:]))


# ---------------------------------------------------------------------------
# Reader: a mirror of `font_pack::parse` (same checks, same order, same codes).
# ---------------------------------------------------------------------------

class PackRefused(Exception):
    def __init__(self, code: str, why: str):
        super().__init__(f"{code} {why}")
        self.code = code


def valid_family(name: bytes) -> bool:
    return 0 < len(name) <= MAX_FAMILY_LEN and all(
        (0x61 <= b <= 0x7A) or (0x30 <= b <= 0x39) or b == 0x2D for b in name
    )


def bitmap_len(w: int, h: int) -> int:
    return ((w + 1) // 2) * h


def parse_pack(data: bytes) -> dict:
    n = len(data)
    if n < HEADER_LEN:
        raise PackRefused("FP01", "shorter than the header")
    if data[:8] != MAGIC:
        raise PackRefused("FP02", "bad magic")
    if struct.unpack_from("<I", data, 8)[0] != n:
        raise PackRefused("FP03", "length field does not match the file")
    if n > MAX_PACK_BYTES:
        raise PackRefused("FP04", "larger than 4 MiB")
    if struct.unpack_from("<I", data, 12)[0] != pack_crc(data):
        raise PackRefused("FP05", "checksum mismatch")
    field = data[16:40]
    end = field.find(b"\x00")
    if end < 0 or not valid_family(field[:end]) or any(field[end:]):
        raise PackRefused("FP06", "bad family name")
    if data[40] > 1:
        raise PackRefused("FP07", "bad weight")
    count = data[42]
    if count == 0 or count > MAX_STRIKES:
        raise PackRefused("FP08", "bad strike count")
    dir_off = struct.unpack_from("<I", data, 44)[0]
    if dir_off + count * STRIKE_ENTRY_LEN > n:
        raise PackRefused("FP09", "strike directory out of range")
    strikes = []
    prev_h = 0
    for i in range(count):
        e = dir_off + i * STRIKE_ENTRY_LEN
        box_h, ascent, descent = data[e], data[e + 1], data[e + 2]
        if box_h == 0 or ascent + descent > box_h:
            raise PackRefused("FP09", "bad strike metrics")
        glyph_count = struct.unpack_from("<H", data, e + 4)[0]
        kern_count, glyph_off, kern_off, bitmap_off = struct.unpack_from("<IIII", data, e + 8)
        if glyph_count > MAX_GLYPHS_PER_STRIKE:
            raise PackRefused("FP10", "too many glyphs")
        if glyph_off + glyph_count * GLYPH_ENTRY_LEN > n:
            raise PackRefused("FP10", "glyph table out of range")
        if kern_off + kern_count * KERN_ENTRY_LEN > n:
            raise PackRefused("FP13", "kern table out of range")
        if bitmap_off > n:
            raise PackRefused("FP12", "bitmap area out of range")
        if box_h <= prev_h:
            raise PackRefused("FP09", "strikes not ascending")
        prev_h = box_h
        bitmap_area = n - bitmap_off
        glyphs = []
        prev_cp = -1
        for g in range(glyph_count):
            o = glyph_off + g * GLYPH_ENTRY_LEN
            cp, advance, bx, by, w, h = struct.unpack_from("<IBbbBB", data, o)
            rel = struct.unpack_from("<I", data, o + 12)[0]
            if cp > 0x10FFFF or cp <= prev_cp:
                raise PackRefused("FP10", "glyph table not sorted")
            prev_cp = cp
            if w > MAX_GLYPH_DIM or h > MAX_GLYPH_DIM:
                raise PackRefused("FP11", "glyph larger than 128x128")
            size = bitmap_len(w, h)
            if rel + size > bitmap_area:
                raise PackRefused("FP12", "glyph bitmap out of range")
            start = bitmap_off + rel
            glyphs.append((cp, advance, bx, by, w, h, bytes(data[start:start + size])))
        kerns = []
        prev_pair = (-1, -1)
        for k in range(kern_count):
            o = kern_off + k * KERN_ENTRY_LEN
            left, right, adj = struct.unpack_from("<IIb", data, o)
            if (left, right) <= prev_pair:
                raise PackRefused("FP13", "kern table not sorted")
            prev_pair = (left, right)
            kerns.append((left, right, adj))
        strikes.append({"box_h": box_h, "ascent": ascent, "descent": descent,
                        "glyphs": glyphs, "kerns": kerns})
    return {"family": field[:end].decode("ascii"), "bold": data[40] == 1,
            "flags": data[41], "strikes": strikes, "bytes": n}


def dump_text(pack: dict) -> str:
    lines = ["# box_h cp advance bx by w h crc32c(coverage)"]
    for s in pack["strikes"]:
        for cp, advance, bx, by, w, h, cov in s["glyphs"]:
            lines.append(f"{s['box_h']} {cp:#x} {advance} {bx} {by} {w} {h} {crc32c(cov):#x}")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# Writer
# ---------------------------------------------------------------------------

def build_pack(family: str, bold: bool, flags: int, strikes: list) -> bytes:
    """`strikes` = [{box_h, ascent, descent, glyphs: [(cp, advance, bx, by, w,
    h, coverage_bytes)], kerns: [(left, right, adj)]}], any order."""
    strikes = sorted(strikes, key=lambda s: s["box_h"])
    out = bytearray(HEADER_LEN + STRIKE_ENTRY_LEN * len(strikes))
    out[:8] = MAGIC
    name = family.encode("ascii")
    out[16:16 + len(name)] = name
    out[40] = 1 if bold else 0
    out[41] = flags
    out[42] = len(strikes)
    struct.pack_into("<I", out, 44, HEADER_LEN)
    for i, s in enumerate(strikes):
        glyphs = sorted(s["glyphs"], key=lambda g: g[0])
        kerns = sorted(s["kerns"], key=lambda k: (k[0], k[1]))
        glyph_off = len(out)
        bitmaps = bytearray()
        for cp, advance, bx, by, w, h, cov in glyphs:
            assert len(cov) == bitmap_len(w, h)
            out += struct.pack("<IBbbBB3xI", cp, advance, bx, by, w, h, len(bitmaps))
            bitmaps += cov
        kern_off = len(out)
        for left, right, adj in kerns:
            out += struct.pack("<IIb3x", left, right, adj)
        bitmap_off = len(out)
        out += bitmaps
        struct.pack_into("<BBBxHxxIIII", out, HEADER_LEN + STRIKE_ENTRY_LEN * i,
                         s["box_h"], s["ascent"], s["descent"], len(glyphs),
                         len(kerns), glyph_off, kern_off, bitmap_off)
    struct.pack_into("<I", out, 8, len(out))
    struct.pack_into("<I", out, 12, pack_crc(out))
    return bytes(out)


# ---------------------------------------------------------------------------
# Rendering (Pillow / FreeType)
# ---------------------------------------------------------------------------

def parse_ranges(text: str) -> list:
    ranges = []
    for part in text.split(","):
        part = part.strip()
        if not part:
            continue
        lo, _, hi = part.partition("-")
        ranges.append((int(lo, 0), int(hi or lo, 0)))
    return ranges


def ink_extent(font, text: str, px: int):
    """(rows above the baseline, rows below it) that `text` inks."""
    _adv, _bx, top, _w, h, _rows = render_glyph(font, text, px, None)
    return max(0, -top), max(0, top + h)


def pick_size(font_path: str, box_h: int, layout):
    """Largest pixel size that matches Edge Neo's optical size in this box.

    Edge Neo's capitals are 10 of its 16 rows and its descenders 4, with the
    baseline on row 12.  The em is the largest whose capital `H` is at most
    10/16 of the box and whose `gjpqy` descenders stay within 4/16 — so pack
    text reads the same size as the builtin font, shares its baseline, and
    its descenders never leave the row.  Sizing from the font's own
    ascent+descent instead made faces with generous line metrics (Noto
    Serif, JetBrains Mono) a third smaller than the text around them.
    Accents on capitals may rise above the row, as they do in any text face.
    """
    from PIL import ImageFont
    cap_max = 10 * box_h // 16
    desc_max = 4 * box_h // 16
    best = None
    for px in range(4, 2 * box_h):
        font = ImageFont.truetype(font_path, px, layout_engine=layout)
        cap, _ = ink_extent(font, "H", px)
        _, desc = ink_extent(font, "gjpqy", px)
        if cap > cap_max or desc > desc_max:
            break
        best = (px, font)
    if best is None:
        raise SystemExit(f"font_to_pack: no pixel size of this font fits a {box_h}px box")
    return best


def render_glyph(font, ch: str, px: int, features):
    """(advance_float, bx, top_rel_baseline, w, h, rows[list[list[0..15]]])."""
    from PIL import Image, ImageDraw
    pad = 2 * px + 8
    canvas = Image.new("L", (2 * pad, 2 * pad), 0)
    ImageDraw.Draw(canvas).text((pad, pad), ch, font=font, fill=255, anchor="ls", features=features)
    advance = font.getlength(ch, features=features)
    # Quantize to the stored 4 bits BEFORE trimming so a row or column that
    # rounds to nothing is not stored.
    quant = canvas.point(lambda v: (v * 15 + 127) // 255)
    box = quant.getbbox()
    if box is None:
        return advance, 0, 0, 0, 0, []
    x0, y0, x1, y1 = box
    crop = quant.crop(box)
    w, h = x1 - x0, y1 - y0
    data = crop.tobytes()
    rows = [list(data[r * w:(r + 1) * w]) for r in range(h)]
    return advance, x0 - pad, y0 - pad, w, h, rows


def pack_rows(rows: list, w: int) -> bytes:
    out = bytearray()
    for row in rows:
        for i in range(0, w, 2):
            out.append((row[i] << 4) | (row[i + 1] if i + 1 < w else 0))
    return bytes(out)


def build_strike(font_path: str, box_h: int, cps: list, mono: bool, kern: bool, layout) -> dict:
    px, font = pick_size(font_path, box_h, layout)
    # Edge Neo's baseline: row 12 of 16.
    baseline = 12 * box_h // 16
    notdef = render_glyph(font, chr(0x10FFFD), px, None)
    digits = [ord(c) for c in "0123456789"]
    glyphs = {}
    advances = {}
    for cp in cps:
        feats = ["tnum"] if cp in digits and layout_is_raqm(layout) else None
        adv, bx, top, w, h, rows = render_glyph(font, chr(cp), px, feats)
        if (adv, bx, top, w, h, rows) == notdef and w > 0:
            continue  # the font has no glyph for this codepoint
        if w > MAX_GLYPH_DIM or h > MAX_GLYPH_DIM:
            raise SystemExit(f"font_to_pack: U+{cp:04X} is {w}x{h} at box {box_h} (limit 128x128)")
        advances[cp] = adv
        glyphs[cp] = [min(255, max(0, round(adv))), bx, baseline + top, w, h, rows]
    # Tabular digits: every digit takes the widest digit's advance, the ink
    # centred in it (a no-op when the font's own tnum already made them equal).
    have = [cp for cp in digits if cp in glyphs]
    if have:
        widest = max(glyphs[cp][0] for cp in have)
        for cp in have:
            extra = widest - glyphs[cp][0]
            glyphs[cp][0] = widest
            glyphs[cp][1] += extra // 2
    if mono:
        cell = max(g[0] for g in glyphs.values())
        for g in glyphs.values():
            g[1] += (cell - g[0]) // 2
            g[0] = cell
    kerns = []
    if kern and not mono:
        ascii_cps = [cp for cp in sorted(glyphs) if 0x21 <= cp <= 0x7E]
        for left in ascii_cps:
            for right in ascii_cps:
                if left in digits and right in digits:
                    continue  # tabular digits never kern
                adj = round(font.getlength(chr(left) + chr(right)) - advances[left] - advances[right])
                if adj:
                    kerns.append((left, right, max(-127, min(127, adj))))
        kerns.sort(key=lambda k: (-abs(k[2]), k[0], k[1]))
        kerns = kerns[:MAX_KERN_PAIRS]
    out = []
    for cp, (advance, bx, by, w, h, rows) in sorted(glyphs.items()):
        if not -128 <= bx <= 127 or not -128 <= by <= 127:
            raise SystemExit(f"font_to_pack: U+{cp:04X} bearing out of range at box {box_h}")
        out.append((cp, advance, bx, by, w, h, pack_rows(rows, w)))
    return {"box_h": box_h, "ascent": baseline, "descent": box_h - baseline,
            "glyphs": out, "kerns": kerns, "px": px}


def layout_is_raqm(layout) -> bool:
    from PIL import ImageFont
    return layout == ImageFont.Layout.RAQM


def convert(args) -> int:
    try:
        from PIL import ImageFont, features
    except ImportError:
        print("font_to_pack: needs Pillow (pip install pillow)", file=sys.stderr)
        return 2
    family = args.family.encode("ascii", "replace")
    if not valid_family(family):
        print("font_to_pack: --family must be 1..23 chars of [a-z0-9-]", file=sys.stderr)
        return 2
    # RAQM (HarfBuzz) gives GPOS kerning and the tnum feature; the basic
    # FreeType layout only sees a legacy `kern` table.
    layout = ImageFont.Layout.RAQM if features.check("raqm") else ImageFont.Layout.BASIC
    ranges = parse_ranges(args.only) if args.only else list(DEFAULT_RANGES)
    if args.ranges:
        ranges += parse_ranges(args.ranges)
    cps = sorted({cp for lo, hi in ranges for cp in range(lo, hi + 1)})
    boxes = [int(b) for b in args.box.split(",")] if args.box else list(BOX_HEIGHTS)
    strikes = [build_strike(args.font, b, cps, args.mono, not args.no_kern, layout) for b in boxes]
    flags = (1 if args.mono else 0) | 2
    data = build_pack(args.family, args.weight == "bold", flags, strikes)
    if len(data) > MAX_PACK_BYTES:
        print(f"font_to_pack: pack is {len(data)} bytes (limit 4 MiB) - use fewer ranges", file=sys.stderr)
        return 1
    parse_pack(data)  # never write a pack the device would refuse
    with open(args.output, "wb") as f:
        f.write(data)
    sizes = ", ".join(f"{s['box_h']}px box = {s['px']}px em, {len(s['glyphs'])} glyphs, {len(s['kerns'])} kern pairs"
                      for s in strikes)
    print(f"font_to_pack: {args.family} {args.weight}: {len(data)} bytes -> {args.output} ({sizes})")
    return 0


def check(args) -> int:
    with open(args.check, "rb") as f:
        data = f.read()
    try:
        pack = parse_pack(data)
    except PackRefused as e:
        print(f"font_to_pack: refused {e}")
        return 1
    weight = "bold" if pack["bold"] else "regular"
    print(f"family={pack['family']} weight={weight} "
          f"strikes={','.join(str(s['box_h']) for s in pack['strikes'])} "
          f"glyphs={','.join(str(len(s['glyphs'])) for s in pack['strikes'])} "
          f"kerns={','.join(str(len(s['kerns'])) for s in pack['strikes'])} "
          f"bytes={pack['bytes']}")
    if args.dump:
        with open(args.dump, "w") as f:
            f.write(dump_text(pack))
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("font", nargs="?", help="TTF/OTF to convert")
    ap.add_argument("--family", help="pack family name, [a-z0-9-], at most 23 chars")
    ap.add_argument("--weight", choices=("regular", "bold"), default="regular")
    ap.add_argument("-o", "--output")
    ap.add_argument("--ranges", help="extra codepoint ranges, e.g. 0x370-0x3FF,0x400-0x45F")
    ap.add_argument("--only", help="replace the default character set with these ranges")
    ap.add_argument("--box", help="line-box heights to bake (default 16,32,48,64,96)")
    ap.add_argument("--mono", action="store_true", help="fixed advance for every glyph")
    ap.add_argument("--no-kern", action="store_true", help="write an empty kerning table")
    ap.add_argument("--check", metavar="PACK", help="validate a pack with the kernel's rules")
    ap.add_argument("--dump", metavar="FILE", help="with --check: write the glyph table as text")
    args = ap.parse_args(argv)
    if args.check:
        return check(args)
    if not (args.font and args.family and args.output):
        ap.error("need <font> --family <name> -o <out.nxf>, or --check <pack>")
    return convert(args)


if __name__ == "__main__":
    sys.exit(main())
