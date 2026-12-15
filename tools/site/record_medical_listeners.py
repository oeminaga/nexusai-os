#!/usr/bin/env python3
"""Record the four medical listeners for the site (docs/site/media).

Two steps, so a video can be drawn again without booting anything:

  capture   run by tools/medical_test_env/run_e2e.sh with E2E_RECORD=1
            (`make record-medical-listeners`): the kernel is already booted
            under QEMU with a serial FIFO and host port forwards.  This talks
            to the four listeners over mutual TLS with the e2e test
            certificates, types console lines into the guest, and writes
            every request, every reply and every console line it saw to a
            JSON transcript.
  render    draws the transcript as terminal-style frames with PIL and
            encodes one H.264 MP4 plus a poster per listener with ffmpeg.

What a frame shows:
  host$     a request the host client sent, then the bytes the device
            answered, decoded for reading (JSON indented, HL7 one segment
            per line, DICOM and 11073 fields named).  Long replies are cut
            and the cut is stated.
  device%   a line typed at the device console, then what the console
            printed.  The sign-in password is masked in the frame.
  #         a note written by this script, never device output.

Everything sent is synthetic test data made up in this file.  The kernel is
a lab build (`lab-no-mfa`: the sign-in code is not checked), which the
footer of every frame says.  Recorded under QEMU, not on a board.

A step whose reply is not the expected one is recorded as it happened and
reported; the run then exits non-zero so a wrong video is never published
by accident.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import ssl
import struct
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(REPO / "tools" / "medical_test_env"))

PW = "Lab-Bench-Passw0rd!"
MASK = "********"
SIGN_IN = f"--by lab {PW} 000000"

TITLES = {
    "fhir": "FHIR R4 listener, port 8443",
    "hl7": "HL7 v2 over MLLP listener, port 2575",
    "dicom": "DICOM SCP listener, port 11112",
    "ieee11073": "ISO/IEEE 11073-20601 manager, port 11073",
    "python": "The same protocol code from Python on the device",
}
FILES = {
    "fhir": "nexusai-fhir-qemu",
    "hl7": "nexusai-hl7-qemu",
    "dicom": "nexusai-dicom-qemu",
    "ieee11073": "nexusai-ieee11073-qemu",
    "python": "nexusai-medpy-qemu",
}
FOOTER = (
    "NexusAI OS under QEMU, mutual TLS 1.3. Synthetic test data. "
    "Lab build: the sign-in code is not checked."
)

# Device scripts for the Python scene.  Every line stays short: they are
# typed into the guest console with write/append.
PY_FHIR = """\
import fhir
print('profile:', fhir.profile()['url'])
d = {'resourceType': 'DeviceDefinition', 'id': 'pump-1'}
d['manufacturerString'] = 'Example Maker'
d['deviceName'] = [{'name': 'Example pump', 'type': 'user-friendly-name'}]
d['modelNumber'] = 'EP-1'
d['type'] = {'coding': [{'system': 'urn:example:types', 'code': 'pump'}]}
d['version'] = ['1.0.0']
print('conforms:', fhir.conforms(d))
del d['modelNumber']
print('conforms:', fhir.conforms(d))
for i in fhir.validate(d)['issue']:
    print(' ', i['severity'], i['expression'][0], '-', i['details']['text'])
"""

PY_HL7 = """\
import hl7
m = b'MSH|^~\\\\&|LAB1|HOSP|NEXUS|ICU|20261212||ORU^R01|PY-1|P|2.5.1\\r'
m += b'PID|1||SYN-0001^^^HOSP^MR||Example^Synthetic\\r'
m += b'OBR|1|PL1|FL1|24331-1^Lipid panel^LN\\r'
m += b'OBX|1|NM|2093-3^Cholesterol^LN||182|mg/dL|<200||||F\\r'
r = hl7.parse(m)
print(r['type'], r['patient']['patient_id'], r['patient']['family'])
for rep in r['reports']:
    for x in rep['obx']:
        print(' ', x['id_code'], x['id_text'], '=', x['value'], x['units'])
try:
    hl7.parse(b'MSH|^~\\\\&|LAB1|HOSP|N|I|2026||ORU^R01|PY-2|P|2.5.1\\rOBX|1|NM|X||1\\r')
except ValueError as e:
    print('refused:', e)
"""

PY_DICOM = """\
import dicom
try:
    paths = dicom.stored()
    print(len(paths), 'stored')
    for path, a in dicom.find(patient_id='DEMO-*'):
        print(' ', path[11:], a['patient_name'], a['study_date'], 'instance', a['instance_number'])
    print(dicom.info(open(paths[0], 'rb').read(4096))['transfer_syntax'])
