#!/usr/bin/env python3

from __future__ import annotations

import argparse
import errno
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path


CONNECT_TIMEOUT_SECONDS = 10.0
READ_TIMEOUT_SECONDS = float(os.environ.get("TEST_AGENT_COMMAND_SURFACE_READ_TIMEOUT", "600.0"))
SELECT_TIMEOUT_SECONDS = 0.05
READ_SIZE = 4096
# The console prompt is colourised: the bytes are "root" + SGR resets + "@"
# + host + " % ".  A literal "root@" never matches on macOS (the unix-socket
# path); mirror the expect harness's tolerant `root.* % ` shape.
PROMPT_PATTERN = r"root[^\r\n]* % "
RUN_CLI_RE = re.compile(
    r'^run_cli_command "((?:[^"\\]|\\.)*)" (""|\{.*\}) "((?:[^"\\]|\\.)*)" "((?:[^"\\]|\\.)*)"$'
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Drive the agent command-surface harness over a Unix serial socket on macOS.",
    )
    parser.add_argument("--repo-root", required=True)
    parser.add_argument("--expect-script", required=True)
    parser.add_argument("--qemu-cpu", required=True)
    parser.add_argument("--qemu-accel", required=True)
    parser.add_argument("--qemu-smp", required=True)
    parser.add_argument("--qemu-mem-mb", required=True)
    return parser.parse_args()


def unescape_tcl_double_quoted(value: str) -> str:
    out: list[str] = []
    idx = 0
    while idx < len(value):
        ch = value[idx]
        if ch == "\\" and idx + 1 < len(value):
            nxt = value[idx + 1]
            if nxt in {'\\', '"'}:
                out.append(nxt)
                idx += 2
                continue
        out.append(ch)
        idx += 1
    return "".join(out)


def parse_command_matrix(expect_script: Path) -> list[tuple[str, str | None, str, str]]:
    commands: list[tuple[str, str | None, str, str]] = []
    for raw_line in expect_script.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        match = RUN_CLI_RE.match(line)
        if not match:
            continue
        command = unescape_tcl_double_quoted(match.group(1))
        pattern_token = match.group(2)
        response_pattern = None if pattern_token == '""' else pattern_token[1:-1]
        timeout_message = unescape_tcl_double_quoted(match.group(3))
        eof_message = unescape_tcl_double_quoted(match.group(4))
        commands.append((command, response_pattern, timeout_message, eof_message))
    return commands


def connect_unix_socket(socket_path: Path) -> socket.socket:
    deadline = time.monotonic() + CONNECT_TIMEOUT_SECONDS
    last_error: OSError | None = None
    while time.monotonic() < deadline:
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            client.connect(str(socket_path))
            client.setblocking(False)
            return client
        except OSError as exc:
            client.close()
            last_error = exc
            if exc.errno not in {errno.ENOENT, errno.ECONNREFUSED, errno.ENOTSOCK}:
                raise
            time.sleep(SELECT_TIMEOUT_SECONDS)
    detail = f": {last_error.strerror}" if last_error and last_error.strerror else ""
    raise TimeoutError(f"timed out connecting to {socket_path}{detail}")


def wait_for_pattern(
    client: socket.socket,
    proc: subprocess.Popen[bytes],
    transcript,
    buffer: str,
    start_idx: int,
    pattern: str,
    timeout_message: str,
    eof_message: str,
) -> tuple[str, int]:
    regex = re.compile(pattern, re.DOTALL)
    deadline = time.monotonic() + READ_TIMEOUT_SECONDS

    while time.monotonic() < deadline:
        match = regex.search(buffer, pos=start_idx)
        if match:
            return buffer, match.end()

        if proc.poll() is not None:
            try:
                trailing = client.recv(READ_SIZE)
            except BlockingIOError:
                trailing = b""
            if trailing:
                transcript.write(trailing)
                transcript.flush()
                buffer += trailing.decode("latin-1", errors="replace")
                continue
            raise EOFError(eof_message)

        ready_r, _, _ = select.select([client], [], [], SELECT_TIMEOUT_SECONDS)
        if client not in ready_r:
            continue
        try:
            chunk = client.recv(READ_SIZE)
        except BlockingIOError:
            continue
        if not chunk:
            raise EOFError(eof_message)
        transcript.write(chunk)
        transcript.flush()
        buffer += chunk.decode("latin-1", errors="replace")

    raise TimeoutError(timeout_message)
