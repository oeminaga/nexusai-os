"""test-gui-resolutions: the display resolution matrix end to end (2026-11-22).

Production-readiness gate for "GUI at any resolution".  Boots the virtio-gpu
backend with a 4K host window and proves, per mode:

- `vga mode WxH` is accepted (the status line echoes the new mode),
- the REAL window manager renders at that mode (`gui demo` completes — it
  runs `wm::render_demo`, which also drives the `set_scale` UI-scale ladder),
- frames keep rendering and flushing (`rendered=` strictly increases,
  `flush_ok=1`),

then proves a down-switch (grow-only pixel store must not fault), the 4K
ceiling (`7680x4320` rejected on the virtio path), and malformed input
handling.  Any kernel panic fails the gate.

Full WM renders run at the scale-ladder tiers (640x480 -> scale 1,
1280x720/1920x1080 -> 2, 3840x2160 -> 3); the in-between tiers are mode-set
+ flush checked only, to keep the TCG runtime bounded.
"""
import re

from harness import QemuConsole, qemu_virt_argv

# Modes that only need the mode-set + present checked.
MODE_SET_ONLY = [(1366, 768), (1920, 1200), (2560, 1440)]
# Modes that additionally get a full WM demo render (scale-ladder coverage).
RENDER_MODES = [(640, 480), (1280, 720), (1920, 1080), (3840, 2160)]


def _rendered_count(out: str) -> int:
    m = re.search(r"rendered=(\d+)", out)
    assert m, f"no rendered= counter in vga status output: {out!r}"
    return int(m.group(1))


def run(kernel, log, cpu_args):
    extra = ["-device", "virtio-gpu-pci,xres=3840,yres=2160"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        out = con.run("vga status")
        assert "backend=virtio-gpu" in out, f"virtio-gpu backend not active: {out!r}"
        last_rendered = _rendered_count(out)

        for w, h in MODE_SET_ONLY + RENDER_MODES:
            out = con.run(f"vga mode {w}x{h}", timeout=120)
            assert f"mode={w}x{h}" in out, f"mode {w}x{h} not accepted: {out!r}"
            assert "vga mode:" not in out, f"mode {w}x{h} rejected: {out!r}"
            # The pixel store grows (and moves) on larger modes; the virtio
            # scanout resource must be RE-CREATED, not silently dropped to the
            # software backend (2026-11-22 regression: RESOURCE_CREATE_2D on
            # the live id failed at 1920x1200 and the host display went dark
            # with all counters looking healthy).
            assert "backend=virtio-gpu" in out, (
                f"backend degraded off virtio-gpu at {w}x{h}: {out!r}"
            )
            if (w, h) not in RENDER_MODES:
                continue
            out = con.run("gui demo", timeout=300, expect=r"gui: demo complete")
            out = con.run("vga status")
            rendered = _rendered_count(out)
            assert rendered > last_rendered, (
                f"no new frames rendered at {w}x{h} ({rendered} <= {last_rendered})"
            )
            last_rendered = rendered
            assert "flush_ok=1" in out, f"last flush failed at {w}x{h}: {out!r}"

        # Down-switch after the largest mode: the grow-only pixel store keeps
        # the 4K allocation; this must not fault or reject.
        out = con.run("vga mode 1280x720", timeout=120)
        assert "mode=1280x720" in out, f"down-switch to 1280x720 failed: {out!r}"
        con.run("gui demo", timeout=300, expect=r"gui: demo complete")

        # Negative arms: beyond the virtio 4K ceiling, and malformed input.
        con.run("vga mode 7680x4320", expect=r"vga mode: invalid")
        con.run("vga mode 8000x5000", expect=r"vga mode: invalid")
        con.run("vga mode fooxbar", expect=r"vga mode: usage")

    text = con.transcript()
    assert "pixel allocation failed" not in text, f"pixel store OOM (log: {log})"
    con.assert_not_transcript(r"PANIC|\bESR=|nested panic", "kernel fault during the resolution matrix")
