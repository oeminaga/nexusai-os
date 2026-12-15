#!/usr/bin/env python3
"""Long-run UART regression test for NexusAI OS.

Launches QEMU with the same profile as `make run` (TCG, no HVF, Unix-socket
serial chardev, virtio-gpu-pci) and exercises the UART CLI continuously for a
configurable duration (default 30 minutes).

Exit codes:
  0  all OK
  1  launch/boot failure
  2  UART became unresponsive during the run
  3  too many partial/bad responses (>5% failure rate after warm-up)

Usage:
  # Quick smoke test (5 minutes):
  python3 tests/uart_long_run_regression.py --duration 300

  # Full overnight regression:
  python3 tests/uart_long_run_regression.py --duration 7200

  # Keep QEMU alive after test (inspect state):
  python3 tests/uart_long_run_regression.py --duration 300 --no-kill
"""

import argparse
import collections
import os
import select
import socket
import subprocess
import sys
import tempfile
import time

# ---------------------------------------------------------------------------
# QEMU profile (matches make run with RUN_GL=off / TCG path)
# ---------------------------------------------------------------------------

QEMU_BIN = "qemu-system-aarch64"
KERNEL_ELF = "target/aarch64-unknown-none/debug/nexusai"
QEMU_CPU = "max"  # ENT 2026-09-29: HIPAA kernels halt without FEAT_RNG
QEMU_SMP = 4
QEMU_MEM = 2048          # MB
QEMU_XRES = 1280
QEMU_YRES = 800

# Seconds to wait for "uart cli ready" banner after boot.
BOOT_TIMEOUT = 120

# If the guest produces no output for this many seconds after a command was
# sent, the guest is declared unresponsive.
RESPONSE_TIMEOUT = 8.0

# If the guest has been completely silent (no bytes at all) for this long,
# declare an unresponsive fault even without pending commands.
SILENCE_FAULT_SECS = 60.0

# Command mix sent round-robin.
COMMANDS = [
    b"help\r\n",
    b"status\r\n",
    b"help\r\n",
    b"status\r\n",
    b"ls\r\n",
    b"help\r\n",
]

# Tokens that count as a valid response to any command above.
VALID_TOKENS = (
    b"nexusai>",
    b"help",
    b"usage",
    b"status",
    b"commands",
    b"unknown command",  # "ls" may not be implemented — still a live response
    b"not found",
)

# Number of commands sent during warm-up that are excluded from the error rate.
WARMUP_COMMANDS = 10


def log(msg: str) -> None:
    ts = time.strftime("%H:%M:%S")
    print(f"[{ts}] {msg}", flush=True)


def build_qemu_cmd(socket_path: str) -> list[str]:
    return [
        QEMU_BIN,
        "-M", "virt",
        "-cpu", QEMU_CPU,
        "-smp", str(QEMU_SMP),
        "-accel", "tcg,thread=multi",
        "-m", str(QEMU_MEM),
        "-display", "none",
        "-no-reboot",
        "-monitor", "none",
        "-device", f"virtio-gpu-pci,xres={QEMU_XRES},yres={QEMU_YRES}",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-tablet-pci",
            "-device", "virtio-mouse-pci",
        "-chardev", f"socket,id=uart0,path={socket_path},server=on,wait=off",
        "-serial", "chardev:uart0",
        "-kernel", KERNEL_ELF,
    ]


def recv_until(
    sock: socket.socket,
    deadline: float,
    idle_threshold: float = 0.15,
) -> bytes:
    """Read until *deadline* or the stream has been idle for *idle_threshold* seconds."""
    buf = b""
    last_data = time.monotonic()
    while True:
        now = time.monotonic()
        if now >= deadline:
            break
        remaining = min(deadline - now, 0.05)
        r, _, _ = select.select([sock], [], [], remaining)
        if r:
            try:
                chunk = sock.recv(4096)
            except BlockingIOError:
                chunk = b""
            if chunk:
                buf += chunk
                last_data = time.monotonic()
            else:
                break  # socket closed
        else:
            if buf and (time.monotonic() - last_data) >= idle_threshold:
                break
    return buf


