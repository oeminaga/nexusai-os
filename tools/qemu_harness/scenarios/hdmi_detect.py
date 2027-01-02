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
- `detect off` returns, and the console answers afterwards,
- an app starts the detector itself with a model in its own folder
  (`cv2.detect_on`, 2027-01-01): wrong arguments, a model outside
  /sandbox and /opt/nxmodels, a second start and an agent's script are
  refused; frames are analysed; the detection ends with the script;
  `cv2.detect_off()` stops the app's own session and never a person's.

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
            # An app starts the detector itself (2027-01-01).
            con.run("mkdir /sandbox/hdp", timeout=30)
            pdet = "/sandbox/hdp/det.nxg"
            stage(con, pdet, open(os.path.join(APP, "det_tiny.nxg"), "rb").read())
            script = [
                "import cv2, time",
                "def t(f, *a, **k):",
                "    try:",
                "        return f(*a, **k)",
                "    except Exception as e:",
                "        return type(e).__name__ + ' ' + str(e)",
                "print('PD-PATH', t(cv2.detect_on, '%s', source='synth1080'))" % DET,
                "print('PD-DOTS', t(cv2.detect_on, '/sandbox/hdp/../hdp/det.nxg', source='synth1080'))",
                "print('PD-ARG', t(cv2.detect_on, '%s', source='screen'))" % pdet,
                "print('PD-SP', t(cv2.detect_on, '%s source=view'))" % pdet,
                "print('PD-CAM', t(cv2.detect_on, '%s', source='camera'))" % pdet,
                "print('PD-NONE', t(cv2.detect_on, '/sandbox/hdp/no.nxg', source='synth1080'))",
                "print('PD-OFF0', cv2.detect_off())",
                "print('PD-ON', t(cv2.detect_on, '%s', source='synth1080', run='inline', score=0.01))" % pdet,
                "print('PD-TWICE', t(cv2.detect_on, '%s', source='synth1080'))" % pdet,
                "time.sleep(8)",
                "print('PD-N', cv2.detect_status()['detected'])",
            ]
            for cmd in _write_cmds("/var/pdet.py", script):
                con.run(cmd, timeout=120)
            out = con.run("python -c exec(open('/var/pdet.py').read())", timeout=240)
            need("PD-PATH RuntimeError" in out and "under /sandbox or /opt/nxmodels" in out, "app: model outside its folders refused", out)
            need("PD-DOTS RuntimeError" in out, "app: .. in a model path refused", out)
            need("PD-ARG ValueError" in out and "source must be" in out, "app: wrong argument is a ValueError", out)
            need("PD-CAM RuntimeError" in out and "opens its camera itself" in out, "app: source=camera refused", out)
            need("PD-SP ValueError" in out, "app: a space in an argument refused", out)
            need("PD-NONE RuntimeError" in out and "model file not found" in out, "app: missing model said", out)
            need("PD-OFF0 False" in out, "app: nothing to stop before a start", out)
            need("PD-ON None" in out, "app: detector started", out)
            need("PD-TWICE RuntimeError" in out and "already on" in out, "app: second start refused", out)
            m = re.search(r"PD-N (\d+)", out)
            need(m and int(m.group(1)) >= 1, "app: frames analysed", out)
            st = con.run("detect status", timeout=30)
            need("detect: idle (off)" in st, "app: detection ended with the script", st)
            # Its own session is stopped by the app; a person's is not.
            one = "python -c import cv2; cv2.detect_on('%s', source='synth1080', run='inline'); print('PD-OWN', cv2.detect_off())" % pdet
            out = con.run(one, timeout=120)
            need("PD-OWN True" in out, "app: stops its own session", out)
            # The detection log: its own file, only when asked for.
            con.run("rm /var/log/detect.log", timeout=30)
            logged = ("python -c import cv2, time; "
                      "cv2.detect_on('%s', source='synth1080', run='inline', score=0.01, log=True, log_every_ms=200); "
                      "time.sleep(6); print('PD-LOG', cv2.detect_off())") % pdet
            out = con.run(logged, timeout=240)
            need("PD-LOG True" in out, "app: logged session ran", out)
            need("D1 " not in out, "no log row on the console", out)
            con.run("python -c import time; time.sleep(1)", timeout=60)
            st = con.run("detect status", timeout=30)
            need("detect: log=ended file=/var/log/detect.log" in st and "waiting_bytes=0" in st, "log written out", st)
            out = con.run("python -c print(open('/var/log/detect.log').read(120))", timeout=60)
            need("S1 unix=" in out and "source=synth1080 frame=1920x1080 every_ms=200" in out, "log: session row", out)
            out = con.run("cat /var/log/detect.log | tail -3", timeout=60)
            need(re.search(r"D1 unix=\S+ up_ms=\d+ seq=\d+ age_ms=\d+ n=\d+ boxes=\S+", out), "log: result rows", out)
            need(re.search(r"E1 unix=\S+ up_ms=\d+ session=\d+ rows=[1-9]\d* lost=0", out), "log: end row", out)
            out = con.run("detect on model=%s source=synth1080 logevery_ms=200" % DET, timeout=120)
            need("logevery_ms= needs log=on" in out, "log period without log refused", out)
            out = con.run("detect on model=%s source=synth1080" % DET, timeout=120)
            need("detect: on source=synth1080" in out, "person's session on", out)
            need("log=on" not in out, "no log unless asked for", out)
            out = con.run("python -c import cv2; print('PD-PERSON', cv2.detect_off())", timeout=120)
            need("PD-PERSON False" in out, "app: never stops a person's session", out)
            st = con.run("detect status", timeout=30)
            need("detect: on source=synth1080" in st, "person's session still runs after the script", st)
            out = con.run("detect off", timeout=120)
            need("detect: off" in out, "person's off", out)
            # An agent's script never starts it.
            agent = "fault as-agent python -c exec(open('/var/pdet.py').read())"
            out = con.run(agent, timeout=240)
            need("PD-ON RuntimeError" in out and "not for the agent" in out, "agent's script refused", out)
            st = con.run("detect status", timeout=30)
            need("detect: idle (off)" in st, "nothing runs after the agent's script", st)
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
