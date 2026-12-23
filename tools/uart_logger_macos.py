#!/usr/bin/env python3

import argparse
import fcntl
import os
import select
import signal
import struct
import sys
import termios


IOSSIOSPEED = 0x80045402


def configure_port(fd: int, baud: int) -> None:
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0

    for flag_name in ("HUPCL", "PARENB", "CSTOPB", "CRTSCTS"):
        flag = getattr(termios, flag_name, 0)
        attrs[2] &= ~flag

    # macOS termios does not expose constants for every UART baud used by
    # boards like RK3588. Program a normal raw port first, then use the
    # IOSSIOSPEED ioctl for arbitrary baud rates such as 1500000.
    attrs[4] = termios.B9600
    attrs[5] = termios.B9600
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    fcntl.ioctl(fd, IOSSIOSPEED, struct.pack("I", baud))
    termios.tcflush(fd, termios.TCIOFLUSH)


def main() -> int:
    parser = argparse.ArgumentParser(description="Log macOS serial UART output, including arbitrary baud rates.")
    parser.add_argument("--port", default="/dev/cu.usbserial-0001")
    parser.add_argument("--baud", type=int, default=1500000)
    parser.add_argument("--log", default=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), ".state/uart/uart.log"))
    args = parser.parse_args()

    os.makedirs(os.path.dirname(args.log), exist_ok=True)
    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    stop = False

    def handle_signal(signum, frame):
        nonlocal stop
        stop = True

    signal.signal(signal.SIGINT, handle_signal)
    signal.signal(signal.SIGTERM, handle_signal)

    configure_port(fd, args.baud)
    print(f"UART logger open: {args.port} @ {args.baud} -> {args.log}", flush=True)
    print("Power-cycle the board now. Press Ctrl-C to stop capture.", flush=True)

    with open(args.log, "ab", buffering=0) as log_file:
        while not stop:
            readable, _, _ = select.select([fd], [], [], 0.5)
            if not readable:
                continue
            try:
                data = os.read(fd, 4096)
            except BlockingIOError:
                continue
            if not data:
                continue
            log_file.write(data)
            sys.stdout.buffer.write(data)
            sys.stdout.buffer.flush()

    os.close(fd)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
