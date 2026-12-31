"""bluetooth - Bluetooth Low Energy from device Python (2026-12-19).

The device is a CENTRAL: it scans for, connects to and talks with BLE
peripherals (sensors, scales, cuffs, beacons).

    import bluetooth
    for d in bluetooth.scan(5):
        print(d["addr"], d["rssi"], d["name"])
    dev = bluetooth.connect("c0:ff:ee:00:00:01")
    for ch in dev.characteristics():
        print(ch["handle"], ch["uuid"], ch["props"])
    print(dev.read(3))
    dev.subscribe(7)                      # the 2902 descriptor of the value
    note = dev.wait_notification(5)       # (handle, bytes) or None
    dev.close()

Rules the kernel holds (a script cannot change them):
* Works only while Bluetooth is on: bluetooth.on(), the site's signed
  management profile, or an Admin at the console (`bt on --by ...`).  Before
  that every other call raises OSError(ENODEV, 19).
* An app may switch the radio, pair, and forget a pairing (2026-12-30:
  on(), off(), Device.pair(), forget(), bonds()).  A signed app needs the
  right `bluetooth-manage` in its manifest.  When a pairing shows six digits,
  SHOW THEM TO A PERSON and call confirm(True) only after that person
  compared them with the other device: nobody else checks them.
* A signed Bluetooth policy of the hospital counts for a script like for the
  console: bluetooth.Denied.  Under one an app pairs only what staff may
  pair, and cannot switch the radio or forget a pairing.
* A script written by the agent can scan, connect, read, write and take
  notifications (2026-12-30); on(), off(), pairing and forget() raise
  bluetooth.Denied for it.
* LE Secure Connections only; legacy pairing is refused by the device.

Step by step, with example apps: docs/development/bluetooth-python.md.
Pairing is not verified on a board yet.  Not available inside the `tick` of a running
voice / model call.
"""
import time

import _bt

_STATUS, _SCAN, _CONNECT, _DISCONNECT, _SERVICES, _CHARS, _DESCS = 0, 1, 2, 3, 4, 5, 6
_READ, _WRITE, _WRITE_COMMAND, _NOTE = 7, 8, 9, 10
_ON, _OFF, _PAIR, _CONFIRM, _PASSKEY, _PAIR_CONTINUE, _FORGET, _BONDS = 11, 12, 13, 14, 15, 16, 17, 18
_PAIR_STATES = ("idle", "running", "confirm", "show", "ask", "done", "failed")

PROP_READ = 0x02
PROP_WRITE_NO_RESPONSE = 0x04
PROP_WRITE = 0x08
PROP_NOTIFY = 0x10
PROP_INDICATE = 0x20

_INT_KEYS = ("rssi", "connectable", "c", "encrypted", "authenticated", "mtu",
             "start", "end", "handle", "props", "up")


def _pairing(raw):
    # {"state", "digits" | "authenticated" | "reason"}
    n = raw[1] | (raw[2] << 8) | (raw[3] << 16) | (raw[4] << 24)
    d = {"state": _PAIR_STATES[raw[0]] if raw[0] < len(_PAIR_STATES) else "failed"}
    if raw[0] in (2, 3):
        d["digits"] = "%06d" % n
    elif raw[0] == 5:
        d["authenticated"] = bool(n)
    elif raw[0] == 6:
        d["reason"] = n
    return d


class Denied(OSError):
    """The kernel refused: an agent script (errno 1), or a value that needs
    a paired link (errno 13), or the signed Bluetooth policy of the device
    (errno 129).  MicroPython has no PermissionError."""


def _call(op, data=b""):
    try:
        return _bt.call(op, data)
    except OSError as e:
        code = e.args[0] if e.args else 0
        if code == 1:
            raise Denied(1, "bluetooth: the switch and pairings are not available to an agent script")
        if code == 13:
            raise Denied(13, "bluetooth: the device wants a paired link (Device.pair()), "
                             "or this app lacks the right for that call")
        if code == 28:
            raise OSError(28, "bluetooth: no room for another pairing; forget() one first "
                              "(under a signed policy an Admin does)")
        if code == 129:
            raise Denied(129, "bluetooth: refused by the signed policy of this device (bt status)")
        raise


def _records(raw):
    out = []
    if not raw:
        return out
    for rec in str(raw, "utf-8").split("\x1e"):
        d = {}
        for f in rec.split("\x1f"):
            i = f.find("=")
            if i < 0:
                continue
            k, v = f[:i], f[i + 1:]
            d[k] = int(v) if k in _INT_KEYS else v
        out.append(d)
    return out


def _u16(v):
    v = int(v)
    if not 0 <= v <= 0xFFFF:
        raise ValueError("handle out of range")
    return bytes((v & 0xFF, v >> 8))


def status():
    """{"up": bool, "addr": str, "connections": [{c, addr, encrypted,
    authenticated, mtu}]}."""
    recs = _records(_call(_STATUS))
    head = recs[0] if recs else {}
    conns = []
    for r in recs[1:]:
        r.pop("t", None)
        r["encrypted"] = bool(r.get("encrypted"))
        r["authenticated"] = bool(r.get("authenticated"))
        conns.append(r)
    return {"up": bool(head.get("up")), "addr": head.get("addr", ""), "connections": conns}


