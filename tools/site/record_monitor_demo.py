#!/usr/bin/env python3
"""Record the medical monitor demos for the site (docs/site/media).

Boots a virtio-gpu kernel under QEMU, opens each screen with
`monitor <preset> demo` over the serial console, grabs the guest display
with QMP screendumps at a fixed rate, stamps the command that opened the
screen in a caption bar, and encodes one H.264 MP4 plus a poster per video.

    make build-with-micropython DISPLAY_FEATURES=display-virtio-gpu
    python3 tools/site/record_monitor_demo.py --kernel target/aarch64-unknown-none/release/nexusai

All data on these screens comes from the built-in simulator; every demo
screen carries its own NOT FOR PRIMARY MONITORING footer.
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "qemu_harness"))
from harness import QemuConsole, qemu_virt_argv  # noqa: E402
from qmp import Qmp  # noqa: E402

# (output name, poster segment, poster second within it, [(console command, seconds recorded, seconds to skip after opening)])
# The `demo` scenario (anesthesia_or) dips SpO2 to 86 between 30 and 55 s of its
# 180 s loop (.agents/nexusai/medical/scenarios/demo.json); 62 s shows the dip
# and the alarm; the poster at 52 s shows "SpO2 LOW 86 < 90".  `ctg` is steady.
VIDEOS = {
    "anesthesia": ("nexusai-anesthesia-qemu", 0, 52, [("monitor anesthesia_or demo", 62, 2)]),
    "ctg": ("nexusai-ctg-qemu", 0, 18, [("monitor ctg_monitor demo", 25, 3)]),
    # endoscopy_gi.json: polyp from 20 s, grows as the scope nears it until 46 s.
    "endoscopy": ("nexusai-endoscopy-qemu", 0, 36, [("monitor endoscopy_gi demo", 45, 2)]),
    # icu.json: steady ICU patient, two infusions running, labs table.  The 40 s
    # settle lets the 8 h trends get their first 5 s samples (before that they
    # read NO SIGNAL, which is correct but looks broken in a clip).
    "icu": ("nexusai-icu-qemu", 0, 12, [("monitor icu_bedside demo", 20, 40)]),
}
# GUI templates (2026-11-30): each request is typed at the console with no model
# loaded (keyword route to a built-in NXUI template), the window is driven over
# QMP while it records, ESC closes it and the Refine picker is dismissed.
# (request, seconds recorded, [(seconds into the segment, action)]); an action
# is ("type", text) or ("key", qcode).
TEMPLATES = [
    ("write a gui 3d viewer app that shows a torus", 10, [(6, ("key", "spc")), (7, ("key", "right")), (8, ("key", "right"))]),
    ("write a gui 3d form app", 10, [(2, ("type", "ada")), (3, ("key", "tab")), (3.5, ("type", "two"))]),
    ("write a gui form app", 9, [(2, ("type", "ada")), (3, ("key", "tab")), (3.5, ("type", "lovelace")), (5, ("key", "tab")), (5.5, ("type", "visitor")), (7, ("key", "tab")), (7.5, ("key", "ret"))]),
    ("write a gui calculator app", 7, [(2, ("key", "tab")), (2.3, ("key", "tab")), (2.6, ("key", "tab")), (2.9, ("key", "tab")), (3.5, ("key", "ret")), (4.5, ("key", "ret"))]),
    ("write a gui checklist app", 7, [(2.5, ("key", "ret")), (4, ("key", "tab")), (4.5, ("key", "ret"))]),
    ("write a gui stopwatch app", 7, [(2, ("key", "tab")), (2.5, ("key", "ret"))]),
    ("write a gui status board app", 6, []),
]
TEMPLATE_VIDEO = ("nexusai-templates-qemu", 0, 4)  # name, poster segment, poster second
# Textured organ example (2026-12-06): the 3D viewer on `model=bladder`.  It
# spins, SPACE stops it, the arrows turn and tilt it, = (or +) zooms in, SPACE spins
# it again.  The surface is generated in code; an illustration, not anatomy.
ORGAN3D = [
    ("write a gui 3d viewer app that shows a bladder", 17,
     [(7, ("key", "spc")), (8, ("key", "right")), (8.6, ("key", "right")), (9.4, ("key", "up")),
      (10.5, ("key", "equal")), (11.5, ("key", "equal")), (13.5, ("key", "spc"))]),
]
# The inside view of the colon, its own video: the spin rolls it; SPACE
# stops, the arrows tilt and roll, = narrows the field, SPACE rolls on.
COLON3D = [
    ("write a gui 3d viewer app that shows a colon", 20,
     [(8, ("key", "spc")), (9, ("key", "up")), (10, ("key", "right")), (11, ("key", "right")),
      (12, ("key", "equal")), (13, ("key", "equal")), (15, ("key", "down")), (16, ("key", "spc"))]),
]
COLON3D_VIDEO = ("nexusai-colon3d-qemu", 0, 4)
ORGAN3D_VIDEO = ("nexusai-organ3d-qemu", 0, 12)
CAPTION_H = 44


def _font(size: int):
    for p in ("/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/Menlo.ttc",
              "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"):
        if os.path.exists(p):
            return ImageFont.truetype(p, size)
    return ImageFont.load_default()


class Recorder:
    """Screendumps at `fps` into numbered JPEGs with a caption bar."""

    def __init__(self, qmp: Qmp, lock: threading.Lock, out: Path, fps: float) -> None:
        self.qmp, self.lock, self.out, self.period = qmp, lock, out, 1.0 / fps
        self.n = 0
        self.caption = ""
        self.font = _font(22)

    def segment(self, caption: str, seconds: float) -> None:
        self.caption = caption
        tmp = self.out / "grab.ppm"
        total = round(seconds / self.period)
        t0 = time.monotonic()
        done = 0
        while done < total:
            with self.lock:
                self.qmp.screendump(str(tmp))
            # Real-time playback: a slow grab fills the slots it overran.
            slot = min(total, int((time.monotonic() - t0) / self.period) + 1)
            self._save(tmp, max(1, slot - done))
            done += max(1, slot - done)
            wait = t0 + done * self.period - time.monotonic()
            if wait > 0:
                time.sleep(wait)

    def _save(self, ppm: Path, repeat: int) -> None:
        img = Image.open(ppm).convert("RGB")
        w, h = img.size
        frame = Image.new("RGB", (w, h + CAPTION_H), (12, 26, 32))
        frame.paste(img, (0, 0))
        d = ImageDraw.Draw(frame)
        d.text((16, h + 10), "> " + self.caption, font=self.font, fill=(91, 214, 184))
        for _ in range(repeat):
            frame.save(self.out / f"f{self.n:06d}.jpg", quality=90)
            self.n += 1


def record(kernel: str, which: list[str], media: Path, fps: float, cpu_args: list[str], keep: bool) -> None:
    work = Path(tempfile.mkdtemp(prefix="medvid"))
    sock = str(work / "qmp.sock")
    extra = ["-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-mouse-pci",
             "-qmp", f"unix:{sock},server=on,wait=off"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, str(work / "serial.log")) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        lock = threading.Lock()
        try:
            for key in which:
                name, poster_seg, poster_s, segs = VIDEOS[key]
                frames = work / name
                frames.mkdir()
                rec = Recorder(qmp, lock, frames, fps)
                poster_frame = None
                for i, (cmd, secs, settle) in enumerate(segs):
                    con.send_line(cmd)
                    con.expect(r"monitor: ", 120)
                    time.sleep(settle)
                    start = rec.n
                    rec.segment(cmd, secs)
                    if i == poster_seg:
                        poster_frame = min(rec.n - 1, start + int(poster_s * fps))
                    with lock:
                        qmp.tap("esc")
                    time.sleep(3)
                    con.run("vitals status", timeout=120)
                _encode(frames, fps, media / f"{name}.mp4")
                Image.open(frames / f"f{poster_frame:06d}.jpg").save(media / f"{name.replace('-qemu', '')}-poster.jpg",
                                                                    quality=82)
                print(f"{name}: {rec.n} frames -> {media / (name + '.mp4')}")
        finally:
            qmp.close()
    if not keep:
        shutil.rmtree(work, ignore_errors=True)
    else:
        print("frames kept in", work)


def record_templates(kernel: str, media: Path, fps: float, cpu_args: list[str], keep: bool,
                     templates=None, video=None, poster: str = "nexusai-templates-poster.jpg") -> None:
    templates = TEMPLATES if templates is None else templates
    work = Path(tempfile.mkdtemp(prefix="tplvid"))
    sock = str(work / "qmp.sock")
    extra = ["-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-mouse-pci",
             "-qmp", f"unix:{sock},server=on,wait=off"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    name, poster_seg, poster_s = video or TEMPLATE_VIDEO
    with QemuConsole(argv, str(work / "serial.log")) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        lock = threading.Lock()
        try:
            frames = work / name
            frames.mkdir()
            rec = Recorder(qmp, lock, frames, fps)
            poster_frame = 0
            for i, (req, secs, actions) in enumerate(templates):
                con.send_line(req)
                con.expect(r"builtin gui template \w+: ok", 300)
                time.sleep(4)

                def drive(actions=actions):
                    t0 = time.monotonic()
                    for at, (kind, arg) in actions:
                        d = t0 + at - time.monotonic()
                        if d > 0:
                            time.sleep(d)
                        with lock:
                            qmp.type_text(arg) if kind == "type" else qmp.tap(arg)
                th = threading.Thread(target=drive)
                start = rec.n
                th.start()
                rec.segment(req, secs)
                th.join()
                if i == poster_seg:
                    poster_frame = min(rec.n - 1, start + int(poster_s * fps))
                with lock:
                    qmp.tap("esc")
                con.expect(r"Refine", 120)
                con.send_line("1")
                con.expect(r" % ", 60)
            _encode(frames, fps, media / f"{name}.mp4")
            Image.open(frames / f"f{poster_frame:06d}.jpg").save(media / poster, quality=82)
            print(f"{name}: {rec.n} frames -> {media / (name + '.mp4')}")
        finally:
            qmp.close()
    if not keep:
        shutil.rmtree(work, ignore_errors=True)
    else:
        print("frames kept in", work)


def _encode(frames: Path, fps: float, out: Path) -> None:
    subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-framerate", str(fps), "-i", str(frames / "f%06d.jpg"),
                    "-vf", "scale=1280:-2:flags=lanczos,fps=30", "-c:v", "libx264", "-preset", "slow", "-crf", "26",
                    "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-an", str(out)], check=True)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--media", default=str(HERE.parents[1] / "docs" / "site" / "media"))
    ap.add_argument("--fps", type=float, default=8.0)
    ap.add_argument("--only", choices=sorted(VIDEOS) + ["templates", "organ3d", "colon3d"], action="append")
    ap.add_argument("--qemu-cpu", default="-cpu max")
    ap.add_argument("--keep-frames", action="store_true")
    a = ap.parse_args()
    which = a.only or list(VIDEOS) + ["templates", "organ3d", "colon3d"]
    monitors = [w for w in which if w in VIDEOS]
    if monitors:
        record(a.kernel, monitors, Path(a.media), a.fps, a.qemu_cpu.split(), a.keep_frames)
    if "templates" in which:
        record_templates(a.kernel, Path(a.media), a.fps, a.qemu_cpu.split(), a.keep_frames)
    if "organ3d" in which:
        record_templates(a.kernel, Path(a.media), a.fps, a.qemu_cpu.split(), a.keep_frames,
                         templates=ORGAN3D, video=ORGAN3D_VIDEO, poster="nexusai-organ3d-poster.jpg")
    if "colon3d" in which:
        record_templates(a.kernel, Path(a.media), a.fps, a.qemu_cpu.split(), a.keep_frames,
                         templates=COLON3D, video=COLON3D_VIDEO, poster="nexusai-colon3d-poster.jpg")


if __name__ == "__main__":
    main()
