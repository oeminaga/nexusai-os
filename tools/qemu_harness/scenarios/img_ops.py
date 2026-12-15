"""test-img-ops: the cv2 frame operations that run in the kernel (2026-12-08).

cv2.resize / crop / blur / threshold / absdiff / histogram / cvtColor call
the `_img` natives (src/kernel/img_ffi.rs), which cut each operation into
row bands for the worker pool.  QEMU builds here are single-core, so this
checks the Python -> C -> Rust path and the results (known small values and
a 640x480 frame that spans many bands), NOT the parallel speed-up: that is a
board measurement.  The band arithmetic itself is host-tested
(`img_ops_tests`).
"""
from harness import QemuConsole, qemu_virt_argv

CASES = [
    # (python one-liner, text that must appear)
    ("import cv2; print('RZ', list(cv2.resize(bytes([0,200]), (4,1), size=(2,1))))", "RZ [0, 50, 150, 200]"),
    (
        "import cv2; print('RN', list(cv2.resize(bytes([0,200]), (4,1), size=(2,1), interpolation=cv2.INTER_NEAREST)))",
        "RN [0, 0, 200, 200]",
    ),
    ("import cv2; print('GR', list(cv2.cvtColor(bytes([10,20,30,200,100,0]), cv2.COLOR_RGB2GRAY)))", "GR [18, 118]"),
    ("import cv2; print('SW', list(cv2.cvtColor(bytes([10,20,30]), cv2.COLOR_BGR2RGB)))", "SW [30, 20, 10]"),
    ("import cv2; print('G3', list(cv2.cvtColor(bytes([7,9]), cv2.COLOR_GRAY2RGB)))", "G3 [7, 7, 7, 9, 9, 9]"),
    ("import cv2; print('TH', list(cv2.threshold(bytes([0,99,100,101,255]), 100)[1]))", "TH [0, 0, 0, 255, 255]"),
    (
        "import cv2; print('TZ', list(cv2.threshold(bytes([0,99,100,101,255]), 100, 255, cv2.THRESH_TOZERO)[1]))",
        "TZ [0, 0, 0, 101, 255]",
    ),
    ("import cv2; print('AD', list(cv2.absdiff(bytes([0,255,7]), bytes([255,0,7]))))", "AD [255, 255, 0]"),
    ("import cv2; print('CR', list(cv2.crop(bytes(range(12)), 1, 1, 2, 2, size=(4,3))))", "CR [5, 6, 9, 10]"),
    ("import cv2; print('BL', list(cv2.blur(bytes([0,0,90,0,0]), 3, size=(5,1))))", "BL [0, 30, 30, 30, 0]"),
    ("import cv2; h=cv2.histogram(bytes([1,2,3,1,9,3]), 3, 0); print('HI', len(h), h[1], h[2])", "HI 256 2 0"),
    # Many bands: 640x480 RGB flat frame stays flat through resize + blur,
    # and the histogram counts every pixel.
    (
        "import cv2; f=bytes([93])*(640*480*3); r=cv2.resize(f,(320,200),size=(640,480)); b=cv2.blur(r,5,size=(320,200)); print('FL', len(b), min(b), max(b), cv2.histogram(f,3,2)[93])",
        "FL 192000 93 93 307200",
    ),
    # A gradient through grey + threshold: half the columns are above 127.
    (
        "import cv2; f=bytes([x & 255 for x in range(256)])*64; t=cv2.threshold(f,127)[1]; print('GT', cv2.histogram(t)[255], cv2.histogram(t)[0])",
        "GT 8192 8192",
    ),
    # Refusals.
    ("import cv2\ntry:\n cv2.resize(bytes(10),(4,4),size=(3,3))\nexcept ValueError as e:\n print('E1', e)", "E1 data is 10 bytes"),
    ("import cv2\ntry:\n cv2.blur(bytes(9),4,size=(3,3))\nexcept ValueError:\n print('E2 refused')", "E2 refused"),
    ("import cv2\ntry:\n cv2.crop(bytes(9),2,2,2,2,size=(3,3))\nexcept ValueError:\n print('E3 refused')", "E3 refused"),
    ("import cv2\ntry:\n cv2.read_pair((320,180))\nexcept OSError as e:\n print('E4', e)", "E4"),
    ("import camera; print('UC', camera.usb_cameras())", "UC []"),
    ("import cv2; c=cv2.VideoCapture('usb1'); print('V1', c.isOpened(), c.read_nowait())", "V1 False (False, None)"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    failures = []
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for code, want in CASES:
            if "\n" in code:
                code = "exec(%r)" % code
            out = con.run("python -c " + code, timeout=180)
            if want not in out:
                failures.append((want, out.strip()[-300:]))
    for want, got in failures:
        print("test-img-ops: FAIL wanted %r, got: %s" % (want, got))
    if failures:
        raise SystemExit(1)
    print("test-img-ops: PASS (%d cases)" % len(CASES))
