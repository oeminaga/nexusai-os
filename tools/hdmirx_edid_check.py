#!/usr/bin/env python3
"""Independent decoder/checker for the HDMI RX EDID profiles (2026-12-17).

Reads `EDID_PNP_ID` and the `pub const EDID_*_RAW: [u8; 256]` literals
straight from the Rust source (default src/drivers/hdmi_rx_rk3588.rs),
applies what the kernel's `edid_finish` does at compile time (the PNP ID into
bytes 8-9, both block checksums recomputed) and checks the result:

  * both checksums, header, EDID 1.3, the manufacturer letters (and that it is
    not an ID known to be another vendor's);
  * every display descriptor (name terminated, range limits well formed);
  * the CTA-861 data block collection ends exactly at the DTD offset;
  * no YCbCr advertised (the capture path is RGB only);
  * no interlaced DTD, digital separate sync on every DTD;
  * every DTD and every VIC inside the range limits and the sink's TMDS cap;
  * a VIC above 340 MHz only together with an HF-VSDB that has SCDC_Present;
  * 1080p and 720p at 60 and 50 Hz offered by every profile;
  * zero padding.

It shares no code with the kernel (its own decoder) - run it after changing
the bytes or `EDID_PNP_ID`:  python3 tools/hdmirx_edid_check.py
Prints `ALL OK` and exits 0, or fails with an AssertionError.

Not a substitute for `edid-decode --check` (not run on these bytes yet).
"""
import re
import sys

# VIC -> (width, height, refresh Hz, pixel clock MHz), CTA-861 table 1.
VIC = {
    1: (640, 480, 60, 25.175), 2: (720, 480, 60, 27.0), 3: (720, 480, 60, 27.0),
    4: (1280, 720, 60, 74.25), 16: (1920, 1080, 60, 148.5),
    17: (720, 576, 50, 27.0), 18: (720, 576, 50, 27.0), 19: (1280, 720, 50, 74.25),
    31: (1920, 1080, 50, 148.5), 32: (1920, 1080, 24, 74.25),
    33: (1920, 1080, 25, 74.25), 34: (1920, 1080, 30, 74.25),
    93: (3840, 2160, 24, 297.0), 94: (3840, 2160, 25, 297.0),
    95: (3840, 2160, 30, 297.0), 96: (3840, 2160, 50, 594.0),
    97: (3840, 2160, 60, 594.0),
}
HDMI_VIC = {1: 95, 2: 94, 3: 93}
# IDs known to belong to someone else (UEFI PNP registry, 2026-12-16) or seen
# in reference EDIDs; "SRE" is what the pre-2026-12-16 bytes decoded to.
TAKEN = {"NEX", "NXS", "RKP", "IFP", "LNX", "RHT", "SRE"}


def dtd(d):
    pc = (d[0] | d[1] << 8) * 10_000
    if pc == 0:
        return None
    ha = d[2] | (d[4] >> 4) << 8
    hb = d[3] | (d[4] & 15) << 8
    va = d[5] | (d[7] >> 4) << 8
    vb = d[6] | (d[7] & 15) << 8
    hso = d[8] | ((d[11] >> 6) & 3) << 8
    hsw = d[9] | ((d[11] >> 4) & 3) << 8
    vso = (d[10] >> 4) | ((d[11] >> 2) & 3) << 4
    vsw = (d[10] & 15) | (d[11] & 3) << 4
    assert d[17] & 0x80 == 0, "interlaced DTD"
    assert d[17] & 0x18 == 0x18, "not digital separate sync"
    return dict(w=ha, h=va, pc=pc, ht=ha + hb, vt=va + vb,
                hz=pc / ((ha + hb) * (va + vb)), hso=hso, hsw=hsw, vso=vso, vsw=vsw)


def finish(e, pnp):
    e = bytearray(e)
    e[8], e[9] = pnp
    for blk in (0, 1):
        e[blk * 128 + 127] = (-sum(e[blk * 128:blk * 128 + 127])) & 0xFF
    return bytes(e)


