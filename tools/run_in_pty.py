#!/usr/bin/env python3

import argparse
import collections
import errno
import fcntl
import os
import pty
import select
import subprocess
import sys
import termios
import tty


READ_SIZE = 4096
SELECT_TIMEOUT_SECONDS = 0.05
DEBUG_LOG_PATH = os.environ.get("RUN_IN_PTY_DEBUG_LOG")
SUPPRESS_OUTPUT_SUBSTRINGS = (
    b"virtio_input_handle_event: unmapped button",
)


def debug_log(message: str) -> None:
    if not DEBUG_LOG_PATH:
        return
    with open(DEBUG_LOG_PATH, "a", encoding="utf-8") as handle:
        handle.write(f"{message}\n")


def open_console_input() -> tuple[int | None, bool, bool]:
    stdin_fd = None
    if not sys.stdin.closed:
        try:
            stdin_fd = sys.stdin.fileno()
        except (OSError, ValueError):
            stdin_fd = None

    if stdin_fd is not None and os.isatty(stdin_fd):
        debug_log(f"input-source=stdin fd={stdin_fd}")
        return stdin_fd, True, False

    try:
        tty_fd = os.open("/dev/tty", os.O_RDWR)
    except OSError:
        return stdin_fd, False, False

    debug_log(f"input-source=/dev/tty fd={tty_fd}")
    return tty_fd, True, True


def parse_args() -> list[str]:
    parser = argparse.ArgumentParser(
        description="Run a command attached to a PTY and bridge it to the local terminal.",
    )
    parser.add_argument("command", nargs=argparse.REMAINDER, help="Command to run after --")
    args = parser.parse_args()

    command = list(args.command)
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        parser.error("missing command after --")
    return command


def read_pty(master_fd: int) -> bytes:
    try:
        return os.read(master_fd, READ_SIZE)
    except BlockingIOError:
        return b""
    except OSError as exc:
        if exc.errno == errno.EIO:
            return b""
        raise


def filtered_child_output(data: bytes) -> list[bytes]:
    if not any(marker in data for marker in SUPPRESS_OUTPUT_SUBSTRINGS):
        return [data]
    return [
        line
        for line in data.splitlines(keepends=True)
        if not any(marker in line for marker in SUPPRESS_OUTPUT_SUBSTRINGS)
    ]


def main() -> int:
    command = parse_args()
    input_fd, interactive, close_input_fd = open_console_input()
    stdout_fd = sys.stdout.fileno()
    out_fd = os.dup(stdout_fd)
    saved_termios = None

    master_fd, slave_fd = pty.openpty()
    # Disable PTY line discipline so bytes pass through unmodified.
    # Without this the kernel maps CR->NL and NL->CR-NL, which corrupts serial
    # data and interacts badly with the bridge's own CR normalisation.
    tty.setraw(slave_fd)
    proc = subprocess.Popen(command, stdin=slave_fd, stdout=slave_fd, stderr=slave_fd, close_fds=True)
    os.close(slave_fd)
    # Set master non-blocking so writes to it never stall the select loop.
    fcntl.fcntl(master_fd, fcntl.F_SETFL,
                fcntl.fcntl(master_fd, fcntl.F_GETFL) | os.O_NONBLOCK)
    debug_log(f"child-pid={proc.pid}")

    if interactive and input_fd is not None:
        saved_termios = termios.tcgetattr(input_fd)
        tty.setraw(input_fd)
        debug_log(f"input-mode=raw fd={input_fd}")

    # Pending bytes to write to master (bridge stdin).
    _in_buf: collections.deque[bytes] = collections.deque()
    _out_buf: collections.deque[bytes] = collections.deque()
    fcntl.fcntl(out_fd, fcntl.F_SETFL,
                fcntl.fcntl(out_fd, fcntl.F_GETFL) | os.O_NONBLOCK)

    def _enqueue_out(data: bytes) -> None:
        if data:
            _out_buf.append(data)

    def _flush_out() -> None:
        while _out_buf:
            chunk = _out_buf.popleft()
            try:
                n = os.write(out_fd, chunk)
                if n < len(chunk):
                    _out_buf.appendleft(chunk[n:])
                    break
            except (BlockingIOError, InterruptedError):
                _out_buf.appendleft(chunk)
                break

    try:
        stdin_open = input_fd is not None
        while True:
            proc_exited = proc.poll() is not None
            read_set: list[int] = [master_fd]
            if stdin_open and input_fd is not None:
                read_set.append(input_fd)

            write_set: list[int] = []
            if _in_buf:
                write_set.append(master_fd)
            if _out_buf:
                write_set.append(out_fd)
            ready_r, ready_w, _ = select.select(read_set, write_set, [], SELECT_TIMEOUT_SECONDS)

            if master_fd in ready_r:
                chunk = read_pty(master_fd)
                if chunk:
                    debug_log(f"child-output-bytes={len(chunk)} data={chunk[:32]!r}")
                    for filtered in filtered_child_output(chunk):
                        _enqueue_out(filtered)
                elif proc_exited:
                    break

            if stdin_open and input_fd is not None and input_fd in ready_r:
                data = os.read(input_fd, READ_SIZE)
                if not data:
                    stdin_open = False
                    debug_log("input-eof=1")
                else:
                    debug_log(f"input-bytes={len(data)} data={data[:32]!r}")
                    _in_buf.append(data)

            # Drain input buffer to master (bridge stdin).
            if master_fd in ready_w and _in_buf:
                chunk = _in_buf.popleft()
                try:
                    n = os.write(master_fd, chunk)
                    debug_log(f"forwarded-bytes={n} data={chunk[:32]!r}")
                    if n < len(chunk):
                        _in_buf.appendleft(chunk[n:])
                except BlockingIOError:
                    _in_buf.appendleft(chunk)

            if out_fd in ready_w and _out_buf:
                _flush_out()

            # Keep output moving even if select() does not report writable
            # readiness for the PTY/stdout fd on some host configurations.
            if _out_buf:
                _flush_out()

            if proc_exited and not ready_r:
                trailing = read_pty(master_fd)
                if trailing:
                    for filtered in filtered_child_output(trailing):
                        _enqueue_out(filtered)
                while _out_buf:
                    _, ready_final_w, _ = select.select([], [out_fd], [], SELECT_TIMEOUT_SECONDS)
                    if out_fd not in ready_final_w:
                        break
                    _flush_out()
                break

        return proc.wait()
    finally:
        if interactive and input_fd is not None and saved_termios is not None:
            termios.tcsetattr(input_fd, termios.TCSADRAIN, saved_termios)
        if close_input_fd and input_fd is not None:
            os.close(input_fd)
        os.close(master_fd)
        os.close(out_fd)


if __name__ == "__main__":
    raise SystemExit(main())
