"""test-http3: the kernel's HTTP/3 client against quic-go through SLiRP.

HTTP/3 client (2026-11-16).  Boots the default kernel with user networking,
runs tools/h3_test_server (quic-go, an independent QUIC + HTTP/3 stack) on a
host UDP port, and drives `net http3 probe 10.0.2.2:<port> /hello` from the
console.  Asserts, in order:
  1. the default mode is off;
  2. with `server-pin strict on` and no pin, the probe is REFUSED — the TLS
     leaf pin applies over QUIC exactly as over TCP;
  3. after `server-pin add` of the server's leaf hash, the probe completes
     with HTTP 200 and the expected body length;
  4. `net http3 on` persists and `net http3` reports the attempt counters.
Skips (exit 0 with a notice) when Go is not installed.
"""
import os
import re
import shutil
import socket
import subprocess
import time

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
HELLO_BODY_LEN = len("hello from quic-go GET /hello\n")


def _free_udp_port() -> int:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _start_server(state: str):
    binary = os.path.join(state, "h3_test_server")
    if not os.path.exists(binary):
        if shutil.which("go") is None:
            return None, None, None
        subprocess.run(
            ["go", "build", "-o", binary, "."],
            cwd=os.path.join(REPO, "tools", "h3_test_server"),
            env={**os.environ, "GOFLAGS": "-mod=mod"},
            check=True,
        )
    port = _free_udp_port()
    proc = subprocess.Popen(
        [binary, "-addr", f"127.0.0.1:{port}"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    line = proc.stdout.readline()
    m = re.search(r"leaf-sha256=([0-9a-f]{64})", line)
    if not m:
        proc.kill()
        raise AssertionError(f"h3_test_server did not start: {line!r}")
    return proc, port, m.group(1)


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    proc, port, leaf = _start_server(state)
    if proc is None:
        print("test-http3: SKIP (go not installed)")
        return
    disk = os.path.join(state, "http3-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    target = f"10.0.2.2:{port}"
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired|src=qemu-fallback", timeout=180)
            con.run("net http3", expect=r"net http3: mode=off", timeout=60)

            con.run("server-pin strict on", timeout=60)
            con.run(f"net http3 probe {target} /hello",
                    expect=r"net http3 probe: FAIL", timeout=60)

            con.run(f"server-pin add 10.0.2.2 {leaf}", timeout=60)
            con.run(f"net http3 probe {target} /hello",
                    expect=rf"net http3 probe: ok status=200 bytes={HELLO_BODY_LEN} ", timeout=60)

            con.run("net http3 on", expect=r"net http3: mode=on", timeout=60)
            con.run("net http3", expect=r"net http3: mode=on attempts=2 ok=1 failures=1 ", timeout=60)
            # The later success lifted the skip the refused probe set, so the
            # status must not list the host as skipped (ends with a marker so
            # the whole status output is in the slice).
            out = con.run("echo h3-status-end", expect=r"h3-status-end", timeout=60)
            tail = con.transcript()[-4000:]
            assert not re.search(r"skip=[1-9]", tail), f"skip not cleared: {tail[-600:]!r}"
            con.run("cat /etc/http3.conf", expect=r"mode=on", timeout=60)
        print("test-http3: PASS")
    finally:
        proc.kill()
        proc.wait(timeout=10)
