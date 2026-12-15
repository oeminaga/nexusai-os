"""Minimal QMP client for QEMU scenarios that need real input devices
(2026-11-03, NXUI phase 2).

QEMU's machine protocol (QMP) is the standard way to drive a guest's input
devices from a test.  The serial console cannot reach `_gui.pop_key`: GUI
input comes from the virtio keyboard.  So a scenario that types into a GUI
starts QEMU with `-device virtio-keyboard-pci -qmp unix:<sock>,server=on,wait=off`
and sends `input-send-event` key events here.  Stdlib only.
"""
from __future__ import annotations

import json
import socket
import time


class Qmp:
    def __init__(self, path: str, timeout: float = 30.0) -> None:
        deadline = time.monotonic() + timeout
        while True:
            try:
                self._sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self._sock.connect(path)
                break
            except OSError:
                self._sock.close()
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.2)
        self._sock.settimeout(timeout)
        self._file = self._sock.makefile("rwb", buffering=0)
        self._read()  # greeting
        self.command("qmp_capabilities")

    def _read(self) -> dict:
        while True:
            line = self._file.readline()
            if not line:
                raise ConnectionError("QMP socket closed")
            msg = json.loads(line)
            if "event" not in msg:
                return msg

    def command(self, name: str, **arguments) -> dict:
        req = {"execute": name}
        if arguments:
            req["arguments"] = arguments
        self._file.write(json.dumps(req).encode() + b"\n")
        reply = self._read()
        if "error" in reply:
            raise RuntimeError(f"QMP {name}: {reply['error']}")
        return reply

    def key(self, qcode: str, down: bool) -> None:
        self.command("input-send-event", events=[
            {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": qcode}}}])

    def tap(self, qcode: str, gap: float = 0.08) -> None:
        self.key(qcode, True)
        time.sleep(gap)
        self.key(qcode, False)
        time.sleep(gap)

    def type_text(self, text: str) -> None:
        """Type digits and lowercase letters (the only qcodes a scenario needs)."""
        for ch in text:
            if not (ch.isdigit() or ("a" <= ch <= "z")):
                raise ValueError(f"no qcode mapping for {ch!r}")
            self.tap(ch)

    def mouse_move(self, dx: int, dy: int) -> None:
        """Relative pointer motion (virtio-mouse-pci; the guest adds it 1:1
        and clamps to the screen)."""
        self.command("input-send-event", events=[
            {"type": "rel", "data": {"axis": "x", "value": dx}},
            {"type": "rel", "data": {"axis": "y", "value": dy}}])
        time.sleep(0.15)

    def mouse_to(self, x: int, y: int) -> None:
        """Absolute position from relative motion: pin to (0, 0), then move."""
        self.mouse_move(-10000, -10000)
        self.mouse_move(x, y)

    def click(self, gap: float = 0.15) -> None:
        for down in (True, False):
            self.command("input-send-event", events=[
                {"type": "btn", "data": {"down": down, "button": "left"}}])
            time.sleep(gap)

    def screendump(self, path: str) -> None:
        """Write the display as a PPM (the guest's scanout, not a host window)."""
        self.command("screendump", filename=path)

    def close(self) -> None:
        self._sock.close()


# The automatic pointer's fill colour (src/kernel/python.rs PY_CURSOR_FILL
# 0xFFF3F8FF, 2026-11-04).
POINTER_FILL = (0xF3, 0xF8, 0xFF)


def has_pointer(ppm_path: str, x: int, y: int, box: int = 40) -> bool:
    """True when a P6 screendump shows the pointer's fill colour just
    below-right of (x, y) - where the arrow is drawn from its tip."""
    with open(ppm_path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    px = parts[3]
    for yy in range(y, min(y + box, h)):
        for xx in range(x, min(x + box, w)):
            o = (yy * w + xx) * 3
            if tuple(px[o : o + 3]) == POINTER_FILL:
                return True
    return False
