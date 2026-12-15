"""test-nxui: an NXUI window driven end to end on the device (2026-11-03).

A MicroPython script loads an NXUI document with the `ui` binding
(micropython_port/ui.py → `_gui.ui_*` → src/kernel/ui_engine.rs) and runs it.
Real key presses arrive over QMP through the virtio keyboard, the same path
a USB/virtio keyboard takes on a board.  The test proves that:
- typing fills the inputs (kernel runtime focus and text editing),
- the `Save` button's builtin `on=append:` writes the form record as one
  JSON line, through the `_os.write_text` gates (sandbox, FS ACL, audit),
- the `Ping` button reaches its Python handler, which reads a value back
  with `app.get`,
- ESC ends `app.run()` and control returns to the console,
- the window shows the mouse pointer and it follows the mouse (2026-11-04:
  NXUI never drew one; the engine's input step now moves the automatic one).
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp, has_pointer

DOC = [
    'window "Vitals"',
    '  input "Pulse" kind=number',
    '  input #temp "Temperature"',
    '  row',
    '    button "Save" on=append:/var/nxui_vitals.txt',
    '    button "Ping"',
]

APP = [
    "import ui",
    "app = ui.load_file('/var/nxui_vitals.nxui')",
    "def p(e):",
    "    print('NXUI-PING ' + str(app.get('pulse')))",
    "app.on('ping')(p)",
    "print('NXUI-READY')",
    "app.run()",
    "print('NXUI-DONE')",
]


def _write_cmd(path, lines):
    # chr(10) joins: the console passes the line to Python verbatim, and a
    # literal backslash escape would depend on the console's arg handling.
    # The device's open() is a whole-file object that persists on close():
    # without f.close() nothing reaches the filesystem (first run, OSError 2).
    body = ", ".join(repr(l) for l in lines)
    return f"python -c f=open('{path}','w'); f.write(chr(10).join([{body}])); f.close()"


def run(kernel, log, cpu_args):
    sock = os.path.join(tempfile.mkdtemp(prefix="nxq"), "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            con.run(_write_cmd("/var/nxui_vitals.nxui", DOC), timeout=120)
            con.run(_write_cmd("/var/nxui_app.py", APP), timeout=120)
            # An existing 70,000-byte log (phase-2 review 2026-11-03): append:
            # must add one record and keep every byte already there.  Before
            # the fix it re-wrote the whole file via delete+create and gave up
            # past 64 KiB.
            con.run("python -c f=open('/var/nxui_vitals.txt','w'); f.write('x'*69999+chr(10)); f.close()",
                    timeout=120)
            con.send_line("python -c exec(open('/var/nxui_app.py').read())")
            con.expect(r"NXUI-READY", 180)
            time.sleep(3)
            shots = os.path.join(os.path.dirname(os.path.abspath(log)), "nxui-shots")
            os.makedirs(shots, exist_ok=True)
            pa, pb = os.path.join(shots, "pointer-a.ppm"), os.path.join(shots, "pointer-b.ppm")
            qmp.mouse_to(700, 400)
            time.sleep(1)
            qmp.screendump(pa)
            qmp.mouse_move(-250, 0)
            time.sleep(1)
            qmp.screendump(pb)
            pointer = (has_pointer(pa, 700, 400), has_pointer(pb, 700, 400), has_pointer(pb, 450, 400))
            # Focus order: pulse -> temp -> Save -> Ping.
            qmp.type_text("72")
            qmp.tap("tab")
            qmp.type_text("37")
            qmp.tap("tab")
            qmp.tap("ret")      # Save: append the record
            qmp.tap("tab")
            qmp.tap("ret")      # Ping: Python handler
            con.expect(r"NXUI-PING (\S+)", 60)
            qmp.tap("esc")
            con.expect(r"NXUI-DONE", 60)
            con.expect(r" % ", 60)
        finally:
            qmp.close()
        out = con.run(
            "python -c import _os; t=_os.read_text('/var/nxui_vitals.txt', 200000); "
            "print('LEN', len(t)); print('HEAD', t[:3]); print('TAIL', t[-27:])",
            timeout=120,
        )

    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    assert pointer[0], "NXUI window shows no pointer at the mouse (log: %s)" % log
    assert not pointer[1], "NXUI pointer left a trail where it was"
    assert pointer[2], "NXUI pointer did not follow the mouse"
    assert re.search(r"NXUI-PING 72\b", text), "Ping handler did not see pulse=72 (log: %s)" % log
    assert re.search(r'TAIL \{"pulse":"72","temp":"37"\}', out), \
        "append: did not write the form record: %s" % out.strip()[-300:]
    # 69,999 x + newline + one 26-byte record + newline.
    assert re.search(r"LEN 70027\b", out) and re.search(r"HEAD xxx", out), \
        "append: did not keep the existing log: %s" % out.strip()[-300:]