except OSError as e:
    print('refused:', e)
try:
    print('file opened:', open('@FIRST@', 'rb').read(132)[128:])
except OSError as e:
    print('file refused:', e)
"""

PY_MOVE = """\
import os
for src, dst in (('/rec', '/var/r'), ('/rec/dicom', '/rec/d2')):
    try:
        os.rename(src, dst)
        print('moved', src)
    except OSError:
        print('move refused', src)
"""

PY_PHD = """\
import ieee11073 as phd
sys_mmhg = (phd.MDC_PRESS_BLD_NONINV_SYS, phd.MDC_DIM_MMHG, 120, 0)
dia_mmhg = (phd.MDC_PRESS_BLD_NONINV_DIA, phd.MDC_DIM_MMHG, 80, 0)
apdu = phd.build_prst_measurements([sys_mmhg, dia_mmhg], 1)
print('built', len(apdu), 'bytes')
r = phd.decode_report(apdu, 0x4E58)
print(r['form'], 'with', len(r['observations']), 'observations')
for o in r['observations']:
    print(' ', o['code_name'], o['value'], o['unit_name'])
"""

PY_KEPT = """\
import hl7, ieee11073
try:
    beds = hl7.census()
    print('census', len(beds))
    for b in beds:
        print(' ', b['point_of_care'] + '/' + b['room'] + '/' + b['bed'], b['patient_id'], b['family'])
    res = hl7.results()
    print('results', len(res))
    for x in res:
        print(' ', x['patient_id'], x['id_text'], x['value'], x['units'])
    ms = ieee11073.measurements()
    print('measurements', len(ms))
    for o in ms:
        print(' ', o['code_name'], o['value'], o['unit_name'])
except OSError as e:
    print('refused: errno', e.args[0])