def check(name, e):
    assert len(e) == 256
    print(f"== {name}")
    for blk in (0, 1):
        assert sum(e[blk * 128:(blk + 1) * 128]) & 0xFF == 0, f"block {blk} checksum"
    print(f"  checksums ok: block0 byte127=0x{e[127]:02X} block1 byte255=0x{e[255]:02X}")
    b = e[:128]
    assert b[0:8] == bytes.fromhex("00ffffffffffff00")
    v = b[8] << 8 | b[9]
    assert v & 0x8000 == 0
    mid = "".join(chr(((v >> s) & 31) + 64) for s in (10, 5, 0))
    assert mid.isalpha() and mid.isupper(), mid
    assert mid not in TAKEN, f"manufacturer {mid} belongs to someone else"
    print("  manufacturer", mid, "product", hex(b[10] | b[11] << 8), "serial", b[12:16].hex(),
          "week", b[16], "year", 1990 + b[17], f"EDID {b[18]}.{b[19]}")
    assert (b[18], b[19]) == (1, 3) and b[126] == 1 and b[20] & 0x80
    names, rng, dt = [], None, []
    for i in range(4):
        d = b[54 + 18 * i:72 + 18 * i]
        if d[0] | d[1]:
            dt.append(dtd(d))
            continue
        assert d[2] == 0 and d[4] == 0
        if d[3] == 0xFC:
            t = bytes(d[5:18])
            assert b"\n" in t
            names.append(t.split(b"\n")[0].decode())
        elif d[3] == 0xFD:
            rng = dict(vmin=d[5], vmax=d[6], hmin=d[7], hmax=d[8], pmax=d[9] * 10)
            assert d[10] == 0 and d[11] == 0x0A
    print("  name", names, "range", rng)
    assert rng is not None and names
    x = e[128:]
    assert x[0] == 2 and x[1] == 3
    off, flags = x[2], x[3]
    print(f"  CTA rev3 dtd_off={off} flags=0x{flags:02X}")
    assert flags & 0x30 == 0, "YCbCr advertised"
    i, vics, tmds_max, hf, vcdb = 4, [], None, None, None
    while i < off:
        tag, ln = x[i] >> 5, x[i] & 31
        p = x[i + 1:i + 1 + ln]
        if tag == 2:
            vics = [c & 0x7F for c in p]
            assert all(c & 0x80 == 0 for c in p)
        elif tag == 3:
            oui = p[0] | p[1] << 8 | p[2] << 16
            if oui == 0x000C03:
                tmds_max = p[6] * 5
                assert p[7] & 0x20
                assert p[7] & 0xC0 == 0
                hvlen = p[9] >> 5
                assert ln == 10 + hvlen
                print("  HDMI VSDB max TMDS", tmds_max, "MHz, HDMI_VICs",
                      [HDMI_VIC[h] for h in p[10:10 + hvlen]])
            elif oui == 0xC45DD8:
                hf = dict(ver=p[3], max=p[4] * 5, scdc=(p[5] >> 7) & 1, rr=(p[5] >> 6) & 1)
        elif tag == 7 and p[0] == 0:
            vcdb = p[1]
        i += 1 + ln
    assert i == off, "block collection overruns dtd offset"
    print("  VICs", vics)
    print("  HF-VSDB", hf, " VCDB", None if vcdb is None else hex(vcdb))
    o = off
    while o + 18 <= 127 and (x[o] | x[o + 1]):
        dt.append(dtd(x[o:o + 18]))
        o += 18
    assert all(c == 0 for c in x[o:127]), "non-zero padding"
    for d in dt:
        print(f"  DTD {d['w']}x{d['h']} {d['pc'] / 1e6:.2f} MHz tot {d['ht']}x{d['vt']} {d['hz']:.3f} Hz")
        assert abs(d['hz'] - round(d['hz'])) < 0.01
        assert d['pc'] / 1e6 <= rng['pmax']
        assert rng['vmin'] <= round(d['hz']) <= rng['vmax']
        assert rng['hmin'] * 1000 <= d['pc'] / d['ht'] <= rng['hmax'] * 1000
    eff = hf['max'] if hf else tmds_max
    for v in vics:
        w, h, hz, pc = VIC[v]
        assert pc <= eff, f"VIC {v} needs {pc} MHz > sink max {eff}"
        assert rng['vmin'] <= hz <= rng['vmax']
        assert w <= 3840 and h <= 2160
    if hf:
        assert hf['scdc'] == 1 and hf['max'] > 340
    if any(VIC[v][3] > 340 for v in vics):
        assert hf and hf['scdc'], "594 MHz VIC without SCDC"
    for v in (16, 31, 4, 19):
        assert v in vics, f"VIC {v} (1080p/720p 60/50) missing"


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "src/drivers/hdmi_rx_rk3588.rs"
    src = open(path).read()
    m = re.search(r"pub const EDID_PNP_ID: \[u8; 2\] = \[0x([0-9A-Fa-f]{2}), 0x([0-9A-Fa-f]{2})\];", src)
    assert m, "EDID_PNP_ID not found"
    pnp = (int(m.group(1), 16), int(m.group(2), 16))
    lits = re.findall(r"pub const (EDID_\w+_RAW): \[u8; 256\] = \[(.*?)\];", src, re.S)
    assert len(lits) >= 2, "EDID literals not found"
    for name, body in lits:
        raw = bytes(int(t, 16) for t in re.findall(r"0x([0-9A-Fa-f]{2})", body))
        check(name.replace("_RAW", ""), finish(raw, pnp))
    print("ALL OK")


if __name__ == "__main__":
    main()
