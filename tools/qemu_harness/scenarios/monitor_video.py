"""test-monitor-video: the demo video stream verb and stream, end to end (2026-11-21).

QEMU has no RGA2 and no VOP2, so the stream runs on its `simulated` path
(CPU upscale); what this proves is the plumbing: the verb, the format
choice carried into the next video preset, the producer pacing and meter,
and the stop-on-close rule.  The picture itself is covered by
`test-medical-gui` (amber lesion boxes + mucosa colours on the endoscopy
presets, which now draw through the stream path).

The console is blocked while a monitor window is open on it, so - like an
operator - the scenario chooses the format first, opens the preset, closes
it with ESC (QMP key tap), and reads the figures of the run that just ended.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

USAGE = "monitor video: usage monitor video"


def run(kernel, log, cpu_args):
    sock = os.path.join(tempfile.mkdtemp(prefix="nx-monvid-"), "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-qmp", "unix:%s,server,nowait" % sock,
        "-display", "none",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            # 1. Nothing runs yet; nothing chosen.
            out = con.run("monitor video status", timeout=60)
            assert "monitor video: not running; selected the scenario's format, overlay off" in out, out

            # 1b. Final-review I8: a window WITHOUT a video pane must not run
            #     the producer, even when the simulator offers a stream.
            con.run("vitals sim start endoscopy_gi", timeout=60)
            con.send_line("monitor anesthesia_or")
            time.sleep(8)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("monitor video status", timeout=60)
            assert "monitor video: not running" in out, out
            assert "last run:" not in out, "the producer ran with no video pane: %s" % out
            con.run("vitals sim stop", timeout=60)

            # 2. A bad format is refused with the usage line.
            out = con.run("monitor video 8k 60", timeout=60)
            assert USAGE in out, out
            out = con.run("monitor video 4k 24", timeout=60)
            assert USAGE in out, out

            # 3. The scenario's own format: 1080p30.
            con.send_line("monitor endoscopy_gi demo")
            con.expect(r"monitor: demo endoscopy_gi", 120)
            time.sleep(8)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("monitor video status", timeout=60)
            assert "monitor video: not running" in out, out
            m = re.search(
                r"last run: 1920x1080 @ 30  measured (\d+)\.(\d) fps  produced \d+\.\d  dropped \d+  path=simulated",
                out,
            )
            assert m, out
            assert int(m.group(1)) > 0, out
            assert "render " in out and " us  rga " in out, out
            print("monitor-video: 1080p30 measured %s.%s fps" % (m.group(1), m.group(2)))

            # 4. Choose 4K60 at the console, then open the preset: the choice
            #    overrides the scenario's format.
            out = con.run("monitor video 4k 60", timeout=60)
            assert "monitor video: 3840x2160 @ 60 selected (applies when a video preset opens)" in out, out
            out = con.run("monitor video status", timeout=60)
            assert "selected 3840x2160 @ 60" in out, out
            con.send_line("monitor endoscopy_gi demo")
            con.expect(r"monitor: demo endoscopy_gi", 120)
            time.sleep(8)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("monitor video status", timeout=60)
            m = re.search(
                r"last run: 3840x2160 @ 60  measured (\d+)\.(\d) fps .* path=simulated", out
            )
            assert m, out
            assert int(m.group(1)) > 0, out
            print("monitor-video: 4K60 (simulated) measured %s.%s fps" % (m.group(1), m.group(2)))

            # 5. The overlay switch is RAM-only state and reports itself.
            out = con.run("monitor video overlay on", timeout=60)
            assert "monitor video: overlay on" in out, out
            out = con.run("monitor video overlay off", timeout=60)
            assert "monitor video: overlay off" in out, out

            # 6. The board-only verbs say so here instead of touching MMIO.
            out = con.run("monitor video bench", timeout=60)
            assert "monitor video bench: needs RGA2" in out, out
            out = con.run("monitor video overlay-test", timeout=60)
            assert "needs the RK3588 display" in out, out

            # 7. Off: the preset still opens (10 fps bus picture), no stream.
            out = con.run("monitor video off", timeout=60)
            assert "monitor video: off" in out, out
            con.send_line("monitor endoscopy_gi demo")
            con.expect(r"monitor: demo endoscopy_gi", 120)
            time.sleep(4)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("monitor video status", timeout=60)
            assert "monitor video: off" in out, out

            # 8. `monitor video ...` is a verb, never chat.
            out = con.run("monitor video", timeout=60)
            assert USAGE in out, out
            con.run("vitals sim stop", timeout=60)
        finally:
            qmp.close()
    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    print("monitor-video: PASS")
