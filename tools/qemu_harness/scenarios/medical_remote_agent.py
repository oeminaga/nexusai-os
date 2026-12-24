"""Second part of test-medical-remote: agent look-ups in a clinician's session
(2026-12-23).

The hospital is `hospital.py`; the model's replies are scripted
(`fault inject med-agent-say`), because QEMU has no model here.  So this
proves the device's side - who may switch it on and start, what is looked up
and what is refused, that nothing stays - and says nothing about how well a
real model asks.
"""
import json
import os
import re
import tempfile
import threading

from cryptography.hazmat.primitives.asymmetric import ec, rsa

from harness import QemuConsole, qemu_virt_argv
from hospital import CLIENT, HOST, Hospital, fhir_server, fingerprint, make_cert, pdq_server, pid_segment, save_pem

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300
START = "medical remote session start"
VALUES = ("TESTPERSON", "ZEBRANAME", "4.10 mmol", "MRN-77", "Potassium", "QUILLFEATHER")


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="medical-remote-agent-")
    p = lambda n: os.path.join(tmp, n)
    ca_key, leaf_key = ec.generate_private_key(ec.SECP256R1()), ec.generate_private_key(ec.SECP256R1())
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    save_pem(p("fhir.pem"), leaf_key, make_cert("ehr", leaf_key, ca, ca_key), ca)
    rsa_key = rsa.generate_private_key(65537, 2048)
    rsa_cert = make_cert("mpi", rsa_key)
    save_pem(p("pdq.pem"), rsa_key, rsa_cert)
    h, stop = Hospital(), threading.Event()
    h.pdq["MRN-77"] = [pid_segment("MRN-77")]
    web = fhir_server(h, p("fhir.pem"))
    pdq_port = pdq_server(h, p("pdq.pem"), p("device.pem"), stop)
    disk = p("disk.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0", "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0"])
    out, asked = {}, {}

    def boot(con):
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)

    try:
        with QemuConsole(argv, log) as con:
            boot(con)

            def r(name, line, timeout=SLOW):
                before = len(h.seen) + len(h.queries)
                out[name] = con.run(line, timeout)
                asked[name] = len(h.seen) + len(h.queries) - before
                return out[name]

            def say(*replies):
                for x in replies:
                    con.run(f"fault inject med-agent-say {x.encode().hex()}", 60)  # hex: no value in history

            con.run("date", 60)
            con.run(f"user add lab admin {PW}", SLOW)
            con.run(f"user confirm lab {PW} 000000", SLOW)
            con.run(f"user add nurse clinician {PW} {BY}", SLOW)
            r("nurse", f"user confirm nurse {PW} 000000")
            r("add", f"medical remote add fhir ehr https://{HOST}:{h.port}/fhir/r4 client={CLIENT} "
                     f"ca={fingerprint(ca)} {BY}")
            r("addhl7", f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {BY}")
            key = r("key", f"medical remote key {BY}")
            h.jwks = json.loads(re.search(r'\{"keys".*\}', key).group(0))
            pem = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S).group(0)
            with open(p("device.pem"), "w") as fh:
                fh.write(pem.replace("\r", "") + "\n")

            # Who may switch it on, who may start.
            r("s_off", f"{START} {NURSE}")
            r("on", f"medical remote on {BY}")
            r("s_agentoff", f"{START} {NURSE}")
            r("nurse_on", f"medical remote agent on {NURSE}")
            r("agent_on", f"fault as-agent medical remote agent on {BY}")
            r("still", "medical remote", 60)
            r("lab_on", f"medical remote agent on {BY}")
            r("status", "medical remote", 60)
            r("s_nomodel", f"{START} {NURSE}")
            r("s_nosign", START, 60)
            say("TESTPERSON", "RESULTS", "The last potassium was 4.10 mmol/L.")
            r("s_admin", f"{START} {BY}")
            r("s_agent", f"fault as-agent {START} {NURSE}")
            r("s_long", f"{START} 61 {NURSE}")
            for x in (  # the replies to the questions below, in order
                "RESULTS", "It was 5.9 mmol/L.",     # "this patient"
                "TESTPERSON", "Smith",               # neither is in the question
                "The patient has the id MRN-77.",         # the typed id needs no model
            ):
                say(x)
            r("start", f"{START} 5 {NURSE}")
            r("q1", "Last potassium of the patient TESTPERSON?")
            r("q2", "And of this patient before that?")
            r("q3", "Potassium of the patient QUILLFEATHER")
            r("q4", "mpi: who is id=MRN-77?")
            # A command is a question too: nothing else runs in the session.
            r("q5", "history", 60)
            r("stat", "status", 60)
            r("end", "end", 60)
            r("after", "history", 60)
            r("nextafter", f"medical remote next ehr {NURSE}")

            # The switch goes off, and reading stops at the next start.
            r("lab_off", f"medical remote agent off {BY}")
            say("x")
            r("s_off2", f"{START} {NURSE}")
            r("lab_on2", f"medical remote agent on {BY}")

            # Time: at the idle prompt, and under a half typed line.
            con.run("fault inject med-agent-seconds 3", 60)
            r("short", f"{START} {NURSE}")
            con.wait_transcript(r"the agent session is over \(time\)", timeout=60)
            r("idle_after", "date", 60)
            con.run("fault inject med-agent-seconds 6", 60)
            r("short2", f"{START} {NURSE}")
            con.send_raw(b"Potassium of ZEBRANAME")
            con.wait_transcript(r"the line you are typing will be thrown away", timeout=60)
            r("thrown", "", 60)
            r("history2", "history", 60)

            for f in ("console", "event"):  # writes the queued lines first
                r(f"show-{f}", f"log show {f} 400", 120)
            r("io", "log io 80", 120)
            words = ", ".join("'%s'+'%s'" % (v[:4], v[4:]) for v in VALUES)
            r("logs", "python -c import os; d='/var/log/'; "
              "print('LEAKS', [(f, w) for f in os.listdir(d) for w in "
              f"({words}) if w.encode() in open(d+f,'rb').read()]); "
              "b=open(d+'audit.chain','rb').read(); "
              "print('ROWS', [b.count(x) for x in (b'remote/'+b'session', b'remote/'+b'agent-fhir', "
              "b'remote/'+b'agent-hl7', b'medical/'+b'remote-agent')])", 180)
        with QemuConsole(argv, log + ".boot2") as con:
            boot(con)
            out["status2"] = con.run("medical remote", 60)
            out["line2"] = con.run("history", 60)
    finally:
        stop.set()
        web.shutdown()

    wrong = []

    def has(name, *wants):
        for w in wants:
            if w not in out[name]:
                wrong.append(f"{name}: wanted {w!r}, got:\n{out[name][-900:]}")

    def hasnt(name, *bads):
        for b in bads:
            if b in out[name]:
                wrong.append(f"{name}: must not show {b!r}:\n{out[name][-900:]}")

    OPEN = "agent session open"
    has("s_off", "switched off")
    has("s_agentoff", "agent look-ups are")
    has("nurse_on", "role Clinician may not")
    has("agent_on", "refused")
    has("still", "agent look-ups off")
    has("lab_on", "agent look-ups on, in a clinician's session only")
    has("status", "on, 2 server(s), read-only, agent look-ups on")
    has("s_nomodel", "no model is loaded")
    has("s_nosign", "sign-in required")
    has("s_admin", "role Admin may not")
    has("s_agent", "refused")
    has("s_long", "5 to 60")
    for n in ("s_off", "s_agentoff", "s_nomodel", "s_nosign", "s_admin", "s_agent", "s_long", "s_off2"):
        hasnt(n, OPEN)
    has("start", OPEN + " for 5 minutes")
    has("q1", "look-up: ehr Patient family=TESTPERSON", "given=ZEBRANAME", "look-up: ehr Observation patient=p1",
        "4.10 mmol/L  lab range=3.6 to 5.2 mmol/L: within",
        "5.0 mmol/L  general adult range=3.5 to 5.0 mmol/L (ABIM 2026-01)", "newest read:  Potassium  value=4.10 mmol/L",
        "American Board of Internal Medicine", "look-up: ehr next page", "5.0 mmol/L", "agent: The last potassium was 4.10 mmol/L.",
        "read: Patient, Observation; the records above count", "patient: id=p1")
    has("q2", "same patient as before: id=p1", "4.10 mmol/L", "did not match the records")
    hasnt("q2", "5.9")
    has("q3", "no patient found in your question")
    hasnt("q3", "4.10", "5.0 mmol")
    has("q4", "look-up: mpi Patient id=MRN-77", "family=TESTPERSON", "agent: The patient has the id MRN-77.")
    hasnt("q5", "medical remote", "user add")
    has("stat", "minute(s) left")
    has("end", "agent session ended")
    hasnt("after", *VALUES)
    has("nextafter", "no further page")
    has("s_off2", "agent look-ups are")
    has("short", OPEN)
    hasnt("idle_after", "look-up", "over (time)")
    has("thrown", "thrown away")
    hasnt("thrown", "look-up:")
    hasnt("history2", *VALUES)
    for f in ("show-console", "show-event", "io"):
        hasnt(f, *VALUES)
    has("io", "remote-read")
    has("status2", "agent look-ups on")
    hasnt("line2", "no model", "look-up")
    logs = out["logs"].replace("\r", "")
    if not re.search(r"^LEAKS \[\]", logs, re.M):
        wrong.append(f"patient values in a log file:\n{logs[-900:]}")
    rows = re.search(r"^ROWS \[(\d+), (\d+), (\d+), (\d+)\]", logs, re.M)
    assert not wrong, "\n".join(wrong) + f"\nhost: {h.problems}"
    assert rows and int(rows[1]) >= 8 and int(rows[2]) >= 3 and int(rows[3]) >= 1 and int(rows[4]) >= 3, logs[-600:]
    none = [n for n in ("s_off", "s_agentoff", "q3", "stat", "end", "thrown", "s_off2") if asked[n]]
    assert not none, f"the hospital was asked during {none}"
    assert {(m, q) for m, q, _ in h.seen if m != "GET"} == {("POST", "/auth/token")}, h.seen
    assert not [x for x in h.problems if not x.startswith("pdq")], h.problems
    print(f"medical_remote_agent: ok ({len(h.seen)} FHIR requests, {len(h.queries)} queries)")
