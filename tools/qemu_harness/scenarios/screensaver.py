"""test-screensaver: the screensaver on the idle logo screen (2026-12-06).

Until 2026-12-06 only the window-manager run loop drew the screensaver, so
a board sitting at the console with the start logo on its display never
showed one.  The main loop now drives it (`screensaver::idle_tick`, policy
in the pure leaf `screensaver_idle.rs`).

- With `screensaver timeout 3` and no input, the display changes away from
  the logo screen, keeps animating (two dumps differ), and `screensaver
  status` afterwards reports `shown : 1`.
- A console byte puts the logo screen back, pixel for pixel.
- Pointer motion alone (no console path sees it) dismisses it as well.
- `screensaver timeout 0` disables it: the logo stays, the count stays.
- While a foreground GUI owns the screen the saver never draws.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp


def _read(path):
    with open(path, "rb") as f:
        return f.read()


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="ssv")
    sock = os.path.join(tmp, "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    shots_dir = os.path.join(os.path.dirname(os.path.abspath(log)), "screensaver-shots")
    os.makedirs(shots_dir, exist_ok=True)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            def dump(name):
                path = os.path.join(shots_dir, name + ".ppm")
                qmp.screendump(path)
                return _read(path)

            def shown():
                s = con.run("screensaver status", timeout=30)
                m = re.search(r"shown\s+: (\d+) time", s)
                assert m, s[-300:]
                return int(m.group(1))

            assert shown() == 0
            time.sleep(1)
            logo = dump("logo")

            # --- idle past the timeout: the saver comes up and animates ----
            s = con.run("screensaver timeout 3", timeout=30)
            assert "timeout set to 3" in s, s[-300:]
            time.sleep(6)
            a = dump("saver-a")
            time.sleep(1.5)
            b = dump("saver-b")
            assert a != logo, "display still shows the logo after the idle timeout"
            assert a != b, "screensaver frame does not animate"

            # --- a console byte restores the logo screen -------------------
            n = shown()
            assert n == 1, n
            time.sleep(1.5)
            back = dump("logo-after-key")
            assert back == logo, "logo screen not restored after console input"

            # --- pointer motion alone dismisses ---------------------------
            time.sleep(5)
            assert dump("saver-c") != logo, "saver did not come up a second time"
            qmp.mouse_move(40, 25)
            time.sleep(1.5)
            # QEMU draws no cursor into the dump on the idle screen; allow
            # one anyway by comparing all but a small share of the bytes.
            m = dump("logo-after-mouse")
            diff = sum(1 for i in range(0, min(len(m), len(logo)), 97) if m[i] != logo[i])
            assert len(m) == len(logo) and diff < 200, f"logo not restored after pointer motion ({diff})"
            assert shown() == 2

            # --- a foreground GUI is never covered -------------------------
            con.send_line("barcode qr SAVER-MUST-NOT-COVER")
            time.sleep(3)
            g1 = dump("gui-a")
            time.sleep(6)
            g2 = dump("gui-b")
            assert g1 == g2, "screen changed under a foreground GUI while idle"
            qmp.tap("esc")
            con.expect(r" % ", 60)
            assert shown() == 2

            # --- timeout 0 disables ----------------------------------------
            s = con.run("screensaver timeout 0", timeout=30)
            assert "timeout set to 0" in s, s[-300:]
            time.sleep(1.5)
            off0 = dump("off-a")
            time.sleep(6)
            assert dump("off-b") == off0, "screen changed with the screensaver disabled"
            assert shown() == 2
            print("screensaver ok: idle screen covered, restored on key and pointer, GUI untouched")
        finally:
            qmp.close()
