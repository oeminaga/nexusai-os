#!/usr/bin/env python3
"""Fake NexusAI serial console for harness unit tests (no QEMU needed)."""
import sys
import time

PROMPT = b"nexusai:/ \x1b[2m % \x1b[0m"


def main() -> int:
    mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
    out = sys.stdout.buffer
    out.write(b"booting...\r\n\x1b[36mNexusAI OS: uart cli ready\x1b[0m\r\n" + PROMPT)
    out.flush()
    if mode == "exit-early":
        return 3
    if mode == "double-prompt":
        # The real kernel reprints the prompt after an async boot log line.
        out.write(b"\r\ndhcp: lease pending\r\n" + PROMPT)
        out.flush()
    for raw in sys.stdin.buffer:
        cmd = raw.strip().decode()
        out.write(cmd.encode() + b"\r\n")  # the kernel CLI echoes typed input
        out.flush()
        if cmd == "poweroff":
            out.write(b"bye\r\n")
            out.flush()
            return 0
        if cmd == "hang":
            time.sleep(3600)
        out.write(f"ok: {cmd}\r\n".encode() + PROMPT)
        out.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
