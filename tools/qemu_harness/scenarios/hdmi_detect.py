"""test-hdmi-detect: model results over a live whole-screen picture (2026-12-19).

The shipped example `examples/nxtools/hdmi-detect-gui/main.py` shows the
open camera over the whole screen (QEMU has no camera: the driver's animated
test pattern is the picture) while the detection service analyses THE SAME
frames (`detect on source=view`) with the tiny random-weight detector and
segmenter, on a worker core (`run=core`, eight virtual cores under TCG).

The test proves that:
- `detect on source=view` is refused while no camera is open,
- with the camera open it starts, and `run=core` is in effect (a worker
  core took the jobs: `worker_jobs` rises),
- before the app shows the picture the detector gets no frames (it never
  reads the camera itself),
- while the app runs, frames are analysed (detected rises), detections and
  the segmentation publish, and the app draws its status strip,
- the picture stays live while the models run (two screendumps differ),
- `run=inline` on the same source works too,
- `detect off` returns, and the console answers afterwards.

Not covered: a real HDMI input (the receiver's buffer route), any speed,
a model of realistic size, the RK3588 display paths.
"""
import os
import re
import sys
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from stage_file import stage  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
APP = os.path.join(REPO, "examples", "nxtools", "hdmi-detect-gui")
DET, SEG = "/var/nx/det_tiny.nxg", "/var/nx/seg_tiny.nxg"
ON = "detect on model=%s source=view run=%%s score=0.01 tasks=det,seg segmodel=%s segevery=1" % (DET, SEG)
STRIP_OK = (0x60, 0xFF, 0x80)       # the app's "AI ON" text colour


def _write_cmds(path, lines):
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
    return w, h, parts[3][: w * h * 3]


def _counts(out):
    m = re.search(r"captured=(\d+) detected=(\d+) dropped=(\d+) failed=(\d+)", out)
    return tuple(int(x) for x in m.groups()) if m else None


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="hdet")
    sock = os.path.join(tmp, "qmp.sock")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ])
    shots = os.path.join(os.path.dirname(os.path.abspath(log)), "hdmi-detect-shots")
    os.makedirs(shots, exist_ok=True)
    fails = []

    def need(cond, what, out=""):
        if not cond:
            fails.append("%s: %s" % (what, out.strip()[-500:]))

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("mkdir /var/nx", timeout=30)
        stage(con, DET, open(os.path.join(APP, "det_tiny.nxg"), "rb").read())
        stage(con, SEG, open(os.path.join(APP, "seg_tiny.nxg"), "rb").read())
        with open(os.path.join(APP, "main.py"), encoding="utf-8") as fh:
            for cmd in _write_cmds("/var/hdet.py", fh.read().splitlines()):
                con.run(cmd, timeout=120)

        out = con.run(ON % "core", timeout=60)
        need("refused - no open camera to share" in out, "refused with no camera", out)
        out = con.run("camera open", timeout=60)
        qmp = Qmp(sock)

        def shot(name):
            path = os.path.join(shots, name + ".ppm")
            qmp.screendump(path)
            time.sleep(0.5)
            return _ppm(path)

        try:
            for mode in ("core", "inline"):
                out = con.run(ON % mode, timeout=120)
                need("detect: on source=view" in out, "%s: on" % mode, out)
                if mode == "core":
                    need("run=core - the model runs on a worker core" in out, "run=core in effect", out)
                time.sleep(2)
                idle = _counts(con.run("detect status", timeout=30))
                need(idle is not None and idle[1] == 0, "%s: no frames before the app shows the picture" % mode, str(idle))
                con.send_line("python -c exec(open('/var/hdet.py').read())")
                time.sleep(12)
                a = shot("%s-a" % mode)
                time.sleep(1)
                b = shot("%s-b" % mode)
                qmp.tap("esc")
                con.expect(r" % ", 120)
                st = con.run("detect status", timeout=30)
                c = _counts(st)
                need(c is not None and c[1] > 3, "%s: frames analysed while the app ran" % mode, st)
                need(re.search(r"detect: seg done=([1-9]\d*)", st), "%s: segmentation published" % mode, st)
                if mode == "core":
                    m = re.search(r"run=core .* worker_jobs=(\d+) last_core=(\d+)", st)
                    need(m and int(m.group(1)) > 3 and int(m.group(2)) >= 4, "jobs ran on a worker core", st)
                w, h, px = a
                strip = px[(h * 9 // 10) * w * 3:]
                green = sum(1 for i in range(0, len(strip), 3) if tuple(strip[i:i + 3]) == STRIP_OK)
                # Inline under TCG a frame takes longer than the 500 ms a
                # result stays current, so its strip says so (amber), which
                # is correct; the words must be there either way.
                white = sum(1 for i in range(0, len(strip), 3) if tuple(strip[i:i + 3]) == (0xFF, 0xFF, 0xFF))
                need(white > 200, "%s: the app's strip text is on screen" % mode, "white=%d" % white)
                if mode == "core":
                    need(green > 20, "the strip says AI ON", "green=%d" % green)
                need(a[2][: w * (h // 2) * 3] != b[2][: w * (h // 2) * 3], "%s: the picture is live" % mode)
                out = con.run("detect off", timeout=120)
                need("detect: off" in out, "%s: off" % mode, out)
                # The app closed the camera on its way out.
                con.run("camera open", timeout=60)
            # One command (`detect app <name>`): the detector is started
            # with the app's own detect.args, the app runs, the detector
            # is stopped when it ends.
            con.run("mkdir /sandbox/hdt", timeout=30)
            for cmd in _write_cmds("/sandbox/hdt/main.py", ["print('HDT-' + 'RAN')"]):
                con.run(cmd, timeout=60)
            args = "model=%s source=view run=core score=0.01" % DET
            for cmd in _write_cmds("/sandbox/hdt/detect.args", [args]):
                con.run(cmd, timeout=60)
            out = con.run("detect app hdt", timeout=180)
            need("detect app: detect on " + args in out, "detect app: says what it starts", out)
            need("HDT-RAN" in out, "detect app: the app ran", out)
            need("detect: off" in out, "detect app: detector stopped after the app", out)
            out = con.run("detect app nosuchapp", timeout=60)
            need("missing or not one line" in out, "detect app: no detect.args is refused", out)
        finally:
            qmp.close()
        alive = con.run("python -c print('HD-' + 'ALIVE')", timeout=120)
        need("HD-ALIVE" in alive, "console answers afterwards", alive)
    text = con.transcript()
    need("Traceback" not in text, "no Python traceback")
    for f in fails:
        print("test-hdmi-detect: FAIL %s" % f)
    assert not fails, "%d check(s) failed (log: %s)" % (len(fails), log)
    print("test-hdmi-detect: PASS")
