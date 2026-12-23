"""test-medical-send, FHIR part: a clinician sends device readings to an EHR's FHIR server (2026-12-23).

The device's own listeners take the readings (IEEE 11073) and one admission
(ADT over MLLP) from host clients with mutual TLS; `medical send` then signs in
at a host FHIR server (`hospital.py`: SMART Backend Services, Patient search,
transactions with ifNoneExist) that checks every proof and every Bundle.  No
code is shared with the kernel; all patient data is synthetic.

Proves: `test` passes and names what the server or the entry lacks; what a
clinician confirmed is what arrives, one Observation per reading, for the
patient the server itself named; a request longer than one TLS record arrives;
a reply lost after the server stored the results = not confirmed, and the retry
leaves one copy; 422 and 401 = not delivered, 503 = not confirmed; a failed
sign-in sends nothing, a token about to end is replaced; a server without
conditional create gets no results and no retry; no clear patient = no
transaction; only GET, the sign-in and the transaction are ever asked for;
neither patient data nor the server's text is in the device's logs.

Not covered: `mode=production` (the code table waits for its clinical review),
a real FHIR server, a real 11073 device, a board.
"""
import datetime
import json
import os
import pathlib
import re
import shutil
import struct
import sys
import tempfile

from cryptography.hazmat.primitives.asymmetric import ec

from harness import QemuConsole, free_tcp_port, qemu_virt_argv
from hospital import (CLIENT, HOST, SEND_SCOPES, SERVER_TEXT, Hospital, fhir_server, fingerprint,
                      make_cert, patient_resource, save_pem)

REPO = pathlib.Path(__file__).resolve().parents[3]
LAB = REPO / ".state" / "medical_test_env"  # tools/medical_test_env/provision.py
sys.path.insert(0, str(REPO / "tools" / "medical_test_env"))
import clients  # noqa: E402

PW = "LabPassw0rd!"
ADMIN = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
OFFSET_H = 2  # the blood pressure device shows UTC+2
OXI, OXI2, CART = b"NXOXI001", b"NXOXI002", b"NXCART01"
IDS = "urn:oid:1.2.276.0.76.4.99"
NOTE = "Time of receipt by the monitoring device; the measuring device sent no time."
UTC = datetime.timezone.utc
REF = r"urn:uuid:[0-9a-f-]{36}"


# ── Host clients of the device's listeners ──────────────────────────────────

def sfloat(mantissa, exp):
    return struct.pack(">H", (exp & 0xF) << 12 | mantissa & 0xFFF)


def upload(port, sys_id, config, reports):
    """One association; each report is a confirmed fixed-format scan report."""
    ctx = clients.make_ctx(LAB / "client.crt", LAB / "client.key")
    with clients.connect("127.0.0.1", port, ctx) as tls:
        tls.sendall(clients.build_aarq(config).replace(b"NEXUSAI1", sys_id))
        choice, payload = clients.read_apdu(tls)
        assert (choice, payload[:2]) == (clients.APDU_AARE, b"\x00\x00"), f"association: {choice:04x} {payload.hex()}"
        for n, objects in enumerate(reports, 1):
            entries = b"".join(struct.pack(">HH", handle, len(data)) + data for handle, data in objects)
            info = b"\xf0\x00\x00\x00" + struct.pack(">HH", len(objects), len(entries)) + entries
            event = b"\x00\x00\xff\xff\xff\xff" + struct.pack(">HH", 0x0D1D, len(info)) + info
            tls.sendall(clients.prst(
                struct.pack(">HHH", n, clients.ROIV_CMIP_CONFIRMED_EVENT_REPORT, len(event)) + event))
            choice, payload = clients.read_apdu(tls)
            assert choice == clients.APDU_PRST and payload[4:6] == b"\x02\x01", f"report: {choice:04x} {payload.hex()}"
        tls.sendall(clients.apdu(clients.APDU_RLRQ, b"\x00\x00"))
        clients.read_apdu(tls)


