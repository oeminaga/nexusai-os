#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 AI VOBIS LLC and Okyaz Eminaga
"""NXSS 1 conformance check: plays the NexusAI host against a sensor and
reports, item by item, whether the sensor follows the standard
(docs/architecture/nxss-sensor-protocol.md, section 12).

    python3 tools/nxss_check.py --port /dev/tty.usbserial-XXXX   # a real sensor
    python3 tools/nxss_check.py --exec ./example_oximeter        # a PC build
    python3 tools/nxss_check.py --socket /tmp/sensor.sock
    python3 tools/nxss_check.py --catalog                        # list the inputs
    python3 tools/nxss_check.py --profile my_profile.json        # validate wiring steps

Configure a serial port first (`stty -f <port> 19200 raw`, Linux: `-F`).
Exit status 0 = every check passed.  Passing here is necessary, not
sufficient: the device owner still reviews a product before it ships.
"""
import argparse
import json
import os
import select
import socket
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from nxss_ref_sensor import crc32c, text_line, wire_unit  # noqa: E402

# In the standalone kit the catalog lies beside this file; in the NexusAI
# repository it is the device's own signal catalog.
DEFAULT_CATALOG = next(
    (p for p in (os.path.join(HERE, "catalog.json"),
                 os.path.join(HERE, "..", ".agents", "nexusai", "medical", "signals.json"))
     if os.path.exists(p)),
    os.path.join(HERE, "catalog.json"),
)
VERSION = 1
HELLO, DESCRIPTOR, START, STOP, DATA, STATUS = 1, 2, 3, 4, 5, 6
KINDS = {0: "numeric", 1: "group", 2: "wave"}


def frame(ty, payload=b"", seq=0):
    body = bytes([ty, seq]) + struct.pack("<H", len(payload)) + payload
    return b"NX" + body + struct.pack("<I", crc32c(body))


class Io:
    """Byte stream to the sensor with a read timeout."""

    def __init__(self, args):
        self.proc = None
        if args.exec:
            self.proc = subprocess.Popen(args.exec, shell=True, stdin=subprocess.PIPE,  # nosemgrep: python.lang.security.audit.subprocess-shell-true.subprocess-shell-true -- host developer tool; --exec is the developer's own command line
                                         stdout=subprocess.PIPE, bufsize=0)
            self.rfd, self._w = self.proc.stdout.fileno(), self.proc.stdin
            self.write = lambda b: (self._w.write(b), self._w.flush())
        elif args.socket:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(args.socket)
            self.rfd, self.write = s.fileno(), s.sendall
            self._keep = s
        else:
            fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
            self.rfd, self.write = fd, (lambda b: os.write(fd, b))

    def read(self, seconds):
        """Everything that arrives within `seconds`, as (time, bytes) chunks."""
        out, end = [], time.monotonic() + seconds
        while True:
            left = end - time.monotonic()
            if left <= 0:
                return out
            r, _, _ = select.select([self.rfd], [], [], left)
            if r:
                try:
                    b = os.read(self.rfd, 4096)
                except BlockingIOError:
                    continue
                if not b:
                    return out
                out.append((time.monotonic(), b))

    def close(self):
        if self.proc:
            self.proc.kill()


