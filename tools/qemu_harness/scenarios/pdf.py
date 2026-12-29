"""test-pdf: the `pdf` and `doc` console verbs on a staged disk (2026-12-28).

The files for `doc` are tests/fixtures/doc/demo.*; the scripts beside them.

`/var/pdf/Demo Sheet.pdf` is tests/fixtures/pdf/modern.pdf.  With
`make test-pdf PDF_FILE=<file>` a real document is there as `real.pdf`; the
RK3588 brief datasheet is recognised and checked by its words.

`/var/pdf/parts.pdf` has two tables and a figure.  The same file is served by a
host `openssl s_server` (OpenSSL >= 3.5: the device asks for post-quantum TLS)
for the address leg: refused without trust, opened with a pin, and closed again
for scripts, because an address typed by a person counts for that one line.
"""
import binascii
import hashlib
import os
import pathlib
import re
import struct
import subprocess
import tempfile
import time
import zlib

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

DEMO = "/var/pdf/Demo Sheet.pdf"


def need(out, *words):
    for w in words:
        if w not in out:
            raise AssertionError(f"{w!r} missing in:\n{out}")


def python(con):
    """The `pdf` module; the scripts are tests/fixtures/pdf/device/*.py."""
    need(con.run("python run /sandbox/pages.py", timeout=120),
         "N 2 Demo datasheet 1 2", "T True 1 1 None", "I [1, 2] True", "B True True", "L True")
    # A file the ACL closes stays closed to the module.
    con.run("fs acl set deny /var/pdf/closed.pdf")
    need(con.run("python run /sandbox/refuse.py", timeout=120),
         "R1 ValueError not a PDF file", "R2 ValueError not a PDF file", "R3 OSError",
         "R4 IndexError no such page", "R5 TypeError", "R6 OSError", "after")
    con.send_line("python run /sandbox/loop.py")
    con.expect(r"\nGO", timeout=60)
    con.send_raw(b"\x03")
    con.expect(r"KeyboardInterrupt", timeout=30)
    need(con.run("python -c import pdf; print(6 * 7)"), "42")


