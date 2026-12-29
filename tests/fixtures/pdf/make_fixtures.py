#!/usr/bin/env python3
"""Write modern.pdf and parts.pdf (Python standard library only).

parts.pdf has a table with lines, one without, and a figure.  modern.pdf has the same structure as a datasheet exported by a word processor: compressed
cross-reference stream (PNG predictor), objects in an object stream, a
WinAnsi font with kerned TJ strings, a two-byte font with /ToUnicode, a page
whose words are a picture.  Written by hand so that no third-party document is
in the repository.
"""
import pathlib
import struct
import zlib


def stream(extra, body):
    z = zlib.compress(body, 9)
    return b"<<%s/Filter/FlateDecode/Length %d>>stream\r\n%s\r\nendstream" % (extra, len(z), z)


CMAP = b"""/CIDInit /ProcSet findresource begin
1 begincodespacerange <0000> <FFFF> endcodespacerange
2 beginbfrange
<0010> <0013> <0041>
<0020> <0021> [<03B1> <FB01>]
endbfrange
1 beginbfchar
<0030> <00200078>
endbfchar"""
PAGE1 = b"""q BT /F1 20 Tf 1 0 0 1 72 720 Tm [(Quad)-300(C)4(ore)] TJ ET Q
BT /F1 10 Tf 72 700 Td (Clock \\(max\\): 2.4 GHz) Tj 0 -12 Td (caf\\351 \\200 5) Tj ET
BT /F2 10 Tf 72 676 Td <0010001100120013> Tj <0030> Tj 14 TL T* <00200021> Tj <0099> Tj ET
BT /F1 10 Tf 1 0 0 1 72 600 Tm (Name) Tj 1 0 0 1 300 600 Tm (Value) Tj ET
BT /F1 10 Tf 1 0 0 1 72 588 Tm (Cores) Tj 1 0 0 1 300 588 Tm (8) Tj ET
/Fm Do"""
PAGE2 = b"q 500 0 0 700 50 50 cm /Im Do Q BT /F1 10 Tf 72 20 Td (2) Tj ET"

plain = {
    6: stream(b"", PAGE1),
    7: stream(b"", PAGE2),
    8: stream(b"", CMAP),
    9: stream(b"/Type/XObject/Subtype/Image/Width 2/Height 2/ColorSpace/DeviceGray/BitsPerComponent 8", bytes(4)),
    10: stream(b"/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Matrix[1 0 0 1 72 500]/Resources<</Font<</F1 4 0 R>>>>",
               b"BT /F1 10 Tf (In a form) Tj ET"),
}
packed = {
    1: b"<</Type/Catalog/Pages 2 0 R>>",
    2: b"<</Type/Pages/Kids[3 0 R 11 0 R]/Count 2/Resources<</Font<</F1 4 0 R/F2 5 0 R>>/XObject<</Im 9 0 R/Fm 10 0 R>>>>>>",
    3: b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 6 0 R>>",
    4: b"<</Type/Font/Subtype/TrueType/BaseFont/Demo/Encoding/WinAnsiEncoding/FirstChar 32/LastChar 255/Widths 12 0 R>>",
    5: b"<</Type/Font/Subtype/Type0/BaseFont/Demo2/Encoding/Identity-H/DescendantFonts[13 0 R]/ToUnicode 8 0 R>>",
    11: b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents[7 0 R]>>",
    12: b"[" + b"500 " * 224 + b"]",
    13: b"<</Type/Font/Subtype/CIDFontType2/BaseFont/Demo2/DW 600/W[16[700 700]18 19 650]>>",
    14: b"<</Title(Demo datasheet)>>",
}
out = bytearray(b"%PDF-1.5\r\n%\xa1\xb3\xc5\xd7\r\n")
rows = {0: (0, 0, 65535)}
head, body = b"", b""
for i, (n, o) in enumerate(packed.items()):
    head += b"%d %d " % (n, len(body))
    body += o + b" "
    rows[n] = (2, 15, i)
plain[15] = stream(b"/Type/ObjStm/N %d/First %d" % (len(packed), len(head)), head + body)
for n, o in plain.items():
    rows[n] = (1, len(out), 0)
    out += b"%d 0 obj\r\n%s\r\nendobj\r\n" % (n, o)
rows[16] = (1, len(out), 0)
table, above = b"", bytes(7)
for n in range(17):
    row = struct.pack(">BIH", *rows[n])
    table += b"\x02" + bytes((a - b) & 255 for a, b in zip(row, above))
    above = row
at = len(out)
out += b"16 0 obj\r\n" + stream(
    b"/Type/XRef/W[1 4 2]/Index[0 17]/Size 17/Root 1 0 R/Info 14 0 R/DecodeParms<</Columns 7/Predictor 12>>", table)
out += b"\r\nendobj\r\nstartxref\r\n%d\r\n%%%%EOF\r\n" % at
pathlib.Path(__file__).with_name("modern.pdf").write_bytes(out)


# parts.pdf: written the old way, nothing compressed.
def say(x, y, words):
    return b"BT /F1 10 Tf %d %d Td (%s) Tj ET\n" % (x, y, words)


page = b"1 w\n"
for y in (700, 680, 660):
    page += b"100 %d m 400 %d l S\n" % (y, y)
for x in (100, 250, 400):
    page += b"%d 660 m %d 700 l S\n" % (x, x)
page += say(100, 712, b"Table 1: Limits")
for x, y, words in ((110, 686, b"Name"), (260, 686, b"Value"), (110, 666, b"VDD, core"), (260, 666, b"0.75 V")):
    page += say(x, y, words)
for y, row in ((620, (b"Pin", b"Min", b"Max")), (606, (b"A1", b"1.7", b"1.9")), (592, (b"A2", b"3.0", b"3.6"))):
    for x, words in zip((100, 220, 340), row):
        page += say(x, y, words)
page += b"1 0 0 rg 100 400 60 60 re f 0 0 1 rg 160 400 60 60 re f 0 g\n"
page += say(100, 385, b"Figure 1: Two boxes")
objects = [
    b"<</Type/Catalog/Pages 2 0 R>>",
    b"<</Type/Pages/Kids[3 0 R]/Count 1>>",
    b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>",
    b"<</Length %d>>stream\n%s\nendstream" % (len(page), page),
    b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/FirstChar 32/LastChar 126/Widths[%s]>>" % (b"500 " * 95),
]
out = bytearray(b"%PDF-1.4\n")
table = b"0000000000 65535 f \n"
for i, o in enumerate(objects, 1):
    table += b"%010d 00000 n \n" % len(out)
    out += b"%d 0 obj\n%s\nendobj\n" % (i, o)
at = len(out)
out += b"xref\n0 6\n%strailer\n<</Size 6/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % (table, at)
pathlib.Path(__file__).with_name("parts.pdf").write_bytes(out)