"""

# ─── capture ────────────────────────────────────────────────────────────────

PROMPT_LINE = re.compile(r"\S+@\S+ \S* ?[%#$>]")
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b[()][A-Za-z0-9]|\x1b[=>]")


class Recorder:
    def __init__(self) -> None:
        self.scenes: dict[str, list[dict]] = {}
        self.problems: list[str] = []
        self._steps: list[dict] = []

    def scene(self, key: str) -> None:
        self._steps = self.scenes.setdefault(key, [])

    def step(self, title: str) -> None:
        self._steps.append({"title": title, "items": []})
        print(f"-- {title}")

    def item(self, who: str, cmd: str, out: list[str]) -> None:
        self._steps[-1]["items"].append({"who": who, "cmd": cmd, "out": out})
        for line in [cmd] + out:
            print(f"   {who:6} {line}")

    def note(self, text: str) -> None:
        self.item("note", text, [])

    def expect(self, label: str, ok: bool) -> None:
        if not ok:
            self.problems.append(label)
            print(f"   !! not as expected: {label}")


def clip(lines: list[str], keep: int) -> list[str]:
    if len(lines) <= keep:
        return lines
    return lines[:keep] + [f"... ({len(lines) - keep} more lines not shown)"]


def http_parts(raw: bytes) -> tuple[str, str]:
    head, _, body = raw.partition(b"\r\n\r\n")
    return head.split(b"\r\n", 1)[0].decode("latin-1"), body.decode("utf-8", "replace")


def pretty(body: str, keep: int) -> list[str]:
    try:
        text = json.dumps(json.loads(body), indent=1, ensure_ascii=False)
    except ValueError:
        text = body
    return clip(text.splitlines(), keep)


def console(g, line: str, quiet: float = 2.0, limit: float = 25.0) -> list[str]:
    """Type `line`, wait until the console has been quiet for `quiet`
    seconds, and return what it printed (escape sequences removed, the echo
    of the typed line dropped)."""
    mark = g.mark()
    g.send(line)
    end = time.time() + limit
    last, still = -1, time.time()
    while time.time() < end:
        size = g.mark()
        if size != last:
            last, still = size, time.time()
        elif time.time() - still >= quiet and size > mark:
            break
        time.sleep(0.2)
    text = ANSI.sub("", g.since(mark)).replace("\r", "")
    out = []
    for raw in text.split("\n"):
        s = raw.rstrip()
        # The echo of the typed line (after the prompt) and bare prompts.
        if not s or s.endswith(line) or PROMPT_LINE.fullmatch(s.strip()):
            continue
        out.append(s)
    return out


def capture(args) -> int:
    import clients
    import medstream_e2e as ms

    state = pathlib.Path(args.state_dir)
    clients.SERVER_CERT = pathlib.Path(args.server_cert)
    cert, key = state / "client.crt", state / "client.key"
    host = "127.0.0.1"
    g = ms.Guest(args.fifo_in, args.serial_log)
    r = Recorder()

    def ctx():
        return clients.make_ctx(cert, key)

    def device(line: str, **kw) -> list[str]:
        out = console(g, line, **kw)
        r.item("device", line, out)
        return out

    # The lab user the console views sign in as (lab-no-mfa build).
    g.run(f"user add lab admin {PW}", "", 5)
    time.sleep(3)
    g.send(f"user confirm lab {PW} 000000")
    time.sleep(3)

    # ── FHIR ────────────────────────────────────────────────────────────
    r.scene("fhir")
    r.step("1/5  What the device says it can do")
    status, raw = clients.fhir_get(host, args.fhir_port, "/fhir/metadata", ctx())
    _, body = http_parts(raw)
    cap = json.loads(body)
    r.item("host", "GET /fhir/metadata", [status] + pretty(body, 22))
    r.expect("metadata is 200", " 200 " in status + " ")
    res = {x["type"]: x for x in cap["rest"][0]["resource"]}
    r.note(
        "The statement lists only what has a route: "
        + ", ".join(sorted(res))
        + "."
    )

    r.step("2/5  The device describes itself, and names the profile it follows")
    status, raw = clients.fhir_get(
        host, args.fhir_port, "/fhir/DeviceDefinition/devdef-nexusai-001", ctx()
    )
    _, served = http_parts(raw)
    r.item("host", "GET /fhir/DeviceDefinition/devdef-nexusai-001", [status] + pretty(served, 24))
    r.expect("DeviceDefinition is 200", " 200 " in status + " ")

    r.step("3/5  Validate that resource against the profile")
    status, raw = clients.fhir_get(
        host, args.fhir_port, "/fhir/DeviceDefinition/$validate", ctx(), post=served.encode()
    )
    _, body = http_parts(raw)
    r.item("host", "POST /fhir/DeviceDefinition/$validate   (body: the resource above)",
           [status] + pretty(body, 20))
    r.expect("the served resource validates", '"error"' not in body and " 200 " in status + " ")

    r.step("4/5  Validate a resource that breaks the profile")
    broken = json.loads(served)
    broken.pop("modelNumber", None)
    broken["type"] = {"coding": [{"display": "no system, no code"}]}
    status, raw = clients.fhir_get(
        host, args.fhir_port, "/fhir/DeviceDefinition/$validate", ctx(),
        post=json.dumps(broken).encode(),
    )
    _, body = http_parts(raw)
    r.note("Same resource with modelNumber removed and a type coding without system or code.")
    r.item("host", "POST /fhir/DeviceDefinition/$validate   (body: the broken resource)",
           [status] + pretty(body, 24))
    r.expect("the broken resource is reported", '"error"' in body)
    r.note("Nothing is stored: $validate only answers.")

    r.step("5/5  A client without a certificate")
    try:
        status, raw = clients.fhir_get(
            host, args.fhir_port, "/fhir/metadata", clients.make_ctx(None, None)
        )
        got = [status or "(connection closed, no HTTP reply)"]
        r.expect("no certificate gets no 200", " 200 " not in status + " ")
    except (OSError, ssl.SSLError) as exc:
        got = [f"{type(exc).__name__}: {exc}"]
    r.item("host", "GET /fhir/metadata   (no client certificate)", got)
    r.note("Every listener requires a trusted client certificate (mutual TLS).")

    # ── HL7 ─────────────────────────────────────────────────────────────
    r.scene("hl7")

    def hl7(label: str, message: str) -> str:
        with clients.connect(host, args.mllp_port, ctx()) as tls:
            tls.sendall(ms.framed(message.encode()))
            ack = ms.read_frame(tls, 20).decode("utf-8", "replace")
        sent = [s for s in message.split("\r") if s]
        r.item("host", f"send {label}", sent)
        r.item("host", "reply", [s for s in ack.split("\r") if s])
        return ack

    msh = "MSH|^~\\&|{app}|HOSP|NEXUS|ICU|202612121015{n:02d}||{t}|{cid}|P|2.5.1\r"
    pid = "PID|1||SYN-0001^^^HOSP^MR||Example^Synthetic||19800102|F\r"
    adt = (
        msh.format(app="ADT1", n=0, t="ADT^A01^ADT_A01", cid="DEMO-A1")
        + "EVN|A01|20261212101455\r" + pid + "PV1|1|I|ICU^R12^B3^MAIN\r"
    )
    orm = (
        msh.format(app="OE1", n=10, t="ORM^O01", cid="DEMO-O1")
        + pid + "ORC|NW|PL1^OE|FL1||SC\rOBR|1|PL1|FL1|24331-1^Lipid panel^LN\r"
    )
    oru = (
        msh.format(app="LAB1", n=20, t="ORU^R01", cid="DEMO-R1")
        + pid + "OBR|1|PL1|FL1|24331-1^Lipid panel^LN\r"
        "OBX|1|NM|2093-3^Cholesterol^LN||182|mg/dL|<200||||F\r"
        "OBX|2|NM|2571-8^Triglyceride^LN||140|mg/dL|<150||||F\r"
    )
    bad = (
        msh.format(app="LAB1", n=30, t="ORU^R01", cid="DEMO-R2")
        + pid + "OBX|1|NM|2093-3^Cholesterol^LN||182|mg/dL|<200||||F\r"
    )

    r.step("1/6  An admission (ADT^A01)")
    r.expect("ADT is AA", "MSA|AA" in hl7("ADT^A01", adt))
    r.step("2/6  An order (ORM^O01)")
    r.expect("ORM is AA", "MSA|AA" in hl7("ORM^O01", orm))
    r.step("3/6  A result with two observations (ORU^R01)")
    r.expect("ORU is AA", "MSA|AA" in hl7("ORU^R01", oru))
    r.step("4/6  The same result again, and a result without its OBR segment")
    r.expect("repeat is AA", "MSA|AA" in hl7("ORU^R01 again (same sender, same control id)", oru))
    r.note("Acknowledged again, kept once (see the duplicates counter below).")
    r.expect("ORU without OBR is AE", "MSA|AE" in hl7("ORU^R01 with no OBR", bad))
    r.step("5/6  The console views need a sign-in")
    out = device("medical hl7 census")
    r.expect("census without sign-in is refused", any("sign-in required" in s for s in out))
    out = device(f"medical hl7 census {SIGN_IN}")
    r.expect("census shows one bed", any("1 row(s)" in s for s in out))
    r.step("6/6  Orders and results kept in memory")
    out = device(f"medical hl7 orders {SIGN_IN}")
    r.expect("orders shows one row", any("1 row(s)" in s for s in out))
    out = device(f"medical hl7 results {SIGN_IN}")
    r.expect("results shows two rows", any("2 row(s)" in s for s in out))
    r.note("Kept in RAM only. Never forwarded, never on the vitals bus, never an alarm.")

    # ── DICOM ───────────────────────────────────────────────────────────
    r.scene("dicom")
    hx = lambda v: "none" if v is None else f"0x{v:04X}"  # noqa: E731
    root = "1.2.826.0.1.3680043.9.7433.77"
    study, series = root + ".1", root + ".1.1"
    sop1, sop2 = series + ".1", series + ".2"
    obj1 = clients.build_sc_object(sop1, study, series, "DEMO^SYNTHETIC", "DEMO-0001", "20261212", 1)
    obj2 = clients.build_sc_object(sop2, study, series, "DEMO^SYNTHETIC", "DEMO-0001", "20261212", 2)

    r.step("1/5  Verification (C-ECHO)")
    with clients.connect(host, args.dicom_port, ctx()) as tls:
        tls.sendall(clients.DICOM_ASSOCIATE_RQ.read_bytes())
        pdu, _ = clients.read_pdu(tls)
        r.item("host", "A-ASSOCIATE-RQ (Verification)", [f"PDU 0x{pdu:02X} A-ASSOCIATE-AC" if pdu == 2 else f"PDU 0x{pdu:02X}"])
        tls.sendall(clients.DICOM_CECHO_PDATA.read_bytes())
        _, rsp, _ = clients.DimseReader(tls).message()
        field, status = clients.dicom_us(rsp, 0x0100), clients.dicom_us(rsp, 0x0900)
        r.item("host", "C-ECHO-RQ", [f"command {hx(field)} (C-ECHO-RSP)  status {hx(status)}"])
        r.expect("C-ECHO succeeds", field == 0x8030 and status == 0)
        tls.sendall(clients.A_RELEASE_RQ)
        clients.read_pdu(tls)

    with clients.connect(host, args.dicom_port, ctx()) as tls:
        r.step("2/5  Association for storage and query")
        tls.sendall(clients.build_associate_rq_store_find())
        pdu, body = clients.read_pdu(tls)
        ac = clients.parse_associate_ac(body)
        names = {
            clients.DICOM_CTX_STORE: "Secondary Capture Image Storage",
            clients.DICOM_CTX_FIND: "Study Root Query/Retrieve - FIND",
            clients.DICOM_CTX_STORE_EXPLICIT: "Secondary Capture, Explicit VR only",
        }
        lines = [f"PDU 0x{pdu:02X} A-ASSOCIATE-AC"]
        for cid, (result, ts) in sorted(ac["contexts"].items()):
            verdict = f"accepted, transfer syntax {ts}" if result == 0 else f"refused (result {result})"
            lines.append(f"  context {cid}  {names.get(cid, '?')}: {verdict}")
        r.item("host", "A-ASSOCIATE-RQ (three presentation contexts)", lines)
        r.note("Implicit VR Little Endian only: the Explicit-VR-only context is refused.")
        reader = clients.DimseReader(tls)

        r.step("3/5  Store two Secondary Capture images (C-STORE)")
        for mid, (uid, obj) in enumerate(((sop1, obj1), (sop2, obj2)), 1):
            field, status = clients.dicom_cstore(tls, reader, mid, uid, obj)
            r.item("host", f"C-STORE-RQ  SOP Instance {uid}  ({len(obj)} bytes)",
                   [f"command {hx(field)} (C-STORE-RSP)  status {hx(status)}"])
            r.expect("C-STORE succeeds", status == 0)
        field, status = clients.dicom_cstore(tls, reader, 3, root + ".9", obj2)
        r.item("host", f"C-STORE-RQ  SOP Instance {root}.9  (data set names {sop2})",
               [f"command {hx(field)} (C-STORE-RSP)  status {hx(status)}"])
        r.expect("mismatched identity is refused", status == clients.DICOM_STATUS_MISMATCH)
        r.note("0xA900: the data set's own UIDs differ from the command, so nothing is stored.")

        def find(mid: int, label: str, level: str, keys: dict) -> list[dict]:
            pairs = dict(keys)
            pairs[clients.T_QR_LEVEL] = level
            matches, status, problems = clients.dicom_cfind(
                tls, reader, mid, clients.dicom_ident(sorted(pairs.items()))
            )
            lines = []
            for m in matches:
                shown = [
                    f"{name}={m[tag]}"
                    for tag, name in (
                        (clients.T_PATIENT_ID, "PatientID"),
                        (clients.T_PATIENT_NAME, "PatientName"),
                        (clients.T_STUDY_DATE, "StudyDate"),
                        (clients.T_INSTANCE_NUMBER, "InstanceNumber"),
                        (clients.T_SOP_INSTANCE, "SOPInstanceUID"),
                        (clients.T_STUDY_UID, "StudyInstanceUID"),
                    )
                    if tag in m and (tag in keys)
                ]
                lines.append("  pending 0xFF00  " + "  ".join(shown))
            lines.append(f"  final   {hx(status)}  ({len(matches)} match(es))")
            r.item("host", f"C-FIND-RQ  {label}", lines)
            r.expect(f"C-FIND {label} is well formed", not problems and status == 0)
            return matches

        r.step("4/5  Query at study level (C-FIND, Study Root)")
        study_keys = {
            clients.T_STUDY_DATE: "", clients.T_PATIENT_NAME: "",
            clients.T_PATIENT_ID: "DEMO-0001", clients.T_STUDY_UID: "",
        }
        m = find(4, "level STUDY, PatientID = DEMO-0001", "STUDY", study_keys)
        r.expect("one study", len(m) == 1)
        study_keys[clients.T_PATIENT_ID] = ""
        study_keys[clients.T_PATIENT_NAME] = "DEMO^SYN*"
        find(5, "level STUDY, PatientName = DEMO^SYN*  (wildcard)", "STUDY", study_keys)

        r.step("5/5  Query at image level, and what is on the device")
        image_keys = {
            clients.T_STUDY_UID: study, clients.T_SERIES_UID: series,
            clients.T_SOP_INSTANCE: "", clients.T_INSTANCE_NUMBER: "",
        }
        m = find(6, "level IMAGE, in that study and series", "IMAGE", image_keys)
        r.expect("two images", len(m) == 2)
        tls.sendall(clients.A_RELEASE_RQ)
    listing = device("ls /rec/dicom")
    names = [w for line in listing for w in line.split() if w.endswith(".dcm")]
    r.expect("two stored files are listed", len(names) == 2)
    first_dicom = "/rec/dicom/" + (names[0] if names else "missing.dcm")
    r.note("Each object is a DICOM Part 10 file. A UID longer than 28 characters is stored under a hash of it.")

    # ── IEEE 11073 ──────────────────────────────────────────────────────
    r.scene("ieee11073")

    def hexs(b: bytes, n: int = 24) -> str:
        return b[:n].hex(" ") + (" ..." if len(b) > n else "")

    r.step("1/4  Association")
    with clients.connect(host, args.phd_port, ctx()) as tls:
        aarq = clients.build_aarq()
        tls.sendall(aarq)
        choice, payload = clients.read_apdu(tls)
        result = struct.unpack(">H", payload[:2])[0]
        r.item("host", f"AARQ  ({len(aarq)} bytes: {hexs(aarq, 12)})",
               [f"APDU 0x{choice:04X} AARE  result {result} (accepted)  data-proto 0x{struct.unpack('>H', payload[2:4])[0]:04X} (20601)"])
        r.expect("AARE accepted", choice == clients.APDU_AARE and result == 0)

        r.step("2/4  A confirmed measurement report")
        report = clients.build_confirmed_scan_prst(1)
        tls.sendall(report)
        choice, payload = clients.read_apdu(tls)
        r.note("Blood pressure 120 / 80 mmHg, in this project's compact report (private event type 0xF001).")
        r.item("host", f"PRST  confirmed event report, invoke-id 1  ({len(report)} bytes: {hexs(report, 12)})",
               [f"APDU 0x{choice:04X} PRST  invoke-id {struct.unpack('>H', payload[2:4])[0]}  "
                f"choice 0x{struct.unpack('>H', payload[4:6])[0]:04X} (RORS: report confirmed)"])
        r.expect("RORS confirms the report",
                 choice == clients.APDU_PRST and struct.unpack(">H", payload[4:6])[0] == 0x0201)
        tls.sendall(clients.apdu(clients.APDU_RLRQ, b"\x00\x00"))
        choice, _ = clients.read_apdu(tls)
        r.item("host", "RLRQ  (release)", [f"APDU 0x{choice:04X} RLRE"])

    r.step("3/4  An agent whose configuration the manager does not know")
    with clients.connect(host, args.phd_port, ctx()) as tls:
        tls.sendall(clients.build_aarq(0x4000))
        choice, payload = clients.read_apdu(tls)
        result = struct.unpack(">H", payload[:2])[0]
        r.item("host", "AARQ  dev-config-id 0x4000",
               [f"APDU 0x{choice:04X} AARE  result {result} (accepted-unknown-config)"])
        r.expect("unknown config is result 3", result == 3)
        tls.sendall(clients.build_confirmed_config_report(2, 0x4000))
        choice, payload = clients.read_apdu(tls)
        verdict = struct.unpack(">H", payload[20:22])[0] if len(payload) >= 22 else None
        r.item("host", "PRST  configuration report for 0x4000 (no objects)",
               [f"APDU 0x{choice:04X} PRST  ConfigReportRsp config 0x4000  result {verdict} (unsupported-config)"])
        r.expect("config report is unsupported-config", verdict == 1)
        tls.sendall(clients.apdu(clients.APDU_RLRQ, b"\x00\x00"))
        clients.read_apdu(tls)

    r.step("4/4  What the manager kept")
    out = device("medical ieee11073 measurements")
    r.expect("measurements without sign-in is refused", any("sign-in required" in s for s in out))
    out = device(f"medical ieee11073 measurements {SIGN_IN}")
    r.expect("measurements shows 120 and 80", any("120" in s for s in out) and any("80" in s for s in out))
    r.note("Kept in RAM only (8 agents x 32 measurements, 24 hours). Never an alarm.")

    # ── Python on the device ────────────────────────────────────────────
    r.scene("python")
    scripts = {
        "/var/med_fhir.py": PY_FHIR,
        "/var/med_hl7.py": PY_HL7,
        "/var/med_dicom.py": PY_DICOM.replace("@FIRST@", first_dicom),
        "/var/med_phd.py": PY_PHD,
        "/var/med_kept.py": PY_KEPT,
    }
    for path, src in scripts.items():
        g.put_script(path, src)

    def py(step: str, path: str, expect: list[str], quiet: float = 4.0) -> list[str]:
        r.step(step)
        r.item("note", f"{path}:", [])
        r.item("source", "", scripts[path].rstrip().split("\n"))
        out = device(f"python run {path}", quiet=quiet, limit=60)
        for needle in expect:
            r.expect(f"{path} prints {needle!r}", any(needle in s for s in out))
        return out

    py("1/6  fhir: the profile and its checker", "/var/med_fhir.py",
       ["conforms: True", "conforms: False", "DeviceDefinition.modelNumber"])
    py("2/6  hl7: the listener's parser", "/var/med_hl7.py",
       ["results SYN-0001", "2093-3 Cholesterol = 182 mg/dL", "refused:"])
    out = py("3/6  dicom: stored objects need the operator's switch", "/var/med_dicom.py",
             ["refused:", "file refused:"])
    r.expect("stored objects are refused while the switch is off", not any("DEMO^SYNTHETIC" in x for x in out))
    py("4/6  ieee11073: decode a report", "/var/med_phd.py",
       ["systolic", "120 mmHg", "80 mmHg"])
    out = py("5/6  Kept patient data needs the operator's switch", "/var/med_kept.py", ["refused"])
    r.expect("kept records are refused while the switch is off", not any("SYN-0001" in s for s in out))
    r.step("6/6  An administrator switches script access on")
    device(f"medstream enable mllp {SIGN_IN}")
    device(f"medstream enable ieee11073 {SIGN_IN}")
    device(f"medstream enable dicom {SIGN_IN}")
    out = device("python run /var/med_dicom.py", quiet=4.0, limit=60)
    for needle in ("2 stored", "DEMO^SYNTHETIC", "1.2.840.10008.1.2", "file opened: b'DICM'"):
        r.expect(f"stored objects show {needle!r}", any(needle in x for x in out))
    out = device("python run /var/med_kept.py", quiet=4.0, limit=60)
    for needle in ("census 1", "ICU/R12/B3 SYN-0001", "results 2", "measurements 2", "120 mmHg"):
        r.expect(f"kept records show {needle!r}", any(needle in s for s in out))
    r.note("An agent-started script is always refused. Each read is one audit row with a count, never a value.")

    # Not drawn (no title for this scene): the two `clear` verbs, so they
    # have run on a kernel at least here.
    r.scene("extra")
    r.step("clear")
    out = device(f"medical hl7 clear {SIGN_IN}")
    r.expect("hl7 clear forgets the records", any("forgotten" in s for s in out))
    out = device(f"medical hl7 results {SIGN_IN}")
    r.expect("results are empty after clear", any("0 row(s)" in s for s in out))
    device(f"medical ieee11073 measurements clear {SIGN_IN}")
    out = device(f"medical ieee11073 measurements {SIGN_IN}")
    r.expect("measurements are empty after clear", any("0 record(s)" in s for s in out))

    # Not drawn either: a script may not move the store or a directory
    # above it out from under the gate (switch on at this point).
    g.put_script("/var/med_move.py", PY_MOVE)
    out = device("python run /var/med_move.py", quiet=4.0, limit=20)
    r.expect("a script cannot rename /rec or /rec/dicom",
             sum("move refused" in x for x in out) == 2 and not any("moved" in x for x in out))
    out = device("ls /rec/dicom")
    r.expect("the store is where it was", sum(".dcm" in x for x in out) == 2)

    out_path = pathlib.Path(args.transcript)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps({"scenes": r.scenes, "problems": r.problems}, indent=1)
    out_path.write_text(text.replace(PW, MASK))
    print(f"record: transcript {out_path}")
    if r.problems:
        print("record: NOT AS EXPECTED: " + "; ".join(r.problems), file=sys.stderr)
        return 1
    return 0


# ─── render ─────────────────────────────────────────────────────────────────

W, H = 1280, 720
PAD_X, HEAD_H, FOOT_H = 26, 46, 34
FONT_PX, LINE_H = 17, 22
BG, HEAD_BG = (13, 17, 23), (22, 27, 34)
C_TITLE, C_STEP, C_OUT = (230, 237, 243), (255, 255, 255), (201, 209, 217)
C_HOST, C_DEV, C_NOTE, C_DIM = (86, 211, 100), (227, 179, 65), (121, 192, 255), (139, 148, 158)
PROMPT = {
    "host": ("host$ ", C_HOST),
    "device": ("device% ", C_DEV),
    "note": ("# ", C_NOTE),
    "source": ("", C_DIM),
}
FPS = 15


def render(args) -> int:
    from PIL import Image, ImageDraw, ImageFont

    data = json.loads(pathlib.Path(args.transcript).read_text())
    if data.get("problems") and not args.force:
        print("record: transcript has problems; not rendering (--force overrides)", file=sys.stderr)
        return 1
    if shutil.which("ffmpeg") is None:
        print("record: ffmpeg not found", file=sys.stderr)
        return 2

    def font(px: int, bold: bool = False):
        for path, index in (
            ("/System/Library/Fonts/Menlo.ttc", 1 if bold else 0),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono%s.ttf" % ("-Bold" if bold else ""), 0),
        ):
            try:
                return ImageFont.truetype(path, px, index=index)
            except OSError:
                continue
        return ImageFont.load_default()

    mono, bold, small = font(FONT_PX), font(FONT_PX, True), font(14)
    char_w = mono.getlength("M")
    cols = int((W - 2 * PAD_X) / char_w)
    rows = (H - HEAD_H - FOOT_H - 2 * 12) // LINE_H

    def wrap(text: str, first: int) -> list[str]:
        """Hard wrap: `first` columns are taken by the prompt on line one;
        continuation lines are indented to match."""
        width = cols - first
        parts = [text[i : i + width] for i in range(0, len(text), width)] or [""]
        return parts

    def frame(scene_title: str, step_title: str, lines: list[tuple]) -> "Image.Image":
        img = Image.new("RGB", (W, H), BG)
        d = ImageDraw.Draw(img)
        d.rectangle([0, 0, W, HEAD_H], fill=HEAD_BG)
        d.text((PAD_X, 13), scene_title, font=bold, fill=C_TITLE)
        d.rectangle([0, H - FOOT_H, W, H], fill=HEAD_BG)
        d.text((PAD_X, H - FOOT_H + 9), FOOTER, font=small, fill=C_DIM)
        y = HEAD_H + 12
        d.text((PAD_X, y), step_title, font=bold, fill=C_STEP)
        y += LINE_H + 6
        for prompt, pcolor, text, tcolor in lines[-(rows - 2):]:
            x = PAD_X
            if prompt:
                d.text((x, y), prompt, font=bold, fill=pcolor)
            x += int(char_w * len(prompt if prompt.strip() else prompt))
            d.text((x, y), text, font=mono, fill=tcolor)
            y += LINE_H
        return img

    out_dir = pathlib.Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    for key, steps in data["scenes"].items():
        if key not in TITLES or (args.only and key not in args.only.split(",")):
            continue
        title = TITLES[key]
        with tempfile.TemporaryDirectory() as tmp:
            tmpdir = pathlib.Path(tmp)
            shots: list[tuple[pathlib.Path, float]] = []

            def shoot(img, seconds: float) -> None:
                path = tmpdir / f"f{len(shots):04d}.png"
                img.save(path)
                shots.append((path, seconds))

            poster = None
            for step in steps:
                lines: list[tuple] = []
                for it in step["items"]:
                    prompt, color = PROMPT[it["who"]]
                    indent = " " * len(prompt)
                    cmd = it["cmd"].replace(PW, MASK)
                    for i, part in enumerate(wrap(cmd, len(prompt))):
                        lines.append((prompt if i == 0 else indent, color,
                                      part, C_NOTE if it["who"] == "note" else C_TITLE))
                    if it["who"] == "source":
                        lines.clear()  # the "# <path>:" note re-drawn with the listing
                        lines.append(("# ", C_NOTE, "the script", C_NOTE))
                    elif it["who"] != "note":
                        shoot(frame(title, step["title"], lines), 0.9)
                    for raw in it["out"]:
                        for part in wrap(raw.replace(PW, MASK).expandtabs(4), len(prompt)):
                            lines.append((indent, color, part, C_DIM if it["who"] == "source" else C_OUT))
                    hold = 1.6 if it["who"] == "note" else min(7.0, 1.8 + 0.22 * len(it["out"]))
                    img = frame(title, step["title"], lines)
                    shoot(img, hold)
                    lines.append(("", color, "", C_OUT))
                shots[-1] = (shots[-1][0], shots[-1][1] + 1.2)
                if poster is None or step is steps[min(2, len(steps) - 1)]:
                    poster = img
            listing = tmpdir / "list.txt"
            with listing.open("w") as f:
                for path, seconds in shots:
                    f.write(f"file '{path}'\nduration {seconds:.2f}\n")
                f.write(f"file '{shots[-1][0]}'\n")
            mp4 = out_dir / f"{FILES[key]}.mp4"
            subprocess.run(
                ["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0",
                 "-i", str(listing), "-vf", f"fps={FPS},format=yuv420p",
                 "-c:v", "libx264", "-preset", "slow", "-crf", "24", "-tune", "stillimage",
                 "-movflags", "+faststart", str(mp4)],
                check=True,
            )
            jpg = out_dir / f"{FILES[key]}-poster.jpg"
            poster.save(jpg, quality=88)
            total = sum(s for _, s in shots)
            print(f"record: {mp4} ({mp4.stat().st_size // 1024} KiB, {total:.0f} s), {jpg.name}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="mode", required=True)
    c = sub.add_parser("capture")
    c.add_argument("--fifo-in", required=True)
    c.add_argument("--serial-log", required=True)
    for name in ("fhir", "mllp", "dicom", "phd"):
        c.add_argument(f"--{name}-port", type=int, required=True)
    c.add_argument("--state-dir", required=True)
    c.add_argument("--server-cert", required=True)
    c.add_argument("--transcript", required=True)
    d = sub.add_parser("render")
    d.add_argument("--transcript", required=True)
    d.add_argument("--out-dir", default=str(REPO / "docs" / "site" / "media"))
    d.add_argument("--only", default="")
    d.add_argument("--force", action="store_true")
    args = ap.parse_args()
    return capture(args) if args.mode == "capture" else render(args)


if __name__ == "__main__":
    sys.exit(main())
