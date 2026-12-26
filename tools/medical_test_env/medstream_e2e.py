#!/usr/bin/env python3
"""QEMU gate for the Python message channels on the medical listeners.

Driven by run_e2e.sh with E2E_MEDSTREAM=1 (`make test-medstream`): the
kernel is already booted with a serial FIFO and host port forwards.  This
script types console lines into the guest, runs small device Python scripts
that use mllp.open() / ieee11073.open() / dicom.open(), and talks to the
listeners from the host over mutual TLS with the e2e test certificates.

What it proves (design: docs/superpowers/specs/
2026-12-06-medical-stream-python-design.md):
  1. switch off: open() refused; the MLLP ACK is AA (no reader: since
     2026-12-12 the listener reads the ORU^R01 in full and keeps it in RAM,
     so the test message carries an OBR)
  2. `medstream enable` needs the Admin sign-in; status shows the switch
  3. echo: script gets the HL7 message + peer fingerprint, the host gets AA
     only then; script reply arrives MLLP-framed; a second send before the
     host's ACK is EAGAIN; the host's ACK is delivered, not answered
  4. a 60 KiB script message arrives intact (split across TLS records)
  5. nobody takes the message: AE "Receiver busy" after the hold; a script
     stopped with Ctrl-C mid-hold gives the same
  5b. three messages sent without waiting: the script gets all, each is AA
  5c. two messages of exactly 4 MiB, one after the other, reach the script
     byte for byte; one byte more is AR "Message too large" and the script
     sees nothing of it, only the next message
  5d. the Python heap is full: recv() raises MemoryError, the message is kept
     and taken once there is room; never taken, the sender gets AE
  5e. the kernel heap is short (`fault inject heap-hold`): a message with no
     room closes its connection, unanswered, and nothing else; a 4 MiB message
     with room for one copy only is delivered (a second copy was a panic)
  6. a client without a certificate never reaches the script
  7. IEEE 11073: one PRST APDU is delivered; the RORS is unchanged
  7b. fhir.open(): refused with the switches off; an admission and an 11073
     report each give one notice (types and ids, no value) and fhir.kept()
     reads what they name, with REMOTE FHIR reads switched off
  8. DICOM: open() attaches, nothing to read, send is refused
  8b. with a DICOM, an HL7 and an 11073 peer, the agent reports connections and
     counts; received patient data is refused to it
  9. an agent-origin script (test verb `fault as-agent`) is refused
 10. the PHI marker in the HL7 payload never appears on the console

Not covered here: reboot persistence of the switch (host-tested parser) and
a C-STORE delivering a DICOM notice (clients.py has had a C-STORE client
since 2026-12-12; this scenario does not use it yet).
"""

from __future__ import annotations

import argparse
import hashlib
import os
import pathlib
import re
import ssl
import struct
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import clients  # noqa: E402  (the e2e TLS helpers and protocol builders)

SB, EB, CR = 0x0B, 0x1C, 0x0D
MARKER = "ZZMARKERPHI"
# KiB `heap-hold` leaves for section 5e.
HOLD_ONE_COPY = 8704
PW = "Lab-Bench-Passw0rd!"
HOST_HL7 = (
    "MSH|^~\\&|HOST|LAB|NEXUS|DEV|20261206120000||ORU^R01|C1|P|2.5\r"
    f"PID|1||{MARKER}\r"
    # 2026-12-12: with no reader attached the listener now reads ORU^R01 as a
    # result message, and one without an OBR is AE "Required segment missing".
    "OBR|1|||T^test\r"
).encode()
LAB_HL7 = (
    "MSH|^~\\&|HOST|LAB|NEXUS|DEV|20261206120500||ORU^R01|C77|P|2.5\r"
    f"PID|1||{MARKER}\r"
    "OBR|1|||T^test\r"
    f"OBX|1|ST|T^test||{MARKER}|||||F\r"
).encode()
ADMIT_HL7 = (
    "MSH|^~\\&|HOST|LAB|NEXUS|DEV|20261206121000||ADT^A01|F1|P|2.5\r"
    f"PID|1||{MARKER}F^^^HOSP^MR||{MARKER}^Ann||19800229|F\r"
    "PV1|1|I|ICU^2^B^MAIN||||||||||||||||V77\r"
).encode()
HOST_ACK = (
    "MSH|^~\\&|HOST|LAB|NEXUS|DEV|20261206120001||ACK|A1|P|2.5\rMSA|AA|R1\r"
).encode()

# ── device scripts ──────────────────────────────────────────────────────────

MS_OPEN = """\
import mllp
try:
    ch = mllp.open()
    print('MS open ok')
    ch.close()
except Exception as e:
    print('MS open refused')
"""

# Echo: one message in, a reply, a too-early second send, the host's ACK,
# then a large message.  BIG is deterministic so the host can hash it.
MS_ECHO = """\
import mllp
ch = mllp.open()
print('MS ready')
m = ch.recv(timeout=40)
print('MS got len=%d peer=%s' % (len(m.data), m.peer))
ch.send(m.conn, b'MSH|^~\\\\&|NEXUS|DEV|HOST|LAB|20261206||ORU^R01|R1|P|2.5\\rOBX|1|ST|X||hello\\r')
try:
    ch.send(m.conn, b'MSH|x')
    print('MS second sent')
except OSError as e:
    print('MS second errno=%d' % e.args[0])
a = ch.recv(timeout=40)
print('MS ack len=%d isack=%d' % (len(a.data), 1 if b'|ACK|' in a.data else 0))
big = b'MSH|^~\\\\&|NEXUS|DEV|HOST|LAB|20261206||ORU^R01|R2|P|2.5\\rOBX|1|ST|X||' + b'0123456789abcdef' * 3750 + b'\\r'
ch.send(m.conn, big)
print('MS big len=%d' % len(big))
b = ch.recv(timeout=40)
print('MS ack2 %d' % (1 if b is not None else 0))
print('MS peers=%d' % len(ch.peers()))
ch.close()
print('MS done')
"""

MS_HOLD = """\
import mllp, time
ch = mllp.open()
print('MS hold ready')
time.sleep(14)
ch.close()
print('MS hold done')
"""

MS_THREE = """\
import mllp, time
ch = mllp.open()
print('MS three ready')
time.sleep(1)
ids = []
for _ in range(3):
    m = ch.recv(timeout=20)
    ids.append(str(m.data.split(b'|')[9], 'ascii') if m else 'none')
    time.sleep(0.5)
print('MS three got=' + ','.join(ids))
print('MS three done')
time.sleep(1)
ch.close()
"""

