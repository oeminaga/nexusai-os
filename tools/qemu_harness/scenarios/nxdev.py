"""nxdev host CLI against a real NexusAI OS SSH/SFTP server.

Uses a provisioned host key and StrictHostKeyChecking=yes, then exercises
Python and Wasm deployment, execution, read-back verification, download,
application exit propagation and persistent developer configuration.
"""

import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv


REPO = pathlib.Path(__file__).resolve().parents[3]
NXDEV = REPO / "tools" / "nxdev.py"


def wait_listening(con, timeout=180):
    deadline = time.monotonic() + timeout
    while True:
        out = con.run("sshd status", expect=r"listening=(yes|no)", timeout=60)
        if re.search(r"listening=yes", out):
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"sshd never started listening: {out[-500:]}")
        time.sleep(2)


def invoke(base, arguments, expected=0, contains=()):
    try:
        result = subprocess.run(
            [*base, *arguments],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=600,
        )
    except subprocess.TimeoutExpired as error:
        output = (error.stdout or b"") + (error.stderr or b"")
        raise AssertionError(
            f"nxdev {' '.join(arguments)} timed out\n{output.decode('utf-8', 'replace')}"
        ) from error
    output = result.stdout + result.stderr
    text = output.decode("utf-8", "replace")
    assert result.returncode == expected, (
        f"nxdev {' '.join(arguments)}: rc={result.returncode}, want {expected}\n{text}"
    )
    for marker in contains:
        assert marker in text, (
            f"nxdev {' '.join(arguments)}: missing {marker!r}\n{text}"
        )
    return text


def run(kernel, log, cpu_args):
    state = REPO / ".state"
    admin_key = state / "sshd_admin_ed25519"
    host_public_key = state / "sshd_host_ed25519.pub"
    wasm = REPO / "target" / "nxapps" / "hello.wasm"
    assert admin_key.is_file(), f"missing test admin key: {admin_key}"
    assert host_public_key.is_file(), f"missing test host public key: {host_public_key}"
    assert wasm.read_bytes()[:4] == b"\0asm", f"not a Wasm module: {wasm}"

    port = free_tcp_port()
    disk = state / "nxdev-test.img"
    with disk.open("wb") as stream:
        stream.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=[
            "-device",
            "virtio-gpu-pci",
            "-drive",
            f"if=none,file={disk},format=raw,id=vdisk0",
            "-device",
            "virtio-blk-pci,drive=vdisk0",
            "-device",
            "virtio-net-pci,netdev=net0",
            "-netdev",
            f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
        ],
    )
    with tempfile.TemporaryDirectory(prefix="nxdev-e2e-") as temporary:
        root = pathlib.Path(temporary)
        public_fields = host_public_key.read_text().split()
        known_hosts = root / "known_hosts"
        known_hosts.write_text(
            f"[127.0.0.1]:{port} {public_fields[0]} {public_fields[1]}\n"
        )
        base = [
            sys.executable,
            str(NXDEV),
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--user",
            "admin",
            "--identity",
            str(admin_key),
            "--known-hosts",
            str(known_hosts),
        ]
        tool = root / "probe"
        (tool / "nested").mkdir(parents=True)
        (tool / "empty").mkdir()
        (tool / "main.py").write_text("print('nxdev-python-ok')\n")
        (tool / "nested" / "helper.py").write_text("VALUE = 6\n")
        payload = root / "payload.bin"
        payload.write_bytes(bytes(range(256)) * 8)
        downloaded = root / "downloaded.bin"

        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            wait_listening(con)

            invoke(base, ["status"], contains=("sshd:", "listening=yes"))
            invoke(
                base,
                ["tool", "push", "probe", str(tool), "--run"],
                contains=("read-back verification passed", "nxdev-python-ok"),
            )
            invoke(
                base,
                ["push", str(payload), "/var/nxdev-payload.bin"],
                contains=("read-back verification passed",),
            )
            invoke(base, ["pull", "/var/nxdev-payload.bin", str(downloaded)])
            assert downloaded.read_bytes() == payload.read_bytes(), "generic push/pull changed the payload"
            invoke(
                base,
                ["app", "push", "hello", str(wasm), "--run", "--", "alpha", "beta"],
                contains=(
                    "read-back verification passed",
                    "hello from wasm args=alpha beta",
                    "app: hello exited 0",
                ),
            )
            invoke(
                base,
                ["app", "run", "hello", "--", "--exit", "7"],
                expected=7,
                contains=("app: hello exited 7",),
            )
            invoke(base, ["app", "list"], contains=("hello",))
            invoke(base, ["config", "set", "debug.nxdev", "ethernet", "ok"], contains=("stored",))
            invoke(base, ["config", "get", "debug.nxdev"], contains=("ethernet ok",))
            invoke(base, ["config", "unset", "debug.nxdev"], contains=("removed",))