class Parser:
    """Both wire forms; yields (time, form, kind, fields)."""

    def __init__(self):
        self.buf = b""
        self.bad = 0

    def feed(self, t, data):
        self.buf += data
        out = []
        while True:
            i_bin, i_txt = self.buf.find(b"NX"), self.buf.find(b"$")
            # A text sentence contains "NX" right after "$": prefer text there.
            if i_txt >= 0 and (i_bin < 0 or i_txt < i_bin):
                end = self.buf.find(b"\n", i_txt)
                if end < 0:
                    self.buf = self.buf[i_txt:]
                    return out
                line = self.buf[i_txt:end].strip()
                self.buf = self.buf[end + 1:]
                m = self._text(line)
                if m:
                    out.append((t, "text") + m)
                else:
                    self.bad += 1
                continue
            if i_bin < 0:
                self.buf = self.buf[-1:]
                return out
            self.buf = self.buf[i_bin:]
            if len(self.buf) < 6:
                return out
            n = struct.unpack("<H", self.buf[4:6])[0]
            if n > 1024 or not 1 <= self.buf[2] <= 6:
                self.buf = self.buf[1:]
                continue
            if len(self.buf) < 10 + n:
                return out
            body = self.buf[2:6 + n]
            if crc32c(body) != struct.unpack("<I", self.buf[6 + n:10 + n])[0]:
                self.bad += 1
                self.buf = self.buf[1:]
                continue
            self.buf = self.buf[10 + n:]
            out.append((t, "binary") + self._binary(body[0], body[4:]))

    @staticmethod
    def _text(line):
        if b"*" not in line:
            return None
        body = line[1:line.rindex(b"*")].decode("ascii", "replace")
        if text_line(body).strip().upper() != line.upper():
            return None
        f = body.split(",")
        try:
            if f[0] == "NXI":
                return ("ident", dict(version=int(f[1]), vendor=f[2], model=f[3], serial=f[4]))
            if f[0] == "NXC":
                return ("channel", dict(channel=int(f[1]), id=f[2], unit=f[3], exp=int(f[4]),
                                        rate=int(f[5]) if len(f) > 5 else 0, kind=None))
            if f[0] == "NXE":
                return ("end", {})
            if f[0] == "NXD":
                return ("data", dict(channel=int(f[1]), values=[int(v) for v in f[2:]]))
            if f[0] == "NXS":
                return ("status", dict(channel=int(f[1]), code=int(f[2])))
        except (ValueError, IndexError):
            return None
        return ("other", dict(tag=f[0]))

    @staticmethod
    def _binary(ty, p):
        try:
            if ty == DESCRIPTOR:
                at = [1]

                def s():
                    n = p[at[0]]
                    v = p[at[0] + 1:at[0] + 1 + n].decode("ascii")
                    at[0] += 1 + n
                    return v
                d = dict(version=p[0], vendor=s(), model=s(), serial=s(), firmware=s(), channels=[])
                n = p[at[0]]
                at[0] += 1
                for _ in range(n):
                    ch = p[at[0]]
                    at[0] += 1
                    cid = s()
                    kind = p[at[0]]
                    at[0] += 1
                    unit = s()
                    exp, rate, fmt = struct.unpack("<bHB", p[at[0]:at[0] + 4])
                    at[0] += 4
                    d["channels"].append(dict(channel=ch, id=cid, unit=unit, exp=exp, rate=rate,
                                              kind=KINDS.get(kind, "?"), fmt=fmt))
                return ("descriptor", d)
            if ty == STATUS:
                return ("status", dict(channel=p[0], code=p[1]))
            if ty == DATA:
                ch, _t, n = struct.unpack("<BIH", p[:7])
                rest = p[7:]
                w = len(rest) // n if n else 0
                vals = [int.from_bytes(rest[i * w:(i + 1) * w], "little", signed=True) for i in range(n)]
                return ("data", dict(channel=ch, values=vals, width=w))
        except (IndexError, struct.error, UnicodeDecodeError, ZeroDivisionError):
            return ("malformed", dict(type=ty))
        return ("other", dict(type=ty))


class Report:
    def __init__(self):
        self.failed = 0

    def item(self, ok, text, detail=""):
        self.failed += 0 if ok else 1
        print(f"  {'PASS' if ok else 'FAIL'}  {text}" + (f"  ({detail})" if detail else ""))
        return ok


def collect(io, parser, seconds):
    out = []
    for t, data in io.read(seconds):
        out.extend(parser.feed(t, data))
    return out


