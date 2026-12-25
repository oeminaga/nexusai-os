"""test-app-identity: a signed Python app runs under its own identity
(2026-12-24, app medical access, UCF SBX-001).

`app run <name>` runs `/sandbox/<name>/main.py` as before when the app has no
manifest.  With `/opt/nxapps/<name>.py.nsmf` it runs with exactly the
manifest's rights, in an interpreter nothing else has touched, from code whose
every byte was signed - or not at all.

With the rights to a hospital's servers the manifest is only half: an Admin
approves the app for one right and one server (`medical app allow`, UCF
AC-019), for this version of its code and for the server's entry as it is.
The gate itself is asked by the test verbs `fault inject med-app-gate` (this
line's origin) and `med-app-probe` (from inside the next script).

Boot 1 stages a throwaway trust anchor (made per run, never committed), the
apps and their manifests; without an anchor nothing signed runs.  Boot 2 has
the anchor and drives every case.  Boot 3: still runs,
approvals are kept, and an old signed version put back runs without one.  Boot
4: a volume whose list of approvals and hourly counts are cut short.  Needs a `fault-injection`
build with `medical-send` and `lab-no-mfa`.
"""
import os
import re
import subprocess
import sys
import tempfile
import time

from harness import PROMPT, QemuConsole, qemu_virt_argv
from stage_file import stage

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

ALL = "fs-read,fs-write,audit-write"
WARD_CAPS = "audit-write,records-ask,results-send,results-unattended"
PW = "LabPassw0rd!"
ADMIN = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # a sign-in is 600k PBKDF2 rounds under TCG
MARK = "KEPTBYAPP7731"

# Shared by the apps: is the running script the agent's?  An agent may not
# write a program of /sandbox, an operator's script may (rights allowing).
AGENT = """
def agent(me):
    p = '/sandbox/' + me + '/probe.py'
    try:
        with open(p, 'w') as f:
            f.write('x')
    except OSError:
        return 'refused'
    os.remove(p)
    return 'written'
"""

