"""The hospital, played on the host: servers for test-medical-remote (reading,
2026-12-23) and test-medical-send (sending results, 2026-12-23).

Written against the public specifications and sharing no code with the kernel.
Synthetic data only.  All servers listen on BIND, 127.0.0.1; the certificates and
the FHIR URLs name HOST, the address QEMU's user network gives the host.
tools/medical_lab_hospital.py sets both for a board on the local network.

* make_cert / make_client_cert / save_pem / fingerprint - certificates.
* Hospital + fhir_server - FHIR R4 behind SMART Backend Services: reading, and
  for sending /metadata, Patient?identifier= and transaction Bundles.
* Hospital + pdq_server - HL7 v2 patient query (PDQ) over MLLP.
* ResultsServer + results_server - HL7 v2 receiver for results over MLLP.
"""
import base64
import datetime
import decimal
import hashlib
import http.server
import ipaddress
import json
import os
import re
import socket
import ssl
import struct
import threading
import time
import urllib.parse

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

HOST = "10.0.2.2"
BIND = "127.0.0.1"
CLIENT = "ward-monitor-7"

# Everything a device that sends results may ask for (spec section 7).
SEND_SCOPES = tuple(f"system/Patient.{v}" for v in ("read", "r", "s", "rs")) + tuple(
    f"system/Observation.{v}" for v in ("c", "cs", "write"))

# Put into refusals, so that a scenario can check the device never shows the server's text.
SERVER_TEXT = "HOSPITAL-ERROR-TEXT"

SYS_URI = "urn:ietf:rfc:3986"
SYS_LOINC = "http://loinc.org"
SYS_MDC = "urn:iso:std:iso:11073:10101"
SYS_UCUM = "http://unitsofmeasure.org"
PANEL_PRESSURE = "85354-9"
AUTOMATIC = "not checked by a person"


# ── Certificates ────────────────────────────────────────────────────────────

def make_cert(cn, key, issuer=None, issuer_key=None, ca=False, days=2):
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])
    b = (x509.CertificateBuilder().subject_name(name)
         .issuer_name(issuer.subject if issuer else name).public_key(key.public_key())
         .serial_number(x509.random_serial_number())
         .not_valid_before(now - datetime.timedelta(days=1))
         .not_valid_after(now + datetime.timedelta(days=days))
         .add_extension(x509.BasicConstraints(ca=ca, path_length=None), critical=True))
    if ca:
        b = b.add_extension(x509.KeyUsage(False, False, False, False, False, True, True, False, False), critical=True)
    else:
        b = b.add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(HOST))]), critical=False)
        b = b.add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
    return b.sign(issuer_key or key, hashes.SHA256())


def make_client_cert(cn, key):
    """Self-signed, clientAuth only: the shape of the device's own certificate.
    For host tests; a scenario takes the certificate the device prints."""
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])
    return (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(days=1))
            .not_valid_after(now + datetime.timedelta(days=2))
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.CLIENT_AUTH]), critical=False)
            .sign(key, hashes.SHA256()))


def save_pem(path, key, *certs):
    with open(path, "wb") as fh:
        fh.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                   serialization.NoEncryption()))
        for c in certs:
            fh.write(c.public_bytes(serialization.Encoding.PEM))


def fingerprint(cert):
    return hashlib.sha256(cert.public_bytes(serialization.Encoding.DER)).hexdigest()


# ── The hospital's FHIR server ──────────────────────────────────────────────

def _b64(s):
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def patient_resource(system, value, rid="p1", birth="1980-01-01", family="TESTPERSON",
                     given="ZEBRANAME", gender="female", **extra):
    """A synthetic Patient.  `extra` adds or replaces members (active=False,
    deceasedBoolean=True); birth=None leaves birthDate out."""
    res = {"resourceType": "Patient", "id": rid, "birthDate": birth, "gender": gender,
           "name": [{"family": family, "given": [given]}],
           "identifier": [{"system": system, "value": value}]}
    if birth is None:
        del res["birthDate"]
    res.update(extra)
    return res


def _codes(concept):
    return {c.get("system"): c.get("code") for c in (concept or {}).get("coding", [])}


