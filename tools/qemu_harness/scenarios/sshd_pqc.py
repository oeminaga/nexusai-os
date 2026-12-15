"""Default-pq SSH negotiation and classical refusal with a real OpenSSH client.

Sunset's own `test_each_kex` completes the authenticated ML-KEM + ML-DSA
exchange. Stock OpenSSH 10.5 does not implement `ssh-mldsa-65`, so this network
scenario deliberately stops at host authentication: the hybrid KEX must be
selected and the ML-DSA-only host key must be visible. A second session forcing
classical KEX must be refused. Neither result is presented as a login test.
"""

import re
import subprocess

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

KEX_PQ = "mlkem768x25519-sha256"
KEX_CLASSICAL = "curve25519-sha256"


def host_ssh_supports(kex: str) -> bool:
    out = subprocess.run(["ssh", "-Q", "kex"], capture_output=True, text=True, check=False)
    return kex in out.stdout.split()


def ssh_negotiation(port: int, kex: str) -> tuple[int, str, str]:
    argv = [
        "ssh", "-vv", "-tt", "-p", str(port),
        "-o", f"KexAlgorithms={kex}",
        "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
        "-o", "PreferredAuthentications=publickey",
        "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
        "-o", "ConnectTimeout=90",
        "admin@127.0.0.1",
    ]
    try:
        result = subprocess.run(
            argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=180,
        )
        return result.returncode, result.stdout, result.stderr
    except subprocess.TimeoutExpired as error:
        return 255, error.stdout or "", error.stderr or ""


def wait_listening(con, timeout: float) -> None:
    import time
    deadline = time.monotonic() + timeout
    while True:
        out = con.run("sshd status", expect=r"listening=(yes|no)", timeout=60)
        if re.search(r"listening=yes", out):
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"sshd never reached listening=yes within {timeout}s: {out.strip()}")
        time.sleep(2)


def run(kernel, log, cpu_args):
    assert host_ssh_supports(KEX_PQ), (
        f"host OpenSSH client lacks {KEX_PQ}: "
        f"{subprocess.run(['ssh', '-V'], capture_output=True, text=True).stderr.strip()}"
    )
    port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        wait_listening(con, timeout=120)
        con.run("sshd status", expect=r"key-required=yes", timeout=60)
        pq = ssh_negotiation(port, KEX_PQ)
        classical = ssh_negotiation(port, KEX_CLASSICAL)
        con.run("sshd stop", expect=r"sshd: stopped", timeout=60)

    rc, out, err = pq
    negotiated = re.search(r"kex: algorithm: ([\w@.-]+)", err)
    assert negotiated and negotiated.group(1) == KEX_PQ, (
        f"hybrid KEX not negotiated (rc={rc}): {err[-1200:]}"
    )
    assert "ssh-mldsa-65" in err, f"ML-DSA host algorithm not offered: {err[-1200:]}"
    assert rc != 0 and "NexusAI-OS" not in out, "unexpected login without an ML-DSA client"

    rc, out, err = classical
    negotiated = re.search(r"kex: algorithm: ([\w@.-]+)", err)
    assert rc != 0 and "NexusAI-OS" not in out, "classical KEX authenticated in the default image"
    assert not negotiated or negotiated.group(1) != KEX_CLASSICAL, (
        f"classical KEX negotiated in the default image: {err[-1200:]}"
    )
    con.assert_not_transcript(r"PANIC|\bESR=|nested panic", "kernel fault during SSH negotiation")