SIGNED = ("import os, sys\n" + AGENT + f"""
print('IDENT start agent=' + agent('signed'))
print('IDENT leak=' + str('LEAK' in globals()))
import fhir
print('IDENT patched=' + str(hasattr(fhir, 'leak')))
import helper, sub.deep
print('IDENT helper=%d deep=%d' % (helper.VALUE, sub.deep.VALUE))
import hashlib, json, random
print('IDENT own=%s' % [hasattr(m, 'MINE') for m in (hashlib, json, random)])
print('IDENT json=' + json.dumps([1]))
import _agent
print('IDENT ask=' + _agent.ask('hi')[:40])
sys.path.insert(0, '/packages')
sys.path.append('/')
sys.path.append('/sandbox/plain')
for m in ('evil', 'plainlib'):
    try:
        __import__(m)
        print('IDENT ' + m + '=imported')
    except ImportError:
        print('IDENT ' + m + '=ImportError')
print('IDENT end agent=' + agent('signed'))
APPVAR = '{MARK}'
fhir.leak = APPVAR
""")
# The console's own reader stops at 16 KiB; this one must not.
SIGNED += "# padding\n" * ((17 * 1024 - len(SIGNED)) // 10 + 1) + "print('IDENT last line')\n"

SMALL = ("import os\n" + AGENT + """
import _agent
print('SMALL ask=' + _agent.ask('hi')[:40])
""")

TAMPER = """
with open('/sandbox/tamper/late.py', 'w') as f:
    f.write('print("TAMPER ran")\\n')
try:
    import late
    print('TAMPER imported')
except ImportError as e:
    print('TAMPER ImportError ' + str(e))
"""

SPIN = """
print('SPIN ready')
while True:
    try:
        while True:
            pass
    except KeyboardInterrupt:
        print('SPIN caught')
"""

STAY = """
import _gui
_gui.set_background_active(1)
print('STAY set')
raise ValueError('boom')
"""

HEIR = "print('HEIR ran')\n"

# The loop is where the test verb gets its turn (the VM hook).
WARD = "for i in range(20000):\n    pass\nprint('WARD v%d ran')\n"

PLAIN = """
import _agent, fhir
print('PLAIN ask=' + _agent.ask('hi')[:40])
LEAK = 1
fhir.leak = 1
for i in range(20000):
    pass
"""

# name: (files, script id, rights, how the manifest is wrong)
APPS = {
    "signed": ({"main.py": SIGNED, "helper.py": "VALUE = 6\n", "sub/deep.py": "VALUE = 7\n",
                "hashlib.py": "MINE = 1\n", "json.py": "MINE = 1\n", "random.py": "MINE = 1\n"}, 40, ALL, ""),
    "small": ({"main.py": SMALL, "helper.py": "VALUE = 1\n"}, 41, ALL, ""),
    "tamper": ({"main.py": TAMPER, "late.py": "VALUE = 1\n"}, 42, ALL, ""),
    "badsig": ({"main.py": "print('BADSIG ran')\n"}, 43, ALL, "key"),
    "renamed": ({"main.py": "print('RENAMED ran')\n"}, 44, ALL, "name"),
    "spin": ({"main.py": SPIN}, 45, ALL, ""),
    "stay": ({"main.py": STAY}, 46, ALL, ""),
    "twin": ({"main.py": "print('TWIN ran')\n"}, 40, ALL, ""),
    "ward": ({"main.py": WARD % 1}, 49, WARD_CAPS, ""),
    "mute": ({"main.py": "print('MUTE ran')\n"}, 47, "fs-read", ""),
}


def _sign_all(td):
    """{app: manifest}, and the anchor's two public keys."""
    def tool(name, *args):
        r = subprocess.run([sys.executable, os.path.join(REPO, "tools", name), *args], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
    p = lambda n: os.path.join(td, n)
    for k in ("a", "b"):
        tool("sign_sandbox_manifest.py", "keygen", "--priv-out", p(k + ".priv"), "--pub-out", p(k + ".pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", p("pq.pem"))
    out = {}
    for app, (files, script, caps, wrong) in APPS.items():
        folder = os.path.join(td, app if wrong != "name" else "original")
        for rel, text in files.items():
            os.makedirs(os.path.dirname(os.path.join(folder, rel)), exist_ok=True)
            with open(os.path.join(folder, rel), "w") as fh:
                fh.write(text)
        tool("py_app.py", "sign", folder, "--key", p("b.priv" if wrong == "key" else "a.priv"), "--pq-key", p("pq.pem"),
             "--script-id", str(script), "--version", "1", "--caps", caps, "--out", p(app + ".nsmf"))
        with open(p(app + ".nsmf"), "rb") as fh:
            out[app] = fh.read()
    os.makedirs(p("heir"))
    with open(os.path.join(p("heir"), "main.py"), "w") as fh:
        fh.write(HEIR)
    for name, app, script, version in (("small v2", "small", 41, 2), ("small moved", "small", 48, 1),
                                       ("heir", "heir", 41, 3)):
        tool("py_app.py", "sign", p(app), "--key", p("a.priv"), "--pq-key", p("pq.pem"),
             "--script-id", str(script), "--version", str(version), "--caps", ALL, "--out", p("more"))
        with open(p("more"), "rb") as fh:
            out[name] = fh.read()
    for version in (2, 3):
        folder = os.path.join(td, f"v{version}", "ward")
        os.makedirs(folder)
        with open(os.path.join(folder, "main.py"), "w") as fh:
            fh.write(WARD % version)
        tool("py_app.py", "sign", folder, "--key", p("a.priv"), "--pq-key", p("pq.pem"), "--script-id", "49",
             "--version", str(version), "--caps", WARD_CAPS, "--out", p("more"))
        with open(p("more"), "rb") as fh:
            out[f"ward v{version}"] = fh.read()
    with open(p("a.pub"), "rb") as a, open(p("pq.pub"), "rb") as pq:
        return out, a.read(), pq.read()


def _argv(kernel, cpu_args, disk):
    return qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "app-identity-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = _argv(kernel, cpu_args, disk)
    with tempfile.TemporaryDirectory(prefix="app-identity-") as td:
        manifests, pub, pq = _sign_all(td)
    failed = []
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        _stage(con, manifests, pub, pq)
        _refused(con, failed, "no trust anchor", "small", "no sandbox trust anchor provisioned", "SMALL")
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        _boot2(con, failed, manifests)
        _approvals(con, failed, manifests)
    with QemuConsole(argv, log + ".boot3") as con:
        con.boot(timeout=300)
        _signed_runs(con, failed, "boot 3", "app run signed", "written")
        _approvals_kept(con, failed, manifests)
    damaged = _damaged_volume(state)
    with QemuConsole(_argv(kernel, cpu_args, damaged), log + ".damaged") as con:
        con.boot(timeout=300)
        _approvals_damaged(con, failed)
    with QemuConsole(_argv(kernel, cpu_args, damaged), log + ".damaged2") as con:
        con.boot(timeout=300)
        _used_up(con, failed, "damaged counts, after a restart")
    assert not failed, "\n" + "\n".join(failed)


def _stage(con, manifests, pub, pq):
    con.run("fs acl set rw /nexusai-ops", timeout=60)
    con.run("fs acl set rw /packages", timeout=60)
    for d in ("/nexusai-ops", "/nexusai-ops/keys", "/opt/nxapps", "/packages", "/sandbox", "/sandbox/plain"):
        con.run(f"mkdir {d}", timeout=30)
    stage(con, "/nexusai-ops/keys/sandbox.pub.raw", pub)
    stage(con, "/nexusai-ops/keys/sandbox_mldsa65.pub", pq)
    stage(con, "/packages/evil.py", b"VALUE = 1\n")
    stage(con, "/sandbox/plain/main.py", PLAIN.encode())
    stage(con, "/sandbox/plain/plainlib.py", b"VALUE = 1\n")
    for app, (files, _, _, _) in APPS.items():
        con.run(f"mkdir /sandbox/{app}", timeout=30)
        for rel, text in files.items():
            if "/" in rel:
                con.run(f"mkdir /sandbox/{app}/{rel.rsplit('/', 1)[0]}", timeout=30)
            stage(con, f"/sandbox/{app}/{rel}", text.encode())
        stage(con, f"/opt/nxapps/{app}.py.nsmf", manifests[app])


def _want(failed, name, out, *wanted, absent=()):
    lines = [line.strip() for line in out.splitlines()]
    for w in wanted:
        if not any(line.startswith(w) for line in lines):
            failed.append(f"{name}: no line {w!r} in {out.strip()[-900:]!r}")
    for a in absent:
        if a in out:
            failed.append(f"{name}: {a!r} must not appear: {out.strip()[-900:]!r}")


def _signed_runs(con, failed, name, line, agent):
    out = con.run(line, timeout=240)
    _want(failed, name, out,
          f"IDENT start agent={agent}", "IDENT leak=False", "IDENT patched=False", "IDENT helper=6 deep=7",
          "IDENT own=[False, False, False]", "IDENT json=[1]", "IDENT ask=agent: capability denied",
          "IDENT evil=ImportError", "IDENT plainlib=ImportError", f"IDENT end agent={agent}", "IDENT last line",
          absent=("refused -", "Traceback", "wiped"))


def _refused(con, failed, name, app, why, marker):
    _want(failed, name, con.run(f"app run {app}", timeout=120), f"app: refused - {why}", absent=(marker,))


def _common(con, failed, name):
    """The console is the ordinary one again: common rights, nothing of the app."""
    out = con.run("python -c exec(\"import _agent, fhir\\nprint('COMMON ' + _agent.ask('hi')[:40])\\n"
                  "print('VISIBLE %s %s' % ('APPVAR' in globals(), hasattr(fhir, 'leak')))\")", timeout=120)
    _want(failed, f"{name}, common state", out, "COMMON ", "VISIBLE False False", absent=("capability denied",))


def _boot2(con, failed, manifests):
    # `badsig`, `renamed` and `twin` were left out at boot: a row for each, and
    # none that says an app was started.
    out = con.run("python -c b=open('/var/log/audit.chain','rb').read(); "
                  "print('ROWS', b.count(b'app_boot_install'), b.count(b'app_run_start'))", timeout=240)
    m = re.search(r"^ROWS (\d+) (\d+)", out, re.M)
    if not m or int(m[1]) < 3 or m[2] != "0":
        failed.append(f"boot refusals: {out[-300:]}")
    out = con.run("app run plain", timeout=120)
    _want(failed, "plain", out, "PLAIN ask=", absent=("capability denied", "refused"))
    out = con.run("python -c print('KEPT', LEAK)", timeout=60)
    _want(failed, "a plain app leaves its names, as before", out, "KEPT 1")

    _signed_runs(con, failed, "signed", "app run signed", "written")
    out = con.run(f"fault inject python-find {MARK}", timeout=120)
    _want(failed, "wiped", out, "fault: python-find 0")
    _common(con, failed, "after signed")
    con.run("write /sandbox/signed/settings.txt changed", timeout=30)
    _signed_runs(con, failed, "signed again", "app run signed", "written")
    _signed_runs(con, failed, "agent", "fault as-agent app run signed", "refused")
    _common(con, failed, "after the agent's run")

    out = con.run("app run small", timeout=120)
    _want(failed, "small", out, "SMALL ask=agent: capability denied")
    out = con.run("python run /sandbox/small/main.py", timeout=120)
    _want(failed, "python run", out, "SMALL ask=", absent=("capability denied",))

    code = "the app's code does not match its manifest"
    con.run("write /sandbox/small/new.py VALUE = 1", timeout=30)
    _refused(con, failed, "a new file", "small", code, "SMALL")
    con.run("rm /sandbox/small/new.py", timeout=30)
    con.run("mkdir /sandbox/small/.hidden", timeout=30)
    con.run("write /sandbox/small/.hidden/.x.py VALUE = 1", timeout=30)
    _refused(con, failed, "a hidden file", "small", code, "SMALL")
    con.run("rm /sandbox/small/.hidden/.x.py", timeout=30)
    _want(failed, "small, as signed again", con.run("app run small", timeout=120), "SMALL ask=")
    con.run("append /sandbox/small/helper.py #", timeout=30)
    _refused(con, failed, "a changed helper", "small", code, "SMALL")
    stage(con, "/sandbox/small/helper.py", APPS["small"][0]["helper.py"].encode())
    _want(failed, "small, helper restored", con.run("app run small", timeout=120), "SMALL ask=")
    con.run("append /sandbox/small/main.py #", timeout=30)
    _refused(con, failed, "a changed main.py", "small", code, "SMALL")
    con.run("rm /sandbox/small/main.py", timeout=30)
    _refused(con, failed, "no main.py", "small", "no main.py in the app folder", "SMALL")
    stage(con, "/sandbox/small/main.py", APPS["small"][0]["main.py"].encode())
    # An update under the same id, and back to the version before it.
    stage(con, "/opt/nxapps/small.py.nsmf", manifests["small v2"])
    _want(failed, "version 2", con.run("app run small", timeout=120), "SMALL ask=agent: capability denied")
    stage(con, "/opt/nxapps/small.py.nsmf", manifests["small"])
    _refused(con, failed, "version 1 again", "small", "manifest version not newer than the installed one", "SMALL")
    # The app moves to another id: the old one keeps no rights, so another app
    # can have it.
    stage(con, "/opt/nxapps/small.py.nsmf", manifests["small moved"])
    _want(failed, "small under another id", con.run("app run small", timeout=120), "SMALL ask=agent: capability denied")
    con.run("mkdir /sandbox/heir", timeout=30)
    stage(con, "/sandbox/heir/main.py", HEIR.encode())
    stage(con, "/opt/nxapps/heir.py.nsmf", manifests["heir"])
    _want(failed, "the id left behind", con.run("app run heir", timeout=120), "HEIR ran")

    out = con.run("app run tamper", timeout=120)
    _want(failed, "helper overwritten by the app", out, "TAMPER ImportError", absent=("TAMPER ran", "TAMPER imported"))
    _refused(con, failed, "tamper again", "tamper", code, "TAMPER")
    _refused(con, failed, "bad signature", "badsig", "manifest signature invalid", "BADSIG")
    _refused(con, failed, "another app's manifest", "renamed", code, "RENAMED")
    _refused(con, failed, "an id in use", "twin", "manifest script id already used by another app", "TWIN")
    _want(failed, "no audit-write", con.run("app run mute", timeout=120), absent=("MUTE ran", "refused"))

    out = con.run("app run stay", timeout=120)
    _want(failed, "stay", out, "STAY set", "ValueError: boom", "app: stay cannot stay in the background")
    _common(con, failed, "after an exception")

    # The first Ctrl-C is caught by the app, the second aborts it: the exit
    # with nothing of the app's own code left to run.
    con.send_line("app run spin")
    con.expect(r"SPIN ready", timeout=120)
    time.sleep(1)
    con.send_raw(b"\x03")
    con.expect(r"SPIN caught", timeout=60)
    time.sleep(1)
    con.send_raw(b"\x03")
    con.expect(r"python: aborted", timeout=60)
    con.expect(PROMPT, timeout=120)
    _common(con, failed, "after an abort")

    out = con.run("audit verify", timeout=120)
    if not re.search(r"in-memory chain OK", out):
        failed.append(f"audit chain: {out[-300:]}")


GATE = "fault: med-app-gate "
MAIN, LAB = "server=ehr-main", "server=lab"
PERSON = "medical app: refused - a person at the local console only"


def _users(con, failed):
    con.run(f"user add lab admin {PW}", SLOW)
    _want(failed, "admin", con.run(f"user confirm lab {PW} 000000", SLOW), "user: lab active")
    con.run(f"user add nurse clinician {PW} {ADMIN}", SLOW)
    _want(failed, "clinician", con.run(f"user confirm nurse {PW} 000000", SLOW), "user: nurse active")


def _app(con, failed, name, line, *wanted, absent=()):
    out = con.run(f"medical app {line}", SLOW)
    _want(failed, name, out, *wanted, absent=absent)
    return out


def _gate(con, failed, name, right, want, version=2, server="ehr-main", by="app run"):
    """What the gate says to the app `ward` from inside its own run."""
    con.run(f"fault inject med-app-probe {right} {server}", timeout=30)
    out = con.run(f"{by} ward" if by == "app run" else by, timeout=120)
    _want(failed, name, out, GATE + want, f"WARD v{version} ran")


def _put(con, manifests, version):
    stage(con, "/sandbox/ward/main.py", (WARD % version).encode())
    stage(con, "/opt/nxapps/ward.py.nsmf", manifests["ward" if version == 1 else f"ward v{version}"])


def _ehr(port):
    return f"medical send add hl7 ehr-main 10.0.2.2:{port} ca={'a1' * 32} authority=HOSP {ADMIN}"


def _approvals(con, failed, manifests):
    _users(con, failed)
    allow = "app allow ward send " + MAIN
    refused = "refused - not approved (medical "
    _want(failed, "entry", con.run(_ehr(2575), SLOW), "medical send: ")
    con.run(f"medical remote add hl7 lab 10.0.2.2:2576 ca={'b2' * 32} {ADMIN}", SLOW)

    # Who may: an Admin, in person, with a sign-in.
    _app(con, failed, "empty list", "list", "medical app: 0 approval(s)")
    _app(con, failed, "no sign-in", f"allow ward send {MAIN}", "medical app: sign-in required")
    _app(con, failed, "clinician", f"allow ward send {MAIN} {NURSE}", "medical app: refused - role Clinician may not")
    for verb in (f"allow ward send {MAIN} {ADMIN}", "list"):
        out = con.run(f"fault as-agent medical app {verb}", SLOW)
        _want(failed, f"agent: {verb[:5]}", out, PERSON, absent=("approval(s)", "approved:"))
    out = con.run("medical app list | grep app", 60)
    _want(failed, "captured", out, PERSON, absent=("approval(s)",))

    # What: a signed app that has the right, a server that is there.
    none = "nothing was approved"
    for name, what, why in (
            ("unknown server", f"ward send server=nobody", "no such server for send (medical send list)"),
            ("a server of the other function", f"ward send {LAB}", "no such server for send (medical send list)"),
            ("the same for ask", f"ward ask {MAIN}", "no such server for ask (medical remote list)"),
            ("no manifest", f"plain send {MAIN}", "no signed app of that name"),
            ("no such right", f"signed send {MAIN}", "the app's manifest has no right results-send")):
        out = _app(con, failed, name, f"allow {what} {ADMIN}", f"medical app: {why}", absent=("approved:",))
        if none not in out:
            failed.append(f"{name}: {out[-300:]}")
    _app(con, failed, "still empty", "list", "medical app: 0 approval(s)")

    # Nobody has an approval yet; `ward` runs in its first version.
    _put(con, manifests, 1)
    _gate(con, failed, "no approval", "send", f"{refused}{allow})", version=1)
    out = con.run("fault inject med-app-gate send ehr-main", 60)
    _want(failed, "a person is no app", out, GATE + "refused - only a signed app may do this")
    out = con.run("fault as-agent fault inject med-app-gate send ehr-main", 60)
    _want(failed, "agent", out, f"{GATE}{refused}app allow agent send {MAIN})")
    con.run("fault inject med-app-probe send ehr-main", 30)
    _want(failed, "plain app", con.run("app run plain", 120), GATE + "refused - only a signed app may do this")

    # Approved for one right, one server and one version.
    _app(con, failed, "allow v1", f"allow ward send {MAIN} {ADMIN}", "medical app: ward, send", "digest ",
         "server hl7 ehr-main 10.0.2.2:2575", f"medical app: approved: ward send {MAIN}")
    _gate(con, failed, "switched off", "send", "refused - switched off (medical send on)", version=1)
    _want(failed, "on", con.run(f"medical send on {ADMIN}", SLOW), "medical send: on")
    _gate(con, failed, "approved", "send", "pass user=0x80000031", version=1)
    _gate(con, failed, "the other right", "send-unattended", refused + "app allow ward send-unattended", version=1)
    _gate(con, failed, "the other function", "ask", "refused - not approved", version=1, server="lab")
    _app(con, failed, "allow ask", f"allow ward ask {LAB} {ADMIN}", "server hl7 lab 10.0.2.2:2576",
         f"medical app: approved: ward ask {LAB}")
    _gate(con, failed, "ask, switched off", "ask", "refused - switched off (medical remote on)", version=1, server="lab")
    _want(failed, "remote on", con.run(f"medical remote on {ADMIN}", SLOW), "medical remote: on")
    _gate(con, failed, "ask approved", "ask", "pass user=0x80000031", version=1, server="lab")
    _put(con, manifests, 2)
    _gate(con, failed, "a new version", "send", f"refused - approved for another version of the app (medical {allow})")
    _app(con, failed, "allow v2", f"allow ward send {MAIN} {ADMIN}", "medical app: approved: ward send")
    _gate(con, failed, "v2 approved", "send", "pass user=0x80000031")
    _app(con, failed, "list", "list", "medical app: 1 approval(s)", f"ward send {MAIN} digest=")

    # Without a clinician: only after the warning and a typed `yes`.
    un = f"allow ward send-unattended {MAIN} {ADMIN}"
    warned = ("medical app: Results go to ehr-main without anybody checking the patient or the values.",
              "medical app: The device cannot know who wears the sensor", "medical app: Type yes to approve this.")
    for answer in ("no", "YES", "yes please", "medical app list"):
        _app(con, failed, "warning", un, *warned, absent=("approved:", "The agent sends"))
        _want(failed, f"answer {answer}", con.run(answer, 60), "medical app: Cancelled; nothing was approved.",
              absent=("approval(s)",))
    _gate(con, failed, "no yes", "send-unattended", "refused - not approved")
    # The entry goes while the question is open: `yes` is for what was read.
    _app(con, failed, "warning", un, *warned)
    out = con.run("fault as-agent fault inject med-send-drop ehr-main", 60)
    _want(failed, "entry dropped", out, "fault: med-send-drop done")
    _want(failed, "yes to an entry that is gone", con.run("yes", 60),
          "medical app: the app or the server entry changed meanwhile; nothing was approved", absent=("approved: ",))
    con.run(_ehr(2575), SLOW)
    _gate(con, failed, "nothing approved", "send-unattended", "refused - not approved")
    _app(con, failed, "warning", un, *warned)
    out = con.run("fault as-agent yes", 60)
    _want(failed, "the agent's yes", out, absent=("approved:",))
    _want(failed, "yes", con.run("yes", 60), f"medical app: approved: ward send-unattended {MAIN}")
    _gate(con, failed, "unattended", "send-unattended", "pass user=0x80000031")
    # Started by the agent: also the agent's own approval.
    by = "fault as-agent app run ward"
    _gate(con, failed, "agent starts it, a person releases", "send", "pass user=0x80000031", by=by)
    _gate(con, failed, "agent starts it", "send-unattended",
          "refused - the agent started this app and may not send unattended itself", by=by)
    _app(con, failed, "agent, warning", f"allow agent send-unattended {MAIN} {ADMIN}", "the agent of this device",
         *warned, "medical app: The agent sends them.")
    _want(failed, "agent, yes", con.run("yes", 60), "medical app: approved: agent send-unattended")
    _gate(con, failed, "both approved", "send-unattended", "pass user=0x80000031", by=by)
    out = con.run("fault as-agent fault inject med-app-gate send-unattended ehr-main", 60)
    _want(failed, "agent itself", out, GATE + "pass user=0x80000000")

    # Another entry under the same name, and the approved one again.
    con.run(f"medical send remove ehr-main {ADMIN}", SLOW)
    gone = "refused - the server entry is gone or was changed after the approval"
    _gate(con, failed, "entry gone", "send", gone)
    con.run(_ehr(2599), SLOW)
    _gate(con, failed, "entry changed", "send", gone)
    _app(con, failed, "list: changed", "list", "medical app: 3 approval(s)")
    if "NOT VALID: the server entry" not in con.run("medical app list", 60):
        failed.append("list does not say that the server entry changed")
    con.run(f"medical send remove ehr-main {ADMIN}", SLOW)
    con.run(_ehr(2575), SLOW)
    _gate(con, failed, "entry as approved", "send", "pass user=0x80000031")

    # Taken back: the next call is refused.
    _app(con, failed, "clinician removes", f"remove agent {NURSE}", "medical app: refused - role Clinician may not")
    _app(con, failed, "a mistyped right", f"remove ward sned {ADMIN}", "medical app: usage")
    # A removal that does not reach the file counts at once and can be tried
    # again; the file itself is read, since later removals write it too.
    in_file = "python -c print('FILE', open('/etc/agentic/medical/apps.conf').read().count('allow agent'))"
    behind = "medical app: the saved file is behind"
    con.run("fault inject med-app-save-fail", 30)
    for name in ("not saved", "not saved again"):
        _app(con, failed, name, f"remove agent {ADMIN}", "medical app: removed, but could not save", absent=("no such",))
    _gate(con, failed, "removed though not saved", "send-unattended", "refused - the agent started this app", by=by)
    _app(con, failed, "list: behind", "list", behind)
    _want(failed, "file behind", con.run(in_file, 60), "FILE 1")
    con.run("fault inject med-app-save-ok", 30)
    _app(con, failed, "saved now", f"remove agent {ADMIN}", "medical app: nothing more to remove; the earlier removal")
    _want(failed, "file written", con.run(in_file, 60), "FILE 0")
    _app(con, failed, "list: saved", "list", "medical app: 2 approval(s)", absent=("behind",))
    _app(con, failed, "remove again", f"remove agent {ADMIN}", "medical app: no such approval")
    _gate(con, failed, "after remove", "send-unattended", "refused - the agent started this app", by=by)
    _app(con, failed, "remove one right", f"remove ward send-unattended {ADMIN}", "medical app: 1 approval(s) of ward")
    _gate(con, failed, "one right removed", "send-unattended", "refused - not approved")
    _app(con, failed, "nothing to reset", f"reset {ADMIN}", "medical app: the saved approvals can be read")
    _want(failed, "file closed", con.run("write /etc/agentic/medical/apps.conf nxapps 1", 30), absent=("wrote",))
    _app(con, failed, "one left", "list", "medical app: 1 approval(s)")
    out = con.run("python -c b=open('/var/log/audit.chain','rb').read(); print('CHAIN', [b.count(w) for w in "
                  "(b'medical/app-approvals', b'app/refused-approval', b'app/refused-origin', b'ehr-main')])", 240)
    m = re.search(r"^CHAIN \[(\d+), (\d+), (\d+), (\d+)\]", out, re.M)
    rows = [int(x) for x in m.groups()] if m else [0] * 4
    if rows[0] < 15 or rows[1] < 5 or rows[2] < 3 or rows[3]:
        failed.append(f"audit rows {rows}: {out[-300:]}")
    # An old signed version comes back before the restart.
    _put(con, manifests, 1)


def _approvals_kept(con, failed, manifests):
    _app(con, failed, "boot 3 list", "list", "medical app: 1 approval(s)", f"ward send {MAIN} digest=")
    _gate(con, failed, "an old version put back", "send", "refused - approved for another version", version=1)
    _put(con, manifests, 2)
    _gate(con, failed, "boot 3, approved version", "send", "pass user=0x80000031")
    _put(con, manifests, 3)
    _gate(con, failed, "boot 3, an update", "send", "refused - approved for another version", version=3)
    _app(con, failed, "boot 3, allow", f"allow ward send {MAIN} {ADMIN}", "medical app: approved: ward send")
    _gate(con, failed, "boot 3, update approved", "send", "pass user=0x80000031", version=3)


def _damaged_volume(state):
    """Only the kernel writes the list, so the damage comes from outside."""
    image = os.path.join(state, "app-identity-damaged.img")
    with tempfile.TemporaryDirectory(prefix="app-identity-") as td:
        os.makedirs(os.path.join(td, "etc/agentic/medical"))
        with open(os.path.join(td, "etc/agentic/medical/apps.conf"), "w") as fh:
            fh.write(f"nxapps 1\nallow agent send ehr-main {'00' * 32} {'a1' * 32}\nen")
        with open(os.path.join(td, "etc/agentic/medical/limits.db"), "w") as fh:
            fh.write("nxlimits 1\nat -\ncalls agent send 1\nen")
        if os.path.exists(image):
            os.remove(image)
        subprocess.run([sys.executable, os.path.join(REPO, "tools/stage_nexusai_fs_image.py"), "--image", image,
                        "--image-size", "64M", "--source-dir", td, "--guest-dir", "/", "--fs-encryption", "true",
                        "--fs-key-persistence-strategy", "provisioned-hmac", "--fs-key-seed",
                        os.path.join(state, "fs_key_seed.bin")], check=True, cwd=REPO)
    return image


def _used_up(con, failed, name):
    _want(failed, name, con.run("medical ask Last potassium of patient=p1?", SLOW),
          "agent: too often: at most 60 per hour", absent=("reading the records",))


def _approvals_damaged(con, failed):
    _users(con, failed)
    unread = "medical app: the saved approvals could not be read, so no app is approved"
    con.run(_ehr(2575), SLOW)
    con.run(f"medical send on {ADMIN}", SLOW)
    _app(con, failed, "damaged list", "list", unread)
    ask = "fault as-agent fault inject med-app-gate send ehr-main"
    _want(failed, "damaged gate", con.run(ask, 60), GATE + "refused - the approvals could not be read")
    _app(con, failed, "damaged allow", f"allow agent send {MAIN} {ADMIN}", unread, absent=("approved:",))
    _app(con, failed, "damaged remove", f"remove agent {ADMIN}", unread)
    _app(con, failed, "clinician resets", f"reset {NURSE}", "medical app: refused - role Clinician may not")
    _app(con, failed, "still damaged", "list", unread)
    _app(con, failed, "reset", f"reset {ADMIN}", "medical app: no app is approved; approve them again")
    _app(con, failed, "after reset", "list", "medical app: 0 approval(s)")
    _app(con, failed, "allow after reset", f"allow agent send {MAIN} {ADMIN}", f"medical app: approved: agent send {MAIN}")
    _want(failed, "gate after reset", con.run(ask, 60), GATE + "pass user=0x80000000")
    # The counts were cut short too, so a call that counts is refused, also for
    # an approval given since.  The server is never reached.
    con.run(f"medical remote add fhir ehr https://10.0.2.2:9/fhir/r4 client=lab ca={'a1' * 32} {ADMIN}", SLOW)
    con.run(f"medical remote key {ADMIN}", SLOW)
    con.run(f"medical remote on {ADMIN}", SLOW)
    _app(con, failed, "allow a question", f"allow agent ask server=ehr {ADMIN}", "medical app: approved: agent ask")
    _used_up(con, failed, "damaged counts, a call")
    # One note (in the log only, console notices
    # are off) and one audit row.
    con.run("audit verify", SLOW)  # writes the queue out
    rows = ("python -c print('ROWS', *[open('/var/log/' + f, 'rb').read().count(w) for f, w in "
            "(('console.log', b'saved hourly ' + b'counts unreadable'), ('audit.chain', b'app/' + b'limits-unreadable'))])")
    _want(failed, "damaged counts", con.run(rows, 60), "ROWS 1 1")
