"""test-app-results: a signed app sends a device's readings to an EHR
(2026-12-24, app medical access, UCF AC-019).

Readings, patient server and receiver are those of `medical_send`; the app is
`/sandbox/sender`.  Boot 1 stages a throwaway trust anchor and the apps.

Proves: what is offered; a clinician releases at the device's panel over the
serial console and with the keyboard on the display, and what was shown is what
arrives; an Admin, a wrong password, ESC, another word, `yes` typed ahead and a
held Enter send nothing; a wrong birth date and a missing or withdrawn approval
send nothing; unattended says so in the message; the panel's picture has stars,
no recording holds it, no log holds a password or patient data, no key reaches
the app, and the app's own picture is back afterwards.

Not covered: `mode=production`, a real EHR or 11073 device, a board, a live
camera picture under the panel.
"""
import datetime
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
from hospital import HOST, SERVER_TEXT, Hospital, fingerprint, make_cert, pdq_server, pid_segment, results_server, save_pem
from qmp import Qmp
from scenarios import medical_send as ms
from stage_file import stage

REPO = ms.REPO
PW, ADMIN, SLOW = ms.PW, ms.ADMIN, ms.SLOW
CODE = "000000"
SENDER = "app:50"
PATIENT = ("TESTPERSON", "ZEBRANAME", "MRN-4711")
# In no log; and, as the control, what has to be found where it belongs.
SECRET = [*PATIENT, "Testperson", PW, " 97.0", "97.0 %", "1980-01", "Wr0ngPass", SERVER_TEXT]
CONTROLS = {
    "console.log": ["sender starts in a fresh", "medical app: approved"],
    "audit.log": ["console-verb", "handshake-complete"],
    "audit.chain": ["send/app-confirmed", "send/app-unattended"],
    "interaction.log": [f"actor={SENDER}", "result-send"],
    "console-command-history.log": ["app run sender"],
}
CHECKING = r"checking the sign-in \.\.\."
YES = r"Type yes to send\. "
GREEN = (0x10, 0xA0, 0x40)

SEND = """
import results, _gui, time
who = dict(patient='MRN-4711', family='testperson', birth='1980-01-01')
odd = {'birth': dict(birth='1980-01-02'), 'form': dict(birth='19800101'), 'name': dict(family='Other'),
       'gone': dict(readings=[999999])}
with open('/sandbox/%s/mode.txt') as f:
    tags = f.read().split()
def pick():
    for d in results.offered('ehr'):
        if d.label == 'Oximeter-4':
            return d.device, [r.n for r in d.readings if r.name == 'SpO2'][-1:]
def green():
    _gui.begin_frame()
    _gui.clear(0xFF10A040)
    _gui.end_frame()
for tag in tags:
    try:
        if tag == 'offered':
            for d in results.offered('ehr'):
                print('OFFERED', d.label, sorted(set(r.name for r in d.readings)),
                      sorted(set(r.stamped for r in d.readings)), [w for w, n in d.left_out])
            continue
        if tag == 'open':
            print('OPEN', results.unconfirmed())
            continue
        device, n = pick()
        args = dict(who, device=device, readings=n)
        args.update(odd.get(tag, {}))
        if tag == 'alone':
            args['unattended'] = True
        green()
        print('SENDING', tag)
        s = results.send('ehr', **args)
        print('SENT', tag, s.outcome, 'reference=%%s n=%%s why=%%s' %% (s.reference[:2], s.n, s.why))
    except Exception as e:
        print('SENT', tag, type(e).__name__, str(e))
    if tag == 'keys':
        got = []
        for i in range(60):
            k = _gui.pop_key()
            if k:
                got.append(k)
            time.sleep_ms(50)
        print('KEYS', got)
        time.sleep(4)
print('SEND done')
"""