def png(data):
    """Width and height; the picture data must be whole."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", data[:8]
    at, z = 8, b""
    while at < len(data):
        n, kind = struct.unpack(">I4s", data[at:at + 8])
        body = data[at + 8:at + 8 + n]
        assert zlib.crc32(kind + body) == struct.unpack(">I", data[at + 8 + n:at + 12 + n])[0], kind
        if kind == b"IHDR":
            w, h = struct.unpack(">II", body[:8])
        z += body if kind == b"IDAT" else b""
        at += n + 12
    assert len(zlib.decompress(z)) == h * (w * 3 + 1)
    return w, h


def parts(con):
    """Tables and figures, console and module."""
    f = "/var/pdf/parts.pdf"
    need(con.run(f"pdf tables {f}"), "page 1 table 1: 2 rows, 2 columns. Table 1: Limits", "  VDD, core | 0.75 V",
         "columns are a guess", "  A2 | 3.0 | 3.6")
    need(con.run(f"pdf tables {f} to /var/pdf/my tables.csv"), "2 table(s) written")
    need(con.run("cat /var/pdf/my tables.csv"), 'Name,Value', '"VDD, core",0.75 V', "A1,1.7,1.9")
    need(con.run(f"pdf figures {f}"), "page 1 figure 1: 42 x 21 mm. Figure 1: Two boxes")
    need(con.run(f"pdf figures {f} 1 to /var/pdf/figs"), "/var/pdf/figs/p1-1.png: ", "1 of 1 figure(s) written")
    need(con.run("ls /var/pdf/figs"), "p1-1.png")
    need(con.run(f"pdf figures {f} to /system"), "denied by write policy")
    need(con.run("pdf tables /var/pdf/Demo Sheet.pdf 2"), "no table found")
    out = con.run("python run /sandbox/parts.py", timeout=240)
    need(out, "A True Table 1: Limits [['Name', 'Value'], ['VDD, core', '0.75 V']] [100, 660, 400, 700]",
         "G False [['Pin', 'Min', 'Max'], ['A1', '1.7', '1.9'], ['A2', '3.0', '3.6']]",
         "F <pdf figure 1 of page 1> Figure 1: Two boxes png ", " 0 True", "P png 1224 1584")
    assert out.count("\nE ") == 2, out
    m = re.search(r"PNG ([0-9a-f]+)", out)
    w, h = png(binascii.unhexlify(m.group(1)))
    assert 1.9 < w / h < 2.1, (w, h)


def documents(con):
    """`doc`: HTML, Word and PowerPoint; the verb shares its plumbing with `pdf`."""
    word, talk, page = "/var/pdf/Pump report.docx", "/var/pdf/demo.pptx", "/var/pdf/demo.html"
    need(con.run(f"doc info {word}"), "kind: docx", "title: Pump report", "1 table(s), 1 picture(s)")
    out = con.run(f"doc text {word}")
    need(out, "Pump report & plan", "- first", "HR | 50 | 120", "[2] Checked by hand.", "1 chart(s)")
    for w in ("deleted", "moved away", "secret", "never"):
        assert w not in out, out
    need(con.run(f"doc tables {word} to /var/pdf/limits.csv"), "1 table(s) written")
    need(con.run("cat /var/pdf/limits.csv"), "HR,50,120")
    need(con.run(f"doc pictures {word} to /var/pdf/pics"), "picture 1: png, ", "1 of 1 picture(s) written")
    need(con.run("ls /var/pdf/pics"), "p1.png")
    need(con.run(f"doc info {talk}"), "slides: 2", "Pump training", "Steps")
    out = con.run(f"doc text {talk} 1")
    need(out, "--- slide 1 of 2 ---", "Notes: Speak slowly.")
    assert "slide 2 of" not in out, out
    need(con.run(f"doc text {talk} 2"), "--- slide 2 of 2 (hidden) ---", "Run | 5 min")
    need(con.run(f"doc text {talk} 3"), "the file has 2 slide(s)")
    out = con.run(f"doc text {page}")
    need(out, "Pump list", "Signal | Limits", "3. three")
    assert "nor this" not in out and "document.write" not in out, out
    need(con.run(f"doc tables {page} to /var/pdf/page.csv"), "1 table(s) written")
    need(con.run("cat /var/pdf/page.csv"), "'=40+1")
    need(con.run(f"doc pictures {page}"), "only links to its pictures")
    need(con.run(f"doc save {talk} /var/pdf/talk.txt"), "written to /var/pdf/talk.txt")
    need(con.run("cat /var/pdf/talk.txt"), "--- slide 1 of 2 ---", "the valve")
    need(con.run(f"doc save {talk} /system/x.txt"), "denied by write policy")
    need(con.run(f"doc save {talk} /var/pdf/x.docx"), "may not end like")
    need(con.run(f"doc index {talk}"), "2 slide(s)", "chunk(s) indexed")
    need(con.run("rag query Speak slowly training"), "demo.pptx#s1")
    # `doc` takes a PDF too.
    need(con.run(f"doc text {DEMO} 1"), "--- page 1 of 2 ---", "Quad Core")
    need(con.run(f"doc find {DEMO} clock max"), "page 1: Clock (max): 2.4 GHz")
    need(con.run(f"doc find {talk} where to speak slowly"), "slide 1: Notes: Speak slowly.")
    need(con.run(f"doc find {word} HR"), "HR | 50 | 120")
    need(con.run(f"doc find {word} zebra"), "doc: these words are not in the text")
    need(con.run("doc text /var/pdf/bad.pdf"), "pdf: not a PDF file")
    need(con.run("doc"), "doc: usage")
    need(con.run("python run /sandbox/doc_read.py", timeout=120),
         "W docx Pump report 1 ['HR', '50', '120'] [('png', True)]", "S 2 Pump training False True 1",
         "H html Pump & valve page Table 1: Limits [] True", "E1 ValueError not an HTML", "E2 IndexError", "E3 OSError",
         "E4 ValueError this is a PDF", "E5 OSError", "end")


def agent(con):
    """Tools and skills over `doc`: what the agent reads, and what it may not do by itself."""
    word, talk = "/var/pdf/Pump report.docx", "/var/pdf/demo.pptx"
    need(con.run("agent route summarize the document /var/pdf/demo.pptx"), "document-summary")
    con.run("agent autonomy advisory")
    need(con.run(f"fault as-agent doc find {talk} speak slowly"), "slide 1: Notes: Speak slowly.")
    need(con.run("fault as-agent doc text /var/pdf/closed.pdf"), "denied by ACL")
    # Typed requests: the command comes from the words, the name as typed.
    need(con.run(f"summarize the document {talk}", timeout=120), f"doc text {talk}", "slide 1 of 2")
    need(con.run(f"what does {word} say about zzyzx", timeout=120), f"doc find {word} zzyzx", "not in the text")
    need(con.run(f"find slowly in {talk}", timeout=120), f"doc find {talk} slowly", "Speak slowly")
    need(con.run(f"show the tables in {word}", timeout=120), f"doc tables {word}")
    out = con.run(f"check the firewall then summarize the document {talk}", timeout=120)
    need(out, "fw status", f"doc text {talk}")
    con.run("agent autonomy off")
    for ask in (f"show the tables in {word}", f"what does {word} say about pump"):
        out = con.run(ask, timeout=120)
        assert "HR | 50" not in out and "Pump" not in out.replace(word, ""), out
    con.run("agent autonomy advisory")
    out = con.run("read /var/pdf/closed.pdf", timeout=120)
    need(out, "denied by ACL")
    con.run("agent autonomy full")
    out = con.run(f"agent skill run document-summary file={talk}", timeout=120)
    need(out, "Pump training")
    need(con.run(f"agent skill run document-answer file={talk} words=slowly", timeout=120), "Speak slowly")
    need(con.run(f"agent skill run document-to-rag file={talk} topic=slowly", timeout=120), "chunk(s) indexed")
    con.run(f"doc info {word}")


def serve(tmp):
    """-> (server process, port, sha256 of its certificate)"""
    body = pathlib.Path("tests/fixtures/pdf/parts.pdf").read_bytes()
    head = b"HTTP/1.0 %s\r\nContent-Length: %d\r\nConnection: close\r\n\r\n"
    (tmp / "a.pdf").write_bytes(head % (b"200 OK", len(body)) + body)
    (tmp / "web").write_bytes(head % (b"200 OK", 6) + b"<html>")
    page = pathlib.Path("tests/fixtures/doc/demo.html").read_bytes()
    (tmp / "page").write_bytes(head % (b"200 OK", len(page)) + page)
    (tmp / "moved").write_bytes(b"HTTP/1.0 302 Found\r\nLocation: /a.pdf\r\nContent-Length: 0\r\n\r\n")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ML-DSA-65", "-nodes", "-keyout", "k.pem", "-out", "c.pem",
                    "-subj", "/CN=10.0.2.2", "-days", "2"], check=True, capture_output=True, cwd=tmp)
    der = subprocess.run(["openssl", "x509", "-in", "c.pem", "-outform", "DER"], check=True, capture_output=True,
                         cwd=tmp).stdout
    port = free_tcp_port()
    server = subprocess.Popen(["openssl", "s_server", "-accept", f"127.0.0.1:{port}", "-tls1_3", "-cert", "c.pem",
                               "-key", "k.pem", "-groups", "X25519MLKEM768", "-HTTP"], cwd=tmp,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)
    assert server.poll() is None, "openssl s_server ended"
    return server, port, hashlib.sha256(der).hexdigest()


def address(con, port, pin):
    base = f"https://10.0.2.2:{port}"
    con.wait_transcript(r"dhcp lease acquired|ip=10\.0\.2\.15", timeout=180)
    need(con.run(f"pdf info {base}/a.pdf", timeout=120), "pdf: no secure connection", "server-pin add")
    con.run(f"server-pin add 10.0.2.2 {pin}", expect=r"server-pin: (added|.*already exists)")
    need(con.run(f"pdf tables {base}/a.pdf", timeout=120), "VDD, core | 0.75 V")
    need(con.run(f"pdf fetch {base}/a.pdf /var/pdf/got.pdf", timeout=120), "bytes written to /var/pdf/got.pdf")
    need(con.run("pdf text /var/pdf/got.pdf"), "Two boxes")
    need(con.run(f"pdf fetch {base}/web /var/pdf/web.pdf", timeout=120), "something else than a PDF file")
    need(con.run("pdf info /var/pdf/web.pdf"), "file not found")
    need(con.run(f"doc text {base}/page", timeout=120), "HR | 50 | 120")
    need(con.run(f"doc fetch {base}/page /var/pdf/got.html", timeout=120), "bytes written to /var/pdf/got.html")
    need(con.run(f"doc fetch {base}/a.pdf /var/pdf/no.html", timeout=120), "something else than HTML")
    need(con.run(f"pdf info {base}/moved", timeout=120), "answered 302")
    need(con.run("pdf info http://10.0.2.2/a.pdf"), "only https://")
    con.run(f"write /var/pdf/url {base}/a.pdf")
    # Nothing typed above opened the server for a script, nor for the agent.
    refused = "this server is not on the outbound allow-list"
    out = con.run("python run /sandbox/url.py", timeout=120)
    assert out.count("U OSError " + refused) == 2, out
    need(out, "U OSError only https://")
    need(con.run(f"fault as-agent pdf info {base}/a.pdf"), refused)
    need(con.run(f"fault as-agent doc text {base}/page"), refused)
    # An address in the line a person typed: also for the agent's step and a script.
    con.run("agent autonomy advisory")
    out = con.run(f"what does {base}/page say about HR", timeout=120)
    need(out, f"doc find {base}/page HR", "HR | 50 | 120")
    need(con.run(f"show the tables in {base}/a.pdf", timeout=120), "VDD, core | 0.75 V")
    con.run("agent autonomy full")
    one = f"python -c import doc; print('T', 'HR' in doc.text('{base}/page'))"
    need(con.run(one, timeout=120), "T True")
    need(con.run(one.replace("/page'", "/pa' + 'ge'"), timeout=120), refused)
    # ... and gone with the line.
    need(con.run(f"fault as-agent doc text {base}/page"), refused)
    # A server the operator put on the list is open to a script.
    con.run(f"net http3 probe 10.0.2.2:{port}", timeout=120)
    need(con.run("python run /sandbox/url.py", timeout=120), "U 1 ['VDD, core', '0.75 V']")


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_PDF_TEST_DISK"]
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=["-drive", f"file={disk},if=none,format=raw,id=hd0", "-device", "virtio-blk-pci,drive=hd0", "-device", "virtio-gpu-pci",
               "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0"],
    )
    tmp = tempfile.TemporaryDirectory(prefix="test-pdf-")
    server, port, pin = serve(pathlib.Path(tmp.name))
    try:
        walk(argv, log, port, pin)
    finally:
        server.terminate()
        server.wait(timeout=10)
        tmp.cleanup()


def walk(argv, log, port, pin):
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        need(con.run(f"pdf info {DEMO}"), "title: Demo datasheet", "pages: 2", "page 2: 1 characters, 1 picture(s)")
        out = con.run(f"pdf text {DEMO}")
        need(out, "--- page 1 of 2 ---", "Quad Core", "Clock (max): 2.4 GHz", "ABCD x", "In a form")
        need(out, "words in pictures are not read (no OCR)")
        out = con.run(f"pdf text {DEMO} 1 layout")
        if "page 2 of 2" in out:
            raise AssertionError("a page nobody asked for")
        need(out, "Cores      ")
        need(con.run(f"pdf text {DEMO} 9"), "the file has 2 page(s)")
        need(con.run("pdf text /var/pdf/bad.pdf"), "pdf: not a PDF file")
        need(con.run("pdf text /var/pdf/none.pdf"), "pdf: file not found")
        need(con.run("pdf"), "pdf: usage")
        need(con.run(f"pdf save {DEMO} /var/pdf/out.txt"), "2 page(s)", "written to /var/pdf/out.txt")
        need(con.run("cat /var/pdf/out.txt"), "Quad Core")
        need(con.run(f"pdf save {DEMO} /system/out.txt"), "denied by write policy")
        need(con.run(f"pdf save {DEMO} /var/pdf/x.pdf"), "may not end in .pdf")
        need(con.run(f"pdf index {DEMO}"), "chunk(s) indexed")
        need(con.run("rag query Quad Core Clock GHz"), "Demo Sheet.pdf#p1")
        python(con)
        parts(con)
        documents(con)
        agent(con)
        address(con, port, pin)
        if os.environ.get("NEXUSAI_PDF_TEST_REAL"):
            out = con.run("pdf text /var/pdf/real.pdf", timeout=120)
            need(out, "--- page 1 of ")
            if "Rockchip" in out:
                need(out, "High Performance NPU", "PCIe3.0 (2x2,1x4,4x1)", "RK806-1", "words in pictures")
            print(out[:1500])
            print(con.run("pdf figures /var/pdf/real.pdf to /var/pdf/real", timeout=240))
    print("test-pdf: PASS")
