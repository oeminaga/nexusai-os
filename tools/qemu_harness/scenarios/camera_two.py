"""test-camera-two: the two-USB-camera console verbs with no camera (2026-12-08).

QEMU has no USB camera, so this pins only the empty side: `camera list` names
both places and says `none`, `camera use 1` and `camera both` refuse cleanly
and the prompt returns, and `camera use auto` on no camera says so.  Two live
cameras are a board check (Orange Pi 5B: one on the USB-C / blue port, one on
a black port).
"""
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        l_out = con.run("camera list", timeout=60)
        u_out = con.run("camera use 1", timeout=60)
        b_out = con.run("camera both", timeout=60)
        a_out = con.run("camera use auto", timeout=60)
        x_out = con.run("camera use 7", timeout=60)
        l2_out = con.run("camera list", timeout=60)

    assert re.search(r"camera 0 \(usb-c / blue port\): none", l_out), f"camera list: {l_out.strip()[-300:]}"
    assert re.search(r"camera 1 \(black port, high speed\): none", l_out), f"camera list: {l_out.strip()[-300:]}"
    assert re.search(r"camera use: no camera there", u_out), f"camera use 1: {u_out.strip()[-300:]}"
    assert re.search(r"camera both: needs two cameras", b_out), f"camera both: {b_out.strip()[-300:]}"
    assert re.search(r"camera use: no USB camera", a_out), f"camera use auto: {a_out.strip()[-300:]}"
    assert re.search(r"camera use: usage", x_out), f"camera use 7: {x_out.strip()[-300:]}"
    assert re.search(r"camera 0 .*none", l2_out), f"prompt did not return: {l2_out.strip()[-300:]}"
