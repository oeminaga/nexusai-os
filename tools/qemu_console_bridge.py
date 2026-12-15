#!/usr/bin/env python3

import argparse
import collections
import errno
import fcntl
import os
import select
import signal
import socket
import subprocess
import sys
import termios
import time
import tty


CONNECT_TIMEOUT_SECONDS = 10.0
SELECT_TIMEOUT_SECONDS = 0.05
READ_SIZE = 4096
QEMU_STDERR_SUPPRESS_SUBSTRINGS = (
    b"virtio_input_handle_event: unmapped button",
)
# After sending input, warn if the guest produces no output within this many seconds.
LIVENESS_WARN_SECS = float(os.environ.get("QEMU_CONSOLE_BRIDGE_LIVENESS_WARN_SECS", "5.0"))
# Log a heartbeat when the guest has been silent for this long (regardless of input).
HEARTBEAT_LOG_SECS = float(os.environ.get("QEMU_CONSOLE_BRIDGE_HEARTBEAT_SECS", "30.0"))


def debug_log(message: str) -> None:
    path = os.environ.get("QEMU_CONSOLE_BRIDGE_DEBUG_LOG")
    if not path:
        return
    try:
        with open(path, "a", encoding="utf-8") as debug_file:
            debug_file.write(message)
            debug_file.write("\n")
    except OSError:
        pass


def forward_qemu_stderr_line(line: bytes) -> None:
    if any(marker in line for marker in QEMU_STDERR_SUPPRESS_SUBSTRINGS):
        return
    try:
        os.write(sys.stderr.fileno(), line)
    except OSError:
        pass


def drain_qemu_stderr(proc: subprocess.Popen[bytes]) -> None:
    if proc.stderr is None:
        return
    try:
        data = proc.stderr.read()
    except OSError:
        return
    if not data:
        return
    for line in data.splitlines(keepends=True):
        forward_qemu_stderr_line(line)


def open_dev_tty() -> tuple[int | None, bool, bool]:
    try:
        tty_fd = os.open("/dev/tty", os.O_RDONLY)
    except OSError as exc:
        debug_log(f"input-source=/dev/tty-unavailable errno={exc.errno}")
        return None, False, False

    debug_log(f"input-source=/dev/tty fd={tty_fd}")
    return tty_fd, True, True


def open_console_input() -> tuple[int | None, bool, bool]:
    input_preference = os.environ.get("QEMU_CONSOLE_BRIDGE_INPUT", "").strip().lower()
    if input_preference in {"tty", "/dev/tty", "devtty"}:
        tty_fd, interactive, close_tty = open_dev_tty()
        if interactive:
            return tty_fd, interactive, close_tty

    stdin_fd = None
    if not sys.stdin.closed:
        try:
            stdin_fd = sys.stdin.fileno()
        except (OSError, ValueError):
            stdin_fd = None

    if stdin_fd is not None and os.isatty(stdin_fd):
        debug_log(f"input-source=stdin fd={stdin_fd}")
        return stdin_fd, True, False

    tty_fd, interactive, close_tty = open_dev_tty()
    if not interactive:
        debug_log("input-source=none")
        return stdin_fd, False, False

    return tty_fd, interactive, close_tty


def parse_args() -> tuple[str, list[str], bool]:
    parser = argparse.ArgumentParser(
        description="Run QEMU with a socket-backed serial console bridged to the local terminal.",
    )
    parser.add_argument("--socket", help="Unix socket path used for the guest UART")
    parser.add_argument("--console-only", metavar="SOCKET",
                        help="Connect to an already-running QEMU console socket (no QEMU process is started)")
    parser.add_argument("qemu_cmd", nargs=argparse.REMAINDER, help="QEMU command to launch after --")
    args = parser.parse_args()

    if args.console_only:
        return args.console_only, [], True

    if not args.socket:
        parser.error("--socket is required when launching QEMU")

    qemu_cmd = list(args.qemu_cmd)
    if qemu_cmd and qemu_cmd[0] == "--":
        qemu_cmd = qemu_cmd[1:]
    if not qemu_cmd:
        parser.error("missing QEMU command after --")
    return args.socket, qemu_cmd, False


def wait_for_console_socket(socket_path: str, proc: subprocess.Popen[bytes]) -> socket.socket:
    deadline = time.monotonic() + CONNECT_TIMEOUT_SECONDS
    last_error: OSError | None = None
    detail = ""

    while time.monotonic() < deadline:
        if proc.poll() is not None and not os.path.exists(socket_path):
            raise RuntimeError("QEMU exited before the UART console socket became available")

        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            client.connect(socket_path)
            client.setblocking(False)
            debug_log(f"console-socket=connected path={socket_path}")
            return client
        except OSError as exc:
            client.close()
            last_error = exc
            if exc.errno not in {errno.ENOENT, errno.ECONNREFUSED, errno.ENOTSOCK}:
                raise
            time.sleep(SELECT_TIMEOUT_SECONDS)

    # If QEMU is still alive but the UART socket never appeared, terminate it to
    # avoid leaving an orphan process that keeps future runs in a bad state.
    detail = f": {last_error.strerror}" if last_error and last_error.strerror else ""
    if proc.poll() is None:
        exit_code = terminate_process(proc)
        raise TimeoutError(
            f"timed out waiting for UART console socket {socket_path}{detail}; "
            f"terminated QEMU (exit {exit_code})"
        )

    raise TimeoutError(f"timed out waiting for UART console socket {socket_path}{detail}")


