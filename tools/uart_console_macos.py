#!/usr/bin/env python3
"""Interactive macOS UART console at arbitrary baud (e.g. 1500000) — no pyserial.

Bidirectional twin of uart_logger_macos.py: it programs the port with the same
IOSSIOSPEED ioctl trick (so non-standard rates like 1500000 actually work on
macOS, unlike `screen`), then forwards your keystrokes to the board and the
board's output to your terminal.

Usage:
    python3 tools/uart_console_macos.py --port /dev/tty.usbserial-0001 --baud 1500000

Exit with Ctrl-] (your terminal is restored on exit).
"""
import argparse
import fcntl
import os
import select
import struct
import sys
import termios
import tty

IOSSIOSPEED = 0x80045402
CTRL_RBRACKET = 0x1D  # Ctrl-]  → quit


def configure_port(fd: int, baud: int) -> None:
    # Identical raw-port setup to uart_logger_macos.py.
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0
    for flag_name in ("HUPCL", "PARENB", "CSTOPB", "CRTSCTS"):
        flag = getattr(termios, flag_name, 0)
        attrs[2] &= ~flag
    attrs[4] = termios.B9600
    attrs[5] = termios.B9600
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    fcntl.ioctl(fd, IOSSIOSPEED, struct.pack("I", baud))
    termios.tcflush(fd, termios.TCIOFLUSH)


def _write_all(fd: int, data: bytes) -> None:
    while data:
        try:
            n = os.write(fd, data)
            data = data[n:]
        except BlockingIOError:
            select.select([], [fd], [])


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", default="/dev/tty.usbserial-0001")
    ap.add_argument("--baud", type=int, default=1500000)
    args = ap.parse_args()

    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    configure_port(fd, args.baud)

    msg = f"[uart-console] {args.port} @ {args.baud}  — type away; exit with Ctrl-]\r\n"
    os.write(sys.stdout.fileno(), msg.encode())

    stdin_fd = sys.stdin.fileno()
    old = termios.tcgetattr(stdin_fd)
    try:
        tty.setraw(stdin_fd)
        while True:
            readable, _, _ = select.select([fd, stdin_fd], [], [])
            if fd in readable:
                try:
                    data = os.read(fd, 4096)
                except BlockingIOError:
                    data = b""
                if data:
                    os.write(sys.stdout.fileno(), data)
            if stdin_fd in readable:
                ch = os.read(stdin_fd, 1024)
                if not ch or CTRL_RBRACKET in ch:
                    break
                _write_all(fd, ch)
    finally:
        termios.tcsetattr(stdin_fd, termios.TCSANOW, old)
        os.close(fd)
        os.write(sys.stdout.fileno(), b"\r\n[uart-console] closed\r\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
