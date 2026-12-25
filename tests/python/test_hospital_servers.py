"""The host servers that play the hospital in test-medical-remote and
test-medical-send (tools/qemu_harness/hospital.py), driven by a plain Python
client.  No QEMU, no kernel code, synthetic data only."""
import base64
import hashlib
import http.client
import json
import os
import pathlib
import socket
import ssl
import sys
import threading
import time
import urllib.parse

import pytest
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools" / "qemu_harness"))
import hospital  # noqa: E402

SYSTEM = "urn:oid:1.2.3"


# ── Client side ─────────────────────────────────────────────────────────────

class Pki:
    def __init__(self, tmp):
        self.ca_key, leaf_key, client_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(3))
        ca = hospital.make_cert("Test Hospital CA", self.ca_key, ca=True)
        self.server_pem, self.client_pem = str(tmp / "server.pem"), str(tmp / "client.pem")
        self.ca_pem = str(tmp / "ca.pem")
        hospital.save_pem(self.server_pem, leaf_key, hospital.make_cert("ehr", leaf_key, ca, self.ca_key), ca)
        hospital.save_pem(self.client_pem, client_key, hospital.make_client_cert("nexusai-device", client_key))
        pathlib.Path(self.ca_pem).write_bytes(ca.public_bytes(serialization.Encoding.PEM))

    def context(self, client_cert=True):
        ctx = ssl.create_default_context(cafile=self.ca_pem)
        # Python 3.13+ is strict about key identifiers; the scenario certificates
        # carry none and the device does not ask for them.
        ctx.verify_flags &= ~getattr(ssl, "VERIFY_X509_STRICT", 0)
        if client_cert:
            ctx.load_cert_chain(self.client_pem)
        return ctx

    def connect(self, port, client_cert=True):
        raw = socket.create_connection(("127.0.0.1", port), timeout=30)
        return self.context(client_cert).wrap_socket(raw, server_hostname=hospital.HOST)


@pytest.fixture(scope="module")
def pki(tmp_path_factory):
    return Pki(tmp_path_factory.mktemp("pki"))


@pytest.fixture()
def stop():
    event = threading.Event()
    yield event
    event.set()