def terminate_process(proc: subprocess.Popen[bytes]) -> int:
    if proc.poll() is not None:
        return proc.returncode if proc.returncode is not None else 0

    proc.terminate()
    try:
        return proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        try:
            return proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            # Some host-side QEMU failures can leave the process in an
            # uninterruptible state; do not block the bridge forever.
            return 124


def bridge_console(proc: subprocess.Popen[bytes], console: socket.socket) -> int:
    input_fd, interactive, close_input_fd = open_console_input()
    stdout_fd = sys.stdout.fileno()
    out_fd = os.dup(stdout_fd)
    saved_termios = None

    if interactive and input_fd is not None:
        saved_termios = termios.tcgetattr(input_fd)
        tty.setraw(input_fd)
        debug_log(f"input-mode=raw fd={input_fd}")

    qemu_stderr_fd = proc.stderr.fileno() if proc.stderr is not None else None
    qemu_stderr_open = qemu_stderr_fd is not None
    qemu_stderr_buf = bytearray()
    if qemu_stderr_fd is not None:
        fcntl.fcntl(
            qemu_stderr_fd,
            fcntl.F_SETFL,
            fcntl.fcntl(qemu_stderr_fd, fcntl.F_GETFL) | os.O_NONBLOCK,
        )

    def _forward_qemu_stderr(data: bytes) -> None:
        if not data:
            return
        qemu_stderr_buf.extend(data)
        while True:
            newline_idx = qemu_stderr_buf.find(b"\n")
            if newline_idx < 0:
                break
            line = bytes(qemu_stderr_buf[: newline_idx + 1])
            del qemu_stderr_buf[: newline_idx + 1]
            forward_qemu_stderr_line(line)

    def _flush_qemu_stderr_tail() -> None:
        if qemu_stderr_buf:
            forward_qemu_stderr_line(bytes(qemu_stderr_buf))
            qemu_stderr_buf.clear()

    _last_guest_rx = time.monotonic()
    _last_input_sent = 0.0
    _last_heartbeat_log = time.monotonic()
    _tx_buf: collections.deque[bytes] = collections.deque()
    _out_buf: collections.deque[bytes] = collections.deque()
    fcntl.fcntl(out_fd, fcntl.F_SETFL, fcntl.fcntl(out_fd, fcntl.F_GETFL) | os.O_NONBLOCK)
    debug_log(
        f"heartbeat-config: liveness_warn_secs={LIVENESS_WARN_SECS:.1f} "
        f"heartbeat_log_secs={HEARTBEAT_LOG_SECS:.1f}"
    )

    def _write_out(data: bytes) -> None:
        nonlocal _last_guest_rx
        if data:
            _out_buf.append(data)
            _last_guest_rx = time.monotonic()

    def _flush_out() -> None:
        while _out_buf:
            chunk = _out_buf.popleft()
            try:
                written = os.write(out_fd, chunk)
                if written < len(chunk):
                    _out_buf.appendleft(chunk[written:])
                    break
            except (BlockingIOError, InterruptedError):
                _out_buf.appendleft(chunk)
                break

    def _flush_tx() -> None:
        nonlocal _last_input_sent, stdin_open
        while _tx_buf:
            chunk = _tx_buf.popleft()
            try:
                sent = console.send(chunk)
                if sent > 0:
                    _last_input_sent = time.monotonic()
                    debug_log(f"forwarded-bytes={sent} data={chunk[:32]!r}")
                if sent < len(chunk):
                    _tx_buf.appendleft(chunk[sent:])
                    break
            except (BlockingIOError, InterruptedError):
                _tx_buf.appendleft(chunk)
                break
            except BrokenPipeError:
                stdin_open = False
                _tx_buf.clear()
                debug_log("forward-error=broken-pipe")
                break

    try:
        stdin_open = input_fd is not None
        while True:
            proc_exited = proc.poll() is not None
            read_set: list[int | socket.socket] = [console]
            if stdin_open and input_fd is not None:
                read_set.append(input_fd)
            if qemu_stderr_open and qemu_stderr_fd is not None:
                read_set.append(qemu_stderr_fd)

            write_set: list[int | socket.socket] = []
            if _tx_buf:
                write_set.append(console)
            if _out_buf:
                write_set.append(out_fd)
            ready_r, ready_w, _ = select.select(read_set, write_set, [], SELECT_TIMEOUT_SECONDS)

            if console in ready_r:
                try:
                    chunk = console.recv(READ_SIZE)
                except BlockingIOError:
                    chunk = b""
                if chunk:
                    debug_log(f"output-bytes={len(chunk)} data={chunk[:32]!r}")
                    _write_out(chunk)
                elif proc_exited:
                    break

            if stdin_open and input_fd is not None and input_fd in ready_r:
                debug_log("input-ready=1")
                data = os.read(input_fd, READ_SIZE)
                if not data:
                    stdin_open = False
                    debug_log("input-eof=1")
                    try:
                        console.shutdown(socket.SHUT_WR)
                    except OSError:
                        pass
                else:
                    debug_log(f"input-bytes={len(data)} data={data[:32]!r}")
                    if data == b"\x03":
                        debug_log("input-ctrl-c=1")
                        return terminate_process(proc)
                    data = data.replace(b"\r\n", b"\r").replace(b"\n", b"\r")
                    _tx_buf.append(data)
                    _flush_tx()

            if qemu_stderr_open and qemu_stderr_fd is not None and qemu_stderr_fd in ready_r:
                try:
                    chunk = os.read(qemu_stderr_fd, READ_SIZE)
                except BlockingIOError:
                    chunk = b""
                if chunk:
                    _forward_qemu_stderr(chunk)
                else:
                    qemu_stderr_open = False
                    _flush_qemu_stderr_tail()

            if console in ready_w and _tx_buf:
                _flush_tx()

            if out_fd in ready_w and _out_buf:
                _flush_out()

            # Keep output moving even if select() does not report writable
            # readiness for the PTY/stdout fd on some host configurations.
            if _out_buf:
                _flush_out()

            # Liveness watchdog: log if guest has been silent too long after input.
            now = time.monotonic()
            if _last_input_sent and (now - _last_guest_rx) > LIVENESS_WARN_SECS:
                debug_log(
                    f"liveness-warn: no guest output for "
                    f"{now - _last_guest_rx:.1f}s since last input"
                )
                _last_input_sent = 0.0  # suppress repeat until next input
            if (now - _last_heartbeat_log) > HEARTBEAT_LOG_SECS:
                debug_log(
                    f"heartbeat: guest-silent-for={now - _last_guest_rx:.1f}s"
                    f" proc-alive={proc.poll() is None}"
                )
                _last_heartbeat_log = now

            if proc_exited and not ready_r and not _tx_buf:
                try:
                    trailing = console.recv(READ_SIZE)
                except BlockingIOError:
                    trailing = b""
                if trailing:
                    debug_log(f"output-bytes={len(trailing)} data={trailing[:32]!r}")
                    _write_out(trailing)
                while _out_buf:
                    _, ready_final_w, _ = select.select([], [out_fd], [], SELECT_TIMEOUT_SECONDS)
                    if out_fd not in ready_final_w:
                        break
                    _flush_out()
                break

        return proc.wait()
    finally:
        _flush_qemu_stderr_tail()
        if interactive and input_fd is not None and saved_termios is not None:
            termios.tcsetattr(input_fd, termios.TCSADRAIN, saved_termios)
        if close_input_fd and input_fd is not None:
            os.close(input_fd)
        os.close(out_fd)