def oximeter(port, *pairs, sys_id=OXI):
    upload(port, sys_id, 400, [[(1, sfloat(s, -1)), (10, sfloat(p, 0))] for s, p in pairs])


def cart(port, systolic, diastolic, mean, at):
    shown = (at + datetime.timedelta(hours=OFFSET_H)).strftime("%Y%m%d%H%M%S") + "00"
    values = b"".join(sfloat(v, 0) for v in (systolic, diastolic, mean))
    upload(port, CART, 700, [[(1, struct.pack(">HH", 3, 6) + values + bytes.fromhex(shown))]])


def admit(port, pid, birth):
    ctx = clients.make_ctx(LAB / "client.crt", LAB / "client.key")
    message = ("MSH|^~\\&|ADT|HOSP|NX|WARD|20261223||ADT^A01|A01-1|P|2.5\r"
               f"PID|1||{pid}^^^HOSP^MR||TESTPERSON^ZEBRANAME||{birth}|F\r"
               f"PV1|1|I|WARD^1^1{'|' * 16}V-9001\r").encode()
    ack = clients.mllp_send("127.0.0.1", port, ctx, message)
    assert b"MSA|AA|" in ack, ack


def when(observation):
    return datetime.datetime.fromisoformat(observation["effectiveDateTime"].replace("Z", "+00:00"))


def values(item):
    """[(LOINC code, digits as sent, UCUM unit)] of an Observation or its components."""
    out = []
    for part in item.get("component") or [item]:
        loinc = [c["code"] for c in part["code"]["coding"] if c["system"] == "http://loinc.org"]
        out.append((loinc[0], str(part["valueQuantity"]["value"]), part["valueQuantity"]["code"]))
    return out


# ── The scenario ────────────────────────────────────────────────────────────

