#!/usr/bin/env python3
"""Deterministic SNTP (RFC 4330) responder for `make test-time` (UCF TIME-001).

Reached from the QEMU guest as 10.0.2.2:<port> (SLiRP forwards the host alias
to 127.0.0.1).  Reports --unix seconds at start, advancing with host time.
--bad-origin zeroes the originate timestamp to prove the kernel rejects
spoofed/blind replies.
"""
import argparse
import socket
import struct
import time

NTP_UNIX_OFFSET = 2208988800


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=12300)
    ap.add_argument("--unix", type=int, required=True)
    ap.add_argument("--bad-origin", action="store_true")
    ap.add_argument("--duration", type=float, default=180.0)
    a = ap.parse_args()
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", a.port))
    s.settimeout(1.0)
    t0 = time.monotonic()
    while time.monotonic() - t0 < a.duration:
        try:
            req, peer = s.recvfrom(512)
        except socket.timeout:
            continue
        if len(req) < 48:
            continue
        now = a.unix + (time.monotonic() - t0)
        secs = int(now) + NTP_UNIX_OFFSET
        frac = int((now % 1) * (1 << 32))
        origin = bytes(8) if a.bad_origin else req[40:48]
        pkt = (
            struct.pack("!BBbb", (0 << 6) | (4 << 3) | 4, 2, 6, -20)
            + bytes(8)  # root delay + root dispersion
            + b"GPS\x00"  # reference id
            + struct.pack("!II", secs, frac)  # reference timestamp
            + origin  # originate timestamp (echo of our nonce)
            + struct.pack("!IIII", secs, frac, secs, frac)  # receive, transmit
        )
        s.sendto(pkt, peer)


if __name__ == "__main__":
    main()