def get_description(io, parser):
    """Say hello in both forms; return (form, description, seconds) or None."""
    t0 = time.monotonic()
    io.write(frame(HELLO, bytes([VERSION])) + text_line(f"NXH,{VERSION}"))
    desc, form, end = None, None, t0 + 2.0
    pending = None
    while time.monotonic() < end:
        for t, f, kind, d in collect(io, parser, 0.1):
            if kind == "descriptor":
                return f, d, t - t0
            if kind == "ident":
                pending, form = dict(d, firmware="", channels=[]), f
            elif kind == "channel" and pending is not None:
                pending["channels"].append(d)
            elif kind == "end" and pending is not None:
                return form, pending, t - t0
    return None


def check_description(rep, d, catalog):
    rep.item(d["version"] == VERSION, "description states version 1", f"got {d['version']}")
    for k in ("vendor", "model", "serial"):
        v = d[k]
        rep.item(0 < len(v) <= 32 and "," not in v and v.isprintable(), f"{k} is 1-32 printable characters, no comma", repr(v))
    chans = d["channels"]
    rep.item(1 <= len(chans) <= 32, "1 to 32 channels", str(len(chans)))
    rep.item(len({c["channel"] for c in chans}) == len(chans), "channel numbers are unique")
    rep.item(len({c["id"] for c in chans}) == len(chans), "no input is fed by two channels")
    for c in chans:
        sig = catalog.get(c["id"])
        if not rep.item(sig is not None, f"channel {c['channel']}: input '{c['id']}' is in the catalog"):
            continue
        if c["kind"] is None:  # text: the host takes the kind from the catalog
            c["kind"] = sig["kind"]
        rep.item(c["kind"] == sig["kind"], f"  kind matches the catalog ({sig['kind']})", c["kind"])
        want = wire_unit(sig["unit"])
        rep.item(c["unit"] == want, f"  unit matches the catalog ('{want}')", repr(c["unit"]))
        rep.item(-6 <= c["exp"] <= 6, "  scale exponent within -6..6", str(c["exp"]))
        if sig["kind"] == "wave":
            rep.item(c["rate"] == sig.get("rate_hz"), f"  wave rate matches the catalog ({sig.get('rate_hz')} Hz)", str(c["rate"]))


