"""test-net-routing: the stack routes by the DHCP lease, not SLiRP literals.

NET workstream (gap review 2026-09-29 networking-01/03/13); ported to the
harness 2026-10-01 (CI final review I1) because the Makefile recipe used
BSD-only `dd bs=1m` and xxd, fixed /tmp fifos and sleeps, so it could not
run on the Ubuntu CI runners.  Same commands and assertions as the recipe:
SLiRP is moved to 192.168.76.0/24 (host .2, DNS .3, first lease .15), so
any surviving 10.0.2.2 hard-code fails.  Covers DHCP option 1/3/6 install,
RFC 5227 probe, gateway ARP pin, on-link ping, unicast DHCP renew, on-link
TCP (ota fetch to the SLiRP host), static config without a gateway (no
route) and with one, and the switch back to DHCP.
"""
import functools
import http.server
import os
import re
import threading
import time

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass


def _wait_count(con, pattern: str, n: int, timeout: float) -> None:
    rx = re.compile(pattern)
    deadline = time.monotonic() + timeout
    while len(rx.findall(con.transcript())) < n:
        if time.monotonic() > deadline:
            raise AssertionError(f"/{pattern}/ seen {len(rx.findall(con.transcript()))}x, wanted {n} within {timeout}s")
        time.sleep(0.2)


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "net-routing-test.img")
    # 128 MiB (PQC-4a, 2026-10-11): since gap review N1 (2026-10-10) EFS2 mounts
    # past the 72 MiB OTA window only when the disk fits both; on 64 MiB the
    # doorbell refuses `ota fetch` ("overlaps the mounted filesystem").
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    handler = functools.partial(_QuietHandler, directory=os.path.join(REPO, "tests", "fixtures", "ota"))
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0,net=192.168.76.0/24,host=192.168.76.2,dns=192.168.76.3,dhcpstart=192.168.76.15",
    ])
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run("net status", timeout=60)
            con.run("net arp", timeout=60)
            con.run("ping 192.168.76.2", timeout=60)
            _wait_count(con, r"ping: reply seq=1", 1, 30)
            con.run("net dhcp renew", timeout=60)
            con.wait_transcript(r"net dhcp: renewed", timeout=60)
            con.run(f"ota fetch 192.168.76.2 {port} /artifact_ed25519.nxota /fixture_image.bin",
                    expect=r"ota: candidate staged slot=B version=7", timeout=300)
            con.run("net config static 192.168.76.50/24 dns 192.168.76.3", timeout=60)
            con.run("ping 8.8.8.8", timeout=60)
            con.wait_transcript(r"ping: no route to host", timeout=30)
            con.run("net config static 192.168.76.50/24 gw 192.168.76.2 dns 192.168.76.3", timeout=60)
            con.run("net status", timeout=60)
            con.run("ping 192.168.76.2", timeout=60)
            _wait_count(con, r"ping: reply seq=1", 2, 30)
            con.run("net config dhcp", timeout=60)
            _wait_count(con, r"nexusai: dhcp lease acquired", 2, 120)
            con.run("net status", timeout=60)
    finally:
        httpd.shutdown()
    for pattern, message in [
        (r"nexusai: arp probe 192\.168\.76\.15: no conflict", "RFC 5227 probe line missing"),
        (r"nexusai: dhcp ip=192\.168\.76\.15 mask=255\.255\.255\.0 gw=192\.168\.76\.2 dns=192\.168\.76\.3",
         "DHCP options 1/3/6 not installed"),
        (r"net ipv4: addr=192\.168\.76\.15/24 gw=192\.168\.76\.2 dns=192\.168\.76\.3 src=dhcp", "net status ipv4 line wrong"),
        (r"net arp: 192\.168\.76\.2 52:55:c0:a8:4c:02 reachable pinned", "gateway not pinned/resolved"),
        (r"net dhcp: renewed", "unicast DHCP renew failed"),
        (r"ota: candidate staged slot=B version=7", "on-link TCP (ota fetch) failed"),
        (r"ping: no route to host", "no-gateway static config still routed off-link"),
        (r"net ipv4: addr=192\.168\.76\.50/24 gw=192\.168\.76\.2 dns=192\.168\.76\.3 src=static", "static config not applied"),
    ]:
        con.assert_transcript(pattern, message)
    for pattern, message in [
        (r"net config: (failed|rejected)", "net config error"),
        (r"(gw|dns|addr|ip)=10\.0\.2\.", "SLiRP 10.0.2.x leaked into the config"),
    ]:
        con.assert_not_transcript(pattern, message)
