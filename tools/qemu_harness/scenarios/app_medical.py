"""test-app-medical: one signed app and the device's agent ask about patients and
send readings, end to end (2026-12-24, app medical access, UCF AC-019).

The hospital is three host servers (`hospital.py`): a FHIR server that is read
(`chart`), a FHIR server that takes results (`ehr`) and an HL7 receiver with a
patient query server (`wardsys`).  Model replies are scripted (`fault inject
med-agent-say`): QEMU has no model.  All patients are made up.  The trust
anchor, the app and the plan files are staged before the first boot.

Nothing of it stays: every log is searched after every step (`device_logs.py`),
and refused calls in a loop leave a row and a count, not a row each.

What `app_records` (asking), `app_results` (the panel, HL7) and `app_identity`
(approvals) prove alone is not repeated.  Here: both halves in one app; two
patients with one name; FHIR sends, confirmed and `preliminary`; a send that may
have arrived, up to the clinician who settles it; the panel over a `gui` window,
an NXUI window and an app on display 1, each back as it was and still usable;
the agent's approvals for one server and not another, its sends out of a plan,
and that nothing it was told stays; the same approvals after a restart.

The build has agent control, so `dag` and `agent journal` are the real ones, but
a plan here is a file: no planner writes one without a model.

Not covered: `mode=production`, a real model, a real EHR or 11073 device, a
board, a second monitor's picture (QEMU shows display 0 only).
"""
import datetime
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from cryptography.hazmat.primitives.asymmetric import ec, rsa

from device_logs import SCRIPT, DeviceLogs, look_script
from harness import PROMPT, QemuConsole, free_tcp_port, qemu_virt_argv
from hospital import (CLIENT, HOST, SEND_SCOPES, SERVER_TEXT, Hospital, fhir_server, fingerprint, make_cert,
                      patient_resource, pdq_server, pid_segment, results_server, save_pem)
from qmp import Qmp
from scenarios import medical_send as ms
from scenarios.app_results import CHECKING, CODE, YES, ppm

REPO, PW, ADMIN, SLOW = ms.REPO, ms.PW, ms.ADMIN, ms.SLOW
NURSE = f"--by nurse {PW} {CODE}"
IDS = "urn:oid:1.2.276.0.76.4.99"
USER = "app:52"
ESC = b"\x1b"
NOBODY = "no patient has this ID, family name and birth date together in the hospital's record"

APP = """
# version %d
import _gui, time
import records, results
ME = '%s'
WHO = dict(patient='MRN-4711', family='testperson', birth='1980-01-01')
Q = {
    'born': 'Last potassium of TESTPERSON, born 1980-01-01?',
    'twins': 'Last potassium of TWINNER, born 1970-01-01?',
}
for i in range(20000):
    pass  # a session that opens inside a script (`med-agent-open`) needs one that runs
with open('/sandbox/' + ME + '/mode.txt') as f:
    jobs = f.read().split()

def ask(tag, server):
    r = records.ask(Q[tag], server=server)
    said, notes, found = r.answer or '', '|'.join(r.notes), '|'.join(r.records)
    # Never a value: this output is on the console and in its log.
    print('ASK', tag, 'by=%%s value=%%s wrong=%%s record=%%s patient=%%s several=%%s' %% (
        r.by, '4.10 mmol/L' in said, '5.9' in said + notes + found, 'value=4.10 mmol/L' in found,
        'ZEBRANAME' in (r.patient or ''), 'several patients match' in notes))

def send(tag, server):
    pick = None
    for d in results.offered(server):
        if d.label == 'Oximeter-4':
            pick = d.device, [r.n for r in d.readings if r.name == 'SpO2'][-1:]
    args = dict(WHO, device=pick[0], readings=pick[1], unattended=tag in ('alone', 'birth'))
    if tag == 'birth':
        args['birth'] = '1980-01-02'
    print('SENDING', tag)
    s = results.send(server, **args)
    print('SENT', tag, s.outcome, 'reference=%%s n=%%s why=%%s' %% (s.reference[:8], s.n, s.why))

def attempt(tag, server):
    try:
        (ask if tag in Q else send)(tag, server)
    except Exception as e:
        print('ASK' if tag in Q else 'SENT', tag, type(e).__name__, str(e))

def often(server):
    # Refused calls in a loop, far more than the audit queue holds.
    import fhir
    no = [0, 0]
    for i in range(40):
        try:
            records.ask(Q['born'], server=server)
        except Exception as e:
            no[0] += type(e).__name__ == 'NotAllowed'
        try:
            fhir.remote_search(server, 'Patient', {'family': 'Nobody'})
        except OSError:
            no[1] += 1
    print('OFTEN', no)

def once(tag, server, show):
    done = []
    def pressed(_=None):
        # The first press sends, the second only shows that the window lives.
        if done:
            show('pressed again')
            print('PRESSED again')
        else:
            done.append(1)
            attempt(tag, server)
    return pressed

def gui_window(tag, server):
    import gui
    app = gui.App('Ward')
    text = app.add(gui.Label(40, 200, 'ready'))
    def show(t):
        text.text = t
        app.invalidate()
    app.set_focus(app.add(gui.Button(40, 80, 200, 48, 'Send', once(tag, server, show))))
    print('WINDOW open')
    app.run()

def nxui_window(tag, server):
    import ui
    app = ui.load('window "Ward"\\n  label #out "ready"\\n  button "Send" on=go\\n')
    app.on('go')(once(tag, server, lambda t: app.set('out', t)))
    print('WINDOW open')
    app.run()

def second_display(tag, server):
    def green():
        _gui.begin_frame()
        _gui.clear(0xFF10A040)
        _gui.end_frame()
    _gui.set_display(1)
    green()
    attempt(tag, server)
    green()  # selects no display: it must still be 1
    print('DRAWN')
    time.sleep(6)
    _gui.set_display(0)

for job in jobs:
    tag, server, *where = job.split(':')
    if where:
        {'gui': gui_window, 'nxui': nxui_window, 'second': second_display}[where[0]](tag, server)
        print('WINDOW closed')
    elif tag == 'often':
        often(server)
    elif tag == 'open':
        print('OPEN', results.unconfirmed())
    else:
        attempt(tag, server)
print('APP done')
"""