MS_LARGE = """\
import mllp, hashlib, binascii
ch = mllp.open()
print('MS large ready')
for n in range(3):
    m = ch.recv(timeout=300)
    if m is None:
        print('MS large %d none' % n)
        break
    h = str(binascii.hexlify(hashlib.sha256(m.data).digest()), 'ascii')
    print('MS large %d len=%d sha=%s.' % (n, len(m.data), h))
    m = None
ch.close()
print('MS large done')
"""

# `fill` leaves no block of 64 KiB in the Python heap.
MS_LOW = """\
import mllp, gc, time, hashlib, binascii
def fill():
    hog = []
    n = 1 << 20
    while n >= 1 << 16:
        try:
            hog.append(bytearray(n))
        except MemoryError:
            n >>= 1
    return hog
def take(ch, tag):
    errs = 0
    while True:
        try:
            m = ch.recv(timeout=60 if tag == 'a' else 8)
            break
        except MemoryError:
            errs += 1
            if errs == 1:
                print('MS low %s MemoryError' % tag)
            if tag == 'a':
                return
            time.sleep(0.2)
    if m is None:
        print('MS low %s none errs=%d.' % (tag, errs))
        return
    h = str(binascii.hexlify(hashlib.sha256(m.data).digest()), 'ascii')
    print('MS low %s len=%d sha=%s.' % (tag, len(m.data), h))
ch = mllp.open()
hog = fill()
print('MS low ready')
take(ch, 'a')
hog = None
gc.collect()
take(ch, 'b')
hog = fill()
print('MS low full again')
take(ch, 'c')
hog = None
gc.collect()
print('MS low free again')
take(ch, 'd')
ch.close()
print('MS low done')
"""

MS_ONE = """\
import mllp, hashlib, binascii
ch = mllp.open()
print('MS one ready')
m = ch.recv(timeout=60)
h = str(binascii.hexlify(hashlib.sha256(m.data).digest()), 'ascii')
print('MS one len=%d sha=%s.' % (len(m.data), h))
ch.close()
print('MS one done')
"""

MS_NONE = """\
import mllp
ch = mllp.open()
print('MS none ready')
m = ch.recv(timeout=6)
print('MS none got=%d' % (0 if m is None else 1))
ch.close()
"""

MS_PHD = """\
import ieee11073
ch = ieee11073.open()
print('MS phd ready')
m = ch.recv(timeout=40)
print('MS phd len=%d tag=%02x%02x peer=%d' % (len(m.data), m.data[0], m.data[1], len(m.peer)))
try:
    ch.send(m.conn, b'\\xe2\\x00\\x00\\x02\\x00\\x00')
    print('MS phd aarq sent')
except OSError as e:
    print('MS phd aarq errno=%d' % e.args[0])
ch.send(m.conn, b'\\xe7\\x00\\x00\\x04\\xaa\\xbb\\xcc\\xdd')
print('MS phd sent')
for _ in range(10):
    ch.recv(timeout=0.1)
ch.close()
"""

MS_FHIR = """\
import fhir
try:
    ch = fhir.open()
except OSError as e:
    print('MS fhir refused')
    raise SystemExit
print('MS fhir ready')
for n in range(2):
    got = ch.recv(timeout=40) or []
    print('MS fhir notice %d: %s' % (n, ' '.join(c['event'] + '/' + c['resourceType'] for c in got)))
    for c in got:
        r = fhir.kept(c['resourceType'], c['id'])
        ok = r is not None and r['id'] == c['id']
        print('MS fhir read %s %s' % (c['resourceType'], ok), r.get('gender'), r.get('valueQuantity', {}).get('value'))
print('MS fhir none %s' % fhir.kept('Patient', 'p-0'))
print('MS fhir total %s' % fhir.kept('Patient')['total'])
print('MS fhir dropped %d' % ch.status()['dropped'])
ch.close()
print('MS fhir done')
"""

MS_STORE = """\
import dicom, os
try:
    print('MS store kept %d' % len(dicom.stored()))
except OSError:
    print('MS store kept refused')
try:
    print('MS store list %d' % len(os.listdir('/rec/dicom')))
except OSError:
    print('MS store list refused')
try:
    open('/rec/dicom/t.dcm', 'rb').read(4)
    print('MS store open ok')
except OSError:
    print('MS store open refused')
"""

MS_DICOM = """\
import dicom
ch = dicom.open()
print('MS dicom ready')
m = ch.recv(timeout=1)
print('MS dicom got=%d' % (0 if m is None else 1))
try:
    ch.send(0, b'x')
    print('MS dicom sent')
except OSError as e:
    print('MS dicom send errno=%d' % e.args[0])
ch.close()
"""


class Guest:
    def __init__(self, fifo_in: str, serial_log: str) -> None:
        self.w = open(fifo_in, "wb", buffering=0)
        self.log = pathlib.Path(serial_log)

    def mark(self) -> int:
        return self.log.stat().st_size

    def since(self, mark: int) -> str:
        with self.log.open("rb") as f:
            f.seek(mark)
            return f.read().decode("utf-8", "replace")

    def send(self, line: str) -> None:
        self.w.write(line.encode() + b"\n")

    def ctrl_c(self) -> None:
        self.w.write(b"\x03")

    def wait(self, needle: str, timeout: float, mark: int) -> str:
        end = time.time() + timeout
        while time.time() < end:
            text = self.since(mark)
            # A script's last line comes before the prompt; a command typed
            # in between loses its first characters.
            if needle in text and (not needle.endswith(" done") or "% " in text.split(needle, 1)[1]):
                return text
            time.sleep(0.2)
        raise TimeoutError(f"guest: no '{needle}' within {timeout:.0f}s; saw: {self.since(mark)[-600:]!r}")

    def run(self, line: str, needle: str, timeout: float = 30) -> str:
        m = self.mark()
        self.send(line)
        return self.wait(needle, timeout, m)

    def put_script(self, path: str, source: str) -> None:
        """Type a script with write/append.  Chunks start at an escaped
        newline so no chunk begins or ends with a space the console would
        trim."""
        escaped = source.replace("\\", "\\\\").replace("\n", "\\n")
        chunks: list[str] = []
        cur = ""
        for piece in escaped.split("\\n"):
            part = piece + "\\n"
            if cur and len(cur) + len(part) > 180:
                chunks.append(cur)
                cur = ""
            cur += part
        if cur:
            chunks.append(cur)
        # A chunk that would start with indentation is glued to the escaped
        # newline of the previous one instead.
        fixed: list[str] = []
        for c in chunks:
            if fixed and c.startswith(" "):
                prev = fixed.pop()
                fixed.append(prev[:-2])
                c = "\\n" + c
            fixed.append(c)
        for i, c in enumerate(fixed):
            m = self.mark()
            self.send(f"{'write' if i == 0 else 'append'} {path} {c}")
            time.sleep(0.5)
            text = self.since(m)
            if "usage" in text or "invalid" in text or "denied" in text:
                raise RuntimeError(f"guest: could not write {path}: {text!r}")


