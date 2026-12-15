"""test-detect: real-time detection pipeline mechanics (2026-12-09, M1 Task 5).

`detect` (src/kernel/det_cli.rs) drives `det_svc` from the service pump: a
synthetic frame source (QEMU has no HDMI-RX or UVC dongle), the CPU scaler
(`img_ops` crop + nearest resize), the tiny RANDOM-WEIGHT detector
`assets/nxgraph/det_tiny.nxg` (from tests/fixtures/det/tiny_det.onnx via
tools/onnx_to_nxgraph.py - never real weights) on the NXGraph int8 path,
decode + the final class-wise NMS.  This checks MECHANICS, not accuracy:

  * refusals: no model=, missing file, a file that is not NXGraph, an
    NXGraph that is not a detector (the mlp_tiny golden), camera/hdmi with
    no device on QEMU;
  * synth1080: captured keeps rising while the console is idle, detected >
    0, a published result carries seq and age_ms, 8 tiles (4x2);
  * synth4k: 28 tiles, the cold sweep is 6 frames at the default K = 5;
  * `fault as-agent detect on ...` / `detect off` are refused ("local
    console only", the medstream gate); an SSH (non-local) session is the
    same gate's other input and is NOT exercised here;
  * `fault inject detect-infer-fail`: nothing published, failed rises,
    AI PAUSED and WITHDRAWN appear; `detect-infer-ok` resumes;
  * `detect off` gives everything back (status idle) and writes the
    interaction-log session row; DETECT audit rows exist; no log line
    carries a box coordinate.

Segmentation (M1 Task 8, `tasks=det,seg segmodel=`): the tiny random-weight
segmenter `assets/nxgraph/seg_tiny.nxg` (from tests/fixtures/det/seg_tiny.onnx,
output [1,4,90,160]) runs on the coarse whole frame; refusals (no segmodel=,
segmodel= without the task, a detector as segmodel); seg results publish
with seq/age, `cv2.segmentation()` returns a 160x90 class map; `fault inject
detect-seg-fail` fails seg only (seg failed rises, seg AI PAUSED + WITHDRAWN,
detections keep publishing); `detect/on-seg` audit row; off prints seg
counts.

Descriptive text (M1 Task 9, `tasks=det,txt`): the TEST-ONLY stub caption
backend (fault-injection builds only; it writes "stubcaption: a <tone>
picture ..." from frame brightness).  Refusals (txtevery_ms= without txt,
txtevery_ms below 100, agent `detect caption`); a caption with seq/age and
the "Generated text" label in status; `cv2.caption()` (the script prints
only seq/age and whether the marker is in it, never the text); `detect
caption` shows the text on the wire; det rate with txt on vs off over equal
windows within 25 %; `detect-txt-fail` publishes nothing and withdraws the
caption; the marker word `stubcaption` appears in no /var/log file.

The random model scores few anchors above the 0.25 default, so the
scenario starts with `score=0.01` (defaults unchanged).

Overlay drawn on screen (M1 Task 11, the `vision_overlay` template run
from /var with a settings file naming class 0 `object:#f0f`): with the
synth1080 detector running, QMP screendumps of the window must carry box
pixels in the configured class colour (det_tiny's boxes are class 1, staged
as `object:#f0f`) over the pane's picture, which was `src=detect` = the
synthetic frame the boxes were computed on (`det_svc::preview_into`).
Negative: a `video src=photo ai=det` pane in a plain window has no picture
(no simulator feeds it), so it must show no box pixels and the NO PICTURE
banner; with `detect off` the template's pane has no picture either.

Live pane (2026-12-10, `video src=live`, owner correction: only analysed
frames, each with its own results): the template's pane now shows the
COLOUR copy of the analysed synthetic frame (gradient B=x, G=96, R=255-x):
at least 3 distinct gradient colours, the picture region changes between
dumps (the square moves), box pixels sit inside the picture rectangle, the
delay warning bar is drawn (amber, or red over 100 ms - QEMU's CPU detector
is slow), and `detect status` names the path `fb-cpu` with the lag.
`fault inject detect-src-stall` (fault-injection only) stops the source:
the pane shows NO SIGNAL (its own fill colour) and no picture.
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
MODEL = os.path.join(REPO, "assets", "nxgraph", "det_tiny.nxg")
NOT_DET = os.path.join(REPO, "assets", "nxgraph", "mlp_tiny.nxgraph")
DEV = "/var/nx/det_tiny.nxg"
SEG = os.path.join(REPO, "assets", "nxgraph", "seg_tiny.nxg")
SEGDEV = "/var/nx/seg_tiny.nxg"


def seg_counts(out):
    m = re.search(r"detect: seg done=(\d+) failed=(\d+)", out)
    return tuple(int(x) for x in m.groups()) if m else None


def status_counts(out):
    m = re.search(r"captured=(\d+) detected=(\d+) dropped=(\d+) failed=(\d+)", out)
    return tuple(int(x) for x in m.groups()) if m else None


BOX = ((0xFF, 0x00, 0xFF),)  # det_tiny's boxes are class 1, staged as #f0f
NO_PIC = ((0xB0, 0x3A, 0x00),)  # AI_PAUSED_BG: the NO PICTURE banner fill
NO_SIG = ((0x5A, 0x00, 0x5A),)  # LIVE_NO_SIGNAL_BG
WARN = ((0xFF, 0xC4, 0x00), (0xD0, 0x20, 0x20))  # live_pane WARN_AMBER / WARN_RED
NP_SCRIPT = b"""import ui
ui.load('''window "NP"
  video #p src=photo h=320 ai=det classes="bg:#0cf,object:#f0f"
''').run()
"""


def _ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3][: w * h * 3]


def _count(buf, colours):
    want = {bytes(c) for c in colours}
    return sum(1 for i in range(0, len(buf), 3) if buf[i : i + 3] in want)


def _gradient(buf, w):
    """Pixels of the synthetic source's gradient (G=96, R+B=255): the
    colour picture of the analysed frame.  Returns (colours, bbox)."""
    cols = set()
    x0 = y0 = 1 << 30
    x1 = y1 = -1
    for i in range(0, len(buf), 3):
        r, g, b = buf[i], buf[i + 1], buf[i + 2]
        if g == 96 and r + b == 255 and r != b:
            cols.add((r, g, b))
            p = i // 3
            x, y = p % w, p // w
            x0, y0, x1, y1 = min(x0, x), min(y0, y), max(x1, x), max(y1, y)
    return cols, ((x0, y0, x1, y1) if x1 >= 0 else None)


def _region(buf, w, box):
    x0, y0, x1, y1 = box
    return b"".join(buf[(y * w + x0) * 3 : (y * w + x1 + 1) * 3] for y in range(y0, y1 + 1))


def _count_in(buf, w, box, colours):
    want = {bytes(c) for c in colours}
    x0, y0, x1, y1 = box
    n = 0
    for y in range(y0, y1 + 1):
        row = buf[(y * w + x0) * 3 : (y * w + x1 + 1) * 3]
        n += sum(1 for i in range(0, len(row), 3) if row[i : i + 3] in want)
    return n


def _vision_body():
    body = open(os.path.join(REPO, "assets", "gui_templates", "vision_overlay.py")).read()
    body = body.replace("{{title}}", "Vision overlay").replace("{{save_path}}", "/var/vision_overlay.txt")
    assert "{{" not in body
    return body.encode()


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="detq")
    sock = os.path.join(tmp, "qmp.sock")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ])
    shots = os.path.join(os.path.dirname(os.path.abspath(log)), "detect-shots")
    os.makedirs(shots, exist_ok=True)
    fails = []

    def need(cond, what, out=""):
        if not cond:
            fails.append("%s: %s" % (what, out.strip()[-400:]))

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("mkdir /var/nx", timeout=30)
        stage(con, DEV, open(MODEL, "rb").read())
        stage(con, "/var/nx/mlp.nxg", open(NOT_DET, "rb").read())
        stage(con, SEGDEV, open(SEG, "rb").read())
        con.run("write /var/nx/junk.nxg hello", timeout=30)
        stage(con, "/var/vo.py", _vision_body())
        stage(con, "/var/vision_overlay.txt", b"det=1\nclasses=bg:#0cf,object:#f0f\nlbl_class=1\nlbl_score=1\n")
        # A pane with NO picture (src=photo: no simulator feeds a plain
        # window) but the det layer on: boxes must never be drawn over it.
        stage(con, "/var/np.py", NP_SCRIPT)
        qmp = Qmp(sock)
        shot_w = [0]

        def window_shots(tag, n, script="/var/vo.py"):
            """Open a window script, take n screendumps, close it with ESC."""
            con.send_line("python run " + script)
            time.sleep(10)
            bufs = []
            for k in range(n):
                path = os.path.join(shots, "%s-%d.ppm" % (tag, k))
                qmp.screendump(path)
                wh = _ppm(path)
                shot_w[0] = wh[0]
                bufs.append(wh[2])
                time.sleep(0.2 if k == 0 else 0.7)
            qmp.tap("esc")
            con.expect(r" % ", 120)
            return bufs

        out = con.run("detect status", timeout=30)
        need("detect: idle (off)" in out, "status idle before on", out)
        out = con.run("detect on source=synth1080", timeout=30)
        need("model=<path> is required" in out, "no model refused", out)
        out = con.run("detect on model=/var/nx/none.nxg", timeout=30)
        need("refused - model file not found" in out, "missing file refused", out)
        out = con.run("detect on model=/var/nx/junk.nxg", timeout=30)
        need("refused - not an NXGraph model" in out, "non-NXGraph refused", out)
        out = con.run("detect on model=/var/nx/mlp.nxg", timeout=30)
        need("refused - not a detector" in out, "non-detector refused", out)
        for src in ("camera", "hdmi"):
            out = con.run("detect on model=%s source=%s" % (DEV, src), timeout=60)
            need("refused - no such capture device" in out, "%s refused on QEMU" % src, out)

        out = con.run("fault as-agent detect on model=%s source=synth1080" % DEV, timeout=60)
        need("detect on: refused - local console only" in out, "agent detect on refused", out)

        out = con.run("detect on model=%s source=synth1080 score=0.01" % DEV, timeout=120)
        need("detect: on source=synth1080" in out, "synth1080 on", out)
        time.sleep(4)
        s1 = con.run("detect status", timeout=30)
        time.sleep(3)
        s2 = con.run("detect status", timeout=30)
        c1, c2 = status_counts(s1), status_counts(s2)
        need(c1 and c2 and c2[0] > c1[0], "captured rising", s1 + s2)
        need(c2 and c2[1] > 0, "detected > 0", s2)
        need(re.search(r"detect: 8 tiles \(640 px, overlap 64\) k=5", s2), "1080p grid 8 tiles", s2)
        # Source rate counted at capture (2026-12-10 live pane): the
        # synthetic source delivers ~30 fps; QEMU pacing only needs > 0.
        m = re.search(r"detect: src_fps=(\d+)\.(\d) live=(none|overlay|fb-rga|fb-cpu)", s2)
        need(m and (int(m.group(1)) * 10 + int(m.group(2))) > 0, "src_fps reported and > 0", s2)
        need(re.search(r"detect: result seq=\d+ age_ms=\d+ boxes=\d+", s2), "result with seq/age", s2)
        need(re.search(r"box 0 seq=\d+ age_ms=\d+ class=\d+ score=", s2), "box with seq/age", s2)
        pyc = "import cv2; d=cv2.detections(); print('PYD', d['seq'], d['age_ms'], len(d['boxes']), cv2.detect_status()['state'])"
        p1 = re.search(r"PYD (\d+) (\d+) (\d+) running", con.run("python -c " + pyc, timeout=120))
        time.sleep(2)
        p2 = re.search(r"PYD (\d+) (\d+) (\d+) running", con.run("python -c " + pyc, timeout=120))
        need(p1 and p2 and int(p2.group(1)) > int(p1.group(1)), "python seq increases", "")
        out = con.run("fault as-agent detect off", timeout=30)
        need("detect off: refused - local console only" in out, "agent detect off refused", out)

        # A failing model never publishes: failed rises, detected stalls,
        # AI PAUSED after 500 ms and the last result is withdrawn by age.
        con.run("fault inject detect-infer-fail", timeout=30)
        time.sleep(2)
        sf = con.run("detect status", timeout=30)
        time.sleep(1)
        sf2 = con.run("detect status", timeout=30)
        cf, cf2 = status_counts(sf), status_counts(sf2)
        need(cf and cf2 and cf2[3] > cf[3] and cf2[1] == cf[1], "failed rises, detected frozen", sf + sf2)
        need("AI PAUSED" in sf2, "AI PAUSED under persistent failure", sf2)
        need("WITHDRAWN" in sf2, "last result withdrawn under failure", sf2)
        pf = con.run("python -c import cv2; print('PYF', cv2.detections(), cv2.detect_status()['state'])", timeout=120)
        need("PYF None ai_paused" in pf, "python: ai_paused and no detections under failure", pf)
        con.run("fault inject detect-infer-ok", timeout=30)
        time.sleep(2)
        so = con.run("detect status", timeout=30)
        co = status_counts(so)
        need(co and cf2 and co[1] > cf2[1], "detection resumes after fault cleared", so)
        need("AI PAUSED" not in so, "AI PAUSED clears", so)
        pk = con.run("python -c import cv2; print('PYK', cv2.detect_status()['state'])", timeout=120)
        need("PYK running" in pk, "python: running again after ok", pk)
        # The overlay on screen (Task 11): boxes in the configured class
        # colour over the analysed frame (`video src=live` since 2026-12-10).
        on_bufs = window_shots("overlay-on", 4)
        sw = shot_w[0]
        on_box = max(_count(b, BOX) for b in on_bufs)
        on_nopic = max(_count(b, NO_PIC) for b in on_bufs)
        print("test-detect: overlay box pixels running=%d no-picture=%d" % (on_box, on_nopic))
        need(on_box > 40, "box pixels in the class colour while running (%d)" % on_box)
        need(on_nopic == 0, "no NO PICTURE banner over a live picture (%d)" % on_nopic)
        # Live pane (src=live): colour picture of the analysed frame.
        grads = [_gradient(b, sw) for b in on_bufs]
        ncol = max(len(c) for c, _ in grads)
        boxes = [bb for _, bb in grads if bb]
        print("test-detect: live pane gradient colours=%d bbox=%s" % (ncol, boxes[:1]))
        need(ncol >= 3, "live pane shows >= 3 distinct picture colours (%d)" % ncol)
        changed = False
        if len(boxes) == len(on_bufs):
            bb = boxes[0]
            regs = [_region(b, sw, bb) for b in on_bufs]
            changed = any(r != regs[0] for r in regs[1:])
        need(changed, "live pane picture changes between dumps")
        if boxes:
            x0, y0, x1, y1 = boxes[0]
            inside = max(_count_in(b, sw, (x0, y0, x1, y1), BOX) for b in on_bufs)
            print("test-detect: live pane box pixels inside the picture=%d" % inside)
            need(inside > 40, "box pixels inside the picture rectangle (%d)" % inside)
        warn = max(_count(b, WARN) for b in on_bufs)
        amber = max(_count(b, WARN[:1]) for b in on_bufs)
        print("test-detect: live pane warning bar pixels=%d (amber %d)" % (warn, amber))
        need(warn > 200, "delay warning bar drawn (%d)" % warn)
        sl = con.run("detect status", timeout=30)
        need(re.search(r"live=fb-cpu live_copy_skipped=\d+ live_lag_ms=\d+|live=none live_copy_skipped=\d+ \(last fb-cpu\)", sl),
             "detect status names the fb-cpu live path", sl)
        # Source stall: NO SIGNAL, no picture.
        out = con.run("fault inject detect-src-stall", timeout=30)
        need("delivers no frames" in out, "detect-src-stall fault verb", out)
        time.sleep(1)
        st_bufs = window_shots("live-stall", 2)
        st_sig = min(_count(b, NO_SIG) for b in st_bufs)
        st_pic = max(len(_gradient(b, sw)[0]) for b in st_bufs)
        print("test-detect: live pane stalled no-signal=%d picture colours=%d" % (st_sig, st_pic))
        need(st_sig > 200, "NO SIGNAL banner on a stalled source (%d)" % st_sig)
        need(st_pic == 0, "no picture on a stalled source (%d colours)" % st_pic)
        con.run("fault inject detect-src-ok", timeout=30)
        time.sleep(2)
        np_bufs = window_shots("no-picture", 2, "/var/np.py")
        np_box = max(_count(b, BOX) for b in np_bufs)
        np_ban = min(_count(b, NO_PIC) for b in np_bufs)
        print("test-detect: no-picture pane box=%d banner=%d" % (np_box, np_ban))
        need(np_box < 10, "no box pixels over a pane with no picture (%d)" % np_box)
        need(np_ban > 200, "NO PICTURE banner on a pane with no picture (%d)" % np_ban)
        out = con.run("detect bench 3", timeout=120)
        need(re.search(r"detect bench: 3 frames in \d+ ms", out), "bench 3 frames", out)
        out = con.run("detect off", timeout=60)
        need(re.search(r"detect: off \(captured=\d+ detected=[1-9]\d*", out), "off summary", out)
        out = con.run("detect status", timeout=30)
        need("detect: idle (off)" in out, "status idle after off", out)
        po = con.run("python -c import cv2; print('PYO', cv2.detections(), cv2.detect_status()['state'])", timeout=120)
        need("PYO None off" in po, "python None after detect off", po)
        off_bufs = window_shots("overlay-off", 2)
        off_box = max(_count(b, BOX) for b in off_bufs)
        off_ban = min(_count(b, NO_PIC) for b in off_bufs)
        print("test-detect: overlay off box=%d banner=%d" % (off_box, off_ban))
        need(off_box < 10, "no box pixels with detect off (%d)" % off_box)
        need(off_ban > 200, "detect off: the detector pane has no picture, NO PICTURE banner (%d)" % off_ban)

        out = con.run("detect on model=%s source=synth4k score=0.01" % DEV, timeout=180)
        need("detect: on source=synth4k" in out, "synth4k on", out)
        time.sleep(5)
        s4 = con.run("detect status", timeout=30)
        need(re.search(r"detect: 28 tiles \(640 px, overlap 64\) k=5 sweep 6 frames \(cold", s4), "4K 28 tiles sweep 6", s4)
        c4 = status_counts(s4)
        need(c4 and c4[1] > 0, "4K detected > 0", s4)
        out = con.run("detect off", timeout=60)
        need("detect: off" in out, "4K off", out)
        need("detect: idle (off)" in con.run("detect status", timeout=30), "idle after 4K off")

        # Segmentation layer.
        out = con.run("detect on model=%s source=synth1080 tasks=det,seg" % DEV, timeout=60)
        need("tasks=det,seg needs segmodel=<path>" in out, "seg without segmodel refused", out)
        out = con.run("detect on model=%s source=synth1080 tasks=det,seg segmodel=%s segevery=0" % (DEV, SEGDEV), timeout=60)
        need("segevery must be 1..100" in out, "segevery=0 refused", out)
        out = con.run("detect on model=%s source=synth1080 segmodel=%s" % (DEV, SEGDEV), timeout=60)
        need("segmodel= needs tasks=det,seg" in out, "segmodel without task refused", out)
        out = con.run("detect on model=%s source=synth1080 tasks=det,seg segmodel=%s" % (DEV, DEV), timeout=60)
        need("refused - seg model: not a segmenter" in out, "detector as segmodel refused", out)
        out = con.run("detect on model=%s source=synth1080 tasks=det,seg segmodel=/var/nx/none.nxg" % DEV, timeout=60)
        need("refused - seg model: seg model file not found" in out, "missing segmodel refused", out)
        out = con.run("detect on model=%s source=synth1080 score=0.01 tasks=det,seg segmodel=%s" % (DEV, SEGDEV), timeout=120)
        need("detect: on source=synth1080" in out and "tasks=det,seg" in out, "det,seg on", out)
        time.sleep(4)
        ss = con.run("detect status", timeout=30)
        need("detect: seg input 320x180 classes=4 map 160x90" in ss, "seg geometry in status", ss)
        sc = seg_counts(ss)
        need(sc and sc[0] > 0 and sc[1] == 0, "seg done > 0, failed 0", ss)
        need(re.search(r"detect: seg result seq=\d+ age_ms=\d+", ss), "seg result seq/age", ss)
        need(re.search(r"detect: seg every 3 frames rate=\d+\.\d/s last seg age_ms=\d+", ss), "seg rate + age line (segevery default 3)", ss)
        dd = status_counts(ss)
        need(sc and dd and sc[0] < dd[0], "seg runs on fewer frames than captured", ss)
        pyc = ("import cv2; s=cv2.segmentation(); d=cv2.detections(); "
               "print('PYS none') if s is None else "
               "print('PYS', s['seq'], s['w'], s['h'], len(s['classes']), max(s['classes']) < 4, "
               "len(set(s['classes'])) > 1, d is not None)")
        # Seg runs every 3rd frame (~600 ms apart on QEMU's CPU int8 path),
        # so a read may legitimately land on a withdrawn result: retry.
        for _ in range(8):
            ps = con.run("python -c " + pyc, timeout=120)
            if "PYS none" not in ps:
                break
        need(re.search(r"PYS \d+ 160 90 14400 True True True", ps), "python segmentation 160x90 map", ps)
        con.run("fault inject detect-seg-fail", timeout=30)
        time.sleep(2)
        f1 = con.run("detect status", timeout=30)
        time.sleep(1)
        f2 = con.run("detect status", timeout=30)
        g1, g2 = seg_counts(f1), seg_counts(f2)
        d1, d2 = status_counts(f1), status_counts(f2)
        need(g1 and g2 and g2[1] > g1[1] and g2[0] == g1[0], "seg failed rises, seg done frozen", f1 + f2)
        need(d1 and d2 and d2[1] > d1[1], "detections keep publishing under seg failure", f1 + f2)
        need("seg AI PAUSED" in f2, "seg AI PAUSED under seg failure", f2)
        need(re.search(r"seg result seq=\d+ age_ms=\d+ WITHDRAWN", f2), "seg result withdrawn", f2)
        need("detect: AI PAUSED" not in f2, "det not paused by seg failure", f2)
        pf = con.run("python -c import cv2; print('PYSF', cv2.segmentation(), cv2.detections() is not None)", timeout=120)
        need("PYSF None True" in pf, "python: segmentation None, detections still served", pf)
        con.run("fault inject detect-seg-ok", timeout=30)
        time.sleep(2)
        so = con.run("detect status", timeout=30)
        g3 = seg_counts(so)
        need(g3 and g2 and g3[0] > g2[0], "seg resumes after fault cleared", so)
        need("seg AI PAUSED" not in so, "seg AI PAUSED clears", so)
        out = con.run("detect off", timeout=60)
        need(re.search(r"detect: seg done=[1-9]\d* failed=[1-9]\d*", out), "off prints seg counts", out)
        po = con.run("python -c import cv2; print('PYSO', cv2.segmentation())", timeout=120)
        need("PYSO None" in po, "python segmentation None after off", po)

        # Descriptive text layer.
        out = con.run("detect on model=%s source=synth1080 txtevery_ms=200" % DEV, timeout=60)
        need("txtevery_ms= needs txt in tasks=" in out, "txtevery_ms without txt refused", out)
        out = con.run("detect on model=%s source=synth1080 tasks=det,txt txtevery_ms=50" % DEV, timeout=60)
        need("txtevery_ms must be 100..60000" in out, "txtevery_ms=50 refused", out)
        out = con.run("detect on model=%s source=synth1080 tasks=txt" % DEV, timeout=60)
        need("tasks must be det" in out, "txt without det refused", out)

        def det_rate(tasks):
            o = con.run("detect on model=%s source=synth1080 score=0.01 tasks=%s" % (DEV, tasks), timeout=120)
            need("detect: on source=synth1080" in o and ("tasks=%s" % tasks) in o, "on tasks=%s" % tasks, o)
            time.sleep(3)
            a1 = status_counts(con.run("detect status", timeout=30))
            time.sleep(8)
            a2 = status_counts(con.run("detect status", timeout=30))
            return (a2[1] - a1[1]) if a1 and a2 else None

        r_off = det_rate("det")
        con.run("detect off", timeout=60)
        r_on = det_rate("det,txt")
        need(r_off and r_on and abs(r_on - r_off) <= 0.25 * r_off,
             "det rate with txt on vs off within 25%% (off=%s on=%s)" % (r_off, r_on), "")
        st = con.run("detect status", timeout=30)
        need(re.search(r"detect: txt backend=stub \(test only\) every 100 ms rate=\d+\.\d/s done=[1-9]\d* failed=0 last ms=\d+ limit 500 ms", st), "txt status line", st)
        need(re.search(r"detect: Generated text seq=\d+ age_ms=\d+ len=\d+", st), "caption seq/age/len in status", st)
        need("stubcaption" not in st, "status never prints the text", st)
        pyc = ("import cv2; c=cv2.caption(); "
               "print('PYT none') if c is None else "
               "print('PYT', c['seq'], c['age_ms'], 'tubcapt' in c['text'], len(c['text']) <= 240)")
        for _ in range(5):
            pt = con.run("python -c " + pyc, timeout=120)
            if "PYT none" not in pt:
                break
        need(re.search(r"PYT \d+ \d+ True True", pt), "python caption with seq/age", pt)
        out = con.run("detect caption", timeout=30)
        need(re.search(r"detect: Generated text seq=\d+ age_ms=\d+ len=\d+", out), "detect caption header", out)
        need("Generated text (check it against the picture): stubcaption: a " in out, "detect caption text on the wire", out)
        out = con.run("fault as-agent detect caption", timeout=30)
        need("detect caption: refused - local console only" in out, "agent detect caption refused", out)
        con.run("fault inject detect-txt-fail", timeout=30)
        time.sleep(2)
        t1 = con.run("detect status", timeout=30)
        time.sleep(1)
        t2 = con.run("detect status", timeout=30)
        m1 = re.search(r"txt backend=.* done=(\d+) failed=(\d+)", t1)
        m2 = re.search(r"txt backend=.* done=(\d+) failed=(\d+)", t2)
        need(m1 and m2 and int(m2.group(2)) > int(m1.group(2)) and m2.group(1) == m1.group(1), "txt failed rises, done frozen", t1 + t2)
        need("txt AI PAUSED" in t2 and "WITHDRAWN" in t2, "caption withdrawn under txt failure", t2)
        pf = con.run("python -c import cv2; print('PYTF', cv2.caption(), cv2.detections() is not None)", timeout=120)
        need("PYTF None True" in pf, "python: caption None, detections served", pf)
        con.run("fault inject detect-txt-ok", timeout=30)
        # Budget latch: one caption run over 15 ms latches txt off; det keeps publishing.
        con.run("fault inject detect-txt-slow", timeout=30)
        time.sleep(2)
        l1 = con.run("detect status", timeout=30)
        time.sleep(2)
        l2 = con.run("detect status", timeout=30)
        need(re.search(r"txt LATCHED OFF \(a caption run took \d+ ms, over the 15 ms tick budget", l2), "txt latched off over budget", l2)
        e1, e2 = status_counts(l1), status_counts(l2)
        need(e1 and e2 and e2[1] > e1[1], "det keeps publishing after the latch", l1 + l2)
        need("detect: AI PAUSED" not in l2, "det not paused by the latch", l2)
        con.run("fault inject detect-txt-ok", timeout=30)
        out = con.run("detect off", timeout=60)
        need(re.search(r"detect: txt done=[1-9]\d* failed=[1-9]\d*", out), "off prints txt counts", out)
        po = con.run("python -c import cv2; print('PYTO', cv2.caption())", timeout=120)
        need("PYTO None" in po, "python caption None after off", po)

        # Every DETECT audit row is mirrored into the interaction log by
        # AuditLog::log (interaction_log::audit_mirror, action 40).
        io = con.run("log io 50 chan=detect", timeout=60)
        need(re.search(r"what=detect/on note=audit .*outcome=ok sum=[0-9a-f]{8}", io), "DETECT on audit row", io)
        need(re.search(r"what=detect/off note=audit .*outcome=ok", io), "DETECT off audit row", io)
        need(re.search(r"what=detect/on-txt note=audit .*outcome=ok", io), "DETECT txt audit row", io)
        need(re.search(r"what=detect/caption note=audit .*outcome=denied .*org=agent", io), "DETECT agent caption refusal row", io)
        need(re.search(r"what=detect/on-seg note=audit .*outcome=ok sum=[0-9a-f]{8}", io), "DETECT seg model audit row", io)
        need(re.search(r"what=detect/off note=audit .*outcome=denied .*org=agent", io), "DETECT agent off refusal row", io)
        need(re.search(r"what=detect/on note=audit .*outcome=denied .*org=agent", io), "DETECT agent refusal row", io)
        need(re.search(r"what=synth1080:det_tiny.nxg note=session rx=\d+ tx=[1-9]", io), "interaction session row", io)
        out = con.run("audit verify", timeout=120)
        need("audit: in-memory chain OK" in out, "audit chain verifies", out)
        logs = ""
        for p in ("/var/log/console.log", "/var/log/console.log.1", "/var/log/audit.log", "/var/log/interaction.log"):
            logs += con.run("cat %s" % p, timeout=120)
        need(not re.search(r"\b(x|y|w|h)=\d+ (x|y|w|h)=\d+", logs), "no box coordinates in /var/log", "")
        need("stubcaption" not in logs, "no caption text in /var/log", "")

    for f in fails:
        print("test-detect: FAIL %s" % f)
    if fails:
        raise SystemExit(1)
    print("test-detect: PASS")