def run(args):
    with open(args.catalog_file) as fh:
        catalog = {s["id"]: s for s in json.load(fh)["signals"]}
    io, parser, rep = Io(args), Parser(), Report()
    try:
        print("1. Before hello")
        quiet = collect(io, parser, 1.0)
        rep.item(not quiet, "silent until the host says hello", f"{len(quiet)} message(s) sent unasked")

        print("2. Hello and description")
        got = get_description(io, parser)
        if not rep.item(got is not None, "answers hello with a description"):
            print("\nNo description: check wiring (TX/RX), baud (19200 8N1) and that the\n"
                  "sensor finds a '$' sentence after other bytes.  Nothing else can be checked.")
            return 1
        form, desc, took = got
        print(f"     {desc['vendor']} {desc['model']} serial {desc['serial']}, {form} form, "
              f"{len(desc['channels'])} channel(s)")
        rep.item(took <= 0.5, "description arrives within 500 ms", f"{took * 1000:.0f} ms")
        check_description(rep, desc, catalog)
        chans = {c["channel"]: c for c in desc["channels"]}

        print("3. Before start")
        early = [m for m in collect(io, parser, 0.7) if m[2] in ("data", "status")]
        rep.item(not early, "no data or status before start", f"{len(early)} message(s)")

        print("4. Streaming")
        io.write(frame(START) if form == "binary" else text_line("NXG"))
        t_start = time.monotonic()
        msgs = collect(io, parser, 4.0)
        dur = time.monotonic() - t_start
        ok_state, first_bad, counts, samples = {}, [], {}, {}
        for t, _f, kind, d in msgs:
            if kind == "status":
                if d["channel"] != 255:
                    ok_state[d["channel"]] = d["code"] in (0, 4)
            elif kind == "data":
                ch = d["channel"]
                if ch not in ok_state and ch not in first_bad:
                    first_bad.append(ch)
                counts[ch] = counts.get(ch, 0) + 1
                samples[ch] = samples.get(ch, 0) + len(d["values"])
        rep.item(set(chans) <= set(ok_state), "a status for every channel after start",
                 f"missing: {sorted(set(chans) - set(ok_state))}" if set(chans) - set(ok_state) else "")
        rep.item(not first_bad, "status comes before the first value of each channel",
                 f"channels {first_bad}" if first_bad else "")
        rep.item(all(m[3].get("channel") in chans or m[3].get("channel") == 255 for m in msgs if m[2] in ("data", "status")),
                 "only described channels are used")
        gaps = [b[0] - a[0] for a, b in zip(msgs, msgs[1:])]
        rep.item(msgs and max(gaps, default=0) <= 1.5, "at least one message per second", f"longest gap {max(gaps, default=dur):.2f} s")
        for ch, c in sorted(chans.items()):
            sig = catalog.get(c["id"])
            if sig is None or not ok_state.get(ch):
                continue
            n = counts.get(ch, 0)
            if sig["kind"] == "numeric":
                rep.item(n >= int(dur) - 1, f"{c['id']}: at least one value per second", f"{n} in {dur:.1f} s")
            elif sig["kind"] == "group":
                parts = len(sig.get("parts", []))
                bad = [m for m in msgs if m[2] == "data" and m[3]["channel"] == ch and len(m[3]["values"]) != parts]
                rep.item(not bad, f"{c['id']}: every message carries {parts} parts")
            else:
                rate = samples.get(ch, 0) / dur
                rep.item(abs(rate - sig["rate_hz"]) <= 0.15 * sig["rate_hz"], f"{c['id']}: samples arrive at the declared rate",
                         f"{rate:.0f} Hz measured, {sig['rate_hz']} Hz declared")
                big = [m for m in msgs if m[2] == "data" and m[3]["channel"] == ch and len(m[3]["values"]) > 256]
                rep.item(not big, f"{c['id']}: at most 256 samples per message")
        rep.item(parser.bad == 0, "every frame or line passes its check", f"{parser.bad} bad")

        print("5. Stop")
        io.write(frame(STOP) if form == "binary" else text_line("NXP"))
        collect(io, parser, 0.4)  # what was already on the wire
        after = [m for m in collect(io, parser, 1.2) if m[2] in ("data", "status")]
        rep.item(not after, "silent after stop", f"{len(after)} message(s)")

        print("6. Hello again")
        again = get_description(io, parser)
        same = again is not None and all(again[1][k] == desc[k] for k in ("vendor", "model", "serial")) and \
            [c["id"] for c in again[1]["channels"]] == [c["id"] for c in desc["channels"]]
        rep.item(same, "the same description again (the host reconnects on this)")
        quiet = [m for m in collect(io, parser, 0.7) if m[2] in ("data", "status")]
        rep.item(not quiet, "a new hello stops streaming until the next start")
    finally:
        io.close()
    print(f"\n{'PASS' if rep.failed == 0 else 'FAIL'}: {rep.failed} check(s) failed")
    return 0 if rep.failed == 0 else 1


# ── sensor profiles: the same rules as the device (sensor_profile.rs) ───────
# Held to the Rust parser by tests/fixtures/sensor_profile/ (make test-nxss-kit
# in the kit, the host tests in the repository).

def _printable(s):
    return isinstance(s, str) and all(0x20 <= ord(c) < 0x7F for c in s)


def _short(v, key, maxlen):
    s = v.get(key) if isinstance(v, dict) else None
    return s if isinstance(s, str) and 0 < len(s) <= maxlen and _printable(s) else None