def run(kernel, log, cpu_args):
    clients.SERVER_CERT = LAB / "device_mldsa65.crt"
    tmp = tempfile.mkdtemp(prefix="medical-send-fhir-")
    pem = os.path.join(tmp, "fhir.pem")
    ca_key, leaf_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    save_pem(pem, leaf_key, make_cert("ehr", leaf_key, ca, ca_key), ca)

    h = Hospital(scopes=SEND_SCOPES)

    def person(value, *records):
        h.identifier_results[f"{IDS}|{value}"] = list(records)

    person("MRN-4711", patient_resource(IDS, "MRN-4711", rid="pat-4711"))
    person("MRN-DIFF", patient_resource(IDS, "MRN-DIFF", rid="pat-diff", birth="1975-02-02"))
    person("MRN-TWO", patient_resource(IDS, "MRN-TWO", rid="pat-a"),
           patient_resource(IDS, "MRN-TWO", rid="pat-b", birth="1990-09-09"))
    person("MRN-OLD", patient_resource(IDS, "MRN-OLD", rid="pat-old", active=False))
    person("MRN-DEAD", patient_resource(IDS, "MRN-DEAD", rid="pat-dead", deceasedBoolean=True))
    person("MRN-NOBIRTH", patient_resource(IDS, "MRN-NOBIRTH", rid="pat-nobirth", birth=None))
    # A server that ignored the search and answered with somebody else.
    person("MRN-WRONG", patient_resource(IDS, "MRN-4711", rid="pat-4711"))
    web = fhir_server(h, pem)

    disk = REPO / ".state" / "medical-send-fhir-test.img"
    shutil.copyfile(LAB / "medical-test.img", disk)
    mllp, phd = free_tcp_port(), free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0", "-netdev",
        f"user,id=net0,hostfwd=tcp:127.0.0.1:{mllp}-:2575,hostfwd=tcp:127.0.0.1:{phd}-:11073",
    ])
    wrong, passed = [], []
    con = None

    def check(name, ok, detail=""):
        passed.append(name) if ok else wrong.append(f"{name}: {str(detail)[-900:]}")
        print(f"  [{'PASS' if ok else 'FAIL'}] {name}", flush=True)

    def cmd(name, line, *want, timeout=SLOW, never=()):
        out = con.run(line, timeout)
        for w in want:
            check(f"{name}: {w}", w in out, out)
        for w in never:
            check(f"{name}: no {w}", w not in out, out)
        return out

    def posts():
        """Every POST that is not a sign-in, whatever the server did with it."""
        return [s for s in h.seen if s[0] != "GET" and s[1] != "/auth/token"]

    def nothing_posted(name, line, *want, **kw):
        before, stored = len(posts()), len(h.observations)
        out = cmd(name, line, *want, **kw)
        check(f"{name}: no POST", (len(posts()), len(h.observations)) == (before, stored), h.seen[-4:])
        return out

    def release(name, label, readings, dest="ehr", patient="MRN-4711", before_yes=None, last="yes"):
        """Answer the three questions; `readings` are (name, value), None = all offered."""
        def number(out, *words):
            """The newest line that shows these words."""
            hits = [m for m in re.finditer(r"^ +(\d+)  (.*)$", out, re.M) if all(w in m[2] for w in words)]
            check(f"{name}: offers {' '.join(words)}", hits, out)
            return hits[-1][1] if hits else "cancel"

        first = con.run(f"medical send results {dest} patient={patient} {NURSE}", SLOW)
        check(f"{name}: asks for the device", "Which device?" in first, first)
        # "97.0 %  " looks like the prompt, so wait for the question itself.
        out = con.run(number(first, label), 60, expect=r"Which readings\?|medical send: ")
        if readings is None:
            line = " ".join(m[1] for m in re.finditer(r"^ +(\d+)  .* (?:received|measured) ", out, re.M))
        else:
            line = " ".join(number(out, *r) for r in readings)
        shown = con.run(line, 60, expect=r"Type yes to send|medical send: ")
        for n, value in readings or ():
            check(f"{name}: asks about {n} {value}", f"{n} {value}" in shown, shown)
        check(f"{name}: says whose time it is", re.search(r"   (received|measured) \d\d:\d\d", shown), shown)
        check(f"{name}: says TEST", "This is a TEST. Type yes to send." in shown, shown)
        if before_yes:
            before_yes()
        return first + out + shown, con.run(last, 180)

    def open_send(name, done):
        m = re.search(rf"TEST: NOT CONFIRMED - it may have arrived at ehr\. Reference ({REF})\S*.*"
                      r"Check the EHR, then medical send retry (\d+)", done)
        check(f"{name}: not confirmed", m, done)
        return (m[1], m[2]) if m else ("urn:uuid:", "0")

    def drops(stage):
        """Audit rows the device had no room for, of any origin: told, not judged here."""
        m = re.search(r"persist drops=(\d+)", con.run("log stats", 60))
        print(f"  audit rows dropped by {stage}: {m and m[1]}", flush=True)

    def leaks(stage):
        """No patient data in any file under /var/log.  Asked several times:
        the logs rotate.  `medical` is a control, it has to be there."""
        drops(stage)
        con.run("log show event 5", 120)  # writes the queued lines first
        # Words split so that the typed line is no hit of its own.
        for part in (["TESTPERSON", "ZEBRANAME", "MRN-", "pat-4711"],
                     [" 97.0", "122 mm", SERVER_TEXT, "Bearer", "urn:uuid"]):
            words = ",".join(f"b'{w[:3]}'+b'{w[3:]}'" for w in ["medical", *part])
            out = con.run("python -c import os; d='/var/log/'; b=[open(d+f,'rb').read() for f in os.listdir(d)]; "
                          f"print('LOGS', len(b), [sum(x.count(w) for x in b) for w in ({words})])", 240)
            m = re.search(r"^LOGS (\d+) \[([\d, ]+)\]", out, re.M)
            hits = [int(x) for x in m[2].split(", ")] if m else [0]
            check(f"{stage}: in no log: {part}", m and int(m[1]) >= 4 and hits[0] > 0 and not any(hits[1:]), out)

    base = f"https://{HOST}:{h.port}/fhir/r4"
    pin = f"ca={fingerprint(ca)}"
    spo2 = [("SpO2", "97.0 %")]
    try:
        con = QemuConsole(argv, log)
        con.start()
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)
        con.wait_transcript(r"tls-identity: ready", timeout=60)
        con.run(f"user add lab admin {PW}", SLOW)
        cmd("admin", f"user confirm lab {PW} 000000", "user: lab active")
        con.run(f"user add nurse clinician {PW} {ADMIN}", SLOW)
        cmd("clinician", f"user confirm nurse {PW} 000000", "user: nurse active")

        drops("two users")
        # ── The entries, and what `test` says about them ────────────────────
        entry = f"{base} client={CLIENT} {pin} idsystem={IDS}"
        cmd("ehr", f"medical send add fhir ehr {entry} authority=HOSP {ADMIN}", "entry added")
        cmd("noobs", f"medical send add fhir noobs {entry} scope=system/Patient.rs {ADMIN}", "entry added")
        cmd("nopat", f"medical send add fhir nopat {entry} scope=system/Observation.c {ADMIN}", "entry added")
        cmd("badpin", f"medical send add fhir badpin {base} client={CLIENT} leaf={'ab' * 32} idsystem={IDS} {ADMIN}",
            "entry added")
        cmd("production", f"medical send add fhir prod {entry} mode=production {ADMIN}",
            "mode=production needs a clinically reviewed code table")
        cmd("list", "medical send list", "4 entries", f"fhir {base} mode=test client={CLIENT} idsystem={IDS} authority=HOSP",
            "authority=- (admission list not compared)")
        cmd("offset", f"medical send utc-offset +0{OFFSET_H}:00 {ADMIN}", "utc-offset set")
        cmd("on", f"medical send on {ADMIN}", "medical send: on")
        nothing_posted("no key", f"medical send results ehr patient=MRN-4711 {NURSE}", "no key yet", "nothing was sent")
        key = cmd("key", f"medical send key {ADMIN}", "new keys made")
        h.jwks = json.loads(re.search(r'\{"keys".*\}', key)[0])
        check("the key set is public", all("d" not in k for k in h.jwks["keys"]), h.jwks)

        nothing_posted("test", f"medical send test ehr {NURSE}",
                       "the server accepts the sign-in and takes results, none was sent")
        for setting, what in (("transaction", "cannot be used for sending: transaction"),
                              ("conditional_create", "Observation conditional create"),
                              ("create", "Observation create")):
            setattr(h, setting, False)
            nothing_posted(f"test without {setting}", f"medical send test ehr {NURSE}", what, never=("takes results",))
            setattr(h, setting, True)
        h.told_scopes = "system/Patient.rs"
        nothing_posted("test, create not granted", f"medical send test ehr {NURSE}",
                       "the sign-in was granted no scope for Observation create", never=("takes results",))
        h.told_scopes = ""
        nothing_posted("test, no scope named", f"medical send test ehr {NURSE}",
                       "says it can take results, but not whether this device may send them; none was sent",
                       never=("takes results",))
        h.told_scopes = None
        asked = len(h.seen)
        cmd("scope for results", f"medical send test noobs {NURSE}", "scope= has no system/Observation scope")
        cmd("scope for patients", f"medical send test nopat {NURSE}", "scope= has no system/Patient scope")
        cmd("test badpin", f"medical send test badpin {NURSE}", "the server's certificate was refused")
        check("these three asked the server nothing", len(h.seen) == asked, h.seen[asked:])

        drops("the tests")
        # ── Readings, and a patient of the admission list ───────────────────
        admit(mllp, "MRN-DIFF", "19800101")
        oximeter(phd, (970, 71))
        measured = datetime.datetime.now(UTC).replace(microsecond=0)
        cart(phd, 122, 79, 93, measured)
        devices = cmd("devices", "medical send list", "2 device(s)")
        for s, label in ((OXI, "Oximeter-4"), (CART, "BP-Cart-2")):
            short = re.search(rf"^  (\w{{12}})  .*system-id {s.hex()}", devices, re.M)
            cmd(label, f"medical send device {short[1]} {label} {ADMIN}", "label set")

        # ── Refused: no transaction reaches the server ──────────────────────
        for name, patient, why in (
            ("nobody", "MRN-NONE", "no patient with this ID was found"),
            ("two patients", "MRN-TWO", "more than one patient has this ID"),
            ("another birth date on the list", "MRN-DIFF", "two records of this patient differ in birth date or sex"),
            ("inactive", "MRN-OLD", "the patient record is not active"),
            ("deceased", "MRN-DEAD", "the patient is recorded as deceased"),
            ("no birth date", "MRN-NOBIRTH", "the patient record has no full birth date"),
            ("somebody else", "MRN-WRONG", "nothing was sent"),
        ):
            nothing_posted(name, f"medical send results ehr patient={patient} {NURSE}", why, "nothing was sent",
                           never=("Which device?",))
        h.conditional_create, asked = False, len(h.seen)
        nothing_posted("no conditional create", f"medical send results ehr patient=MRN-4711 {NURSE}",
                       "cannot be used for sending: Observation conditional create", "nothing was sent",
                       never=("Which device?", "TESTPERSON"))
        check("no conditional create: the patient was not looked up",
              not any("/Patient" in s[1] for s in h.seen[asked:]), h.seen[asked:])
        h.conditional_create = True
        nothing_posted("agent", f"fault as-agent medical send results ehr patient=MRN-4711 {NURSE}",
                       "refused - a person at the local console only")
        before = len(posts())
        _, done = release("Yes is not yes", "Oximeter-4", spo2, last="Yes")
        check("Yes is not yes: cancelled", "Cancelled; nothing was sent" in done, done)
        check("Yes is not yes: no POST", len(posts()) == before, h.seen[-4:])

        leaks("refused")

        # ── Accepted: what was confirmed is what arrives ────────────────────
        start = datetime.datetime.now(UTC)
        oximeter(phd, (970, 71))
        end = datetime.datetime.now(UTC)
        signed_in = h.sign_ins
        shown, done = release("oximeter", "Oximeter-4", [("SpO2", "97.0 %"), ("pulse rate", "71 /min")])
        check("oximeter: patient shown", "Patient: TESTPERSON, ZEBRANAME   born 1980-01-01   sex F" in shown, shown)
        ok = re.search(rf"TEST: ACCEPTED by ehr at \d\d:\d\d\. Reference ({REF}) \(first of 2\)", done)
        check("oximeter: accepted", ok, done)
        check("oximeter: one sign-in for search and results", h.sign_ins == signed_in + 1, h.sign_ins)
        got = h.observations[:]
        check("oximeter: one Observation per reading", len(got) == 2 and len(h.bundles) == 1, got)
        check("oximeter: values", sorted(v for o in got for v in values(o)) ==
              [("59408-5", "97.0", "%"), ("8867-4", "71", "/min")], got)
        check("oximeter: the right patient", {o["subject"]["reference"] for o in got} == {"Patient/pat-4711"}, got)
        slack = datetime.timedelta(seconds=3)
        check("oximeter: time of receipt", all(start - slack <= when(o) <= end + slack for o in got), got)
        check("oximeter: the note says so", [[n["text"] for n in o.get("note", [])] for o in got] == [[NOTE]] * 2, got)
        check("oximeter: only the label names the device", [o["device"] for o in got] ==
              [{"display": "Oximeter-4"}] * 2, got)
        check("oximeter: the reference finds the first", ok and got and got[0]["identifier"][0]["value"] == ok[1], done)

        _, done = release("cart", "BP-Cart-2", [("blood pressure", "systolic 122 mm[Hg], diastolic 79 mm[Hg]")])
        check("cart: accepted", "TEST: ACCEPTED by ehr" in done, done)
        got = h.observations[2:]
        check("cart: one panel, three components", len(got) == 1 and values(got[0]) == [
            ("8480-6", "122", "mm[Hg]"), ("8462-4", "79", "mm[Hg]"), ("8478-0", "93", "mm[Hg]")], got)
        check("cart: as measured, no note", got and when(got[0]) == measured and "note" not in got[0], got)

        # More than one TLS record holds (16 KiB): 16 reports of two readings.
        oximeter(phd, *((900 + i, 60 + i) for i in range(16)), sys_id=OXI2)
        drops("16 reports in a row")
        devices = cmd("third device", "medical send list", "3 device(s)")
        short = re.search(rf"^  (\w{{12}})  .*system-id {OXI2.hex()}", devices, re.M)
        cmd("Oximeter-5", f"medical send device {short[1]} Oximeter-5 {ADMIN}", "label set")
        stored = len(h.observations)
        _, done = release("many", "Oximeter-5", None)
        check("many: accepted", "TEST: ACCEPTED by ehr" in done and "(first of 32)" in done, done)
        got = h.observations[stored:]
        check("many: a body over 16 KiB", len(h.bundles[-1]) > 16384, len(h.bundles[-1]))
        check("many: all of them, each once", sorted(v[1] for o in got for v in values(o)) ==
              sorted([f"{90 + i // 10}.{i % 10}" for i in range(16)] + [str(60 + i) for i in range(16)]), got)

        leaks("accepted")

        # ── The reply is lost after the server stored the results ───────────
        h.script, stored, sent = ["drop"], len(h.observations), len(h.bundles)
        _, done = release("drop", "Oximeter-4", spo2)
        ref, n = open_send("drop", done)
        check("drop: the server has it", len(h.observations) == stored + 1, h.observations[stored:])
        cmd("drop: open", "medical send status", "1 result set(s) not confirmed", f"  {n}  ehr (test), 1 reading(s)",
            never=("MRN-4711", "97.0", "TESTPERSON"))
        h.conditional_create = False
        nothing_posted("drop: retry without conditional create", f"medical send retry {n} {NURSE}", "NOT CONFIRMED",
                       "the retry was not sent: the server cannot be used for sending: Observation conditional create")
        cmd("drop: still open", "medical send status", "1 result set(s) not confirmed")
        h.conditional_create = True
        signed_in = h.sign_ins
        cmd("drop: retry", f"medical send retry {n} {NURSE}", "TEST: ACCEPTED by ehr", ref)
        check("drop: still one copy", len(h.observations) == stored + 1, h.observations[stored:])
        check("drop: the same bytes", len(h.bundles) == sent + 2 and h.bundles[-1] == h.bundles[-2], h.bundles[sent:])
        check("drop: the retry signed in", h.sign_ins == signed_in + 1, h.sign_ins)
        cmd("drop: closed", "medical send status", "0 result set(s) not confirmed")

        # ── The server's statuses ───────────────────────────────────────────
        h.script, stored = [422], len(h.observations)
        _, done = release("422", "Oximeter-4", spo2)
        check("422: not delivered", "TEST: NOT DELIVERED - refused by ehr (422)" in done, done)
        cmd("422: nothing open", "medical send status", "0 result set(s) not confirmed")
        h.script = [503]
        _, done = release("503", "Oximeter-4", spo2)
        ref, n = open_send("503", done)
        check("422 and 503 stored nothing", len(h.observations) == stored, h.observations[stored:])
        h.script = [422]
        cmd("503: refused retry", f"medical send retry {n} {NURSE}", "NOT CONFIRMED", "the retry was refused (422)")
        cmd("503: accepted retry", f"medical send retry {n} {NURSE}", "TEST: ACCEPTED by ehr", ref)
        check("503: stored once", len(h.observations) == stored + 1, h.observations[stored:])

        leaks("not confirmed")

        # ── The sign-in ─────────────────────────────────────────────────────
        signed_in, sent = h.sign_ins, len(h.bundles)
        _, done = release("401", "Oximeter-4", spo2, before_yes=lambda: setattr(h, "token", "withdrawn"))
        check("401: not delivered", "TEST: NOT DELIVERED - refused by ehr (401)" in done, done)
        check("401: no second try by itself", (h.sign_ins, len(h.bundles)) == (signed_in + 1, sent), h.seen[-4:])
        _, done = release("after 401", "Oximeter-4", spo2)
        check("after 401: accepted", "TEST: ACCEPTED by ehr" in done, done)

        h.expires_in, signed_in = 59, h.sign_ins
        _, done = release("token about to end", "Oximeter-4", spo2)
        check("token about to end: accepted", "TEST: ACCEPTED by ehr" in done, done)
        check("token about to end: signed in again", h.sign_ins == signed_in + 2, h.sign_ins)
        jwks, before = h.jwks, len(posts())
        _, done = release("sign-in refused", "Oximeter-4", spo2, before_yes=lambda: setattr(h, "jwks", None))
        check("sign-in refused: not delivered", "TEST: NOT DELIVERED" in done, done)
        check("sign-in refused: no POST", len(posts()) == before, h.seen[-4:])
        nothing_posted("no sign-in, no patient", f"medical send results ehr patient=MRN-4711 {NURSE}",
                       "nothing was sent", never=("TESTPERSON",))
        h.jwks, h.expires_in = jwks, 300
        cmd("nothing left open", "medical send status", "0 result set(s) not confirmed")

        # ── What the device wrote down ──────────────────────────────────────
        cmd("history", "history", "medical send", never=("MRN-", "patient=", PW))
        # 7 patients and 1 server refused, 1 cancelled, 10 releases (one with a refused
        # sign-in at the end), 1 without a sign-in; 4 retries; 7 tests that
        # reached the server.  The chain has every row, audit.log rotates.
        con.run("audit verify", 120)  # writes the rows still queued for the chain
        out = con.run("python -c b=open('/var/log/audit.chain','rb').read(); print('CHAIN', [b.count(w) for w in "
                      "(b'send/lookup', b'send/deliver', b'send/test')])", 240)
        check("audit chain: every lookup, delivery and test", re.search(r"^CHAIN \[20, 14, 7\]", out, re.M), out)
        leaks("end")
        text = con.transcript()
        check("the server's text is never shown", SERVER_TEXT not in text, "")
    finally:
        if con is not None:
            con.close()
        web.shutdown()

    # ── What the server saw in all ──────────────────────────────────────────
    asked = {(m, "/fhir/r4" if m == "POST" and p.rstrip("/") == "/fhir/r4" else urlpath(p)) for m, p, _ in h.seen}
    check("only reads, sign-ins and transactions", asked == {
        ("GET", "/fhir/r4/.well-known/smart-configuration"), ("GET", "/fhir/r4/metadata"),
        ("GET", "/fhir/r4/Patient"), ("POST", "/auth/token"), ("POST", "/fhir/r4")}, asked)
    check("searches are strict", all(pref == "handling=strict" for m, p, pref in h.seen
                                     if m == "GET" and "/Patient?" in p), h.seen)
    check("the server found no other fault", set(h.problems) <= {"no key registered"}, h.problems)
    sent_text = b"".join(h.bundles)
    check("no name or MRN in a Bundle", not any(w in sent_text for w in (b"TESTPERSON", b"MRN-", OXI.hex().encode())), "")
    check("no panic", "panic" not in text.lower(), text[-900:])
    assert not wrong, f"{len(wrong)} of {len(wrong) + len(passed)} checks failed\n" + "\n".join(wrong)
    print(f"medical_send_fhir: ok ({len(passed)} checks, {len(h.bundles)} transactions, "
          f"{len(h.observations)} Observations, {h.sign_ins} sign-ins)")


def urlpath(path):
    return path.partition("?")[0]
