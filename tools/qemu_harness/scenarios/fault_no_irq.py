"""test-fault-no-irq: the watchdog is petted even when the timer IRQ never
reaches the kernel.

Board 2026-10-02: on the Orange Pi 5B no-BL31 chain the GICv3 timer
interrupt does not reach the kernel (EL3 GIC setup is TF-A's job), FAULT
petted only from that interrupt, and the board reset ~22 s after the kernel
armed the watchdog — mid model load, every boot.  Built with
`test-no-timer-irq` (the IRQ never reaches the pet hook) and `hw-watchdog`
against QEMU's i6300esb (20 s), the kernel must stay up past the timeout
while its main loop runs.
"""
import time

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-device", "i6300esb", "-action", "watchdog=reset",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.wait_transcript(r"nexusai: watchdog: i6300esb armed timeout_ms=20000", timeout=60)
        time.sleep(45)  # > the 20 s watchdog: a missed pet resets the guest
        out = con.run("fault status", expect=r"fault: watchdog=i6300esb armed=1", timeout=60)
    text = con.transcript()
    banners = text.count("NexusAI OS: uart cli ready")
    assert banners == 1, f"guest rebooted ({banners} boot banners) — the watchdog was not petted"
    assert "last-reset=cold-power-on" in out, f"unexpected reset record: {out.strip()[-300:]}"