def wait_for_boot(sock: socket.socket) -> tuple[bool, bool]:
    """Wait for boot banner. Returns (cli_ready, fatal_error)."""
    deadline = time.monotonic() + BOOT_TIMEOUT
    accumulated = b""
    while time.monotonic() < deadline:
        chunk = recv_until(sock, time.monotonic() + 2.0, idle_threshold=0.5)
        accumulated += chunk
        low = accumulated.lower()
        if b"uart cli ready" in low:
            return True, False
        if b"fatal" in low and (b"hardware acceleration" in low or b"display" in low):
            return False, True
    return False, False


def send_command(sock: socket.socket, cmd: bytes) -> bytes:
    """Send *cmd* and collect the response with RESPONSE_TIMEOUT."""
    sock.sendall(cmd)
    return recv_until(sock, time.monotonic() + RESPONSE_TIMEOUT)


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--duration", type=int, default=1800,
                   help="Total test duration in seconds (default: 1800 = 30 min)")
    p.add_argument("--interval", type=float, default=2.0,
                   help="Seconds between commands (default: 2.0)")
    p.add_argument("--no-kill", action="store_true",
                   help="Leave QEMU running after the test completes")
    p.add_argument("--kernel", default=KERNEL_ELF,
                   help=f"Path to kernel ELF (default: {KERNEL_ELF})")
    p.add_argument("--log-file", default=None,
                   help="Write a timestamped log to this file in addition to stdout")
    return p.parse_args()


