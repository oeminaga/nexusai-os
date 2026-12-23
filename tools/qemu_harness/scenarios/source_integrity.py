"""test-source-integrity: source images are only ever overlaid (2026-12-10).

Slice 1 of docs/superpowers/specs/2026-12-10-source-image-integrity-design.md:
* `_medimg` filters return a NEW derived image and leave the source as it
  was (before, they overwrote the source handle in place) - only the
  unchanged permission gate is checked here, see CASES;
* a screen capture (`gui.screenshot`, the same writer as `shot screen` and
  `rec screen`) says inside the PNG that it is a composite with overlays,
  in a tEXt chunk before the image data.
"""
import os
import re
import sys

from harness import QemuConsole, qemu_virt_argv

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", ".."))
from tools.nxsr_to_mp4 import read_frames, verify_sig, verify_source  # noqa: E402

# Source recording (slice 2): frames captured by a camera user while
# `rec source` runs are stored unmodified; the host re-hashes them.
CAPTURE = (
    "import camera,time; c=camera.VideoCapture(0,64,48,10); c.open(); "
    "n=sum(1 for i in range(10) if c.read()[0] and time.sleep_ms(150) is None); print('RD', n)"
)

CASES = [
    # The `_medimg` natives need an authenticated sandbox user, which the
    # console has not got: the gate must be unchanged (-2), including the
    # new `free`.  The derived-image path itself is exercised only on a
    # signed-in session (no QEMU fixture for that yet).
    (
        "import _medimg as m; print('MG', m.create(8,4), m.blur(0,0), m.free(0))",
        "MG -2 -2 -2",
    ),
    (
        "import gui; p=gui.screenshot(); d=open(p,'rb').read(); i=d.find(b'tEXt'); "
        "print('PT', i > 0 and i < d.find(b'IDAT'), b'screen composite' in d[:400])",
        "PT True True",
    ),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    failures = []
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for code, want in CASES:
            out = con.run("python -c " + code, timeout=180)
            if want not in out:
                failures.append((want, out.strip()[-300:]))
        out = con.run("rec source key", timeout=60)
        km = re.search(r"recording key ([0-9a-f]{32}) \((provisioned|ephemeral) root", out)
        if not km:
            failures.append(("rec source key", out.strip()[-300:]))
        for bad, want in (("auto", "usage"), ("0s", "time must be"), ("1h", "at most 1800s")):
            out = con.run("rec source start " + bad, timeout=60)
            if want not in out or "recording camera" in out:
                failures.append(("rec source start " + bad, out.strip()[-300:]))
        # A set time (2026-12-22): stops by itself, chain and signature
        # written, and no frame is stored after the end or twice.
        out = con.run("rec source start 10 5s", timeout=60)
        if "at up to 10 fps for 5s" not in out:
            failures.append(("rec source start 10 5s", out.strip()[-300:]))
        con.run("python -c " + CAPTURE, timeout=180)
        m = con.expect(r"rec source: stopped (\S+) frames=(\d+) .*length=5\.0s .*: set time reached", timeout=60)
        out = con.run(
            "python -c import struct; d=open('%s','rb').read(); i=20; ts=[]; "
            "exec('while i+8<=len(d):\\n t,l=struct.unpack(\"<II\",d[i:i+8]); i+=8+l; ts.append(t)'); "
            "print('TIMED', len(ts), i==len(d), max(ts)<5000, len(set(ts))==len(ts)); "
            "print(open('%s.chain').read().split(chr(10))[1], len(open('%s.sig').read())>0)" % ((m.group(1),) * 3),
            timeout=120,
        )
        n = int(m.group(2))
        if n < 1 or "TIMED %d True True True" % n not in out or "frames %d True" % n not in out:
            failures.append(("timed source recording", out.strip()[-300:]))
        else:
            print("test-source-integrity: timed recording ok, %d frames" % n)
        out = con.run("rec source start 10", timeout=60)
        if "recording camera frames" not in out:
            failures.append(("rec source start", out.strip()[-300:]))
        out = con.run("python -c " + CAPTURE, timeout=180)
        if "RD 10" not in out:
            failures.append(("RD 10", out.strip()[-300:]))
        out = con.run("rec source stop", timeout=60)
        m = re.search(r"rec source: (\S+) frames=(\d+)", out)
        if not m or int(m.group(2)) < 1:
            failures.append(("frames>=1", out.strip()[-300:]))
        else:
            path = m.group(1)
            out = con.run(
                "python -c d=open('%s','rb').read(); print('HX', ''.join('%%02x' %% b for b in d))" % path,
                timeout=180,
            )
            hx = re.search(r"HX ([0-9a-f]+)", out)
            if not hx:
                failures.append(("hex dump", out.strip()[-300:]))
            else:
                (w, h, fps, flags), frames = read_frames(bytes.fromhex(hx.group(1)))
                out = con.run(
                    "python -c d=open('%s.chain','rb').read(); print('CX', ''.join('%%02x' %% b for b in d))" % path,
                    timeout=60,
                )
                cx = re.search(r"CX ([0-9a-f]+)", out)
                side = bytes.fromhex(cx.group(1)) if cx else None
                if side is None:
                    failures.append(("chain sidecar", out.strip()[-300:]))
                if flags != 2 or not frames or not verify_source(frames, side):
                    failures.append(("source flag + sha256", "flags=%d frames=%d" % (flags, len(frames))))
                else:
                    print("test-source-integrity: %d source frames verified" % len(frames))
                out = con.run(
                    "python -c d=open('%s.sig','rb').read(); print('SX', ''.join('%%02x' %% b for b in d))" % path,
                    timeout=120,
                )
                sx = re.search(r"SX ([0-9a-f]+)", out)
                if not sx or side is None:
                    failures.append(("sig sidecar", out.strip()[-300:]))
                else:
                    sig = bytes.fromhex(sx.group(1))
                    pin = km.group(1) if km else None
                    if not verify_sig(side, sig, pin):
                        failures.append(("signature verifies with the pinned key", ""))
                    # A changed .chain must fail, and so must another pinned key.
                    if verify_sig(side.replace(b"frames ", b"frames 1"), sig, pin):
                        failures.append(("edited chain refused", ""))
                    if verify_sig(side, sig, "00" * 16):
                        failures.append(("wrong pinned key refused", ""))
    for want, got in failures:
        print("test-source-integrity: FAIL wanted %r, got: %s" % (want, got))
    if failures:
        raise SystemExit(1)
    print("test-source-integrity: PASS (%d cases)" % len(CASES))
