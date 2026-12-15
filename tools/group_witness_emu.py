#!/usr/bin/env python3
"""Vendor arbiter + peer lines for a two-board redundancy group (QEMU bench).

`make test-group-dual` gives each QEMU instance a second serial port
(`virt`'s pl011@9040000) as a unix socket; this emulator connects to both and
plays the vendor's hardware between the boards (feature `group-peer-qemu`,
`src/kernel/group_peer_hw.rs`).  One ASCII line per message.

From a board:  HELLO <id>   HB <id>   FENCE <id>   CLAIM <id>   RELEASE <id>
To a board:    ARB <id>   ALIVE <id> <0|1>   POWER 1   FENCED <id>   SELECT <id>

The arbiter wants as leader: the board the select line points at while its
heartbeat line is alive, otherwise the lowest-numbered alive board.  A CLAIM
moves the select line only when nobody holds it or its holder is not alive.  It does
not look at Ethernet at all - that is the point of a vendor arbiter.  A fenced
board is held in "reset" for FENCE_S: its heartbeat, claims and releases are
ignored meanwhile (a real board reboots and rejoins as a standby).

The current state is written as JSON to --state after every change, so the
test can read where the select line points.  Bench only; never a board's
arbiter.
"""

from __future__ import annotations

import argparse
import json
import os
import select
import socket
import sys
import time

ALIVE_MS = 600
# A fence is a reset pulse: the board is held for this long, then runs again
# (on a real product it reboots and rejoins as a standby).
FENCE_S = 3.0
TICK_S = 0.1


def log(msg: str) -> None:
    print(f"[witness-emu {time.monotonic():.1f}] {msg}", file=sys.stderr, flush=True)


class Board:
    def __init__(self, path: str) -> None:
        self.path = path
        self.sock: socket.socket | None = None
        self.buf = b""
        self.id: int | None = None
        self.hb = 0.0

    def connect(self) -> None:
        if self.sock is not None:
            return
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.connect(self.path)
        except OSError:
            s.close()
            return
        # Blocking with a timeout: a non-blocking sendall raises on a full
        # buffer (the guest polls its UART), which dropped the board.
        s.settimeout(2.0)
        self.sock = s
        log(f"connected {self.path}")

    def lines(self) -> list[str]:
        if self.sock is None:
            return []
        try:
            ready, _, _ = select.select([self.sock], [], [], 0)
            if ready:
                data = self.sock.recv(4096)
                if not data:
                    self.close()
                    return []
                self.buf += data
        except OSError:
            self.close()
            return []
        out = []
        while b"\n" in self.buf:
            line, self.buf = self.buf.split(b"\n", 1)
            out.append(line.decode("ascii", "replace").strip())
        return out

    def send(self, text: str) -> None:
        if self.sock is None:
            return
        try:
            self.sock.sendall(text.encode("ascii") + b"\n")
        except OSError:
            self.close()

    def close(self) -> None:
        if self.sock is not None:
            log(f"closed {self.path} (member {self.id})")
            self.sock.close()
        self.sock = None


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--sock", action="append", required=True, help="a board's serial socket (twice)")
    ap.add_argument("--state", required=True, help="JSON file the test reads")
    args = ap.parse_args()

    boards = [Board(p) for p in args.sock]
    select: int | None = None
    fenced: dict[int, float] = {}   # member -> held until (monotonic)
    fence_count: dict[int, int] = {}
    last_state = None

    def alive(b: Board) -> bool:
        return b.id is not None and b.id not in fenced and (time.monotonic() - b.hb) * 1000 < ALIVE_MS

    def choice() -> int | None:
        up = sorted(b.id for b in boards if alive(b))
        if select in up:
            return select
        return up[0] if up else None

    while True:
        now = time.monotonic()
        for who in [w for w, until in fenced.items() if until <= now]:
            del fenced[who]
        for b in boards:
            b.connect()
            for line in b.lines():
                parts = line.split()
                if len(parts) != 2 or not parts[1].isdigit():
                    continue
                word, who = parts[0], int(parts[1])
                if word in ("HELLO", "HB"):
                    b.id = who
                    if who not in fenced:
                        b.hb = time.monotonic()
                elif b.id in fenced:
                    continue
                elif word == "FENCE" and who != b.id:
                    fenced[who] = time.monotonic() + FENCE_S
                    fence_count[who] = fence_count.get(who, 0) + 1
                    if select == who:
                        select = None
                    b.send(f"FENCED {who}")
                elif word == "CLAIM" and who == b.id and (
                        select is None or select == who
                        or not any(alive(o) and o.id == select for o in boards)):
                    # The select line moves only off a board that is not
                    # alive (or nobody): never off a live owner.
                    select = who
                    b.send(f"SELECT {who}")
                elif word == "RELEASE" and who == b.id and select == who:
                    select = None
        arb = choice()
        for b in boards:
            if arb is not None:
                b.send(f"ARB {arb}")
            for o in boards:
                if o is not b and o.id is not None:
                    b.send(f"ALIVE {o.id} {int(alive(o))}")
            b.send("POWER 1")
        state = {"select": select, "arbiter": arb, "fenced": sorted(fenced),
                 "fence_count": {str(k): v for k, v in sorted(fence_count.items())},
                 "alive": sorted(b.id for b in boards if alive(b))}
        if state != last_state:
            log(f"state {state}")
            tmp = args.state + ".tmp"
            with open(tmp, "w") as fh:
                json.dump(state, fh)
            os.replace(tmp, args.state)
            last_state = state
        time.sleep(TICK_S)


if __name__ == "__main__":
    raise SystemExit(main())
