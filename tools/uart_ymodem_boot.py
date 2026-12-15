#!/usr/bin/env python3
"""Load a bare-metal kernel.bin into U-Boot over UART (YMODEM) and run it — no SD swap.

One command does the whole cycle on the Orange Pi 5B (RK3588):
  1. catch the U-Boot autoboot prompt (spam a stop key while you power-cycle),
  2. issue `loady <addr>` and wait for U-Boot's YMODEM 'C' handshake,
  3. stream the kernel.bin to <addr> via YMODEM (1024-byte blocks, CRC16),
  4. issue `go <addr>`,
  5. tee the kernel's UART log to the terminal (and a file), so the IOMMU
     read-back lines (iommu0_status_pre/…_post) print right here.

Why this exists: there is no lrzsz/picocom/minicom on this Mac and no ymodem pip
package; the port runs at a NON-STANDARD 1.5 Mbaud that macOS only reaches via the
IOSSIOSPEED ioctl. This implements YMODEM-send from scratch over a raw fd using the
same termios+IOSSIOSPEED idiom as the existing cap_uart.py capture scripts.

Defaults match this repo/board:
  kernel.bin : .state/kernel.bin   (make kernel-bin BOARD_FEATURE=board-orangepi-5b)
  port       : /dev/cu.usbserial-0001
  addr       : 0x00480000          (RK3588_KERNEL_LOAD_ADDR == link base of the kernel)

Usage:
  python3 tools/uart_ymodem_boot.py                      # build first, then run this
  python3 tools/uart_ymodem_boot.py .state/kernel.bin --watch-secs 30
  python3 tools/uart_ymodem_boot.py --no-interrupt       # already sitting at the => prompt
"""
import argparse
import fcntl
import os
import select
import struct
import sys
import termios
import time

# ── YMODEM control bytes ─────────────────────────────────────────────────────
SOH = 0x01  # 128-byte block
STX = 0x02  # 1024-byte block
EOT = 0x04
ACK = 0x06
NAK = 0x15
CAN = 0x18
CRC = 0x43  # 'C' — receiver requests CRC mode (start of transfer)

IOSSIOSPEED = 0x80045402  # macOS ioctl to set an arbitrary baud rate


def open_port(port: str, baud: int) -> int:
    """Open `port` raw at `baud` (via IOSSIOSPEED). Returns a file descriptor."""
    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    a = termios.tcgetattr(fd)
    a[0] = 0  # iflag
    a[1] = 0  # oflag
    a[2] |= termios.CREAD | termios.CLOCAL
    a[2] &= ~(termios.PARENB | termios.CSTOPB | termios.CSIZE)
    a[2] |= termios.CS8
    a[3] = 0  # lflag (raw)
    a[4] = termios.B9600  # ispeed placeholder (overridden by IOSSIOSPEED)
    a[5] = termios.B9600
    a[6][termios.VMIN] = 0
    a[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, a)
    fcntl.ioctl(fd, IOSSIOSPEED, struct.pack("I", baud))
    termios.tcflush(fd, termios.TCIOFLUSH)
    return fd


def crc16(data: bytes) -> int:
    """CRC16-CCITT (XMODEM): poly 0x1021, init 0x0000."""
    crc = 0
    for b in data:
        crc ^= b << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) & 0xFFFF if (crc & 0x8000) else (crc << 1) & 0xFFFF
    return crc


def _read(fd: int, n: int, timeout: float) -> bytes:
    """Read up to n bytes within `timeout` seconds (returns what arrived)."""
    end = time.time() + timeout
    out = b""
    while len(out) < n and time.time() < end:
        r, _, _ = select.select([fd], [], [], max(0, end - time.time()))
        if r:
            chunk = os.read(fd, n - len(out))
            if chunk:
                out += chunk
    return out


def _wait_byte(fd: int, wanted: set, timeout: float, echo=None) -> int | None:
    """Wait for any byte in `wanted`; echo everything else (boot chatter)."""
    end = time.time() + timeout
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], max(0, end - time.time()))
        if not r:
            continue
        chunk = os.read(fd, 4096)
        for b in chunk:
            if b in wanted:
                if echo is not None and chunk:
                    echo(bytes(c for c in chunk if c not in wanted))
                return b
        if echo is not None:
            echo(chunk)
    return None


def _make_block(seq: int, payload: bytes, use_1k: bool) -> bytes:
    size = 1024 if use_1k else 128
    payload = payload[:size].ljust(size, b"\x00")
    head = bytes([STX if use_1k else SOH, seq & 0xFF, (255 - seq) & 0xFF])
    c = crc16(payload)
    return head + payload + bytes([(c >> 8) & 0xFF, c & 0xFF])