def terminate_process(proc: subprocess.Popen[bytes]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            pass


def main() -> int:
    args = parse_args()
    repo_root = Path(args.repo_root)
    tests_dir = repo_root / ".state" / "tests"
    tests_dir.mkdir(parents=True, exist_ok=True)

    guest_image = repo_root / ".state" / "llm-preloaded-encrypted.img"
    kernel_image = repo_root / ".state" / "llm-target-enc" / "aarch64-unknown-none" / "debug" / "nexusai"
    expect_script = Path(args.expect_script)

    run_id = os.getpid()
    guest_image_copy = tests_dir / f"test-agent-command-surface-{run_id}.img"
    serial_socket = tests_dir / f"test-agent-command-surface-{run_id}.sock"
    transcript_log = tests_dir / f"test-agent-command-surface-{run_id}.socket.log"

    if guest_image_copy.exists():
        guest_image_copy.unlink()
    if serial_socket.exists():
        serial_socket.unlink()
    shutil.copyfile(guest_image, guest_image_copy)

    command_matrix = parse_command_matrix(expect_script)
    if not command_matrix:
        print("test-agent-command-surface: failed to parse command matrix")
        return 1

    qemu_cmd = [
        "qemu-system-aarch64",
        "-M",
        "virt",
        "-cpu",
        args.qemu_cpu,
        "-accel",
        args.qemu_accel,
        "-smp",
        args.qemu_smp,
        "-m",
        args.qemu_mem_mb,
        "-display",
        "none",
        "-monitor",
        "none",
        "-drive",
        f"if=none,file={guest_image_copy},format=raw,id=vdisk0",
        "-device",
        "virtio-blk-pci,drive=vdisk0",
        "-device",
        "virtio-gpu-pci,xres=1280,yres=800",
        "-device",
        "virtio-net-pci,netdev=net0",
        "-netdev",
        "user,id=net0",
        "-serial",
        f"unix:{serial_socket},server=on,wait=on",
        "-kernel",
        str(kernel_image),
    ]

    proc: subprocess.Popen[bytes] | None = None
    client: socket.socket | None = None
    try:
        with transcript_log.open("wb") as transcript:
            transcript.write(("spawn " + " ".join(qemu_cmd) + "\n").encode("utf-8"))
            transcript.flush()
            proc = subprocess.Popen(qemu_cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            client = connect_unix_socket(serial_socket)

            buffer = ""
            cursor = 0
            buffer, cursor = wait_for_pattern(
                client,
                proc,
                transcript,
                buffer,
                cursor,
                PROMPT_PATTERN,
                "test-agent-command-surface: missing NexusAI prompt",
                "test-agent-command-surface: QEMU exited before prompt",
            )

            for command, response_pattern, timeout_message, eof_message in command_matrix:
                client.sendall(command.encode("utf-8") + b"\r")
                if response_pattern is not None:
                    buffer, cursor = wait_for_pattern(
                        client,
                        proc,
                        transcript,
                        buffer,
                        cursor,
                        response_pattern,
                        timeout_message,
                        eof_message,
                    )
                buffer, cursor = wait_for_pattern(
                    client,
                    proc,
                    transcript,
                    buffer,
                    cursor,
                    PROMPT_PATTERN,
                    timeout_message,
                    eof_message,
                )

            client.sendall(b"shutdown\r")
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                if proc.poll() is not None:
                    break
                ready_r, _, _ = select.select([client], [], [], SELECT_TIMEOUT_SECONDS)
                if client in ready_r:
                    try:
                        chunk = client.recv(READ_SIZE)
                    except BlockingIOError:
                        chunk = b""
                    if not chunk:
                        break
                    transcript.write(chunk)
                    transcript.flush()
            terminate_process(proc)

        print(f"test-agent-command-surface: PASS ({transcript_log})")
        return 0
    except TimeoutError as exc:
        print(f"{exc} ({transcript_log})")
        return 1
    except EOFError as exc:
        print(f"{exc} ({transcript_log})")
        return 1
    finally:
        if client is not None:
            client.close()
        if proc is not None:
            terminate_process(proc)
        try:
            serial_socket.unlink()
        except FileNotFoundError:
            pass
        try:
            guest_image_copy.unlink()
        except FileNotFoundError:
            pass


if __name__ == "__main__":
    sys.exit(main())