def validate_profiles(text):
    """Return (code, index) for the first problem, or None if the file is valid."""
    import re
    try:
        root = json.loads(text)
    except ValueError:
        return ("bad-json", None)
    if not isinstance(root, list):
        return ("not-an-array", None)
    if len(root) > 64:
        return ("too-many", None)
    seen_id, seen_prod = set(), set()
    for i, v in enumerate(root):
        if not isinstance(v, dict):
            return ("not-an-object", i)
        pid = _short(v, "id", 24)
        if pid is None or not re.fullmatch(r"[a-z0-9_]+", pid):
            return ("bad-id", i)
        if pid in seen_id:
            return ("duplicate-id", i)
        seen_id.add(pid)
        if _short(v, "label", 60) is None:
            return ("bad-label", i)
        vendor, model = _short(v, "vendor", 32), _short(v, "model", 32)
        if vendor is None:
            return ("bad-vendor", i)
        if model is None:
            return ("bad-model", i)
        if "," in vendor or "," in model:
            return ("comma-in-name", i)
        if (vendor, model) in seen_prod:
            return ("duplicate-product", i)
        seen_prod.add((vendor, model))
        steps = v.get("steps")
        if not isinstance(steps, list) or not 1 <= len(steps) <= 8:
            return ("bad-steps", i)
        for s in steps:
            if not (isinstance(s, str) and 0 < len(s) <= 200 and _printable(s)):
                return ("bad-step", i)
        review = v.get("review")
        if not isinstance(review, dict):
            return ("bad-review", i)
        if len(review) == 2:
            signer, date = _short(review, "signer", 80), _short(review, "date", 10)
            if signer is None or date is None or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", date):
                return ("bad-review", i)
        elif len(review) != 0:
            return ("bad-review", i)
    return None


def check_profile_file(path):
    with open(path, encoding="utf-8") as fh:
        text = fh.read()
    problem = validate_profiles(text)
    if problem is None:
        reviewed = [p["id"] for p in json.loads(text) if p.get("review")]
        print(f"profile file OK ({len(json.loads(text))} profile(s); reviewed: {', '.join(reviewed) or 'none'})")
        print("A profile only counts once the device owner has reviewed and signed it; send it for review.")
        return 0
    code, idx = problem
    where = "the file" if idx is None else f"entry {idx + 1}"
    print(f"profile file INVALID: {code} in {where}")
    return 1


def print_catalog(path):
    with open(path) as fh:
        sigs = json.load(fh)["signals"]
    print("Units are shown as a sensor must send them (ASCII: deg for the degree\n"
          "sign, u for micro, 1 for no unit).\n")
    print(f"{'input id':<18}{'kind':<9}{'unit':<10}{'wave rate / range or group parts'}")
    for s in sigs:
        if s["kind"] not in ("numeric", "group", "wave"):
            continue
        extra = ""
        if s["kind"] == "wave":
            extra = f"{s['rate_hz']} Hz, range {s['range'][0]}..{s['range'][1]}"
        elif s["kind"] == "group":
            extra = ", ".join(s.get("parts", []))
        print(f"{s['id']:<18}{s['kind']:<9}{wire_unit(s['unit']):<10}{extra}")


def main():
    ap = argparse.ArgumentParser(description="NXSS 1 sensor conformance check")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--port", help="serial device, already configured with stty")
    g.add_argument("--socket", help="unix socket")
    g.add_argument("--exec", help="command of a PC build that talks on stdin/stdout")
    g.add_argument("--catalog", action="store_true", help="list the inputs a sensor can feed")
    g.add_argument("--profile", help="validate a sensor profile file (wiring steps for the wizard)")
    ap.add_argument("--catalog-file", default=DEFAULT_CATALOG)
    a = ap.parse_args()
    if a.catalog:
        print_catalog(a.catalog_file)
        return 0
    if a.profile:
        return check_profile_file(a.profile)
    return run(a)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (BrokenPipeError, FileNotFoundError, ConnectionError) as e:
        print(f"nxss_check: lost the connection to the sensor ({e}); is the port or program right?")
        sys.exit(2)
