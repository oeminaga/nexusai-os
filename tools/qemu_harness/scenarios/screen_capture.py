"""test-screen-capture: screenshots and recordings of the screen and the
console (2026-11-30, spec docs/superpowers/specs/2026-11-30-screen-console-
capture-design.md).

- `shot screen` queues a background job: the prompt returns at once, other
  commands run while it encodes, and the main loop announces
  `shot: saved <path> <w>x<h> <bytes> bytes`.  The file is checked ON the
  device (signature, IHDR size, IEND tail) and it must be well under raw RGB size.
- `shot console` saves the console tail as text and as a rendered PNG.
- `rec screen start 4` records in the background while commands keep
  answering; `stop` reports frames; the NXSR file is walked on the device.
  A second `stop` says `not recording`; a second `start` while one runs
  says `already recording`.
- `rec screen start 6s` (auto rate) stores changed frames only, stops by
  itself and lasts exactly 6 s; wrong arguments are refused.
- `rec console start|stop` keeps the lines typed in between, timestamped.
- Python `gui.screenshot()` returns a path; a read-only target raises
  OSError (operator FS ACL).
"""
import re
import time

from harness import QemuConsole, qemu_virt_argv


CHECK_PNG = (
    "python -c d=open('{p}','rb').read(); import struct; "
    "w,h=struct.unpack('>II',d[16:24]); "
    "print('PNGCHK', d[:8]==bytes([137,80,78,71,13,10,26,10]), w, h, len(d), d[-8:-4]==b'IEND')"
)

