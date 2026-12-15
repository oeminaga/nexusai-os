"""Ethernet hub for several QEMU instances (redundancy group tests, 2026-12-09).

Each instance gets `-netdev dgram` pointed at its own hub port; the hub
forwards every frame to every other instance, like a dumb switch.  Links
can be cut one way or both ways, which is how the tests partition the
group without touching the guests.

    hub = Hub(3); hub.start()
    argv += hub.qemu_args(i)          # for instance i
    hub.cut(0, 1); hub.heal()
"""
from __future__ import annotations

import select
import socket
import threading


class Hub:
    def __init__(self, n: int) -> None:
        self.n = n
        self.socks = []
        for _ in range(n):
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.bind(("127.0.0.1", 0))
            self.socks.append(s)
        # The port each QEMU sends from, learned from its first frame.
        self.peers: list[tuple[str, int] | None] = [None] * n
        self.link = [[True] * n for _ in range(n)]
        self.frames = [0] * n
        self._stop = False
        self._lock = threading.Lock()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def qemu_args(self, i: int) -> list[str]:
        port = self.socks[i].getsockname()[1]
        mac = f"52:54:00:47:52:{i + 1:02x}"
        # QEMU's dgram netdev needs its own local address too; take a free
        # port now (the hub still learns the real sender from the first frame).
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("127.0.0.1", 0))
        local = probe.getsockname()[1]
        probe.close()
        return ["-device", f"virtio-net-pci,netdev=g{i},mac={mac}",
                "-netdev", f"dgram,id=g{i},local.type=inet,local.host=127.0.0.1,local.port={local},"
                f"remote.type=inet,remote.host=127.0.0.1,remote.port={port}"]

    def start(self) -> "Hub":
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop = True
        self._thread.join(timeout=2)
        for s in self.socks:
            s.close()

    def cut(self, a: int, b: int, both: bool = True) -> None:
        with self._lock:
            self.link[a][b] = False
            if both:
                self.link[b][a] = False

    def isolate(self, a: int) -> None:
        for b in range(self.n):
            if b != a:
                self.cut(a, b)

    def heal(self) -> None:
        with self._lock:
            self.link = [[True] * self.n for _ in range(self.n)]

    def _run(self) -> None:
        while not self._stop:
            r, _, _ = select.select(self.socks, [], [], 0.2)
            for s in r:
                i = self.socks.index(s)
                try:
                    data, addr = s.recvfrom(65536)
                except OSError:
                    continue
                self.peers[i] = addr
                self.frames[i] += 1
                with self._lock:
                    targets = [j for j in range(self.n) if j != i and self.link[i][j]]
                for j in targets:
                    if self.peers[j] is not None:
                        try:
                            self.socks[j].sendto(data, self.peers[j])
                        except OSError:
                            pass
