"""test-barcode: barcodes on the device display, end to end (2026-11-03).

Drives every surface over the serial console and the virtio-gpu display:
- the `barcode` console verb draws a QR and a Code 128 full screen and
  prints the half-block preview; a key (QMP) closes it and the prompt
  returns; a wrong EAN-13 check digit is refused with its error code,
- the `barcode` Python module encodes (matrix API) and raises ValueError
  with the stable code on bad input,
- an NXUI document with a `barcode` widget renders a Data Matrix through
  BOTH renderers (native, and ui.py's python renderer), and `app.set`
  changes it live,
- the `badge` GUI template (2026-11-04) renders a QR code of the two names
  typed into it, and New starts the next entry,
- the automatic pointer (2026-11-04): a template that never draws one still
  shows it and restores the pixels it covered when it moves, and the badge
  and form templates work by keyboard (Tab between fields, Show code / New / Save),
- an agent panel (`agent config panel`, like the Refine picker) closes to the same
  start logo screen a GUI app exit restores.

When zxing-cpp is importable on the host (`pip install zxing-cpp numpy`)
every on-screen symbol is screenshotted over QMP and DECODED — the proof
that what the display shows actually scans.  Without it the serial checks
still run and the decode step reports that it was skipped.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp, has_pointer

try:
    import numpy as np
    import zxingcpp
except ImportError:  # CI runners: serial assertions only
    zxingcpp = None


def _decode(ppm_path):
    """All (format, text) zxing finds in a P6 screendump."""
    with open(ppm_path, "rb") as fh:
        data = fh.read()
    # P6\n<w> <h>\n<max>\n<rgb...>
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    img = np.frombuffer(parts[3][: w * h * 3], dtype=np.uint8).reshape(h, w, 3)
    gray = img.mean(axis=2).astype(np.uint8)
    return [(r.format.name, r.text) for r in zxingcpp.read_barcodes(gray)]


def _write_cmd(path, lines):
    body = ", ".join(repr(l) for l in lines)
    return f"python -c f=open('{path}','w'); f.write(chr(10).join([{body}])); f.close()"


ERR = [
    "import barcode",
    "try:",
    "    barcode.encode('ean13', '12')",
    "except ValueError as e:",
    "    print('BC-ERR', e)",
]

APP = [
    "import ui",
    "r = R",
    "app = ui.load(chr(10).join(['window \"Label\"', '  barcode #tag \"Sample\" format=datamatrix value=\"SN-0042\" h=300', '  button \"Next\"']), renderer=r)",
    "def nxt(e):",
    "    app.set('tag', 'SN-0043')",
    "    print('BC-NEXT')",
    "app.on('next')(nxt)",
    "print('BC-READY ' + r)",
    "app.run()",
    "print('BC-DONE')",
]


REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def _template_body(name, values):
    """A template body read out of assets/gui_templates/<name>.py (no copy to
    drift), rendered the way `render` does for plain values (no quotes or
    backslashes)."""
    body = open(os.path.join(REPO, "assets", "gui_templates", name + ".py")).read()
    for slot, value in values.items():
        body = body.replace("{{%s}}" % slot, value)
    assert "{{" not in body, name
    return body


def _badge_body(title):
    # field3 empty, so the window shows the two default name fields; QR and
    # no save path (2026-11-04 slots), the template's defaults.
    return _template_body(
        "badge",
        {"title": title, "field1": "First name", "field2": "Last name", "field3": "",
         "symbology": "qr", "save_path": ""},
    )


def _upload_cmds(path, body, chunk=300):
    """`python -c` appends that rebuild `body` at `path` under CLI_MAX_LINE (512)."""
    cmds = ["python -c f=open('%s','w'); f.close()" % path]
    for i in range(0, len(body), chunk):
        cmds.append("python -c f=open('%s','a'); f.write(%r); f.close()" % (path, body[i : i + chunk]))
    return cmds


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="bcq")
    sock = os.path.join(tmp, "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    shots = []  # (ppm, expected format, expected text)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            shots_dir = os.path.join(os.path.dirname(os.path.abspath(log)), "barcode-shots")
            os.makedirs(shots_dir, exist_ok=True)

            def shot(name, fmt, text):
                # Kept next to the serial log so a failed decode can be inspected.
                # The markers print BEFORE the frame they announce is drawn
                # (BC-READY precedes app.run(), BC-NEXT precedes the redraw),
                # so let the frame land first.
                time.sleep(3)
                path = os.path.join(shots_dir, name + ".ppm")
                qmp.screendump(path)
                shots.append((path, fmt, text))

            # Console verb: QR, full screen, key closes.
            con.send_line("barcode qr HELLO NEXUS")
            con.expect(r"press any key to close", 60)
            shot("console-qr", "QRCode", "HELLO NEXUS")
            qmp.tap("spc")
            con.expect(r" % ", 60)
            con.send_line("barcode code128 LOT-42")
            con.expect(r"press any key to close", 60)
            shot("console-c128", "Code128", "LOT-42")
            qmp.tap("spc")
            con.expect(r" % ", 60)
            con.run("barcode ean13 4006381333932", timeout=60)

            # Python module.
            con.run(
                "python -c import barcode; s=barcode.encode('datamatrix','SN-0042'); "
                "print('BC-DM', s.width, s.height, s.get(0, 0), s.get(1, 0))",
                timeout=120,
            )
            con.run(_write_cmd("/var/bc_err.py", ERR), timeout=120)
            con.run("python -c exec(open('/var/bc_err.py').read())", timeout=120)

            # NXUI widget, both renderers.
            con.run(_write_cmd("/var/bc_app.py", APP), timeout=120)
            for renderer in ("native", "python"):
                con.send_line(
                    "python -c R='%s'; exec(open('/var/bc_app.py').read())"
                    % renderer
                )
                con.expect(r"BC-READY " + renderer, 180)
                shot("nxui-" + renderer, "DataMatrix", "SN-0042")
                qmp.tap("ret")  # focus starts on Next: app.set the barcode
                con.expect(r"BC-NEXT", 60)
                shot("nxui-%s-set" % renderer, "DataMatrix", "SN-0043")
                qmp.tap("esc")
                con.expect(r"BC-DONE", 60)
                con.expect(r" % ", 60)

            # `badge` template: two names typed over QMP, ENTER shows the QR of
            # both, New clears for the next visitor, ESC quits.  Then the automatic
            # pointer.
            for cmd in _upload_cmds("/var/badge.py", _badge_body("Visitor")):
                con.run(cmd, timeout=120)
            # `python run` is the agent's own launch path ("action -> python
            # run /agent-chat.py"): it opens the GUI session that gives
            # _gui.get_screen_size() the display mode; a bare `python -c`
            # reports (0, 0) and would lay the window out at width 0.
            con.send_line("python run /var/badge.py")
            time.sleep(8)
            qmp.type_text("ada")
            qmp.tap("tab")
            qmp.type_text("lovelace")
            qmp.tap("ret")
            shot("badge", "QRCode", "ada lovelace")
            # New (Tab, Tab from the last field), then Tab passes Close
            # (2026-11-27) and wraps to the first.
            qmp.tap("tab")
            qmp.tap("tab")
            qmp.tap("ret")
            qmp.tap("tab")
            qmp.tap("tab")
            qmp.type_text("alan")
            qmp.tap("tab")
            qmp.type_text("turing")
            qmp.tap("ret")
            shot("badge-next", "QRCode", "alan turing")
            # Pointer: drawn where the mouse is, and gone from where it was.
            time.sleep(1)
            pa = os.path.join(shots_dir, "pointer-a.ppm")
            pb = os.path.join(shots_dir, "pointer-b.ppm")
            qmp.mouse_to(900, 120)
            time.sleep(1)
            qmp.screendump(pa)
            qmp.mouse_move(-300, 0)
            time.sleep(1)
            qmp.screendump(pb)
            pointer = (has_pointer(pa, 900, 120), has_pointer(pb, 900, 120), has_pointer(pb, 600, 120))
            qmp.tap("esc")
            con.expect(r" % ", 60)
            # The app-exit restore shows the start logo; an agent panel closing
            # (`agent config panel`, like the Refine picker) must land on the same
            # screen, not its own text splash (2026-11-04).
            time.sleep(2)
            logo_exit = os.path.join(shots_dir, "logo-app-exit.ppm")
            qmp.screendump(logo_exit)
            # Without `panel` it prints and returns, also with a display on: it
            # waited two minutes for a key (board 2026-12-29).
            out = con.run("agent config", timeout=30)
            if "OS / device capabilities" not in out:
                raise AssertionError(f"agent config did not print its text: {out!r}")
            con.send_line("agent config panel")
            time.sleep(4)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            time.sleep(2)
            logo_panel = os.path.join(shots_dir, "logo-agent-panel.ppm")
            qmp.screendump(logo_panel)

            # `form` (NXUI): type each field, Tab between them, Save writes the record.
            form = _template_body("form", {
                "title": "Visit", "field1": "Name", "field2": "Room", "field3": "Note",
                "save_path": "/var/form_click.txt"})
            for cmd in _upload_cmds("/var/form_click.py", form):
                con.run(cmd, timeout=120)
            con.send_line("python run /var/form_click.py")
            time.sleep(8)
            for text in ("ada", "b12", "ok"):
                qmp.type_text(text)
                qmp.tap("tab")
            qmp.tap("ret")  # focus is on Save
            time.sleep(1)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            con.run("cat /var/form_click.txt", timeout=60)
        finally:
            qmp.close()

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    assert "▀" in text or "▄" in text, "no half-block preview on the serial console"
    assert re.search(r"barcode: bad-check-digit", text), "wrong EAN-13 check digit was not refused"
    assert re.search(r"BC-DM 12 12 True False", text), "datamatrix matrix API: %s" % log
    assert re.search(r"BC-ERR bad-length", text), "ValueError code missing: %s" % log

    with open(logo_exit, "rb") as a, open(logo_panel, "rb") as b:
        assert a.read() == b.read(), "agent panel did not close to the start logo screen (%s vs %s)" % (
            logo_exit, logo_panel)
    assert pointer[0], "automatic pointer not drawn at the mouse (%s)" % log
    assert not pointer[1], "pointer left a trail where it was"
    assert pointer[2], "automatic pointer did not follow the mouse"
    assert re.search(r"Name: ada\s+Room: b12\s+Note: ok", text), "form Save record missing: %s" % log

    if zxingcpp is None:
        print("barcode: zxing-cpp not installed — screenshot decode SKIPPED")
        return
    for path, fmt, want in shots:
        got = _decode(path)
        assert (fmt, want) in got, f"{os.path.basename(path)}: want {fmt} {want!r}, decoded {got}"
        print(f"barcode: decoded {fmt} {want!r} from {os.path.basename(path)}")
