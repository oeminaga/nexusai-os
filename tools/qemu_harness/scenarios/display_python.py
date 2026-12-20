"""test-display-python: the screen and camera display settings from device
Python (2026-12-17).

QEMU has no native HDMI output, so the HDMI mode list and mode switch must
refuse with OSError(ENODEV); the screen size, the mode generation, the
camera settings, `imshow(fit=...)` and `camera.stream()` run for real on
the test-pattern camera.  The HDMI mode calls themselves are a board test.
"""
import re

from harness import QemuConsole, qemu_virt_argv


SCRIPT = """import display, camera
w, h = display.size()
print('SIZE', w > 0 and h > 0, display.refresh() >= 0)
g = display.generation()
print('GEN', display.changed(g))
print('MODE', display.mode()['width'] == w)
for name, call in (('MODES', display.modes), ('LINK', display.link),
                   ('SET', lambda: display.set_mode('max'))):
    try:
        call()
        print(name, 'no error')
    except OSError as e:
        print(name, e.args[0])
print('FIT', camera.fit(), camera.fit('cover'), camera.fit())
try:
    camera.fit('zoom')
except ValueError:
    print('FIT_BAD', camera.fit())
print('FLAGS', camera.follow(), camera.direct(False), camera.direct(), camera.direct(True))
cap = camera.VideoCapture(0)
cap.open()
print('SRC', len(camera.source()) == 3)
ok, frame = cap.read()
fw = int(cap.get(camera.CAP_PROP_FRAME_WIDTH))
fh = int(cap.get(camera.CAP_PROP_FRAME_HEIGHT))
for fit in (None, 'contain', 'cover', 'stretch'):
    camera.imshow('v', frame, fw, fh, fit=fit)
print('SHOWN', ok)
print('STREAM', camera.stream(3))
cap.release()
try:
    camera.stream(1)
except OSError as e:
    print('NOCAM', e.args[0])
camera.fit('contain')
print('DONE')
"""


def _stage(con, path, data):
    """Write `data` to `path` on the device (64 bytes per console line)."""
    for i in range(0, len(data), 64):
        verb = "appendhex" if i else "writehex"
        out = con.run(verb + " " + path + " " + data[i:i + 64].hex(), timeout=60)
        assert "hex:" not in out, f"staging {path}: {out.strip()[-300:]}"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        _stage(con, "/var/t_display.py", SCRIPT.encode())
        out = con.run("python -c exec(open('/var/t_display.py').read())", timeout=300)
        tail = out.strip()[-1200:]
        assert "SIZE True True" in out, f"display.size: {tail}"
        assert "GEN False" in out, f"display.generation: {tail}"
        assert "MODE True" in out, f"display.mode: {tail}"
        # 19 = ENODEV: no native HDMI output on QEMU.
        for name in ("MODES", "LINK", "SET"):
            assert re.search(name + r" 19\b", out), f"display {name} refusal: {tail}"
        assert "FIT contain cover cover" in out, f"camera.fit: {tail}"
        assert "FIT_BAD cover" in out, f"camera.fit refusal: {tail}"
        assert "FLAGS True False False True" in out, f"camera.follow/direct: {tail}"
        assert "SRC True" in out, f"camera.source: {tail}"
        assert "SHOWN True" in out, f"camera.imshow(fit=): {tail}"
        assert "STREAM 3" in out, f"camera.stream: {tail}"
        assert "NOCAM 19" in out, f"camera.stream with no camera: {tail}"
        assert "DONE" in out, f"script did not finish: {tail}"

        out = con.run("pwd", timeout=60)
        assert "/" in out, "console did not come back"