def connect_to_existing_console(socket_path: str) -> int:
    """Connect to a UART socket that was created by a separately-launched QEMU."""
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        client.connect(socket_path)
    except OSError as exc:
        sys.stderr.write(f"console: cannot connect to {socket_path}: {exc}\n")
        return 1
    client.setblocking(False)
    debug_log(f"console-only=connected path={socket_path}")

    input_fd, interactive, close_input_fd = open_console_input()
    stdout_fd = sys.stdout.fileno()
    out_fd = os.dup(stdout_fd)
    saved_termios = None
    tx_buf: collections.deque[bytes] = collections.deque()
    out_buf: collections.deque[bytes] = collections.deque()
    fcntl.fcntl(out_fd, fcntl.F_SETFL, fcntl.fcntl(out_fd, fcntl.F_GETFL) | os.O_NONBLOCK)

    def _write_out(data: bytes) -> None:
        if data:
            out_buf.append(data)

    def _flush_out() -> None:
        while out_buf:
            chunk = out_buf.popleft()
            try:
                written = os.write(out_fd, chunk)
                if written < len(chunk):
                    out_buf.appendleft(chunk[written:])
                    break
            except (BlockingIOError, InterruptedError):
                out_buf.appendleft(chunk)
                break

    def _flush_tx() -> None:
        nonlocal stdin_open
        while tx_buf:
            chunk = tx_buf.popleft()
            try:
                sent = client.send(chunk)
                if sent < len(chunk):
                    tx_buf.appendleft(chunk[sent:])
                    break
            except (BlockingIOError, InterruptedError):
                tx_buf.appendleft(chunk)
                break
            except BrokenPipeError:
                stdin_open = False
                tx_buf.clear()
                break

    if interactive and input_fd is not None:
        saved_termios = termios.tcgetattr(input_fd)
        tty.setraw(input_fd)

    try:
        stdin_open = input_fd is not None
        while True:
            read_set: list[int | socket.socket] = [client]
            if stdin_open and input_fd is not None:
                read_set.append(input_fd)
            write_set: list[int | socket.socket] = []
            if tx_buf:
                write_set.append(client)
            if out_buf:
                write_set.append(out_fd)

            ready_r, ready_w, _ = select.select(read_set, write_set, [], SELECT_TIMEOUT_SECONDS)

            if client in ready_r:
                try:
                    chunk = client.recv(READ_SIZE)
                except BlockingIOError:
                    chunk = b""
                if chunk:
                    debug_log(f"output-bytes={len(chunk)} data={chunk[:32]!r}")
                    _write_out(chunk)
                else:
                    break  # socket closed (QEMU exited)

            if stdin_open and input_fd is not None and input_fd in ready_r:
                data = os.read(input_fd, READ_SIZE)
                if not data:
                    stdin_open = False
                    try:
                        client.shutdown(socket.SHUT_WR)
                    except OSError:
                        pass
                else:
                    debug_log(f"console-only-input-bytes={len(data)}")
                    if data == b"\x03":
                        break
                    data = data.replace(b"\r\n", b"\r").replace(b"\n", b"\r")
                    tx_buf.append(data)
                    _flush_tx()

            if client in ready_w and tx_buf:
                _flush_tx()

            if out_fd in ready_w and out_buf:
                _flush_out()

            # Keep output moving even if select() does not report writable
            # readiness for the PTY/stdout fd on some host configurations.
            if out_buf:
                _flush_out()

        while out_buf:
            _, ready_final_w, _ = select.select([], [out_fd], [], SELECT_TIMEOUT_SECONDS)
            if out_fd not in ready_final_w:
                break
            _flush_out()
    except KeyboardInterrupt:
        pass
    finally:
        if interactive and input_fd is not None and saved_termios is not None:
            termios.tcsetattr(input_fd, termios.TCSADRAIN, saved_termios)
        if close_input_fd and input_fd is not None:
            os.close(input_fd)
        os.close(out_fd)
        client.close()

    return 0


