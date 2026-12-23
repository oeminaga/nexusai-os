"""A key still held from the window before must not act in the next one.

2026-12-22: ESC closes a window on the PRESS.  When the next NXUI window
opened before the release was read, a repeated ESC closed it within a second
(seen as an intermittent `sysinfo` failure in test-gui-templates).  Each case
keeps the key down across the launch and releases it at a chosen time; the
new window must stay open, and a fresh press must still work.
"""
from __future__ import annotations

import os
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

# ENTER acts on the focused button: Close ends the window.
FIRST = "import ui\napp = ui.load('window \"First\"\\n  button \"Close\" on=quit\\n')\napp.run()\n"
SECOND = (
    "import ui\n"
    "app = ui.load('window \"Second\"\\n  button \"Close\" on=quit\\n')\n"
    "print('W2 ' + 'open')\napp.run()\nprint('W2 ' + 'closed')\n"
)
# The same window in the Python toolkit.
GUI = (
    "import gui\n"
    "app = gui.App('W')\n"
    "app.set_focus(app.add(gui.Button(40, 80, 160, 48, 'Close', lambda b: app.stop())))\n"
)
GUI_FIRST = GUI + "app.run()\n"
GUI_SECOND = GUI + "print('W2 ' + 'open')\napp.run()\nprint('W2 ' + 'closed')\n"
# Any key closes this view, so it guards every key: "a" goes down while the
# script before it is busy and is still down when the view opens.
BARCODE = (
    "import barcode\nprint('W2 ' + 'open')\n"
    "barcode.show('qr', 'NX')\nprint('W2 ' + 'closed')\n"
)
BUSY = "import time\ntime.sleep(7)\n"
SCRIPTS = {  # toolkit: first alone, second alone, both in one script
    "nxui": (FIRST, SECOND, FIRST + SECOND),
    "gui": (GUI_FIRST, GUI_SECOND, GUI_FIRST + GUI_SECOND),
    "barcode": (FIRST, BARCODE, BUSY + BARCODE),
}
# (toolkit, key, seconds from closing the first window to the release)
CASES = (("nxui", "esc", 0.3), ("nxui", "esc", 4.0), ("nxui", "ret", 4.0),
         ("gui", "esc", 0.3), ("gui", "esc", 4.0), ("gui", "ret", 4.0),
         ("barcode", "esc", 0.3), ("barcode", "esc", 4.0), ("barcode", "a", 4.0))


def _upload(con, path, body):
    con.run("python -c f=open(%r,'w'); f.write(%r); f.close()" % (path, body), timeout=120)


def run(kernel, log, cpu_args):
    sock = os.path.join(tempfile.mkdtemp(prefix="gkey"), "qmp.sock")
    extra = ["-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci",
             "-qmp", f"unix:{sock},server=on,wait=off"]
    with QemuConsole(qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra), log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            only = os.environ.get("GUI_CARRIED_KEY_ONLY")
            assert not only or only in SCRIPTS, f"unknown toolkit {only}"
            for kit, (first, second, both) in SCRIPTS.items():
                if only and kit != only:
                    continue
                _upload(con, f"/var/{kit}1.py", first)
                _upload(con, f"/var/{kit}2.py", second)
                _upload(con, f"/var/{kit}12.py", both)
            for kit, key, release in CASES:
                if only and kit != only:
                    continue
                what = f"{kit}: {key} released {release} s after closing the first window"
                if key == "esc":
                    # The real sequence: the press closes the first window.
                    con.send_line(f"python run /var/{kit}1.py")
                    con.expect(rf"python run /var/{kit}1\.py\n", 60)
                    time.sleep(4)
                    qmp.key(key, True)
                    con.expect(r" % ", 60)
                    con.send_line(f"python run /var/{kit}2.py")
                else:
                    # One script opens both windows: a held ENTER at the
                    # console in between would submit half a typed line.
                    con.send_line(f"python run /var/{kit}12.py")
                    con.expect(rf"python run /var/{kit}12\.py\n", 60)
                    time.sleep(4)
                    qmp.key(key, True)
                time.sleep(release)
                qmp.key(key, False)
                con.expect(r"W2 open", 60)
                mark = con._cursor
                time.sleep(5)
                assert "W2 closed" not in con.transcript()[mark:], f"{what}: it closed the next window"
                qmp.tap(key)
                con.expect(r"W2 closed", 30)
                con.expect(r" % ", 30)
                print(f"gui-carried-key: {what}: ok")
        finally:
            qmp.close()
    print("gui-carried-key: PASS")