def _quantity_fault(item, where):
    codes = _codes(item.get("code"))
    if not codes.get(SYS_LOINC) or not codes.get(SYS_MDC):
        return f"{where}: needs a LOINC and an 11073 coding, has {codes}"
    q = item.get("valueQuantity") or {}
    if not isinstance(q.get("value"), (int, decimal.Decimal)) or isinstance(q.get("value"), bool):
        return f"{where}: valueQuantity.value is not a number"
    if q.get("system") != SYS_UCUM or not q.get("code"):
        return f"{where}: valueQuantity is not in UCUM"
    return None


def entry_fault(entry, statuses=("final",)):
    """Why a transaction entry does not have the shape of spec section 7, or None.
    Raises on a malformed structure; the caller reports that too."""
    req, res = entry["request"], entry["resource"]
    if req.get("method") != "POST" or req.get("url") != "Observation":
        return f"request {req.get('method')} {req.get('url')}"
    name, _, raw = req.get("ifNoneExist", "").partition("=")
    token = urllib.parse.unquote(raw)
    if name != "identifier" or "&" in raw or "|" in raw or not re.fullmatch(
            re.escape(SYS_URI) + r"\|urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
            token):
        return f"ifNoneExist {req.get('ifNoneExist')!r} (encoded, version 4 UUID expected)"
    if token not in [f"{i.get('system')}|{i.get('value')}" for i in res.get("identifier", [])]:
        return "the resource does not carry the identifier of ifNoneExist"
    if res.get("resourceType") != "Observation" or res.get("status") not in statuses:
        return f"{res.get('resourceType')} status {res.get('status')}"
    # Nobody released it: the two marks belong together (spec section 6, 2026-12-24).
    if (res["status"] == "preliminary") != any(AUTOMATIC in n.get("text", "") for n in res.get("note", [])):
        return f"status {res['status']} does not fit its note"
    if not any(c.get("code") == "vital-signs" for cat in res.get("category", []) for c in cat.get("coding", [])):
        return "category is not vital-signs"
    if not re.fullmatch(r"Patient/[A-Za-z0-9.\-]{1,64}", res.get("subject", {}).get("reference", "")):
        return "subject is not Patient/<id>"
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)",
                        res.get("effectiveDateTime", "")):
        return "effectiveDateTime lacks a time or an offset"
    if not res.get("device", {}).get("display"):
        return "no device.display"
    if _codes(res.get("code")).get(SYS_LOINC) == PANEL_PRESSURE:
        if "valueQuantity" in res:
            return "a blood-pressure panel has no value of its own"
        parts = res.get("component", [])
        if len(parts) < 2:
            return "a blood-pressure panel needs its components"
        return next((f for f in (_quantity_fault(p, "component") for p in parts) if f), None)
    return _quantity_fault(res, "Observation")


