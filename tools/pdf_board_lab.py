#!/usr/bin/env python3
"""Serve the test PDFs of the board sheet over https (made-up content).

    python3 tools/pdf_board_lab.py [--ip <address>] [--port 8444] [--pdf <file>]

The device asks for post-quantum TLS 1.3, so this needs OpenSSL 3.5 or newer.
Prints the lines to type on the device.  Ctrl-C stops it; the certificate is
made for this run and deleted with it.  `--pdf` adds a file of your own as
/own.pdf.  Sheet: docs/evidence/board/2026-12-29-pdf-dicom-g1.md.
"""
import argparse
import hashlib
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile

FIXTURES = pathlib.Path(__file__).resolve().parents[1] / "tests/fixtures/pdf"


def photo_pdf(jpeg):
    """One page that shows one JPEG."""
    body = b"q 288 0 0 288 162 252 cm /Im Do Q"
    at = jpeg.index(b"\xff\xc0")
    h, w = (int.from_bytes(jpeg[at + n:at + n + 2], "big") for n in (5, 7))
    objects = [
        b"<</Type/Catalog/Pages 2 0 R>>",
        b"<</Type/Pages/Kids[3 0 R]/Count 1>>",
        b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</XObject<</Im 5 0 R>>>>>>",
        b"<</Length %d>>stream\n%s\nendstream" % (len(body), body),
        b"<</Type/XObject/Subtype/Image/Width %d/Height %d/ColorSpace/DeviceRGB/BitsPerComponent 8"
        b"/Filter/DCTDecode/Length %d>>stream\n%s\nendstream" % (w, h, len(jpeg), jpeg),
    ]
    out, marks = b"%PDF-1.4\n", []
    for i, o in enumerate(objects, 1):
        marks.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (i, o)
    table = b"".join(b"%010d 00000 n \n" % m for m in marks)
    return out + b"xref\n0 6\n0000000000 65535 f \n%strailer\n<</Size 6/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % (
        table, len(out))


def files(own=None):
    jpeg = (FIXTURES / "restart.jpg").read_bytes()
    # The second half of the picture is missing, with a proper end marker.
    cut = jpeg[:len(jpeg) // 2 + jpeg.index(b"\xff\xda") // 2] + b"\xff\xd9"
    out = {
        "text.pdf": (FIXTURES / "modern.pdf").read_bytes(),
        "parts.pdf": (FIXTURES / "parts.pdf").read_bytes(),
        "photo.pdf": photo_pdf(jpeg),
        "cut.pdf": photo_pdf(cut),
        "bad.pdf": b"<html>not a PDF file</html>",
    }
    if own:
        out["own.pdf"] = own.read_bytes()
    return out


def own_address():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect(("192.0.2.1", 9))  # sends nothing, only picks the interface
        return s.getsockname()[0]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ip")
    ap.add_argument("--port", type=int, default=8444)
    ap.add_argument("--pdf", type=pathlib.Path)
    a = ap.parse_args()
    ip, openssl = a.ip or own_address(), shutil.which("openssl")
    if not openssl:
        sys.exit("openssl not found")
    with tempfile.TemporaryDirectory(prefix="pdf-lab-") as tmp:
        tmp = pathlib.Path(tmp)
        www = tmp / "www"  # the server hands out its whole folder: the key stays outside
        www.mkdir()
        for name, body in files(a.pdf).items():
            head = b"HTTP/1.0 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body)
            (www / name).write_bytes(head + body)
        made = subprocess.run([openssl, "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", "k.pem", "-out",  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host lab tool; openssl comes from the developer's own PATH, arguments are a list and no shell is used
                               "c.pem", "-subj", f"/CN={ip}", "-days", "2"], cwd=tmp, capture_output=True)
        if made.returncode:
            sys.exit("this openssl cannot make an ML-DSA-65 key: OpenSSL 3.5 or newer is needed")
        der = subprocess.run([openssl, "x509", "-in", "c.pem", "-outform", "DER"], cwd=tmp, capture_output=True,  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host lab tool; openssl comes from the developer's own PATH, arguments are a list and no shell is used
                             check=True).stdout
        print(f"On the device:\n\nserver-pin add {ip} {hashlib.sha256(der).hexdigest()}\nmkdir /var/pdf")
        for name in files(a.pdf):
            print(f"pdf fetch https://{ip}:{a.port}/{name} /var/pdf/{name}")
        print("\nServing. Ctrl-C stops it.", flush=True)
        try:
            subprocess.run([openssl, "s_server", "-accept", str(a.port), "-tls1_3", "-cert", str(tmp / "c.pem"),  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host lab tool; openssl comes from the developer's own PATH, arguments are a list and no shell is used
                            "-key", str(tmp / "k.pem"), "-groups", "X25519MLKEM768", "-HTTP"], cwd=www, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL)
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