def _sign(td):
    """Manifests of both apps and the anchor's two public keys."""
    def tool(name, *args):
        r = subprocess.run([sys.executable, str(REPO / "tools" / name), *args], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
    p = lambda n: os.path.join(td, n)
    tool("sign_sandbox_manifest.py", "keygen", "--priv-out", p("a.priv"), "--pub-out", p("a.pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", p("pq.pem"))
    for name, sid, caps in (("sender", "50", "results-send,results-unattended"), ("looker", "51", "records-ask")):
        os.makedirs(p(name))
        with open(os.path.join(p(name), "main.py"), "w") as fh:
            fh.write(SEND % name)
        tool("py_app.py", "sign", p(name), "--key", p("a.priv"), "--pq-key", p("pq.pem"), "--script-id", sid,
             "--version", "1", "--caps", f"audit-write,fs-read,{caps}", "--out", p(name + ".nsmf"))
    return {n: open(p(n), "rb").read() for n in ("sender.nsmf", "looker.nsmf", "a.pub", "pq.pub")}


def ppm(path):
    data = pathlib.Path(path).read_bytes()
    parts = data.split(b"\n", 3)
    w, h = map(int, parts[1].split())
    return w, h, parts[3]


def is_green(path):
    w, h, px = ppm(path)
    spots = [(4, 4), (w // 2, h // 2), (w - 5, h - 5), (40, 24)]
    return all(tuple(px[(y * w + x) * 3:(y * w + x) * 3 + 3]) == GREEN for x, y in spots)


def run(kernel, log, cpu_args):
    clients = ms.clients
    clients.SERVER_CERT = ms.LAB / "device_mldsa65.crt"
    tmp = tempfile.mkdtemp(prefix="app-results-")
    p = lambda n: os.path.join(tmp, n)
    files = _sign(tmp)
    ca_key, leaf_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    save_pem(p("ehr.pem"), leaf_key, make_cert("ehr", leaf_key, ca, ca_key), ca)
    rsa_key = rsa.generate_private_key(65537, 3072)
    rsa_cert = make_cert("mpi", rsa_key)
    save_pem(p("mpi.pem"), rsa_key, rsa_cert)
    h, stop = Hospital(), threading.Event()
    h.pdq["MRN-4711"] = [pid_segment("MRN-4711")]
    pdq_port = pdq_server(h, p("mpi.pem"), p("device.pem"), stop)
    ehr = results_server(p("ehr.pem"), p("device.pem"), stop)
    disk = REPO / ".state" / "app-results-test.img"
    shutil.copyfile(ms.LAB / "medical-test.img", disk)
    mllp, phd = free_tcp_port(), free_tcp_port()
    sock = p("qmp.sock")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-qmp", f"unix:{sock},server=on,wait=off",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0", "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0", "-netdev",
        f"user,id=net0,hostfwd=tcp:127.0.0.1:{mllp}-:2575,hostfwd=tcp:127.0.0.1:{phd}-:11073"])
    wrong = []

    def check(name, ok, detail=""):
        if not ok:
            wrong.append(name)
        print(f"  [PASS] {name}" if ok else f"  [FAIL] {name}: {str(detail)[-900:]}", flush=True)

    def traces():
        return len(ehr.messages), ehr.connections, len(ehr.problems)

    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            # A notice of the kernel in the middle of an echo makes the harness type
            # the line again, and an `appendhex` then runs twice.
            con.run("console notices off", 60)
            con.run("fs acl set rw /nexusai-ops", 60)
            for d in ("/nexusai-ops", "/nexusai-ops/keys", "/opt/nxapps", "/sandbox", "/sandbox/sender",
                      "/sandbox/looker"):
                con.run(f"mkdir {d}", 30)
            stage(con, "/nexusai-ops/keys/sandbox.pub.raw", files["a.pub"])
            stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", files["pq.pub"])
            for a in ("sender", "looker"):
                stage(con, f"/opt/nxapps/{a}.py.nsmf", files[a + ".nsmf"])
                stage(con, f"/sandbox/{a}/main.py", (SEND % a).encode())
            stage(con, SCRIPT, look_script(SECRET, CONTROLS))
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.wait_transcript(r"tls-identity: ready", timeout=60)
            # A notice of the kernel in the middle of an echo makes the harness type
            # the line again, and an `appendhex` then runs twice.
            con.run("console notices off", 60)
            qmp = Qmp(sock)
            logs = DeviceLogs(con, check, SECRET, CONTROLS)
            logs.written("boot")

            def cmd(name, line, *want, timeout=SLOW):
                out = con.run(line, timeout)
                for w in want:
                    check(f"{name}: {w}", w in out, out)
                logs.written(name)
                return out

            def typed(text):
                """On the keyboard, with shift where the key needs it."""
                for ch in text:
                    shift = ch.isupper() or ch == "!"
                    if shift:
                        qmp.key("shift", True)
                    qmp.tap({"!": "1"}.get(ch, ch.lower()))
                    if shift:
                        qmp.key("shift", False)

            def fresh():
                """A reading that is offered: only 15 minutes old at most."""
                ms.oximeter(phd, 970, 71)

            def begin(tags, prefix="", app="sender"):
                con.run(f"write /sandbox/{app}/mode.txt {tags}", 30)
                con.send_line(f"{prefix}app run {app}")

            def end(name, *want, absent=(), written=True):
                at = begin.at
                con.expect(r"SEND done", SLOW)
                con.expect(PROMPT, 60)
                out = con.transcript()[at:]
                for w in want:
                    check(f"{name}: {w}", w in out, out)
                for a in absent:
                    check(f"{name}: no {a}", a not in out, out)
                if written:
                    logs.written(name)
                return out

            def sent(name, tags, *want, app="sender", prefix="", queries=0):
                """No panel, and nothing reaches the receiver."""
                before, asked = traces(), len(h.queries)
                begin.at = len(con.transcript())
                begin(tags, prefix, app)
                out = end(name, *want, absent=("User: ",))
                check(f"{name}: the receiver got nothing", traces() == before, traces())
                check(f"{name}: {queries} patient queries", len(h.queries) - asked == queries, h.queries[asked:])
                return out

            def panel(tags, prefix=""):
                begin.at = len(con.transcript())
                begin(tags, prefix)
                con.expect(r"User: ", SLOW)

            def console_sign_in(user="nurse", pw=PW):
                for text, prompt in ((user, r"Password: "), (pw, r"Code: "), (CODE, CHECKING)):
                    con.send_line(text)
                    con.expect(prompt, 60)

            def shown():
                """The panel's text since the call began."""
                return con.transcript()[begin.at:]

            def no_patient(name, text):
                hits = [w for w in (*PATIENT, "97.0", "1980") if w in text]
                check(f"{name}: no patient shown", not hits, hits)

            cmd("clock", "date", "20")
            con.run(f"user add lab admin {PW}", SLOW)
            cmd("admin", f"user confirm lab {PW} {CODE}", "user: lab active")
            con.run(f"user add nurse clinician {PW} {ADMIN}", SLOW)
            cmd("clinician", f"user confirm nurse {PW} {CODE}", "user: nurse active")
            cmd("mpi", f"medical send add pdq mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {ADMIN}", "entry added")
            cmd("ehr", f"medical send add hl7 ehr {HOST}:{ehr.port} ca={fingerprint(ca)} authority=HOSP lookup=mpi "
                f"app=EHR facility=HOSP {ADMIN}", "entry added")
            sent("unapproved", "offered open", "SENT offered NotAllowed not approved (medical app allow sender send "
                 "server=ehr)", "OPEN 0")
            cmd("allow", f"medical app allow sender send server=ehr {ADMIN}", "medical app: approved: sender send")
            sent("off", "offered", "SENT offered NotAllowed switched off (medical send on)")
            cmd("on", f"medical send on {ADMIN}", "medical send: on")
            key = cmd("key", f"medical send key {ADMIN}", "new keys made")
            cert = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S)
            pathlib.Path(p("device.pem")).write_text(cert[0] + "\n")
            cmd("offset", f"medical send utc-offset +0{ms.OFFSET_H}:00 {ADMIN}", "utc-offset set")
            ms.admit(mllp, "A01", "MRN-4711", "V-9001")
            fresh()
            now = datetime.datetime.now(ms.UTC).replace(microsecond=0)
            ms.cart(phd, 121, 78, 92, now)
            ms.cart(phd, 188, 99, 128, now - datetime.timedelta(hours=1))
            devices = cmd("devices", "medical send list", "2 device(s)")
            for sid, label in ((ms.OXI, "Oximeter-4"), (ms.CART, "BP-Cart-2")):
                n = re.search(rf"^  (\w{{12}})  .*system-id {sid.hex()}", devices, re.M)[1]
                cmd(label, f"medical send device {n} {label} {ADMIN}", "label set")

            # ── Without a panel ─────────────────────────────────────────────
            sent("offered", "offered open", "OFFERED Oximeter-4 ['SpO2', 'pulse rate'] [False] []",
                 "OFFERED BP-Cart-2 ['blood pressure'] [True] ['device time does not fit']", "OPEN 0")
            other = "SENT %s not-sent"
            sent("birth", "birth", other % "birth", queries=1)
            sent("name", "name", other % "name", queries=1)
            sent("birth in another form", "form", "SENT form ValueError birth: a day as YYYY-MM-DD is needed")
            sent("a reading that is not offered", "gone", "SENT gone NotOffered", queries=1)
            sent("unattended without that approval", "alone",
                 "SENT alone NotAllowed not approved (medical app allow sender send-unattended server=ehr)")
            sent("an app without the right", "offered good open", "SENT offered NotAllowed", "SENT good NotAllowed",
                 "SENT open NotAllowed", "the app's manifest has no right results-send", app="looker")
            before = traces()
            out = con.run("app run sender | grep SENT", SLOW)
            check("captured: refused", "accepted" not in out and "User:" not in out and traces() == before, out)

            # ── The panel on the console ────────────────────────────────────
            before = traces()
            fresh()
            con.run("rec screen start auto", 60)
            # `nurse` and `yes` before the panel is there: thrown away.
            begin.at = len(con.transcript())
            con.run("write /sandbox/sender/mode.txt good", 30)
            con.send_line("app run sender")
            con.expect(r"SENDING good\n", SLOW)
            con.send_raw(b"early\nyes\n")
            con.expect(r"User: ", SLOW)
            check("panel: the app and the server", "The app sender wants to send results to ehr." in shown(), shown())
            console_sign_in()
            con.send_raw(b"yes\n")  # typed blind while the password is checked
            no_patient("before the sign-in", shown())
            con.expect(YES, SLOW)
            time.sleep(3)
            check("typed ahead: nothing went out", traces() == before, traces())
            text = shown()
            for w in ("TESTPERSON, ZEBRANAME", "1980-01-01", "MRN-4711", "Oximeter-4", "SpO2 97.0 %",
                      "This is a TEST."):
                check(f"panel: {w}", w in text, text)
            check("panel: stars only", PW not in text and "*" * len(PW) in text, text)
            check("typed ahead: not in a field", "User: early" not in text, text)
            con.send_line("yes")
            end("good", "SENT good accepted reference=NX n=None why=", written=False)
            check("good: one message", len(ehr.messages) == before[0] + 1, traces())
            if len(ehr.messages) > before[0]:
                segs = ms.segments(ehr.messages[-1])
                check("good: patient", segs[1][3] == "MRN-4711^^^HOSP^MR", segs)
                check("good: final, one value", [(s[3], s[5], s[11]) for s in segs if s[0] == "OBX"] ==
                      [("59408-5^SpO2^LN", "97.0", "F")], segs)
            rec = con.run("rec screen stop", 120)
            frames = re.search(r"frames=(\d+)", rec)
            print("  recorded frames:", frames and frames[1], flush=True)
            # `auto` keeps changed pictures only: the start, the app's, the
            # screen after it and the closing one are at most 4.  With the
            # guards taken out of the kernel this run had 6 (2026-12-24).
            check("a recording has no picture of the panel", frames and int(frames[1]) <= 4, rec)
            logs.written("good")

            # ── Not released ────────────────────────────────────────────────
            for name, user, pw, last, why in (
                ("Admin", "lab", PW, None, "no clinician confirmed it"),
                ("wrong password", "nurse", "Wr0ngPassw0rd", None, "no clinician confirmed it"),
                ("another word", "nurse", PW, "YES", "cancelled at the device"),
                ("ESC", "nurse", PW, b"\x1b", "cancelled at the device"),
            ):
                fresh()
                before = traces()
                panel("cancel")
                console_sign_in(user, pw)
                if last is not None:
                    con.expect(YES, SLOW)
                    time.sleep(1)
                    con.send_raw(last) if isinstance(last, bytes) else con.send_line(last)
                out = end(name, f"SENT cancel not-sent reference= n=None why={why}")
                if last is None:
                    no_patient(name, out)
                    why = {"lab": "only a clinician may release results"}.get(user, "bad credentials")
                    check(f"{name}: the reason is on the console", why in out.split("SENT cancel")[0], out)
                check(f"{name}: the receiver got nothing", traces() == before, traces())

            fresh()
            before = traces()
            con.run("fault inject med-app-drop sender", 30)
            panel("late")
            console_sign_in()
            con.expect(YES, SLOW)
            time.sleep(1)
            con.send_line("yes")
            end("approval taken back", "SENT late NotAllowed not approved (medical app allow sender send server=ehr)")
            check("approval taken back: the receiver got nothing", traces() == before, traces())
            check("approval taken back: the clinician is told", "Nothing was sent: the approval" in shown(), shown())
            cmd("allow again", f"medical app allow sender send server=ehr {ADMIN}", "approved: sender send")

            # ── The panel on the display, with the keyboard ─────────────────
            fresh()
            before = traces()
            con.run("write /sandbox/sender/mode.txt keys", 30)
            begin.at = len(con.transcript())
            con.send_line("app run sender")
            con.expect(r"SENDING keys\n", SLOW)
            con.expect(r"User: ", SLOW)
            time.sleep(1)
            dump = lambda n: (time.sleep(1.5), qmp.screendump(p(n)), time.sleep(0.5), ppm(p(n)))[-1]
            typed("nurse")
            a = dump("user.ppm")
            for _ in "se":
                qmp.tap("backspace")
            typed("es")
            check("picture: letters of the user differ", dump("user2.ppm") != a)
            check("picture: the app is covered", not is_green(p("user.ppm")))
            for _ in "es":
                qmp.tap("backspace")
            typed("se")
            qmp.tap("ret")
            con.expect(r"Password: ", 60)
            typed("abcdefghijkl"[:len(PW)])
            stars = dump("pw1.ppm")
            for _ in PW:
                qmp.tap("backspace")
            empty = dump("pw0.ppm")
            typed(PW)
            check("picture: a password is stars", dump("pw2.ppm") == stars and stars != empty)
            qmp.tap("ret")
            con.expect(r"Code: ", 60)
            typed("123456")
            stars = dump("code1.ppm")
            for _ in CODE:
                qmp.tap("backspace")
            typed(CODE)
            check("picture: a code is stars", dump("code2.ppm") == stars)
            qmp.key("ret", True)  # and stays down: Enter must not answer the question
            con.expect(YES, SLOW)
            time.sleep(4)
            check("held Enter: the question stays", "SENT keys" not in shown() and traces() == before, shown())
            qmp.key("ret", False)
            time.sleep(1)
            typed("yes")
            qmp.tap("ret")
            con.expect(r"KEYS \[\]", SLOW)
            check("the app's picture is back", (dump("after.ppm"), is_green(p("after.ppm")))[-1])
            out = end("keyboard", "SENT keys accepted", written=False)
            check("keyboard: one message", len(ehr.messages) == before[0] + 1, traces())
            time.sleep(2)
            tail = con.transcript()[con._cursor:]
            check("nothing typed reaches the console afterwards", "nurse" not in tail and "yes" not in tail, tail)
            logs.written("keyboard")

            # ── Unattended ──────────────────────────────────────────────────
            con.run(f"medical app allow sender send-unattended server=ehr {ADMIN}", SLOW,
                    expect=r"Type yes to approve this")
            cmd("allow unattended", "yes", "approved: sender send-unattended")
            fresh()
            before = traces()
            begin.at = len(con.transcript())
            begin("alone")
            end("unattended", "SENT alone accepted", absent=("User: ",))
            check("unattended: one message", len(ehr.messages) == before[0] + 1, traces())
            if len(ehr.messages) > before[0]:
                segs = ms.segments(ehr.messages[-1])
                obx = [s[11] for s in segs if s[0] == "OBX"]
                check("unattended: not verified", obx == ["R"] and ms.field(segs[3], 25) == "R", segs)
                check("unattended: says that nobody checked it",
                      any("not checked by a person" in "|".join(s) for s in segs), segs)
            fresh()
            sent("the agent does not borrow it", "alone", "SENT alone NotAllowed the agent started this app",
                 prefix="fault as-agent ")
            for script, word in (("AE", "refused"), ("close", "unknown")):
                fresh()
                ehr.script = [script]
                begin.at = len(con.transcript())
                begin("alone open")
                out = end(script, f"SENT alone {word}", f"OPEN {int(word == 'unknown')}", absent=(SERVER_TEXT,))
            check("unknown: what to do", "medical send retry|discard" in out, out)
            status = cmd("status", "medical send status", "1 result set(s) not confirmed", "not checked by a person")
            print(status[-300:])

            # ── The device's own agent, from a typed line ───────────────────
            order = "Send the readings of patient MRN-4711, Testperson, born 1980-01-01, from the %s to ehr"
            cmd("agent may send", f"medical app allow agent send server=ehr {ADMIN}", "approved: agent send")

            def told(line, *want, signs=None, last="yes", answers=()):
                """One typed line; `signs`: a clinician's panel opens."""
                begin.at = len(con.transcript())
                con.send_line(line)
                for question, answer in answers:
                    con.expect(question, 60)
                    con.expect(PROMPT, 60)
                    con.send_line(answer)
                if signs:
                    con.expect(r"User: ", SLOW)
                    console_sign_in()
                    con.expect(YES, SLOW)
                    time.sleep(1)
                    con.send_raw(last) if isinstance(last, bytes) else con.send_line(last)
                con.expect(PROMPT, SLOW)
                out = shown()
                for w in want:
                    check(f"agent {want[0][:24]}: {w}", w in out, out)
                check(f"agent {want[0][:24]}: panel {bool(signs)}", ("User: " in out) == bool(signs), out)
                # The list holds 16 lines, so it is read after each one.
                lines = con.run("history", 60)
                hits = [w for w in SECRET if w in lines]
                check(f"agent {want[0][:24]}: nothing in history", "history" in lines and not hits, hits or lines)
                logs.written(f"agent {want[0][:24]}")
                return out

            def last_obx():
                segs = ms.segments(ehr.messages[-1])
                return [s[11] for s in segs if s[0] == "OBX"]

            fresh()
            before = traces()
            told(order % "oximeter-4", "The agent wants to send results to ehr.", "TEST: ", signs=True)
            check("agent, confirmed: one message, final", len(ehr.messages) == before[0] + 1 and set(last_obx()) == {"F"},
                  ehr.messages[-1:])
            con.run(f"medical app allow agent send-unattended server=ehr {ADMIN}", SLOW,
                    expect=r"Type yes to approve this")
            cmd("agent alone", "yes", "approved: agent send-unattended")
            now = datetime.datetime.now(ms.UTC).replace(microsecond=0)
            ms.scale(phd, 7250, now)
            sid = ms.SCALE.hex()
            n = re.search(rf"^  (\w{{12}})  .*system-id {sid}", cmd("devices", "medical send list"), re.M)[1]
            cmd("scale", f"medical send device {n} Scale-1 {ADMIN}", "label set")
            before = traces()
            told(order % "Scale-1", "nobody checks them", "TESTPERSON", "Why no yes is needed:",
                 "exactly one device has this label", "left out")
            check("agent alone: one message, not verified", len(ehr.messages) == before[0] + 1 and
                  set(last_obx()) == {"R"}, ehr.messages[-1:])
            esc = b"\x1b"
            before = traces()
            fresh()
            told(order % "Oximeter-4", "A person has to confirm it: a value has no time of its own", signs=True, last=esc)
            told(order % "BP-Cart-2", "A person has to confirm it: ", signs=True, last=esc)
            told((order % "Scale-1").replace("patient MRN-4711, ", ""), "Which patient?",
                 "A person has to confirm it: not everything was typed in one line", signs=True, last=esc,
                 answers=[("Which patient", "MRN-4711")])
            told((order % "Scale-1").replace("the readings", "only the pulse"), "not understood: only")
            told("Do not send the readings of patient MRN-4711, Testperson, born 1980-01-01", "nothing was sent")
            # What the agent's own command brings is never without a person,
            # also not with `send-unattended`.
            con.run("agent autonomy full", 60)
            told("agent command medical send prepare patient=MRN-4711 family=Testperson birth=1980-01-01 "
                 "device=Scale-1 server=ehr", "A person has to confirm it: a step of a plan asks for it",
                 signs=True, last=esc)
            con.run("agent autonomy advisory", 60)
            told((order % "Scale-1").replace("1980-01-01", "1980-01-02"), "NOT DELIVERED")
            check("agent, not released: the receiver got nothing", traces()[0] == before[0], traces())
            out = cmd("history", "history", "history")
            check("history: nothing of it", "MRN-" not in out and "Testperson" not in out, out)

            # ── What stays ──────────────────────────────────────────────────
            logs.finish()
            what = ("app-confirmed", "app-unattended", "app-cancelled", "app-refused", "app-not-offered", "app-offered",
                    "refused-role", "refused-sign-in",
                    "agent-justified", "agent-no-own-time", "agent-asked-later",
                    "agent-plan-step")
            words = ",".join(f"b'send/'+b'{w}'" for w in what)
            out = con.run("python -c b=open('/var/log/audit.chain','rb').read(); "
                          f"print('ROWS', [b.count(w) for w in ({words})])", 240)
            m = re.search(r"^ROWS \[([\d, ]+)\]", out, re.M)
            rows = dict(zip(what, map(int, m[1].split(", ")))) if m else {}
            least = dict(zip(what, (2, 3, 4, 2, 1, 5, 1, 1, 1, 1, 1, 1)))
            check("audit rows", rows and all(rows[k] >= n for k, n in least.items()), rows or out)
            io = con.run("log io 200", 120)
            check("log io names the app", f"actor={SENDER}" in io and "result-send" in io, io)
            out = con.run("audit verify", SLOW)
            check("audit verify", "audit: persisted chain OK" in out and "BROKEN" not in out, out)
            qmp.close()
    finally:
        stop.set()
    assert not wrong, f"{len(wrong)} checks failed: {wrong}"
    print(f"app_results: ok ({len(ehr.messages)} messages)")