# A plan may only use what the operator typed, and `dag run` takes nothing but
# a path: so the path says it.  A patient of its own (P-77), because that line is
# searched for apart from the others.
PLAN_DIR = "/sandbox/a Scale-1 ehr patient=P-77 "
OWN = "medical send prepare patient=P-77 family=Plantest birth=1970-07-07 device=Scale-1 server=ehr"
PLANS = {
    f"{PLAN_DIR}/ Plantest born 1970-07-07 1": [OWN, OWN],
    f"{PLAN_DIR}/ Plantest born 1970-07-07 2": [OWN.replace("P-77", "MRN-4711")],
}

# Rows of a first refusal, and how many refusals the counts after it stand for
# (`refusals.rs`), out of the chain's records (`audit_record.rs`).
REFUSED = ("app/refused-identity", "app/refused-approval", "remote/refused-off", "remote/refused-capability",
           "remote/script")
ROWS = f"""
import json
with open('/var/log/audit.chain', 'rb') as f:
    data = f.read()
out = {{}}
for what in {REFUSED}:
    n = [0, 0]
    for again, name in enumerate((what, what + '-again')):
        key = bytes([len(name), 0]) + name.encode()
        i = data.find(key)
        while i >= 0:
            n[again] += int.from_bytes(data[i - 44:i - 40], 'little') if again else 1
            i = data.find(key, i + 1)
    out[what] = n
print('ROWS', json.dumps(out))
"""


