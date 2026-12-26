"""test-vendor-image: the example vendor file, booted (2026-12-21).

The kernel is built with the environment `tools/vendor_image.py` makes for
examples/vendor-image (branding file, apps folder, startup app).  The board
image itself cannot run here; this covers what the vendor file changes in the
kernel: the name, the embedded app, and the app opening by itself.
"""
from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.wait_transcript(r"startup: running app acme-welcome in 5 s", 120)
        con.send_raw(b"x")
        con.wait_transcript(r"startup: cancelled by a key", 60)
        text = con.transcript()
        assert "Acme Station" in text, "the vendor's name is not in the boot output"
        assert "DigiCyst" not in text, "the project's device name is still in the boot output"
        out = con.run("app list", timeout=60)
        assert "acme-welcome" in out, out[-400:]
        out = con.run("startup status", timeout=60)
        assert "app run acme-welcome" in out, out[-300:]
        assert "after a crash" in out, f"the app's profile does not count: {out[-300:]}"
        out = con.run("app profile acme-welcome", timeout=60)
        assert "on-crash restart" in out and "on-exit stop" in out, out[-300:]