def main() -> int:
    socket_path, qemu_cmd, console_only = parse_args()

    if console_only:
        return connect_to_existing_console(socket_path)

    parent = os.path.dirname(socket_path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    try:
        os.unlink(socket_path)
    except FileNotFoundError:
        pass

    proc = subprocess.Popen(qemu_cmd, stdin=subprocess.DEVNULL, stderr=subprocess.PIPE)
    debug_log(f"qemu-pid={proc.pid}")
    console = None
    exit_code = 0

    def handle_signal(signum, _frame):
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, handle_signal)
    signal.signal(signal.SIGHUP, handle_signal)

    try:
        console = wait_for_console_socket(socket_path, proc)
        exit_code = bridge_console(proc, console)
    except KeyboardInterrupt:
        sys.stderr.write("\n")
        exit_code = terminate_process(proc)
    except SystemExit as exc:
        exit_code = terminate_process(proc)
        code = exc.code if isinstance(exc.code, int) else 1
        if code != 0:
            exit_code = code
    except Exception as exc:  # noqa: BLE001 - convert unexpected bridge errors into concise CLI output
        sys.stderr.write(f"console: {exc}\n")
        exit_code = terminate_process(proc)
        drain_qemu_stderr(proc)
        if exit_code == 0:
            exit_code = 1
    finally:
        if console is not None:
            console.close()
        try:
            os.unlink(socket_path)
        except FileNotFoundError:
            pass

    return exit_code


if __name__ == "__main__":
    code = main()
    # proc.wait() returns negative values when the child was killed by a
    # signal (e.g. -9 for SIGKILL).  Passing a negative number to sys.exit()
    # causes Python to call exit(-9) in C which wraps modulo 256 to 247 on
    # POSIX systems — an opaque, misleading code.  Normalise to the Unix
    # convention of 128+signal so callers (make, shell scripts) can diagnose
    # the kill reason without decoding two's-complement arithmetic.
    if isinstance(code, int) and code < 0:
        sig = -code
        sys.stderr.write(
            f"run: QEMU was killed by signal {sig}"
            + (" (SIGKILL — possible OOM/memory-pressure)" if sig == 9 else "")
            + f"; reporting exit {128 + sig}\n"
        )
        code = 128 + sig
    sys.exit(code)