class Hospital:
    """State and settings of the FHIR and PDQ servers; a test changes the
    settings between requests.

    scopes: None = only `system/<type>.read` scopes (reading, the default);
    else the exact scopes granted, and a token without the needed one gets 403
    on the identifier search and on a transaction."""

    def __init__(self, scopes=None, client=CLIENT):
        self.scopes = None if scopes is None else frozenset(scopes)
        self.client = client
        self.jwks = None
        self.seen = []          # (method, path, Prefer header of a GET)
        self.token = None
        self.expires_in = 300   # seconds a token lasts, as told to the device
        self.told_scopes = None  # what the token answer says instead of `granted`; "" = nothing
        self.granted = []       # scopes of the latest token
        self.jtis = set()
        self.sign_ins = 0
        self.problems = []
        self.queries = []       # PDQ: segment names, MSH-9, QPD-3
        self.elsewhere = False
        self.port = 0
        # /metadata (sending)
        self.create = True
        self.conditional_create = True
        self.transaction = True
        # Sending
        self.identifier_results = {}  # "system|value" -> [Patient, ...]
        self.statuses = ("final",)  # of a stored Observation; an unattended send is "preliminary"
        self.script = []        # one per transaction: "ok" (also when empty), "drop", or an HTTP status
        self.bundles = []       # raw bytes of every transaction body
        self.observations = []  # stored; numbers are Decimal, so "36.50" stays
        self._ids = {}          # identifier token -> location
        self.returned = set()   # "Patient/<id>" an identifier search has answered with
        self.namesakes = []     # reading: further Patients a search by the start of the name (and birth date) finds
        # PDQ: patient ID -> [PID segment, ...]; [] = not found.  Unlisted IDs
        # behave as before: TESTPERSON is found, anything else is not.
        self.pdq = {}
        self.pdq_charset = {}  # patient number -> MSH-18 of a Latin-1 answer
        self.lock = threading.Lock()

    def check_proof(self, form):
        want = {"grant_type": "client_credentials",
                "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"}
        for k, v in want.items():
            if form.get(k) != [v]:
                return f"{k}={form.get(k)}"
        asked = form.get("scope", [""])[0].split()
        if self.scopes is None:
            bad = any(not s.startswith("system/") or not s.endswith(".read") for s in asked)
        else:
            bad = any(s not in self.scopes for s in asked)
        if not asked or bad:
            return f"scope {form.get('scope')}"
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
        if c["iss"] != self.client or c["sub"] != self.client or c["aud"] != aud:
            return f"claims {c}"
        if not time.time() < c["exp"] <= time.time() + 300 or c["jti"] in self.jtis:
            return f"exp/jti {c}"
        self.jtis.add(c["jti"])
        return None

    def may(self, resource, letters):
        """Whether the latest token allows it; reading tests do not check."""
        return self.scopes is None or any(s in self.granted for s in (f"system/{resource}.{v}" for v in letters))

    def metadata(self):
        patient = {"type": "Patient", "interaction": [{"code": "read"}, {"code": "search-type"}]}
        obs = {"type": "Observation", "interaction": [{"code": "create"}] if self.create else [{"code": "read"}],
               "conditionalCreate": self.conditional_create}
        rest = {"mode": "server", "resource": [patient, obs]}
        if self.transaction:
            rest["interaction"] = [{"code": "transaction"}]
        return json.dumps({"resourceType": "CapabilityStatement", "status": "active", "date": "2026-12-23",
                           "kind": "instance", "fhirVersion": "4.0.1", "format": ["json"], "rest": [rest]})

    def answer(self, path):
        url = urllib.parse.urlsplit(path)
        q = urllib.parse.parse_qs(url.query)
        base = f"https://{HOST}:{self.port}/fhir/r4"
        patient = {"resourceType": "Patient", "id": "p1", "birthDate": "1980-01-01", "gender": "female",
                   "name": [{"family": "TESTPERSON", "given": ["ZEBRANAME"]}],
                   "identifier": [{"value": "MRN-77"}]}

        def obs(i, who="p1"):
            o = {"resourceType": "Observation", "id": f"o{i}", "status": "final",
                 "code": {"text": "Potassium", "coding": [{"system": SYS_LOINC, "code": "2823-3"}]},
                 "subject": {"reference": f"Patient/{who}"}, "effectiveDateTime": "2026-12-23T08:00:00Z"}
            if i == 1:  # the only one with the laboratory's own range, and the newest
                o["effectiveDateTime"] = "2026-12-23T09:00:00Z"
                o["referenceRange"] = [{"low": {"value": 3.6, "unit": "mmol/L"}, "high": {"value": 5.2, "unit": "mmol/L"}}]
            return o

        def bundle(res, nxt=None):
            b = {"resourceType": "Bundle", "type": "searchset", "entry": [{"resource": r} for r in res]}
            if nxt:
                b["link"] = [{"relation": "next", "url": nxt}]
            return json.dumps(b)

        if url.path == "/fhir/r4/Patient/p1":
            return json.dumps(patient)
        if url.path == "/fhir/r4/Observation/o1":
            return json.dumps(obs(1))
        if url.path == "/fhir/r4/Patient" and "identifier" in q:
            found = self.identifier_results.get(q["identifier"][0], [])
            self.returned.update(f"Patient/{r.get('id')}" for r in found)
            b = {"resourceType": "Bundle", "type": "searchset", "total": len(found)}
            if found:
                b["entry"] = [{"resource": r} for r in found]
            return json.dumps(b)
        if url.path == "/fhir/r4/Patient" and q.get("family", [""])[0].upper() == "TESTPERSON":  # FHIR: any case
            return bundle([patient])
        if url.path == "/fhir/r4/Patient" and "family" in q:
            found = [r for r in self.namesakes if r["name"][0]["family"].upper().startswith(q["family"][0].upper())  # FHIR: the start is enough
                     and q.get("birthdate", [r["birthDate"]]) == [r["birthDate"]]]
            if found:
                return bundle(found)
        if url.path in ("/fhir/r4/Encounter", "/fhir/r4/ServiceRequest") and q.get("patient") == ["p1"]:
            subject = {"subject": {"reference": "Patient/p1"}}
            if url.path.endswith("Encounter"):
                return bundle([{"resourceType": "Encounter", "id": "e1", "status": "in-progress", **subject,
                                "class": {"code": "IMP"}, "period": {"start": "2026-12-20T09:00:00Z"},
                                "location": [{"location": {"display": "Ward 3B"}}]}])
            return bundle([{"resourceType": "ServiceRequest", "id": "s1", "status": "active", "intent": "order",
                            **subject, "code": {"text": "Chest X-ray"}, "authoredOn": "2026-12-22T10:00:00Z"}])
        if url.path == "/fhir/r4/Observation":
            who = q.get("patient", [""])[0]
            if who == "mixed":
                return bundle([obs(1, "mixed"), obs(2, "p1")])
            if who in ("afar", "here"):  # a whole address: another server's, this one's
                o = obs(1, who)
                o["subject"]["reference"] = f"{base if who == 'here' else 'https://other.example/fhir/r4'}/Patient/{who}"
                return bundle([o])
            if "page" in q:
                return bundle([obs(3)]).replace('"status"', '"valueQuantity":{"value":5.0,"unit":"mmol/L"},"status"')
            # json.dumps would drop the last zero of 4.10.
            return bundle([obs(1), obs(2)], f"{base}/Observation?patient=p1&page=2").replace(
                '"status"', '"valueQuantity":{"value":4.10,"unit":"mmol/L"},"status"')
        return None

    def transact(self, raw):
        """Store a transaction Bundle: (200, reply) or (400, OperationOutcome).
        Nothing of a Bundle with a faulty entry is stored."""
        try:
            doc = json.loads(raw.decode("utf-8"), parse_float=decimal.Decimal)
            if doc.get("resourceType") != "Bundle" or doc.get("type") != "transaction" or not doc.get("entry"):
                fault = "not a transaction Bundle with entries"
            else:
                fault = next((f for f in (entry_fault(e, self.statuses) for e in doc["entry"]) if f), None)
            if not fault:  # right shape, wrong patient: the fault that matters most
                stray = [e["resource"]["subject"]["reference"] for e in doc["entry"]]
                stray = [r for r in stray if r not in self.returned]
                fault = f"subject {stray[0]} was never returned by an identifier search" if stray else None
        except Exception as e:  # noqa: BLE001 - the reason is the finding
            fault = repr(e)
        if fault:
            self.problems.append(f"bundle: {fault}")
            return 400, _outcome()
        out = []
        with self.lock:
            for e in doc["entry"]:
                token = urllib.parse.unquote(e["request"]["ifNoneExist"].partition("=")[2])
                status = "200 OK"
                if token not in self._ids:
                    status = "201 Created"
                    self.observations.append(e["resource"])
                    self._ids[token] = f"Observation/s{len(self.observations)}/_history/1"
                out.append({"response": {"status": status, "location": self._ids[token]}})
        return 200, json.dumps({"resourceType": "Bundle", "type": "transaction-response", "entry": out})