def framed(payload: bytes) -> bytes:
    return bytes([SB]) + payload + bytes([EB, CR])


def large_hl7(ctrl: str, size: int) -> bytes:
    """A result of exactly `size` bytes, like one with an embedded PDF."""
    head = HOST_HL7.replace(b"|C1|", b"|%s|" % ctrl.encode()) + b"OBX|9|ED|PDF||^AP^^Base64^"
    fill = b"".join(hashlib.sha256(b"%s%d" % (ctrl.encode(), i)).hexdigest().encode()
                    for i in range((size - len(head)) // 64 + 1))
    return head + fill[:size - len(head) - 1] + b"\r"


def read_frame(tls: ssl.SSLSocket, timeout: float) -> bytes:
    tls.settimeout(timeout)
    buf = b""
    while not buf.endswith(bytes([EB, CR])):
        chunk = tls.recv(16384)
        if not chunk:
            break
        buf += chunk
    if len(buf) < 3 or buf[0] != SB:
        raise clients.CheckFailed(f"not an MLLP frame: {buf[:40]!r}")
    return buf[1:-2]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--fifo-in", required=True)
    ap.add_argument("--serial-log", required=True)
    ap.add_argument("--mllp-port", type=int, required=True)
    ap.add_argument("--phd-port", type=int, required=True)
    ap.add_argument("--dicom-port", type=int, required=True)
    ap.add_argument("--fhir-port", type=int, default=0)
    ap.add_argument("--state-dir", required=True)
    ap.add_argument("--server-cert", required=True)
    args = ap.parse_args()

    state = pathlib.Path(args.state_dir)
    clients.SERVER_CERT = pathlib.Path(args.server_cert)
    cert, key = state / "client.crt", state / "client.key"
    host = "127.0.0.1"
    g = Guest(args.fifo_in, args.serial_log)
    suite = clients.Suite("medstream")
    start_mark = g.mark()

    def mllp_conn() -> ssl.SSLSocket:
        return clients.connect(host, args.mllp_port, clients.make_ctx(cert, key))

    try:
        print("== medstream: setup ==")
        g.run(f"user add lab admin {PW}", "", 5)
        time.sleep(3)
        g.send(f"user confirm lab {PW} 000000")
        time.sleep(3)
        for path, src in (
            ("/var/ms_open.py", MS_OPEN),
            ("/var/ms_echo.py", MS_ECHO),
            ("/var/ms_hold.py", MS_HOLD),
            ("/var/ms_three.py", MS_THREE),
            ("/var/ms_large.py", MS_LARGE),
            ("/var/ms_low.py", MS_LOW),
            ("/var/ms_one.py", MS_ONE),
            ("/var/ms_none.py", MS_NONE),
            ("/var/ms_phd.py", MS_PHD),
            ("/var/ms_dicom.py", MS_DICOM),
            ("/var/ms_fhir.py", MS_FHIR),
        ):
            g.put_script(path, src)

        print("== medstream: 1 switch off ==")
        out = g.run("python run /var/ms_open.py", "MS open", 60)
        suite.check("open() refused while the switch is off", "MS open refused" in out, out[-200:])
        out = g.run("python run /var/ms_fhir.py", "MS fhir re", 60)
        suite.check("fhir.open() refused while both switches are off", "MS fhir refused" in out, out[-200:])
        with mllp_conn() as tls:
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 15)
        suite.check("no reader: ACK is AA / Message accepted", b"MSA|AA" in ack and b"Message accepted" in ack, repr(ack[:120]))

        print("== medstream: 2 operator switch ==")
        out = g.run("medstream enable mllp", "medstream enable", 10)
        suite.check("enable without sign-in is refused", "sign-in required" in out, out[-200:])
        # Wait for the refusal itself: read late, it is taken for the next answer.
        out = g.run("medstream enable mllp --by lab WrongPassw0rd! 000000", "medstream enable: ", 60)
        suite.check("enable with a wrong password is refused", "medstream enable: ok" not in out, out[-200:])
        out = g.run(f"medstream enable mllp --by lab {PW} 000000", "medstream enable: ", 30)
        suite.check("enable with Admin sign-in", "medstream enable: ok (mllp)" in out, out[-200:])
        out = g.run("medstream status", "dicom", 10)
        suite.check("status shows mllp on, others off",
                    any(l.startswith("mllp") and " on " in l for l in out.splitlines())
                    and any(l.startswith("dicom") and " off" in l for l in out.splitlines()), out[-300:])

        if args.fhir_port:
            print("== medstream: 2b remote FHIR reads of kept patient data ==")
            ctx = clients.make_ctx(cert, key)

            def fhir_status() -> str:
                return clients.fhir_get(host, args.fhir_port, "/fhir/Patient", ctx)[0]

            # The test image is staged with this switch on (provision.py).
            st = fhir_status()
            suite.check("fhir switch on (staged): scoped client reads -> 200", " 200" in st, st)
            out = g.run("medstream disable fhir", "medstream disable", 10)
            suite.check("disable fhir without sign-in is refused", "sign-in required" in out, out[-200:])
            out = g.run(f"medstream disable fhir --by lab {PW} 000000", "medstream disable: ", 30)
            suite.check("disable fhir with Admin sign-in", "medstream disable: ok (fhir)" in out, out[-200:])
            st = fhir_status()
            suite.check("fhir switch off: the same scoped client gets 403", " 403" in st, st)
            out = g.run("medstream status", "fhir", 10)
            suite.check("status shows fhir off",
                        any(l.startswith("fhir") and " off" in l for l in out.splitlines()), out[-300:])
            out = g.run(f"medstream enable fhir --by lab {PW} 000000", "medstream enable: ", 30)
            suite.check("enable fhir with Admin sign-in", "medstream enable: ok (fhir)" in out, out[-200:])
            st = fhir_status()
            suite.check("fhir switch on again -> 200", " 200" in st, st)
            # A search carries a name in its request target: the event log
            # names the route only.
            st = clients.fhir_get(host, args.fhir_port, "/fhir/Patient?name=Uniquename7", ctx)[0]
            suite.check("patient search by name -> 200", " 200" in st, st)
            g.run("write /var/ms_logend ENDOFLOG", "", 5)
            time.sleep(3.0)
            m = g.mark()
            g.send("log show event 80")
            g.send("cat /var/ms_logend")
            out = g.wait("ENDOFLOG\r", 60, m)
            suite.check("the event log names the FHIR route (control)", "/fhir/Patient" in out, out[-300:])
            suite.check("the searched name is not in the event log", "Uniquename7" not in out, "")

        print("== medstream: 3+4 echo, lock-step, large send ==")
        m = g.mark()
        g.send("python run /var/ms_echo.py")
        g.wait("MS ready", 60, m)
        with mllp_conn() as tls:
            t0 = time.time()
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 20)
            suite.check("reader attached: AA once the script took it", b"MSA|AA" in ack, repr(ack[:120]))
            out = g.wait("MS got len=", 20, m)
            line = [l for l in out.splitlines() if "MS got len=" in l][-1]
            suite.check("script got the whole message", f"len={len(HOST_HL7)} " in line, line)
            peer = line.split("peer=")[-1].strip()
            suite.check("peer is a 64-hex fingerprint", len(peer) == 64 and all(c in "0123456789abcdef" for c in peer), peer)
            reply = read_frame(tls, 20)
            suite.check("script reply arrives MLLP-framed", reply.startswith(b"MSH|") and b"|R1|" in reply and b"hello" in reply, repr(reply[:80]))
            out = g.wait("MS second", 20, m)
            suite.check("second send before the ACK is EAGAIN", "MS second errno=11" in out, out[-200:])
            tls.sendall(framed(HOST_ACK))
            out = g.wait("MS ack len=", 20, m)
            suite.check("the host's ACK is delivered to the script", "isack=1" in out, out[-200:])
            big = read_frame(tls, 60)
            expect = (b"MSH|^~\\&|NEXUS|DEV|HOST|LAB|20261206||ORU^R01|R2|P|2.5\rOBX|1|ST|X||"
                      + b"0123456789abcdef" * 3750 + b"\r")
            suite.check("no ACK was sent for the host's ACK (next frame is the big message)", b"|R2|" in big[:80], repr(big[:80]))
            suite.check("60 KiB script message intact",
                        hashlib.sha256(big).digest() == hashlib.sha256(expect).digest(),
                        f"got {len(big)} bytes, want {len(expect)}")
            tls.sendall(framed(HOST_ACK.replace(b"|A1|", b"|A2|").replace(b"|R1", b"|R2")))
            out = g.wait("MS done", 60, m)
            suite.check("script saw the second ACK and one connected peer", "MS ack2 1" in out and "MS peers=1" in out, out[-200:])
            _ = t0

        print("== medstream: 5 nobody takes the message ==")
        m = g.mark()
        g.send("python run /var/ms_hold.py")
        g.wait("MS hold ready", 60, m)
        with mllp_conn() as tls:
            t0 = time.time()
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 20)
            dt = time.time() - t0
        suite.check("held, not taken: AE / Receiver busy", b"MSA|AE" in ack and b"Receiver busy" in ack, repr(ack[:120]))
        suite.check("…after the hold time (about 5 s)", 3.5 <= dt <= 10, f"{dt:.1f}s")
        g.wait("MS hold done", 40, m)

        m = g.mark()
        g.send("python run /var/ms_hold.py")
        g.wait("MS hold ready", 60, m)
        with mllp_conn() as tls:
            tls.sendall(framed(HOST_HL7))
            time.sleep(1.5)
            t0 = time.time()
            g.ctrl_c()
            ack = read_frame(tls, 20)
            dt = time.time() - t0
        suite.check("script stopped with Ctrl-C mid-hold: AE / Receiver busy", b"MSA|AE" in ack and b"Receiver busy" in ack, repr(ack[:120]))
        suite.check("…at once, not after the hold time", dt < 3.0, f"{dt:.1f}s")
        time.sleep(2)
        with mllp_conn() as tls:
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 15)
        suite.check("after the script ended the listener answers AA again", b"MSA|AA" in ack, repr(ack[:120]))

        print("== medstream: 5b three messages without waiting ==")
        m = g.mark()
        g.send("python run /var/ms_three.py")
        g.wait("MS three ready", 60, m)
        ids = ["T1", "T2", "T3"]
        with mllp_conn() as tls:
            tls.sendall(b"".join(framed(HOST_HL7.replace(b"|C1|", b"|%s|" % i.encode())) for i in ids))
            tls.settimeout(20)
            acks = b""
            while acks.count(bytes([EB, CR])) < 3 and (chunk := tls.recv(16384)):
                acks += chunk
        out = g.wait("MS three done", 30, m)
        suite.check("the script got all three, in order", "MS three got=T1,T2,T3" in out, out[-200:])
        at = [acks.find(b"MSA|AA|" + i.encode()) for i in ids]
        suite.check("each was answered AA, in order", -1 not in at and at == sorted(at), repr(acks[-160:]))

        print("== medstream: 5c the size limit ==")
        limit = 4 * 1024 * 1024
        m = g.mark()
        g.send("python run /var/ms_large.py")
        g.wait("MS large ready", 60, m)
        msgs = [large_hl7("L1", limit), large_hl7("L2", limit)]
        with mllp_conn() as tls:
            for n, msg in enumerate(msgs):
                t0 = time.time()
                tls.settimeout(300)
                tls.sendall(framed(msg))
                ack = read_frame(tls, 300)
                suite.check(f"4 MiB message {n + 1}: AA", b"MSA|AA|L%d" % (n + 1) in ack, repr(ack[:160]))
                g.wait(f"MS large {n} len=", 60, m)
                want = f"MS large {n} len={limit} sha={hashlib.sha256(msg).hexdigest()}."
                time.sleep(1)
                suite.check(f"4 MiB message {n + 1} is intact in the script", want in g.since(m), g.since(m)[-200:])
                print(f"     ({time.time() - t0:.1f} s)")
            tls.settimeout(300)
            tls.sendall(framed(large_hl7("L3", limit + 1)))
            ack = read_frame(tls, 300)
            suite.check("one byte more: AR / Message too large",
                        b"MSA|AR|L3" in ack and b"Message too large" in ack, repr(ack[:160]))
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 30)
            suite.check("the same connection goes on: AA", b"MSA|AA|C1" in ack, repr(ack[:160]))
        out = g.wait("MS large done", 60, m)
        suite.check("the script got the next message, not the refused one",
                    f"MS large 2 len={len(HOST_HL7)} " in out, out[-300:])

        def told(tag: str, msg: bytes) -> str:
            return f"MS {tag} len={len(msg)} sha={hashlib.sha256(msg).hexdigest()}."

        print("== medstream: 5d the Python heap is full ==")
        m = g.mark()
        g.send("python run /var/ms_low.py")
        g.wait("MS low ready", 60, m)
        with mllp_conn() as tls:
            msg = large_hl7("M1", limit)
            tls.settimeout(60)
            tls.sendall(framed(msg))
            ack = read_frame(tls, 60)
            out = g.wait("MS low full again", 60, m)
            suite.check("no room: recv() raises MemoryError", "MS low a MemoryError" in out, out[-300:])
            suite.check("room again within the hold: AA", b"MSA|AA|M1" in ack, repr(ack[:160]))
            suite.check("the message is intact", told("low b", msg) in out, out[-300:])
            tls.settimeout(60)
            tls.sendall(framed(large_hl7("M2", limit)))
            ack = read_frame(tls, 60)
            suite.check("never room: AE / Receiver busy", b"MSA|AE|M2" in ack and b"Receiver busy" in ack, repr(ack[:160]))
            out = g.wait("MS low free again", 60, m)
            suite.check("the script never saw that message", "MS low c MemoryError" in out and "MS low c none" in out, out[-300:])
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 30)
            suite.check("the same connection goes on: AA", b"MSA|AA|C1" in ack, repr(ack[:160]))
        out = g.wait("MS low done", 60, m)
        suite.check("…and the script gets the next message", told("low d", HOST_HL7) in out, out[-300:])

        print("== medstream: 5e the kernel heap is short ==")

        def answer(msg: bytes) -> bytes:
            """The ACK, b"" when the connection closed, b"HUNG" for neither."""
            with mllp_conn() as tls:
                tls.settimeout(20)
                try:
                    tls.sendall(framed(msg))
                    return read_frame(tls, 20)
                except TimeoutError:
                    return b"HUNG"
                except (OSError, clients.CheckFailed):
                    return b""

        boot = g.mark()
        for reader in (False, True):
            who = "a reader" if reader else "no reader"
            out = g.run("fault inject heap-hold 3072", "largest_free=", 30)
            print("     " + out.split("fault: ")[-1].splitlines()[0])
            m = g.mark()
            if reader:
                g.send("python run /var/ms_one.py")
                g.wait("MS one ready", 60, m)
            ack = answer(large_hl7("K1", limit))
            suite.check(f"{who}, no room for 4 MiB: no ACK", b"MSA|" not in ack, repr(ack[:160]))
            suite.check(f"{who}, no room for 4 MiB: the sender sees the connection close", ack == b"", repr(ack[:160]))
            ack = answer(HOST_HL7)
            suite.check(f"{who}, still short: a small message gets AA", b"MSA|AA|C1" in ack, repr(ack[:160]))
            if reader:
                out = g.wait("MS one done", 60, m)
                suite.check("the script got the small message only", told("one", HOST_HL7) in out, out[-300:])
        # Room for the decoder to grow (2 + 4 MiB side by side), not for the
        # finished message twice.
        out = g.run(f"fault inject heap-hold {HOLD_ONE_COPY}", "largest_free=", 30)
        print("     " + out.split("fault: ")[-1].splitlines()[0])
        m = g.mark()
        g.send("python run /var/ms_one.py")
        g.wait("MS one ready", 60, m)
        msg = large_hl7("K2", limit - 2)
        ack = answer(msg)
        suite.check("room for one copy: AA", b"MSA|AA|K2" in ack, repr(ack[:160]))
        out = g.wait("MS one done", 60, m)
        suite.check("…and the message is intact in the script", told("one", msg) in out, out[-300:])
        g.run("fault inject heap-release", "heap-release ok", 30)
        ack = answer(large_hl7("K3", limit).replace(b"ORU^R01", b"ZZZ^Z99"))
        suite.check("memory given back: a 4 MiB message is answered AA", b"MSA|AA|K3" in ack, repr(ack[:160]))
        suite.check("the kernel did not panic", "PANIC" not in g.since(boot), g.since(boot)[-300:])

        print("== medstream: 5f a sender that is cut off is told ==")

        def cut_off(port: int, wait: float, during=None) -> tuple[bool, float]:
            """Keep sending without a certificate: (saw the close, seconds)."""
            t0 = time.time()
            done = threading.Event()

            def send() -> None:
                try:
                    with clients.connect(host, port, clients.make_ctx(None, None)) as tls:
                        tls.settimeout(wait + 30)
                        while time.time() - t0 < wait:
                            tls.sendall(b"x" * 65536)
                    return
                except TimeoutError:
                    return
                except OSError:
                    done.set()

            threading.Thread(target=send, daemon=True).start()
            if during:
                during(done)
            return done.wait(max(0.0, wait - (time.time() - t0))), time.time() - t0

        for name, port in (("MLLP", args.mllp_port), ("DICOM", args.dicom_port), ("11073", args.phd_port)):
            told_off, secs = cut_off(port, 25)
            suite.check(f"{name}: a sender without a certificate sees the close", told_off, f"{secs:.1f} s")
            print(f"     ({secs:.1f} s)")

        # The reset of an out-of-memory close is lost once: it is sent again.
        g.run("fault inject heap-hold 3072", "largest_free=", 30)
        g.run("fault inject net-lose-close 1", "net-lose-close 1", 30)
        ack = answer(large_hl7("K4", limit))
        suite.check("the first reset is lost: the sender still sees the close", ack == b"", repr(ack[:160]))
        g.run("fault inject heap-release", "heap-release ok", 30)

        # DICOM and 11073 out of memory in the middle of a message.  The
        # handshake and the association come first: they need memory too.
        def oom_peer(port: int, hello: bytes, read, msg: bytes, keep: int = 64) -> tuple[str, float]:
            with clients.connect(host, port, clients.make_ctx(cert, key)) as tls:
                tls.sendall(hello)
                read(tls)
                g.run(f"fault inject heap-hold {keep}", "largest_free=", 30)
                t0 = time.time()
                try:
                    tls.settimeout(20)
                    tls.sendall(msg)
                    got = "answer" if tls.recv(1) else "closed"
                except TimeoutError:
                    got = "HUNG"
                except OSError:
                    got = "closed"
                secs = time.time() - t0
                g.run("fault inject heap-release", "heap-release ok", 30)
                return got, secs

        # The largest messages the listeners take: their buffers grow past the
        # one free block.
        pdu = struct.pack(">BBI", 4, 0, 65536) + b"\0" * 65536
        apdu = clients.apdu(clients.APDU_PRST, b"\0" * 65535)
        for name, what, peer in (
            ("DICOM", "dicomscp", (args.dicom_port, clients.build_associate_rq_store_find(), clients.read_pdu, pdu)),
            ("11073", "ieee11073d", (args.phd_port, clients.build_aarq(), clients.read_apdu, apdu)),
        ):
            got, secs = oom_peer(*peer)
            suite.check(f"{name} out of memory: the sender sees the close at once", got == "closed" and secs < 3, f"{got} {secs:.1f} s")
            out = g.run("log show event 60 | grep alloc-oom", "% ", 30)
            suite.check(f"{name}: it was the out-of-memory close", re.search(rf"{what}.*alloc-oom", out) is not None, out[-400:])
            with clients.connect(host, peer[0], clients.make_ctx(cert, key)) as tls:
                tls.sendall(peer[1])
                suite.check(f"{name}: a new connection works", peer[2](tls)[0] in (clients.PDU_A_ASSOCIATE_AC, clients.APDU_AARE))
        rows = g.run("log show event 200 | grep rst-out-of-window", "% ", 30)
        seen_rst = len(re.findall(r"action=rst-out-of-window", rows))
        suite.check("a reset answered by a reset ends there", seen_rst == 0, f"{seen_rst} rows")
        # A refused PDU: nobody reads the rest, so it piles up in the TLS
        # session.  That buffer's growth ended in a panic until 2026-12-26.
        big = struct.pack(">BBI", 4, 0, 262138) + b"\0" * 262138
        got, secs = oom_peer(args.dicom_port, clients.build_associate_rq_store_find(), clients.read_pdu, big, 32)
        suite.check("DICOM refused PDU, no memory for the rest: the sender is told", got != "HUNG", f"{got} {secs:.1f} s")
        with clients.connect(host, args.dicom_port, clients.make_ctx(cert, key)) as tls:
            tls.sendall(clients.build_associate_rq_store_find())
            suite.check("DICOM: a new connection works after that", clients.read_pdu(tls)[0] == clients.PDU_A_ASSOCIATE_AC)
        suite.check("the kernel did not panic", "PANIC" not in g.since(boot), g.since(boot)[-300:])

        # All of them are lost until the connection is forgotten (3.5 s).
        seen = []

        def lose_all(done: threading.Event) -> None:
            time.sleep(8)
            seen.append(done.is_set())
            g.run("fault inject net-lose-close 0", "net-lose-close 0", 30)

        g.run("fault inject net-lose-close 1000000", "net-lose-close 1000000", 30)
        told_off, secs = cut_off(args.mllp_port, 45, lose_all)
        suite.check("every close is lost: the sender knows nothing yet", seen == [False], repr(seen))
        suite.check("…and data for the forgotten connection is answered with a reset", told_off, f"{secs:.1f} s")
        with mllp_conn() as tls:
            tls.sendall(framed(HOST_HL7))
            ack = read_frame(tls, 30)
        suite.check("a new connection works: AA", b"MSA|AA|C1" in ack, repr(ack[:160]))

        print("== medstream: 6 client without a certificate ==")
        m = g.mark()
        g.send("python run /var/ms_none.py")
        g.wait("MS none ready", 60, m)
        got_ack = False
        try:
            with clients.connect(host, args.mllp_port, clients.make_ctx(None, None)) as tls:
                tls.sendall(framed(HOST_HL7))
                try:
                    got_ack = b"MSA|AA" in read_frame(tls, 4)
                except (OSError, ssl.SSLError, clients.CheckFailed):
                    got_ack = False
        except (OSError, ssl.SSLError):
            got_ack = False
        out = g.wait("MS none got=", 30, m)
        suite.check("no certificate: no AA", not got_ack)
        suite.check("no certificate: the script saw nothing", "MS none got=0" in out, out[-200:])

        print("== medstream: 7 IEEE 11073 ==")
        out = g.run(f"medstream enable ieee11073 --by lab {PW} 000000", "medstream enable: ", 30)
        suite.check("enable ieee11073", "ok (ieee11073)" in out, out[-200:])
        m = g.mark()
        g.send("python run /var/ms_phd.py")
        g.wait("MS phd ready", 60, m)
        with clients.connect(host, args.phd_port, clients.make_ctx(cert, key)) as tls:
            tls.sendall(clients.build_aarq())
            choice, _ = clients.read_apdu(tls)
            suite.check("AARQ accepted", choice == clients.APDU_AARE, hex(choice))
            prst = clients.build_confirmed_scan_prst(1)
            tls.sendall(prst)
            choice, payload = clients.read_apdu(tls)
            suite.check("RORS unchanged with a reader attached",
                        choice == clients.APDU_PRST and struct.unpack(">H", payload[2:4])[0] == 1, hex(choice))
            out = g.wait("MS phd len=", 30, m)
            line = [l for l in out.splitlines() if "MS phd len=" in l][-1]
            suite.check("script got the whole PRST APDU", f"len={len(prst)} tag=e700 peer=64" in line, line)
            out = g.wait("MS phd sent", 30, m)
            suite.check("script may not send an association APDU", "MS phd aarq errno=" in out, out[-200:])
            choice, payload = clients.read_apdu(tls)
            suite.check("script-originated PRST arrives whole",
                        choice == clients.APDU_PRST and payload == bytes.fromhex("aabbccdd"),
                        f"{hex(choice)} {payload.hex()}")

        print("== medstream: 7b FHIR change notices ==")
        g.run(f"medstream disable fhir --by lab {PW} 000000", "medstream disable: ", 30)
        m = g.mark()
        g.send("python run /var/ms_fhir.py")
        g.wait("MS fhir ready", 60, m)
        with mllp_conn() as tls:
            tls.sendall(framed(ADMIT_HL7))
            ack = read_frame(tls, 15)
        suite.check("the listener still answers and keeps the admission", b"MSA|AA" in ack, repr(ack[:120]))
        g.wait("MS fhir notice 0", 30, m)
        with clients.connect(host, args.phd_port, clients.make_ctx(cert, key)) as tls:
            tls.sendall(clients.build_aarq())
            clients.read_apdu(tls)
            tls.sendall(clients.build_confirmed_scan_prst(2))
            clients.read_apdu(tls)
            out = g.wait("MS fhir done", 60, m)
        suite.check("one notice for the admission: patient and stay",
                    "notice 0: created/Patient created/Encounter" in out, out[-600:])
        suite.check("one notice for the report: two observations",
                    "notice 1: created/Observation created/Observation" in out, out[-600:])
        suite.check("every resource named can be read",
                    out.count("MS fhir read ") == 4 and " False " not in out, out[-600:])
        suite.check("the values are there: gender, 120, 80",
                    "Patient True female" in out and "None 120" in out and "None 80" in out, out[-600:])
        suite.check("an unknown id is None, a list has a total, nothing dropped",
                    "MS fhir none None" in out and re.search(r"MS fhir total [1-9]", out) is not None
                    and "MS fhir dropped 0" in out, out[-300:])
        if args.fhir_port:
            st = clients.fhir_get(host, args.fhir_port, "/fhir/Patient", clients.make_ctx(cert, key))[0]
            suite.check("remote reads stayed off all along", " 403" in st, st)
        g.run(f"medstream enable fhir --by lab {PW} 000000", "medstream enable: ", 30)
        out = g.run("fault as-agent python run /var/ms_fhir.py", "MS fhir re", 60)
        suite.check("an agent's script gets no notices", "MS fhir refused" in out, out[-200:])

        print("== medstream: 8 DICOM ==")
        out = g.run(f"medstream enable dicom --by lab {PW} 000000", "medstream enable: ", 30)
        suite.check("enable dicom", "ok (dicom)" in out, out[-200:])
        out = g.run("python run /var/ms_dicom.py", "MS dicom send", 60)
        suite.check("dicom.open() attaches, nothing waiting, send refused",
                    "MS dicom ready" in out and "MS dicom got=0" in out and "MS dicom send errno=1" in out, out[-300:])

        print("== medstream: 8b the agent reports connected devices ==")
        # 2026-12-22: real peers, then the agent.  It may say that a device is
        # connected and how much arrived, never what arrived.
        # The DICOM reader script has ended, so a store is kept by the listener.
        sop = clients.E2E_SOP_SHORT
        obj = clients.build_sc_object(sop, clients.E2E_STUDY_2, clients.E2E_SERIES_2,
                                      f"{MARKER}^IMAGE", MARKER, "20250620", 1)
        with clients.connect(host, args.dicom_port, clients.make_ctx(cert, key)) as tls:
            tls.sendall(clients.build_associate_rq_store_find())
            pdu, _ = clients.read_pdu(tls)
            _, status = clients.dicom_cstore(tls, clients.DimseReader(tls), 1, sop, obj)
            suite.check("a scanner stores an image", pdu == clients.PDU_A_ASSOCIATE_AC and status == 0, f"{pdu} {status}")
        with mllp_conn() as tls:
            tls.sendall(framed(LAB_HL7))
            ack = read_frame(tls, 15)
        suite.check("a lab system sends a result", b"MSA|AA" in ack, repr(ack[:120]))
        with clients.connect(host, args.phd_port, clients.make_ctx(cert, key)) as tls:
            tls.sendall(clients.build_aarq())
            choice, _ = clients.read_apdu(tls)
            suite.check("a health device is connected", choice == clients.APDU_AARE, hex(choice))
            # Typed as a request, planned without a model, run at agent origin.
            m = g.mark()
            g.send("are any medical devices connected")
            out = re.sub(r"\x1b\[[0-9;]*[mK]", "", g.wait("done\x1b[0m: ", 60, m))
            suite.check("typed question: every step ran", "done: 5 ok" in out, out[-400:])
            suite.check("the connected health device is reported",
                        re.search(r"manager listener: running port=11073 active_conns=[1-9]", out) is not None, out[-900:])
            suite.check("its readings are counted", re.search(r" observations=[1-9]", out) is not None, out[-900:])
            suite.check("HL7 messages and results are counted", re.search(r"received: [^\n]*result_msgs=[1-9]", out) is not None and re.search(r"kept \(RAM only\): [^\n]* results=[1-9]", out) is not None, out[-900:])
            suite.check("the stored image is counted", re.search(r"stores_ok=[1-9]", out) is not None, out[-900:])
            suite.check("the FHIR listener is live", re.search(r"listener: running port=8443", out) is not None, out[-900:])
        for line in ("medical hl7 census", "medical hl7 results", "medical ieee11073 measurements"):
            out = g.run(f"fault as-agent {line} --by lab {PW} 000000", "medical ", 15)
            time.sleep(1)
            suite.check(f"agent is refused the patient data: {line}", "refused" in out or "denied" in out, out[-300:])

        print("== medstream: 9 agent origin ==")
        out = g.run("fault as-agent python run /var/ms_open.py", "MS open", 60)
        suite.check("agent-origin script is refused with the switch ON", "MS open refused" in out, out[-200:])

        if args.fhir_port:
            ctx9 = clients.make_ctx(cert, key)
            fhir9 = lambda: clients.fhir_get(host, args.fhir_port, "/fhir/Patient", ctx9)[0]
            def agent_asks(verb: str) -> str:
                return g.run(f"fault as-agent medstream {verb} fhir", "any other line leaves the switch", 30)

            if os.environ.get("E2E_MEDSTREAM_AGENT") == "1":
                # Signed vendor permission staged.  It is one half: an Admin
                # of the site must allow the agent on this device too.
                out = g.run("fault as-agent medstream disable fhir", "medstream disable: ", 30)
                suite.check("signed permission alone: agent still refused", "no Admin has allowed" in out, out[-200:])
                out = g.run(f"fault as-agent medstream agent allow --by lab {PW} 000000", "medstream agent: ", 30)
                suite.check("the agent cannot allow itself", "refused - local console only" in out, out[-200:])
                out = g.run(f"medstream agent allow --by lab {PW} 000000", "medstream agent allow: ", 30)
                suite.check("an Admin allows the agent on this device", "medstream agent allow: ok" in out, out[-200:])
                # The agent never carries a sign-in, not even a valid one.
                out = g.run(f"fault as-agent medstream disable fhir --by lab {PW} 000000", "medstream disable: ", 30)
                suite.check("agent line with a sign-in is refused",
                            "never carries a sign-in" in out and "ok (fhir)" not in out, out[-200:])
                # It asks; the console asks the operator; nothing changes yet.
                out = agent_asks("disable")
                suite.check("agent asks, console asks the operator",
                            "the agent asks to run: medstream disable fhir" in out and "ok (fhir)" not in out, out[-300:])
                suite.check("nothing changed while the question is held", " 200" in fhir9())
                m = g.mark()
                g.send("lab UniqueMark9! 000000")
                time.sleep(4)
                suite.check("a wrong password in the answer changes nothing",
                            "ok (fhir)" not in g.since(m) and " 200" in fhir9(), g.since(m)[-200:])
                agent_asks("disable")
                out = g.run("UniqueMark8 only", "left as it is", 30)
                suite.check("an answer that is not a sign-in is consumed, not run as chat",
                            "left as it is" in out and " 200" in fhir9(), out[-200:])
                agent_asks("disable")
                out = g.run(f"lab {PW} 000000", "medstream disable: ", 30)
                suite.check("the operator's sign-in switches fhir off", "medstream disable: ok (fhir)" in out, out[-200:])
                st = fhir9()
                suite.check("reads are refused after the change -> 403", " 403" in st, st)
                agent_asks("enable")
                out = g.run(f"lab {PW} 000000", "medstream enable: ", 30)
                suite.check("and on again the same way", "medstream enable: ok (fhir)" in out, out[-200:])
                out = g.run("medstream status", "changed by", 10)
                suite.check("status says the agent may ask", "asked for by the agent" in out, out[-200:])
                # The answers are in neither the history nor the console log.
                g.run("write /var/ms_hist HISTCONTROL1", "", 5)
                g.run("write /var/ms_hend ENDOFHIST", "", 5)
                time.sleep(1.0)
                m = g.mark()
                g.send("history")
                g.send("log show console 400")
                g.send("cat /var/ms_hend")
                out = g.wait("ENDOFHIST\r", 90, m)
                suite.check("history and console log are readable here (control line present)", "HISTCONTROL1" in out, out[-200:])
                suite.check("no sign-in answer in the history or the console log",
                            "UniqueMark9" not in out and "UniqueMark8" not in out and PW not in out, "")
                out = g.run(f"medstream agent deny --by lab {PW} 000000", "medstream agent deny: ", 30)
                suite.check("an Admin withdraws it", "medstream agent deny: ok" in out, out[-200:])
                out = g.run("fault as-agent medstream disable fhir", "medstream disable: ", 30)
                suite.check("agent refused again after deny", "no Admin has allowed" in out, out[-200:])
            else:
                # No valid permission: the image carries the permission file
                # WITHOUT a signature (provision.py), which must count for
                # nothing.  The agent holding a valid Admin sign-in cannot
                # move the switch - refused BEFORE the credentials are read.
                out = g.run(f"fault as-agent medstream disable fhir --by lab {PW} 000000", "medstream disable: ", 30)
                suite.check("agent with a valid Admin sign-in cannot switch fhir off",
                            "refused - local console only" in out and "ok (fhir)" not in out, out[-200:])
                out = g.run(f"fault as-agent medstream enable mllp --by lab {PW} 000000", "medstream enable: ", 30)
                suite.check("agent with a valid Admin sign-in cannot enable a listener",
                            "refused - local console only" in out and "ok (" not in out, out[-200:])
                # The site's yes without the vendor's signature opens nothing.
                out = g.run(f"medstream agent allow --by lab {PW} 000000", "medstream agent allow: ", 30)
                suite.check("site allow without the vendor file says so", "no vendor-signed permission" in out, out[-200:])
                out = g.run("fault as-agent medstream disable fhir", "medstream disable: ", 30)
                suite.check("agent still refused without the vendor signature",
                            "no vendor-signed permission" in out and "ok (fhir)" not in out, out[-200:])
                g.run(f"medstream agent deny --by lab {PW} 000000", "medstream agent deny: ", 30)
            st = fhir9()
            suite.check("fhir reads answer 200 after the agent section", " 200" in st, st)

        print("== medstream: 9b agent origin and the DICOM store ==")
        # A stand-in object in the store, written by the operator.  The
        # agent (console lines and a script) must not read, list, copy or
        # move it; the operator still can.  Switch is ON for dicom here.
        g.run("mkdir /rec/dicom", "", 5)
        g.run("write /rec/dicom/t.dcm STOREMARK77", "", 5)
        g.run("write /var/ms_end ENDOFSTEP", "", 5)
        g.put_script("/var/ms_store.py", MS_STORE)
        time.sleep(1.0)

        def agent_lines(*lines: str) -> str:
            m = g.mark()
            for line in lines:
                g.send("fault as-agent " + line)
                time.sleep(1.5)
            g.send("cat /var/ms_end")
            return g.wait("ENDOFSTEP", 60, m)

        out = g.run("cat /rec/dicom/t.dcm", "STOREMARK77", 10)
        suite.check("operator reads the stored object", "STOREMARK77" in out, out[-200:])
        out = agent_lines("cat /rec/dicom/t.dcm", "head /rec/dicom/t.dcm", "ls /rec/dicom",
                          "cp /rec/dicom/t.dcm /var/ms_copy", "mv /rec/dicom/t.dcm /var/ms_moved",
                          "mv /rec/dicom /rec/d2")
        shown = [l for l in out.splitlines() if "fault as-agent" not in l]
        suite.check("agent console lines show nothing of the store",
                    not any("STOREMARK77" in l or "t.dcm" in l for l in shown), out[-400:])
        out = agent_lines("python run /var/ms_store.py")
        suite.check("agent script: stored(), listdir and open are refused",
                    "MS store kept refused" in out and "MS store list refused" in out
                    and "MS store open refused" in out and "STOREMARK77" not in out, out[-300:])
        out = g.run("python run /var/ms_store.py", "MS store open", 60)
        suite.check("operator script with the switch on reads it",
                    "MS store list 2" in out and "MS store open ok" in out, out[-300:])
        out = agent_lines()
        m = g.mark()
        g.send("cat /var/ms_copy")
        g.send("cat /var/ms_moved")
        g.send("cat /rec/dicom/t.dcm")
        out = g.wait("STOREMARK77", 20, m)
        suite.check("nothing was copied or moved out, the object is where it was",
                    out.count("STOREMARK77") == 1, out[-300:])

        print("== medstream: 10 no payload on the console ==")
        out = g.run("medstream status", "dicom", 10)
        suite.check("status shows all three on", sum(1 for l in out.splitlines() if " on " in l) >= 3, out[-300:])
        # The marker was only ever typed inside the HL7 payload on the host.
        suite.check("PHI marker never reached the console", MARKER not in g.since(start_mark))
    except (TimeoutError, RuntimeError, OSError, ssl.SSLError, clients.CheckFailed, IndexError) as exc:
        suite.check("medstream scenario completed", False, f"{type(exc).__name__}: {exc}")

    if suite.failures:
        print(f"medstream: FAIL ({len(suite.failures)} check(s))")
        return 1
    print("medstream: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