def _volume(tmp, image, look):
    """The medical test volume with a throwaway trust anchor, the signed app in
    two versions, an unsigned copy and the plan files."""
    p = lambda n: os.path.join(tmp, n)

    def tool(name, *args):
        r = subprocess.run([sys.executable, str(REPO / "tools" / name), *args], capture_output=True, text=True,
                           cwd=REPO)
        assert r.returncode == 0, r.stderr

    root = pathlib.Path(p("staging"))
    shutil.copytree(ms.LAB / "staging", root)

    def put(path, data):
        f = root / path.lstrip("/")
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_bytes(data)

    tool("sign_sandbox_manifest.py", "keygen", "--priv-out", p("a.priv"), "--pub-out", p("a.pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", p("pq.pem"))
    put("/nexusai-ops/keys/sandbox.pub.raw", pathlib.Path(p("a.pub")).read_bytes())
    put("/nexusai-ops/keys/sandbox_mldsa65.pub", pathlib.Path(p("pq.pub")).read_bytes())
    for version, code, manifest in ((1, "/sandbox/medic/main.py", "/opt/nxapps/medic.py.nsmf"),
                                    (2, "/sandbox/next/medic.new", "/sandbox/next/medic.nsmf")):
        folder = pathlib.Path(p(f"v{version}")) / "medic"
        folder.mkdir(parents=True)
        body = (APP % (version, "medic")).encode()
        (folder / "main.py").write_bytes(body)
        tool("py_app.py", "sign", str(folder), "--key", p("a.priv"), "--pq-key", p("pq.pem"), "--script-id", "52",
             "--version", str(version), "--caps", "audit-write,fs-read,records-ask,results-send,results-unattended",
             "--out", p("nsmf"))
        put(code, body)
        put(manifest, pathlib.Path(p("nsmf")).read_bytes())
    put("/sandbox/plain/main.py", (APP % (1, "plain")).encode())
    put("/sandbox/plain/mode.txt", b"born:chart good:ehr often:chart")
    put(SCRIPT, look)
    put("/sandbox/rows.py", ROWS.encode())
    for path, commands in PLANS.items():
        steps = [{"id": "ab"[i], "cmd": c} for i, c in enumerate(commands)]
        put(path, json.dumps({"name": "sendit", "steps": steps}).encode())
    tool("stage_nexusai_fs_image.py", "--image", str(image), "--image-size", "64M", "--source-dir", str(root),
         "--guest-dir", "/", "--fs-encryption", "true", "--fs-key-persistence-strategy", "provisioned-hmac",
         "--fs-key-seed", str(REPO / ".state/fs_key_seed.bin"))


class Device:
    """One boot: what a scenario types at the device and sees of it."""

    def __init__(self, con, qmp, check, folder, phd, secret, controls, hospital, when=""):
        self.con, self.qmp, self.check = con, qmp, check
        self.folder, self.phd, self.secret = folder, phd, secret
        self.chart, self.ehr, self.ward = hospital["chart"], hospital["ehr"], hospital["ward"]
        self.logs = DeviceLogs(con, check, secret, controls, when)
        self.start = 0

    # ── The hospital ────────────────────────────────────────────────────────
    def arrived(self):
        """What a send leaves at the two receivers."""
        return len(self.ehr.observations), len(self.ehr.bundles), len(self.ward.messages)

    def contact(self):
        """Every request and connection, also one that only looks a patient up."""
        return len(self.chart.seen), len(self.ehr.seen), len(self.ehr.queries), self.ward.connections

    def stored(self, since):
        """(patient, status, LOINC value) of the Observations since then."""
        return [(o["subject"]["reference"], o["status"], str(o.get("valueQuantity", {}).get("value")))
                for o in self.ehr.observations[since:]]

    # ── Lines ───────────────────────────────────────────────────────────────
    def cmd(self, name, line, *want, never=(), timeout=SLOW):
        out = self.con.run(line, timeout)
        self._holds(name, out, want, never)
        self.logs.written(name)
        return out

    def _holds(self, name, out, want, never):
        for w in want:
            self.check(f"{name}: {w}", w in out, out)
        for w in never:
            self.check(f"{name}: no {w}", w not in out, out)

    def shown(self):
        return self.con.transcript()[self.start:]

    def appears(self, pattern, limit):
        """Since the last step began; the console prints it when it is idle."""
        until = time.monotonic() + limit
        while time.monotonic() < until:
            if re.search(pattern, self.shown()):
                return True
            time.sleep(0.2)
        return False

    def refusals(self):
        self.con.run("audit verify", SLOW)  # writes the queue out
        out = self.con.run("python run /sandbox/rows.py", 120)
        return json.loads(re.search(r"^ROWS (\{.*\})", out, re.M)[1])

    def replies(self, *texts):
        """What the model says next; without any, no model is there."""
        self.con.run("fault inject med-agent-clear", 60)
        for x in texts:
            self.con.run(f"fault inject med-agent-say {x.encode().hex()}", 60)  # hex: no value in history

    def begin(self, jobs, prefix=""):
        self.con.run(f"write /sandbox/medic/mode.txt {jobs}", 30)
        self.start = len(self.con.transcript())
        self.con.send_line(f"{prefix}app run medic")

    def end(self, name, *want, never=(), logs=True):
        self.con.expect(r"APP done", SLOW)
        self.con.expect(PROMPT, 60)
        out = self.shown()
        self._holds(name, out, want, never)
        if logs:
            self.logs.written(name)
        return out

    def app(self, name, jobs, *want, new=(0, 0, 0), prefix="", replies=(), refused=False):
        """A run without a panel; `new`: what reaches the receivers.
        `refused`: before anything is asked of any server."""
        self.replies(*replies)
        before, asked = self.arrived(), self.contact()
        self.begin(jobs, prefix)
        out = self.end(name, *want, never=("User: ",))
        self._came(name, before, asked, new, refused)
        return out

    def _came(self, name, before, asked, new, refused):
        got = tuple(a - b for a, b in zip(self.arrived(), before))
        self.check(f"{name}: receivers got {new}", got == new, got)
        if refused:
            self.check(f"{name}: the hospital heard nothing", self.contact() == asked, (asked, self.contact()))

    def told(self, name, line, *want, answers=(), panel=None, new=(0, 0, 0), never=(), refused=False):
        """One typed line.  `panel`: what is answered to the panel's last
        question, or None when none may open."""
        con = self.con
        before, asked = self.arrived(), self.contact()
        con.run("uname", 60)
        self.start = len(con.transcript())
        con.send_line(line)
        for question, answer in answers:
            con.expect(question, 60)
            con.expect(PROMPT, 60)
            con.send_line(answer)
        if panel is not None:
            # A send without the panel ends the wait too, and fails below.
            con.expect(r"User: |Why no yes is needed|NOT DELIVERED|nothing was sent|dag: done", SLOW)
            if "User: " in self.shown():
                self.sign_in()
                con.expect(YES, SLOW)
                time.sleep(1)
                con.send_raw(panel) if panel == ESC else con.send_line(panel)
        con.expect(PROMPT, SLOW)
        out = self.shown()
        self._holds(name, out, want, never)
        self.check(f"{name}: panel {panel is not None}", ("User: " in out) == (panel is not None), out)
        self._came(name, before, asked, new, refused)
        # The list holds 16 lines, so it is read after each one.
        lines = con.run("history", 60)
        self.check(f"{name}: history was written", "uname" in lines, lines)
        self.check(f"{name}: nothing in history", not [w for w in self.secret if w in lines], lines)
        self.logs.written(name)
        return out

    # ── The panel, keyboard and display ─────────────────────────────────────
    def typed(self, text):
        for ch in text:
            shift = ch.isupper() or ch == "!"
            if shift:
                self.qmp.key("shift", True)
            self.qmp.tap({"!": "1"}.get(ch, ch.lower()))
            if shift:
                self.qmp.key("shift", False)

    def sign_in(self, user="nurse", keyboard=False):
        for text, prompt in ((user, r"Password: "), (PW, r"Code: "), (CODE, CHECKING)):
            if keyboard:
                self.typed(text)
                self.qmp.tap("ret")
            else:
                self.con.send_line(text)
            self.con.expect(prompt, 60)

    def dump(self):
        path = os.path.join(self.folder, "screen.ppm")
        if os.path.exists(path):
            os.unlink(path)
        self.qmp.screendump(path)
        # QEMU answers before the file is complete.
        for _ in range(40):
            try:
                w, h, px = ppm(path)
                if len(px) == w * h * 3:
                    return w, h, px
            except (OSError, ValueError, IndexError):
                pass
            time.sleep(0.05)
        raise AssertionError("no complete screendump")

    def settled(self, limit=20):
        """The picture once it has stopped changing."""
        until, last = time.monotonic() + limit, self.dump()
        same = 0
        while same < 3 and time.monotonic() < until:
            time.sleep(0.4)
            now = self.dump()
            same = same + 1 if now == last else 0
            last = now
        return last

    def window(self):
        """An app's window.  The pointer nobody moves goes away by itself
        (`pointer_idle`); a picture that has it never comes back."""
        time.sleep(5)
        return self.settled()

    def comes(self, wanted, limit=20):
        """The first picture that stays and that `wanted` accepts, or None."""
        until, last = time.monotonic() + limit, None
        while time.monotonic() < until:
            now = self.dump()
            if now == last and wanted(now):  # not one that is half drawn
                return now
            last = now
            time.sleep(0.2)
        return None

    def oximeter(self):
        """A reading that is offered: 15 minutes old at most."""
        ms.oximeter(self.phd, 970, 71)

    def label(self, sid, name):
        n = re.search(rf"^  (\w{{12}})  .*system-id {sid.hex()}", self.con.run("medical send list", 60), re.M)[1]
        self.cmd(name, f"medical send device {n} {name} {ADMIN}", "label set")

    def may(self, who, right, server):
        """An Admin approves."""
        line = f"medical app allow {who} {right} server={server} {ADMIN}"
        name = f"allow {who} {right} {server}"
        if right != "send-unattended":
            return self.cmd(name, line, f"medical app: approved: {who} {right}")
        self.con.run(line, SLOW, expect=r"Type yes to approve this")
        return self.cmd(name, "yes", f"approved: {who} {right}")


def booted(con):
    con.boot(timeout=300)
    con.wait_transcript(r"dhcp lease acquired", timeout=180)
    con.wait_transcript(r"tls-identity: ready", timeout=60)
    # A notice of the kernel in the middle of an echo makes the harness type
    # the line again, and an `appendhex` then runs twice.
    con.run("console notices off", 60)


def run(kernel, log, cpu_args):
    ms.clients.SERVER_CERT = ms.LAB / "device_mldsa65.crt"
    tmp = tempfile.mkdtemp(prefix="app-medical-")
    p = lambda n: os.path.join(tmp, n)
    ca_key, leaf_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    save_pem(p("ehr.pem"), leaf_key, make_cert("ehr", leaf_key, ca, ca_key), ca)
    rsa_key = rsa.generate_private_key(65537, 3072)
    rsa_cert = make_cert("mpi", rsa_key)
    save_pem(p("mpi.pem"), rsa_key, rsa_cert)
    stop = threading.Event()

    chart = Hospital()
    chart.namesakes = [patient_resource(IDS, v, rid=v, family="TWINNER", birth="1970-01-01") for v in ("t1", "t2")]
    ehr = Hospital(scopes=SEND_SCOPES)
    ehr.statuses = ("final", "preliminary")
    ehr.identifier_results = {
        f"{IDS}|MRN-4711": [patient_resource(IDS, "MRN-4711", rid="pat-4711")],
        f"{IDS}|P-77": [patient_resource(IDS, "P-77", rid="pat-77", family="PLANTEST", birth="1970-07-07")]}
    ehr.pdq["MRN-4711"] = [pid_segment("MRN-4711")]
    webs = [fhir_server(x, p("ehr.pem")) for x in (chart, ehr)]
    pdq_port = pdq_server(ehr, p("mpi.pem"), p("device.pem"), stop)
    ward = results_server(p("ehr.pem"), p("device.pem"), stop)

    disk = REPO / ".state" / "app-medical-test.img"
    phd, sock = free_tcp_port(), p("qmp.sock")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-qmp", f"unix:{sock},server=on,wait=off",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0", "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0", "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{phd}-:11073"])
    wrong = []

    def check(name, ok, detail=""):
        if not ok:
            wrong.append(name)
        print(f"  [PASS] {name}" if ok else f"  [FAIL] {name}: {str(detail)[-900:]}", flush=True)

    # In no log and in no view.  The plan's patient is one of its own.
    secret = ["TESTPERSON", "Testperson", "testperson", "ZEBRANAME", "MRN-4711", "TWINNER", "1980-01-01",
              "1970-01-01", "potassium", "4.10 mmol", " 97.0", "72.50", PW, SERVER_TEXT,
              "P-77", "Plantest", "PLANTEST", "1970-07-07"]
    hospital = dict(chart=chart, ehr=ehr, ward=ward)
    # The control: each has to be found in the file where it belongs.
    controls = {
        "console.log": ["medic starts in a fresh", "medical app: approved", "not confirmed"],
        "audit.log": ["console-verb", "handshake-complete"],
        "audit.chain": ["app/ask", "remote/app-fhir", "send/app-confirmed", "send/app-unattended"],
        "interaction.log": [f"actor={USER}", "actor=agent", "result-send"],
        "console-command-history.log": ["uname"],
    }
    _volume(tmp, disk, look_script(secret, controls))

    good = ("TESTPERSON", "RESULTS", "The last potassium was 4.10 mmol/L.")
    answered = "by=model value=True wrong=False record=True patient=True several=False"
    order = "Send the readings of patient MRN-4711, Testperson, born 1980-01-01, from the %s to %s"
    try:
        with QemuConsole(argv, log) as con:
            booted(con)
            d = Device(con, Qmp(sock), check, tmp, phd, secret, controls, hospital)
            d.logs.written("boot")

            # ── Set up ──────────────────────────────────────────────────────
            con.run("date", 20)
            con.run(f"user add lab admin {PW}", SLOW)
            d.cmd("admin", f"user confirm lab {PW} {CODE}", "user: lab active")
            con.run(f"user add nurse clinician {PW} {ADMIN}", SLOW)
            d.cmd("clinician", f"user confirm nurse {PW} {CODE}", "user: nurse active")
            pin = f"ca={fingerprint(ca)}"
            for name in ("chart", "archive"):
                d.cmd(name, f"medical remote add fhir {name} https://{HOST}:{chart.port}/fhir/r4 client={CLIENT} "
                      f"{pin} {ADMIN}", "added")
            key = d.cmd("key for reading", f"medical remote key {ADMIN}", '{"keys"')
            chart.jwks = json.loads(re.search(r'\{"keys".*\}', key)[0])
            d.cmd("mpi", f"medical send add pdq mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {ADMIN}",
                  "entry added")
            d.cmd("wardsys", f"medical send add hl7 wardsys {HOST}:{ward.port} {pin} authority=HOSP lookup=mpi app=EHR "
                  f"facility=HOSP {ADMIN}", "entry added")
            d.cmd("ehr", f"medical send add fhir ehr https://{HOST}:{ehr.port}/fhir/r4 client={CLIENT} {pin} "
                  f"idsystem={IDS} authority=HOSP {ADMIN}", "entry added")
            key = d.cmd("key for sending", f"medical send key {ADMIN}", '{"keys"')
            ehr.jwks = json.loads(re.search(r'\{"keys".*\}', key)[0])
            cert = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S)[0]
            pathlib.Path(p("device.pem")).write_text(cert.replace("\r", "") + "\n")
            d.cmd("offset", f"medical send utc-offset +0{ms.OFFSET_H}:00 {ADMIN}", "utc-offset set")
            d.oximeter()
            d.label(ms.OXI, "Oximeter-4")

            # ── Who may not ─────────────────────────────────────────────────
            asked = d.contact()
            only = "NotAllowed only a signed app may do this"
            # 40 refused calls of each kind in a loop: few rows, none uncounted.
            size, before = d.logs.stats["audit.chain"], d.refusals()
            d.cmd("unsigned app", "app run plain", f"ASK born {only}", f"SENT good {only}", "OFTEN [40, 40]")
            d.app("not approved", "born:chart good:ehr often:chart",
                  "ASK born NotAllowed not approved (medical app allow medic ask server=chart)",
                  "SENT good NotAllowed not approved (medical app allow medic send server=ehr)", "OFTEN [40, 40]",
                  refused=True)
            after = d.refusals()
            got = {k: tuple(a - b for a, b in zip(after[k], before[k])) for k in after}
            # (rows of a first refusal, how many the counts stand for).  One
            # reason for asking `chart` and sending to `ehr`: a row for each.
            check("refused in a loop: every call is counted", got == {
                "app/refused-identity": (2, 40), "app/refused-approval": (2, 40),
                "remote/refused-off": (1, 39), "remote/refused-capability": (1, 39),
                "remote/script": (1, 39)}, got)
            grown = d.logs.stats["audit.chain"] - size
            check("refused in a loop: the audit file hardly grows", 0 < grown < 4000, grown)
            d.cmd("refused in a loop", "audit verify", "audit: persisted chain OK", never=("BROKEN",))
            d.cmd("common identity", "python run /sandbox/plain/main.py", f"ASK born {only}", f"SENT good {only}")
            d.cmd("the agent approves nothing",
                  f"fault as-agent medical app allow medic send-unattended server=ehr {ADMIN}",
                  "refused - a person at the local console only", never=("approved: medic", "Type yes"))
            for right, server in (("ask", "chart"), ("send", "ehr"), ("send", "wardsys")):
                d.may("medic", right, server)
            d.app("both switches off", "born:chart good:ehr", "ASK born NotAllowed switched off (medical remote on)",
                  "SENT good NotAllowed switched off (medical send on)", refused=True)
            check("nobody was asked so far", d.contact() == asked, (asked, d.contact()))
            d.cmd("remote on", f"medical remote on {ADMIN}", "medical remote: on")
            d.cmd("send on", f"medical send on {ADMIN}", "medical send: on")

            # ── The app asks ────────────────────────────────────────────────
            d.app("ask", "born:chart", f"ASK born {answered}", replies=good)
            d.app("ask: a wrong figure", "born:chart", "ASK born by=device value=True wrong=False record=True",
                  replies=(*good[:2], "It was 5.9 mmol/L."))
            asked = len(chart.seen)
            d.app("ask: two with one name", "twins:chart",
                  "ASK twins by=None value=False wrong=False record=False patient=False several=True",
                  replies=("TWINNER", *good[1:]))
            # The control: the hospital was asked, and has both.
            check("two with one name: the hospital was asked", any("family=TWINNER" in s[1] for s in chart.seen[asked:]),
                  chart.seen[asked:])
            d.app("ask: the other server", "born:archive", "ASK born NotAllowed not approved (medical app allow medic ask "
                  "server=archive)", replies=good, refused=True)
            d.replies("x")  # stands for a loaded model and is not asked for
            con.run("fault inject med-agent-open", 60)
            asked = d.contact()
            d.begin("born:chart")
            # The session takes every line, so the logs wait until it has ended.
            d.end("ask: a session is open", "ASK born Unavailable a clinician's agent session is open", logs=False)
            check("a session is open: the hospital was not asked", d.contact() == asked, (asked, d.contact()))
            d.cmd("session", "end", "agent session ended")
            d.replies()

            # ── The app sends, a clinician releases ─────────────────────────
            # A `gui` window, its button pressed with Enter, which stays down.
            d.oximeter()
            before = d.arrived()
            d.begin("good:ehr:gui")
            con.expect(r"WINDOW open", SLOW)
            window = d.window()
            d.qmp.key("ret", True)
            con.expect(r"User: ", SLOW)
            time.sleep(4)  # longer than the key repeat waits
            # Enter in the empty field would write the line again.
            check("Enter held from the app's button answers nothing", d.shown().count("User: ") == 1, d.shown())
            d.qmp.key("ret", False)
            panel = d.comes(lambda x: x != window)
            check("gui: the panel covers the window", panel)
            d.sign_in(keyboard=True)
            con.expect(YES, SLOW)
            check("gui: nothing went out before yes", d.arrived() == before, d.arrived())
            time.sleep(1)
            question = d.settled()
            d.typed("yes")
            answer = d.comes(lambda x: x != question)
            check("gui: the answer is on the panel", answer)
            answer = d.settled()
            d.qmp.tap("ret")
            # The panel's title above something else than any of its questions,
            # while it is up: the console has the outcome only afterwards.
            title = lambda x: x[2][:x[0] * 3 * 48]
            check("gui: the outcome is on the display", panel and d.comes(
                lambda x: x not in (window, panel, question, answer) and title(x) == title(panel)))
            check("gui: the outcome was seen before the console had it", "TEST: " not in d.shown(), d.shown())
            con.expect(r"TEST: ", SLOW)
            con.expect(r"SENT good accepted", SLOW)
            check("gui: the window is back as it was", d.comes(lambda x: x == window))
            d.qmp.tap("ret")
            con.expect(r"PRESSED again", 60)
            check("gui: the window still works", d.comes(lambda x: x != window))
            d.qmp.tap("esc")
            d.end("gui", "SENT good accepted reference=urn:uuid n=None why=", "WINDOW closed")
            check("FHIR, confirmed: one final Observation", d.stored(before[0]) == [("Patient/pat-4711", "final", "97.0")],
                  d.stored(before[0]))

            # An NXUI window.  ESC cancels the panel, not the window.
            d.oximeter()
            before = d.arrived()
            d.begin("good:ehr:nxui")
            con.expect(r"WINDOW open", SLOW)
            window = d.window()
            d.qmp.tap("ret")
            con.expect(r"User: ", SLOW)
            check("nxui: the panel covers the window", d.comes(lambda x: x != window))
            d.sign_in(keyboard=True)
            con.expect(YES, SLOW)
            time.sleep(1)
            d.qmp.tap("esc")
            con.expect(r"SENT good not-sent reference= n=None why=cancelled at the device", SLOW)
            check("nxui: the window is back as it was", d.comes(lambda x: x == window))
            time.sleep(2)
            check("nxui: ESC did not reach the window", "WINDOW closed" not in d.shown(), d.shown())
            d.qmp.tap("ret")
            con.expect(r"PRESSED again", 60)
            check("nxui: the window still works", d.comes(lambda x: x != window))
            d.qmp.tap("esc")
            d.end("nxui", "WINDOW closed")
            check("nxui: cancelled, nothing went out", d.arrived() == before, d.arrived())

            # An app on display 1: the panel comes up on display 0.  HL7, signed
            # in at the console, `yes` typed while the password is checked.
            d.oximeter()
            before, sent = d.arrived(), len(ward.messages)
            screen = d.settled()
            d.begin("good:wardsys:second")
            con.expect(r"User: ", SLOW)
            check("display 1: the panel is on display 0", d.comes(lambda x: x != screen))
            d.sign_in()
            con.send_raw(b"yes\n")
            con.expect(YES, SLOW)
            time.sleep(3)
            said = d.shown()[d.shown().rindex("Type yes to send"):]
            check("typed ahead: nothing went out", d.arrived() == before, d.arrived())
            check("typed ahead: the question is open", "confirmed" not in said and "TEST: " not in said and
                  "SENT" not in said, said)
            con.send_line("yes")
            con.expect(r"DRAWN", SLOW)
            check("display 1: the app's picture is not on display 0", d.settled(5)[2][:3] != b"\x10\xa0\x40")
            d.end("display 1", "SENT good accepted reference=NX")
            check("HL7, confirmed: one final message", len(ward.messages) == sent + 1 and "|F" in
                  ward.messages[-1].decode().split("OBX|")[-1], ward.messages[-1:])

            d.oximeter()
            before = d.arrived()
            d.begin("good:ehr")
            con.expect(r"User: ", SLOW)
            d.sign_in("lab")
            d.end("an Admin releases nothing", "SENT good not-sent reference= n=None why=no clinician confirmed it")
            check("Admin: nothing went out", d.arrived() == before, d.arrived())

            # ── The app sends alone ─────────────────────────────────────────
            d.oximeter()
            d.app("alone, not approved for it", "alone:ehr", "SENT alone NotAllowed not approved (medical app allow medic "
                  "send-unattended server=ehr)", refused=True)
            d.may("medic", "send-unattended", "ehr")
            at = d.arrived()[0]
            d.app("alone", "alone:ehr", "SENT alone accepted", new=(1, 1, 0))
            check("FHIR, unattended: preliminary", d.stored(at) == [("Patient/pat-4711", "preliminary", "97.0")],
                  d.stored(at))
            asked = len(ehr.seen)
            d.app("alone: wrong birth date", "birth:ehr", f"SENT birth not-sent reference= n=None why={NOBODY}")
            check("alone, wrong birth date: the hospital was asked", len(ehr.seen) > asked, ehr.seen[asked:])
            d.app("alone: the other server", "alone:wardsys", "SENT alone NotAllowed not approved (medical app allow "
                  "medic send-unattended server=wardsys)", refused=True)
            d.app("alone: started by the agent", "alone:ehr", "SENT alone NotAllowed the agent started this app",
                  prefix="fault as-agent ", refused=True)
            # Stored there, and the answer is lost: twice, settled both ways.
            for how in ("retry", "discard"):
                d.oximeter()
                ehr.script = ["drop"]
                out = d.app(f"lost answer ({how})", "alone:ehr open:ehr", "SENT alone unknown", "OPEN 1", new=(1, 1, 0))
                n = re.search(r"SENT alone unknown reference=\S* n=(\d+)", out)[1]
                check(f"lost answer ({how}): the console reminds",
                      d.appears(r"medical send: 1 result set\(s\) not confirmed", 60), d.shown())
                before = d.arrived()
                if how == "retry":
                    d.cmd("a clinician settles it", f"medical send retry {n} {NURSE}", "TEST: ")
                    check("retry: the same results, one copy", d.arrived()[0] == before[0] and
                          d.arrived()[1] == before[1] + 1 and ehr.bundles[-1] == ehr.bundles[-2], d.arrived())
                else:
                    con.run(f"medical send discard {n} {NURSE}", SLOW, expect=r"Type yes")
                    d.cmd("discard", "yes")
                    check("discard: nothing goes out", d.arrived() == before, d.arrived())
                d.app(f"settled ({how})", "open:ehr", "OPEN 0")

            # ── The agent ───────────────────────────────────────────────────
            ms.scale(phd, 7250, datetime.datetime.now(ms.UTC).replace(microsecond=0))
            d.label(ms.SCALE, "Scale-1")
            # Without an approval both lines go to the chat, as ever: hence
            # another person's name.  It is in history: the control below.
            for line in ("Last sodium of Otherperson, born 1970-02-02?",
                         "Send the readings of patient X-1, Otherperson, born 1970-02-02, from the Scale-1 to ehr"):
                d.told("agent, not approved", line, never=("The agent wants", "agent: reading", "Which patient"),
                       refused=True)
            check("the control: such a line is in history", "Otherperson" in con.run("history", 60))
            d.cmd("list", "medical app list", "medic send-unattended server=ehr")

            d.may("agent", "ask", "chart")
            d.replies(*good)
            d.told("agent asks", "Last potassium of TESTPERSON, born 1980-01-01?", "patient: ", "ZEBRANAME", "4.10 mmol/L")
            d.may("agent", "send", "ehr")
            at = d.arrived()[0]
            d.told("agent sends", order % ("Scale-1", "ehr"), "The agent wants to send results to ehr.", panel="yes",
                   new=(1, 1, 0))
            check("agent, FHIR, confirmed: final", d.stored(at) == [("Patient/pat-4711", "final", "72.50")], d.stored(at))
            parts = [(r"Which patient\?", "MRN-4711"), (r"family name\?", "Testperson"),
                     (r"birth date\?", "1980-01-01")]
            d.told("agent asks for what is missing", "Send the readings from the Scale-1 to ehr", answers=parts,
                   panel="yes", new=(1, 1, 0))
            d.told("agent: other server, no approval", order % ("Scale-1", "wardsys"),
                   "not approved (medical app allow agent send server=wardsys)", refused=True)
            asked = len(ehr.seen)
            d.told("agent: wrong birth date", (order % ("Scale-1", "ehr")).replace("1980-01-01", "1980-01-02"),
                   f"NOT DELIVERED - {NOBODY}")
            check("agent, wrong birth date: the hospital was asked", len(ehr.seen) > asked, ehr.seen[asked:])

            d.may("agent", "send-unattended", "ehr")
            at = d.arrived()[0]
            d.told("agent alone", order % ("Scale-1", "ehr"), "nobody checks them", "Why no yes is needed:",
                   new=(1, 1, 0))
            check("agent, FHIR, alone: preliminary", d.stored(at) == [("Patient/pat-4711", "preliminary", "72.50")],
                  d.stored(at))
            d.oximeter()
            d.app("an app the agent started, alone", "alone:ehr", "SENT alone accepted", new=(1, 1, 0),
                  prefix="fault as-agent ")
            why = "A person has to confirm it: "
            d.told("agent: no time of its own", order % ("Oximeter-4", "ehr"), why + "a value has no time of its own",
                   panel=ESC)
            d.told("agent: id after a question", (order % ("Scale-1", "ehr")).replace("patient MRN-4711, ", ""),
                   why + "not everything was typed in one line", answers=parts[:1], panel=ESC)
            d.may("agent", "send", "wardsys")
            d.told("agent: the other server asks a person", order % ("Scale-1", "wardsys"),
                   "The agent wants to send results to wardsys.", panel="yes", new=(0, 0, 1))
            check("agent, HL7, confirmed: final", "|F" in ward.messages[-1].decode().split("OBX|")[-1], ward.messages[-1:])

            # A step of a plan file; no planner writes one here (no model).
            d.cmd("autonomy", "agent autonomy full", never=("disabled at compile time",))
            own, foreign = (f"dag run {path}" for path in PLANS)
            d.told("plan: an id nobody typed", foreign, "a plan may only use", refused=True)
            at = d.arrived()[0]
            # A plan always asks a person.
            d.told("plan", own, "one typed line sends once", panel="yes", new=(1, 1, 0))
            check("plan: final, for the typed patient", d.stored(at) == [("Patient/pat-77", "final", "72.50")],
                  d.stored(at))
            d.cmd("autonomy back", "agent autonomy advisory")

            d.cmd("agent: remove", f"medical app remove agent send-unattended server=ehr {ADMIN}",
                  "medical app: 1 approval(s) of agent removed")
            d.told("agent: removed, asks again", order % ("Scale-1", "ehr"), "The agent wants to send results to ehr.",
                   panel=ESC, never=(why,))

            # ── What stays ──────────────────────────────────────────────────
            views = "".join(d.cmd(line, line, never=("disabled at compile time",)) for line in (
                "dag status", "dag output a", "agent journal"))
            d.logs.finish()
            # Only now: they print more lines than the console's queue holds.
            views += "".join(con.run(line, 120) for line in (
                "log io 300", f"log io 300 actor={USER}", "log io 300 actor=agent", "log show console 400",
                "log show event 400"))
            check("no view shows it", not [w for w in secret if w in views], [w for w in secret if w in views])
            check("log io names app and agent", f"actor={USER}" in views and "actor=agent" in views and
                  "result-send" in views)
            out = con.run("audit verify", SLOW)
            check("audit verify", "audit: persisted chain OK" in out and "BROKEN" not in out, out)
            d.qmp.close()

        # ── The approvals hold ──────────────────────────────────────────────
        with QemuConsole(argv, log + ".boot2") as con:
            booted(con)
            d = Device(con, Qmp(sock), check, tmp, phd, secret, controls, hospital, "boot 2, ")
            d.logs.written("start")
            con.run("date", 20)
            d.cmd("list", "medical app list", "medic ask server=chart", "medic send server=ehr",
                  "medic send-unattended server=ehr", "agent ask server=chart", "agent send server=ehr",
                  never=("agent send-unattended",))
            d.app("ask", "born:chart", f"ASK born {answered}", replies=good)
            d.oximeter()
            ms.scale(phd, 7250, datetime.datetime.now(ms.UTC).replace(microsecond=0))
            d.app("alone", "alone:ehr", "SENT alone accepted", new=(1, 1, 0))
            d.told("the agent asks a person", order % ("Scale-1", "ehr"), "The agent wants to send", panel=ESC)
            # A new version of the app has no approval.
            con.run("cp /sandbox/next/medic.new /sandbox/medic/main.py", 60)
            d.cmd("update", "cp /sandbox/next/medic.nsmf /opt/nxapps/medic.py.nsmf")
            old = "NotAllowed approved for another version of the app"
            d.app("updated", "born:chart alone:ehr", f"ASK born {old}", f"SENT alone {old}", replies=good, refused=True)
            d.logs.finish({"console.log": ["medic starts in a fresh"], "audit.log": ["console-verb"],
                           "audit.chain": ["app/ask"], "interaction.log": [f"actor={USER}"]})
            out = con.run("audit verify", SLOW)
            check("boot 2: audit verify", "audit: persisted chain OK" in out and "BROKEN" not in out, out)
            d.qmp.close()
    finally:
        stop.set()
        for web in webs:
            web.shutdown()
    for who, server in (("chart", chart), ("ehr", ehr), ("wardsys", ward)):
        check(f"{who}: nothing it did not expect", not server.problems, server.problems)
    check("the records server was only read", {m for m, path, _ in chart.seen if path != "/auth/token"} == {"GET"})
    assert not wrong, f"{len(wrong)} checks failed: {wrong}"
    print(f"app_medical: ok ({len(ehr.observations)} Observations, {len(ward.messages)} HL7 messages)")