def b64(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


class Fhir:
    def __init__(self, pki, **settings):
        self.pki = pki
        self.h = hospital.Hospital(**settings)
        self.srv = hospital.fhir_server(self.h, pki.server_pem)
        self.key = ec.generate_private_key(ec.SECP384R1())
        n = self.key.public_key().public_numbers()
        self.h.jwks = {"keys": [{"kid": "k1", "kty": "EC", "crv": "P-384",
                                 "x": b64(n.x.to_bytes(48, "big")), "y": b64(n.y.to_bytes(48, "big"))}]}
        self.token = None

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()

    def request(self, method, path, body=None, headers=None):
        con = http.client.HTTPSConnection(hospital.HOST, self.h.port, context=self.pki.context(False))
        con.sock = self.pki.connect(self.h.port, client_cert=False)
        headers = dict(headers or {})
        if self.token:
            headers.setdefault("Authorization", f"Bearer {self.token}")
        try:
            con.request(method, path, body, headers)
            res = con.getresponse()
            return res.status, res.read().decode()
        finally:
            con.close()

    def sign_in(self, scope):
        head = b64(json.dumps({"alg": "ES384", "typ": "JWT", "kid": "k1"}).encode())
        claims = {"iss": self.h.client, "sub": self.h.client, "exp": int(time.time()) + 200, "jti": os.urandom(8).hex(),
                  "aud": f"https://{hospital.HOST}:{self.h.port}/auth/token"}
        signed = f"{head}.{b64(json.dumps(claims).encode())}"
        r, s = utils.decode_dss_signature(self.key.sign(signed.encode(), ec.ECDSA(hashes.SHA384())))
        fields = {
            "grant_type": "client_credentials",
            "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
            "client_assertion": f"{signed}.{b64(r.to_bytes(48, 'big') + s.to_bytes(48, 'big'))}"}
        if scope is not None:
            fields["scope"] = scope
        status, body = self.request("POST", "/auth/token", urllib.parse.urlencode(fields))
        self.token = json.loads(body).get("access_token")
        return status, json.loads(body)

    def search(self, value):
        query = urllib.parse.quote(f"{SYSTEM}|{value}", safe="")
        return json.loads(self.request("GET", f"/fhir/r4/Patient?identifier={query}")[1])

    def post(self, bundle):
        raw = bundle if isinstance(bundle, str) else json.dumps(bundle)
        return self.request("POST", "/fhir/r4", raw.encode(), {"Content-Type": "application/fhir+json"})


@pytest.fixture()
def send(pki):
    f = Fhir(pki, scopes=hospital.SEND_SCOPES)
    assert f.sign_in("system/Patient.rs system/Observation.c")[0] == 200
    f.h.identifier_results = {f"{SYSTEM}|12345": [hospital.patient_resource(SYSTEM, "12345")]}
    assert f.search("12345")["total"] == 1
    yield f
    f.close()


def coded(loinc, mdc):
    return {"coding": [{"system": hospital.SYS_LOINC, "code": loinc}, {"system": hospital.SYS_MDC, "code": mdc}]}


def quantity(value):
    return {"value": value, "system": hospital.SYS_UCUM, "code": "%"}


def entry(n, **change):
    uuid = f"urn:uuid:00000000-0000-4000-8000-{n:012d}"
    res = {"resourceType": "Observation", "status": "final",
           "identifier": [{"system": hospital.SYS_URI, "value": uuid}],
           "category": [{"coding": [{"code": "vital-signs"}]}], "code": coded("59408-5", "150456"),
           "subject": {"reference": "Patient/p1"}, "effectiveDateTime": "2026-12-23T10:42:00Z",
           "device": {"display": "Oximeter-Room-4"}, "valueQuantity": quantity(97)}
    res.update(change)
    token = urllib.parse.quote(f"{hospital.SYS_URI}|{uuid}", safe="")
    return {"request": {"method": "POST", "url": "Observation", "ifNoneExist": f"identifier={token}"},
            "resource": res}


def transaction(*entries):
    return {"resourceType": "Bundle", "type": "transaction", "entry": list(entries)}


def statuses(body):
    return [e["response"]["status"][:3] for e in json.loads(body)["entry"]]


# ── FHIR ────────────────────────────────────────────────────────────────────

def test_default_grants_read_scopes_only(pki):
    f = Fhir(pki)
    try:
        status, body = f.sign_in("system/Patient.read system/Observation.read")
        assert status == 200 and "scope" not in body
        assert json.loads(f.request("GET", "/fhir/r4/Patient/p1")[1])["id"] == "p1"
        assert f.sign_in("system/Observation.c")[0] == 400
        assert f.h.problems == ["scope ['system/Observation.c']"]
        for nothing in ("", None):  # an empty scope and none at all
            del f.h.problems[:]
            assert f.sign_in(nothing)[0] == 400, repr(nothing)
            assert f.h.problems == ["scope None"]
    finally:
        f.close()


def test_send_scopes_are_exact_and_enforced(send):
    assert send.sign_in("system/*.c")[0] == 400
    status, body = send.sign_in("system/Patient.rs")
    assert status == 200 and body["scope"] == "system/Patient.rs"
    assert send.post(transaction(entry(1)))[0] == 403
    assert send.sign_in("system/Observation.c")[0] == 200
    assert send.request("GET", "/fhir/r4/Patient?identifier=a%7Cb")[0] == 403
    send.token = "ended"
    assert send.post(transaction(entry(1)))[0] == 401
    assert not send.h.bundles and not send.h.observations


@pytest.mark.parametrize("switch", ["create", "conditional_create", "transaction"])
def test_metadata_switches(send, switch):
    def abilities():
        rest = json.loads(send.request("GET", "/fhir/r4/metadata")[1])["rest"][0]
        obs = next(r for r in rest["resource"] if r["type"] == "Observation")
        return {"create": {"code": "create"} in obs["interaction"],
                "conditional_create": obs["conditionalCreate"],
                "transaction": {"code": "transaction"} in rest.get("interaction", [])}

    assert all(abilities().values())
    setattr(send.h, switch, False)
    assert [k for k, v in abilities().items() if not v] == [switch]


def test_patient_search_by_identifier(send):
    search = send.search
    one = hospital.patient_resource(SYSTEM, "A/1 2")
    two = hospital.patient_resource(SYSTEM, "7", rid="p2", birth=None, active=False)
    send.h.identifier_results = {f"{SYSTEM}|A/1 2": [one], f"{SYSTEM}|7": [one, two]}
    assert search("none")["total"] == 0
    assert [e["resource"] for e in search("A/1 2")["entry"]] == [one]
    assert [e["resource"] for e in search("7")["entry"]] == [one, two]
    assert "birthDate" not in two and two["active"] is False


def test_transaction_is_stored_once_and_keeps_digits(send):
    body = json.dumps(transaction(entry(1), entry(2))).replace('"value": 97', '"value": 36.50', 1)
    status, reply = send.post(body)
    assert status == 200 and json.loads(reply)["type"] == "transaction-response"
    assert statuses(reply) == ["201", "201"]
    assert statuses(send.post(body)[1]) == ["200", "200"]
    assert statuses(send.post(transaction(entry(2), entry(3)))[1]) == ["200", "201"]
    assert len(send.h.observations) == 3 and str(send.h.observations[0]["valueQuantity"]["value"]) == "36.50"
    assert send.h.bundles[0] == send.h.bundles[1] == body.encode()
    assert not send.h.problems


def test_blood_pressure_panel(send):
    parts = [dict(code=coded(c, "150021"), valueQuantity=quantity(120)) for c in ("8480-6", "8462-4")]
    panel = entry(1, code={"coding": [{"system": hospital.SYS_LOINC, "code": "85354-9"}]}, component=parts)
    del panel["resource"]["valueQuantity"]
    assert send.post(transaction(panel))[0] == 200


def test_subject_must_come_from_a_search(send):
    stray = transaction(entry(1), entry(2, subject={"reference": "Patient/p9"}))
    status, _ = send.post(stray)
    assert status == 400 and not send.h.observations
    assert send.h.problems == ["bundle: subject Patient/p9 was never returned by an identifier search"]
    send.h.identifier_results[f"{SYSTEM}|9"] = [hospital.patient_resource(SYSTEM, "9", rid="p9")]
    assert send.post(stray)[0] == 400  # settable is not yet returned
    send.search("9")
    assert send.post(stray)[0] == 200


def _without(path):
    """A two-component pressure panel, or a plain entry, with one member removed."""
    panel = path[0] == "component"
    if panel:
        parts = [dict(code=coded(c, "150021"), valueQuantity=quantity(120)) for c in ("8480-6", "8462-4")]
        e = entry(1, code={"coding": [{"system": hospital.SYS_LOINC, "code": "85354-9"}]}, component=parts)
        del e["resource"]["valueQuantity"]
    else:
        e = entry(1)
    node = e["resource"]
    for key in path[:-1]:
        node = node[key]
    del node[path[-1]]
    return e


@pytest.mark.parametrize("path,why", [
    (("valueQuantity", "code"), "Observation: valueQuantity is not in UCUM"),
    (("component", 1, "code", "coding"), "component: needs a LOINC and an 11073 coding"),
    (("component", 1, "valueQuantity", "code"), "component: valueQuantity is not in UCUM"),
    (("component", 1), "needs its components"),
    (("component",), "needs its components"),
])
def test_missing_member_is_refused(send, path, why):
    assert send.post(transaction(_without(path)))[0] == 400
    assert not send.h.observations and why in send.h.problems[0]


def _request(**change):
    e = entry(1)
    e["request"].update(change)
    return e


@pytest.mark.parametrize("bad,why", [
    (_request(method="PUT"), "request PUT"),
    (_request(ifNoneExist=f"identifier={hospital.SYS_URI}|urn:uuid:00000000-0000-4000-8000-000000000001"),
     "ifNoneExist"),
    (entry(1, identifier=[]), "identifier of ifNoneExist"),
    (entry(1, status="preliminary"), "status"),
    (entry(1, category=[]), "vital-signs"),
    (entry(1, subject={"reference": "Patient?identifier=x"}), "subject"),
    (entry(1, effectiveDateTime="2026-12-23T10:42:00"), "offset"),
    (entry(1, device={}), "device.display"),
    (entry(1, code={"coding": [{"system": hospital.SYS_LOINC, "code": "59408-5"}]}), "11073"),
    (entry(1, valueQuantity=quantity("97")), "not a number"),
    (entry(1, valueQuantity={"value": 97, "unit": "%"}), "UCUM"),
    (entry(1, code=coded("85354-9", "1")), "no value of its own"),
    ({"request": {}}, "KeyError"),
])
def test_faulty_entry_stores_nothing(send, bad, why):
    status, reply = send.post(transaction(entry(2), bad))
    assert status == 400 and hospital.SERVER_TEXT in reply
    assert not send.h.observations and why in send.h.problems[0]


def test_a_send_nobody_checked_is_preliminary_and_says_so(send):
    said = [{"text": f"Sent automatically; {hospital.AUTOMATIC}."}]
    send.h.statuses = ("final", "preliminary")
    assert send.post(transaction(entry(1, status="preliminary", note=said)))[0] == 200
    for n, change in ((2, {"status": "preliminary"}), (3, {"note": said})):
        assert send.post(transaction(entry(n, **change)))[0] == 400
    assert len(send.h.observations) == 1 and len(send.h.problems) == 2


def test_two_patients_with_one_name(pki):
    f = Fhir(pki)
    try:
        f.sign_in("system/Patient.read")
        f.h.namesakes = [hospital.patient_resource(SYSTEM, v, rid=v, family="TWIN", birth=b)
                         for v, b in (("t1", "1970-01-01"), ("t2", "1970-01-01"), ("t3", "1971-01-01"))]

        def ids(query):
            status, body = f.request("GET", f"/fhir/r4/Patient?{query}")
            return [e["resource"]["id"] for e in json.loads(body)["entry"]] if status == 200 else status
        assert ids("family=twin&birthdate=1970-01-01") == ["t1", "t2"]
        assert ids("family=TWIN") == ["t1", "t2", "t3"]
        assert ids("family=TESTPERSON") == ["p1"] and ids("family=other") == 404
    finally:
        f.close()


def test_scripted_refusal_and_lost_reply(send):
    send.h.script = [422, 503, "drop"]
    body = transaction(entry(1))
    assert send.post(body)[0] == 422
    assert send.post(body)[0] == 503
    assert not send.h.observations
    with pytest.raises((http.client.RemoteDisconnected, ConnectionError, ssl.SSLEOFError)):
        send.post(body)
    assert len(send.h.observations) == 1
    assert statuses(send.post(body)[1]) == ["200"]
    assert len(send.h.observations) == 1 and len(send.h.bundles) == 4


def test_every_method_is_recorded(send):
    del send.h.seen[:]
    for method in ("PUT", "DELETE", "PATCH"):
        assert send.request(method, "/fhir/r4/Observation/1")[0] == 405
    assert send.request("POST", "/fhir/r4/Observation", b"{}")[0] == 404
    assert [(m, p) for m, p, _ in send.h.seen] == [
        ("PUT", "/fhir/r4/Observation/1"), ("DELETE", "/fhir/r4/Observation/1"),
        ("PATCH", "/fhir/r4/Observation/1"), ("POST", "/fhir/r4/Observation")]


# ── MLLP ────────────────────────────────────────────────────────────────────

def exchange(sock, message):
    sock.sendall(b"\x0b" + message + b"\x1c\r")
    buf = b""
    while not buf.endswith(b"\x1c\r"):
        got = sock.recv(4096)
        if not got:
            return None
        buf += got
    return buf[1:-2].decode()


def oru(control):
    return (f"MSH|^~\\&|NEXUSAI|DEVICE|EHR|HOSP|20261223||ORU^R01^ORU_R01|{control}|T|2.5.1\r"
            "PID|1||12345^^^HOSP^MR||M\u00fcller^Anna\r").encode()


def wait_for(cond):
    end = time.time() + 30
    while not cond() and time.time() < end:
        time.sleep(0.05)
    assert cond()


def test_results_server_answers_by_script(pki, stop):
    r = hospital.results_server(pki.server_pem, pki.client_pem, stop)
    r.script = ["AA", "AE", "AR", "CA", "wrong-id", "close"]
    got = []
    for i in range(7):
        with pki.connect(r.port) as s:
            got.append(exchange(s, oru(f"NX{i}")))
    for i, code in enumerate(("AA", "AE", "AR", "CA")):
        msa = got[i].split("\r")[1].split("|")
        assert msa[:3] == ["MSA", code, f"NX{i}"]
        assert (hospital.SERVER_TEXT in got[i]) == (code != "AA")
    assert "MSA|AA|NXWRONG" in got[4] and got[5] is None
    assert "MSA|AA|NX6\r" in got[6]  # script used up
    assert r.messages == [oru(f"NX{i}") for i in range(7)]
    assert r.connections == 7 and not r.problems


def test_results_server_answer_without_final_cr(pki, stop):
    r = hospital.results_server(pki.server_pem, pki.client_pem, stop)
    r.script = ["AA-no-cr"]
    with pki.connect(r.port) as s:
        assert exchange(s, oru("NX1")).endswith("\rMSA|AA|NX1")
    assert not r.problems


def test_results_server_breaks_the_connection(pki, stop):
    r = hospital.results_server(pki.server_pem, pki.client_pem, stop)
    r.script = ["reset"]
    with pki.connect(r.port) as s, pytest.raises(ConnectionResetError):
        exchange(s, oru("NX1"))
    assert r.messages == [oru("NX1")] and not r.problems


def test_results_server_silence_and_handshake_only(pki, stop):
    r = hospital.results_server(pki.server_pem, pki.client_pem, stop)
    r.script = ["silence"]
    with pki.connect(r.port) as s:
        s.settimeout(1.5)
        with pytest.raises(TimeoutError):
            exchange(s, oru("NX1"))
    with pki.connect(r.port):
        pass
    wait_for(lambda: r.connections == 2)
    assert r.messages == [oru("NX1")] and not r.problems


def test_results_server_requires_the_device_certificate(pki, stop):
    r = hospital.results_server(pki.server_pem, pki.client_pem, stop)
    with pytest.raises((ssl.SSLError, ConnectionError)):
        with pki.connect(r.port, client_cert=False) as s:  # TLS 1.3: refused after the client's side is done
            assert exchange(s, oru("NX1")) is not None
    wait_for(lambda: r.problems)
    assert not r.messages and not r.connections


def test_pdq_answers_by_patient_id(pki, stop):
    h = hospital.Hospital()
    port = hospital.pdq_server(h, pki.server_pem, pki.client_pem, stop)
    h.pdq = {
        "none": [],
        "one": [hospital.pid_segment("one", oid="1.2.3")],
        "two": [hospital.pid_segment("two"), hospital.pid_segment("two", given="OTHER")],  # both PID|1 as written
        "other": [hospital.pid_segment("other", authority="ELSEWHERE")],
        "born": [hospital.pid_segment("born", birth="19810202")],
    }

    def ask(params):
        query = (f"MSH|^~\\&|NEXUSAI|DEVICE|MPI|HOSP|20261223||QBP^Q22^QBP_Q21|C1|P|2.5\r"
                 f"QPD|IHE PDQ Query|C1|{params}\rRCP|I|10^RD\r").encode()
        with pki.connect(port) as s:
            segs = exchange(s, query).strip("\r").split("\r")
        qak = next(x for x in segs if x.startswith("QAK|")).split("|")[2]
        return qak, [x for x in segs if x.startswith("PID|")]

    for pid, want in h.pdq.items():
        numbered = [f"PID|{i}|{p.split('|', 2)[2]}" for i, p in enumerate(want, 1)]
        assert ask(f"@PID.3.1^{pid}") == ("OK" if want else "NF", numbered), pid
    assert [p.split("|")[1] for p in ask("@PID.3.1^two")[1]] == ["1", "2"]
    assert "&1.2.3&ISO^MR" in h.pdq["one"][0]
    # Unlisted IDs: what test-medical-remote relies on.
    assert ask("@PID.5.1.1^TESTPERSON") == ("OK", [hospital.pid_segment("MRN-77")])
    assert ask("@PID.3.1^nobody") == ("NF", [])
    assert h.queries[-1] == ["MSH", "QPD", "RCP", "QBP^Q22^QBP_Q21", "@PID.3.1^nobody"]
    assert not h.problems


def test_certificate_fingerprint():
    key = ec.generate_private_key(ec.SECP256R1())
    cert = hospital.make_cert("x", key)
    der = cert.public_bytes(serialization.Encoding.DER)
    assert hospital.fingerprint(cert) == hashlib.sha256(der).hexdigest()