def on():
    """Switch Bluetooth on and keep it on over restarts.  True when the
    choice was saved.  Denied(129) under a signed policy: the profile owns
    the switch."""
    return bool(_call(_ON)[0])


def off():
    """Switch Bluetooth off (saved); every connection is closed."""
    return bool(_call(_OFF)[0])


def bonds():
    """Saved pairings: [{"addr", "authenticated"}]."""
    out = _records(_call(_BONDS))
    for r in out:
        r.pop("t", None)
        r["authenticated"] = bool(r.get("authenticated"))
    return out


def forget(addr):
    """Remove the saved pairing of "aa:bb:cc:dd:ee:ff".  True when there
    was one.  Denied(129) under a signed policy."""
    return bool(_call(_FORGET, str(addr).encode("utf-8"))[0])


def scan(seconds=5):
    """Listen for `seconds` (1..30) and return what advertised:
    [{"addr", "rssi", "name", "connectable"}].  Names come from the air:
    control characters are already replaced, but treat them as untrusted."""
    out = []
    for r in _records(_call(_SCAN, bytes((max(1, min(30, int(seconds))),)))):
        r.pop("t", None)
        r["connectable"] = bool(r.get("connectable"))
        out.append(r)
    return out


class Device:
    """One connection.  Use `connect()` to get one."""

    def __init__(self, conn, addr):
        self.conn = conn
        self.addr = addr
        self._open = True

    def _c(self):
        if not self._open:
            raise OSError(107)
        return bytes((self.conn,))

    def services(self):
        """[{"start", "end", "uuid"}]; 16-bit ids are four hex digits."""
        out = _records(_call(_SERVICES, self._c()))
        for r in out:
            r.pop("t", None)
        return out

    def characteristics(self, start=1, end=0xFFFF):
        """[{"handle", "uuid", "props"}]; `handle` is the value handle,
        `props` the PROP_* bits."""
        out = _records(_call(_CHARS, self._c() + _u16(start) + _u16(end)))
        for r in out:
            r.pop("t", None)
        return out

    def descriptors(self, start, end):
        """[{"handle", "uuid"}] in a handle range (2902 = the notification
        switch of the characteristic before it)."""
        out = _records(_call(_DESCS, self._c() + _u16(start) + _u16(end)))
        for r in out:
            r.pop("t", None)
        return out

    def read(self, handle):
        """The whole value (long values are read in parts by the kernel)."""
        return _call(_READ, self._c() + _u16(handle))

    def write(self, handle, data, response=True):
        """Write a value (up to 512 bytes).  response=False sends a write
        command: no answer, and at most the link's MTU - 3 bytes."""
        op = _WRITE if response else _WRITE_COMMAND
        _call(op, self._c() + _u16(handle) + bytes(data))

    def subscribe(self, cccd_handle, notify=True, indicate=False):
        """Switch notifications on (or off with notify=False) by writing the
        characteristic's 2902 descriptor."""
        self.write(cccd_handle, bytes(((1 if notify else 0) | (2 if indicate else 0), 0)))

    def notification(self):
        """(handle, bytes) for the oldest waiting notification, or None."""
        raw = _call(_NOTE, self._c())
        if not raw:
            return None
        return (raw[1] | (raw[2] << 8), bytes(raw[3:]))

    def wait_notification(self, timeout=5):
        """As `notification`, waiting up to `timeout` seconds."""
        left = int(timeout * 1000)
        while True:
            n = self.notification()
            if n is not None or left <= 0:
                return n
            time.sleep_ms(20)
            left -= 20

    def pair(self):
        """Start pairing (LE Secure Connections) and return its state:
        {"state": "done", "authenticated": bool}  paired and saved
        {"state": "confirm", "digits": "123456"}  both devices show these:
            show them to a person, then confirm(True) or confirm(False)
        {"state": "show", "digits": ...}  the person types them on the other
            device; then call pair_wait()
        {"state": "ask"}  the other device shows digits: passkey("123456")
        {"state": "failed", "reason": n}
        A saved pairing is never replaced: forget() it first."""
        return _pairing(_call(_PAIR, self._c()))

    def confirm(self, yes=True):
        """Answer "confirm".  Only after a person compared the digits."""
        return _pairing(_call(_CONFIRM, self._c() + bytes((1 if yes else 0,))))

    def passkey(self, digits):
        """Answer "ask" with the six digits the other device shows."""
        n = int(digits)
        if not 0 <= n <= 999999:
            raise ValueError("six digits")
        return _pairing(_call(_PASSKEY, self._c() + bytes(
            (n & 0xFF, (n >> 8) & 0xFF, (n >> 16) & 0xFF, n >> 24))))

    def pair_wait(self):
        """After "show": wait (up to 35 s) for the other device."""
        return _pairing(_call(_PAIR_CONTINUE, self._c()))

    def close(self):
        if self._open:
            self._open = False
            try:
                _call(_DISCONNECT, bytes((self.conn,)))
            except OSError:
                pass

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
        return False


def connect(addr):
    """Connect to "aa:bb:cc:dd:ee:ff" (or "#n", the n-th device of the last
    scan).  Raises OSError(ETIMEDOUT, 110) after 10 s without an answer."""
    raw = _call(_CONNECT, str(addr).encode("utf-8"))
    return Device(raw[0], str(addr))