def main() -> int:
    args = parse_args()

    if not os.path.exists(args.kernel):
        log(f"ERROR: kernel ELF not found: {args.kernel}")
        log("Run `cargo build --target aarch64-unknown-none --features agentic-os,display-virtio-gpu` first.")
        return 1

    log_fh = None
    if args.log_file:
        log_fh = open(args.log_file, "w", encoding="utf-8", buffering=1)

    def tlog(msg: str) -> None:
        log(msg)
        if log_fh:
            ts = time.strftime("%H:%M:%S")
            log_fh.write(f"[{ts}] {msg}\n")

    # Use a temp-dir socket path to avoid collisions with running make run sessions.
    with tempfile.TemporaryDirectory(prefix="nexusai-uart-regress-") as tmpdir:
        socket_path = os.path.join(tmpdir, "uart.sock")
        cmd = build_qemu_cmd(socket_path)
        # Override kernel if specified on command line.
        cmd[-1] = args.kernel

        tlog(f"Launching QEMU (TCG, {QEMU_SMP} cores, {QEMU_MEM} MB, no HVF)")
        tlog(f"Socket: {socket_path}")
        tlog(f"Test duration: {args.duration}s  interval: {args.interval}s")

        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        tlog(f"QEMU PID: {proc.pid}")

        # Wait for the socket to appear and connect.
        connect_deadline = time.monotonic() + 30.0
        sock: socket.socket | None = None
        while time.monotonic() < connect_deadline:
            if proc.poll() is not None:
                tlog("ERROR: QEMU exited before socket was ready")
                return 1
            if os.path.exists(socket_path):
                try:
                    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    s.connect(socket_path)
                    s.setblocking(False)
                    sock = s
                    break
                except OSError:
                    time.sleep(0.1)
            else:
                time.sleep(0.1)

        if sock is None:
            tlog("ERROR: timed out waiting for UART socket")
            proc.terminate(); proc.wait()
            return 1

        tlog("Socket connected — waiting for boot banner …")
        cli_ready, fatal = wait_for_boot(sock)
        if fatal:
            tlog("FAIL: guest reported FATAL error during boot (missing features?)")
            sock.close(); proc.terminate(); proc.wait()
            return 1
        if not cli_ready:
            tlog(f"FAIL: no 'uart cli ready' banner within {BOOT_TIMEOUT}s")
            sock.close(); proc.terminate(); proc.wait()
            return 1

        tlog("Boot OK — beginning UART stress loop")

        test_end = time.monotonic() + args.duration
        cmd_idx = 0
        ok = 0
        fail = 0
        consecutive_fail = 0
        last_any_rx = time.monotonic()
        response_times: collections.deque[float] = collections.deque(maxlen=50)

        REPORT_INTERVAL = 60  # seconds between periodic status lines
        last_report = time.monotonic()

        while time.monotonic() < test_end:
            if proc.poll() is not None:
                tlog("FAIL: QEMU process exited unexpectedly")
                sock.close()
                if log_fh:
                    log_fh.close()
                return 2

            cmd_bytes = COMMANDS[cmd_idx % len(COMMANDS)]
            cmd_idx += 1

            t0 = time.monotonic()
            try:
                response = send_command(sock, cmd_bytes)
            except OSError as exc:
                tlog(f"FAIL: socket error: {exc}")
                break

            elapsed = time.monotonic() - t0
            response_times.append(elapsed)

            low = response.lower()
            if any(tok in low for tok in VALID_TOKENS):
                ok += 1
                consecutive_fail = 0
                last_any_rx = time.monotonic()
            else:
                fail += 1
                consecutive_fail += 1
                tlog(
                    f"WARN: cmd#{cmd_idx} got unexpected response in {elapsed:.2f}s "
                    f"(consecutive={consecutive_fail}) raw={response[:80]!r}"
                )

            # Detect unresponsive guest: 5 consecutive failures.
            if consecutive_fail >= 5:
                tlog(f"FAIL: {consecutive_fail} consecutive failures — guest UART unresponsive")
                sock.close(); proc.terminate(); proc.wait()
                if log_fh:
                    log_fh.close()
                return 2

            # Detect prolonged silence (no bytes at all from guest).
            if (time.monotonic() - last_any_rx) > SILENCE_FAULT_SECS:
                tlog(f"FAIL: guest has been silent for >{SILENCE_FAULT_SECS}s")
                sock.close(); proc.terminate(); proc.wait()
                if log_fh:
                    log_fh.close()
                return 2

            # Periodic status report.
            now = time.monotonic()
            if (now - last_report) >= REPORT_INTERVAL:
                total = ok + fail
                post_warmup_fail = max(0, fail - WARMUP_COMMANDS)
                post_warmup_total = max(1, total - WARMUP_COMMANDS)
                err_pct = 100.0 * post_warmup_fail / post_warmup_total
                avg_rt = sum(response_times) / len(response_times) if response_times else 0
                remaining = max(0, test_end - now)
                tlog(
                    f"STATUS: cmds={total} ok={ok} fail={fail} "
                    f"err%={err_pct:.1f} avg_rt={avg_rt:.2f}s "
                    f"remaining={remaining:.0f}s"
                )
                last_report = now

            # Pace the command rate.
            elapsed_total = time.monotonic() - t0
            sleep_for = max(0.0, args.interval - elapsed_total)
            if sleep_for > 0:
                time.sleep(sleep_for)

        # ----------------------------------------------------------------
        # Final verdict
        # ----------------------------------------------------------------
        total = ok + fail
        post_warmup_fail = max(0, fail - WARMUP_COMMANDS)
        post_warmup_total = max(1, total - WARMUP_COMMANDS)
        err_pct = 100.0 * post_warmup_fail / post_warmup_total

        tlog("=" * 60)
        tlog(f"RESULTS: total={total} ok={ok} fail={fail} error_rate={err_pct:.2f}%")

        rc = 0
        if err_pct > 5.0:
            tlog(f"FAIL: error rate {err_pct:.1f}% exceeds 5% threshold")
            rc = 3
        else:
            tlog("PASS: UART remained stable throughout the run")

        sock.close()
        if not args.no_kill:
            proc.terminate()
            proc.wait()
        else:
            tlog(f"QEMU left running (PID {proc.pid}) — kill manually when done")

        if log_fh:
            log_fh.close()

        return rc


if __name__ == "__main__":
    raise SystemExit(main())