def _outcome():
    return json.dumps({"resourceType": "OperationOutcome",
                       "issue": [{"severity": "error", "code": "processing", "diagnostics": SERVER_TEXT}]})


def fhir_server(h, pem, port=0):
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

        def authorised(self):
            return bool(h.token) and self.headers.get("Authorization") == f"Bearer {h.token}"

        def do_GET(self):
            h.seen.append(("GET", self.path, self.headers.get("Prefer")))
            url = urllib.parse.urlsplit(self.path)
            if url.path == "/fhir/r4/.well-known/smart-configuration":
                where = "https://elsewhere.example/token" if h.elsewhere else f"https://{HOST}:{h.port}/auth/token"
                return self.reply(200, json.dumps({"token_endpoint": where}))
            if url.path == "/fhir/r4/metadata":  # open, as on real servers
                return self.reply(200, h.metadata())
            if not self.authorised():
                return self.reply(401, "{}")
            if url.path == "/fhir/r4/Patient" and "identifier=" in url.query and not h.may("Patient", ("read", "s", "rs")):
                return self.reply(403, _outcome())
            body = h.answer(self.path)
            self.reply(200 if body else 404, body or "{}")

        def do_POST(self):
            h.seen.append(("POST", self.path, None))
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            if self.path == "/auth/token":
                return self.sign_in(raw)
            if self.path.rstrip("/") == "/fhir/r4":
                return self.transaction(raw)
            self.reply(404, "{}")

        def sign_in(self, raw):
            form = urllib.parse.parse_qs(raw.decode())
            try:
                bad = "no key registered" if not h.jwks else h.check_proof(form)
            except Exception as e:  # noqa: BLE001 - the reason is the finding
                bad = repr(e)
            if bad:
                h.problems.append(bad)
                return self.reply(400, '{"error":"invalid_client"}')
            h.sign_ins += 1
            h.token = os.urandom(12).hex()
            h.granted = form.get("scope", [""])[0].split()
            token = {"access_token": h.token, "token_type": "bearer", "expires_in": h.expires_in}
            if h.scopes is not None:
                token["scope"] = " ".join(h.granted) if h.told_scopes is None else h.told_scopes
            if not token.get("scope"):
                token.pop("scope", None)
            self.reply(200, json.dumps(token))

        def transaction(self, raw):
            if not self.authorised():
                return self.reply(401, "{}")
            if not h.may("Observation", ("c", "cs", "write")):
                return self.reply(403, _outcome())
            h.bundles.append(raw)
            kind = self.headers.get("Content-Type", "").split(";")[0].strip()
            if kind != "application/fhir+json":
                h.problems.append(f"bundle: Content-Type {kind!r}")
                return self.reply(415, _outcome())
            step = h.script.pop(0) if h.script else "ok"
            if isinstance(step, int):
                return self.reply(step, _outcome())
            status, body = h.transact(raw)
            if step == "drop":  # stored, and the device never learns it
                self.close_connection = True
                return None
            self.reply(status, body)

        def other(self):
            h.seen.append((self.command, self.path, None))
            self.reply(405, "{}")

        do_PUT = do_DELETE = do_PATCH = do_HEAD = do_OPTIONS = other

    class Server(http.server.ThreadingHTTPServer):
        def handle_error(self, *_):
            pass

    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(pem)
    srv = Server((BIND, port), Handler)
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True, do_handshake_on_connect=False)
    h.port = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


