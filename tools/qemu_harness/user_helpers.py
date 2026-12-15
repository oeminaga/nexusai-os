"""Shared helpers for the device-user QEMU scenarios (2026-11-16).

Moved out of scenarios/user_admin.py so scenarios/usb_mtp.py signs in the
same way: host-side TOTP (HMAC-SHA256, 30 s, 6 digits — the kernel's
`auth::mfa`), one fresh code per step per user, and a console-log tail read
that is not fooled by the log's own prompt strings.
"""
import base64
import hashlib
import hmac
import os
import re
import struct
import time

from harness import PROMPT


def totp(secret_b32: str, t: float) -> str:
    pad = "=" * (-len(secret_b32) % 8)
    key = base64.b32decode(secret_b32 + pad)
    counter = int(t) // 30
    mac = hmac.new(key, struct.pack(">Q", counter), hashlib.sha256).digest()
    off = mac[-1] & 0x0F
    code = (struct.unpack(">I", mac[off:off + 4])[0] & 0x7FFFFFFF) % 1_000_000
    return f"{code:06d}"


class Codes:
    """One fresh code per 30 s step for ONE user (step-up refuses a reused
    step per user; different users may share a step)."""

    def __init__(self, secret: str) -> None:
        self.secret = secret
        self.last_step = None
        self.last_code = None

    def fresh(self) -> str:
        step = int(time.time()) // 30
        if self.last_step is not None and step <= self.last_step:
            time.sleep((self.last_step + 1) * 30 - time.time() + 1.0)
        # Avoid the tail of a step: PBKDF2 runs before the code is checked.
        if 30 - time.time() % 30 < 12:
            time.sleep(30 - time.time() % 30 + 1.0)
        self.last_step = int(time.time()) // 30
        self.last_code = totp(self.secret, time.time())
        return self.last_code


def secret_from(out: str) -> Codes:
    m = re.search(r"user: totp secret ([A-Z2-7]+)", out)
    assert m, f"no totp secret line: {out[-800:]}"
    return Codes(m.group(1))


_SENTINEL = [0]


def log_tail(con) -> str:
    """Tail of the PERSISTED console log.  `log show` force-drains the tee
    queue first (lines otherwise reach the file on the idle-gated flush — a
    bare `cat` right after a command missed them) and prints the last 4 KiB,
    so it is called after EVERY command rather than once at the end.  The
    log itself contains prompt strings, so `con.run` (which stops at the
    first prompt) would cut the output short: read up to a unique sentinel
    instead (unique per call — earlier sentinels are teed into the log)."""
    _SENTINEL[0] += 1
    mark = f"LOGEND{_SENTINEL[0]:04d}x{os.getpid()}"
    start = len(con.transcript())
    con.send_line("log show console")
    con.send_line(f"echo {mark}")
    con.expect(rf"(?m)^{mark}\s*$", 120)
    con.expect(PROMPT, 60)
    return con.transcript()[start:]
