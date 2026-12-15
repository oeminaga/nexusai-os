"""A client host on the group hub (redundancy group tests, 2026-12-09).

Speaks just enough raw Ethernet to check the leader-owned outputs from
outside the group: ARP for an address, ICMP echo, and a TCP SYN that tells
an accepting listener (SYN-ACK) from a refusing one (RST or silence).

    host = EthHost(hub, port_index, "10.0.0.50")
    mac = host.arp("10.0.0.10")          # who answers for the service address
    host.ping("10.0.0.10")               # (reply MAC, reply source IP) or None
    host.syn("10.0.0.12", 11112)         # "synack" | "rst" | None
"""
from __future__ import annotations

import os
import socket
import struct
import time

BCAST = b"\xff" * 6


def _ip(a: str) -> bytes:
    return socket.inet_aton(a)


def _csum(b: bytes) -> int:
    if len(b) % 2:
        b += b"\0"
    s = sum(struct.unpack(f"!{len(b) // 2}H", b))
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return ~s & 0xFFFF


def _mac_str(m: bytes) -> str:
    return ":".join(f"{x:02x}" for x in m)


class EthHost:
    def __init__(self, hub, index: int, ip: str, mac: str = "52:54:00:99:00:50") -> None:
        self.ip = _ip(ip)
        self.mac = bytes(int(x, 16) for x in mac.split(":"))
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.settimeout(0.2)
        self.hub_addr = ("127.0.0.1", hub.socks[index].getsockname()[1])
        self.ident = os.getpid() & 0xFFFF
        # Announce ourselves so the hub learns our port.
        self._send(self._arp(1, BCAST, self.ip))

    def _send(self, frame: bytes) -> None:
        self.sock.sendto(frame, self.hub_addr)

    def _frames(self, seconds: float):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                data, _ = self.sock.recvfrom(65536)
            except socket.timeout:
                continue
            yield data

    def _arp(self, op: int, dst_mac: bytes, target_ip: bytes) -> bytes:
        body = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, op, self.mac, self.ip,
                           b"\0" * 6 if op == 1 else dst_mac, target_ip)
        return dst_mac + self.mac + b"\x08\x06" + body

    def _ipv4(self, dst_mac: bytes, dst: bytes, proto: int, payload: bytes) -> bytes:
        hdr = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), self.ident, 0, 64, proto, 0,
                          self.ip, dst)
        hdr = hdr[:10] + struct.pack("!H", _csum(hdr)) + hdr[12:]
        return dst_mac + self.mac + b"\x08\x00" + hdr + payload

    def arp(self, ip: str, seconds: float = 3.0) -> str | None:
        target = _ip(ip)
        self._send(self._arp(1, BCAST, target))
        for f in self._frames(seconds):
            if f[12:14] == b"\x08\x06" and f[20:22] == b"\x00\x02" and f[28:32] == target and f[0:6] == self.mac:
                return _mac_str(f[22:28])
        return None

    def ping(self, ip: str, seconds: float = 3.0):
        mac = self.arp(ip)
        if mac is None:
            return None
        dst_mac = bytes(int(x, 16) for x in mac.split(":"))
        echo = struct.pack("!BBHHH", 8, 0, 0, self.ident, 1) + b"nexusai-group"
        echo = echo[:2] + struct.pack("!H", _csum(echo)) + echo[4:]
        self._send(self._ipv4(dst_mac, _ip(ip), 1, echo))
        for f in self._frames(seconds):
            if f[12:14] == b"\x08\x00" and f[23] == 1 and f[30:34] == self.ip and f[34] == 0:
                return _mac_str(f[6:12]), socket.inet_ntoa(f[26:30])
        return None

    def syn(self, ip: str, port: int, seconds: float = 3.0) -> str | None:
        mac = self.arp(ip)
        if mac is None:
            return None
        dst_mac = bytes(int(x, 16) for x in mac.split(":"))
        sport = 40000 + (int(time.monotonic() * 1000) % 20000)
        tcp = struct.pack("!HHIIBBHHH", sport, port, 1000, 0, 5 << 4, 0x02, 8192, 0, 0)
        pseudo = self.ip + _ip(ip) + struct.pack("!BBH", 0, 6, len(tcp))
        tcp = tcp[:16] + struct.pack("!H", _csum(pseudo + tcp)) + tcp[18:]
        self._send(self._ipv4(dst_mac, _ip(ip), 6, tcp))
        for f in self._frames(seconds):
            if f[12:14] != b"\x08\x00" or f[23] != 6 or f[30:34] != self.ip:
                continue
            ihl = (f[14] & 0x0F) * 4
            t = f[14 + ihl:]
            if struct.unpack("!H", t[2:4])[0] != sport:
                continue
            flags = t[13]
            if flags & 0x04:
                return "rst"
            if flags & 0x12 == 0x12:
                return "synack"
        return None

    def _tcp(self, dst_mac: bytes, ip: str, sport: int, port: int, seq: int, ack: int, flags: int) -> None:
        tcp = struct.pack("!HHIIBBHHH", sport, port, seq, ack, 5 << 4, flags, 8192, 0, 0)
        pseudo = self.ip + _ip(ip) + struct.pack("!BBH", 0, 6, len(tcp))
        tcp = tcp[:16] + struct.pack("!H", _csum(pseudo + tcp)) + tcp[18:]
        self._send(self._ipv4(dst_mac, _ip(ip), 6, tcp))

    def _segments(self, sport: int, seconds: float):
        for f in self._frames(seconds):
            if f[12:14] != b"\x08\x00" or f[23] != 6 or f[30:34] != self.ip:
                continue
            t = f[14 + (f[14] & 0x0F) * 4:]
            if struct.unpack("!H", t[2:4])[0] == sport:
                yield t

    def connect(self, ip: str, port: int, seconds: float = 3.0) -> int | None:
        """Full three-way handshake; the source port of the open session."""
        mac = self.arp(ip)
        if mac is None:
            return None
        dst_mac = bytes(int(x, 16) for x in mac.split(":"))
        sport = 40000 + (int(time.monotonic() * 1000) % 20000)
        self._tcp(dst_mac, ip, sport, port, 5000, 0, 0x02)
        for t in self._segments(sport, seconds):
            if t[13] & 0x12 == 0x12:
                their = struct.unpack("!I", t[4:8])[0]
                self._tcp(dst_mac, ip, sport, port, 5001, (their + 1) & 0xFFFFFFFF, 0x10)
                return sport
        return None

    def wait_rst(self, sport: int, seconds: float) -> bool:
        return any(t[13] & 0x04 for t in self._segments(sport, seconds))

    def close(self) -> None:
        self.sock.close()
