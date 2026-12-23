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
and keys.
"""
import base64
import datetime
import hashlib
import http.server
import ipaddress
import json
import os
import re
import socket
import ssl
import tempfile
import threading
import time
import urllib.parse

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, rsa, utils
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
NURSE = f"--by nurse {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
HOST = "10.0.2.2"
CLIENT = "ward-monitor-7"


# ── Certificates ────────────────────────────────────────────────────────────

def _cert(cn, key, issuer=None, issuer_key=None, ca=False):
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])
    b = (x509.CertificateBuilder().subject_name(name)
         .issuer_name(issuer.subject if issuer else name).public_key(key.public_key())
         .serial_number(x509.random_serial_number())
         .not_valid_before(now - datetime.timedelta(days=1))
         .not_valid_after(now + datetime.timedelta(days=2))
         .add_extension(x509.BasicConstraints(ca=ca, path_length=None), critical=True))
    if ca:
        b = b.add_extension(x509.KeyUsage(False, False, False, False, False, True, True, False, False), critical=True)
    else:
        b = b.add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(HOST))]), critical=False)
        b = b.add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
    return b.sign(issuer_key or key, hashes.SHA256())


def _save(path, key, *certs):
    with open(path, "wb") as fh:
        fh.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                   serialization.NoEncryption()))
        for c in certs:
            fh.write(c.public_bytes(serialization.Encoding.PEM))


def _fp(cert):
    return hashlib.sha256(cert.public_bytes(serialization.Encoding.DER)).hexdigest()


# ── The hospital's FHIR server ──────────────────────────────────────────────

def _b64(s):
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


class Hospital:
    def __init__(self):
        self.jwks = None
        self.seen = []          # (method, path, strict)
        self.token = None
        self.jtis = set()
        self.sign_ins = 0
        self.problems = []
        self.queries = []
        self.elsewhere = False
        self.port = 0

    def check_proof(self, form):
        want = {"grant_type": "client_credentials",
                "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"}
        for k, v in want.items():
            if form.get(k) != [v]:
                return f"{k}={form.get(k)}"
        if any(not s.startswith("system/") or not s.endswith(".read") for s in form["scope"][0].split()):
            return f"scope {form['scope']}"
        head, body, sig = form["client_assertion"][0].split(".")
        h, c = json.loads(_b64(head)), json.loads(_b64(body))
        jwk = next((k for k in self.jwks["keys"] if k["kid"] == h.get("kid")), None)
        if h.get("alg") != "ES384" or h.get("typ") != "JWT" or not jwk or "d" in jwk:
            return f"header {h}"
        n = lambda v: int.from_bytes(_b64(v), "big")
        key = ec.EllipticCurvePublicNumbers(n(jwk["x"]), n(jwk["y"]), ec.SECP384R1()).public_key()
        raw = _b64(sig)
        der = utils.encode_dss_signature(int.from_bytes(raw[:48], "big"), int.from_bytes(raw[48:], "big"))
        key.verify(der, f"{head}.{body}".encode(), ec.ECDSA(hashes.SHA384()))
        aud = f"https://{HOST}:{self.port}/auth/token"
        if c["iss"] != CLIENT or c["sub"] != CLIENT or c["aud"] != aud:
            return f"claims {c}"
        if not time.time() < c["exp"] <= time.time() + 300 or c["jti"] in self.jtis:
            return f"exp/jti {c}"
        self.jtis.add(c["jti"])
        return None

    def answer(self, path):
        url = urllib.parse.urlsplit(path)
        q = urllib.parse.parse_qs(url.query)
        base = f"https://{HOST}:{self.port}/fhir/r4"
        patient = {"resourceType": "Patient", "id": "p1", "birthDate": "1980-01-01", "gender": "female",
                   "name": [{"family": "TESTPERSON", "given": ["ZEBRANAME"]}],
                   "identifier": [{"value": "MRN-77"}]}

        def obs(i, who="p1"):
            return {"resourceType": "Observation", "id": f"o{i}", "status": "final",
                    "code": {"text": "Potassium"}, "subject": {"reference": f"Patient/{who}"},
                    "effectiveDateTime": "2026-12-23T08:00:00Z"}

        def bundle(res, nxt=None):
            b = {"resourceType": "Bundle", "type": "searchset", "entry": [{"resource": r} for r in res]}
            if nxt:
                b["link"] = [{"relation": "next", "url": nxt}]
            return json.dumps(b)

        if url.path == "/fhir/r4/Patient/p1":
            return json.dumps(patient)
        if url.path == "/fhir/r4/Patient" and q.get("family") == ["TESTPERSON"]:
            return bundle([patient])
        if url.path == "/fhir/r4/Observation":
            who = q.get("patient", [""])[0]
            if who == "mixed":
                return bundle([obs(1, "mixed"), obs(2, "p1")])
            if "page" in q:
                return bundle([obs(3)]).replace('"status"', '"valueQuantity":{"value":5.0,"unit":"mmol/L"},"status"')
            # json.dumps would drop the last zero of 4.10.
            return bundle([obs(1), obs(2)], f"{base}/Observation?patient=p1&page=2").replace(
                '"status"', '"valueQuantity":{"value":4.10,"unit":"mmol/L"},"status"')
        return None


def fhir_server(h, pem):
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def reply(self, status, body):
            raw = body.encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)
            self.close_connection = True

        def do_GET(self):
            h.seen.append(("GET", self.path, self.headers.get("Prefer")))
            if self.path == "/fhir/r4/.well-known/smart-configuration":
                where = "https://elsewhere.example/token" if h.elsewhere else f"https://{HOST}:{h.port}/auth/token"
                return self.reply(200, json.dumps({"token_endpoint": where}))
            if not h.token or self.headers.get("Authorization") != f"Bearer {h.token}":
                return self.reply(401, "{}")
            body = h.answer(self.path)
            self.reply(200 if body else 404, body or "{}")

        def do_POST(self):
            h.seen.append(("POST", self.path, None))
            form = urllib.parse.parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
            try:
                bad = "no key registered" if not h.jwks else h.check_proof(form)
            except Exception as e:  # noqa: BLE001 - the reason is the finding
                bad = repr(e)
            if bad:
                h.problems.append(bad)
                return self.reply(400, '{"error":"invalid_client"}')
            h.sign_ins += 1
            h.token = os.urandom(12).hex()
            self.reply(200, json.dumps({"access_token": h.token, "token_type": "bearer", "expires_in": 300}))

    class Server(http.server.ThreadingHTTPServer):
        def handle_error(self, *_):
            pass

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(pem)
    srv = Server(("127.0.0.1", 0), Handler)
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True, do_handshake_on_connect=False)
    h.port = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


# ── The hospital's HL7 patient query server ─────────────────────────────────

def pdq_server(h, pem, client_pem, stop):
    srv = socket.create_server(("127.0.0.1", 0))
    srv.settimeout(0.5)

    def one(raw):
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        ctx.set_ecdh_curve("X25519")
        ctx.load_cert_chain(pem)
        ctx.verify_mode = ssl.CERT_REQUIRED
        ctx.load_verify_locations(client_pem)
        raw.settimeout(60)
        with ctx.wrap_socket(raw, server_side=True) as s:
            buf = b""
            while not buf.endswith(b"\x1c\r"):
                got = s.recv(4096)
                if not got:
                    return
                buf += got
            segs = [x.split("|") for x in buf[1:-2].decode().strip("\r").split("\r")]
            seg = {x[0]: x for x in segs}
            h.queries.append([x[0] for x in segs] + [seg["MSH"][8], seg["QPD"][3]])
            tag = seg["QPD"][2]
            assert seg["MSH"][9] == tag
            head = f"MSH|^~\\&|MPI|HOSP|NEXUSAI|DEVICE|20261223||RSP^K22^RSP_K21|R1|P|2.5\rMSA|AA|{tag}\r"
            if "TESTPERSON" in seg["QPD"][3]:
                rsp = (f"{head}QAK|{tag}|OK||1|1|0\r{'|'.join(seg['QPD'])}\r"
                       "PID|1||MRN-77^^^HOSP^MR||TESTPERSON^ZEBRANAME||19800101|F\r")
            else:
                rsp = f"{head}QAK|{tag}|NF\r{'|'.join(seg['QPD'])}\r"
            s.sendall(b"\x0b" + rsp.encode() + b"\x1c\r")
            try:
                s.recv(1)
            except OSError:
                pass

    def loop():
        while not stop.is_set():
            try:
                raw, _ = srv.accept()
            except socket.timeout:
                continue

            def guarded(raw=raw):
                try:
                    one(raw)
                except Exception as e:  # noqa: BLE001
                    h.problems.append(f"pdq: {e!r}")
            threading.Thread(target=guarded, daemon=True).start()

    threading.Thread(target=loop, daemon=True).start()
    return srv.getsockname()[1]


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
    ca = _cert("Test Hospital CA", ca_key, ca=True)
    leaf = _cert("ehr", leaf_key, ca, ca_key)
    _save(p("fhir.pem"), leaf_key, leaf, ca)
    rsa_key = rsa.generate_private_key(65537, 2048)
    rsa_cert = _cert("mpi", rsa_key)
    _save(p("pdq.pem"), rsa_key, rsa_cert)

    h, stop = Hospital(), threading.Event()
    web = fhir_server(h, p("fhir.pem"))
    pdq_port = pdq_server(h, p("pdq.pem"), p("device.pem"), stop)

    disk = os.path.join(REPO, ".state", "medical-remote-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
    ])
    out = {}

    def boot(con):
        con.boot(timeout=300)
        con.wait_transcript(r"dhcp lease acquired", timeout=180)

    ehr = f"medical remote add fhir ehr https://{HOST}:{h.port}/fhir/r4 client={CLIENT} ca={_fp(ca)}"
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
            r("addnurse", f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={_fp(rsa_cert)} {NURSE}")
            r("addhl7", f"medical remote add hl7 mpi {HOST}:{pdq_port} leaf={_fp(rsa_cert)} {BY}")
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
        ("status0", "off, 0 server(s)"), ("nosign", "sign-in required"), ("agent", "refused"),
        ("add", "server added"), ("addnurse", "role Clinician may not"), ("addhl7", "server added"),
        ("addbad", "server added"), ("off", "switched off"), ("pyoff", "PY refused"), ("on", "medical remote: on"),
        ("test", "accepts the device's sign-in"),
        ("search", "family=TESTPERSON"), ("read", "given=ZEBRANAME"), ("obs", "4.10 mmol/L"), ("obs", "2 record(s); more"),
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
    ]:
        has(name, want)
    hasnt("mixed", "Potassium")
    hasnt("history", "FORGOTSIGNIN")
    hasnt("afterfail", "Potassium")
    hasnt("cat", "NXRMKEY1")
    hasnt("write", "wrote")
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
    assert "remote-read" in out["rows_all"], f"no row in the interaction log:\n{out['rows_all'][-900:]}"
    print(f"medical_remote: ok ({len(h.seen)} FHIR requests, {h.sign_ins} sign-ins, {len(h.queries)} queries)")
