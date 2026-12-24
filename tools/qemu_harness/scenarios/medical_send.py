"""test-medical-send, HL7 part: a clinician sends device readings to an EHR (2026-12-23).

The device runs as it would on a ward.  Its own listeners take the admission
(ADT over MLLP) and the readings (IEEE 11073) from host clients with mutual
TLS; `medical send` then goes out to host servers that play the hospital
(`hospital.py`: a patient query server and three results receivers).  Nothing
here shares code with the kernel; all patient data is synthetic.

Proves: off at boot; the agent, captured output, a missing sign-in and the
wrong role are refused; no production entry while the code table has no
review; a device without a label is not offered; what a clinician confirmed is
what arrives (patient, codes, digits, times, T, the note on times of receipt),
also when new readings come in meanwhile; every refused case leaves the
receivers without a connection, and so do answers typed before their question;
AE = not delivered; a wrong ID, a close, a
broken connection, silence and a certificate refused after the handshake = not
confirmed; a retry sends the same bytes and a refused one changes nothing;
patient data is in none of the device's logs; `medical remote` works beside it
with other keys; a restart keeps the settings and forgets the open sends; settings
that do not read stop everything until an Admin resets them.

Not covered: `mode=production` (the code table waits for its clinical review,
so nothing is ever used up here), the limit of 8 open sends (host tests), a
real EHR, a real 11073 device, a board.
"""
import datetime
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time

from cryptography.hazmat.primitives.asymmetric import ec, rsa

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from hospital import (HOST, SERVER_TEXT, Hospital, fingerprint, make_cert, make_client_cert,
                      pdq_server, pid_segment, results_server, save_pem)

REPO = pathlib.Path(__file__).resolve().parents[3]
LAB = REPO / ".state" / "medical_test_env"  # tools/medical_test_env/provision.py
sys.path.insert(0, str(REPO / "tools" / "medical_test_env"))
import clients  # noqa: E402

PW = "LabPassw0rd!"
ADMIN = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
OFFSET_H = 2  # the measuring devices show UTC+2

OXI, CART, SCALE, STRAY = b"NXOXI001", b"NXCART01", b"NXSCALE1", b"NXSTRAY1"
NOTE = "NTE|1||Time of receipt by the monitoring device; the measuring device sent no time."
UTC = datetime.timezone.utc


# ── IEEE 11073 agents ───────────────────────────────────────────────────────

def sfloat(mantissa, exp):
    return struct.pack(">H", (exp & 0xF) << 12 | mantissa & 0xFFF)


def stamp(t):
    """AbsoluteTime: eight BCD bytes of the device's own clock, no time zone."""
    return bytes.fromhex((t + datetime.timedelta(hours=OFFSET_H)).strftime("%Y%m%d%H%M%S") + "00")


def upload(port, sys_id, config, objects):
    """One association that sends one confirmed fixed-format scan report."""
    entries = b"".join(struct.pack(">HH", handle, len(data)) + data for handle, data in objects)
    info = b"\xf0\x00\x00\x00" + struct.pack(">HH", len(objects), len(entries)) + entries
    event = b"\x00\x00\xff\xff\xff\xff" + struct.pack(">HH", 0x0D1D, len(info)) + info
    report = clients.prst(struct.pack(">HHH", 1, clients.ROIV_CMIP_CONFIRMED_EVENT_REPORT, len(event)) + event)
    ctx = clients.make_ctx(LAB / "client.crt", LAB / "client.key")
    with clients.connect("127.0.0.1", port, ctx) as tls:
        tls.sendall(clients.build_aarq(config).replace(b"NEXUSAI1", sys_id))
        choice, payload = clients.read_apdu(tls)
        assert (choice, payload[:2]) == (clients.APDU_AARE, b"\x00\x00"), f"association: {choice:04x} {payload.hex()}"
        tls.sendall(report)
        choice, payload = clients.read_apdu(tls)
        assert choice == clients.APDU_PRST and payload[4:6] == b"\x02\x01", f"report: {choice:04x} {payload.hex()}"
        tls.sendall(clients.apdu(clients.APDU_RLRQ, b"\x00\x00"))
        clients.read_apdu(tls)


def oximeter(port, spo2_x10, pulse, sys_id=OXI):
    upload(port, sys_id, 400, [(1, sfloat(spo2_x10, -1)), (10, sfloat(pulse, 0))])


def cart(port, systolic, diastolic, mean, at):
    values = b"".join(sfloat(v, 0) for v in (systolic, diastolic, mean))
    upload(port, CART, 700, [(1, struct.pack(">HH", 3, 6) + values + stamp(at))])


def scale(port, kg_x100, at):
    upload(port, SCALE, 1500, [(1, struct.pack(">I", 0xFE << 24 | kg_x100) + stamp(at))])


# ── HL7 ─────────────────────────────────────────────────────────────────────

def admit(port, event, pid, visit, authority="HOSP", birth="19800101"):
    ctx = clients.make_ctx(LAB / "client.crt", LAB / "client.key")
    # No part of the visit number: the listener logs MSH-10 on purpose.
    control = f"ADM{time.monotonic_ns()}"
    message = (f"MSH|^~\\&|ADT|HOSP|NX|WARD|20261223||ADT^{event}|{control}|P|2.5\r"
               f"PID|1||{pid}^^^{authority}^MR||TESTPERSON^ZEBRANAME||{birth}|F\r"
               f"PV1|1|I|WARD^1^{visit}{'|' * 16}{visit}\r").encode()
    ack = clients.mllp_send("127.0.0.1", port, ctx, message)
    assert b"MSA|AA|" in ack, ack


