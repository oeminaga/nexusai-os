"""Prompt-driven QEMU serial-console harness (C-QEMUHARNESS).

CI gap plan Task 15 (2026-09-29).  Replaces the Makefile's `sleep N` + fixed
/tmp fifo + `( … &) ; qpid=$$!` recipes (testing-ci-release-07): commands are
sent only after the CLI prompt returns, every wait has a timeout that fails
with the transcript tail, QEMU is always reaped, and nothing is
macOS-specific (no BSD `dd bs=1m`, no xxd).  IEC 62304 §5.6.3/§5.7.2.
"""
from __future__ import annotations

import os
import re
import socket
import subprocess
import threading
import time
from typing import Sequence

BANNER = r"NexusAI OS: uart cli ready"
PROMPT = r" % "
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


class HarnessTimeout(AssertionError):
    pass


# `-cpu max`, not cortex-a72 (ENT, 2026-09-29): the HIPAA entropy gate halts
# boot on CPUs without FEAT_RNG, so every QEMU scenario must expose RNDR.


def qemu_virt_argv(kernel: str, *, cpu_args: Sequence[str] = ("-cpu", "max"), smp: int = 4,
                   mem: str = "512M", extra: Sequence[str] = ()) -> list[str]:
    return ["qemu-system-aarch64", "-M", "virt", *cpu_args, "-smp", str(smp), "-m", mem,
            "-display", "none", "-monitor", "none", "-serial", "stdio", *extra, "-kernel", kernel]


def free_tcp_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class QemuConsole:
    def __init__(self, argv: Sequence[str], log_path: str) -> None:
        self.argv = list(argv)
        self.log_path = log_path
        self._proc: subprocess.Popen | None = None
        self._reader: threading.Thread | None = None
        self._buf = bytearray()
        self._lock = threading.Lock()
        self._cursor = 0
        self._log = None

    @property
    def pid(self) -> int:
        assert self._proc is not None
        return self._proc.pid

    def start(self) -> "QemuConsole":
        os.makedirs(os.path.dirname(os.path.abspath(self.log_path)), exist_ok=True)
        self._log = open(self.log_path, "wb")
        self._proc = subprocess.Popen(self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.STDOUT, bufsize=0)
        self._reader = threading.Thread(target=self._pump, daemon=True)
        self._reader.start()
        return self

    def __enter__(self) -> "QemuConsole":
        return self.start()

    def __exit__(self, *exc) -> bool:
        self.close()
        return False

    def _pump(self) -> None:
        stream = self._proc.stdout
        while True:
            chunk = stream.read1(4096) if hasattr(stream, "read1") else stream.read(4096)
            if not chunk:
                break
            with self._lock:
                self._buf.extend(chunk)
            self._log.write(chunk)
            self._log.flush()

    def transcript(self) -> str:
        with self._lock:
            raw = bytes(self._buf)
        return ANSI.sub("", raw.decode("utf-8", "replace")).replace("\r", "")

    def _tail(self) -> str:
        return self.transcript()[-3000:]

    def expect(self, pattern: str, timeout: float) -> re.Match:
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        while True:
            m = rx.search(self.transcript(), self._cursor)
            if m:
                self._cursor = m.end()
                return m
            if self._proc.poll() is not None and not self._reader.is_alive():
                raise HarnessTimeout(
                    f"QEMU exited (rc={self._proc.returncode}) before /{pattern}/\n--- tail ---\n{self._tail()}")
            if time.monotonic() > deadline:
                raise HarnessTimeout(f"timed out after {timeout}s waiting for /{pattern}/\n--- tail ---\n{self._tail()}")
            time.sleep(0.05)

    def wait_transcript(self, pattern: str, timeout: float) -> None:
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        while not rx.search(self.transcript()):
            if time.monotonic() > deadline:
                raise HarnessTimeout(f"timed out after {timeout}s: /{pattern}/ never appeared\n--- tail ---\n{self._tail()}")
            time.sleep(0.1)

    def boot(self, timeout: float) -> None:
        self.expect(BANNER, timeout)
        self.expect(PROMPT, 60)

    def send_line(self, line: str) -> None:
        self._proc.stdin.write(line.encode() + b"\n")
        self._proc.stdin.flush()

    def send_raw(self, data: bytes) -> None:
        """Write bytes with no newline -- e.g. b"\\x03" for Ctrl-C."""
        self._proc.stdin.write(data)
        self._proc.stdin.flush()

    def run(self, line: str, timeout: float = 60.0, expect: str | None = None) -> str:
        self.send_line(line)
        # Anchor on the CLI's echo of this line first: the kernel can print an
        # extra prompt after async log output (boot, DHCP), and matching that
        # stale prompt left every later command one behind (2026-09-30).
        echo = re.escape(line) + r"\n"
        try:
            self.expect(echo, min(timeout, 15.0))
        except HarnessTimeout:
            # The console can drop a line typed while boot-time work or a
            # closing session still owns the input (seen on slow CI runners,
            # 2026-12-14).  A line that was never echoed was never run, so it
            # is typed once more; a second miss is the failure.
            if self._proc.poll() is not None:
                raise
            self.send_line(line)
            self.expect(echo, timeout)
        start = self._cursor
        if expect is not None:
            self.expect(expect, timeout)
        self.expect(PROMPT, timeout)
        return self.transcript()[start:self._cursor]

    def assert_transcript(self, pattern: str, message: str) -> None:
        if not re.search(pattern, self.transcript()):
            raise AssertionError(f"{message}: /{pattern}/ not found (log: {self.log_path})")

    def assert_not_transcript(self, pattern: str, message: str) -> None:
        if re.search(pattern, self.transcript()):
            raise AssertionError(f"{message}: /{pattern}/ present (log: {self.log_path})")

    def wait_exit(self, timeout: float) -> int:
        try:
            return self._proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired as e:
            raise HarnessTimeout(f"QEMU still running after {timeout}s") from e

    def close(self) -> None:
        if self._proc is None:
            return
        if self._proc.poll() is None:
            self._proc.terminate()
            try:
                self._proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self._proc.kill()
                self._proc.wait(timeout=10)
        if self._reader is not None:
            self._reader.join(timeout=5)
        if self._log is not None and not self._log.closed:
            self._log.close()
