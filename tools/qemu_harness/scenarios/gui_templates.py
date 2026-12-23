"""test-gui-templates: the generic GUI templates that run on the NXUI engine (2026-11-07).

Each request is typed at the console (no model: keyword route), the template
opens on the display, a QMP key press changes the screen, and ESC ends it:
  confirm dialog  - Tab, Enter presses OK: the result line appears
  counter         - Tab Enter presses "+": the count changes
  clock           - the uptime digits move on their own
  status board    - its live clock moves
  menu dashboard  - Tab, Enter picks the first button: the "Selected" line appears
  progress        - the bar fills on its own
  settings        - Tab, Enter flips the first toggle and saves
  echo panel      - typed text and Enter put the line on screen
  sysinfo         - its live clock moves
  list viewer     - opens on a file (static view)
  stopwatch       - Tab, Enter starts it and the time runs
  text logger     - typed text and Enter are saved and listed
  form            - three fields typed, Save writes the file
  text editor     - typed text appears in the editor
  calculator      - Tab x4 reaches "7"; Enter shows it
  alert box       - closes by itself when its timeout expires
  checklist       - Enter ticks the first box: the count and the bar change
  countdown       - the time left runs down on its own
  poll            - Enter votes for the first answer: its tally changes
  selector        - Tab, Enter presses Save: the saved line appears
  keypad          - Enter presses "1": the display shows it
  viewer3d        - the model spins on its own; SPACE stops it, RIGHT turns it
  form3d          - two fields typed beside the spinning preview, Save appends
                    the line (read back with cat)
  vision          - vision_overlay: video pane (detector off: AI OFF), Enter on
                    Settings opens the settings screen, Save writes the file and
                    the main window comes back (the drawn overlay itself is
                    checked by test-detect, which has the stub detector)

GUI_TEMPLATES_ONLY=viewer3d,form3d runs just the named windows (the alert
box check and the every-template assertion are skipped then).
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

TPL = {
    "confirm": "confirm_dialog",
    "counter": "counter",
    "clock": "clock_panel",
    "alert": "alert_box",
    "status": "status_board",
    "menu": "menu_dashboard",
    "progress": "progress_demo",
    "settings": "settings_toggles",
    "echo": "echo_panel",
    "sysinfo": "sysinfo_panel",
    "list": "list_viewer",
    "stopwatch": "stopwatch",
    "logger": "text_logger",
    "form": "form",
    "editor": "text_editor",
    "calc": "calculator",
    "checklist": "checklist",
    "countdown": "countdown",
    "poll": "poll",
    "selector": "selector",
    "keypad": "keypad",
    "viewer3d": "viewer3d",
    "form3d": "form3d",
    "vision": "vision_overlay",
}

REQUESTS = {
    "confirm": "write a gui app that is a confirm dialog, are you sure style",
    "counter": "write a gui counter app",
    "clock": "write a gui clock window app",
    "status": "write a gui status board app",
    "menu": "write a gui menu dashboard app",
    "progress": "write a gui progress bar window app for 20000 ms",
    "settings": "write a gui settings toggles app",
    "echo": "write a good script where the gui takes inputs text and print on the screen",
    "sysinfo": "write a gui system info panel app",
    "list": "write a gui app to view the log file",
    "stopwatch": "write a gui stopwatch app",
    "logger": "write a python script to be interactive on gui",
    "form": "write a gui form app",
    "editor": "write a gui text editor app",
    "calc": "write a gui calculator app",
    "checklist": "write a gui checklist app",
    "countdown": "write a gui countdown app for 2 minutes",
    "poll": "write a gui poll app",
    "selector": "write a gui dropdown picker app",
    "keypad": "write a gui keypad app",
    # GUI_TEMPLATES_VIEWER3D_MODEL=bladder runs the same checks on the
    # textured organ example (2026-12-06); the gate default stays the torus.
    "viewer3d": "write a gui 3d viewer app that shows a " + os.environ.get("GUI_TEMPLATES_VIEWER3D_MODEL", "torus"),
    "form3d": "write a gui 3d form app",
    "vision": "write a gui camera app that detects objects",
    "alert": 'write a gui alert message box app titled "Heads up" saying "Check the line" for 3000 ms',
}


REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def _asset_body(name, values):
    """A template body from assets/gui_templates/<name>.py with plain slot values."""
    body = open(os.path.join(REPO, "assets", "gui_templates", name + ".py")).read()
    for slot, value in values.items():
        body = body.replace("{{%s}}" % slot, value)
    assert "{{" not in body, name
    return body


def _upload_cmds(path, body, chunk=300):
    cmds = ["python -c f=open('%s','w'); f.close()" % path]
    for i in range(0, len(body), chunk):
        cmds.append("python -c f=open('%s','a'); f.write(%r); f.close()" % (path, body[i : i + chunk]))
    return cmds


def _read_ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3][: w * h * 3]


def _changed(a, b):
    return sum(1 for i in range(0, min(len(a), len(b)), 3) if a[i : i + 3] != b[i : i + 3])


def _ink(buf):
    counts = {}
    for i in range(0, len(buf), 3 * 11):
        p = buf[i : i + 3]
        counts[p] = counts.get(p, 0) + 1
    bg = max(counts, key=counts.get)
    return sum(v for k, v in counts.items() if k != bg)


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="gtpl")
    sock = os.path.join(tmp, "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    # GUI_TEMPLATES_SMP=8 with a qemu-hvf-smp kernel under TCG brings worker
    # cores up (2026-12-13: the view3d row bands on the pool; see below).
    smp = int(os.environ.get("GUI_TEMPLATES_SMP", "4"))
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=smp, mem="2048M", extra=extra)
    # Named after the log, so runs side by side in one folder keep their own
    # pictures: with one shared name a run read a file another was still
    # writing and reported a blank window (2026-12-22).
    shots = os.path.splitext(os.path.abspath(log))[0] + "-shots"
    os.makedirs(shots, exist_ok=True)

    def shot(qmp, name):
        path = os.path.join(shots, name + ".ppm")
        qmp.screendump(path)
        return _read_ppm(path)[2]

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            names = ("confirm", "counter", "clock", "status", "menu", "progress", "settings", "echo", "sysinfo", "list", "stopwatch", "logger", "form", "editor", "calc", "checklist", "countdown", "poll", "selector", "keypad", "viewer3d", "form3d", "vision")
            only = [n for n in os.environ.get("GUI_TEMPLATES_ONLY", "").split(",") if n]
            assert all(n in names for n in only), f"GUI_TEMPLATES_ONLY names unknown windows: {only}"
            for name in [n for n in names if not only or n in only]:
                if name == "echo":
                    # An older console arm (`text_save`) claims the chat phrasing
                    # for this template, so launch its data file directly.
                    body = _asset_body("echo_panel", {"title": "Echo", "hint": "Type text, ENTER shows it.", "label": "Text"})
                    for cmd in _upload_cmds("/var/echo.py", body):
                        con.run(cmd, timeout=120)
                    con.send_line("python run /var/echo.py")
                else:
                    con.send_line(REQUESTS[name])
                    # The "launching GUI app" notice prints once per session; the
                    # template choice line prints every time.
                    con.expect(rf"builtin gui template {TPL[name]}: ok", 300)
                time.sleep(3 if name == "progress" else 8)
                a = shot(qmp, name + "-a")
                ink = _ink(a)
                print(f"gui-templates: {name} ink {ink} px")
                assert ink > 300, f"{name}: window is blank ({ink} px)"
                if name == "confirm":
                    qmp.tap("tab")
                    qmp.tap("ret")
                elif name == "counter":
                    qmp.tap("tab")  # first focus is "-"; Tab reaches "+"
                    qmp.tap("ret")
                elif name in ("menu", "settings"):
                    qmp.tap("tab")
                    qmp.tap("ret")
                elif name == "echo":
                    qmp.type_text("hello")  # the input has focus from the start
                    qmp.tap("ret")
                elif name == "logger":
                    qmp.type_text("hello")
                    qmp.tap("ret")  # saved: the entry joins the list
                elif name == "form":
                    qmp.type_text("ada")
                    qmp.tap("tab")
                    qmp.type_text("lovelace")
                    qmp.tap("tab")
                    qmp.tap("tab")
                    qmp.tap("ret")  # Save: entry 1, fields cleared, caret in field 1
                    time.sleep(2)
                    # 2026-11-28: a second entry typed straight away (the
                    # fields are empty and focused again), saved by ENTER in
                    # the last field.
                    qmp.type_text("grace")
                    qmp.tap("tab")
                    qmp.type_text("hopper")
                    qmp.tap("tab")
                    qmp.tap("ret")
                    time.sleep(2)
                    # Previous (Save, New, Previous from field 1 = 5 Tabs)
                    # brings entry 2 back; the correction replaces its line.
                    for _ in range(5):
                        qmp.tap("tab")
                    qmp.tap("ret")
                    time.sleep(2)
                    qmp.type_text("x")
                    qmp.tap("tab")
                    qmp.tap("tab")
                    qmp.tap("ret")
                elif name == "editor":
                    qmp.type_text("notes")
                elif name == "calc":
                    for _ in range(4):
                        qmp.tap("tab")  # C, <, /, * -> 7
                    qmp.tap("ret")
                elif name in ("checklist", "poll", "keypad"):
                    qmp.tap("ret")  # the first box / answer / key has focus
                elif name == "selector":
                    qmp.tap("tab")
                    qmp.tap("ret")  # Save
                elif name == "countdown":
                    time.sleep(3)
                elif name == "viewer3d":
                    # A pool-live TCG run (GUI_TEMPLATES_SMP=8) is slow to take a key.
                    v3wait = float(os.environ.get("GUI_TEMPLATES_VIEWER3D_WAIT", "1.5"))
                    # `a` was taken while it spun.  The view has focus: SPACE
                    # stops the spin, so two shots a moment apart must match;
                    # then RIGHT turns the model by hand.
                    time.sleep(v3wait)
                    moving = _changed(a, shot(qmp, name + "-spin"))
                    print(f"gui-templates: viewer3d spin changed {moving} px")
                    assert moving > 100, f"viewer3d: the model does not spin ({moving} px)"
                    qmp.tap("spc")
                    time.sleep(v3wait)
                    a = shot(qmp, name + "-stopped")
                    time.sleep(v3wait)
                    still = _changed(a, shot(qmp, name + "-stopped2"))
                    assert still < 50, f"viewer3d: SPACE did not stop the spin ({still} px)"
                    qmp.tap("right")
                    # 2026-11-28: the buttons drive the view from the document
                    # (`on=set:view:left`), with no Python handler.  TAB leaves
                    # the view for "<"; ENTER must turn the model.
                    time.sleep(v3wait)
                    c = shot(qmp, name + "-key")
                    qmp.tap("tab")
                    qmp.tap("ret")
                    time.sleep(v3wait)
                    turned = _changed(c, shot(qmp, name + "-button"))
                    print(f"gui-templates: viewer3d button changed {turned} px")
                    assert turned > 100, f"viewer3d: the '<' button (on=set:view:left) did not turn the model ({turned} px)"
                elif name == "form3d":
                    qmp.type_text("ada")
                    qmp.tap("tab")
                    qmp.type_text("two")
                    for _ in range(4):
                        qmp.tap("tab")  # shape, spin, the view -> Save
                    qmp.tap("ret")
                elif name == "vision":
                    qmp.tap("ret")  # Settings (the first focusable widget)
                    time.sleep(4)
                    s1 = shot(qmp, name + "-settings")
                    assert _changed(a, s1) > 100, "vision: Settings did not open the settings screen"
                    qmp.tap("ret")  # flip "Boxes" (first focus) off, then Tab to Save
                    for _ in range(11):
                        qmp.tap("tab")
                    qmp.tap("ret")
                    time.sleep(4)
                elif name == "stopwatch":
                    qmp.tap("tab")
                    qmp.tap("ret")  # Start
                    time.sleep(2)
                elif name == "list":
                    pass  # a static view of the file
                else:  # clock, status board (live clock), progress (filling)
                    time.sleep(3)
                time.sleep(1.5)
                b = shot(qmp, name + "-b")
                ch = _changed(a, b)
                print(f"gui-templates: {name} changed {ch} px")
                if name != "list":
                    assert ch > 100, f"{name}: no visible change after the interaction ({ch} px)"
                qmp.tap("esc")
                if name == "editor":
                    # Unsaved text (2026-11-27): the first ESC asks, the
                    # second discards and closes.
                    time.sleep(2)
                    c = shot(qmp, name + "-c")
                    assert _ink(c) > 300, "editor: the first ESC closed a window with unsaved text"
                    assert _changed(b, c) > 50, "editor: no unsaved-changes notice after the first ESC"
                    qmp.tap("esc")
                if name == "echo":
                    con.expect(r" % ", 120)
                else:
                    con.expect(r"Refine", 120)
                    if name == "form":
                        # 2026-11-28: a template-built window lists no rebuild
                        # rows, and "Open it again" reopens it without one.
                        con.expect(r"3\) Change something", 30)
                        con.expect(r"q cancels", 30)
                        tail = con.transcript()[-400:]
                        assert "Write it again" not in tail and "Change the look" not in tail, tail
                        mark = len(con.transcript())
                        con.send_line("2")
                        con.expect(r"open again", 60)
                        time.sleep(6)
                        assert _ink(shot(qmp, "form-reopened")) > 300, "form: Open it again showed no window"
                        qmp.tap("esc")
                        con.expect(r"Refine", 120)
                        assert "builtin gui template" not in con.transcript()[mark:], "Open it again rebuilt the window"
                    con.send_line("1")
                    con.expect(r" % ", 60)
                if name == "viewer3d" and os.environ.get("GUI_TEMPLATES_VIEWER3D_MODEL") in ("colon", "bladder"):
                    # 2026-12-13: the textured models are drawn from a baked
                    # atlas in whole rows (view3d_draw).  The window must
                    # have gone through that path, and the frame time is
                    # printed for the evidence file (QEMU: one core, so
                    # pooled=0 is expected).
                    mark = len(con.transcript())
                    con.send_line("gpu view3d status")
                    con.expect(r"view3d: last frame us: prepare=\d+ records=\d+ shade=\d+ write=\d+ total=\d+", 30)
                    con.expect(r" % ", 30)
                    out = con.transcript()[mark:]
                    m = re.search(r"frames_cpu=(\d+)", out)
                    assert m and int(m.group(1)) > 10, f"viewer3d: the textured path drew no frames: {out}"
                    # QEMU has no Mali: the shade step must say so and stay
                    # on the CPU, and the switch must refuse (stage B).
                    assert "gpu=off (no mali)" in out and "frames_gpu=0 " in out, f"viewer3d: GPU state on a build without Mali: {out}"
                    con.send_line("gpu view3d on")
                    con.expect(r"gpu view3d: this build has no Mali compute path", 30)
                    con.expect(r" % ", 30)
                    if smp >= 8:
                        p = re.search(r"pooled=(\d+)", out)
                        assert p and int(p.group(1)) > 0, f"viewer3d: no frame ran on the worker pool: {out}"
                    for line in out.splitlines():
                        if "view3d:" in line:
                            print("gui-templates: " + line.strip())
                if name == "form":
                    con.send_line("cat /var/form.txt")
                    con.expect(r"First name: ada\s+Last name: lovelace\s+Note: \s+First name: gracex\s+Last name: hopper", 60)
                    assert "First name: grace\t" not in con.transcript(), "form: the edited entry was appended, not replaced"
                if name == "vision":
                    con.send_line("cat /var/vision_overlay.txt")
                    con.expect(r"det=0\s+seg=0\s+txt=0\s+mask=0.4", 60)
                if name == "form3d":
                    con.send_line("cat /var/form3d.txt")
                    con.expect(r"ada \| two \| cube \| view \d+,20,100", 60)

            if only:
                text = con.transcript()
                assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
                assert "corrected to calc" not in text, "a Refine answer reached the shell: the picker closed by itself (log: %s)" % log
                print("gui-templates: PASS (%s only)" % ",".join(only))
                return
            con.send_line(REQUESTS["alert"])
            con.expect(rf"builtin gui template {TPL['alert']}: ok", 300)
            time.sleep(2)
            ink = _ink(shot(qmp, "alert-a"))
            assert ink > 300, f"alert: window is blank ({ink} px)"
            # The timer (3 s) closes it without a key press.
            con.expect(r"Refine", 60)
            con.send_line("1")
            con.expect(r" % ", 60)
        finally:
            qmp.close()

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    assert "corrected to calc" not in text, "a Refine answer reached the shell: the picker closed by itself (log: %s)" % log
    for tpl in [t for k, t in TPL.items() if k != "echo"]:
        assert re.search(rf"builtin gui template {tpl}: ok", text), f"{tpl} not chosen (log: {log})"
    print("gui-templates: PASS")