def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        # --- shot screen: background, prompt returns immediately ---------
        t0 = time.time()
        q = con.run("shot screen", timeout=60)
        assert re.search(r"shot: capturing (\d+)x(\d+) -> /rec/shot-screen-0\.png", q), q[-400:]
        # The console answers while the shot is being encoded.
        e = con.run("echo parallel-ok", timeout=30)
        assert "parallel-ok" in e, e[-300:]
        m = con.expect(r"shot: saved /rec/shot-screen-0\.png (\d+)x(\d+) (\d+) bytes", timeout=180)
        w, h, size = int(m.group(1)), int(m.group(2)), int(m.group(3))
        # Compressed (Up filter + fixed-Huffman runs): a UI screen must be
        # far below raw RGB, or a recording fills the disk (2026-11-30).
        assert size < w * h * 3 // 10, f"{size} bytes for {w}x{h}: not compressed"
        c = con.run(CHECK_PNG.format(p="/rec/shot-screen-0.png"), timeout=120)
        assert re.search(rf"PNGCHK True {w} {h} {size} True", c), c[-400:]
        print(f"shot screen ok {w}x{h} {size} bytes in {time.time() - t0:.1f}s")

        # Explicit path over an existing file: replaced, never lost.
        con.run("write /rec/mine.png old", timeout=30)
        q = con.run("shot screen /rec/mine.png", timeout=60)
        assert "shot: capturing" in q, q[-300:]
        con.expect(r"shot: saved /rec/mine\.png \d+x\d+ \d+ bytes", timeout=180)
        c = con.run(CHECK_PNG.format(p="/rec/mine.png"), timeout=120)
        assert "PNGCHK True" in c, c[-400:]

        # --- shot console: text + rendered png ---------------------------
        con.run("echo marker-for-console-shot", timeout=30)
        s = con.run("shot console 20", timeout=60)
        assert re.search(r"shot: saved /rec/shot-console-0\.txt 20 lines \d+ bytes", s), s[-300:]
        # Not `cat`: the saved log holds copies of the prompt, which would
        # end the harness's read early.
        t = con.run("python -c print('HAS', 'marker-for-console-shot' in open('/rec/shot-console-0.txt').read())", timeout=60)
        assert "HAS True" in t, t[-400:]
        # PNG line cap: a huge count renders at most 500 lines (~8 KB tall).
        big = con.run("shot console 10000 png", timeout=120)
        mb = re.search(r"shot: saved /rec/shot-console-0\.png (\d+)x(\d+)", big)
        assert mb and int(mb.group(2)) <= 500 * 16 + 16, big[-300:]
        s = con.run("shot console 30 png", timeout=60)
        m = re.search(r"shot: saved /rec/shot-console-1\.png (\d+)x(\d+) (\d+) bytes", s)
        assert m, s[-300:]
        c = con.run(CHECK_PNG.format(p="/rec/shot-console-1.png"), timeout=120)
        assert re.search(rf"PNGCHK True {m.group(1)} {m.group(2)} {m.group(3)} True", c), c[-400:]

        # --- rec screen: background recording -----------------------------
        r = con.run("rec screen start 4", timeout=60)
        assert re.search(r"rec screen: recording /rec/screen-0\.nxsr at 4 fps", r), r[-300:]
        dup = con.run("rec screen start", timeout=30)
        assert "rec screen: already recording" in dup, dup[-300:]
        for i in range(3):
            o = con.run(f"echo while-recording-{i}", timeout=30)
            assert f"while-recording-{i}" in o, o[-300:]
            time.sleep(1.0)
        st = con.run("rec screen status", timeout=30)
        assert re.search(r"rec screen: /rec/screen-0\.nxsr frames=\d+", st), st[-300:]
        sp = con.run("rec screen stop", timeout=180)
        m = re.search(r"rec screen: /rec/screen-0\.nxsr frames=(\d+) skipped=(\d+) bytes=(\d+)", sp)
        assert m and int(m.group(1)) >= 2, sp[-300:]
        frames, nbytes = int(m.group(1)), int(m.group(3))
        again = con.run("rec screen stop", timeout=30)
        assert "rec screen: not recording" in again, again[-300:]
        walk = con.run(
            "python -c d=open('/rec/screen-0.nxsr','rb').read(); import struct; "
            "w,h,f=struct.unpack('<IIH',d[8:18]); i=20; n=0; ok=d[:8]==b'NXSR0001'; "
            "exec('while i+8<=len(d):\\n t,l=struct.unpack(\"<II\",d[i:i+8]); ok=ok and d[i+8:i+16]==bytes([137,80,78,71,13,10,26,10]); i+=8+l; n+=1'); "
            "print('NXSR', ok, n, w, h, f, len(d), i==len(d))",
            timeout=300,
        )
        assert re.search(rf"NXSR True {frames} {w} {h} 4 {nbytes} True", walk), walk[-400:]

        # --- rec screen, auto rate and a set time (2026-12-22) ------------
        for bad, want in (("fast", "usage"), ("0s", "time must be"), ("10 7m", "at most 360s")):
            r = con.run(f"rec screen start {bad}", timeout=30)
            assert want in r and "recording /rec" not in r, r[-300:]
        r = con.run("rec screen start 6s", timeout=60)
        assert "recording /rec/screen-1.nxsr at auto rate for 6s" in r, r[-300:]
        m = con.expect(r"rec screen: stopped /rec/screen-1\.nxsr frames=(\d+) skipped=0 bytes=(\d+) "
                       r"length=6\.0s avg=[\d.]+fps: set time reached", timeout=120)
        still, still_bytes = int(m.group(1)), int(m.group(2))
        # A console-only screen hardly changes: far fewer frames than looks.
        assert 2 <= still <= 8, m.group(0)
        assert "rec screen: idle" in con.run("rec screen status", timeout=30)
        stamps = (
            "python -c d=open('/rec/screen-1.nxsr','rb').read(); import struct; i=20; ts=[]; "
            "exec('while i+8<=len(d):\\n t,l=struct.unpack(\"<II\",d[i:i+8]); i+=8+l; ts.append(t)'); "
            "print('STAMPS', len(ts), ts[-1], i==len(d), sorted(ts)==ts)"
        )
        w2 = con.run(stamps, timeout=120)
        assert f"STAMPS {still} 6000 True True" in w2, w2[-400:]
        # A changing picture: more frames than the still screen gave.  Kept
        # short: 68 frames of ~110 KB filled the test volume (2026-12-22).
        con.run("rec screen start auto 5s", timeout=60)
        con.run("python -c import _gui, time; exec('for k in range(30):\\n _gui.begin_frame(); _gui.fill_rect(20,20,200,200,k*4000); _gui.end_frame(); time.sleep_ms(100)')", timeout=120)
        m = con.expect(r"rec screen: stopped /rec/screen-2\.nxsr (frames=(\d+) .*): set time reached", timeout=120)
        assert int(m.group(2)) > still + 5, f"auto did not follow a changing screen: {m.group(0)}"
        print(f"rec screen auto ok: still {still} frames {still_bytes} bytes, changing {m.group(1)}")

        # --- rec console --------------------------------------------------
        r = con.run("rec console start", timeout=30)
        assert "rec console: recording /rec/console-0.txt" in r, r[-300:]
        con.run("echo session-line-alpha", timeout=30)
        con.run("echo session-line-beta", timeout=30)
        r = con.run("rec console stop", timeout=60)
        assert re.search(r"rec console: /rec/console-0\.txt lines=\d+ dropped=0 bytes=\d+", r), r[-300:]
        t = con.run(
            "python -c d=open('/rec/console-0.txt').read(); "
            "a=[l for l in d.split(chr(10)) if l.endswith('session-line-alpha')]; "
            "print('SESS', len(a)==1 and a[0].startswith('[+'), 'session-line-beta' in d)",
            timeout=60,
        )
        assert "SESS True True" in t, t[-400:]

        # --- python -------------------------------------------------------
        p = con.run("python -c import gui; print('PYSHOT', gui.screenshot())", timeout=300)
        assert re.search(r"PYSHOT /rec/shot-screen-1\.png", p), p[-400:]
        d = con.run("python -c import gui; gui.screenshot('/etc/x.png')", timeout=120)
        assert "OSError" in d, d[-300:]
        # Traversal is refused by the same precheck as open() (review 2026-12-01).
        d = con.run("python -c import gui; gui.screenshot('/rec/../etc/y.png')", timeout=120)
        assert "OSError" in d, d[-300:]

        # --- usage + audit -------------------------------------------------
        u = con.run("shot", timeout=30)
        assert "shot: usage" in u, u[-300:]
    print(f"screen capture: rec {frames} frames {nbytes} bytes — PASS")
