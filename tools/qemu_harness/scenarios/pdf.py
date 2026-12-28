"""test-pdf: the `pdf` console verb on a staged disk (2026-12-28).

`/var/pdf/Demo Sheet.pdf` is tests/fixtures/pdf/modern.pdf.  With
`make test-pdf PDF_FILE=<file>` a real document is there as `real.pdf`; the
RK3588 brief datasheet is recognised and checked by its words.
"""
import os

from harness import QemuConsole, qemu_virt_argv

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


def run(kernel, log, cpu_args):
    disk = os.environ["NEXUSAI_PDF_TEST_DISK"]
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=["-drive", f"file={disk},if=none,format=raw,id=hd0", "-device", "virtio-blk-pci,drive=hd0", "-device", "virtio-gpu-pci"],
    )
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
        if os.environ.get("NEXUSAI_PDF_TEST_REAL"):
            out = con.run("pdf text /var/pdf/real.pdf", timeout=120)
            need(out, "--- page 1 of ")
            if "Rockchip" in out:
                need(out, "High Performance NPU", "PCIe3.0 (2x2,1x4,4x1)", "RK806-1", "words in pictures")
            print(out[:1500])
    print("test-pdf: PASS")