# ── MLLP over mTLS ──────────────────────────────────────────────────────────

def _mllp_listener(pem, client_pem, stop, serve, failed, port=0):
    """TLS 1.3, X25519 only (no post-quantum exchange), the device's certificate
    required.  client_pem is read per connection: a scenario writes it only
    after the device has printed it.  Returns the port."""
    srv = socket.create_server((BIND, port))
    srv.settimeout(0.5)

    def one(raw):
        try:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.minimum_version = ssl.TLSVersion.TLSv1_3
            ctx.set_ecdh_curve("X25519")
            ctx.load_cert_chain(pem)
            ctx.verify_mode = ssl.CERT_REQUIRED
            ctx.load_verify_locations(client_pem)
            raw.settimeout(60)
            with ctx.wrap_socket(raw, server_side=True) as s:
                serve(s)
        except Exception as e:  # noqa: BLE001
            failed(repr(e))
        finally:
            raw.close()

    def loop():
        while not stop.is_set():
            try:
                raw, _ = srv.accept()
            except socket.timeout:
                continue
            threading.Thread(target=one, args=(raw,), daemon=True).start()
        srv.close()

    threading.Thread(target=loop, daemon=True).start()
    return srv.getsockname()[1]


def _read_frame(s):
    """The payload of one MLLP frame, or None when the peer closed between frames."""
    buf = b""
    while not buf.endswith(b"\x1c\r"):
        try:
            got = s.recv(4096)
        except ConnectionResetError:  # a close with our TLS tickets still unread
            got = b""
        if not got:
            if buf:
                raise ValueError("closed inside an MLLP frame")
            return None
        buf += got
    if not buf.startswith(b"\x0b"):
        raise ValueError("MLLP frame without its start byte")
    return buf[1:-2]


# ── The hospital's HL7 patient query server ─────────────────────────────────

