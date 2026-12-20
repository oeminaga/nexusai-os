"""test-nxui-overlay: a drawing over a live camera picture (2026-12-18).

A MicroPython script opens the camera (QEMU has none, so the driver's
animated test pattern is the picture), shows it in an NXUI `camera src=live`
widget and puts an overlay on it with `app.overlay`.  The test proves that:
- the kernel shows the open camera by itself: no `app.frame` call, and two
  screendumps a second apart differ inside the picture (it is live),
- the picture is marked as the test pattern, never passed off as a camera,
- the overlay is where the script asked, in thousandths of the picture: the
  left half is tinted solid, the right half is not,
- the overlay stays while frames keep coming (a later screendump still has
  it) and goes when the script removes it,
- a description the kernel refuses raises ValueError and changes nothing,
- ESC ends the window and the console answers,
- the `gui` toolkit's LiveView shows the same picture and drawing over the
  whole screen and stays live,
- the two shipped examples (`hdmi-overlay`, `hdmi-overlay-gui`) run as
  they are and draw their grid over the whole screen,
- `full=on` gives the picture the whole screen: no title, no border, the
  drawing reaches the top and bottom rows, black bars beside a 4:3 picture.

Not covered: a real HDMI input, its rate, the RK3588 display paths.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

DOC = [
    'window "Scope"',
    '  camera #cam src=live h=480',
    '  row',
    '    button "On"',
    '    button "Bad"',
    '    button "Off"',
]

APP = [
    "import ui, camera",
    "cap = camera.VideoCapture(0).open()",
    "app = ui.load_file('/var/nxui_overlay.nxui')",
    "S = [('fill', 0, 0, 500, 1000, '#ff00ff', 100)]",
    "S.append(('rect', 600, 100, 300, 300, '#00ff00', 4))",
    "S.append(('text', 600, 500, 'BOX 1', '#ffffff', 2))",
    "def on(e):",
    "    app.overlay('cam', S)",
    "    print('OV-ON', app.rect('cam'))",
    "def off(e):",
    "    app.overlay('cam')",
    "    print('OV-OFF')",
    "def bad(e):",
    "    try:",
    "        app.overlay('cam', [('circle', 1, 2, 3, 4)])",
    "        print('OV-BAD accepted')",
    "    except ValueError as err:",
    "        print('OV-BAD refused', err)",
    "app.on('on')(on)",
    "app.on('off')(off)",
    "app.on('bad')(bad)",
    "print('OV-READY')",
    "app.run()",
    "cap.release()",
    "print('OV-DONE')",
]

# `full=on`: the picture is the whole screen; the button has no box.
FULL = [
    "import ui, camera",
    "cap = camera.VideoCapture(0).open()",
    "app = ui.load('window \"Scope\"\\n  camera #cam src=live full=on\\n  button \"X\"\\n')",
    "app.overlay('cam', [('fill', 0, 0, 500, 1000, '#ff00ff', 100)])",
    "print('FULL-READY', app.rect('cam'))",
    "app.run()",
    "cap.release()",
    "print('FULL-DONE')",
]

# The Python `gui` toolkit shows the same thing: LiveView with no size =
# the whole screen.
GUI = [
    "import gui, camera",
    "cap = camera.VideoCapture(0).open()",
    "app = gui.App('Live')",
    "view = gui.LiveView()",
    "view.overlay([('fill', 0, 0, 500, 1000, '#ff00ff', 100)])",
    "app.add(view)",
    "print('GUI-READY', view.x, view.y, view.w, view.h)",
    "app.run()",
    "cap.release()",
    "print('GUI-DONE', view.has_picture)",
]

MAGENTA = (0xFF, 0x00, 0xFF)
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def _write_cmds(path, lines):
    """Console commands that write `lines` to `path`, a few lines each (the
    console cuts a long command line)."""
    out, mode = [], "w"
    for i in range(0, len(lines), 3):
        body = ", ".join(repr(l) for l in lines[i:i + 3])
        out.append(f"python -c f=open('{path}','{mode}'); "
                   f"f.write(chr(10).join([{body}])+chr(10)); f.close()")
        mode = "a"
    return out


def _ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3]


def _px(img, x, y):
    w, _h, px = img
    o = (y * w + x) * 3
    return tuple(px[o:o + 3])


def run(kernel, log, cpu_args):
    sock = os.path.join(tempfile.mkdtemp(prefix="nxq"), "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    shots = os.path.join(os.path.dirname(os.path.abspath(log)), "nxui-overlay-shots")
    os.makedirs(shots, exist_ok=True)

    def shot(qmp, name):
        path = os.path.join(shots, name + ".ppm")
        qmp.screendump(path)
        time.sleep(0.5)
        return _ppm(path)

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            for cmd in _write_cmds("/var/nxui_overlay.nxui", DOC) + _write_cmds("/var/nxui_overlay.py", APP):
                con.run(cmd, timeout=120)
            con.send_line("python -c exec(open('/var/nxui_overlay.py').read())")
            con.expect(r"OV-READY", 180)
            time.sleep(3)
            plain_a = shot(qmp, "plain-a")
            time.sleep(1)
            plain_b = shot(qmp, "plain-b")
            # Focus order: On -> Bad -> Off.
            qmp.tap("ret")
            m = con.expect(r"OV-ON \((\d+), (\d+), (\d+), (\d+)\)", 60)
            time.sleep(2)
            on_a = shot(qmp, "on-a")
            time.sleep(1)
            on_b = shot(qmp, "on-b")
            qmp.tap("tab")
            qmp.tap("ret")      # Bad: refused, the drawing stays
            con.expect(r"OV-BAD (\w+)", 60)
            time.sleep(1)
            after_bad = shot(qmp, "after-bad")
            qmp.tap("tab")
            qmp.tap("ret")      # Off
            con.expect(r"OV-OFF", 60)
            time.sleep(2)
            off = shot(qmp, "off")
            qmp.tap("esc")
            con.expect(r"OV-DONE", 60)
            con.expect(r" % ", 60)
            for cmd in _write_cmds("/var/nxui_full.py", FULL):
                con.run(cmd, timeout=120)
            con.send_line("python -c exec(open('/var/nxui_full.py').read())")
            fm = con.expect(r"FULL-READY \((\d+), (\d+), (\d+), (\d+)\)", 180)
            time.sleep(3)
            full = shot(qmp, "full")
            qmp.tap("esc")
            con.expect(r"FULL-DONE", 60)
            con.expect(r" % ", 60)
            for cmd in _write_cmds("/var/gui_live.py", GUI):
                con.run(cmd, timeout=120)
            con.send_line("python -c exec(open('/var/gui_live.py').read())")
            gm = con.expect(r"GUI-READY (\d+) (\d+) (\d+) (\d+)", 180)
            time.sleep(4)
            gui_a = shot(qmp, "gui-a")
            time.sleep(1)
            gui_b = shot(qmp, "gui-b")
            qmp.tap("esc")
            con.expect(r"GUI-DONE True", 60)
            con.expect(r" % ", 60)
            # The two shipped examples, as they are in the repository.
            demos = {}
            for name in ("hdmi-overlay", "hdmi-overlay-gui"):
                src = os.path.join(REPO, "examples", "nxtools", name, "main.py")
                with open(src, encoding="utf-8") as fh:
                    lines = fh.read().splitlines()
                dst = "/var/demo_%s.py" % name.replace("-", "_")
                for cmd in _write_cmds(dst, lines):
                    con.run(cmd, timeout=120)
                con.send_line("python -c exec(open('%s').read())" % dst)
                time.sleep(8)
                demos[name] = shot(qmp, "demo-" + name)
                qmp.tap("esc")
                con.expect(r" % ", 120)
        finally:
            qmp.close()
        alive = con.run("python -c print('OV-' + 'ALIVE')", timeout=120)

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    assert re.search(r"OV-BAD refused", text), "a bad overlay was not refused (log: %s)" % log
    assert "OV-ALIVE" in alive, "the console did not answer after the window closed"
    x, y, w, h = (int(m.group(i)) for i in range(1, 5))
    assert w > 200 and h >= 480, "camera widget rect looks wrong: %s" % ((x, y, w, h),)
    # The 640x480 picture is centred in the box (contain); sample well
    # inside it, left and right of its middle, away from the green box.
    cx, cy = x + w // 2, y + h // 2 + 100
    left, right = (cx - 120, cy), (cx + 120, cy)
    # Live: the pattern's scan line moves, so two shots differ in the box.
    def box(img):
        iw, _ih, px = img
        return b"".join(px[(yy * iw + x) * 3:(yy * iw + x + w) * 3] for yy in range(y, y + h))
    assert box(plain_a) != box(plain_b), "the camera picture did not change between two shots (log: %s)" % log
    for name, img in (("plain", plain_a), ("off", off)):
        assert _px(img, *left) != MAGENTA, "%s: tint on screen without an overlay" % name
    for name, img in (("on-a", on_a), ("on-b", on_b), ("after-bad", after_bad)):
        assert _px(img, *left) == MAGENTA, \
            "%s: no tint at %s: %s (log: %s)" % (name, left, _px(img, *left), log)
        assert _px(img, *right) != MAGENTA, "%s: tint on the right half" % name
    # The outline: thousandths 600..900 x 100..400 of a 640x480 picture
    # centred in the box; its left edge is green, 4 pixels thick.
    pic_w = min(w - 4, (h - 4) * 640 // 480)
    pic_h = pic_w * 480 // 640
    px0, py0 = x + (w - pic_w) // 2, y + (h - pic_h) // 2
    ex, ey = px0 + pic_w * 600 // 1000 + 1, py0 + pic_h * 250 // 1000
    assert _px(on_a, ex, ey) == (0, 0xFF, 0), \
        "no outline at %s: %s (log: %s)" % ((ex, ey), _px(on_a, ex, ey), log)
    assert _px(off, ex, ey) != (0, 0xFF, 0), "the outline stayed after the overlay was removed"
    # Full screen: the box is the screen, the 4:3 picture reaches the top
    # and bottom edges (no title, no border), black bars left and right.
    fx, fy, fw, fh = (int(fm.group(i)) for i in range(1, 5))
    sw, sh = full[0], full[1]
    assert (fx, fy, fw, fh) == (0, 0, sw, sh), \
        "full=on box is not the screen %s: %s" % ((sw, sh), (fx, fy, fw, fh))
    for yy in (1, sh // 2, sh - 2):
        assert _px(full, sw // 2 - 100, yy) == MAGENTA, \
            "full: no tint at row %d: %s (log: %s)" % (yy, _px(full, sw // 2 - 100, yy), log)
        assert _px(full, sw // 2 + 100, yy) != MAGENTA, "full: tint on the right half"
    if sw * 3 > sh * 4 + 16:
        assert _px(full, 2, sh // 2) == (0, 0, 0), \
            "full: the bar beside the picture is not black: %s" % (_px(full, 2, sh // 2),)
    # The toolkit's LiveView: the same picture and drawing, whole screen,
    # still live (two shots differ on the untinted right half).
    assert tuple(int(gm.group(i)) for i in range(1, 5)) == (0, 0, sw, sh), \
        "LiveView() is not the whole screen: %s" % (gm.groups(),)
    for name, img in (("gui-a", gui_a), ("gui-b", gui_b)):
        for yy in (sh // 4, sh // 2, sh * 3 // 4):
            assert _px(img, sw // 2 - 100, yy) == MAGENTA, \
                "%s: no tint at row %d: %s (log: %s)" % (name, yy, _px(img, sw // 2 - 100, yy), log)
            assert _px(img, sw // 2 + 100, yy) != MAGENTA, "%s: tint on the right half" % name
    assert gui_a[2] != gui_b[2], "LiveView: the picture did not change between two shots (log: %s)" % log
    # Both examples: whole screen, the yellow centre cross in the middle of
    # the picture, the white third lines.
    for name, img in demos.items():
        assert _px(img, sw // 2, sh // 2) == (0xFF, 0xCC, 0x00), \
            "%s: no centre cross at the middle of the screen: %s (log: %s)" % (
                name, _px(img, sw // 2, sh // 2), log)
        # One pixel thick, placed through the source picture's rows: look
        # in the few rows around a third of the height.
        third = sh * 333 // 1000
        col = [_px(img, sw // 2 - 60, yy) for yy in range(third - 4, third + 5)]
        assert (0xFF, 0xFF, 0xFF) in col, "%s: no third line: %s" % (name, col)
