#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 AI VOBIS LLC and Okyaz Eminaga
"""Reference NXSS sensor (2026-11-30): a pulse oximeter that speaks the
sensor side of the NexusAI sensor stream, in the text or the binary form.

Two uses:

* the worked example for a sensor developer - everything a product's
  firmware has to do is in `RefSensor._on_host` and `RefSensor._emit`
  (docs/development/sensor-developer-framework.md, section 4);
* the far end of `make test-sensor-uart`, where it talks to the kernel over
  QEMU's second serial port.

The values are constants and a triangle wave on purpose: nobody can mistake
the output for a patient.

Run it by hand against a QEMU serial socket or a serial device:

    python3 tools/nxss_ref_sensor.py --socket /tmp/sensor.sock --wire text
    python3 tools/nxss_ref_sensor.py --port /dev/ttyUSB0 --wire binary
"""
import argparse
import os
import socket
import struct
import threading
import time

VERSION = 1
HELLO, DESCRIPTOR, START, STOP, DATA, STATUS = 1, 2, 3, 4, 5, 6
ST_OK, ST_NO_CONTACT = 0, 2
# channel, catalog id, kind (0 numeric, 2 wave), unit, scale exponent, rate
CHANNELS = [
    (0, "spo2", 0, "%", 0, 0),
    (1, "pr", 0, "bpm", 0, 0),
    (2, "pleth", 2, "a.u.", -3, 100),
]


def crc32c(data: bytes) -> int:
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc ^ 0xFFFFFFFF


def wire_unit(unit: str) -> str:
    """A catalog unit as written on the wire (standard, section 5.2): ASCII
    only - the degree sign is `deg`, micro is `u`, no unit is `1`."""
    if not unit:
        return "1"
    return unit.replace("\u00b0", "deg").replace("\u00b5", "u").replace("\u03bc", "u")


def text_line(body: str) -> bytes:
    x = 0
    for b in body.encode():
        x ^= b
    return f"${body}*{x:02X}\r\n".encode()


