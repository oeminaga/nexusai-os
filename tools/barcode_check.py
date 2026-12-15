#!/usr/bin/env python3
"""Prove the kernel's barcode encoders scan (2026-11-03).

Runs the host test `dump_corpus_for_reference_decoder` (tests/barcode_tests.rs)
to write every corpus symbol as a PBM, then decodes each with zxing-cpp — an
independent, widely deployed reader — and requires the decoded text and
format to equal what was encoded.  Dev-time evidence, not a CI gate: zxing-cpp
is a pip dependency (`pip install zxing-cpp numpy`), so CI pins the verified
symbols through the goldens in tests/barcode_tests.rs instead.

Usage: python3 tools/barcode_check.py [--keep DIR]
"""
import argparse
import os
import subprocess
import sys
import tempfile

FORMATS = {
    "qr": "QRCode",
    "code128": "Code128",
    "ean13": "EAN13",
    "upca": "UPCA",
    "datamatrix": "DataMatrix",
}


def read_pbm(path):
    import numpy as np

    with open(path) as fh:
        assert fh.readline().strip() == "P1"
        w, h = map(int, fh.readline().split())
        vals = fh.read().split()
    img = np.array([0 if v == "1" else 255 for v in vals], dtype=np.uint8)
    return img.reshape(h, w)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--keep", help="write the PBMs here and keep them")
    args = ap.parse_args()
    try:
        import zxingcpp
    except ImportError:
        sys.exit("barcode_check: needs `pip install zxing-cpp numpy`")

    out = args.keep or tempfile.mkdtemp(prefix="barcode-check-")
    os.makedirs(out, exist_ok=True)
    host = subprocess.check_output(["rustc", "-vV"], text=True)
    host = next(l.split()[1] for l in host.splitlines() if l.startswith("host:"))
    env = dict(os.environ, BARCODE_DUMP_DIR=os.path.abspath(out))
    subprocess.run(
        ["cargo", "test", "--locked", "--target", host, "--test", "barcode_tests",
         "dump_corpus_for_reference_decoder", "--", "--exact", "--quiet"],
        check=True, env=env, stdout=subprocess.DEVNULL,
    )
    fails = 0
    rows = open(os.path.join(out, "manifest.tsv")).read().splitlines()
    for row in rows:
        name, fmt, hexdata = row.split("\t")
        want = bytes.fromhex(hexdata)
        img = read_pbm(os.path.join(out, name))
        # UPC-A is EAN-13 with a leading 0 — the same bars — and zxing
        # reports it as EAN-13 unless asked for UPC-A specifically.
        fmts = getattr(zxingcpp.BarcodeFormat, FORMATS[fmt])
        res = zxingcpp.read_barcodes(img, formats=fmts)
        got = res[0] if res else None
        if fmt in ("ean13", "upca"):
            # Digits in; the reader returns them with the check digit.
            # zxing returns UPC-A in its 13-digit EAN form (leading 0).
            digits = ("0" if fmt == "upca" else "") + want.decode()
            ok = got is not None and got.text.startswith(digits) and \
                got.format.name == FORMATS[fmt]
        else:
            ok = got is not None and got.bytes == want and got.format.name == FORMATS[fmt]
        status = "OK  " if ok else "FAIL"
        detail = "" if ok else f"  got={got.format.name + ' ' + repr(got.bytes) if got else 'nothing'}"
        print(f"{status} {name:22} {want[:48]!r}{detail}")
        fails += not ok
    print(f"\n{len(rows) - fails}/{len(rows)} decoded by zxing-cpp")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