def segments(message):
    """[[segment name, field 1, field 2, ...]]; MSH is shifted so that index = field number."""
    assert message.endswith(b"\r"), message
    out = [s.split("|") for s in message.decode("utf-8").split("\r")[:-1]]
    return [["MSH", "|", *s[1:]] if s[0] == "MSH" else s for s in out]


def dtm(t):
    return t.strftime("%Y%m%d%H%M%S+0000")


def field(seg, n):
    return seg[n] if len(seg) > n else ""


class Patients(dict):
    """Hospital.pdq; `meanwhile` runs once, before an answer goes out."""
    meanwhile = None

    def __getitem__(self, wanted):
        act, self.meanwhile = self.meanwhile, None
        if act:
            act()
        return super().__getitem__(wanted)


# ── The scenario ────────────────────────────────────────────────────────────

def run(kernel, log, cpu_args):
    clients.SERVER_CERT = LAB / "device_mldsa65.crt"
    tmp = tempfile.mkdtemp(prefix="medical-send-")

    def p(name):
        return os.path.join(tmp, name)

    ca_key, leaf_key, other_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(3))
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    save_pem(p("ehr.pem"), leaf_key, make_cert("ehr", leaf_key, ca, ca_key), ca)
    rsa_key = rsa.generate_private_key(65537, 3072)
    rsa_cert = make_cert("mpi", rsa_key)
    save_pem(p("mpi.pem"), rsa_key, rsa_cert)
    # What the third receiver trusts: another device, never this one.
    save_pem(p("stranger.pem"), other_key, make_client_cert("another-device", other_key))

    h, stop = Hospital(), threading.Event()
    h.pdq = Patients({
        "MRN-4711": [pid_segment("MRN-4711")],
        "MRN-4712": [pid_segment("MRN-4712", family="Testm\u00fcller", given="Zo\u00eb", birth="19751231")],
        "MRN-NONE": [],
        "MRN-ELSE": [pid_segment("MRN-ELSE", authority="OTHERHOSP")],
        "MRN-TWO": [pid_segment("MRN-TWO"), pid_segment("MRN-TWO", family="TESTPERSONB", birth="19900909")],
        "MRN-DIFF": [pid_segment("MRN-DIFF", birth="19750202")],
        "MRN-LATIN": [pid_segment("MRN-LATIN", family="TESTPERSON-M\u00fcller", given="Zo\u00eb")],
        "MRN-NOSET": [pid_segment("MRN-NOSET", family="TESTPERSON-M\u00fcller", given="Zo\u00eb")],
    })
    h.pdq_charset = {"MRN-LATIN": "8859/1", "MRN-NOSET": ""}
    pdq_port = pdq_server(h, p("mpi.pem"), p("device.pem"), stop)
    # `medical remote` has its own certificate.  A port of its own, because
    # both carry the same subject name and no key identifier: OpenSSL takes the
    # first of the two in one trust file and refuses the other.
    remote_port = pdq_server(h, p("mpi.pem"), p("remote.pem"), stop)
    ehr = results_server(p("ehr.pem"), p("device.pem"), stop)
    ward = results_server(p("ehr.pem"), p("device.pem"), stop)
    denied = results_server(p("ehr.pem"), p("stranger.pem"), stop)
    receivers = (ehr, ward, denied)

    disk = REPO / ".state" / "medical-send-test.img"
    shutil.copyfile(LAB / "medical-test.img", disk)
    mllp, phd = free_tcp_port(), free_tcp_port()

    def device(volume):
        return qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={volume},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-device", "virtio-net-pci,netdev=net0", "-netdev",
            f"user,id=net0,hostfwd=tcp:127.0.0.1:{mllp}-:2575,hostfwd=tcp:127.0.0.1:{phd}-:11073",
        ])

    wrong, passed = [], []
    con = None

    def check(name, ok, detail=""):
        passed.append(name) if ok else wrong.append(f"{name}: {str(detail)[-900:]}")
        print(f"  [PASS] {name}" if ok else f"  [FAIL] {name}: {str(detail)[-900:]}", flush=True)

    def cmd(name, line, *want, timeout=SLOW, never=()):
        out = con.run(line, timeout)
        for w in want:
            check(f"{name}: {w}", w in out, out)
        for w in never:
            check(f"{name}: no {w}", w not in out, out)
        return out

    def reached():
        """Every trace a send could leave, on all receivers."""
        return [(len(r.messages), r.connections, len(r.problems)) for r in receivers]

    def refused(name, line, *want, queries=0, **kw):
        """Refused, and no receiver has seen so much as a connection."""
        before, asked = reached(), len(h.queries)
        out = cmd(name, line, *want, **kw)
        check(f"{name}: the receivers got nothing", reached() == before, reached())
        check(f"{name}: {queries} patient queries", len(h.queries) - asked == queries, h.queries[asked:])
        return out

    def release(name, dest, patient, label, readings, meanwhile=None, last="yes"):
        """Answer the three questions; `readings` are (name, value) as shown."""
        def number(out, *words):
            """The newest line that shows these words."""
            hits = [m for m in re.finditer(r"^ +(\d+)  (.*)$", out, re.M) if all(w in m[2] for w in words)]
            check(f"{name}: offers {' '.join(words)}", hits, out)
            return hits[-1][1] if hits else "cancel"

        first = con.run(f"medical send results {dest} patient={patient} {NURSE}", SLOW)
        out = first
        for want in ("Patient: ", f"ID {patient} (HOSP)", "Which device?"):
            check(f"{name}: {want}", want in out, out)
        # "97.0 %  " looks like the prompt, so wait for the question itself.
        out = con.run(number(out, label), 60, expect=r"Which readings\?|medical send: ")
        if meanwhile:
            meanwhile()
        shown = con.run(" ".join(number(out, *r) for r in readings), 60,
                        expect=r"Type yes to send|medical send: ")
        for n, value in readings:
            check(f"{name}: asks about {n} {value}", f"{n} {value}" in shown, shown)
        check(f"{name}: says TEST", "This is a TEST. Type yes to send." in shown, shown)
        done = "" if last is None else con.run(last, 120)
        return first + out + shown, done

    def not_confirmed(name, done, dest):
        m = re.search(rf"TEST: NOT CONFIRMED - it may have arrived at {dest}\. Reference (NX[0-9a-f]{{16}})\. "
                      r"Check the EHR, then medical send retry (\d+)", done)
        check(f"{name}: not confirmed", m, done)
        return (m[1], m[2]) if m else ("NX", "0")

    def start(suffix, volume=disk):
        console = QemuConsole(device(volume), log + suffix)
        console.start()
        return console

    def booted():
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.wait_transcript(r"tls-identity: ready", timeout=60)

    def users():
        con.run(f"user add lab admin {PW}", SLOW)
        cmd("admin", f"user confirm lab {PW} 000000", "user: lab active")
        con.run(f"user add nurse clinician {PW} {ADMIN}", SLOW)
        cmd("clinician", f"user confirm nurse {PW} 000000", "user: nurse active")

    sent_ids = []

    def leaks(stage):
        """No patient data in any file under /var/log.  Asked several times:
        the event log keeps two generations of 14 KiB only."""
        con.run("log show event 5", 120)  # writes the queued lines first
        # Words split so that the typed line is no hit of its own.  Several
        # lines: the console takes about 1000 characters.  `send` is a
        # control, it has to be there.
        secret = ["TESTPERSON", "ZEBRANAME", "MRN-", "V-900", "123.40", " 97.0", "122 mm", "FORGOT", SERVER_TEXT,
                  *sent_ids]
        for i in range(0, len(secret), 5):
            part = secret[i:i + 5]
            words = ",".join(f"b'{w[:3]}'+b'{w[3:]}'" for w in ["medical", *part])
            out = con.run("python -c import os; d='/var/log/'; b=[open(d+f,'rb').read() for f in os.listdir(d)]; "
                          f"print('LOGS', len(b), [sum(x.count(w) for x in b) for w in ({words})])", 240)
            m = re.search(r"^LOGS (\d+) \[([\d, ]+)\]", out, re.M)
            hits = [int(x) for x in m[2].split(", ")] if m else [0]
            check(f"{stage}: in no log: {part}", m and int(m[1]) >= 4 and hits[0] > 0 and not any(hits[1:]), out)
    ca_pin, mpi_pin = f"ca={fingerprint(ca)}", f"leaf={fingerprint(rsa_cert)}"
    to_ehr = f"{HOST}:{ehr.port} {ca_pin} authority=HOSP"
    try:
        con = start("")
        booted()
        cmd("clock", "date", "2026" if datetime.date.today().year == 2026 else "20")
        users()

        # ── Off, and who may do what ────────────────────────────────────────
        cmd("first boot", "medical send status", "medical send: off, 0 entries, 0 labelled device(s)",
            "utc-offset not set, keys no, code table reviewed no", "0 result set(s) not confirmed")
        person = "refused - a person at the local console only"
        results = "medical send results ehr patient=MRN-4711"
        cmd("no sign-in", "medical send on", "sign-in required")
        cmd("agent switches", f"fault as-agent medical send on {ADMIN}", person)
        cmd("agent looks", "fault as-agent medical send status", person)
        cmd("clinician switches", f"medical send on {NURSE}", "refused - role Clinician may not")
        cmd("wrong password", "medical send on --by lab Wr0ngPassw0rd! 000000", never=("medical send: on",))
        cmd("mpi", f"medical send add pdq mpi {HOST}:{pdq_port} {mpi_pin} {ADMIN}", "entry added")
        cmd("ehr", f"medical send add hl7 ehr {to_ehr} lookup=mpi app=EHR facility=HOSP {ADMIN}", "entry added")
        cmd("ward", f"medical send add hl7 ward {HOST}:{ward.port} {ca_pin} authority=HOSP {ADMIN}", "entry added")
        cmd("denied", f"medical send add hl7 denied {HOST}:{denied.port} {ca_pin} authority=HOSP {ADMIN}", "entry added")
        cmd("badpin", f"medical send add hl7 badpin {HOST}:{ehr.port} leaf={'ab' * 32} authority=HOSP {ADMIN}",
            "entry added")
        cmd("production", f"medical send add hl7 prod {to_ehr} lookup=mpi mode=production {ADMIN}",
            "mode=production needs a clinically reviewed code table")
        cmd("list", "medical send list", "5 entries", "mode=test authority=HOSP lookup=mpi app=EHR facility=HOSP",
            "0 device(s)", never=("prod",))
        refused("switched off", f"{results} {NURSE}", "switched off", "nothing was sent")
        refused("test while off", f"medical send test ehr {NURSE}", "switched off")
        cmd("on", f"medical send on {ADMIN}", "medical send: on")
        refused("no key", f"{results} {NURSE}", "no key yet")
        key = cmd("key", f"medical send key {ADMIN}", "new keys made")
        cert = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S)
        pathlib.Path(p("device.pem")).write_text(cert[0] + "\n")
        refused("agent sends", f"fault as-agent {results} {NURSE}", person)
        refused("captured output", f"{results} {NURSE} | head", person)
        refused("admin sends", f"{results} {ADMIN}", "refused - role Admin may not")
        refused("sends without sign-in", "medical send results ehr patient=MRN-FORGOT", "sign-in required")

        # ── Reaching the servers without a message ──────────────────────────
        at = [r.connections for r in receivers]
        cmd("test ehr", f"medical send test ehr {NURSE}", "both certificates were accepted, no message was sent")
        cmd("test mpi", f"medical send test mpi {ADMIN}", "both certificates were accepted, no message was sent")
        check("test ehr: one handshake", [r.connections for r in receivers] == [at[0] + 1, *at[1:]], reached())
        cmd("test denied", f"medical send test denied {NURSE}", never=("accepted",))
        cmd("test badpin", f"medical send test badpin {NURSE}", "the server's certificate was refused", never=("both",))
        check("tests send no message", not any(r.messages for r in receivers), reached())
        check("denied: the receiver refused the certificate", denied.problems and not denied.connections,
              denied.problems)

        # ── Admissions and readings ─────────────────────────────────────────
        admit(mllp, "A01", "MRN-4711", "V-9001")
        admit(mllp, "A01", "MRN-DIFF", "V-9002")
        admit(mllp, "A01", "MRN-GONE", "V-9003")
        admit(mllp, "A03", "MRN-GONE", "V-9003")
        oximeter(phd, 970, 71)
        oximeter(phd, 911, 66, STRAY)
        refused("no labels", f"{results} {NURSE}", "Nothing to send: no readings from a labelled device", queries=1)
        measured = datetime.datetime.now(UTC).replace(microsecond=0)
        cart(phd, 121, 78, 92, measured)
        cart(phd, 188, 99, 128, measured - datetime.timedelta(hours=1))
        scale(phd, 12340, measured)
        devices = cmd("devices", "medical send list", "4 device(s)", "(no label)")
        # Whole numbers: a receiver's port (51219) may hold the same digits.
        shown = re.findall(r"(?<![\w.])(?:121|97\.0|123\.4)(?![\w.])", devices)
        check("devices: no reading is shown", not shown, devices)
        ids = {s: re.search(rf"^  (\w{{12}})  .*system-id {s.hex()}", devices, re.M)[1]
               for s in (OXI, CART, SCALE, STRAY)}
        cmd("clinician labels", f"medical send device {ids[OXI]} Oximeter-4 {NURSE}", "role Clinician may not")
        for s, label in ((OXI, "Oximeter-4"), (CART, "BP-Cart-2"), (SCALE, "Scale-1")):
            cmd(label, f"medical send device {ids[s]} {label} {ADMIN}", "label set")

        out = con.run(f"medical send results ehr patient=MRN-4711 {NURSE}", SLOW)
        check("no offset: stamped readings are held back",
              "Nothing from BP-Cart-2: 6 (no utc-offset set)" in out and "Nothing from Scale-1" in out, out)
        check("unlabelled device is not offered", "Oximeter-4" in out and "91.1" not in out
              and len(re.findall(r"^ +\d+  \S", out, re.M)) == 1, out)
        cmd("cancel at the device", "cancel", "Cancelled; nothing was sent")
        cmd("offset", f"medical send utc-offset +0{OFFSET_H}:00 {ADMIN}", "utc-offset set")

        # ── Accepted: what was confirmed is what arrives ────────────────────
        before = datetime.datetime.now(UTC)
        oximeter(phd, 970, 71)
        after = datetime.datetime.now(UTC)
        shown, done = release("oximeter", "ehr", "MRN-4711", "Oximeter-4",
                              [("SpO2", "97.0 %"), ("pulse rate", "71 /min")],
                              meanwhile=lambda: oximeter(phd, 883, 140))
        check("oximeter: patient shown", "Patient: TESTPERSON, ZEBRANAME   born 1980-01-01   sex F" in shown, shown)
        check("oximeter: receipt times are called so", "received" in shown and "measured" not in shown, shown)
        ok = re.search(r"TEST: ACCEPTED by ehr at \d\d:\d\d\. Reference (NX[0-9a-f]{16})", done)
        check("oximeter: the last question says received",
              re.search(r"SpO2 97\.0 %   received \d\d:\d\d\n", shown), shown)
        check("oximeter: accepted", ok, done)
        check("oximeter: one message", len(ehr.messages) == 1, reached())
        if ok and ehr.messages:
            sent_ids.append(ok[1])
            segs = segments(ehr.messages[0])
            print("\n".join("|".join(s) for s in segs))
            msh, pid, pv1, obr = segs[:4]
            check("oximeter: segments", [s[0] for s in segs] ==
                  ["MSH", "PID", "PV1", "OBR", "OBX", "NTE", "OBX", "NTE"], segs)
            check("oximeter: MSH", [msh[i] for i in (3, 4, 5, 6, 9, 10, 11, 12, 18)] ==
                  ["NEXUSAI", "DEVICE", "EHR", "HOSP", "ORU^R01^ORU_R01", ok[1], "T", "2.5.1", "UNICODE UTF-8"], msh)
            check("oximeter: PID", [pid[i] for i in (3, 5, 7, 8)] ==
                  ["MRN-4711^^^HOSP^MR", "TESTPERSON^ZEBRANAME", "19800101", "F"], pid)
            check("oximeter: visit number", field(pv1, 19) == "V-9001", pv1)
            check("oximeter: OBR", (obr[3], field(obr, 25)) == (ok[1], "F"), obr)
            obx = [s for s in segs if s[0] == "OBX"]
            check("oximeter: values", [[s[i] for i in (2, 3, 5, 6, 11, 18)] for s in obx] == [
                ["NM", "59408-5^SpO2^LN", "97.0", "%^^UCUM", "F", "Oximeter-4"],
                ["NM", "8867-4^pulse rate^LN", "71", "/min^^UCUM", "F", "Oximeter-4"]], obx)
            slack = datetime.timedelta(seconds=3)
            check("oximeter: OBX-14 is the time of receipt",
                  all(dtm(before - slack) <= s[14] <= dtm(after + slack) for s in obx), (obx, before, after))
            check("oximeter: note after every OBX", ["|".join(s) for s in segs[5::2]] == [NOTE, NOTE], segs)

        measured = datetime.datetime.now(UTC).replace(microsecond=0)
        cart(phd, 122, 79, 93, measured)
        shown, done = release("cart", "ehr", "MRN-4712", "BP-Cart-2",
                              [("blood pressure", "systolic 122 mm[Hg], diastolic 79 mm[Hg], mean pressure 93 mm[Hg]")])
        check("cart: letters of the name", "Testm\u00fcller, Zo\u00eb   born 1975-12-31" in shown, shown)
        check("cart: the wrong clock is held back", "3 (device time does not fit)" in shown and "188" not in shown, shown)
        check("cart: the last question says measured",
              re.search(r"mean pressure 93 mm\[Hg\]   measured \d\d:\d\d\n", shown), shown)
        ok = re.search(r"TEST: ACCEPTED by ehr at .* Reference (NX[0-9a-f]{16})", done)
        check("cart: accepted", ok and len(ehr.messages) == 2, done)
        if ok and len(ehr.messages) == 2:
            sent_ids.append(ok[1])
            segs = segments(ehr.messages[1])
            check("cart: no visit, no note", [s[0] for s in segs] == ["MSH", "PID", "OBR", "OBX", "OBX", "OBX"], segs)
            check("cart: PID", [segs[1][i] for i in (3, 5, 7)] ==
                  ["MRN-4712^^^HOSP^MR", "Testm\u00fcller^Zo\u00eb", "19751231"], segs[1])
            check("cart: one pressure, times as measured", [[s[i] for i in (3, 4, 5, 6, 14)] for s in segs[3:]] == [
                [f"{c}^LN", "1", v, "mm[Hg]^^UCUM", dtm(measured)] for c, v in
                (("8480-6^systolic", "122"), ("8462-4^diastolic", "79"), ("8478-0^mean pressure", "93"))], segs)
            check("cart: OBR-7", segs[2][7] == dtm(measured), segs[2])

        # The admission list alone (no lookup=), and an answer without its last CR.
        measured = datetime.datetime.now(UTC).replace(microsecond=0)
        scale(phd, 12340, measured)
        scale(phd, 12340, measured)  # the same reading once more
        weight = [("body mass", "123.40 kg")]
        ward.script = ["AA-no-cr"]
        asked = len(h.queries)
        shown, done = release("ward", "ward", "MRN-4711", "Scale-1", weight)
        check("ward: the second upload is not offered", "Not offered: 1 (repeated)" in shown, shown)
        check("ward: accepted without the final CR", "TEST: ACCEPTED by ward" in done, done)
        check("ward: no patient query", len(h.queries) == asked, h.queries)
        if ward.messages:
            segs = segments(ward.messages[0])
            check("ward: patient of the admission list", segs[1][3] == "MRN-4711^^^HOSP^MR"
                  and field(segs[2], 19) == "V-9001", segs)
            check("ward: digits as sent", [(s[3], s[5], s[14]) for s in segs if s[0] == "OBX"] ==
                  [("29463-7^body mass^LN", "123.40", dtm(measured))], segs)

        leaks("accepted")

        # ── Refused: no patient, or not the right one ───────────────────────
        nothing = "nothing was sent"
        for name, dest, patient, why, queries in (
            ("nobody", "ehr", "MRN-NONE", "no patient with this ID was found", 1),
            ("other authority", "ehr", "MRN-ELSE", "this ID belongs to another issuer", 1),
            ("two patients", "ehr", "MRN-TWO", "more than one patient has this ID", 1),
            ("birth dates differ", "ehr", "MRN-DIFF", "two records of this patient differ in birth date or sex", 1),
            ("Latin-1, not declared", "ehr", "MRN-NOSET", "the patient data received could not be read", 1),
            ("discharged", "ward", "MRN-GONE", "the patient is discharged", 0),
            ("not on the list", "ward", "MRN-4712", "no patient with this ID was found", 0),
            ("unknown entry", "nowhere", "MRN-4711", "no such entry", 0),
            ("lookup only", "mpi", "MRN-4711", "results cannot go there", 0),
        ):
            refused(name, f"medical send results {dest} patient={patient} {NURSE}", why, nothing, queries=queries)

        leaks("refused")

        # ── Refused: the clinician did not say yes ──────────────────────────
        scale(phd, 12340, datetime.datetime.now(UTC).replace(microsecond=0))
        before = reached()
        for last in ("Yes", "yes "):
            _, done = release(f"{last!r} is not yes", "ward", "MRN-4711", "Scale-1", weight, last=last)
            check(f"{last!r} is not yes: cancelled", "Cancelled; nothing was sent" in done, done)

        shown, done = release("declared Latin-1", "ehr", "MRN-LATIN", "Scale-1", weight, last="no")
        check("declared Latin-1: the name as written", "Patient: TESTPERSON-M\u00fcller, Zo\u00eb " in shown, shown)
        check("declared Latin-1: cancelled", "Cancelled; nothing was sent" in done, done)

        # Typed while the hospital looks the patient up: device 1, reading 1, yes.
        def too_early():
            typed.append(con.send_raw(b"1\n1\nyes\n"))
            time.sleep(1)  # the device has them before it has the answer

        typed = []
        h.pdq.meanwhile = too_early
        out = con.run(f"medical send results ehr patient=MRN-4711 {NURSE}", SLOW)
        check("typed too early: the first question is asked", typed and "Which device?" in out, out)
        check("typed too early: answers nothing", not re.search(r"Which readings|Type yes|TEST: |medical send: ", out), out)
        out = con.run("1", 60, expect=r"Which readings\?|medical send: ")
        check("typed too early: still the first question", "Which readings?" in out, out)
        cmd("typed too early: cancel", "cancel", "Cancelled; nothing was sent")

        out = con.run(f"medical send results ward patient=MRN-4711 {NURSE}", SLOW)
        cmd("a number that was not shown", "9", "Not one of the numbers shown; nothing was sent")
        release("late", "ward", "MRN-4711", "Scale-1", weight, last=None)
        # The one real wait: an answer has 2 minutes, then the device says so.
        con.wait_transcript(r"medical send: No answer within 2 minutes; nothing was sent\.", 180)
        cmd("late: yes after 2 minutes", "yes", "No answer within 2 minutes; nothing was sent")
        check("without a yes the receivers got nothing", reached() == before, reached())

        # ── Not delivered ───────────────────────────────────────────────────
        def weigh():
            scale(phd, 12340, datetime.datetime.now(UTC).replace(microsecond=0))

        weigh()
        for code in ("AE", "AR"):
            ehr.script = [code]
            _, done = release(code, "ehr", "MRN-4711", "Scale-1", weight)
            check(f"{code}: not delivered", f"TEST: NOT DELIVERED - refused by ehr ({code})" in done, done)
        before = reached()
        _, done = release("badpin", "badpin", "MRN-4711", "Scale-1", weight)
        check("badpin: not delivered", "TEST: NOT DELIVERED - the server's certificate was refused" in done, done)
        check("badpin: no message", [b[0] for b in before] == [r[0] for r in reached()], reached())
        cmd("nothing open", "medical send status", "0 result set(s) not confirmed")

        leaks("not delivered")

        # ── Not confirmed, and what ends it ─────────────────────────────────
        ehr.script = ["wrong-id"]
        _, done = release("wrong ID", "ehr", "MRN-4711", "Scale-1", weight)
        ref, n = not_confirmed("wrong ID", done, "ehr")
        sent_ids.append(ref)
        first = len(ehr.messages) - 1
        cmd("open sends", "medical send status", "1 result set(s) not confirmed", f"  {n}  ehr (test), 1 reading(s)",
            never=("MRN-4711", "123.40", "TESTPERSON"))
        refused("admin retries", f"medical send retry {n} {ADMIN}", "refused - role Admin may not")
        refused("agent retries", f"fault as-agent medical send retry {n} {NURSE}", person)
        refused("retry of nothing", f"medical send retry 77 {NURSE}", "no unconfirmed send with that number")
        ehr.script = ["AE"]
        cmd("refused retry", f"medical send retry {n} {NURSE}", "NOT CONFIRMED", "the retry was refused (AE)", ref)
        cmd("still open", "medical send status", "1 result set(s) not confirmed")
        cmd("accepted retry", f"medical send retry {n} {NURSE}", "TEST: ACCEPTED by ehr", ref)
        cmd("closed", "medical send status", "0 result set(s) not confirmed")
        tries = ehr.messages[first:]
        check("retries repeat the same bytes", len(tries) == 3 and len(set(tries)) == 1, tries)
        check("the reference is MSH-10", segments(tries[0])[0][10] == ref, tries[0])

        leaks("wrong ID")

        weigh()
        ehr.script = ["close"]
        _, done = release("close", "ehr", "MRN-4711", "Scale-1", weight)
        ref, n = not_confirmed("close", done, "ehr")
        sent_ids.append(ref)
        ask = f"medical send discard {n} {NURSE}"
        cmd("discard asks", ask, ref, "Did you check the EHR? Type yes.")
        cmd("discard: no", "no", "Cancelled; the send stays unconfirmed")
        cmd("discard asks again", ask, "Did you check the EHR? Type yes.")
        cmd("discard: yes", "yes", "TEST: discarded", never=("not offered again",))  # a test uses nothing up
        refused("discarded is gone", f"medical send retry {n} {NURSE}", "no unconfirmed send with that number")

        open_sends = []
        for how in ("reset", "silence"):
            weigh()
            ehr.script = [how]
            count = len(ehr.messages)
            _, done = release(how, "ehr", "MRN-4711", "Scale-1", weight)
            open_sends.append(not_confirmed(how, done, "ehr"))
            check(f"{how}: it did arrive once", len(ehr.messages) == count + 1, reached())
        weigh()
        _, done = release("certificate refused", "denied", "MRN-4711", "Scale-1", weight)
        open_sends.append(not_confirmed("certificate refused", done, "denied"))
        cmd("certificate refused again", f"medical send retry {open_sends[-1][1]} {NURSE}", "NOT CONFIRMED")
        check("certificate refused: no message", not denied.messages and not denied.connections, reached())
        sent_ids += [ref for ref, _ in open_sends]
        cmd("three open", "medical send status", "3 result set(s) not confirmed", "denied (test), 1 reading(s)")
        con.wait_transcript(r"medical send: 3 result set\(s\) not confirmed", 60)

        leaks("not confirmed")

        # A retry goes where the first copy went, or nowhere.
        cmd("destination removed", f"medical send remove denied {ADMIN}", "entry removed")
        refused("retry without its destination", f"medical send retry {open_sends[-1][1]} {NURSE}",
                "the destination was changed or removed since the first try")

        # The same receiver under the same name, but another certificate pin.
        leaf = f"leaf={'cd' * 32}"
        cmd("another pin", f"medical send add hl7 denied {HOST}:{denied.port} {leaf} authority=HOSP {ADMIN}",
            "entry added")
        refused("retry after a changed pin", f"medical send retry {open_sends[-1][1]} {NURSE}",
                "the destination was changed or removed since the first try")
        cmd("another pin removed", f"medical send remove denied {ADMIN}", "entry removed")

        # ── `medical remote` beside it: its own switch, servers and keys ────
        cmd("remote untouched", "medical remote", "off, 0 server(s)")
        rkey = cmd("remote key", f"medical remote key {ADMIN}", "BEGIN CERTIFICATE")
        rcert = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", rkey, re.S)
        check("remote has other keys", rcert and rcert[0] != cert[0], rkey)
        pathlib.Path(p("remote.pem")).write_text(rcert[0] + "\n")
        cmd("remote server", f"medical remote add hl7 rmpi {HOST}:{remote_port} {mpi_pin} {ADMIN}", "server added")
        cmd("remote on", f"medical remote on {ADMIN}", "medical remote: on")
        cmd("remote reads", f"medical remote patient rmpi family=TESTPERSON {NURSE}",
            "id=MRN-77 authority=HOSP family=TESTPERSON given=ZEBRANAME")
        cmd("remote is no destination", "medical send list", "4 entries", never=("rmpi",))

        # ── What the device wrote down ──────────────────────────────────────
        cmd("history", "history", "medical send", never=("MRN-", "patient=", PW, "FORGOT"))
        history = con.run("history", 60)
        check("history: no answers", not re.search(r"^\W*\d*\W*(yes|Yes|cancel|no)$", history, re.M), history)
        cmd("key file", "cat /etc/agentic/medical/send_key.bin", never=("NXRMKEY1",))
        cmd("settings file", "write /etc/agentic/medical/send.conf x", never=("wrote",))
        for f in ("console", "event"):  # writes the queued lines first
            con.run(f"log show {f} 400", 120)
        rows = cmd("interaction rows", "log io 100", "result-send")
        check("interaction rows: no reference", not any(i in rows for i in sent_ids), rows)
        # Sends: 3 accepted, AE, AR, badpin, 5 unknown; retries: 3 (the fourth
        # had no destination left).
        # The interaction log takes what left the device; the audit chain has
        # every row (its text copy, audit.log, rotates at 14 KiB).
        out = con.run("python -c n=lambda w: open('/var/log/interaction.log').read().count(w); print('LEFT', "
                      "n('what=send/deliver '), n('what=send/test '), n('medical/send-'+'devices'))", 240)
        check("interaction log: 14 deliveries, 4 tests, 3 labels", re.search(r"^LEFT 14 4 3\b", out, re.M), out)
        out = con.run("python -c b=open('/var/log/audit.chain','rb').read(); print('CHAIN', [b.count(w) for w in "
                      "(b'send/deliver', b'send/test', b'send/discard', b'send/start', b'send/refused-role', "
                      "b'send/refused-origin')])", 240)
        m = re.search(r"^CHAIN \[(\d+), (\d+), (\d+), (\d+), (\d+), (\d+)\]", out, re.M)
        rows = [int(x) for x in m.groups()] if m else [0] * 6
        check("audit chain: every delivery, test and discard", rows[:3] == [14, 4, 1], out)
        check("audit chain: every start and refusal", rows[3] >= 18 and rows[4] >= 4 and rows[5] >= 5, out)
        leaks("end")
        check("the server's text is never shown", SERVER_TEXT not in con.transcript(), "")
        text = con.transcript()
        con.close()

        # ── Restart ─────────────────────────────────────────────────────────
        con = start(".boot2")
        booted()
        cmd("boot 2", "medical send status", "medical send: on, 4 entries, 3 labelled device(s), utc-offset +02:00, keys yes",
            "0 result set(s) not confirmed")
        cmd("boot 2 list", "medical send list", "Oximeter-4", "BP-Cart-2", "Scale-1", "no records")
        refused("boot 2: open sends are gone", f"medical send retry {open_sends[0][1]} {NURSE}",
                "no unconfirmed send with that number")
        cmd("boot 2: the same keys", f"medical send test ehr {NURSE}", "both certificates were accepted")
        cmd("removed", f"medical send remove ward {ADMIN}", "entry removed")
        cmd("off", f"medical send off {ADMIN}", "medical send: off")
        refused("off again", f"{results} {NURSE}", "switched off", nothing)
        text += con.transcript()
        con.close()

        # ── Settings that do not read ───────────────────────────────────────
        # Only the kernel writes this file, so the damage comes in from
        # outside: a volume staged like the first one, with a cut settings file.
        damaged = pathlib.Path(p("staging"))
        shutil.copytree(LAB / "staging", damaged)
        (damaged / "etc/agentic/medical/send.conf").write_text("nxsend 1\non")
        subprocess.run([sys.executable, str(REPO / "tools/stage_nexusai_fs_image.py"), "--image", p("damaged.img"),
                        "--image-size", "64M", "--source-dir", str(damaged), "--guest-dir", "/",
                        "--fs-encryption", "true", "--fs-key-persistence-strategy", "provisioned-hmac",
                        "--fs-key-seed", str(REPO / ".state/fs_key_seed.bin")], check=True, cwd=REPO)
        con = start(".damaged", p("damaged.img"))
        booted()
        users()
        unread = "the saved settings could not be read"
        cmd("damaged", "medical send status", "medical send: off, 0 entries", unread)
        refused("damaged: results", f"{results} {NURSE}", unread)
        cmd("damaged: on", f"medical send on {ADMIN}", unread, never=("medical send: on",))
        cmd("damaged: nurse resets", f"medical send reset {NURSE}", "refused - role Clinician may not")
        cmd("damaged: still", "medical send status", unread)
        cmd("reset", f"medical send reset {ADMIN}", "settings are empty and sending is off; enter them again")
        cmd("after reset", "medical send status", "medical send: off, 0 entries", never=(unread,))
        cmd("nothing to reset", f"medical send reset {ADMIN}", "the saved settings can be read; nothing was reset")
        cmd("usable again", f"medical send on {ADMIN}", "medical send: on")
        # Keys that do not reach the file warn until they do.
        unsaved, register = "the keys are NOT saved", "the hospital must register these"
        cmd("key saves fail", "fault inject med-key-save-fail", "writes fail")
        cmd("unsaved keys", f"medical send key renew {ADMIN}", "new keys made", unsaved, never=(register,))
        cmd("unsaved keys again", f"medical send key {ADMIN}", unsaved, never=("new keys made", register))
        cmd("unsaved keys: status", "medical send status", unsaved)
        cmd("key saves work", "fault inject med-key-save-ok", "writes work")
        cmd("keys saved", f"medical send key {ADMIN}", register, never=("new keys made", unsaved))
        cmd("keys saved: status", "medical send status", "medical send: on", never=(unsaved,))
        text += con.transcript()
    finally:
        stop.set()
        if con is not None:
            con.close()

    # 2 accepted, AE, AR, wrong ID with 2 retries, close, reset, silence; ward 1; denied none.
    # Counted once more at the end: a message that came late would show here.
    check("messages in all", [len(r.messages) for r in receivers] == [10, 1, 0], reached())
    check("receivers had no other trouble", not ward.problems, (ehr.problems, ward.problems))
    check("patient queries only", {tuple(q[:4]) for q in h.queries} == {("MSH", "QPD", "RCP", "QBP^Q22^QBP_Q21")}, h.queries)
    check("no panic", "panic" not in text.lower(), text[-900:])
    assert not wrong, f"{len(wrong)} of {len(wrong) + len(passed)} checks failed\n" + "\n".join(wrong)
    print(f"medical_send: ok ({len(passed)} checks, {sum(len(r.messages) for r in receivers)} messages, "
          f"{len(h.queries)} patient queries)")