class RefSensor:
    def __init__(self, io_read, io_write, wire="text", vendor="NexusAI",
                 model="Ref oximeter", serial="REF-0001", spo2=97, pr=72):
        self._read, self._write = io_read, io_write
        self.wire = wire
        self.vendor, self.model, self.serial = vendor, model, serial
        self.spo2, self.pr = spo2, pr
        self.contact = True
        self._streaming = False
        self._seq = 0
        self._n = 0
        self._rx = b""
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._thread = threading.Thread(target=self._run, daemon=True)

    # ---- wire forms -------------------------------------------------------
    def _frame(self, ty: int, payload: bytes = b"") -> bytes:
        body = bytes([ty, self._seq & 0xFF]) + struct.pack("<H", len(payload)) + payload
        self._seq += 1
        return b"NX" + body + struct.pack("<I", crc32c(body))

    def _send_descriptor(self):
        if self.wire == "text":
            out = text_line(f"NXI,{VERSION},{self.vendor},{self.model},{self.serial}")
            for ch, cid, _kind, unit, exp, rate in CHANNELS:
                out += text_line(f"NXC,{ch},{cid},{unit},{exp}" + (f",{rate}" if rate else ""))
            out += text_line("NXE")
        else:
            def s(t):
                return bytes([len(t)]) + t.encode()
            p = bytes([VERSION]) + s(self.vendor) + s(self.model) + s(self.serial) + s("1")
            p += bytes([len(CHANNELS)])
            for ch, cid, kind, unit, exp, rate in CHANNELS:
                p += bytes([ch]) + s(cid) + bytes([kind]) + s(unit)
                p += struct.pack("<bHB", exp, rate, 0)  # i16 samples
            out = self._frame(DESCRIPTOR, p)
        self._write(out)

    def _send_status(self, ch: int, code: int):
        if self.wire == "text":
            self._write(text_line(f"NXS,{ch},{code}"))
        else:
            self._write(self._frame(STATUS, bytes([ch, code])))

    def _send_data(self, ch: int, values):
        if self.wire == "text":
            self._write(text_line(f"NXD,{ch}," + ",".join(str(v) for v in values)))
        else:
            p = bytes([ch]) + struct.pack("<IH", int(time.monotonic() * 1000) & 0xFFFFFFFF, len(values))
            p += b"".join(struct.pack("<h", v) for v in values)
            self._write(self._frame(DATA, p))

    # ---- what a sensor has to do -----------------------------------------
    def _on_host(self, msg: int):
        if msg == HELLO:
            self._streaming = False
            self._send_descriptor()
        elif msg == START:
            self._streaming = True
            for ch, *_ in CHANNELS:
                self._send_status(ch, ST_OK if self.contact else ST_NO_CONTACT)
        elif msg == STOP:
            self._streaming = False

    def _emit(self, tick: int):
        """Called every 100 ms.  Values only while measuring."""
        if not (self._streaming and self.contact):
            return
        batch = []
        for _ in range(10):  # 100 Hz
            p = self._n % 100
            batch.append((p if p < 50 else 100 - p) * 20)  # 0..1000
            self._n += 1
        self._send_data(2, batch)
        if tick % 10 == 0:
            self._send_data(0, [self.spo2])
            self._send_data(1, [self.pr])

    def set_contact(self, on: bool):
        with self._lock:
            if on != self.contact:
                self.contact = on
                if self._streaming:
                    for ch, *_ in CHANNELS:
                        self._send_status(ch, ST_OK if on else ST_NO_CONTACT)

    # ---- plumbing ---------------------------------------------------------
    def _parse(self):
        if self.wire == "text":
            while b"\n" in self._rx:
                line, self._rx = self._rx.split(b"\n", 1)
                # Start at the last `$`: the host may say hello in both wire
                # forms, so binary bytes can precede the sentence.
                line = line[line.rfind(b"$"):].strip() if b"$" in line else b""
                if line.startswith(b"$") and b"*" in line:
                    body = line[1:line.rindex(b"*")].decode("ascii", "replace")
                    if text_line(body).strip() == line:
                        tag = body.split(",")[0]
                        msg = {"NXH": HELLO, "NXG": START, "NXP": STOP}.get(tag)
                        if msg and (msg != HELLO or body == f"NXH,{VERSION}"):
                            self._on_host(msg)
        else:
            while True:
                i = self._rx.find(b"NX")
                if i < 0:
                    self._rx = self._rx[-1:]
                    return
                self._rx = self._rx[i:]
                if len(self._rx) < 6:
                    return
                n = struct.unpack("<H", self._rx[4:6])[0]
                if n > 1024:
                    self._rx = self._rx[1:]
                    continue
                if len(self._rx) < 10 + n:
                    return
                body, crc = self._rx[2:6 + n], struct.unpack("<I", self._rx[6 + n:10 + n])[0]
                if crc32c(body) == crc:
                    ty, payload = body[0], body[4:]
                    if ty != HELLO or payload == bytes([VERSION]):
                        self._on_host(ty)
                    self._rx = self._rx[10 + n:]
                else:
                    self._rx = self._rx[1:]

    def _run(self):
        tick = 0
        next_at = time.monotonic()
        while not self._stop.is_set():
            data = self._read()
            with self._lock:
                if data:
                    self._rx += data
                    self._parse()
                if time.monotonic() >= next_at:
                    next_at += 0.1
                    self._emit(tick)
                    tick += 1

    def start(self):
        self._thread.start()
        return self

    def stop(self):
        self._stop.set()
        self._thread.join(timeout=5)


def over_socket(path, **kw):
    """A sensor on a unix socket (QEMU `-chardev socket,...,server=on`)."""
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(path)
    s.settimeout(0.02)

    def rd():
        try:
            return s.recv(4096)
        except (socket.timeout, BlockingIOError):
            return b""

    sensor = RefSensor(rd, s.sendall, **kw)
    sensor._sock = s
    return sensor


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--socket", help="unix socket of a QEMU serial chardev")
    g.add_argument("--port", help="serial device, already configured (stty)")
    ap.add_argument("--wire", choices=["text", "binary"], default="text")
    ap.add_argument("--serial", default="REF-0001")
    ap.add_argument("--spo2", type=int, default=97)
    a = ap.parse_args()
    kw = dict(wire=a.wire, serial=a.serial, spo2=a.spo2)
    if a.socket:
        sensor = over_socket(a.socket, **kw)
    else:
        fd = os.open(a.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)

        def rd():
            try:
                return os.read(fd, 4096)
            except BlockingIOError:
                time.sleep(0.02)
                return b""

        sensor = RefSensor(rd, lambda b: os.write(fd, b), **kw)
    sensor.start()
    print(f"nxss reference sensor running ({a.wire}); Ctrl-C to stop")
    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        sensor.stop()


if __name__ == "__main__":
    main()
