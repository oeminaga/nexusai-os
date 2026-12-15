"""test-fonts: the font library end to end (2026-11-28).

A provisioned-key virtio disk carries font packs built by
`scripts/fetch_fonts.sh` (`make font-packs`): `inter` and `noto-serif` in
`/system/fonts`, plus `/var/fonttest/` with a good pack to install and a
corrupted one.  The kernel under test also EMBEDS `inter`.

Boot 1 (serial console + virtio-gpu, screenshots over QMP):
- `font list` shows builtin, the staged families and where they come from;
  with nothing saved the UI font is the image's own family (`inter`),
- `font install` refuses the corrupted pack with the parser's code (FP05)
  and accepts the good one; an unknown default is refused,
- an NXUI window drawn with the UI font = builtin and = inter differs, and
  neither frame is blank,
- a window with a medical widget (`vital`) is drawn the same under both —
  such windows stay wholly on the builtin font,
- Python: `gui.fonts()`, `gui.text_width(..., font=)` (unknown family =
  builtin width), `gui.draw_text(..., font=)`,
- `font sample` holds a specimen on the display until a key,
- `font remove inter` deletes the files and the embedded pack takes over,
- the changes are CONFIG_CHANGE audit rows (resource `font`).
Boot 2 (same disk): the installed family and the UI font survived.

Not in test-qemu-ci: needs the packs (network) and Pillow on the host.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def _ppm(path):
    """(width, height, rgb bytes) of a P6 screendump."""
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3][: w * h * 3]


def _rows(path, y0, y1):
    w, _h, rgb = _ppm(path)
    return rgb[y0 * w * 3 : y1 * w * 3]


def _distinct_colors(path):
    w, h, rgb = _ppm(path)
    return len({rgb[i : i + 3] for i in range(0, w * h * 3, 3 * 97)})


def _write_cmd(path, lines):
    body = ", ".join(repr(l) for l in lines)
    return f"python -c f=open('{path}','w'); f.write(chr(10).join([{body}])); f.close()"


def _app(doc_lines, tag):
    doc = ", ".join(repr(l) for l in doc_lines)
    return [
        "import ui",
        f"app = ui.load(chr(10).join([{doc}]))",
        f"print('FT-READY {tag}')",
        "app.run()",
        f"print('FT-DONE {tag}')",
    ]


PLAIN = [
    'window "Quarterly report"',
    '  heading "Typography"',
    '  label "The quick brown fox jumps over the lazy dog 0123456789"',
    '  label "Small print" size=s',
    '  button "Continue"',
]
SERIF = ['window "Serif" font=noto-serif', '  heading "Serif heading"', '  label "Body text in a serif face"']
MEDICAL = [
    'window "Bed overview"',
    '  label "Static caption"',
    '  row',
    '    vital src=hr lo=50 hi=120 digits=0 label="HR"',
    '  alarm_bar',
]

PY = [
    "import gui",
    "print('FT-FONTS', ','.join(gui.fonts()))",
    "print('FT-W', gui.text_width('Hello', 1), gui.text_width('Hello', 2, font='no-such'), gui.text_width('Hello', 2, font='inter'), gui.text_width('Hello', 2, font='inter', bold=True))",
    "print('FT-DRAW', gui.draw_text(10, 10, 'Hello', 0xFFFFFFFF, 0, 2, font='inter') - 10)",
]


def run(kernel, log, cpu_args):
    disk = os.environ.get("NEXUSAI_FONT_TEST_DISK") or os.path.join(REPO, ".state", "font-test", "disk.img")
    assert os.path.isfile(disk), f"staged font disk is missing: {disk}"
    tmp = tempfile.mkdtemp(prefix="fontq")
    sock = os.path.join(tmp, "qmp.sock")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ])
    shots_dir = os.path.join(os.path.dirname(os.path.abspath(log)), "font-shots")
    os.makedirs(shots_dir, exist_ok=True)
    shots = {}

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            def shot(name):
                time.sleep(3)  # the marker prints before the frame it announces
                path = os.path.join(shots_dir, name + ".ppm")
                qmp.screendump(path)
                shots[name] = path

            def show(script, tag, name):
                con.send_line("python run " + script)
                con.expect(r"FT-READY " + tag, 180)
                shot(name)
                qmp.tap("esc")
                con.expect(r"FT-DONE " + tag, 60)
                con.expect(r" % ", 60)

            con.run("font list", timeout=60)
            con.run("font install /var/fonttest/bad.nxf", timeout=60)
            con.run("font install /var/fonttest/jetbrains-mono-regular.nxf", timeout=120)
            con.run("font default no-such", timeout=60)
            con.run("font info jetbrains-mono", timeout=60)
            con.run("font license inter", timeout=60)
            con.run("font remove ../../var/fonttest/bad", timeout=60)

            con.run(_write_cmd("/var/ft_plain.py", _app(PLAIN, "plain")), timeout=120)
            con.run(_write_cmd("/var/ft_serif.py", _app(SERIF, "serif")), timeout=120)
            con.run(_write_cmd("/var/ft_med.py", _app(MEDICAL, "med")), timeout=120)
            con.run(_write_cmd("/var/ft_py.py", PY), timeout=120)

            con.run("font default builtin", timeout=60)
            show("/var/ft_plain.py", "plain", "plain-builtin")
            show("/var/ft_med.py", "med", "med-builtin")
            con.run("font default inter", timeout=60)
            show("/var/ft_plain.py", "plain", "plain-inter")
            show("/var/ft_med.py", "med", "med-inter")
            show("/var/ft_serif.py", "serif", "serif")

            con.run("python run /var/ft_py.py", timeout=180)

            con.send_line("font sample noto-serif")
            con.expect(r"press any key to close", 60)
            shot("sample")
            qmp.tap("spc")
            con.expect(r" % ", 60)

            con.run("font remove inter", timeout=60)
            con.run("font list", timeout=60)
            audit = con.run("log show event 200", timeout=120)
        finally:
            qmp.close()

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    # With nothing saved, the image's own family is the UI font (2026-11-28).
    assert re.search(r"(?m)^\* inter\s+regular\+bold\s+file \(overrides built-in\)\s+sizes 16,32,48,64,96", text), \
        "inter is not the initial UI font: %s" % log
    assert "font: default = builtin" in text, "font default builtin was refused"
    assert re.search(r"(?m)^  noto-serif\s+regular\s+file\s+sizes 16,32,48,64,96", text), "noto-serif not listed: %s" % log
    assert "font: refused FP05" in text, "corrupted pack was not refused with FP05"
    assert "font: installed jetbrains-mono regular" in text, "good pack was not installed"
    assert "font: no family 'no-such'" in text, "unknown default was not refused"
    assert re.search(r"family:\s+jetbrains-mono", text), "font info missing"
    assert "font: default = inter" in text
    # The embedded family carries its licence (the OFL must travel with it).
    assert "SIL Open Font License" in text and "The Inter Project Authors" in text, "font license inter: %s" % log
    assert "font: not a family name" in text, "a path was accepted as a family name by font remove"

    # Screens: both non-blank, and the plain window changes with the UI font.
    for name in ("plain-builtin", "plain-inter", "serif", "sample"):
        assert _distinct_colors(shots[name]) >= 2, f"{name} screenshot is blank ({shots[name]})"
    with open(shots["plain-builtin"], "rb") as a, open(shots["plain-inter"], "rb") as b:
        assert a.read() != b.read(), "the UI font did not change the plain window"
    with open(shots["plain-inter"], "rb") as a, open(shots["serif"], "rb") as b:
        assert a.read() != b.read()
    # A window with a medical widget keeps the builtin font: its title and
    # static caption rows are pixel-identical under both settings (the vital
    # tile itself shows live simulated values and is not compared).
    assert _rows(shots["med-builtin"], 0, 100) == _rows(shots["med-inter"], 0, 100), \
        "a medical window changed with the UI font (%s vs %s)" % (shots["med-builtin"], shots["med-inter"])
    assert _rows(shots["plain-builtin"], 0, 100) != _rows(shots["plain-inter"], 0, 100)

    m = re.search(r"FT-FONTS (\S+)", text)
    assert m and m.group(1).split(",")[0] == "builtin" and "inter" in m.group(1).split(","), "gui.fonts(): %s" % log
    m = re.search(r"FT-W (\d+) (\d+) (\d+) (\d+)", text)
    assert m, "gui.text_width did not run: %s" % log
    plain, unknown, inter, inter_bold = map(int, m.groups())
    # 5 builtin cells: 8 px each at scale 1; an unknown family is the builtin
    # font at the requested scale.
    assert plain == 40 and unknown == 80, f"builtin widths changed: {m.group(0)}"
    assert 0 < inter != 80 and inter_bold > 0, f"pack width: {m.group(0)}"
    m = re.search(r"FT-DRAW (\d+)", text)
    assert m and int(m.group(1)) == inter, "draw_text(font=) advance differs from text_width"

    assert re.search(r"font: removed inter \(2 pack file\(s\)\)", text), "inter files not removed"
    assert "font: inter now uses the built-in pack" in text
    assert re.search(r"(?m)^\* inter\s+regular\+bold\s+built-in\s", text), "embedded inter did not take over as default"
    rows = len(re.findall(r"target=font outcome=\w+", audit))
    assert rows >= 4, f"font audit rows missing ({rows}): {audit[-1500:]}"
    print("fonts: boot 1 PASS (list, install/refuse, UI font, medical window unchanged, python, sample, remove, audit)")

    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        out = con.run("font list", timeout=60)
    assert re.search(r"(?m)^\* inter\s", out), "UI font did not survive the reboot: %s" % out
    assert re.search(r"(?m)^  jetbrains-mono\s+regular\s+file\s", out), "installed pack did not survive the reboot"
    assert not re.search(r"(?m)^. inter\s.*file", out), "removed inter files came back"
    print("fonts: boot 2 PASS (installed family and UI font restored)")