def ymodem_send(fd: int, path: str, log) -> bool:
    name = os.path.basename(path).encode()
    data = open(path, "rb").read()
    size = len(data)
    log(f"[ymodem] sending {path} ({size} bytes)\n")

    # Wait for the initial 'C' from the receiver (U-Boot loady in CRC mode).
    if _wait_byte(fd, {CRC}, timeout=20, echo=lambda b: log(b.decode("latin1", "replace"))) is None:
        log("[ymodem] ERROR: no 'C' handshake from U-Boot (is `loady` running?)\n")
        return False

    # Block 0: filename + size, 128-byte SOH block.
    hdr = name + b"\x00" + str(size).encode() + b"\x00"
    for attempt in range(10):
        os.write(fd, _make_block(0, hdr, use_1k=False))
        if _read(fd, 1, 3) [:1] == bytes([ACK]):
            break
    else:
        log("[ymodem] ERROR: header block 0 not ACKed\n")
        return False
    # After ACKing the header, the receiver sends 'C' again to start data.
    _wait_byte(fd, {CRC}, timeout=5)

    # Data blocks (1..N), 1024-byte STX, retry-on-NAK.
    t0 = time.time()
    seq = 1
    off = 0
    while off < size:
        chunk = data[off : off + 1024]
        blk = _make_block(seq, chunk, use_1k=True)
        for attempt in range(10):
            os.write(fd, blk)
            resp = _read(fd, 1, 3)[:1]
            if resp == bytes([ACK]):
                break
            if resp == bytes([CAN]):
                log("[ymodem] ERROR: receiver CANcelled\n")
                return False
            # NAK or timeout → resend
        else:
            log(f"[ymodem] ERROR: block {seq} not ACKed after retries\n")
            return False
        off += len(chunk)
        seq += 1
        if seq % 32 == 0:
            pct = 100 * off // size
            kbps = (off / 1024) / max(1e-3, time.time() - t0)
            log(f"\r[ymodem] {pct:3d}%  {off}/{size}  {kbps:.0f} KiB/s")
    log("\n")

    # End of transfer: EOT (NAK'd once), EOT (ACK), then a closing empty header.
    os.write(fd, bytes([EOT]))
    _read(fd, 1, 2)  # expect NAK
    os.write(fd, bytes([EOT]))
    _read(fd, 1, 2)  # expect ACK
    _wait_byte(fd, {CRC}, timeout=3)
    os.write(fd, _make_block(0, b"", use_1k=False))  # empty filename → end batch
    _read(fd, 1, 2)
    log(f"[ymodem] done ({size} bytes in {time.time()-t0:.1f}s)\n")
    return True


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("kernel", nargs="?", default=".state/kernel.bin")
    ap.add_argument("--port", default="/dev/cu.usbserial-0001")
    ap.add_argument("--baud", type=int, default=1500000)
    ap.add_argument("--addr", default="0x00480000")
    ap.add_argument("--interrupt-secs", type=float, default=8.0,
                    help="seconds to spam the autoboot-stop key (power-cycle the board now)")
    ap.add_argument("--no-interrupt", action="store_true",
                    help="skip autoboot catch — you are already at the U-Boot prompt")
    ap.add_argument("--watch-secs", type=float, default=40.0,
                    help="seconds to stream kernel UART after `go`")
    ap.add_argument("--logfile", default=".state/uart-boot.log")
    args = ap.parse_args()

    if not os.path.exists(args.kernel):
        print(f"error: {args.kernel} not found — run: make kernel-bin "
              f"BOARD_FEATURE=board-orangepi-5b", file=sys.stderr)
        return 2

    os.makedirs(os.path.dirname(args.logfile) or ".", exist_ok=True)
    logf = open(args.logfile, "ab", buffering=0)

    def log(s):
        b = s.encode("latin1", "replace") if isinstance(s, str) else s
        sys.stdout.write(b.decode("latin1", "replace"))
        sys.stdout.flush()
        logf.write(b)

    fd = open_port(args.port, args.baud)
    try:
        if not args.no_interrupt:
            log(f"\n=== POWER-CYCLE THE BOARD NOW — catching autoboot for "
                f"{args.interrupt_secs:.0f}s ===\n")
            end = time.time() + args.interrupt_secs
            while time.time() < end:
                os.write(fd, b"\r")  # any key stops "Hit any key to stop autoboot"
                r, _, _ = select.select([fd], [], [], 0.1)
                if r:
                    log(os.read(fd, 4096).decode("latin1", "replace"))

        # Issue loady and sync on the YMODEM 'C'. Retry the command a few times.
        for attempt in range(4):
            os.write(fd, f"\rloady {args.addr}\r".encode())
            log(f"\n=== loady {args.addr} (attempt {attempt+1}) ===\n")
            if _wait_byte(fd, {CRC}, timeout=4,
                          echo=lambda b: log(b.decode("latin1", "replace"))) is not None:
                break
        else:
            log("\nERROR: U-Boot never entered YMODEM receive. Are you at the => prompt?\n")
            return 1

        if not ymodem_send(fd, args.kernel, log):
            return 1

        time.sleep(0.3)
        os.write(fd, f"\rgo {args.addr}\r".encode())
        log(f"\n=== go {args.addr} — streaming kernel UART for {args.watch_secs:.0f}s ===\n")
        log("    (watch for: iommu0_status_pre / iommu0_status_post)\n")
        end = time.time() + args.watch_secs
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.2)
            if r:
                log(os.read(fd, 4096).decode("latin1", "replace"))
        log(f"\n=== end (full log: {args.logfile}) ===\n")
        return 0
    finally:
        os.close(fd)
        logf.close()


if __name__ == "__main__":
    sys.exit(main())
