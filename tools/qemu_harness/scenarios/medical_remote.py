"""test-medical-remote: reading from a hospital's FHIR and HL7 servers (2026-12-23).

Two servers on the host, synthetic data only, written against the public
specifications and sharing no code with the kernel:
* a FHIR R4 server behind SMART Backend Services - it verifies the ES384
  proof with the key set the device printed (client id, audience, times, one
  use) before it hands out a token.  ECDSA certificate under its own CA, the
  device holds only the CA's fingerprint.
* an HL7 v2 patient query (PDQ) server over MLLP - TLS 1.3 with X25519 only
  (no post-quantum exchange), an RSA certificate the device pins, and the
  device's own certificate required.

Proves: off and empty at boot; no change without an Admin, nothing for the
agent, a clinician reads but changes nothing; read, search, next page, one
page over a ended token; an answer about another patient, a wrong pin and a
server that signs in elsewhere are refused and nothing is shown; a signed app
reads through the same door once an Admin gave it the right `search` for the
server (2026-12-24), and nobody else does: not the prompt, an unsigned app, one
with only the right `ask`, one started by the agent, or the same app after the
approval is gone or the hour's calls are used up; the hospital's servers see only GET, the sign-in and
one query type; values are not in the console log; boot 2 still holds servers
and keys.  On a volume whose settings and key files are damaged nothing is
read or written over, across a restart, until an Admin resets them.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import threading

from cryptography.hazmat.primitives.asymmetric import ec, rsa

from harness import QemuConsole, qemu_virt_argv
from hospital import CLIENT, HOST, Hospital, fhir_server, fingerprint, make_cert, patient_resource, pdq_server, save_pem

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
NO_CONF, NO_KEYS = "the saved settings could not be read", "the saved keys could not be read"
UNSAVED = "the keys are NOT saved"


# What /sandbox/<name>/mode.txt names, one after the other.  Nothing of a record
# is printed: the console has a log.
APP = '''
import fhir, hl7

BORN = {'family': 'TESTPERSON', 'birthdate': '1980-01-01'}

def told(tag, call):
    try:
        call()
        print('PY', tag, 'GIVEN')
    except Exception as e:
        print('PY', tag, type(e).__name__, *e.args)

def lists():
    # Nothing here may reach a server.
    told('name', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'TESTPERSON'}))
    told('range', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'T', 'birthdate': 'ge1900-01-01'}))
    told('system', lambda: fhir.remote_search('ehr', 'Patient', {'identifier': 'urn:test|', 'birthdate': '1980-01-01'}))
    told('guess', lambda: fhir.remote_search('ehr', 'Observation', {'patient': 'p1'}))

def pdqlist():
    told('pdqname', lambda: hl7.remote_patients('mpi', family='TESTPERSON'))

def stray():
    # A record by its own id, of a patient the app did not look up.
    told('stray', lambda: fhir.remote_read('ehr', 'Observation', 'o1'))
    fhir.remote_read('ehr', 'Patient', 'p1')
    print('PY known', fhir.remote_read('ehr', 'Observation', 'o1')['id'] == 'o1')

def twins():
    told('twins', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'TWIN', 'birthdate': '1990-02-02', '_count': '50'}))
    print('PY twins next', fhir.remote_next('ehr'))
    told('twin', lambda: fhir.remote_search('ehr', 'Observation', {'patient': 't1'}))

def many():
    # p1 and `mixed` are counted already, from earlier runs of the app.
    fhir.remote_read('ehr', 'Patient', 'p1')
    told('third', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'THIRD', 'birthdate': '1990-03-03'}))

def other():
    # The server finds THIRD.  The app hears that somebody was found, so it counts.
    told('other', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'THI', 'birthdate': '1990-03-03'}))
    told('fourth', lambda: fhir.remote_search('ehr', 'Patient', {'family': 'FOURTH', 'birthdate': '1990-04-04'}))

def pdqother():
    told('pdqother', lambda: hl7.remote_patients('mpi', family='TESTPERSONS', birth='19800101'))

def flow():
    print('PY one', len(fhir.remote_search('ehr', 'Patient', BORN)['entry']), fhir.remote_next('ehr'))
    b = fhir.remote_search('ehr', 'Observation', {'patient': 'p1'})
    print('PY obs', len(b['entry']), b['entry'][0]['resource']['valueQuantity']['value'] == '4.10')
    print('PY next', len(fhir.remote_next('ehr')['entry']))
    print('PY end', fhir.remote_next('ehr'))
    print('PY read', fhir.remote_read('ehr', 'Patient', 'p1')['id'] == 'p1')

def pdq():
    p, more = hl7.remote_patients('mpi', family='TESTPERSON', birth='19800101')
    print('PY hl7', len(p), p[0]['family'] == 'TESTPERSON', more)

def lost():
    # A search that failed takes the next page of the one before with it.
    fhir.remote_read('ehr', 'Patient', 'p1')
    fhir.remote_search('ehr', 'Patient', {'family': 'MIXED', 'birthdate': '1990-01-01'})
    print('PY first', len(fhir.remote_search('ehr', 'Observation', {'patient': 'p1'})['entry']))
    try:
        fhir.remote_search('ehr', 'Observation', {'patient': 'mixed'})
    except ValueError as e:
        print('PY mixed', e)
    print('PY after', fhir.remote_next('ehr'))

def often():
    n = 0
    while n < 70:
        try:
            fhir.remote_next('ehr')
        except OSError as e:
            print('PY often', 0 < n < 60, *e.args)
            return
        n += 1
    print('PY often never')

JOBS = {
    'search': lambda: fhir.remote_search('ehr', 'Patient', {'family': 'TESTPERSON'}),
    'read': lambda: fhir.remote_read('ehr', 'Patient', 'p1'),
    'next': lambda: fhir.remote_next('ehr'),
    'mpi': lambda: hl7.remote_patients('mpi', family='TESTPERSON'),
    'lists': lists, 'pdqlist': pdqlist, 'stray': stray, 'twins': twins, 'many': many,
    'flow': flow, 'pdq': pdq, 'other': other, 'pdqother': pdqother, 'lost': lost, 'often': often,
}
with open('/sandbox/%s/mode.txt') as f:
    jobs = f.read().split()
for job in jobs:
    try:
        JOBS[job]()
        print('PY ran', job)
    except Exception as e:
        print('PY refused', job, type(e).__name__, *e.args)
print('PY done')
'''
EVERY = "search read next mpi"
NO_ROOM = "not enough free memory on this device"
# Name, script id, capabilities; without an id there is no manifest.
APPS = (("seeker", 49, "audit-write,fs-read,records-ask,records-search"),
        ("asker", 50, "audit-write,fs-read,records-ask"), ("plain", None, ""))
SIGNED = "only a signed app with the right search, approved by an Admin, may do this"


def _try(call):
    return "exec(%r)" % f"import fhir\ntry:\n {call}\n print('PY ran')\nexcept Exception as e:\n print('PY refused', repr(e))"


def _stage(image, root):
    subprocess.run([sys.executable, os.path.join(REPO, "tools/stage_nexusai_fs_image.py"),
                    "--image", image, "--image-size", "64M", "--source-dir", root,
                    "--guest-dir", "/", "--fs-encryption", "true",
                    "--fs-key-persistence-strategy", "provisioned-hmac",
                    "--fs-key-seed", os.path.join(REPO, ".state/fs_key_seed.bin")], check=True, cwd=REPO)


def _apps(tmp):
    """A volume with a throwaway trust anchor and the apps: the anchor must be
    there before the first boot."""
    p = lambda n: os.path.join(tmp, n)

    def tool(name, *args):
        r = subprocess.run([sys.executable, os.path.join(REPO, "tools", name), *args], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr

    def put(path, data):
        path = os.path.join(p("volume"), path)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as fh:
            fh.write(data)

    def got(path):
        with open(path, "rb") as fh:
            return fh.read()

    tool("sign_sandbox_manifest.py", "keygen", "--priv-out", p("a.priv"), "--pub-out", p("a.pub"))
    tool("sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", p("pq.pem"))
    put("nexusai-ops/keys/sandbox.pub.raw", got(p("a.pub")))
    put("nexusai-ops/keys/sandbox_mldsa65.pub", got(p("pq.pub")))
    for name, script_id, caps in APPS:
        put(f"sandbox/{name}/main.py", (APP % name).encode())
        put(f"sandbox/{name}/mode.txt", EVERY.encode())
        if script_id is None:
            continue
        os.makedirs(p(name))
        with open(os.path.join(p(name), "main.py"), "w") as fh:
            fh.write(APP % name)
        tool("py_app.py", "sign", p(name), "--key", p("a.priv"), "--pq-key", p("pq.pem"), "--script-id",
             str(script_id), "--version", "1", "--caps", caps, "--out", p(name + ".nsmf"))
        put(f"opt/nxapps/{name}.py.nsmf", got(p(name + ".nsmf")))
    return p("volume")


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="medical-remote-")
    p = lambda n: os.path.join(tmp, n)
    ca_key, leaf_key = ec.generate_private_key(ec.SECP256R1()), ec.generate_private_key(ec.SECP256R1())
    ca = make_cert("Test Hospital CA", ca_key, ca=True)
    leaf = make_cert("ehr", leaf_key, ca, ca_key)
    save_pem(p("fhir.pem"), leaf_key, leaf, ca)
    rsa_key = rsa.generate_private_key(65537, 2048)
    rsa_cert = make_cert("mpi", rsa_key)
    save_pem(p("pdq.pem"), rsa_key, rsa_cert)

    h, stop = Hospital(), threading.Event()
    h.namesakes = [patient_resource("urn:test", n, rid=n, family=f, birth=b) for n, f, b in (
        ("mixed", "MIXED", "1990-01-01"), ("t1", "TWIN", "1990-02-02"), ("t2", "TWIN", "1990-02-02"),
        ("third", "THIRD", "1990-03-03"), ("fourth", "FOURTH", "1990-04-04"))]
    web = fhir_server(h, p("fhir.pem"))
    pdq_port = pdq_server(h, p("pdq.pem"), p("device.pem"), stop)

    disk = os.path.join(REPO, ".state", "medical-remote-test.img")
    _stage(disk, _apps(tmp))

    def machine(image):
        return qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={image},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
        ])

    argv = machine(disk)
    out = {}

    def boot(con):
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)

    ehr = f"medical remote add fhir ehr https://{HOST}:{h.port}/fhir/r4 client={CLIENT} ca={fingerprint(ca)}"
    try:
        with QemuConsole(argv, log) as con:
            boot(con)

            def r(name, line, timeout=SLOW):
                out[name] = con.run(line, timeout)
                # Writes the queued console lines: the queue holds 64, and a line
                # that fell out of it would not be looked at in the logs below.
                con.run("log show console 1", 30)
                return out[name]

            r("clock", "date")
            con.run(f"user add lab admin {PW}", SLOW)
            r("admin", f"user confirm lab {PW} 000000")
            con.run(f"user add nurse clinician {PW} {BY}", SLOW)
            r("nurse", f"user confirm nurse {PW} 000000")
            r("status0", "medical remote", 60)
            r("nosign", "medical remote on", 60)
            r("agent", f"fault as-agent medical remote on {BY}")
            r("add", f"{ehr} {BY}")
            r("addnurse", f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {NURSE}")
            r("addhl7", f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={fingerprint(rsa_cert)} {BY}")
            r("addbad", f"medical remote add hl7 wrong {HOST}:{pdq_port} leaf={'ab' * 32} {BY}")
            key = r("key", f"medical remote key {BY}")
            h.jwks = json.loads(re.search(r'\{"keys".*\}', key).group(0))
            pem = re.search(r"-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----", key, re.S).group(0)
            open(p("device.pem"), "w").write(re.sub(r"\r", "", pem) + "\n")
            r("off", f"medical remote test ehr {NURSE}")
            before = len(h.seen)

            def app(name, who, jobs, prefix=""):
                con.run(f"write /sandbox/{who}/mode.txt {jobs}", 30)
                r(name, f"{prefix}app run {who}")

            def may(name, who, server, patients=""):
                con.run(f"medical app allow {who} search server={server} {patients}{BY}", SLOW, expect=r"Type yes to approve this")
                r(name, "yes")

            # Nobody may yet: neither the switch nor a server is reached.
            r("pyprompt", "python -c " + _try("fhir.remote_read('ehr','Patient','p1')"), 120)
            r("pyplain", "app run plain")
            r("pyrun", "python run /sandbox/plain/main.py")
            r("pyasker", "app run asker")
            r("allowask", f"medical app allow seeker ask server=ehr {BY}")
            r("pyseeker", "app run seeker")
            r("allowagent", f"medical app allow agent search server=ehr {BY}")
            r("allownurse", f"medical app allow seeker search server=ehr {NURSE}")
            con.run(f"medical app allow seeker search server=ehr {BY}", SLOW, expect=r"Type yes to approve this")
            r("allowno", "no")
            r("unallowed", "medical app list", 60)
            may("allow", "seeker", "ehr")
            app("pyoff", "seeker", "search")
            r("on", f"medical remote on {BY}")
            r("test", f"medical remote test ehr {NURSE}")
            r("search", f"medical remote read ehr Patient family=TESTPERSON {NURSE}")
            r("read", f"medical remote read ehr Patient/p1 {NURSE}")
            h.token = "ended"
            r("obs", f"medical remote read ehr Observation patient=p1 {NURSE}")
            r("next", f"medical remote next ehr {NURSE}")
            r("again", f"medical remote read ehr Observation patient=p1 {NURSE}")
            r("failed", f"medical remote read ehr Observation patient=mixed {NURSE}")
            r("afterfail", f"medical remote next ehr {NURSE}")
            r("forgot", "medical remote read ehr Patient family=FORGOTSIGNIN", 60)
            r("history", "history", 60)
            r("nomore", f"medical remote next ehr {NURSE}")
            r("broad", f"medical remote read ehr Observation code=8867-4 {NURSE}")
            r("mixed", f"medical remote read ehr Observation patient=mixed {NURSE}")
            r("afar", f"medical remote read ehr Observation patient=afar {NURSE}")
            r("here", f"medical remote read ehr Observation patient=here {NURSE}")
            r("missing", f"medical remote read ehr Patient/nobody {NURSE}")
            r("pdq", f"medical remote patient mpi family=TESTPERSON {NURSE}")
            # A full heap, as on a board with a model resident.  A look-up's answer
            # may be 1 MiB, so it needs a free block of 4 MiB (`https_room`).
            r("full", "fault inject heap-hold 8192", 60)
            r("fullpct", "mem warn", 60)
            r("fullread", f"medical remote read ehr Patient/p1 {NURSE}")
            r("fullobs", f"medical remote read ehr Observation patient=p1 {NURSE}")
            r("fullpdq", f"medical remote patient mpi family=TESTPERSON {NURSE}")
            r("tight", "fault inject heap-hold 2048", 60)
            asked = len(h.seen)
            r("tightread", f"medical remote read ehr Patient/p1 {NURSE}")
            out["tight_requests"] = len(h.seen) - asked
            r("release", "fault inject heap-release", 60)
            r("freeread", f"medical remote read ehr Patient/p1 {NURSE}")
            r("pdqnone", f"medical remote test mpi {NURSE}")
            asked = len(h.queries)
            r("pdqwrong", f"medical remote patient wrong family=TESTPERSON {NURSE}")
            out["wrong_queries"] = len(h.queries) - asked
            asked = len(h.seen) + len(h.queries)
            app("pyserver", "seeker", "mpi")
            app("pyagent", "seeker", EVERY, prefix="fault as-agent ")
            r("pyagentprompt", "fault as-agent python -c " + _try("fhir.remote_read('ehr','Patient','p1')"), 120)
            app("pyplain2", "plain", EVERY)
            app("pyasker2", "asker", EVERY)
            out["refused_requests"] = len(h.seen) + len(h.queries) - asked
            asked = len(h.seen) + len(h.queries)
            app("pylists", "seeker", "lists")
            out["list_requests"] = len(h.seen) + len(h.queries) - asked
            app("pystray", "seeker", "stray")
            app("pytwins", "seeker", "twins")
            app("py", "seeker", "flow")
            app("pylost", "seeker", "lost")
            r("pyfull", "fault inject heap-hold 8192", 60)
            app("pyfullread", "seeker", "read")
            r("pytight", "fault inject heap-hold 2048", 60)
            asked = len(h.seen)
            app("pytightread", "seeker", "read")
            out["pytight_requests"] = len(h.seen) - asked
            r("pyrelease", "fault inject heap-release", 60)
            app("pyfreeread", "seeker", "read")
            app("pynew", "seeker", "next")  # another run: the search ended with the app
            may("allowmpi", "seeker", "mpi")
            asked = len(h.queries)
            app("pypdqlist", "seeker", "pdqlist")
            out["list_queries"] = len(h.queries) - asked
            # The Admin's number: p1, `mixed` and the HL7 patient are three, and the
            # last one only by a look-up refused for another family name.
            app("pypdqother", "seeker", "pdqother")
            for n, bad in enumerate(("patients=0", "patients=61", "patients=x")):
                r(f"patbad{n}", f"medical app allow seeker search server=ehr {bad} {BY}")
            r("patask", f"medical app allow seeker ask server=ehr patients=5 {BY}")
            may("allow3", "seeker", "ehr", "patients=3 ")
            app("pythird", "seeker", "many")
            r("list3", "medical app list", 60)
            may("allow4", "seeker", "ehr", "patients=4 ")
            app("pyother", "seeker", "other")
            app("pyfourth", "seeker", "many")
            app("pypdq", "seeker", "pdq")
            app("pyoften", "seeker", "often")
            r("pyremove", f"medical app remove seeker search server=ehr {BY}")
            asked = len(h.seen)
            app("pyremoved", "seeker", "search read next")
            out["removed_requests"] = len(h.seen) - asked
            h.elsewhere = True
            r("elsewhere", f"medical remote test ehr {NURSE}")
            h.elsewhere = False
            r("cat", "cat /etc/agentic/medical/remote_key.bin", 60)
            r("write", "write /etc/agentic/medical/remote.conf x", 60)
            for f in ("console", "event"):  # writes the queued lines first
                r(f"show-{f}", f"log show {f} 400", 120)
            r("rows_all", "log io 60", 120)
            # Words split so that the typed line is no hit of its own.
            # A log that was full goes on in a new file; the old one is `<name>.log.1`.
            r("logs", "python -c import os; L=os.listdir('/var/log'); "
              "n=lambda f,w: sum(open('/var/log/'+x).read().count(w) for x in L if x.startswith(f+'.log')); print(L); print('LOGS', n('console','server '+'added'), n('audit','medi'+'cal'), "
              "[n(f,w) for f in ('console','audit','interaction') for w in ('ZEBRA'+'NAME','4.10 '+'mmol','MRN'+'-77')])", 120)
        with QemuConsole(argv, log + ".boot2") as con:
            boot(con)
            out["status2"] = con.run("medical remote list", 60)
            # Another program under the same name; the approval for `mpi` is there.
            con.run("append /sandbox/seeker/main.py #", 30)
            out["changed"] = con.run("app run seeker", SLOW)
            out["read2"] = con.run(f"medical remote read ehr Patient/p1 {NURSE}", SLOW)
            out["remove"] = con.run(f"medical remote remove ehr {BY}", SLOW)
            out["gone"] = con.run(f"medical remote read ehr Patient/p1 {NURSE}", SLOW)

        # Only the kernel writes the two files, so the damage comes in from
        # outside: a staged volume with what the kernel leaves for lost settings
        # (`med_remote::LOST`) and a cut key file.
        conf = os.path.join(p("staging"), "etc/agentic/medical")
        os.makedirs(conf)
        with open(os.path.join(conf, "remote.conf"), "w") as fh:
            fh.write("lost\n")
        with open(os.path.join(conf, "remote_key.bin"), "wb") as fh:
            fh.write(b"NXRMKEY1" + b"\x01" * 40)
        _stage(p("damaged.img"), p("staging"))
        with QemuConsole(machine(p("damaged.img")), log + ".damaged") as con:
            boot(con)
            for name, line in [
                ("d_clock", "date"),
                ("d_u1", f"user add lab admin {PW}"), ("d_u2", f"user confirm lab {PW} 000000"),
                ("d_u3", f"user add nurse clinician {PW} {BY}"), ("d_u4", f"user confirm nurse {PW} 000000"),
                ("d_status", "medical remote status"),
                ("d_test", f"medical remote test ehr {NURSE}"),
                ("d_read", f"medical remote read ehr Patient/p1 {NURSE}"),
                ("d_on", f"medical remote on {BY}"), ("d_off", f"medical remote off {BY}"),
                ("d_add", f"{ehr} {BY}"), ("d_remove", f"medical remote remove ehr {BY}"),
                ("d_key", f"medical remote key {BY}"),
            ]:
                out[name] = con.run(line, SLOW)
        # The same volume again: the refused changes wrote nothing.
        with QemuConsole(machine(p("damaged.img")), log + ".damaged2") as con:
            boot(con)
            for name, line in [
                ("d2_status", "medical remote status"),
                ("d2_nurse", f"medical remote reset {NURSE}"), ("d2_agent", f"fault as-agent medical remote reset {BY}"),
                ("d2_still", "medical remote status"),
                ("d2_reset", f"medical remote reset {BY}"), ("d2_after", "medical remote status"),
                ("d2_twice", f"medical remote reset {BY}"),
                ("d2_add", f"{ehr} {BY}"), ("d2_on", f"medical remote on {BY}"),
                ("d2_test", f"medical remote test ehr {NURSE}"),
                ("d2_fault", "fault inject med-key-save-fail"),
                ("d2_lost", f"medical remote key renew {BY}"), ("d2_lost2", f"medical remote key {BY}"),
                ("d2_warned", "medical remote status"), ("d2_mended", "fault inject med-key-save-ok"),
                ("d2_renew", f"medical remote key {BY}"), ("d2_quiet", "medical remote status"),
            ]:
                out[name] = con.run(line, SLOW)
            con.run("log show event 1", 120)  # writes the queued rows first
            # The chain has every row; its text copy audit.log rotates.
            out["d2_rows"] = con.run("python -c b=open('/var/log/audit.chain','rb').read(); "
                                     "print('ROWS', b.count(b'medical/remote-'+b'reset'))", 120)
        with QemuConsole(machine(p("damaged.img")), log + ".damaged3") as con:
            boot(con)
            out["d3_status"] = con.run("medical remote status", 60)
            out["d3_key"] = con.run(f"medical remote key {BY}", SLOW)
    finally:
        stop.set()
        web.shutdown()

    wrong = []

    def has(name, want):
        if want not in out[name]:
            wrong.append(f"{name}: wanted {want!r}, got:\n{out[name][-700:]}")

    def hasnt(name, bad):
        if bad in out[name]:
            wrong.append(f"{name}: must not show {bad!r}:\n{out[name][-700:]}")

    for name, want in [
        ("admin", "user: lab active"), ("nurse", "user: nurse active"),
        ("status0", "off, 0 server(s), read-only, agent look-ups off"), ("nosign", "sign-in required"), ("agent", "refused"),
        ("add", "server added"), ("addnurse", "role Clinician may not"), ("addhl7", "server added"),
        ("addbad", "server added"), ("off", "switched off"), ("on", "medical remote: on"),
        ("test", "accepts the device's sign-in"),
        ("search", "family=TESTPERSON"), ("read", "given=ZEBRANAME"), ("obs", "4.10 mmol/L  lab range=3.6 to 5.2 mmol/L: within"),
        ("obs", "general adult range=3.5 to 5.0 mmol/L (ABIM 2026-01)"), ("obs", "American Board of Internal Medicine"),
        ("obs", "2 record(s); more"),
        ("next", "1 record(s)"), ("next", "5.0 mmol/L"), ("obs", "patient=Patient/p1"), ("again", "record(s); more"),
        ("failed", "another patient's record"), ("afterfail", "no further page"), ("forgot", "sign-in required"),
        ("nomore", "no further page"),
        ("broad", "narrow the search"), ("mixed", "another patient's record"), ("missing", "HTTP 404"),
        ("afar", "names a patient at another server address"), ("here", "1 record(s)"), ("here", "Potassium"),
        ("pdq", "id=MRN-77 authority=HOSP family=TESTPERSON given=ZEBRANAME birth=19800101 sex=F"),
        ("fullread", "given=ZEBRANAME"), ("fullobs", "4.10 mmol/L"), ("fullpdq", "given=ZEBRANAME"),
        ("tightread", NO_ROOM), ("release", "heap-release ok"), ("freeread", "given=ZEBRANAME"),
        ("pyfullread", "PY ran read"), ("pytightread", "PY refused read"), ("pytightread", NO_ROOM), ("pyfreeread", "PY ran read"),
        ("pdqnone", "answers patient queries"),
        ("pdqwrong", "server certificate refused (not the certificate entered)"),
        *((n, f"PY refused {job} OSError 1 {SIGNED}") for n in ("pyplain", "pyrun", "pyplain2")
          for job in EVERY.split()),
        *((n, f"PY refused {job} OSError 1 {why}") for n, why in [
            ("pyasker", "the app's manifest has no right records-search"),
            ("pyasker2", "the app's manifest has no right records-search"),
            ("pyagent", "not for the agent or an app it started")] for job in EVERY.split()),
        ("pyprompt", "PY refused"), ("pyprompt", SIGNED),
        ("pyagentprompt", "PY refused"), ("pyagentprompt", "not for the agent"),
        ("allowask", "approved: seeker ask"), ("allowagent", "the agent cannot have the right search"),
        ("allownurse", "role Clinician may not"), ("allowno", "Cancelled; nothing was approved"), ("unallowed", "seeker ask server=ehr"),
        *((n, f"PY refused {job} OSError 1 not approved (medical app allow seeker search server=ehr)")
          for n in ("pyseeker", "pyremoved") for job in ("search", "read", "next")),
        ("pyseeker", "not approved (medical app allow seeker search server=mpi)"),
        ("pyserver", "not approved (medical app allow seeker search server=mpi)"),
        ("allow", "approved: seeker search server=ehr patients=20"),
        *(("pylists", f"PY {t} ValueError an app looks up one patient") for t in ("name", "range", "system")),
        ("pylists", "PY guess ValueError find the patient first"),
        ("pypdqlist", "PY pdqname ValueError an app looks up one patient"),
        ("pystray", "PY stray ValueError find the patient first"), ("pystray", "PY known True"),
        ("pytwins", "PY twins ValueError more than one patient fits"), ("pytwins", "PY twins next None"),
        ("pytwins", "PY twin ValueError find the patient first"), ("py", "PY one 1 None"),
        *((f"patbad{n}", "patients=<n>: search only") for n in range(3)), ("patask", "patients=<n>"),
        ("allow3", "server=ehr patients=3"), ("list3", "seeker search server=ehr patients=3"),
        ("pythird", "PY third OSError 1 too many different patients within one hour"),
        ("pypdqother", "PY pdqother ValueError the patient found has another family name"),
        ("pyother", "PY other ValueError the patient found has another family name"),
        ("pyother", "PY fourth OSError 1 too many different patients within one hour"),
        ("allow4", "server=ehr patients=4"), ("pyfourth", "PY third GIVEN"), ("allowmpi", "approved: seeker search server=mpi"),
        ("pyoff", "PY refused search OSError 1 switched off (medical remote on)"),
        ("py", "PY obs 2 True"), ("py", "PY next 1"), ("py", "PY end None"), ("py", "PY read True"),
        ("pylost", "PY first 2"), ("pylost", "another patient's record"), ("pylost", "PY after None"),
        ("pynew", "PY ran next"), ("pypdq", "PY hl7 1 True False"),
        ("pyoften", "PY often True 1 too often: at most 60 per hour"),
        ("pyremove", "1 approval(s) of seeker removed"), ("elsewhere", "another machine"),
        ("status2", "on, 3 server(s)"), ("read2", "id=p1"), ("remove", "server removed"), ("gone", "no such server"),
        ("d_u2", "user: lab active"), ("d_u4", "user: nurse active"),
        ("d_status", "off, 0 server(s)"), ("d_status", NO_CONF), ("d_status", NO_KEYS),
        *((n, NO_CONF) for n in ("d_test", "d_read", "d_on", "d_off", "d_add", "d_remove")), ("d_key", NO_KEYS),
        ("d2_status", NO_CONF), ("d2_status", NO_KEYS), ("d2_nurse", "role Clinician may not"),
        ("d2_agent", "refused"), ("d2_still", NO_CONF),
        ("d2_reset", "settings are empty and reading is off"), ("d2_after", "off, 0 server(s)"), ("d2_after", NO_KEYS),
        ("d2_twice", "nothing was reset"), ("d2_add", "server added"), ("d2_on", "medical remote: on"),
        ("d2_test", NO_KEYS), ("d2_fault", "writes fail"), ("d2_mended", "writes work"),
        ("d2_lost", "new keys made"), ("d2_lost", UNSAVED), ("d2_lost2", UNSAVED), ("d2_warned", UNSAVED),
        ("d2_renew", "keys saved; the hospital must register these"), ("d3_status", "on, 1 server(s)"),
    ]:
        has(name, want)
    hasnt("d_key", "BEGIN CERTIFICATE")
    hasnt("d2_after", NO_CONF)
    hasnt("d3_status", "could not be read")
    for name in ("d2_lost", "d2_lost2"):
        hasnt(name, "must register")
    for name in ("d2_renew", "d2_quiet", "d3_status", "d3_key"):
        hasnt(name, UNSAVED)
    for name in ("d2_lost2", "d2_renew", "d3_key"):
        hasnt(name, "new keys made")
    for name in ("pyprompt", "pyplain", "pyrun", "pyasker", "pyseeker", "pyoff", "pyserver", "pyagent",
                 "pyagentprompt", "pyplain2", "pyasker2", "pyremoved", "changed"):
        hasnt(name, "PY ran")
    hasnt("changed", "PY refused")  # it never starts
    hasnt("unallowed", "seeker search")
    hasnt("mixed", "Potassium")
    hasnt("afar", "Potassium")
    hasnt("tightread", "ZEBRANAME")
    hasnt("history", "FORGOTSIGNIN")
    hasnt("afterfail", "Potassium")
    hasnt("cat", "NXRMKEY1")
    hasnt("write", "wrote")
    # The keys shown with the warning are the ones the later save kept.
    shown = {re.search(r'\{"keys".*\}', out[n]).group(0) if '{"keys"' in out[n] else n
             for n in ("d2_lost", "d2_lost2", "d2_renew", "d3_key")}
    if len(shown) != 1:
        wrong.append(f"the keys changed between the failed and the later save: {shown}")
    assert not wrong, "\n".join(wrong) + f"\nhost: {h.problems}"
    # The heap was what the steps say: past 80 % (where HTTPS asks for room), and
    # the largest free block on the right side of 4 MiB.
    assert int(re.search(r"mem: heap (\d+)%", out["fullpct"]).group(1)) >= 80, out["fullpct"]
    for name, roomy in (("full", True), ("tight", False), ("pyfull", True), ("pytight", False)):
        free = int(re.search(r"largest_free=(\d+)", out[name]).group(1))
        assert (free >= 4 << 20) == roomy, f"{name}: largest free block {free}"
    assert out["tight_requests"] == 0 and out["pytight_requests"] == 0, "a look-up without room reached the server"
    assert out["wrong_queries"] == 0, "a query went to a server whose certificate does not match"
    assert out["list_requests"] == 0 and out["list_queries"] == 0, "a search for a list reached a server"
    assert out["refused_requests"] == 0 and out["removed_requests"] == 0, "a refused app reached a server"
    assert before == 0, f"traffic while switched off: {h.seen[:before]}"
    assert not [x for x in h.problems if not x.startswith("pdq")], h.problems
    # Read-only, from the hospital's side.
    assert {(m, q) for m, q, _ in h.seen if m != "GET"} == {("POST", "/auth/token")}, h.seen
    assert all(s == "handling=strict" for m, q, s in h.seen if m == "GET" and "smart-config" not in q), h.seen
    assert {tuple(q[:4]) for q in h.queries} == {("MSH", "QPD", "RCP", "QBP^Q22^QBP_Q21")}, h.queries
    # Patient values stay out of the device's own logs (two controls first).
    logs = re.search(r"^LOGS (\d+) (\d+) \[([0, ]+)\]", out["logs"].replace("\r", ""), re.M)
    assert logs and int(logs[1]) >= 3 and int(logs[2]) > 0, out["logs"]
    for name in ("show-console", "show-event"):
        for v in ("ZEBRANAME", "4.10 mmol", "MRN-77", "FORGOTSIGNIN"):
            hasnt(name, v)
    assert not wrong, "\n".join(wrong)
    rows = re.search(r"^ROWS (\d+)", out["d2_rows"].replace("\r", ""), re.M)
    assert rows and int(rows[1]) >= 2, f"no audit rows for the reset and the refused one: {out['d2_rows']}"
    assert "remote-read" in out["rows_all"], f"no row in the interaction log:\n{out['rows_all'][-900:]}"
    print(f"medical_remote: ok ({len(h.seen)} FHIR requests, {h.sign_ins} sign-ins, {len(h.queries)} queries)")
