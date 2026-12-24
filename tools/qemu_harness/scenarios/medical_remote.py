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
server that signs in elsewhere are refused and nothing is shown; Python reads
through the same door; the hospital's servers see only GET, the sign-in and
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
from hospital import CLIENT, HOST, Hospital, fhir_server, fingerprint, make_cert, pdq_server, save_pem

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
NO_CONF, NO_KEYS = "the saved settings could not be read", "the saved keys could not be read"
UNSAVED = "the keys are NOT saved"


PY = ("import fhir, hl7; b=fhir.remote_search('ehr','Observation',{'patient':'p1'}); "
      "print('PY obs', len(b['entry']), b['entry'][0]['resource']['valueQuantity']['value']); n=fhir.remote_next('ehr'); print('PY next', len(n['entry'])); "
      "print('PY end', fhir.remote_next('ehr')); print('PY read', fhir.remote_read('ehr','Patient','p1')['gender']); "
      "p,m=hl7.remote_patients('mpi', family='TESTPERSON'); print('PY hl7', len(p), p[0]['sex'], m)")


def _try(call):
    return "exec(%r)" % f"import fhir\ntry:\n {call}\n print('PY ran')\nexcept Exception as e:\n print('PY refused', repr(e))"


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
    web = fhir_server(h, p("fhir.pem"))
    pdq_port = pdq_server(h, p("pdq.pem"), p("device.pem"), stop)

    disk = os.path.join(REPO, ".state", "medical-remote-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)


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
            r("pyoff", "python -c " + _try("fhir.remote_read('ehr','Patient','p1')"), 120)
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
            r("missing", f"medical remote read ehr Patient/nobody {NURSE}")
            r("pdq", f"medical remote patient mpi family=TESTPERSON {NURSE}")
            r("pdqnone", f"medical remote test mpi {NURSE}")
            asked = len(h.queries)
            r("pdqwrong", f"medical remote patient wrong family=TESTPERSON {NURSE}")
            out["wrong_queries"] = len(h.queries) - asked
            r("py", "python -c " + PY, 240)
            r("pyagent", "fault as-agent python -c " + _try("fhir.remote_read('ehr','Patient','p1')"), 120)
            h.elsewhere = True
            r("elsewhere", f"medical remote test ehr {NURSE}")
            h.elsewhere = False
            r("cat", "cat /etc/agentic/medical/remote_key.bin", 60)
            r("write", "write /etc/agentic/medical/remote.conf x", 60)
            for f in ("console", "event"):  # writes the queued lines first
                r(f"show-{f}", f"log show {f} 400", 120)
            r("rows_all", "log io 60", 120)
            # Words split so that the typed line is no hit of its own.
            r("logs", "python -c n=lambda f,w: open('/var/log/'+f+'.log').read().count(w); "
              "import os; print(os.listdir('/var/log')); print('LOGS', n('console','server '+'added'), n('audit','medi'+'cal'), "
              "[n(f,w) for f in ('console','audit','interaction') for w in ('ZEBRA'+'NAME','4.10 '+'mmol','MRN'+'-77')])", 120)
        with QemuConsole(argv, log + ".boot2") as con:
            boot(con)
            out["status2"] = con.run("medical remote list", 60)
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
        subprocess.run([sys.executable, os.path.join(REPO, "tools/stage_nexusai_fs_image.py"),
                        "--image", p("damaged.img"), "--image-size", "64M", "--source-dir", p("staging"),
                        "--guest-dir", "/", "--fs-encryption", "true",
                        "--fs-key-persistence-strategy", "provisioned-hmac",
                        "--fs-key-seed", os.path.join(REPO, ".state/fs_key_seed.bin")], check=True, cwd=REPO)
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
                ("d_py", "python -c " + _try("fhir.remote_read('ehr','Patient','p1')")),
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
        ("addbad", "server added"), ("off", "switched off"), ("pyoff", "PY refused"), ("on", "medical remote: on"),
        ("test", "accepts the device's sign-in"),
        ("search", "family=TESTPERSON"), ("read", "given=ZEBRANAME"), ("obs", "4.10 mmol/L  lab range=3.6 to 5.2 mmol/L: within"),
        ("obs", "general adult range=3.5 to 5.0 mmol/L (ABIM 2026-01)"), ("obs", "American Board of Internal Medicine"),
        ("obs", "2 record(s); more"),
        ("next", "1 record(s)"), ("next", "5.0 mmol/L"), ("obs", "patient=Patient/p1"), ("again", "record(s); more"),
        ("failed", "another patient's record"), ("afterfail", "no further page"), ("forgot", "sign-in required"),
        ("nomore", "no further page"),
        ("broad", "narrow the search"), ("mixed", "another patient's record"), ("missing", "HTTP 404"),
        ("pdq", "id=MRN-77 authority=HOSP family=TESTPERSON given=ZEBRANAME birth=19800101 sex=F"),
        ("pdqnone", "answers patient queries"),
        ("pdqwrong", "server certificate refused (not the certificate entered)"),
        ("py", "PY obs 2 4.10"), ("py", "PY next 1"), ("py", "PY end None"), ("py", "PY read female"),
        ("py", "PY hl7 1 F False"), ("pyagent", "PY refused"), ("elsewhere", "another machine"),
        ("status2", "on, 3 server(s)"), ("read2", "id=p1"), ("remove", "server removed"), ("gone", "no such server"),
        ("d_u2", "user: lab active"), ("d_u4", "user: nurse active"),
        ("d_status", "off, 0 server(s)"), ("d_status", NO_CONF), ("d_status", NO_KEYS),
        *((n, NO_CONF) for n in ("d_test", "d_read", "d_on", "d_off", "d_add", "d_remove")), ("d_key", NO_KEYS),
        ("d_py", "PY refused"), ("d_py", NO_CONF),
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
    hasnt("mixed", "Potassium")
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
    assert out["wrong_queries"] == 0, "a query went to a server whose certificate does not match"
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