def pid_segment(pid, authority="HOSP", oid="", family="TESTPERSON", given="ZEBRANAME",
                birth="19800101", sex="F"):
    """One PID segment of a PDQ answer (Hospital.pdq)."""
    if oid:
        authority = f"{authority}&{oid}&ISO"
    return f"PID|1||{pid}^^^{authority}^MR||{family}^{given}||{birth}|{sex}"


def pdq_server(h, pem, client_pem, stop, port=0):
    def one(s):
        payload = _read_frame(s)
        if payload is None:  # the handshake alone (`medical send test`)
            return
        segs = [x.split("|") for x in payload.decode().strip("\r").split("\r")]
        seg = {x[0]: x for x in segs}
        h.queries.append([x[0] for x in segs] + [seg["MSH"][8], seg["QPD"][3]])
        tag = seg["QPD"][2]
        assert seg["MSH"][9] == tag
        head = f"MSH|^~\\&|MPI|HOSP|NEXUSAI|DEVICE|20261223||RSP^K22^RSP_K21|R1|P|2.5\rMSA|AA|{tag}\r"
        wanted = dict(p.split("^", 1) for p in seg["QPD"][3].split("~") if "^" in p).get("@PID.3.1")
        if wanted in h.pdq:
            found = h.pdq[wanted]
        elif "TESTPERSON" in seg["QPD"][3]:
            found = [pid_segment("MRN-77")]
        else:
            found = []
        n = len(found)
        qak = f"QAK|{tag}|OK||{n}|{n}|0" if found else f"QAK|{tag}|NF"
        numbered = "".join(f"PID|{i}|{p.split('|', 2)[2]}\r" for i, p in enumerate(found, 1))
        rsp = f"{head}{qak}\r{'|'.join(seg['QPD'])}\r{numbered}"
        charset = h.pdq_charset.get(wanted)
        if charset is not None:  # Latin-1 bytes, with this MSH-18
            rsp = rsp.replace("|P|2.5\r", f"|P|2.5||||||{charset}\r", 1)
        s.sendall(b"\x0b" + rsp.encode("utf-8" if charset is None else "latin-1") + b"\x1c\r")
        try:
            s.recv(1)
        except OSError:
            pass

    return _mllp_listener(pem, client_pem, stop, one, lambda e: h.problems.append(f"pdq: {e}"), port)


# ── The hospital's HL7 results receiver ─────────────────────────────────────

class ResultsServer:
    """What the receiver got, and how it is to answer."""

    # AA-no-cr: accepted, without the CR that should end the last segment, as
    # real systems answer.  close / reset: the message was read, then the
    # connection ends in order / breaks.
    ANSWERS = ("AA", "AA-no-cr", "AE", "AR", "CA", "wrong-id", "close", "reset", "silence")

    def __init__(self):
        self.port = 0
        self.script = []      # one of ANSWERS per message; AA when empty
        self.messages = []    # raw bytes of every message, framing removed
        self.connections = 0  # completed handshakes
        self.problems = []


def results_server(pem, client_pem, stop):
    r = ResultsServer()

    def answer(s, payload, how):
        msh = payload.decode("utf-8").split("\r", 1)[0].split("|")
        control = msh[9]
        code, end = how, "\r"
        if how == "AA-no-cr":
            code, end = "AA", ""
        if how == "wrong-id":
            code, control = "AA", "NXWRONG0000000000"
        ack = (f"MSH|^~\\&|{msh[4]}|{msh[5]}|{msh[2]}|{msh[3]}|20261223||ACK^R01^ACK|A{control}|P|2.5.1\r"
               f"MSA|{code}|{control}")
        if code != "AA":
            ack += f"|{SERVER_TEXT}"
        s.sendall(b"\x0b" + f"{ack}{end}".encode() + b"\x1c\r")

    def one(s):
        r.connections += 1
        while (payload := _read_frame(s)) is not None:
            r.messages.append(payload)
            how = r.script.pop(0) if r.script else "AA"
            if how not in r.ANSWERS:
                raise ValueError(f"unknown answer {how!r}")
            if how == "close":
                return
            if how == "reset":
                s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
                return
            if how == "silence":  # until the device gives up
                s.settimeout(0.5)
                while not stop.is_set():
                    try:
                        if not s.recv(4096):
                            return
                    except socket.timeout:
                        continue
                    except OSError:
                        return
                return
            answer(s, payload, how)

    r.port = _mllp_listener(pem, client_pem, stop, one, r.problems.append)
    return r
