#!/usr/bin/env python3
"""Serial-console driver for `make test-svc-cli` (SVC workstream, 2026-09-29).

Boots the kernel ELF under QEMU virt (serial on stdio, virtio-net for DHCP,
virtio-gpu for the GUI phases), waits for the CLI banner and the DHCP lease,
then runs named phases.  Step kinds:
  ("send", bytes)                write to the guest UART
  ("sleep", seconds)             keep reading output for N seconds
  ("mark",)                      later "expect" steps only see newer output
  ("expect", regex_bytes, secs)  wait until the regex matches
Exit 0 when every selected phase passes, 1 on the first failure (the last
4 KiB of the transcript is printed), 2 on bad arguments.  The full
transcript is written to --log.
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

BANNER = rb"NexusAI OS: uart cli ready"

PHASES = {
    "status": [
        ("send", b"svc status\n"),
        ("expect", rb"svc: nested=on period_ms=10", 15),
        ("expect", rb"svc: origin=main runs=[1-9]", 15),
        ("expect", rb"svc: listener_gap_max_ms=\d+", 15),
    ],
    "ssh-timeouts": [
        ("send", b"sshd timeouts\n"),
        ("expect", rb"sshd: timeouts preauth=30s idle=900s absolute=43200s", 15),
        ("mark",),
        ("send", b"sshd timeouts 1 99999 1\n"),
        ("expect", rb"sshd: timeouts preauth=5s idle=900s absolute=600s", 15),
        ("mark",),
        ("send", b"sshd timeouts 30 900 43200\n"),
        ("expect", rb"sshd: timeouts preauth=30s idle=900s absolute=43200s", 15),
    ],
    "dhcp": [
        ("send", b"svc dhcp renew\n"),
        ("expect", rb"svc: dhcp renewal forced", 10),
        ("sleep", 5),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: dhcp renew_ok=[1-9]", 15),
    ],
    "time-sync": [
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"time sync\n"),
        ("expect", rb"time: (synced|sync failed)", 120),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=client-wait runs=[1-9]", 15),
    ],
    "wm-gui": [
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"gui run\n"),
        ("expect", rb"gui: entering interactive mode", 60),
        ("sleep", 5),
        ("send", b"\x1b"),
        ("expect", rb"gui: exited interactive mode", 30),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=gui runs=[1-9]", 15),
    ],
    "ctrl-c": [
        ("send", b"write /var/spin.py while True:\\n    pass\\n\n"),
        ("sleep", 2),
        ("mark",),
        ("send", b"python run /var/spin.py\n"),
        ("sleep", 4),
        ("send", b"\x03"),
        ("expect", rb"python: interrupted \(Ctrl-C\)", 30),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
    "budget": [
        # `python -c`/`python run` drain UART RX after the script
        # (execute_with_ffi drain_rx, loop-back protection); a command typed
        # the instant the previous output appears can land before that drain.
        ("sleep", 2),
        ("send", b"svc budget next 2000\n"),
        ("expect", rb"svc: next exec budget 2000 ms", 10),
        ("mark",),
        ("send", b"python run /var/spin.py\n"),
        ("expect", rb"python: interrupted \(budget 2000 ms exceeded\)", 40),
    ],
    "input-budget": [
        ("sleep", 2),
        ("send", b"svc budget next 1500\n"),
        ("expect", rb"svc: next exec budget 1500 ms", 10),
        ("mark",),
        ("send", b"python -c \"input('waiting> ')\"\n"),
        ("expect", rb"python: interrupted \(budget 1500 ms exceeded\)", 40),
    ],
    "gui-ctrl-c": [
        ("sleep", 2),
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"gui widgets\n"),
        ("expect", rb"GUI_WIDGET_STAGE run-begin", 300),
        ("sleep", 5),
        ("send", b"\x03"),
        ("expect", rb"python: interrupted \(Ctrl-C\)", 60),
        # The console drops keys typed while the GUI session is closing.
        ("sleep", 3),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=py-hook runs=[1-9]", 60),
        ("expect", rb"svc: origin=gui runs=[1-9]", 60),
    ],
    "abort": [
        ("send", b"write /var/swallow.py while True:\\n    try:\\n        while True:\\n            pass\\n    except BaseException:\\n        pass\\n\n"),
        ("sleep", 2),
        ("send", b"svc budget next 1000\n"),
        ("expect", rb"svc: next exec budget 1000 ms", 10),
        ("mark",),
        ("send", b"python run /var/swallow.py\n"),
        ("expect", rb"python: aborted \(budget 1000 ms; interrupt was not honoured\)", 60),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
    "recursion": [
        # Let the console settle: a long line typed straight after the previous
        # command can lose its first bytes.
        ("sleep", 3),
        ("send", b"write /var/deep.py a = []\\nfor i in range(200000):\\n    a = [a]\\nprint(len(repr(a)))\\n\n"),
        ("sleep", 2),
        ("mark",),
        ("send", b"python run /var/deep.py\n"),
        ("expect", rb"maximum recursion depth exceeded", 120),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
    "sched": [("send", b"svc status\n"), ("expect", rb"svc: sched overruns=\d+ worst_ms=\d+ worst_fn=0x[0-9a-f]+", 15)],
    "net-ctrl-c": [
        # Let the console settle: a long line typed straight after the previous
        # command can lose its first bytes.
        ("sleep", 3),
        # SVC final review I2: Ctrl-C while a script sits in a network client
        # wait used to be drained by the busy-gated cli::poll and lost.
        ("sleep", 2),
        ("send", b"write /var/netspin.py import requests\\nwhile True:\\n    try:\\n        requests.get('https://10.255.255.1/', timeout=30)\\n    except Exception:\\n        pass\\n\n"),
        ("sleep", 2),
        ("mark",),
        ("send", b"python run /var/netspin.py\n"),
        # past the slow `import requests` (lexing ~6 s under TCG) so the
        # Ctrl-C lands while the script sits in an https_client wait.
        ("sleep", 25),
        ("send", b"\x03"),
        ("expect", rb"python: interrupted \(Ctrl-C\)", 60),
    ],
    "syn": [("send", b"svc selftest syn 8443\n"), ("expect", rb"svc selftest syn: PASS", 60)],
}
ORDER = ["status", "ssh-timeouts", "syn", "dhcp", "time-sync", "wm-gui", "ctrl-c", "budget", "input-budget", "gui-ctrl-c", "abort", "recursion", "sched", "net-ctrl-c"]


class Guest:
    def __init__(self, cmd, log_path):
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, bufsize=0)
        self.fd = self.proc.stdout.fileno()
        self.buf = bytearray()
        self.log = open(log_path, "wb")

    def _read(self, timeout):
        r, _, _ = select.select([self.fd], [], [], timeout)
        if r:
            chunk = os.read(self.fd, 65536)
            if chunk:
                self.buf.extend(chunk)
                self.log.write(chunk)
                self.log.flush()

    def drain(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self._read(0.2)

    def wait_for(self, pattern, timeout, start):
        rx = re.compile(pattern)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if rx.search(bytes(self.buf[start:])):
                return True
            if self.proc.poll() is not None:
                break
            self._read(0.2)
        return bool(rx.search(bytes(self.buf[start:])))

    def send(self, data):
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--elf", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--cpu", default="max")  # ENT 2026-09-29: HIPAA kernels halt without FEAT_RNG
    ap.add_argument("--phases", default="all")
    ap.add_argument("--boot-timeout", type=int, default=240)
    args = ap.parse_args()

    names = ORDER if args.phases == "all" else [p for p in args.phases.split(",") if p]
    unknown = [n for n in names if n not in PHASES]
    if unknown:
        print(f"test-svc-cli: unknown phase(s) {unknown}; known: {ORDER}")
        return 2

    cmd = ["qemu-system-aarch64", "-M", "virt", "-cpu", args.cpu, "-smp", "4",
           "-m", "512M", "-display", "none", "-monitor", "none",
           "-device", "virtio-gpu-pci",
           "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
           "-serial", "stdio", "-kernel", args.elf]
    g = Guest(cmd, args.log)
    try:
        if not g.wait_for(BANNER, args.boot_timeout, 0):
            print("test-svc-cli: FAIL boot banner not seen")
            return 1
        # Listener init and DHCP finish after the banner (see run_e2e.sh).
        g.wait_for(rb"dhcp lease acquired", 90, 0)
        g.drain(3)
        for name in names:
            start = len(g.buf)
            for step in PHASES[name]:
                kind = step[0]
                if kind == "send":
                    # The console can drop keys typed in the instant a command
                    # or session returns (slow CI runners, 2026-12-14), so
                    # every line waits a moment.  Ctrl-C is sent at once.
                    if step[1] != b"\x03":
                        g.drain(1.5)
                    g.send(step[1])
                elif kind == "sleep":
                    g.drain(step[1])
                elif kind == "mark":
                    start = len(g.buf)
                elif kind == "expect":
                    if not g.wait_for(step[1], step[2], start):
                        sys.stdout.write(bytes(g.buf[-4096:]).decode("utf-8", "replace"))
                        print(f"\ntest-svc-cli: FAIL phase {name}: missing {step[1]!r}")
                        return 1
            print(f"test-svc-cli: phase {name} PASS")
        print("test-svc-cli: PASS")
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    raise SystemExit(main())
