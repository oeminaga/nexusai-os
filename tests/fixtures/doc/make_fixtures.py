#!/usr/bin/env python3
"""Write demo.docx, demo.pptx and demo.html (Python standard library only).

Written by hand so that no third-party document is in the repository; the
packing (deflate, directory) is Python's, so it checks the kernel's reader.
"""
import pathlib
import struct
import zipfile
import zlib

HERE = pathlib.Path(__file__).parent
R = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
P = "http://schemas.openxmlformats.org/presentationml/2006/main"
A = "http://schemas.openxmlformats.org/drawingml/2006/main"
HEAD = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\r\n'


def png():
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 2, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"\0\xff\0\0\0\xff\0" * 2)) + chunk(b"IEND", b""))


def rels(*items):
    rows = "".join(f'<Relationship Id="{i}" Type="{R}/{t}" Target="{to}"/>' for i, t, to in items)
    return f'{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{rows}</Relationships>'


def core(title):
    return (f'{HEAD}<cp:coreProperties xmlns:cp="c" xmlns:dc="http://purl.org/dc/elements/1.1/">'
            f'<dc:title>{title}</dc:title></cp:coreProperties>')


def write(name, files):
    with zipfile.ZipFile(HERE / name, "w", zipfile.ZIP_DEFLATED) as z:
        for path, body in files.items():
            z.writestr(zipfile.ZipInfo(path, (2026, 1, 1, 0, 0, 0)), body, zipfile.ZIP_DEFLATED)


def p(*runs, ppr=""):
    return f"<w:p>{ppr}" + "".join(runs) + "</w:p>"


def r(text, rpr=""):
    return f'<w:r>{rpr}<w:t xml:space="preserve">{text}</w:t></w:r>'


def tc(*paras, pr=""):
    return f"<w:tc><w:tcPr>{pr}</w:tcPr>" + "".join(paras) + "</w:tc>"


def num(level, n=1):
    return f'<w:pPr><w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="{n}"/></w:numPr></w:pPr>'


BODY = "".join([
    p(r("Pump "), r("report &amp; plan")),
    p(r("Caf\u00e9 \u20ac5"), "<w:r><w:tab/><w:t>right</w:t><w:br/><w:t>next</w:t></w:r>",
      ppr='<w:pPr><w:tabs><w:tab w:val="left" w:pos="1"/></w:tabs></w:pPr>'),
    p(r("first"), ppr=num(0)), p(r("inner"), ppr=num(1)), p(r("no list"), ppr=num(0, 0)),
    p(r("kept"), "<w:del><w:r><w:delText>deleted</w:delText></w:r></w:del>", "<w:ins>" + r(" inserted") + "</w:ins>",
      "<w:moveFrom>" + r("moved away") + "</w:moveFrom>", r("secret", "<w:rPr><w:vanish/></w:rPr>"),
      '<w:r><w:instrText>PAGE</w:instrText></w:r>', '<w:r><w:footnoteReference w:id="2"/></w:r>'),
    "<w:tbl>",
    "<w:tr>", tc(p(r("Signal"))), tc(p(r("Limits")), pr='<w:gridSpan w:val="2"/>'), "</w:tr>",
    "<w:tr>", tc(p(r("HR"))), tc(p(r("50"))), tc(p(r("120"))), "</w:tr>",
    "<w:tr>", tc(p(r("SpO2"))), tc(p(r("90")), p(r("(adult)"))), tc(p()), "</w:tr>",
    "</w:tbl>",
    p('<w:r><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><wp:inline><wp:docPr id="1" name="x" '
      'descr="Pump, front"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId5"/></pic:blipFill>'
      '</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></mc:Choice><mc:Fallback><w:pict>'
      '<v:imagedata r:id="rId5"/><w:t>again</w:t></w:pict></mc:Fallback></mc:AlternateContent></w:r>'),
    p('<w:r><w:drawing><wp:inline><a:graphic><a:graphicData><c:chart r:id="rId9"/></a:graphicData></a:graphic>'
      '</wp:inline></w:drawing></w:r>', '<w:r><w:sym w:font="Wingdings" w:char="F0FC"/></w:r>'),
])
FOOT = ('<w:footnote w:type="separator" w:id="0">' + p(r("never")) + '</w:footnote><w:footnote w:id="2">'
        + p(r("Checked by hand.")) + "</w:footnote>")


def sp(kind, *paras):
    ph = f'<p:ph type="{kind}"/>' if kind else ""
    return (f'<p:sp><p:nvSpPr><p:cNvPr id="2" name="s"/><p:cNvSpPr/><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:txBody>'
            + "".join(paras) + "</p:txBody></p:sp>")


