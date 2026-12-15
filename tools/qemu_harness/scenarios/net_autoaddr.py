"""test-net-autoaddr: the image's baked static address comes up with no typing.

2026-11-21: board images run under a per-boot filesystem key, so
`/etc/net.conf` is gone after every reboot and a directly cabled Orange Pi
5B booted with no address.  The kernel is built with
NEXUSAI_NET_STATIC="192.168.76.60/24 gw 192.168.76.2 dns 192.168.76.3" and
boots on a blank disk (no saved config): the address must be installed at
boot from the build default, route (ping the SLiRP host), and still yield
to the operator (`net config dhcp` takes a lease).
"""
import os

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "net-autoaddr-test.img")
    with open(disk, "wb") as fh:  # blank: no /etc/net.conf
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0,net=192.168.76.0/24,host=192.168.76.2,dns=192.168.76.3,dhcpstart=192.168.76.15",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.wait_transcript(r"nexusai: build-default ipv4 addr=192\.168\.76\.60/24", timeout=60)
        con.run("net status", timeout=60)
        con.run("ping 192.168.76.2", expect=r"ping: sent=3 received=[1-3]", timeout=60)
        con.run("net config dhcp", timeout=60)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.run("net status", timeout=60)
    os.unlink(disk)
    con.assert_transcript(
        r"addr=192\.168\.76\.60/24 gw=192\.168\.76\.2 dns=192\.168\.76\.3 src=build-default",
        "baked static address not installed at boot")
    con.assert_transcript(r"addr=192\.168\.76\.15/24 .*src=dhcp",
                          "`net config dhcp` did not override the baked default")
    con.assert_not_transcript(r"net config: (failed|rejected)", "net config error")
