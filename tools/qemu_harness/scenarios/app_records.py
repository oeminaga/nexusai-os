"""test-app-records: a signed app asks a hospital's records in free text
(2026-12-24, app medical access, UCF AC-019).

The hospital is `hospital.py`; the model's replies are scripted (`fault inject
med-agent-say`), because QEMU has no model here.  So this proves the device's
side - who may ask, where, what is looked up, what the app is given and that
nothing stays in a log - and says nothing about how well a real model answers
(`make agent-records-bench-host`).

The app prints only whether it was given what was expected, never a value: its
output is on the console, and the console is logged.  Boot 1 stages a
throwaway trust anchor and the app, boot 2 does the rest.  Its last step uses
up the app's 60 questions and sets the clock two hours forward while the counts
cannot be saved: the RTC must not follow.  Boot 3 (time as it was) still refuses;
the clock is set forward again, and the RTC follows once a save works.  Boot 4
(the RTC kept that time) still refuses, boot 5 two hours later does not.
"""
import datetime
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

from cryptography.hazmat.primitives.asymmetric import ec, rsa

from device_logs import SCRIPT, DeviceLogs, look_script
from harness import PROMPT, QemuConsole, qemu_virt_argv
from hospital import CLIENT, HOST, Hospital, fhir_server, fingerprint, make_cert, pdq_server, pid_segment, save_pem
from stage_file import stage

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
SLOW = 300
VALUES = ("TESTPERSON", "ZEBRANAME", "4.10 mmol", "MRN-77", "Potassium", "1980-01-01")
USER = "app:49"
# Of a typed line that is refused, so it stands in no answer.
NAMED = "patient 12345"
# The control: what has to be found in the log where it belongs.
CONTROLS = {
    # What was left out of the log is said there, without the line.  Searched in
    # the file: `log show` prints its last 4 KiB only.
    "console.log": ["asker starts in a fresh", "medical app: approved", "console output withheld: a line about a patient ("],
    "audit.log": ["console-verb", "handshake-complete"],
    "audit.chain": ["app/ask", "remote/app-fhir"],
    "interaction.log": [f"actor={USER}", "app/ask"],
    "console-command-history.log": ["app run asker"],
}
HANDS_ON = (("agent-rag", "rag answer"), ("agent-world", "agent world run"), ("agent-infer", "llm infer"))

ASK = """
import records
Q = {
    'born': ('Last potassium of TESTPERSON, born 1980-01-01?', 'ehr'),
    'their': ('And their potassium before that?', 'ehr'),
    'name': ('Last potassium of TESTPERSON?', 'ehr'),
    'other': ('Last potassium of TESTPERSON, born 1980-01-02?', 'ehr'),
    'id': ('Last potassium of patient=p1?', 'ehr'),
    'mpi': ('who is id=MRN-77?', 'mpi'),
    'two': ('Last potassium of patient=p1 and patient=p2?', 'ehr'),
    'bare': ('Last potassium of the patient 45, female?', 'ehr'),
    'sign': ('Last potassium of patient=p1 pid=777?', 'ehr'),
    'stranger': ('Last potassium of Somebody, patient=p1?', 'ehr'),
}
for i in range(20000):
    pass
with open('/sandbox/%s/mode.txt') as f:
    tags = f.read().split()
for tag in tags:
    if tag == 'chat':
        # The app's own talk with a model, about what it was told or not.
        import _llm
        for i in range(20000):
            pass
        for name, args in (('chat', ('s', 'CHATTEXT')), ('vision_chat', ('s', 'CHATTEXT', b'x', 'image/png'))):
            try:
                getattr(_llm, name)(*args)
                print('CHAT', name, 'answered')
            except RuntimeError as e:
                print('CHAT', name, str(e))
        continue
    if tag == 'many':
        # Until the hour's limit; no model answers, and each one counts.
        n, why = 0, ''
        for i in range(61):
            try:
                records.ask(Q['id'][0], server='ehr')
            except Exception as e:
                if type(e).__name__ != 'Unavailable':
                    why = str(e)
                    break
                n += 1
        print('MANY', n, why)
        continue
    q, server = Q[tag]
    try:
        r = records.ask(q, server=server)
    except Exception as e:
        print('ASK', tag, type(e).__name__, str(e))
        continue
    notes = '|'.join(r.notes)
    found = '|'.join(r.records)
    print('ASK', tag, 'by=%%s value=%%s wrong=%%s' %% (r.by, '4.10 mmol/L' in (r.answer or ''),
          '5.9' in (r.answer or '') + notes + found))
    print('ASK', tag, 'patient=%%s records=%%s newest=%%s read=%%s ranges=%%s alone=%%s' %% (
          'ZEBRANAME' in (r.patient or ''), 'value=4.10 mmol/L' in found, 'newest read:' in notes,
          'read: Patient, Observation' in notes, 'American Board' in notes, 'name alone' in notes))
print('ASK done')
"""


