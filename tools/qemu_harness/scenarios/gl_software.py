"""test-gl-software: the GLES stack on the software backend, end to end (2026-11-22).

Production-readiness gate for 3D on targets WITHOUT a host GPU (every real
board runs this path).  Boots a plain (non-GL) virtio-gpu device so VirGL
cannot be negotiated, then proves:

- the 3D status reports no host offload (`guest_submit=0`,
  `hw_render=unavailable`) — the assertions below genuinely exercise the CPU
  backend, not a host GPU,
- `vga gl-demo` runs the full pipeline (GLSL compile -> indexed 3D draw with
  depth -> blended textured 2D quad -> glReadPixels) with `gl_error=0x0`,
  `accel=cpu` and the `NexusAI SoftGL` version string,
- `vga 3d-demo` (the fixed-point software cube) renders the requested frames.

A VirGL-host run would print different labels, so this gate pins the plain
virtio-gpu device on purpose; the VirGL path stays a manual `make run-virgl`
exercise (host-setup dependent, see README).
"""
from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    extra = ["-device", "virtio-gpu-pci,xres=1920,yres=1080"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        out = con.run("vga 3d-status")
        assert "guest_submit=0" in out, f"host 3D unexpectedly present: {out!r}"
        assert "hw_render=unavailable" in out, f"host 3D unexpectedly ready: {out!r}"

        out = con.run("vga 3d-probe")
        assert "vga 3d-probe guest_submit=0" in out, f"3D probe mismatch: {out!r}"

        out = con.run("vga gl-demo 30", timeout=300, expect=r"vga gl-demo frames=30")
        assert "gl_error=0x0" in out, f"GL pipeline error: {out!r}"
        assert "accel=cpu" in out, f"expected the software GL backend: {out!r}"
        assert "NexusAI SoftGL" in out, f"unexpected GL version: {out!r}"

        out = con.run("vga 3d-demo 30 30", timeout=300)
        assert "vga 3d-demo frames=30 fps=30 renderer=sw-fixed-point" in out, (
            f"software 3D demo mismatch: {out!r}"
        )

    con.assert_not_transcript(r"PANIC|\bESR=|nested panic", "kernel fault during the GL gate")