def ap(text, lvl=0):
    pr = f'<a:pPr lvl="{lvl}"/>' if lvl else ""
    return f'<a:p>{pr}<a:r><a:rPr lang="en-US"><a:latin typeface="A" charset="0"/></a:rPr><a:t>{text}</a:t></a:r></a:p>'


def slide(body, root="sld", more=""):
    return (f'{HEAD}<p:{root} xmlns:p="{P}" xmlns:a="{A}" xmlns:r="{R}"{more}><p:cSld><p:spTree>{body}'
            f'</p:spTree></p:cSld></p:{root}>')


def cell(text, more=""):
    return f"<a:tc{more}><a:txBody>{ap(text) if text else '<a:p/>'}</a:txBody></a:tc>"


TABLE = ('<p:graphicFrame><a:graphic><a:graphicData><a:tbl><a:tr>' + cell("Step") + cell("Time") + "</a:tr><a:tr>"
         + cell("Fill", ' gridSpan="2"') + cell("", ' hMerge="1"') + "</a:tr><a:tr>" + cell("Run") + cell("5 min")
         + "</a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>")
PIC = ('<p:pic><p:nvPicPr><p:cNvPr id="4" name="Picture 3" descr="A valve"/></p:nvPicPr><p:blipFill>'
       '<a:blip r:embed="rId2"/></p:blipFill></p:pic>')

HTML = """<!DOCTYPE html>
<html><head><meta charset="windows-1252"><title>Pump &amp; valve
 page</title><style>p { color: red }</style>
<script>if (a < b) document.write("<p>never</p>");</script></head>
<body><!-- a > comment --><h1>Pump   list</h1><p>Caf\u00e9 &euro;5 &#x2264; 7 &#150; a &lt; b &unknown;<br>next
<p>second<ul><li>one<li>two<ol start=3><li>three</ol></ul>
<div hidden>not shown<div>nor this</div></div><div style="color:red; DISPLAY : none !important">nor that</div>
<table><caption>Table 1: Limits</caption><thead><tr><th>Signal<th colspan=2>Limits</thead>
<tr><td rowspan="2">HR<td>50<td>120<tr><td>=40+1<td>"130"</table>
<table role=presentation><tr><td>left<td>right</table>
<pre>a  b
  c</pre><img src="x.png" alt="Pump, front" title='a > b'><img src=y.png>
3 < 4 and 5 > 2</body></html>
"""

if __name__ == "__main__":
    write("demo.docx", {
        "[Content_Types].xml": HEAD + "<Types/>",
        "_rels/.rels": rels(("rId1", "officeDocument", "word/document.xml"),
                            ("rId2", "metadata/core-properties", "docProps/core.xml")),
        "docProps/core.xml": core("Pump report"),
        "word/document.xml": f'{HEAD}<w:document xmlns:w="{W}" xmlns:r="{R}"><w:body>{BODY}</w:body></w:document>',
        "word/_rels/document.xml.rels": rels(("rId3", "footnotes", "footnotes.xml"),
                                             ("rId5", "image", "media/image1.png")),
        "word/footnotes.xml": f'{HEAD}<w:footnotes xmlns:w="{W}">{FOOT}</w:footnotes>',
        "word/media/image1.png": png(),
    })
    write("demo.pptx", {
        "_rels/.rels": rels(("rId1", "officeDocument", "/ppt/presentation.xml")),
        # Shown in the order of the list, not of the file names.
        "ppt/presentation.xml": f'{HEAD}<p:presentation xmlns:p="{P}" xmlns:r="{R}"><p:sldIdLst>'
                                '<p:sldId id="256" r:id="rId8"/><p:sldId r:id="rId7" id="257"/></p:sldIdLst></p:presentation>',
        "ppt/_rels/presentation.xml.rels": rels(("rId7", "slide", "slides/slide1.xml"),
                                                ("rId8", "slide", "slides/slide2.xml")),
        "ppt/slides/slide1.xml": slide(sp("title", ap("Steps")) + TABLE + PIC, more=' show="0"'),
        "ppt/slides/slide2.xml": slide(sp("ctrTitle", ap("Pump"), ap("training")) + sp("body", ap("Open"), ap("the valve", 1))
                                       + sp("sldNum", ap("77"))),
        "ppt/slides/_rels/slide2.xml.rels": rels(("rId1", "notesSlide", "../notesSlides/notesSlide1.xml")),
        "ppt/notesSlides/notesSlide1.xml": slide(sp("body", ap("Speak slowly."), ap("Then stop.")) + sp("sldNum", ap("78")),
                                                 "notes"),
        "ppt/media/image1.png": png(),
    })
    (HERE / "demo.html").write_bytes(HTML.encode("cp1252"))