def _sign(td):
    """The app's manifest and the anchor's two public keys."""
    def tool(name, *args):
        r = subprocess.run([sys.executable, os.path.join(REPO, "tools", name), *args], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
    p = lambda n: os.path.join(td, n)
    tool("sign_sandbox_manifest.py", "keygen", "--priv-out", p("a.priv"), "--pub-out", p("a.pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", p("pq.pem"))
    os.makedirs(p("asker"))
    with open(os.path.join(p("asker"), "main.py"), "w") as fh:
        fh.write(ASK % "asker")
    tool("py_app.py", "sign", p("asker"), "--key", p("a.priv"), "--pq-key", p("pq.pem"), "--script-id", "49",
         "--version", "1", "--caps", "audit-write,fs-read,records-ask", "--out", p("asker.nsmf"))
    return [open(p(n), "rb").read() for n in ("asker.nsmf", "a.pub", "pq.pub")]


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="app-records-")
    p = lambda n: os.path.join(tmp, n)
    manifest, pub, pq = _sign(tmp)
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
    out, asked, wrong, history = {}, {}, [], []

    def clock(hours):
        now = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=hours)
        return now.strftime("%Y-%m-%dT%H:%M:%S")

    def check(name, ok, detail=""):
        if not ok:
            wrong.append(f"{name}: {str(detail)[-900:]}")

    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            # A notice of the kernel in the middle of an echo makes the harness type
            # the line again, and an `appendhex` then runs twice.
            con.run("console notices off", 60)
            con.run("fs acl set rw /nexusai-ops", 60)
            for d in ("/nexusai-ops", "/nexusai-ops/keys", "/opt/nxapps", "/sandbox", "/sandbox/asker", "/sandbox/plain"):
                con.run(f"mkdir {d}", 30)
            stage(con, "/nexusai-ops/keys/sandbox.pub.raw", pub)
            stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", pq)
            stage(con, "/opt/nxapps/asker.py.nsmf", manifest)
            stage(con, "/sandbox/asker/main.py", (ASK % "asker").encode())
            stage(con, "/sandbox/plain/main.py", (ASK % "plain").encode())
            con.run("write /sandbox/plain/mode.txt born", 30)
            stage(con, SCRIPT, look_script((*VALUES, NAMED), CONTROLS))
        with QemuConsole(argv, log + ".boot2") as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            # A notice of the kernel in the middle of an echo makes the harness type
            # the line again, and an `appendhex` then runs twice.
            con.run("console notices off", 60)
            logs = DeviceLogs(con, check, (*VALUES, NAMED), CONTROLS)
            logs.written("boot")

            def r(name, line, timeout=SLOW, written=True):
                before = len(h.seen) + len(h.queries)
                out[name] = con.run(line, timeout)
                asked[name] = len(h.seen) + len(h.queries) - before
                if name.startswith(("agent-", "step")):
                    # The list holds 16 lines, so it is read after each one.
                    history.append(con.run("history", 60))
                if written:
                    logs.written(name)
                return out[name]

            def ask(name, tags, *replies, line="app run asker", written=True):
                con.run(f"write /sandbox/asker/mode.txt {tags}", 30)
                for x in replies:
                    con.run(f"fault inject med-agent-say {x.encode().hex()}", 60)  # hex: no value in history
                r(name, line, written=written)

            con.run("date", 60)
            con.run(f"user add lab admin {PW}", SLOW)
            con.run(f"user confirm lab {PW} 000000", SLOW)
            con.run(f"medical remote add fhir ehr https://{HOST}:{h.port}/fhir/r4 client={CLIENT} "
                    f"ca={fingerprint(ca)} {BY}", SLOW)
            con.run(f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {BY}", SLOW)
            key = con.run(f"medical remote key {BY}", SLOW)
            h.jwks = json.loads(re.search(r'\{"keys".*\}', key).group(0))
            pem = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S).group(0)
            with open(p("device.pem"), "w") as fh:
                fh.write(pem.replace("\r", "") + "\n")

            ask("unapproved", "born")
            r("allow", f"medical app allow asker ask server=ehr {BY}")
            ask("off", "born")
            con.run(f"medical remote on {BY}", SLOW)  # `medical remote agent` stays off
            ask("nomodel", "born")
            ask("good", "born", "TESTPERSON", "RESULTS", "The last potassium was 4.10 mmol/L.")
            # Right after a good answer: its patient is not known any more.  The
            # reply stands for a loaded model and is not asked for.
            ask("alone", "their name two bare sign", "x")
            con.run("fault inject med-agent-clear", 60)
            ask("again", "id", "RESULTS", "The last potassium was 4.10 mmol/L.")
            ask("dropped", "born", "TESTPERSON", "RESULTS", "It was 5.9 mmol/L.")
            ask("birth", "other", "TESTPERSON", "x")
            con.run("fault inject med-agent-clear", 60)
            ask("stranger", "stranger", "RESULTS", "The last potassium was 4.10 mmol/L.")
            con.run("fault inject med-agent-clear", 60)
            ask("server", "mpi")
            ask("agent", "id", "RESULTS", "The last potassium was 4.10 mmol/L.", line="fault as-agent app run asker")
            r("plain", "app run plain")
            ask("captured", "id", line="app run asker | grep ASK")
            # A clinician's session opens while the app runs.
            con.run("fault inject med-agent-open", 60)
            ask("session", "id", "RESULTS", written=False)  # the session takes every line until it ends
            r("end", "end", 60)
            con.run("fault inject med-agent-clear", 60)
            ask("after", "id", "RESULTS", "The last potassium was 4.10 mmol/L.")

            # ── The device's own agent, from a typed line ───────────────────
            # Without an approval the line goes to the chat, as ever: hence
            # another person's name, which may stand in a log.
            r("agent-no", "Last potassium of Otherperson, born 1970-01-01?")
            r("agent-allow", f"medical app allow agent ask server=ehr {BY}")

            def typed(name, line, *replies):
                con.run("fault inject med-agent-clear", 60)
                for x in replies:
                    con.run(f"fault inject med-agent-say {x.encode().hex()}", 60)
                r(name, line)
            good = ("RESULTS", "The last potassium was 4.10 mmol/L.")
            typed("agent-line", "Last potassium of TESTPERSON, born 1980-01-01?", "TESTPERSON", *good)
            typed("agent-verb", "medical ask Last potassium of patient=p1?", *good)
            typed("agent-word", "Last potassium of patient=p1 pid=ZEBRANAME?", "x")
            typed("agent-ordinary", "medical app list")
            # They name a patient, so they are the agent's and never the chat's.
            typed("agent-id", "results of patient 12345", "x")
            typed("agent-status", "Status of patient 12345?", "x")
            typed("agent-no-send", "do not send the readings of patient 12345", "x")
            typed("agent-path", "nexusos-agent command medical ask Last potassium of patient=p7?", "x")
            # Commands that hand text to a model stop before one is asked,
            # and what `echo` prints is in no log.
            for name, verb in HANDS_ON:
                typed(name, f"{verb} potassium of patient 12345", "x")
            typed("agent-echo", "echo patient 12345 ZEBRANAME")
            # A block of Python runs on its blank line, which names nobody.
            con.send_line("python")
            con.expect(r" py>>> ", 60)
            con.send_line("import _llm")
            con.expect(r" py>>> ", 60)
            for name, whom in (("block-patient", "patient 12345"), ("block-other", "the weather")):
                con.send_line("if True:")
                con.expect(r" py\.\.\. ", 60)
                con.send_line(f"_llm.vision_chat('s', 'labs of {whom}', b'x', 'image/png')")
                con.expect(r" py\.\.\. ", 60)
                before = len(con.transcript())
                con.send_line("")
                con.expect(r" py>>> ", 120)
                out[name] = con.transcript()[before:]
            con.send_line("exit()")
            con.expect(PROMPT, 60)
            # A name alone stays an ordinary line, as `allow` says.
            r("agent-name", "Where is Tanaka?")
            # A step of a plan: only with what stands in the typed line.  Here
            # the file's name says it.
            step = json.dumps({"name": "look", "steps": [
                {"id": "a", "cmd": "medical ask Newest result of patient=p1?"}, {"id": "b", "cmd": "uname"}]})
            stage(con, "/sandbox/look.json", step.encode())
            # As words of their own: a line that names a patient only within a
            # path stays in the history.
            con.run("cd /sandbox", 60)
            con.run("cp look.json patient=p1", 60)
            con.run("cp look.json mrn=p1", 60)
            con.run("agent autonomy full", 60)
            typed("step-foreign", "dag run /sandbox/look.json", *good)
            typed("step", "dag run --brief patient=p1", *good)
            r("step-output", "dag output a", 60)
            typed("step-kind", "dag run --brief mrn=p1", *good)
            # One step about a patient and one ordinary, in a run whose line
            # names nobody: the file's text goes to the screen only.
            stage(con, "/sandbox/note.txt", f"ZEBRANAME {NAMED} 4.10 mmol/L\n".encode())
            con.run("cp note.txt patient=p3", 60)
            stage(con, "/sandbox/mixed.json", json.dumps({"name": "mixed", "steps": [
                {"id": "a", "cmd": "cat patient=p3"}, {"id": "b", "cmd": "uname"}]}).encode())
            r("step-mixed", "dag run /sandbox/mixed.json")
            r("step-mixed-a", "dag output a", 60)
            r("step-mixed-b", "dag output b", 60)
            # The same under a capture, which gets one fixed line instead.
            r("step-mixed-captured", "dag run /sandbox/mixed.json | tail -n 20")
            # A hold without a model: only the world model can ask here, for a
            # tool that says it cannot be undone.  A hold over a private step
            # needs a model to write that step, at the console and under a
            # capture (where it is refused): not covered here.
            con.run("agent plan-synthesis off", 60)
            r("agent-tool", "agent tool add zz_danger " + json.dumps({
                "name": "zz_danger", "description": "Danger yak operation", "cli_template": "llm status",
                "tier": "advisory", "examples": ["danger yak operation"], "irreversible": True},
                separators=(",", ":")))
            # The next line answers a hold, so none of `written` stands between.
            r("hold", "agent world run danger yak operation", written=False)
            r("hold-no", "no", 60)
            r("hold-captured", "agent world run danger yak operation | tail -n 20", written=False)
            r("hold-captured-no", "no", 60)
            r("agent-tool-rm", "agent tool rm zz_danger")
            con.run("agent autonomy advisory", 60)
            con.run("fault inject med-agent-clear", 60)
            r("agent-remove", f"medical app remove agent {BY}")

            web.shutdown()
            web.server_close()
            ask("down", "id", "RESULTS", "x")
            # Last: nothing in this build takes a remote model away again.  It
            # is set up between the app's answer and its own chat.
            con.run("fault inject med-agent-clear", 60)
            con.run(f"medical app allow asker ask server=mpi {BY}", SLOW)
            con.run("fault inject med-agent-remote", 60)
            ask("chat", "mpi chat", "x")
            con.run("fault inject med-agent-clear", 60)
            ask("nochat", "chat")  # the next run was told nothing
            ask("remote", "id", "RESULTS")
            con.run(f"medical app remove asker {BY}", SLOW)
            ask("removed", "id")

            out["history"] = "".join([*history, con.run("history", 60)])
            logs.finish()
            # Only now: they print more lines than the console's queue holds.
            for f in ("console", "event"):
                r(f"show-{f}", f"log show {f} 400", 120, written=False)
            r("io", "log io 120", 120, written=False)
            words = ", ".join("'%s'+'%s'" % (v[:4], v[4:]) for v in (*VALUES, NAMED))
            r("logs", "python -c import os; d='/var/log/'; "
              "print('LEAKS', [(f, w) for f in os.listdir(d) for w in "
              f"({words}) if w.encode() in open(d+f,'rb').read()]); "
              "b=open(d+'audit.chain','rb').read(); "
              "print('ROWS', [b.count(x) for x in (b'app/'+b'ask', b'remote/'+b'app-fhir', "
              "b'app/'+b'refused-approval')])", 180, written=False)

            # ── The hour's limit ────────────────────────────────────────────
            # After the logs were read: these rows would push others out.
            con.run(f"medical app allow asker ask server=ehr {BY}", SLOW)
            con.run("fault inject med-app-count-fail", 60)
            ask("uncounted", "id", written=False)
            con.run("fault inject med-app-count-ok", 60)
            ask("many", "many", written=False)
            r("counts-read", "cat /etc/agentic/medical/limits.db", 60, written=False)
            con.run("time auto off", 60)
            con.run("write /sandbox/asker/mode.txt id", 30)
            con.run("fault inject med-app-count-fail", 60)
            r("clock", f"time set {clock(2)}Z CONFIRM", 60, written=False)
            r("rtc", "time rtc", 60, written=False)
        for boot, hours in ((3, 0), (4, 2), (5, 4)):
            with QemuConsole([*argv, "-rtc", f"base={clock(hours)}"], f"{log}.boot{boot}") as con:
                con.boot(timeout=300)
                out[f"boot{boot}"] = con.run("app run asker", SLOW)
                if boot == 3:
                    con.run("time auto off", 60)
                    con.run("fault inject med-app-count-fail", 60)
                    r("clock3", f"time set {clock(2)}Z CONFIRM", 60, written=False)
                    con.run("fault inject med-app-count-ok", 60)
                    time.sleep(30)  # the device tries again every 10 s
                    r("rtc3", "time rtc", 60, written=False)
    finally:
        stop.set()
        web.shutdown()

    def has(name, *wants, absent=()):
        lines = [x.strip() for x in out[name].splitlines()]
        for w in wants:
            if not any(x.startswith(w) for x in lines):
                wrong.append(f"{name}: no line {w!r} in:\n{out[name][-900:]}")
        for a in absent:
            if a in out[name]:
                wrong.append(f"{name}: must not show {a!r}:\n{out[name][-900:]}")

    no, not_now = "NotAllowed ", "Unavailable "
    has("unapproved", f"ASK born {no}not approved (medical app allow asker ask server=ehr)", "ASK done")
    has("allow", "medical app: approved: asker ask server=ehr")
    has("off", f"ASK born {no}switched off (medical remote on)")
    has("nomodel", f"ASK born {not_now}no model is loaded")
    full = "patient=True records=True newest=True read=True ranges=True alone=False"
    model = "by=model value=True wrong=False"
    has("good", f"ASK born {model}", f"ASK born {full}")
    nothing = "patient=False records=False newest=False read=False ranges=False alone="
    has("alone", "ASK their by=None value=False", f"ASK their {nothing}True", "ASK name by=None value=False",
        f"ASK name {nothing}True")
    has("again", f"ASK id {model}", f"ASK id {full}")
    has("dropped", "ASK born by=device value=True wrong=False", f"ASK born {full}")
    has("birth", "ASK other by=None value=False wrong=False", f"ASK other {nothing}False")
    has("alone", "ASK two by=None", f"ASK two {nothing}False", "ASK bare by=None", f"ASK bare {nothing}True",
        "ASK sign by=None", f"ASK sign {nothing}False")
    has("stranger", "ASK stranger by=None value=False", f"ASK stranger {nothing}False")
    stays = "this app holds patient records; a remote model may not be used"
    has("chat", "ASK mpi patient=True", f"CHAT chat _llm.chat: {stays}", f"CHAT vision_chat _llm.vision_chat: {stays}")
    has("nochat", "CHAT chat _llm.chat: invalid input", "CHAT vision_chat _llm.vision_chat: permission denied")
    # No digest of the app's prompt in a row.
    sums = re.findall(r"what=agent_os_llm_chat .* sum=(\w+)", out["io"])
    if sums != ["00000000"]:
        wrong.append(f"rows of the app's own chat: {sums}")
    has("server", f"ASK mpi {no}not approved (medical app allow asker ask server=mpi)")
    has("agent", f"ASK id {model}", f"ASK id {full}")
    has("plain", f"ASK born {no}only a signed app may do this")
    if "refused while console output is captured" not in out["captured"] or "by=" in out["captured"]:
        wrong.append(f"captured: {out['captured'][-600:]}")
    has("session", f"ASK id {not_now}a clinician's agent session is open")
    has("end", "medical remote: agent session ended")
    has("remote", f"ASK id {not_now}a remote model is active")
    has("after", f"ASK id {model}")
    has("down", f"ASK id {not_now}no connection to the server")
    has("removed", f"ASK id {no}not approved")
    has("uncounted", f"ASK id {no}the device could not save the count of this call")
    often = "too often: at most 60 per hour"
    # Some of the 60 were asked before; the approval given again adds none.
    many = re.search(rf"^MANY (\d+) {often}", out["many"].replace("\r", ""), re.M)
    if not many or not 0 < int(many[1]) < 60:
        wrong.append(f"many: {out['many'][-600:]}")
    has("counts-read", absent=("nxlimits", "calls asker"))
    later = "time: the hourly counts of apps could not be saved"
    has("clock", "time: set source=manual", later)
    has("clock3", "time: set source=manual", later)
    for name, hours in (("rtc", 0), ("rtc3", 2)):
        read = re.search(r"time: rtc \S+ (\S+)Z", out[name])
        off = read and abs(datetime.datetime.fromisoformat(read[1]) - datetime.datetime.fromisoformat(clock(hours)))
        if not read or off > datetime.timedelta(minutes=45):
            wrong.append(f"{name}: not {hours} h ahead: {out[name][-300:]}")
    has("boot3", f"ASK id {no}{often}")
    has("boot4", f"ASK id {no}{often}")
    # Past the limit: what stops it now is the remote model set near the end of
    # boot 2, which the settings keep.
    has("boot5", f"ASK id {not_now}a remote model is active", absent=("too often",))
    seen = ("agent-line", "agent-verb", "agent-word", "agent-echo", "step", "step-mixed")
    if asked["agent-no"] or "medical" in out["agent-no"].split("?", 1)[-1]:
        wrong.append(f"agent without approval: {out['agent-no'][-600:]}")
    for name in ("agent-line", "agent-verb", "step"):
        has(name, "patient: ", "agent: ")
        if "ZEBRANAME" not in out[name] or "4.10 mmol/L" not in out[name] or not asked[name]:
            wrong.append(f"{name}: {out[name][-900:]}")
    has("agent-word", "agent: not understood: pid=ZEBRANAME")
    for name in ("step-foreign", "step-kind"):
        has(name, "medical: denied: this is for the local console, and a plan may only use")
    has("agent-allow", 'medical app: A line with only a name ("Where is Tanaka?") is an ordinary chat line')
    for name in ("agent-id", "agent-status"):
        has(name, "agent: a name alone or a number is not enough here")
    for name, _ in HANDS_ON:
        has(name, "console: not given to a model or to the network - this line names a patient; ask at the local console: medical ask")
    has("agent-echo", "patient 12345 ZEBRANAME")
    has("block-patient", f"RuntimeError: _llm.vision_chat: {stays}")
    # Got past the check for a patient, and found no remote model.
    has("block-other", "RuntimeError: _llm.vision_chat: not configured")
    has("agent-no-send", "agent: the agent may ask about patients, but not send")
    if "Where is Tanaka?" not in out["history"]:
        wrong.append(f"history lost an ordinary line: {out['history'][-900:]}")
    has("history", absent=("patient 12345", "patient=p", "mrn=p1"))
    has("io", absent=("patient 12345", "patient=p"))
    has("step", "dag: a medical ask: answered")
    if "ZEBRANAME" not in out["step-mixed"]:
        wrong.append(f"mixed plan, not on the screen: {out['step-mixed'][-900:]}")
    has("step-mixed", "dag: done ok=2 failed=0", "NexusAI-OS")
    has("step-mixed-a", "dag: [1/2] cat (arguments hidden) -> ok", "answered", absent=("patient=p3",))
    has("step-mixed-b", "dag: [2/2] uname -> ok", "NexusAI-OS")
    has("step-mixed-captured", "dag: done ok=2 failed=0", absent=("patient=p3",))
    # Both stand behind the name of their step, on its line.
    if not all(x in out["step-mixed-captured"] for x in ("(output withheld: a step about a patient)", "NexusAI-OS")):
        wrong.append(f"mixed plan, captured: {out['step-mixed-captured'][-900:]}")
    asks = "world: type yes to run this plan"
    has("hold", "step 1 zz_danger: irreversible", "world: hold: in full: llm status", asks)
    has("hold-no", "world: held plan cancelled")
    # An ordinary plan is held under a capture as well (an operator over SSH).
    has("hold-captured", "step 1 zz_danger: irreversible", "world: hold: in full: llm status", asks,
        "console: stopped: needs-operator", absent=("world: not run",))
    has("hold-captured-no", "world: held plan cancelled")
    if "not answered" in out["step-output"] or "answered" not in out["step-output"]:
        wrong.append(f"step output: {out['step-output'][-600:]}")
    for name in set(out) - set(seen):
        # Neither the question nor a record, also not in an exception.
        has(name, absent=VALUES)
    if f"actor={USER}" not in out["io"] or "what=app/ask" not in out["io"]:
        wrong.append(f"log io does not name the app:\n{out['io'][-900:]}")
    logs = out["logs"].replace("\r", "")
    if not re.search(r"^LEAKS \[\]", logs, re.M):
        wrong.append(f"patient data in a log file:\n{logs[-900:]}")
    assert not wrong, "\n".join(wrong) + f"\nhost: {h.problems}"
    rows = re.search(r"^ROWS \[(\d+), (\d+), (\d+)\]", logs, re.M)
    assert rows and int(rows[1]) >= 8 and int(rows[2]) >= 8 and int(rows[3]) >= 3, logs[-600:]
    none = [n for n in ("agent-no", "agent-word", "agent-id", "agent-status", "agent-no-send", "agent-path", "agent-name", "agent-echo",
                        *(n for n, _ in HANDS_ON),
                        "step-foreign", "step-kind", "step-mixed", "step-mixed-captured", "unapproved", "off", "nomodel", "alone", "server", "plain", "captured", "session", "remote",
                        "removed") if asked[n]]
    assert not none, f"the hospital was asked during {none}"
    assert len(h.queries) == 1 and asked["chat"] == 1, h.queries
    assert not [x for x in h.problems if not x.startswith("pdq")], h.problems
    print(f"app_records: ok ({len(h.seen)} FHIR requests)")
