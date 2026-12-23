#!/usr/bin/env python3
"""Host-side mTLS client suites for the four NexusAI medical listeners.

Exercises, against a kernel booted in QEMU with slirp hostfwd:

  FHIR (HTTPS, 8443)   GET /fhir/metadata and /fhir/DeviceDefinition with the
                       pinned client cert (expect HTTP 200 + resourceType),
                       plus the negative check: same GET WITHOUT a client
                       certificate must return HTTP 401 (mTLS is enforced at
                       the application layer; the TLS 1.3 handshake completes
                       but fhir.rs/https.rs reject the anonymous request).
  MLLP (2575)          MLLP-framed HL7 ORU^R01 (fuzz corpus seed) → framed
                       ACK whose MSA-1 is AA.
  DICOM (11112)        A-ASSOCIATE-RQ (Verification SOP Class, Implicit VR
                       LE; fuzz corpus seed) → A-ASSOCIATE-AC, P-DATA-TF
                       C-ECHO-RQ → P-DATA-TF C-ECHO-RSP (command 0x8030,
                       status 0x0000), A-RELEASE-RQ → A-RELEASE-RP.
  IEEE 11073 (11073)   AARQ → AARE(accepted), confirmed scan-report PRST →
                       RORS, RLRQ → RLRE.  APDUs are built here byte-for-byte
                       per the kernel builders in src/kernel/ieee11073.rs.

Stdlib only (ssl + socket).  The server presents a self-signed Ed25519 cert
provisioned by provision.py; clients verify the server certificate against the provisioned identity cert passed via --server-cert (KEYS-5) and the device verifies the client pin + CertificateVerify.

Requires an OpenSSL-backed Python (Ed25519 + TLS 1.3 ChaCha20-Poly1305);
macOS system Python (/usr/bin/python3, LibreSSL) will not work reliably and
is refused up front.
"""

from __future__ import annotations

import argparse
import os
import socket
import ssl
import struct
import sys
import time
import pathlib

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_STATE_DIR = REPO_ROOT / ".state" / "medical_test_env"
# KEYS-5 (2026-09-29, [security-crypto-trust-v01]): when set, clients verify
# the device certificate against this provisioned identity cert and OpenSSL
# checks the server CertificateVerify against it.  Before this the suites ran
# with CERT_NONE and could not notice a server signing with a key its
# certificate did not contain.
SERVER_CERT: pathlib.Path | None = None

HL7_SEED = REPO_ROOT / "fuzz" / "corpus" / "hl7_parser" / "seed_oru_r01.bin"
DICOM_ASSOCIATE_RQ = (
    REPO_ROOT / "fuzz" / "corpus" / "dicom_parser" / "seed_associate_rq.bin"
)
DICOM_CECHO_PDATA = (
    REPO_ROOT / "fuzz" / "corpus" / "dicom_parser" / "seed_pdata_cecho.bin"
)

CONNECT_TIMEOUT = 15.0

# MLLP framing (mllp.rs).
MLLP_SB = 0x0B
MLLP_EB = 0x1C
MLLP_CR = 0x0D

# DICOM ULP PDU types (PS3.8 §9.3).
PDU_A_ASSOCIATE_AC = 0x02
PDU_P_DATA_TF = 0x04
PDU_A_RELEASE_RP = 0x06
A_RELEASE_RQ = bytes([0x05, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00])
DICOM_CMD_C_ECHO_RSP = 0x8030
DICOM_STATUS_SUCCESS = 0x0000

# IEEE 11073-20601 APDU choices (ieee11073.rs ApduChoice).
APDU_AARQ = 0xE200
APDU_AARE = 0xE300
APDU_RLRQ = 0xE400
APDU_RLRE = 0xE500
APDU_PRST = 0xE700
# Association header (ieee11073.rs parse_aarq wire layout).
ASSOC_VERSION_1 = 0x80000000
DATA_PROTO_ID_20601 = 0x5079
# DataApdu choices / results (ieee11073.rs).
# 2026-12-12: the wire follows the 20601 layout (choices 0x0100/0x0101,
# DataProtoList with its length, PRST as an OCTET STRING); the kernel's
# compact scan report moved to a private event type.
ROIV_CMIP_CONFIRMED_EVENT_REPORT = 0x0101
RORS_CMIP_CONFIRMED_EVENT_REPORT = 0x0201
AARE_ACCEPTED = 0x0000
AARE_ACCEPTED_UNKNOWN_CONFIG = 0x0003
MDC_NOTI_CONFIG = 0x0D1C
NX_NOTI_SCAN_REPORT_COMPACT = 0xF001
# dev-config-id of an agent that reports in the compact form (ieee11073.rs).
NX_CONFIG_COMPACT = 0x4E58
MDC_PRESS_BLD_NONINV_SYS = 18_949  # 0x4A05
MDC_PRESS_BLD_NONINV_DIA = 18_950  # 0x4A06
MDC_DIM_MMHG = 3_872  # 0x0F20


class CheckFailed(Exception):
    pass


class Suite:
    def __init__(self, name: str) -> None:
        self.name = name
        self.failures: list[str] = []

    def check(self, label: str, condition: bool, detail: str = "") -> None:
        if condition:
            print(f"  [PASS] {label}")
        else:
            msg = f"{label}" + (f" — {detail}" if detail else "")
            print(f"  [FAIL] {msg}")
            self.failures.append(msg)


# ─── Common TLS helpers ──────────────────────────────────────────────────────


def make_ctx(client_cert: pathlib.Path | None, client_key: pathlib.Path | None) -> ssl.SSLContext:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    if SERVER_CERT is not None:
        ctx.verify_mode = ssl.CERT_REQUIRED
        ctx.load_verify_locations(cafile=str(SERVER_CERT))
        # Python 3.13+ may enable X509_STRICT, which rejects extension-less
        # self-signed test anchors; the anchor is pinned byte-for-byte here.
        ctx.verify_flags &= ~getattr(ssl, "VERIFY_X509_STRICT", 0)
    else:
        ctx.verify_mode = ssl.CERT_NONE
    # The device speaks TLS 1.3 only (ChaCha20-Poly1305 / X25519 / Ed25519).
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.maximum_version = ssl.TLSVersion.TLSv1_3
    if client_cert is not None:
        ctx.load_cert_chain(certfile=str(client_cert), keyfile=str(client_key))
    return ctx


def connect(host: str, port: int, ctx: ssl.SSLContext) -> ssl.SSLSocket:
    raw = socket.create_connection((host, port), timeout=CONNECT_TIMEOUT)
    tls = ctx.wrap_socket(raw, server_hostname="nexusai-device")
    tls.settimeout(CONNECT_TIMEOUT)
    return tls


def recvn(sock: ssl.SSLSocket, n: int) -> bytes:
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise CheckFailed(f"connection closed after {len(buf)}/{n} bytes")
        buf += chunk
    return buf


# ─── FHIR (HTTPS :8443) ──────────────────────────────────────────────────────


def fhir_get(
    host: str, port: int, path: str, ctx: ssl.SSLContext, post: bytes | None = None,
    content_type: str = "application/fhir+json",
) -> tuple[str, bytes]:
    """GET `path`, or POST `post` to it as `content_type`."""
    with connect(host, port, ctx) as tls:
        if post is None:
            head = f"GET {path} HTTP/1.1\r\n"
            extra = ""
        else:
            head = f"POST {path} HTTP/1.1\r\n"
            extra = (
                f"Content-Type: {content_type}\r\n"
                f"Content-Length: {len(post)}\r\n"
            )
        request = (
            head
            + f"Host: {host}:{port}\r\n"
            + "Accept: application/fhir+json\r\n"
            + extra
            + "Connection: close\r\n"
            + "\r\n"
        ).encode("ascii") + (post or b"")
        tls.sendall(request)
        # Read until the response is COMPLETE (headers + Content-Length
        # body).  Reading until EOF is wrong here: the kernel keeps the
        # socket open after answering, so an EOF-wait spins into the socket
        # timeout and throws away a perfectly good 200 (2026-09-12).
        buf = b""
        while True:
            header_end = buf.find(b"\r\n\r\n")
            if header_end != -1:
                headers = buf[:header_end].decode("latin-1", "replace")
                content_length = 0
                for line in headers.split("\r\n")[1:]:
                    if line.lower().startswith("content-length:"):
                        content_length = int(line.split(":", 1)[1].strip())
                if len(buf) - (header_end + 4) >= content_length:
                    break
            try:
                chunk = tls.recv(4096)
            except socket.timeout:
                if buf:
                    break  # return what we have; the checks judge content
                raise
            except ssl.SSLError:
                break
            if not chunk:
                break
            buf += chunk
    status_line = buf.split(b"\r\n", 1)[0].decode("latin-1", "replace") if buf else ""
    return status_line, buf


def suite_fhir(host: str, port: int, cert: pathlib.Path, key: pathlib.Path) -> Suite:
    suite = Suite("FHIR/HTTPS")
    print(f"== FHIR/HTTPS mTLS suite (port {port}) ==")
    ctx = make_ctx(cert, key)
    for path in ("/fhir/metadata", "/fhir/DeviceDefinition"):
        try:
            status, body = fhir_get(host, port, path, ctx)
            suite.check(
                f"GET {path} with pinned client cert → HTTP 200",
                " 200 " in status,
                f"got status line: {status!r}",
            )
            suite.check(
                f"GET {path} body carries FHIR resourceType JSON",
                b'"resourceType"' in body,
            )
        except (OSError, ssl.SSLError, CheckFailed) as exc:
            suite.check(f"GET {path} completed", False, str(exc))

    # Profile + $validate (2026-12-12): the device serves its own profile,
    # its own DeviceDefinition passes it over the wire, and a broken one
    # comes back as a 200 OperationOutcome with errors.
    validate_path = "/fhir/DeviceDefinition/$validate"
    try:
        status, body = fhir_get(
            host, port, "/fhir/StructureDefinition/nexusai-device-definition", ctx
        )
        suite.check(
            "GET the device definition profile → HTTP 200 StructureDefinition",
            " 200 " in status and b'"resourceType": "StructureDefinition"' in body,
            f"got status line: {status!r}",
        )
        status, body = fhir_get(host, port, "/fhir/DeviceDefinition/devdef-nexusai-001", ctx)
        own = body.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in body else b""
        suite.check(
            "GET the DeviceDefinition by id → HTTP 200, declares its profile",
            " 200 " in status and b'"meta":{"profile":[' in own,
            f"got status line: {status!r}",
        )
        status, body = fhir_get(host, port, validate_path, ctx, post=own)
        suite.check(
            "POST $validate with the device's own resource → 200, no errors",
            " 200 " in status
            and b'"resourceType":"OperationOutcome"' in body
            and b'"severity":"error"' not in body,
            f"got status line: {status!r}",
        )
        broken = b'{"resourceType":"DeviceDefinition","id":"x","modelNumber":"m"}'
        status, body = fhir_get(host, port, validate_path, ctx, post=broken)
        suite.check(
            "POST $validate with a broken resource → 200 with error issues",
            " 200 " in status and b'"severity":"error"' in body,
            f"got status line: {status!r}",
        )
        status, body = fhir_get(host, port, validate_path, ctx, post=b"not json")
        suite.check(
            "POST $validate with a non-JSON body → HTTP 400",
            " 400 " in status,
            f"got status line: {status!r}",
        )
    except (OSError, ssl.SSLError, CheckFailed, IndexError) as exc:
        suite.check("profile and $validate requests completed", False, str(exc))

    # Negative: no client certificate → TLS handshake completes but the
    # route gate (https.rs require_mtls) must answer 401.
    try:
        anon_ctx = make_ctx(None, None)
        status, _ = fhir_get(host, port, validate_path, anon_ctx, post=b"{}")
        suite.check(
            "POST $validate WITHOUT client cert → HTTP 401",
            " 401 " in status,
            f"got status line: {status!r}",
        )
    except (OSError, ssl.SSLError, CheckFailed) as exc:
        suite.check("anonymous POST $validate completed", False, str(exc))
    try:
        anon_ctx = make_ctx(None, None)
        status, _ = fhir_get(host, port, "/fhir/metadata", anon_ctx)
        suite.check(
            "GET /fhir/metadata WITHOUT client cert → HTTP 401",
            " 401 " in status,
            f"got status line: {status!r}",
        )
    except (OSError, ssl.SSLError, CheckFailed) as exc:
        suite.check("anonymous GET /fhir/metadata completed", False, str(exc))
    # KEYS-12 (2026-09-29, [security-crypto-trust-12]): ALPN on the HTTPS
    # listener — http/1.1 must be echoed; an h2-only offer must be refused
    # with no_application_protocol (RFC 7301 §3.2).
    try:
        alpn_ctx = make_ctx(cert, key)
        alpn_ctx.set_alpn_protocols(["http/1.1"])
        with connect(host, port, alpn_ctx) as tls:
            suite.check(
                "ALPN http/1.1 negotiated on the HTTPS listener",
                tls.selected_alpn_protocol() == "http/1.1",
                f"got {tls.selected_alpn_protocol()!r}",
            )
    except (OSError, ssl.SSLError) as exc:
        suite.check("ALPN http/1.1 handshake completed", False, str(exc))
    try:
        h2_ctx = make_ctx(cert, key)
        h2_ctx.set_alpn_protocols(["h2"])
        with connect(host, port, h2_ctx) as tls:
            suite.check(
                "ALPN h2-only offer refused on the HTTPS listener",
                False,
                f"handshake succeeded, alpn={tls.selected_alpn_protocol()!r}",
            )
    except ssl.SSLError as exc:
        suite.check(
            "ALPN h2-only offer refused with no_application_protocol",
            "no application protocol" in str(exc).lower()
            or "no_application_protocol" in str(exc).lower(),
            str(exc),
        )
    except OSError as exc:
        suite.check("ALPN h2-only offer refused", False, str(exc))
    fhir_transport_checks(suite, host, port, cert, key)
    return suite


# ─── MLLP (HL7 :2575) ────────────────────────────────────────────────────────


def suite_mllp(host: str, port: int, cert: pathlib.Path, key: pathlib.Path) -> Suite:
    suite = Suite("MLLP/HL7")
    print(f"== MLLP/HL7 mTLS suite (port {port}) ==")
    message = HL7_SEED.read_bytes()
    framed = bytes([MLLP_SB]) + message + bytes([MLLP_EB, MLLP_CR])
    try:
        with connect(host, port, make_ctx(cert, key)) as tls:
            tls.sendall(framed)
            reply = b""
            # Read until a complete SB..EB+CR frame arrives.
            while not reply.endswith(bytes([MLLP_EB, MLLP_CR])):
                chunk = tls.recv(4096)
                if not chunk:
                    break
                reply += chunk
    except (OSError, ssl.SSLError) as exc:
        suite.check("MLLP exchange completed", False, str(exc))
        return suite

    suite.check(
        "ACK is MLLP-framed (SB … EB CR)",
        len(reply) >= 4
        and reply[0] == MLLP_SB
        and reply[-2] == MLLP_EB
        and reply[-1] == MLLP_CR,
        f"first/last bytes: {reply[:1].hex()} {reply[-2:].hex() if reply else ''}",
    )
    payload = reply[1:-2] if len(reply) >= 4 else b""
    suite.check("ACK carries an MSH segment", payload.startswith(b"MSH"))
    suite.check(
        "ACK MSA-1 is AA (application accept)",
        b"MSA|AA" in payload,
        f"payload head: {payload[:80]!r}",
    )

    # 2026-12-22: a fast sender's backlog passed the TLS plaintext cap and the
    # device ended the session with a fatal internal_error.  The answer is AE
    # (no PID in it); what counts is that there is one.
    big = b"MSH|^~\\&|E2E|LAB|NX|WARD|20261222||ORU^R01|BIG|P|2.5\rNTE|1||" + b"A" * (1024 * 1024) + b"\r"
    for i in range(1, 4):
        try:
            payload, detail = mllp_send(host, port, make_ctx(cert, key), big), ""
        except (OSError, ssl.SSLError) as exc:
            payload, detail = b"", str(exc)
        suite.check(f"1 MiB message {i}/3 is answered", b"|BIG" in payload, detail or repr(payload[:80]))

    # 2026-12-22: a message right behind another one was lost unanswered.
    def frame(ctrl: str, pad: int = 0) -> bytes:
        text = f"MSH|^~\\&|E2E|LAB|NX|WARD|20261222||ZZZ^Z01|{ctrl}|P|2.5\rNTE|1||{'A' * pad}\r"
        return bytes([MLLP_SB]) + text.encode("ascii") + bytes([MLLP_EB, MLLP_CR])

    for name, pads in (
        ("3 messages in one write", [0] * 3),
        ("500 small messages without waiting", [0] * 500),
        ("a 1 MiB message with 2 small ones behind it", [1 << 20, 0, 0]),
    ):
        sent = [f"Q{len(pads)}N{i}" for i in range(len(pads))]
        got: list[str] = []
        detail = ""
        try:
            with connect(host, port, make_ctx(cert, key)) as tls:
                tls.sendall(b"".join(frame(c, n) for c, n in zip(sent, pads)))
                buf = b""
                while len(got) < len(sent):
                    chunk = tls.recv(65_536)
                    if not chunk:
                        break
                    *acks, buf = (buf + chunk).split(bytes([MLLP_EB, MLLP_CR]))
                    got += [a.split(b"\rMSA|", 1)[-1].split(b"|")[1].strip().decode("ascii") for a in acks]
        except (OSError, ssl.SSLError, IndexError) as exc:
            detail = str(exc)
        suite.check(f"{name}: all answered, in order", got == sent, f"{len(got)} of {len(sent)} {detail}")

    # 2026-12-22: a message over the 4 MiB limit got no answer at all.
    try:
        with connect(host, port, make_ctx(cert, key)) as tls:
            tls.settimeout(60)
            tls.sendall(frame("HUGE", 5 << 20) + frame("AFTER"))
            buf = b""
            while buf.count(bytes([MLLP_EB, MLLP_CR])) < 2 and (chunk := tls.recv(65_536)):
                buf += chunk
        refused, after = buf.find(b"MSA|AR|HUGE|Message too large"), buf.find(b"|AFTER")
        suite.check("5 MiB message: AR / Message too large", refused >= 0, repr(buf[:160]))
        suite.check("the message behind it is answered on the same connection", after > refused >= 0)
    except (OSError, ssl.SSLError) as exc:
        suite.check("5 MiB message exchange completed", False, str(exc))
    return suite


# ─── Patient data over FHIR (US Core shaped; needs the MLLP listener) ────────


def mllp_send(host: str, port: int, ctx: ssl.SSLContext, message: bytes) -> bytes:
    """Send one HL7 message MLLP-framed and return the ACK payload."""
    with connect(host, port, ctx) as tls:
        tls.sendall(bytes([MLLP_SB]) + message + bytes([MLLP_EB, MLLP_CR]))
        reply = b""
        while not reply.endswith(bytes([MLLP_EB, MLLP_CR])):
            chunk = tls.recv(4096)
            if not chunk:
                break
            reply += chunk
    return reply[1:-2] if len(reply) >= 4 else b""


def suite_hl7_types(
    host: str, fhir_port: int, mllp_port: int, cert: pathlib.Path, key: pathlib.Path
) -> Suite:
    """Every processed HL7 message type against the running kernel, its effect
    read back over FHIR; then the refusals and a full store (2026-12-23).
    Runs last: it pushes the earlier suites' records out.  Synthetic data."""
    suite = Suite("HL7 types")
    print(f"== HL7 message types suite (ports {mllp_port} -> {fhir_port}) ==")
    ctx = make_ctx(cert, key)
    run = os.urandom(3).hex().upper()
    mrn, visit, seq = f"T{run}", f"V{run}", 0

    def send(tls, mtype: str, body: str) -> str:
        """One message on an open session; the ACK's MSA segment."""
        nonlocal seq
        seq += 1
        msg = f"MSH|^~\\&|TYPES|LAB|NX|WARD|20261223||{mtype}|{run}{seq}|P|2.5.1\r{body}"
        tls.sendall(bytes([MLLP_SB]) + msg.encode("ascii") + bytes([MLLP_EB, MLLP_CR]))
        buf = b""
        while not buf.endswith(bytes([MLLP_EB, MLLP_CR])):
            chunk = tls.recv(4096)
            if not chunk:
                raise OSError("closed without an ACK")
            buf += chunk
        msa = next((x for x in buf[1:-2].decode("ascii").split("\r") if x.startswith("MSA|")), "")
        return msa if f"|{run}{seq}" in msa else f"wrong control id: {msa}"

    def search(path: str) -> tuple[int, list]:
        doc = http_json(fhir_get(host, fhir_port, path, ctx)[1]) or {}
        return doc.get("total", -1), [
            e["resource"] for e in doc.get("entry", []) if e.get("search", {}).get("mode") == "match"
        ]

    def pid(family: str = "Typetest") -> str:
        return f"PID|1||{mrn}^^^E2EHOSP^MR||{family}^Synthetic||19700101|F\r"

    def pv1(cls: str, place: str) -> str:
        return f"PV1|1|{cls}|{place}{'|' * 16}{visit}\r"

    ok = "MSA|AA|"
    try:
        with connect(host, mllp_port, ctx) as tls:
            tls.settimeout(60)
            first = send(tls, "ADT^A04", pid() + pv1("O", "ER^1^A"))
            _, pats = search(f"/fhir/Patient?identifier={mrn}")
            suite.check("ADT^A04 registers the patient", first.startswith(ok) and len(pats) == 1, first)
            if not pats:
                return suite
            who = pats[0]["id"]

            # event, class, place, family name -> status, class, room (None = no stay)
            steps = [
                ("A04", "O", "ER^1^A", "Typetest", ("in-progress", "AMB", "ER")),
                ("A06", "I", "ER^1^A", "Typetest", ("in-progress", "IMP", "ER")),
                ("A07", "O", "ER^1^A", "Typetest", ("in-progress", "AMB", "ER")),
                ("A01", "I", "ICU^1^A", "Typetest", ("in-progress", "IMP", "ICU")),
                ("A02", "I", "WARD^2^B", "Typetest", ("in-progress", "IMP", "WARD")),
                ("A12", "I", "ICU^1^A", "Typetest", ("in-progress", "IMP", "ICU")),
                ("A08", "I", "ICU^1^A", "Renamed", ("in-progress", "IMP", "ICU")),
                ("A03", "I", "ICU^1^A", "Renamed", ("finished", "IMP", "ICU")),
                ("A13", "I", "ICU^1^A", "Renamed", ("in-progress", "IMP", "ICU")),
                ("A11", "I", "ICU^1^A", "Renamed", None),
            ]
            for event, cls, place, family, want in steps:
                msa = send(tls, f"ADT^{event}", f"EVN|{event}|20261223\r" + pid(family) + pv1(cls, place))
                _, encs = search(f"/fhir/Encounter?patient={who}")
                got = [
                    (e["status"], e["class"]["code"], e["location"][0]["location"]["display"].split("/")[0].split(" ")[0])
                    for e in encs
                ]
                suite.check(
                    f"ADT^{event}: AA and the stay is {want or 'gone'}",
                    msa.startswith(ok) and got == ([want] if want else []),
                    f"{msa} {got}",
                )
                if event == "A08":
                    _, pats = search(f"/fhir/Patient?identifier={mrn}")
                    names = [p["name"][0]["family"] for p in pats]
                    suite.check("ADT^A08: the new name is served", names == ["Renamed"], repr(names))

            for n, mtype in enumerate(("ORM^O01", "OML^O21", "OMG^O19", "OMI^O23"), 1):
                msa = send(
                    tls, mtype, pid() + f"ORC|NW|PL{run}{n}\rOBR|1|PL{run}{n}||2345-7^Glucose^LN\r"
                )
                total, _ = search(f"/fhir/ServiceRequest?patient={who}")
                suite.check(f"{mtype}: AA and the order is served", msa.startswith(ok) and total == n, f"{msa} {total}")
            for n, mtype in enumerate(("ORU^R01", "ORU^R30", "ORU^R31", "ORU^R32"), 1):
                msa = send(
                    tls, mtype, pid() + f"OBR|1|||2345-7^Glucose^LN\rOBX|1|NM|2345-7^Glucose^LN||{n}.5|mmol/L|||||F\r"
                )
                total, obs = search(f"/fhir/Observation?patient={who}")
                values = sorted(o["valueQuantity"]["value"] for o in obs)
                suite.check(
                    f"{mtype}: AA and the value is served",
                    msa.startswith(ok) and values == [i + 0.5 for i in range(1, n + 1)],
                    f"{msa} {values}",
                )

            for mtype in ("ADT^A05", "SIU^S12"):
                msa = send(tls, mtype, pid() + pv1("I", "ICU^9^Z"))
                total, _ = search(f"/fhir/Encounter?patient={who}")
                suite.check(
                    f"{mtype}: AA says it was not processed, nothing is kept",
                    msa.startswith(ok) and "Message type not processed" in msa and total == 0,
                    f"{msa} {total}",
                )
            obx = "OBX|1|NM|2345-7^Glucose^LN||1|mmol/L|||||F\r"
            obr = "OBR|1|||2345-7^Glucose^LN\r"
            for name, body, want in (
                ("no OBR", pid() + obx, "MSA|AE|"),
                ("257 OBX", pid() + obr + obx * 257, "MSA|AR|"),
            ):
                msa = send(tls, "ORU^R01", body)
                total, _ = search(f"/fhir/Observation?patient={who}")
                suite.check(f"ORU^R01 with {name}: {want[4:6]}, nothing is kept", msa.startswith(want) and total == 4, f"{msa} {total}")

            # Fill every list past its end: 260 beds, 320 orders, 1280 results.
            t0, bad = time.monotonic(), []
            batch = [
                ("ADT^A01", f"PID|1||F{run}{i}^^^E2EHOSP^MR||Fill^F{i}\rPV1|1|I|FILL^{i}^A\r") for i in range(260)
            ]
            batch += [
                ("ORM^O01", pid() + "".join(f"ORC|NW|F{m}N{i}\rOBR|1|F{m}N{i}||2345-7^Glucose^LN\r" for i in range(64)))
                for m in range(5)
            ]
            batch += [("ORU^R01", pid() + obr + obx * 256)] * 5
            for mtype, body in batch:
                msa = send(tls, mtype, body)
                if not msa.startswith(ok):
                    bad.append(msa)
            suite.check(f"{len(batch)} messages that overfill the lists: all AA", not bad, repr(bad[:2]))
            print(f"  (filled in {time.monotonic() - t0:.1f} s)")
        for path, want in (
            ("/fhir/Encounter?status=in-progress", 256),
            ("/fhir/ServiceRequest", 256),
            (f"/fhir/Observation?patient={who}", 1024),
        ):
            t0 = time.monotonic()
            total, _ = search(path)
            took = time.monotonic() - t0
            suite.check(f"{path.split('?')[0]}: the newest {want} are kept and served", total == want, f"{total}")
            print(f"  (answered in {took:.1f} s)")
    except (OSError, ssl.SSLError, KeyError, IndexError) as exc:
        suite.check("HL7 types exchange completed", False, f"{type(exc).__name__} {exc}")
    return suite


def http_json(raw: bytes):
    """The JSON body of an HTTP response, or None."""
    import json

    _, _, body = raw.partition(b"\r\n\r\n")
    try:
        return json.loads(body.decode("utf-8"))
    except (ValueError, UnicodeDecodeError):
        return None


def suite_fhir_patient_data(
    host: str,
    fhir_port: int,
    mllp_port: int,
    cert: pathlib.Path,
    key: pathlib.Path,
    state: pathlib.Path,
) -> Suite:
    """An ADT admit, an order and a result go in over MLLP; the same data is
    read back as US Core shaped FHIR resources by a client holding the
    patient-data scope, and refused to one that does not.  Synthetic data."""
    suite = Suite("FHIR/patient-data")
    print(f"== FHIR patient data suite (ports {mllp_port} -> {fhir_port}) ==")
    ctx = make_ctx(cert, key)
    run = os.urandom(3).hex().upper()  # a fresh control id per run: no duplicate drop
    mrn = f"E2E{run}"
    msh = lambda mtype, n: f"MSH|^~\\&|E2E|LAB|NX|WARD|20261212||{mtype}|{run}{n}|P|2.5\r"
    messages = [
        msh("ADT^A01", 1)
        + f"EVN|A01|20261212\rPID|1||{mrn}^^^E2EHOSP^MR||Testpatient^Synthetic||19700101|F\r"
        + "PV1|1|I|ICU^1^A^MAIN||||||||||||||||V1\r",
        msh("ORM^O01", 2)
        + f"PID|1||{mrn}^^^E2EHOSP^MR\rORC|NW|PL{run}|FL{run}\r"
        + f"OBR|1|PL{run}|FL{run}|2345-7^Glucose^LN\r",
        msh("ORU^R01", 3)
        + f"PID|1||{mrn}^^^E2EHOSP^MR\rOBR|1|PL{run}|FL{run}|2345-7^Glucose^LN\r"
        + "OBX|1|NM|2345-7^Glucose^LN||5.4|mmol/L|3.9-5.6|N|||F|||20261212093000+0100\r"
        + "OBX|2|ST|E2ELOCAL^Comment^L||free text||||||F\r",
    ]
    try:
        for i, m in enumerate(messages, 1):
            ack = mllp_send(host, mllp_port, ctx, m.encode("ascii"))
            suite.check(f"HL7 message {i} of {len(messages)} acknowledged AA", b"MSA|AA" in ack, repr(ack[:60]))
    except (OSError, ssl.SSLError) as exc:
        suite.check("HL7 messages sent", False, str(exc))
        return suite

    def get(path: str, post: bytes | None = None, with_ctx: ssl.SSLContext = ctx):
        status, raw = fhir_get(host, fhir_port, path, with_ctx, post)
        return status, http_json(raw), raw

    def entries(doc) -> list:
        return [e.get("resource", {}) for e in (doc or {}).get("entry", [])]

    def profile(res) -> str:
        return ((res.get("meta") or {}).get("profile") or [""])[0]

    try:
        status, doc, raw = get(f"/fhir/Patient?identifier={mrn}")
        pats = entries(doc)
        suite.check("Patient search by identifier -> 200, one match", " 200" in status and len(pats) == 1, status)
        if len(pats) != 1:
            return suite
        pat = pats[0]
        pid = pat.get("id", "")
        suite.check(
            "Patient declares the US Core patient profile, name and gender",
            profile(pat).endswith("/us-core-patient")
            and pat.get("gender") == "female"
            and pat.get("name", [{}])[0].get("family") == "Testpatient"
            and pat.get("birthDate") == "1970-01-01",
            repr(pat)[:160],
        )
        suite.check("patient data is served Cache-Control: no-store", b"no-store" in raw.partition(b"\r\n\r\n")[0])

        base = f"https://{host}:{fhir_port}/fhir"
        suite.check(
            "a search entry names itself with an absolute fullUrl",
            doc["entry"][0].get("fullUrl") == f"{base}/Patient/{pid}",
            repr(doc["entry"][0].get("fullUrl")),
        )
        status, doc, _ = get("/fhir/Patient?name=testpat&gender=female&birthdate=1970-01-01")
        suite.check("Patient search name+gender+birthdate -> finds it", pid in [p.get("id") for p in entries(doc)], status)
        for kind, form in (
            ("Patient", f"identifier={mrn}"),
            ("Encounter", f"patient={pid}"),
            ("Observation", f"patient={pid}&category=laboratory&date=ge2026-12-12"),
            ("ServiceRequest", f"patient={pid}"),
        ):
            status, raw = fhir_get(
                host, fhir_port, f"/fhir/{kind}/_search", ctx, form.encode(), "application/x-www-form-urlencoded"
            )
            found = entries(http_json(raw))
            suite.check(f"POST {kind}/_search -> 200, one match", " 200" in status and len(found) == 1, f"{status} {len(found)}")

        status, doc, _ = get(f"/fhir/Patient/{pid}")
        suite.check("Patient read by id -> 200, same resource", " 200" in status and (doc or {}).get("id") == pid, status)

        status, doc, _ = get(f"/fhir/Encounter?patient={pid}")
        encs = entries(doc)
        suite.check(
            "Encounter search by patient -> one in-progress inpatient stay",
            len(encs) == 1
            and encs[0].get("status") == "in-progress"
            and encs[0].get("class", {}).get("code") == "IMP"
            and profile(encs[0]).endswith("/us-core-encounter"),
            repr(encs)[:160],
        )

        status, doc, _ = get(f"/fhir/Observation?patient={pid}&category=laboratory")
        labs = entries(doc)
        ok = (
            len(labs) == 1
            and profile(labs[0]).endswith("/us-core-observation-lab")
            and labs[0].get("valueQuantity", {}).get("value") == 5.4
            and labs[0].get("subject", {}).get("reference") == f"Patient/{pid}"
            and labs[0].get("effectiveDateTime") == "2026-12-12T09:30:00+01:00"
        )
        suite.check("Observation search patient+category=laboratory -> the LOINC result", ok, repr(labs)[:200])

        status, doc, _ = get(f"/fhir/Observation?patient=Patient/{pid}")
        both = entries(doc)
        suite.check(
            "Observation search by patient -> both results, the local-coded one claims no profile",
            len(both) == 2 and sum(1 for o in both if not profile(o)) == 1,
            f"{len(both)} entries",
        )

        status, doc, _ = get(f"/fhir/ServiceRequest?patient={pid}&code=http://loinc.org%7C2345-7")
        reqs = entries(doc)
        suite.check(
            "ServiceRequest search patient+code -> the order, US Core profile",
            len(reqs) == 1 and reqs[0].get("intent") == "order" and profile(reqs[0]).endswith("/us-core-servicerequest"),
            repr(reqs)[:160],
        )

        if labs:
            import json

            status, doc, _ = get("/fhir/Observation/$validate", json.dumps(labs[0]).encode())
            issue = ((doc or {}).get("issue") or [{}])[0]
            suite.check(
                "the served lab Observation passes Observation/$validate",
                " 200" in status and issue.get("severity") == "information",
                f"{status} {issue}",
            )
            broken = dict(labs[0])
            broken.pop("subject", None)
            status, doc, raw = get("/fhir/Observation/$validate", json.dumps(broken).encode())
            sev = [i.get("severity") for i in (doc or {}).get("issue", [])]
            suite.check(
                "the same Observation without a subject -> 200 with an error issue, nothing echoed",
                " 200" in status and "error" in sev and mrn.encode() not in raw and b"5.4" not in raw,
                f"{status} {sev}",
            )

        status, doc, _ = get(f"/fhir/Observation?patient={pid}&_nosuch=1")
        suite.check(
            "an unsupported search parameter is refused (400), not ignored",
            " 400" in status and (doc or {}).get("resourceType") == "OperationOutcome",
            status,
        )
        status, _, _ = get("/fhir/Patient/p-0000000000000000")
        suite.check("read of an unknown id -> 404", " 404" in status, status)

        status, doc, _ = get("/fhir/metadata")
        types = {r.get("type") for r in ((doc or {}).get("rest") or [{}])[0].get("resource", [])}
        suite.check(
            "CapabilityStatement lists the nine patient-data types",
            {"Patient", "Encounter", "Observation", "ServiceRequest", "Practitioner", "Organization",
             "Location", "Specimen", "Provenance"} <= types,
            repr(sorted(t for t in types if t)),
        )
        suite.check(
            "CapabilityStatement names the US Core server statement",
            (doc or {}).get("instantiates") == ["http://hl7.org/fhir/us/core/CapabilityStatement/us-core-server"],
            repr((doc or {}).get("instantiates")),
        )

        status, doc, _ = get(f"/fhir/Patient?_id={pid}&_revinclude=Provenance:target")
        prov = [r for r in entries(doc) if r.get("resourceType") == "Provenance"]
        suite.check(
            "_revinclude=Provenance:target -> who sent the patient record",
            len(prov) == 1
            and prov[0]["target"][0]["reference"] == f"Patient/{pid}"
            and prov[0]["agent"][0]["who"]["reference"].startswith("Organization/"),
            repr(prov)[:200],
        )
        for ref in [prov[0]["agent"][0]["who"]["reference"], encs[0]["location"][0]["location"]["reference"]] if prov and encs else []:
            status, doc, _ = get(f"/fhir/{ref}")
            suite.check(f"the referred {ref.split('/')[0]} is readable", " 200" in status and (doc or {}).get("id") == ref.split("/")[1], status)

        # More results than one TLS response can carry: pages, all of them read.
        many = 60
        big = msh("ORU^R01", 4) + f"PID|1||{mrn}^^^E2EHOSP^MR\rOBR|1|||2345-7^Glucose^LN\r"
        big += "".join(f"OBX|{i}|ST|E2EMANY^Comment^L||row {i}||||||F\r" for i in range(many))
        ack = mllp_send(host, mllp_port, ctx, big.encode("ascii"))
        suite.check(f"a result message with {many} values acknowledged AA", b"MSA|AA" in ack, repr(ack[:60]))
        path, pages, ids = f"/fhir/Observation?patient={pid}&_revinclude=Provenance:target", 0, set()
        while path and pages < 40:
            status, doc, _ = get(path)
            if " 200" not in status or not doc:
                break
            pages += 1
            ids |= {r["id"] for r in entries(doc) if r.get("resourceType") == "Observation"}
            path = next((x["url"].split(f":{fhir_port}", 1)[1] for x in doc["link"] if x["relation"] == "next"), None)
        suite.check(
            "a search too large for one response is read whole over TLS, page by page",
            pages > 1 and path is None and len(ids) == many + 2,
            f"{pages} pages, {len(ids)} results, {status}",
        )

        # A pinned client WITHOUT the patient-data scope (it holds FHIR read).
        cert2, key2 = state / "client_noquery.crt", state / "client_noquery.key"
        if cert2.exists():
            ctx2 = make_ctx(cert2, key2)
            status, _, raw = get(f"/fhir/Patient?identifier={mrn}", with_ctx=ctx2)
            suite.check(
                "client without the patient-data scope: Patient search -> 403, no data",
                " 403" in status and mrn.encode() not in raw and b"Testpatient" not in raw,
                status,
            )
            status, _ = fhir_get(
                host, fhir_port, "/fhir/Patient/_search", ctx2, f"identifier={mrn}".encode(),
                "application/x-www-form-urlencoded",
            )
            suite.check("Patient/_search without the patient-read scope -> 403", " 403" in status, status)
            status, _, _ = get(f"/fhir/Observation/$validate", b"{}", with_ctx=ctx2)
            suite.check("client without the patient-data scope: $validate -> 403", " 403" in status, status)
            status, _, _ = get("/fhir/metadata", with_ctx=ctx2)
            suite.check("the same client still reads /fhir/metadata -> 200", " 200" in status, status)
        else:
            suite.check("client without the patient-data scope is provisioned", False, f"{cert2} missing")
    except (OSError, ssl.SSLError) as exc:
        suite.check("FHIR patient-data exchange completed", False, str(exc))
    return suite


# ─── DICOM (ULP/DIMSE :11112) ────────────────────────────────────────────────


def read_pdu(sock: ssl.SSLSocket) -> tuple[int, bytes]:
    header = recvn(sock, 6)
    pdu_type = header[0]
    length = struct.unpack(">I", header[2:6])[0]
    return pdu_type, recvn(sock, length)


def parse_command_set(data: bytes) -> dict[tuple[int, int], bytes]:
    """Parse an Implicit VR Little Endian DIMSE command set."""
    elements: dict[tuple[int, int], bytes] = {}
    offset = 0
    while offset + 8 <= len(data):
        group, element, length = struct.unpack_from("<HHI", data, offset)
        offset += 8
        elements[(group, element)] = data[offset : offset + length]
        offset += length
    return elements


# ── DICOM C-STORE / C-FIND helpers (2026-12-12) ─────────────────────────────
# Everything below is synthetic: made-up names, ids and UIDs, a 2x2 picture.
# The bytes are deterministic on purpose.  run_e2e.sh runs this suite several
# times in one boot (and the disk image can outlive a run), so every step
# must give the same answer on the second pass: the same bytes under the same
# UID are a success with no rewrite, different bytes are 0x0111 every time.

DICOM_TS_IMPLICIT_VR_LE = "1.2.840.10008.1.2"
DICOM_TS_EXPLICIT_VR_LE = "1.2.840.10008.1.2.1"
DICOM_SOP_SECONDARY_CAPTURE = "1.2.840.10008.5.1.4.1.1.7"
DICOM_SOP_STUDY_ROOT_FIND = "1.2.840.10008.5.1.4.1.2.2.1"
# Must equal dicom_file::IMPLEMENTATION_CLASS_UID / IMPLEMENTATION_VERSION_NAME.
DICOM_IMPL_CLASS_UID = "2.25.271000234653178327197430402419125903131"
DICOM_IMPL_VERSION_NAME = "NEXUSAI_1"

PDU_A_ABORT = 0x07
DICOM_CMD_C_STORE_RQ = 0x0001
DICOM_CMD_C_STORE_RSP = 0x8001
DICOM_CMD_C_FIND_RQ = 0x0020
DICOM_CMD_C_FIND_RSP = 0x8020
DICOM_STATUS_PENDING = 0xFF00
DICOM_STATUS_DUPLICATE = 0x0111
DICOM_STATUS_MISMATCH = 0xA900
DICOM_STATUS_UNSUPPORTED_KEY = 0xC001
DICOM_NO_DATA_SET = 0x0101

DICOM_CTX_STORE = 1
DICOM_CTX_FIND = 3
DICOM_CTX_STORE_EXPLICIT = 5
DICOM_CTX_STORE_J2K = 7
DICOM_CTX_STORE_BIG_ENDIAN = 9

T_SOP_CLASS = (0x0008, 0x0016)
T_SOP_INSTANCE = (0x0008, 0x0018)
T_STUDY_DATE = (0x0008, 0x0020)
T_QR_LEVEL = (0x0008, 0x0052)
T_RETRIEVE_AE = (0x0008, 0x0054)
T_MODALITY = (0x0008, 0x0060)
T_PATIENT_NAME = (0x0010, 0x0010)
T_PATIENT_ID = (0x0010, 0x0020)
T_STUDY_UID = (0x0020, 0x000D)
T_SERIES_UID = (0x0020, 0x000E)
T_INSTANCE_NUMBER = (0x0020, 0x0013)

E2E_STUDY_1 = "1.2.826.0.1.3680043.9.7433.1.1"
E2E_STUDY_2 = "1.2.826.0.1.3680043.9.7433.1.2"
E2E_SERIES_1 = E2E_STUDY_1 + ".1"
E2E_SERIES_2 = E2E_STUDY_2 + ".1"
E2E_SOP_LONG_1 = E2E_SERIES_1 + ".1"  # > 28 characters: hashed file name
E2E_SOP_LONG_2 = E2E_SERIES_1 + ".2"
E2E_SOP_SHORT = "1.2.826.0.1.3680043.9.74.9"  # <= 28 characters: <uid>.dcm
E2E_SOP_NEVER_STORED = E2E_SERIES_1 + ".99"


def dicom_uid_bytes(uid: str) -> bytes:
    raw = uid.encode("ascii")
    return raw + b"\x00" if len(raw) % 2 else raw


def dicom_el(tag: tuple[int, int], value: bytes, pad: bytes = b" ") -> bytes:
    """One Implicit VR Little Endian element, padded to even length."""
    if len(value) % 2:
        value += pad
    return struct.pack("<HHI", tag[0], tag[1], len(value)) + value


def dicom_ident(pairs: list[tuple[tuple[int, int], str]]) -> bytes:
    """An identifier / data set from (tag, text) pairs, ascending by tag."""
    out = b""
    for tag, text in sorted(pairs):
        is_uid = tag in (T_SOP_CLASS, T_SOP_INSTANCE, T_STUDY_UID, T_SERIES_UID)
        out += dicom_el(tag, text.encode("ascii"), b"\x00" if is_uid else b" ")
    return out


def dicom_parse_ident(data: bytes) -> dict[tuple[int, int], str]:
    out: dict[tuple[int, int], str] = {}
    for tag, value in parse_command_set(data).items():
        out[tag] = value.decode("ascii", "replace").rstrip(" \x00")
    return out


def build_sc_object(
    sop_instance: str,
    study: str,
    series: str,
    patient_name: str,
    patient_id: str,
    study_date: str,
    instance_number: int,
    side: int = 2,
) -> bytes:
    """A synthetic square 8-bit MONOCHROME2 Secondary Capture data set."""
    us = lambda v: struct.pack("<H", v)  # noqa: E731
    head = dicom_ident(
        [
            (T_SOP_CLASS, DICOM_SOP_SECONDARY_CAPTURE),
            (T_SOP_INSTANCE, sop_instance),
            (T_STUDY_DATE, study_date),
            (T_MODALITY, "OT"),
            ((0x0008, 0x0064), "WSD"),
            (T_PATIENT_NAME, patient_name),
            (T_PATIENT_ID, patient_id),
            (T_STUDY_UID, study),
            (T_SERIES_UID, series),
            ((0x0020, 0x0010), "E2E"),
            ((0x0020, 0x0011), "1"),
            (T_INSTANCE_NUMBER, str(instance_number)),
        ]
    )
    image = (
        dicom_el((0x0028, 0x0002), us(1))
        + dicom_el((0x0028, 0x0004), b"MONOCHROME2")
        + dicom_el((0x0028, 0x0010), us(side))
        + dicom_el((0x0028, 0x0011), us(side))
        + dicom_el((0x0028, 0x0100), us(8))
        + dicom_el((0x0028, 0x0101), us(8))
        + dicom_el((0x0028, 0x0102), us(7))
        + dicom_el((0x0028, 0x0103), us(0))
        + dicom_el((0x7FE0, 0x0010), bytes([0, 85, 170, 255]) * (side * side // 4))
    )
    return head + image


def build_associate_rq_store_find() -> bytes:
    def item(kind: int, payload: bytes) -> bytes:
        return struct.pack(">BBH", kind, 0, len(payload)) + payload

    def pres_ctx(ctx_id: int, abstract: str, transfer: str) -> bytes:
        return item(
            0x20,
            bytes([ctx_id, 0, 0, 0])
            + item(0x30, abstract.encode("ascii"))
            + item(0x40, transfer.encode("ascii")),
        )

    body = (
        struct.pack(">HH", 1, 0)
        + b"NEXUSAI".ljust(16)
        + b"E2ECLIENT".ljust(16)
        + bytes(32)
        + item(0x10, b"1.2.840.10008.3.1.1.1")
        + pres_ctx(DICOM_CTX_STORE, DICOM_SOP_SECONDARY_CAPTURE, DICOM_TS_IMPLICIT_VR_LE)
        + pres_ctx(DICOM_CTX_FIND, DICOM_SOP_STUDY_ROOT_FIND, DICOM_TS_IMPLICIT_VR_LE)
        # Offered with Explicit VR LE only: accepted since 2026-12-12.
        + pres_ctx(
            DICOM_CTX_STORE_EXPLICIT, DICOM_SOP_SECONDARY_CAPTURE, DICOM_TS_EXPLICIT_VR_LE
        )
        # JPEG 2000 only is kept as it is (2026-12-23); big endian only is refused.
        + pres_ctx(DICOM_CTX_STORE_J2K, DICOM_SOP_SECONDARY_CAPTURE, "1.2.840.10008.1.2.4.90")
        + pres_ctx(DICOM_CTX_STORE_BIG_ENDIAN, DICOM_SOP_SECONDARY_CAPTURE, "1.2.840.10008.1.2.2")
        + item(
            0x50,
            item(0x51, struct.pack(">I", 16384))
            + item(0x52, b"1.2.826.0.1.3680043.9.7433.0")
            + item(0x55, b"E2E_CLIENT"),
        )
    )
    return struct.pack(">BBI", 0x01, 0, len(body)) + body


def parse_associate_ac(body: bytes) -> dict:
    """Walk an A-ASSOCIATE-AC: presentation-context results and the user
    information sub-items (0x51 max length, 0x52 implementation class UID,
    0x55 implementation version name).  Raises CheckFailed on a length that
    runs past the PDU."""
    out: dict = {"contexts": {}, "max_pdu": None, "impl_class": None, "impl_version": None}

    def items(buf: bytes, what: str):
        off = 0
        while off < len(buf):
            if off + 4 > len(buf):
                raise CheckFailed(f"A-ASSOCIATE-AC: {what} item header cut short")
            kind = buf[off]
            (length,) = struct.unpack_from(">H", buf, off + 2)
            if off + 4 + length > len(buf):
                raise CheckFailed(f"A-ASSOCIATE-AC: {what} item 0x{kind:02x} runs past the end")
            yield kind, buf[off + 4 : off + 4 + length]
            off += 4 + length

    if len(body) < 68:
        raise CheckFailed("A-ASSOCIATE-AC shorter than its fixed header")
    for kind, payload in items(body[68:], "top-level"):
        if kind == 0x21 and len(payload) >= 4:
            ts = None
            for sub_kind, sub in items(payload[4:], "presentation-context"):
                if sub_kind == 0x40:
                    ts = sub.decode("ascii", "replace").rstrip("\x00 ")
            out["contexts"][payload[0]] = (payload[2], ts)
        elif kind == 0x50:
            for sub_kind, sub in items(payload, "user-information"):
                if sub_kind == 0x51 and len(sub) == 4:
                    (out["max_pdu"],) = struct.unpack(">I", sub)
                elif sub_kind == 0x52:
                    out["impl_class"] = sub.decode("ascii", "replace").rstrip("\x00 ")
                elif sub_kind == 0x55:
                    out["impl_version"] = sub.decode("ascii", "replace").rstrip("\x00 ")
    return out


def dicom_command(elements: list[tuple[int, bytes]]) -> bytes:
    """A DIMSE command set with its (0000,0000) group length in front."""
    body = b"".join(dicom_el((0x0000, el), value, b"\x00") for el, value in elements)
    return dicom_el((0x0000, 0x0000), struct.pack("<I", len(body))) + body


def dicom_pdata(ctx: int, is_command: bool, last: bool, payload: bytes) -> bytes:
    control = (0x01 if is_command else 0x00) | (0x02 if last else 0x00)
    pdv = struct.pack(">IBB", len(payload) + 2, ctx, control) + payload
    return struct.pack(">BBI", PDU_P_DATA_TF, 0, len(pdv)) + pdv


class DimseReader:
    """Reassembles DIMSE messages from P-DATA-TF PDUs: a command set, then
    its data set when the command says one follows.  PDVs of one message may
    arrive in one PDU or spread over several."""

    def __init__(self, sock: ssl.SSLSocket) -> None:
        self.sock = sock
        self.pdvs: list[tuple[int, int, bytes]] = []

    def _next_pdv(self) -> tuple[int, int, bytes]:
        while not self.pdvs:
            pdu_type, body = read_pdu(self.sock)
            if pdu_type == PDU_A_ABORT:
                raise CheckFailed(f"peer sent A-ABORT ({body.hex()})")
            if pdu_type != PDU_P_DATA_TF:
                raise CheckFailed(f"expected P-DATA-TF, got PDU type 0x{pdu_type:02x}")
            off = 0
            while off < len(body):
                if off + 6 > len(body):
                    raise CheckFailed("P-DATA-TF: PDV header cut short")
                (pdv_len,) = struct.unpack_from(">I", body, off)
                if pdv_len < 2 or off + 4 + pdv_len > len(body):
                    raise CheckFailed("P-DATA-TF: PDV length runs past the PDU")
                self.pdvs.append(
                    (body[off + 4], body[off + 5], body[off + 6 : off + 4 + pdv_len])
                )
                off += 4 + pdv_len
        return self.pdvs.pop(0)

    def _part(self, want_command: bool) -> tuple[int, bytes]:
        data = b""
        while True:
            ctx, control, payload = self._next_pdv()
            if bool(control & 0x01) != want_command:
                raise CheckFailed(
                    "expected a %s fragment" % ("command" if want_command else "data set")
                )
            data += payload
            if control & 0x02:
                return ctx, data

    def message(self) -> tuple[int, dict[tuple[int, int], bytes], bytes | None]:
        ctx, raw = self._part(True)
        command = parse_command_set(raw)
        ds_type = command.get((0x0000, 0x0800))
        dataset = None
        if ds_type is not None and struct.unpack("<H", ds_type)[0] != DICOM_NO_DATA_SET:
            _, dataset = self._part(False)
        return ctx, command, dataset


def dicom_us(command: dict[tuple[int, int], bytes], element: int) -> int | None:
    value = command.get((0x0000, element))
    return struct.unpack("<H", value)[0] if value is not None and len(value) == 2 else None


def dicom_cstore(
    tls: ssl.SSLSocket,
    reader: DimseReader,
    message_id: int,
    sop_instance: str,
    dataset: bytes,
    split: bool = False,
    ctx: int = DICOM_CTX_STORE,
    fragment: int = 0,
) -> tuple[int | None, int | None]:
    """Send one C-STORE; returns (command field, status) of the response.
    `fragment` > 0 cuts the data set into PDUs of that many data bytes."""
    command = dicom_command(
        [
            (0x0002, DICOM_SOP_SECONDARY_CAPTURE.encode("ascii")),
            (0x0100, struct.pack("<H", DICOM_CMD_C_STORE_RQ)),
            (0x0110, struct.pack("<H", message_id)),
            (0x0700, struct.pack("<H", 0)),
            (0x0800, struct.pack("<H", 0x0000)),
            (0x1000, sop_instance.encode("ascii")),
        ]
    )
    tls.sendall(dicom_pdata(ctx, True, True, command))
    if split:
        # Two fragments in two PDUs: the SCP must put them back together.
        cut = len(dataset) // 2
        tls.sendall(dicom_pdata(ctx, False, False, dataset[:cut]))
        tls.sendall(dicom_pdata(ctx, False, True, dataset[cut:]))
    elif fragment:
        # One write: the backlog this makes is what the check is about.
        tls.sendall(
            b"".join(
                dicom_pdata(ctx, False, at + fragment >= len(dataset), dataset[at : at + fragment])
                for at in range(0, len(dataset), fragment)
            )
        )
    else:
        tls.sendall(dicom_pdata(ctx, False, True, dataset))
    _, rsp, _ = reader.message()
    return dicom_us(rsp, 0x0100), dicom_us(rsp, 0x0900)


def dicom_cfind(
    tls: ssl.SSLSocket,
    reader: DimseReader,
    message_id: int,
    identifier: bytes,
) -> tuple[list[dict[tuple[int, int], str]], int | None, list[str]]:
    """Send one C-FIND and read to the final response.  Returns (pending
    identifiers, final status, protocol problems seen on the way)."""
    command = dicom_command(
        [
            (0x0002, DICOM_SOP_STUDY_ROOT_FIND.encode("ascii")),
            (0x0100, struct.pack("<H", DICOM_CMD_C_FIND_RQ)),
            (0x0110, struct.pack("<H", message_id)),
            (0x0700, struct.pack("<H", 0)),
            (0x0800, struct.pack("<H", 0x0000)),
        ]
    )
    tls.sendall(dicom_pdata(DICOM_CTX_FIND, True, True, command))
    tls.sendall(dicom_pdata(DICOM_CTX_FIND, False, True, identifier))
    matches: list[dict[tuple[int, int], str]] = []
    problems: list[str] = []
    for _ in range(200):
        ctx, rsp, dataset = reader.message()
        if ctx != DICOM_CTX_FIND:
            problems.append(f"response on context {ctx}")
        if dicom_us(rsp, 0x0100) != DICOM_CMD_C_FIND_RSP:
            problems.append(f"command field {dicom_us(rsp, 0x0100)}")
        if dicom_us(rsp, 0x0120) != message_id:
            problems.append(f"message id responded to {dicom_us(rsp, 0x0120)}")
        status = dicom_us(rsp, 0x0900)
        if status in (DICOM_STATUS_PENDING, 0xFF01):
            if dataset is None:
                problems.append("pending response without an identifier")
            else:
                matches.append(dicom_parse_ident(dataset))
            continue
        if dataset is not None:
            problems.append("final response carries an identifier")
        return matches, status, problems
    raise CheckFailed("C-FIND: more than 200 responses and no final status")


def dicom_store_find_checks(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """C-STORE and Study Root C-FIND against the listener, own association."""
    obj_long_1 = build_sc_object(
        E2E_SOP_LONG_1, E2E_STUDY_1, E2E_SERIES_1,
        "E2E^SYNTHETIC^ALPHA", "E2E-0001", "20240115", 1,
    )
    obj_long_2 = build_sc_object(
        E2E_SOP_LONG_2, E2E_STUDY_1, E2E_SERIES_1,
        "E2E^SYNTHETIC^ALPHA", "E2E-0001", "20240115", 2,
    )
    obj_short = build_sc_object(
        E2E_SOP_SHORT, E2E_STUDY_2, E2E_SERIES_2,
        "E2E^SYNTHETIC^BRAVO", "E2E-0002", "20250620", 1,
    )
    # Same UID as obj_long_1, other bytes (instance number 9).
    obj_long_1_changed = build_sc_object(
        E2E_SOP_LONG_1, E2E_STUDY_1, E2E_SERIES_1,
        "E2E^SYNTHETIC^ALPHA", "E2E-0001", "20240115", 9,
    )
    assert len(E2E_SOP_LONG_1) > 28 and len(E2E_SOP_LONG_2) > 28 and len(E2E_SOP_SHORT) <= 28

    def hx(value: int | None) -> str:
        return "none" if value is None else f"0x{value:04X}"

    with connect(host, port, make_ctx(cert, key)) as tls:
        # 1. Association: three contexts accepted, the JPEG 2000 one refused,
        #    and the longer user information parses to the end.
        tls.sendall(build_associate_rq_store_find())
        pdu_type, body = read_pdu(tls)
        suite.check(
            "store/find association → A-ASSOCIATE-AC (0x02)",
            pdu_type == PDU_A_ASSOCIATE_AC,
            f"got PDU type 0x{pdu_type:02x}",
        )
        if pdu_type != PDU_A_ASSOCIATE_AC:
            return
        ac = parse_associate_ac(body)
        ctxs = ac["contexts"]
        suite.check(
            "Secondary Capture context accepted with Implicit VR LE",
            ctxs.get(DICOM_CTX_STORE) == (0, DICOM_TS_IMPLICIT_VR_LE),
            f"context {DICOM_CTX_STORE}: {ctxs.get(DICOM_CTX_STORE)}",
        )
        suite.check(
            "Study Root FIND context accepted with Implicit VR LE",
            ctxs.get(DICOM_CTX_FIND) == (0, DICOM_TS_IMPLICIT_VR_LE),
            f"context {DICOM_CTX_FIND}: {ctxs.get(DICOM_CTX_FIND)}",
        )
        explicit = ctxs.get(DICOM_CTX_STORE_EXPLICIT)
        suite.check(
            "Explicit-VR-only storage context accepted with Explicit VR LE",
            explicit == (0, DICOM_TS_EXPLICIT_VR_LE),
            f"context {DICOM_CTX_STORE_EXPLICIT}: {explicit}",
        )
        j2k = ctxs.get(DICOM_CTX_STORE_J2K)
        suite.check(
            "JPEG-2000-only storage context accepted",
            j2k == (0, "1.2.840.10008.1.2.4.90"),
            f"context {DICOM_CTX_STORE_J2K}: {j2k}",
        )
        big_endian = ctxs.get(DICOM_CTX_STORE_BIG_ENDIAN)
        suite.check(
            "big-endian-only storage context refused",
            big_endian is not None and big_endian[0] != 0,
            f"context {DICOM_CTX_STORE_BIG_ENDIAN}: {big_endian}",
        )
        suite.check(
            "AC user information: max PDU length (0x51) present",
            isinstance(ac["max_pdu"], int) and ac["max_pdu"] >= 4096,
            f"max_pdu={ac['max_pdu']}",
        )
        suite.check(
            "AC user information: implementation class UID (0x52)",
            ac["impl_class"] == DICOM_IMPL_CLASS_UID,
            f"got {ac['impl_class']!r}",
        )
        suite.check(
            "AC user information: implementation version name (0x55)",
            ac["impl_version"] == DICOM_IMPL_VERSION_NAME,
            f"got {ac['impl_version']!r}",
        )
        if ctxs.get(DICOM_CTX_STORE, (1, None))[0] != 0 or ctxs.get(DICOM_CTX_FIND, (1, None))[0] != 0:
            return

        reader = DimseReader(tls)
        mid = 0

        def store(label: str, uid: str, dataset: bytes, want: int, split: bool = False) -> None:
            nonlocal mid
            mid += 1
            field, status = dicom_cstore(tls, reader, mid, uid, dataset, split)
            suite.check(
                f"C-STORE {label} → status {hx(want)}",
                field == DICOM_CMD_C_STORE_RSP and status == want,
                f"command {hx(field)} status {hx(status)}",
            )

        # 2. C-STORE.
        store("UID longer than 28 characters", E2E_SOP_LONG_1, obj_long_1, DICOM_STATUS_SUCCESS)
        store("second instance, data set in two fragments", E2E_SOP_LONG_2, obj_long_2,
              DICOM_STATUS_SUCCESS, split=True)
        store("UID of 28 characters or fewer", E2E_SOP_SHORT, obj_short, DICOM_STATUS_SUCCESS)
        store("same bytes again", E2E_SOP_LONG_1, obj_long_1, DICOM_STATUS_SUCCESS)
        store("same bytes again (short UID)", E2E_SOP_SHORT, obj_short, DICOM_STATUS_SUCCESS)
        store("different bytes under a stored UID", E2E_SOP_LONG_1, obj_long_1_changed,
              DICOM_STATUS_DUPLICATE)
        store("data set names another SOP Instance UID", E2E_SOP_NEVER_STORED, obj_long_2,
              DICOM_STATUS_MISMATCH)

        # 3. C-FIND.
        def find(label: str, pairs: list[tuple[tuple[int, int], str]]):
            nonlocal mid
            mid += 1
            matches, status, problems = dicom_cfind(tls, reader, mid, dicom_ident(pairs))
            suite.check(
                f"C-FIND {label}: responses well formed",
                not problems,
                "; ".join(problems),
            )
            return matches, status

        def expect_ok(label: str, pairs, uid_tag, want: set[str], exact: bool):
            matches, status = find(label, pairs)
            suite.check(
                f"C-FIND {label}: final status 0x0000",
                status == DICOM_STATUS_SUCCESS,
                f"status {hx(status)}",
            )
            got = [m.get(uid_tag, "") for m in matches]
            ok = set(got) == want if exact else want <= set(got)
            # Counts and UIDs only in the detail: never a returned value.
            suite.check(
                f"C-FIND {label}: {'exactly' if exact else 'includes'} the {len(want)} expected",
                ok and len(got) == len(set(got)),
                f"{len(got)} pending response(s), {len(want & set(got))} of the expected",
            )
            requested = {tag for tag, _ in pairs}
            missing = [
                m for m in matches
                if not requested <= set(m) or not m.get(T_RETRIEVE_AE)
            ]
            suite.check(
                f"C-FIND {label}: every pending response carries the requested keys",
                not missing,
                f"{len(missing)} response(s) lack a requested key or the Retrieve AE Title",
            )
            level = dict(pairs)[T_QR_LEVEL]
            suite.check(
                f"C-FIND {label}: responses name the {level} level",
                all(m.get(T_QR_LEVEL) == level for m in matches),
            )
            return matches

        study_keys = [
            (T_STUDY_DATE, ""), (T_PATIENT_NAME, ""), (T_PATIENT_ID, ""), (T_STUDY_UID, ""),
        ]

        def q(level: str, base, overrides: dict[tuple[int, int], str]):
            merged = dict(base)
            merged.update(overrides)
            merged[T_QR_LEVEL] = level
            return sorted(merged.items())

        both = {E2E_STUDY_1, E2E_STUDY_2}
        expect_ok("STUDY universal", q("STUDY", study_keys, {}), T_STUDY_UID, both, False)
        matches = expect_ok(
            "STUDY exact PatientID", q("STUDY", study_keys, {T_PATIENT_ID: "E2E-0001"}),
            T_STUDY_UID, {E2E_STUDY_1}, True,
        )
        suite.check(
            "C-FIND STUDY exact PatientID: returned values are the stored ones",
            len(matches) == 1
            and matches[0].get(T_PATIENT_ID) == "E2E-0001"
            and matches[0].get(T_PATIENT_NAME) == "E2E^SYNTHETIC^ALPHA"
            and matches[0].get(T_STUDY_DATE) == "20240115",
        )
        expect_ok(
            "STUDY PatientName wildcard",
            q("STUDY", study_keys, {T_PATIENT_NAME: "E2E^SYNTHETIC*"}),
            T_STUDY_UID, both, True,
        )
        expect_ok(
            "STUDY StudyDate range",
            q("STUDY", study_keys,
              {T_STUDY_DATE: "20240101-20241231", T_PATIENT_ID: "E2E-000?"}),
            T_STUDY_UID, {E2E_STUDY_1}, True,
        )
        expect_ok(
            "STUDY StudyDate open range",
            q("STUDY", study_keys, {T_STUDY_DATE: "20250101-", T_PATIENT_ID: "E2E-000?"}),
            T_STUDY_UID, {E2E_STUDY_2}, True,
        )
        expect_ok(
            "SERIES of one study",
            q("SERIES", [(T_MODALITY, ""), (T_SERIES_UID, "")], {T_STUDY_UID: E2E_STUDY_1}),
            T_SERIES_UID, {E2E_SERIES_1}, True,
        )
        expect_ok(
            "SERIES universal",
            q("SERIES", [(T_MODALITY, ""), (T_STUDY_UID, ""), (T_SERIES_UID, "")], {}),
            T_SERIES_UID, {E2E_SERIES_1, E2E_SERIES_2}, False,
        )
        image_keys = [(T_SOP_INSTANCE, ""), (T_INSTANCE_NUMBER, "")]
        expect_ok(
            "IMAGE of one series",
            q("IMAGE", image_keys, {T_STUDY_UID: E2E_STUDY_1, T_SERIES_UID: E2E_SERIES_1}),
            T_SOP_INSTANCE, {E2E_SOP_LONG_1, E2E_SOP_LONG_2}, True,
        )
        expect_ok(
            "IMAGE universal", q("IMAGE", image_keys, {}),
            T_SOP_INSTANCE, {E2E_SOP_LONG_1, E2E_SOP_LONG_2, E2E_SOP_SHORT}, False,
        )
        matches = expect_ok(
            "IMAGE by SOP Instance UID",
            q("IMAGE", image_keys, {T_SOP_INSTANCE: E2E_SOP_LONG_1}),
            T_SOP_INSTANCE, {E2E_SOP_LONG_1}, True,
        )
        suite.check(
            "refused duplicate did not rewrite the stored object (InstanceNumber still 1)",
            len(matches) == 1 and matches[0].get(T_INSTANCE_NUMBER) == "1",
        )
        expect_ok(
            "IMAGE for the refused (0xA900) UID: nothing stored",
            q("IMAGE", image_keys, {T_SOP_INSTANCE: E2E_SOP_NEVER_STORED}),
            T_SOP_INSTANCE, set(), True,
        )

        # 4. Refused queries.
        def expect_refused(label: str, pairs, want: int) -> None:
            matches, status = find(label, pairs)
            suite.check(
                f"C-FIND {label} → status {hx(want)}, no matches",
                status == want and not matches,
                f"status {hx(status)}, {len(matches)} pending response(s)",
            )

        expect_refused("PATIENT level", q("PATIENT", study_keys, {}), DICOM_STATUS_MISMATCH)
        expect_refused(
            "unsupported key with a value (ReferringPhysicianName)",
            q("STUDY", study_keys, {(0x0008, 0x0090): "E2E^NOBODY"}),
            DICOM_STATUS_UNSUPPORTED_KEY,
        )
        # The association must survive the refusals.
        expect_ok(
            "after refusals", q("STUDY", study_keys, {T_PATIENT_ID: "E2E-0002"}),
            T_STUDY_UID, {E2E_STUDY_2}, True,
        )

        # 5. Release.
        tls.sendall(A_RELEASE_RQ)
        pdu_type, _ = read_pdu(tls)
        suite.check(
            "store/find association: A-RELEASE-RQ → A-RELEASE-RP (0x06)",
            pdu_type == PDU_A_RELEASE_RP,
            f"got PDU type 0x{pdu_type:02x}",
        )


def build_sc_object_explicit(sop_instance: str, study: str, series: str, patient_id: str) -> bytes:
    """A synthetic 2x2 Secondary Capture data set in Explicit VR Little Endian."""

    def xel(tag: tuple[int, int], vr: bytes, value: bytes) -> bytes:
        if len(value) & 1:
            value += b"\x00" if vr in (b"UI", b"OB") else b" "
        head = struct.pack("<HH", *tag) + vr
        if vr in (b"OB", b"OW", b"SQ", b"UN", b"UT"):
            return head + b"\x00\x00" + struct.pack("<I", len(value)) + value
        return head + struct.pack("<H", len(value)) + value

    us = lambda v: struct.pack("<H", v)  # noqa: E731
    a = lambda t: t.encode("ascii")  # noqa: E731
    return b"".join(
        [
            xel(T_SOP_CLASS, b"UI", a(DICOM_SOP_SECONDARY_CAPTURE)),
            xel(T_SOP_INSTANCE, b"UI", a(sop_instance)),
            xel(T_STUDY_DATE, b"DA", b"19990101"),
            xel(T_MODALITY, b"CS", b"OT"),
            xel(T_PATIENT_NAME, b"PN", b"XVR^SYNTHETIC"),
            xel(T_PATIENT_ID, b"LO", a(patient_id)),
            xel(T_STUDY_UID, b"UI", a(study)),
            xel(T_SERIES_UID, b"UI", a(series)),
            xel(T_INSTANCE_NUMBER, b"IS", b"1"),
            xel((0x0028, 0x0002), b"US", us(1)),
            xel((0x0028, 0x0004), b"CS", b"MONOCHROME2"),
            xel((0x0028, 0x0010), b"US", us(2)),
            xel((0x0028, 0x0011), b"US", us(2)),
            xel((0x0028, 0x0100), b"US", us(8)),
            xel((0x0028, 0x0101), b"US", us(8)),
            xel((0x0028, 0x0102), b"US", us(7)),
            xel((0x0028, 0x0103), b"US", us(0)),
            xel((0x7FE0, 0x0010), b"OW", bytes([0, 85, 170, 255])),
        ]
    )


def dicom_explicit_vr_check(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """An Explicit VR Little Endian object stored on the explicit-only
    context is kept and answers a C-FIND like an Implicit VR one."""
    run = int.from_bytes(os.urandom(4), "big")
    inst = f"1.2.826.0.1.3680043.9.7433.9.{run}.1"
    study = f"1.2.826.0.1.3680043.9.7433.9.{run}"
    patient = f"XVR-{run}"
    with connect(host, port, make_ctx(cert, key)) as tls:
        tls.sendall(build_associate_rq_store_find())
        pdu_type, _ = read_pdu(tls)
        if pdu_type != PDU_A_ASSOCIATE_AC:
            suite.check("explicit VR: association accepted", False, f"PDU 0x{pdu_type:02x}")
            return
        reader = DimseReader(tls)
        dataset = build_sc_object_explicit(inst, study, study + ".1", patient)
        command, status = dicom_cstore(
            tls, reader, 1, inst, dataset, ctx=DICOM_CTX_STORE_EXPLICIT
        )
        suite.check(
            "explicit VR: C-STORE on the Explicit VR context → success",
            command == DICOM_CMD_C_STORE_RSP and status == 0x0000,
            f"command {command!r} status {status!r}",
        )
        # The same bytes under another instance UID than the command names:
        # the listener reads the explicit data set and refuses the mismatch.
        command, status = dicom_cstore(
            tls, reader, 2, inst + ".9", dataset, ctx=DICOM_CTX_STORE_EXPLICIT
        )
        suite.check(
            "explicit VR: data set naming another instance → 0xA900",
            status == 0xA900,
            f"status {status!r}",
        )
        ident = dicom_ident(
            sorted({T_QR_LEVEL: "STUDY", T_PATIENT_ID: patient, T_STUDY_UID: ""}.items())
        )
        matches, status, problems = dicom_cfind(tls, reader, 3, ident)
        found = {m.get(T_STUDY_UID) for m in matches}
        suite.check(
            "explicit VR: C-FIND by its patient id finds the stored study",
            status == 0x0000 and found == {study} and not problems,
            f"status {status!r}, studies {found}, problems {problems}",
        )
        tls.sendall(A_RELEASE_RQ)


def dicom_find_scope_check(suite: Suite, host: str, port: int, state: pathlib.Path) -> None:
    """A pinned client WITHOUT the DICOM query scope (provision.py
    client_noquery): it associates and may store, and its C-FIND is answered
    0124H (Refused: Not authorized) with no match."""
    cert, key = state / "client_noquery.crt", state / "client_noquery.key"
    if not cert.exists():
        suite.check("client without the query scope is provisioned", False, f"{cert} missing")
        return
    with connect(host, port, make_ctx(cert, key)) as tls:
        tls.sendall(build_associate_rq_store_find())
        pdu_type, _ = read_pdu(tls)
        suite.check(
            "client without the query scope: association accepted",
            pdu_type == PDU_A_ASSOCIATE_AC,
            f"got PDU type 0x{pdu_type:02x}",
        )
        if pdu_type != PDU_A_ASSOCIATE_AC:
            return
        reader = DimseReader(tls)
        ident = dicom_ident(
            sorted({T_QR_LEVEL: "STUDY", T_PATIENT_ID: "", T_STUDY_UID: ""}.items())
        )
        matches, status, _ = dicom_cfind(tls, reader, 1, ident)
        suite.check(
            "client without the query scope: C-FIND → 0x0124 and no match",
            status == 0x0124 and not matches,
            f"status {status!r}, {len(matches)} pending response(s)",
        )
        tls.sendall(A_RELEASE_RQ)


def dicom_large_image_checks(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """1 MiB images sent as fast as the link takes them.  65530 data bytes
    fill a PDU of exactly the length the listener advertises (2026-12-22:
    those were aborted, and a backlog could end the TLS session)."""
    study = f"1.2.826.0.1.3680043.9.7433.8.{int.from_bytes(os.urandom(4), 'big')}"
    for number, fragment in enumerate((16_000, 16_000, 16_000, 65_530, 65_530), 1):
        inst = f"{study}.{number}"
        dataset = build_sc_object(
            inst, study, f"{study}.0", "BIG^SYNTHETIC", "BIG-1", "19990102", number, side=1024
        )
        name = f"1 MiB image {number}/5 in {fragment}-byte fragments → stored"
        try:
            with connect(host, port, make_ctx(cert, key)) as tls:
                tls.sendall(build_associate_rq_store_find())
                pdu_type, _ = read_pdu(tls)
                if pdu_type != PDU_A_ASSOCIATE_AC:
                    raise CheckFailed(f"association: PDU type 0x{pdu_type:02x}")
                _, status = dicom_cstore(
                    tls, DimseReader(tls), 1, inst, dataset, fragment=fragment
                )
                suite.check(name, status == DICOM_STATUS_SUCCESS, f"status {status}")
        except (OSError, ssl.SSLError, CheckFailed, struct.error) as exc:
            suite.check(name, False, str(exc))


def dicom_spooled_object_checks(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """Objects over 1 MiB are written to disk while they arrive
    (2026-12-22); the rules for a stored object must stay the same."""
    study = f"1.2.826.0.1.3680043.9.7433.9.{int.from_bytes(os.urandom(4), 'big')}"
    inst = f"{study}.1"
    first = build_sc_object(
        inst, study, f"{study}.0", "SPOOL^SYNTHETIC", "SPOOL-1", "19990102", 1, side=2240
    )
    changed = first[:-1] + bytes([first[-1] ^ 1])
    steps = [
        ("5 MiB image → stored", inst, first, DICOM_STATUS_SUCCESS),
        ("the same 5 MiB image again → success", inst, first, DICOM_STATUS_SUCCESS),
        ("last byte changed under the same UID → 0x0111", inst, changed, 0x0111),
        ("5 MiB image naming another instance → 0xA900", f"{study}.2", first, 0xA900),
    ]
    try:
        with connect(host, port, make_ctx(cert, key)) as tls:
            tls.sendall(build_associate_rq_store_find())
            pdu_type, _ = read_pdu(tls)
            if pdu_type != PDU_A_ASSOCIATE_AC:
                raise CheckFailed(f"association: PDU type 0x{pdu_type:02x}")
            reader = DimseReader(tls)
            for number, (name, uid, dataset, want) in enumerate(steps, 1):
                _, status = dicom_cstore(tls, reader, number, uid, dataset, fragment=65_530)
                suite.check(name, status == want, f"status {status}")
    except (OSError, ssl.SSLError, CheckFailed, struct.error) as exc:
        suite.check("5 MiB image exchange completed", False, str(exc))


def suite_dicom(host: str, port: int, cert: pathlib.Path, key: pathlib.Path) -> Suite:
    suite = Suite("DICOM SCP")
    print(f"== DICOM C-ECHO / C-STORE / C-FIND mTLS suite (port {port}) ==")
    try:
        with connect(host, port, make_ctx(cert, key)) as tls:
            # 1. Association.
            tls.sendall(DICOM_ASSOCIATE_RQ.read_bytes())
            pdu_type, _ = read_pdu(tls)
            suite.check(
                "A-ASSOCIATE-RQ → A-ASSOCIATE-AC (0x02)",
                pdu_type == PDU_A_ASSOCIATE_AC,
                f"got PDU type 0x{pdu_type:02x}",
            )
            if pdu_type != PDU_A_ASSOCIATE_AC:
                return suite

            # 2. C-ECHO.
            tls.sendall(DICOM_CECHO_PDATA.read_bytes())
            pdu_type, body = read_pdu(tls)
            suite.check(
                "C-ECHO-RQ answered with P-DATA-TF (0x04)",
                pdu_type == PDU_P_DATA_TF,
                f"got PDU type 0x{pdu_type:02x}",
            )
            if pdu_type == PDU_P_DATA_TF:
                # Walk PDVs; the command PDV has message-control bit0 set.
                command_set = b""
                offset = 0
                while offset + 6 <= len(body):
                    (pdv_len,) = struct.unpack_from(">I", body, offset)
                    pdv = body[offset + 4 : offset + 4 + pdv_len]
                    if len(pdv) >= 2 and pdv[1] & 0x01:
                        command_set += pdv[2:]
                    offset += 4 + pdv_len
                elements = parse_command_set(command_set)
                command = elements.get((0x0000, 0x0100))
                status = elements.get((0x0000, 0x0900))
                suite.check(
                    "DIMSE command field is 0x8030 (C-ECHO-RSP)",
                    command is not None
                    and struct.unpack("<H", command)[0] == DICOM_CMD_C_ECHO_RSP,
                    f"command element: {command.hex() if command else 'missing'}",
                )
                suite.check(
                    "C-ECHO-RSP status is 0x0000 (success)",
                    status is not None
                    and struct.unpack("<H", status)[0] == DICOM_STATUS_SUCCESS,
                    f"status element: {status.hex() if status else 'missing'}",
                )

            # 3. Release.
            tls.sendall(A_RELEASE_RQ)
            pdu_type, _ = read_pdu(tls)
            suite.check(
                "A-RELEASE-RQ → A-RELEASE-RP (0x06)",
                pdu_type == PDU_A_RELEASE_RP,
                f"got PDU type 0x{pdu_type:02x}",
            )
        # 4. C-STORE and Study Root C-FIND on a second association
        #    (2026-12-12): Part 10 storage, duplicate / identity refusals and
        #    the three query levels.
        dicom_store_find_checks(suite, host, port, cert, key)
        dicom_explicit_vr_check(suite, host, port, cert, key)
        dicom_large_image_checks(suite, host, port, cert, key)
        dicom_spooled_object_checks(suite, host, port, cert, key)
        dicom_find_scope_check(suite, host, port, cert.parent)
    except (OSError, ssl.SSLError, CheckFailed, struct.error) as exc:
        suite.check("DICOM exchange completed", False, str(exc))
    return suite


# ─── IEEE 11073-20601 (PHD :11073) ──────────────────────────────────────────


def apdu(choice: int, payload: bytes) -> bytes:
    return struct.pack(">HH", choice, len(payload)) + payload


def build_aarq(dev_config_id: int = NX_CONFIG_COMPACT) -> bytes:
    """The wire layout ieee11073::parse_aarq validates (manager side):
    assoc-version(4) || data-proto-list count(2) length(2) || one entry
    (id 0x5079, length, PhdAssociationInformation)."""
    data_proto_info = (
        b"\x80\x00\x00\x00"  # protocol version 1
        b"\x80\x00"  # encoding rules: MDER
        b"\x80\x00\x00\x00"  # nomenclature version 1
        b"\x00\x00\x00\x00"  # functional units
        b"\x00\x80\x00\x00"  # system type = agent
        + b"\x00\x08"
        + b"\x4e\x45\x58\x55\x53\x41\x49\x31"  # system-id "NEXUSAI1"
        + struct.pack(">H", dev_config_id)
        + b"\x00\x01"  # data-req-mode-flags: agent-initiated
        + b"\x01\x00"  # data-req-init-agent-count, -manager-count
        + b"\x00\x00\x00\x00"  # option list: count 0, length 0
    )
    entry = struct.pack(">HH", DATA_PROTO_ID_20601, len(data_proto_info)) + data_proto_info
    payload = (
        struct.pack(">I", ASSOC_VERSION_1)
        + struct.pack(">HH", 1, len(entry))  # one data-proto entry
        + entry
    )
    return apdu(APDU_AARQ, payload)


def prst(data_apdu: bytes) -> bytes:
    """PRST carries the DataApdu as an OCTET STRING (its own length)."""
    return apdu(APDU_PRST, struct.pack(">H", len(data_apdu)) + data_apdu)


def build_confirmed_config_report(invoke_id: int, config_id: int) -> bytes:
    """A confirmed MDC_NOTI_CONFIG report with an empty object list."""
    info = struct.pack(">HHH", config_id, 0, 0)
    event_arg = (
        b"\x00\x00"
        + b"\xff\xff\xff\xff"
        + struct.pack(">HH", MDC_NOTI_CONFIG, len(info))
        + info
    )
    return prst(
        struct.pack(">HHH", invoke_id, ROIV_CMIP_CONFIRMED_EVENT_REPORT, len(event_arg))
        + event_arg
    )


def build_confirmed_scan_prst(invoke_id: int) -> bytes:
    """Mirror ieee11073::build_prst_measurements (the compact report), but
    as a CONFIRMED event report (choice 0x0101) so the manager must answer
    with a RORS."""
    observations = [
        (MDC_PRESS_BLD_NONINV_SYS, MDC_DIM_MMHG, 120),
        (MDC_PRESS_BLD_NONINV_DIA, MDC_DIM_MMHG, 80),
    ]
    obs_list = struct.pack(">HH", len(observations), 10)  # count, entry length
    for mdc_code, unit, value in observations:
        obs_list += (
            b"\x00\x01"  # obj-handle
            + struct.pack(">H", mdc_code & 0xFFFF)
            + struct.pack(">H", unit)
            + struct.pack(">H", value)
            + b"\x00\x00"  # precision
        )
    scan_report = b"\x00\x00\x00\x00" + obs_list  # data-req-id, scan-report-no
    event_arg = (
        b"\x00\x00"  # obj-handle = MDS
        + b"\xff\xff\xff\xff"  # event-time = manager time
        + struct.pack(">H", NX_NOTI_SCAN_REPORT_COMPACT)
        + struct.pack(">H", len(scan_report))
        + scan_report
    )
    data_apdu = (
        struct.pack(">H", invoke_id)
        + struct.pack(">H", ROIV_CMIP_CONFIRMED_EVENT_REPORT)
        + struct.pack(">H", len(event_arg))
        + event_arg
    )
    return prst(data_apdu)


def read_apdu(sock: ssl.SSLSocket) -> tuple[int, bytes]:
    header = recvn(sock, 4)
    choice, length = struct.unpack(">HH", header)
    return choice, recvn(sock, length)


def suite_ieee11073(host: str, port: int, cert: pathlib.Path, key: pathlib.Path) -> Suite:
    suite = Suite("IEEE 11073")
    print(f"== IEEE 11073-20601 mTLS suite (port {port}) ==")
    try:
        with connect(host, port, make_ctx(cert, key)) as tls:
            # 1. Association.
            tls.sendall(build_aarq())
            choice, payload = read_apdu(tls)
            suite.check(
                "AARQ → AARE (0xE300) with result accepted",
                choice == APDU_AARE
                and len(payload) == 44
                and struct.unpack(">H", payload[:2])[0] == AARE_ACCEPTED
                and struct.unpack(">H", payload[2:4])[0] == DATA_PROTO_ID_20601,
                f"choice=0x{choice:04x} payload={payload[:8].hex()}",
            )
            if choice != APDU_AARE:
                return suite

            # 2. Confirmed fixed scan report → RORS echoing the invoke-id.
            invoke_id = 0x0001
            tls.sendall(build_confirmed_scan_prst(invoke_id))
            choice, payload = read_apdu(tls)
            # payload = octet-string length (2) + DataApdu.
            rors_ok = (
                choice == APDU_PRST
                and len(payload) >= 6
                and struct.unpack(">H", payload[:2])[0] == len(payload) - 2
                and struct.unpack(">H", payload[2:4])[0] == invoke_id
                and struct.unpack(">H", payload[4:6])[0]
                == RORS_CMIP_CONFIRMED_EVENT_REPORT
            )
            suite.check(
                "confirmed PRST → RORS (0x0201) echoing invoke-id",
                rors_ok,
                f"choice=0x{choice:04x} payload={payload[:12].hex()}",
            )

            # 3. Release.
            tls.sendall(apdu(APDU_RLRQ, b"\x00\x00"))
            choice, _ = read_apdu(tls)
            suite.check(
                "RLRQ → RLRE (0xE500)",
                choice == APDU_RLRE,
                f"choice=0x{choice:04x}",
            )

        # 4. An agent whose configuration the manager does not know
        #    (2026-12-12): accepted-unknown-config, and its configuration
        #    report is answered with a ConfigReportRsp unsupported-config.
        with connect(host, port, make_ctx(cert, key)) as tls:
            tls.sendall(build_aarq(0x4000))
            choice, payload = read_apdu(tls)
            suite.check(
                "unknown configuration → AARE accepted-unknown-config (3)",
                choice == APDU_AARE
                and len(payload) == 44
                and struct.unpack(">H", payload[:2])[0] == AARE_ACCEPTED_UNKNOWN_CONFIG,
                f"choice=0x{choice:04x} payload={payload[:8].hex()}",
            )
            tls.sendall(build_confirmed_config_report(2, 0x4000))
            choice, payload = read_apdu(tls)
            suite.check(
                "configuration report → RORS ConfigReportRsp unsupported-config",
                choice == APDU_PRST
                and len(payload) == 22
                and struct.unpack(">H", payload[2:4])[0] == 2
                and struct.unpack(">H", payload[4:6])[0] == RORS_CMIP_CONFIRMED_EVENT_REPORT
                and struct.unpack(">H", payload[14:16])[0] == MDC_NOTI_CONFIG
                and payload[16:] == struct.pack(">HHH", 4, 0x4000, 1),
                f"choice=0x{choice:04x} payload={payload.hex()}",
            )
            tls.sendall(apdu(APDU_RLRQ, b"\x00\x00"))
            read_apdu(tls)
    except (OSError, ssl.SSLError, CheckFailed) as exc:
        suite.check("11073 exchange completed", False, str(exc))
    ieee11073_burst_checks(suite, host, port, cert, key)
    return suite


def build_full_scan_prst(invoke_id: int, count: int) -> bytes:
    """A confirmed compact report of `count` equal observations."""
    entry = struct.pack(">HHHHH", 1, MDC_PRESS_BLD_NONINV_SYS & 0xFFFF, MDC_DIM_MMHG, 120, 0)
    scan = b"\x00\x00\x00\x00" + struct.pack(">HH", count, len(entry)) + entry * count
    arg = (
        b"\x00\x00\xff\xff\xff\xff"
        + struct.pack(">HH", NX_NOTI_SCAN_REPORT_COMPACT, len(scan))
        + scan
    )
    return prst(struct.pack(">HHH", invoke_id, ROIV_CMIP_CONFIRMED_EVENT_REPORT, len(arg)) + arg)


def ieee11073_burst_checks(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """Reports sent without waiting for the replies (2026-12-22: the
    session ended after about 90 small ones or two of the largest size)."""
    for name, count, observations in (
        ("1500 small reports in one burst", 1500, 1),
        ("12 reports of 65 KB in one burst", 12, 6550),
    ):
        got = 0
        try:
            with connect(host, port, make_ctx(cert, key)) as tls:
                tls.sendall(build_aarq())
                choice, _ = read_apdu(tls)
                if choice != APDU_AARE:
                    raise CheckFailed(f"association: 0x{choice:04x}")
                tls.sendall(
                    b"".join(build_full_scan_prst(i + 1, observations) for i in range(count))
                )
                for i in range(count):
                    choice, payload = read_apdu(tls)
                    if choice != APDU_PRST or struct.unpack(">H", payload[2:4])[0] != i + 1:
                        raise CheckFailed(f"reply {i + 1}: 0x{choice:04x}")
                    got += 1
            suite.check(f"{name} → every one answered, in order", True)
        except (OSError, ssl.SSLError, CheckFailed, struct.error) as exc:
            suite.check(f"{name} → every one answered, in order", False, f"{got} replies, {exc}")


# ─── gRPC (HTTP/2 :50051) ────────────────────────────────────────────────────


def h2_frame(kind: int, flags: int, stream: int, payload: bytes) -> bytes:
    return struct.pack(">I", len(payload))[1:] + bytes([kind, flags]) + struct.pack(">I", stream) + payload


def h2_health_call(stream: int, size: int, frame: int = 16_384) -> bytes:
    """Health/Check with a request message of `size` bytes."""
    path, ctype = b"/grpc.health.v1.Health/Check", b"application/grpc"
    # :method POST, :scheme https, literal :path and content-type.
    headers = b"\x83\x87\x04" + bytes([len(path)]) + path + b"\x0f\x10" + bytes([len(ctype)]) + ctype
    body = b"\x00" + struct.pack(">I", size) + bytes(size)
    out = h2_frame(1, 4, stream, headers)
    for off in range(0, len(body), frame):
        out += h2_frame(0, int(off + frame >= len(body)), stream, body[off : off + frame])
    return out


def h2_statuses(tls: ssl.SSLSocket, calls: int) -> tuple[dict[int, int], int]:
    """Read until `calls` streams have a grpc-status.  Also returns the
    credit the server granted for the whole connection."""
    statuses: dict[int, int] = {}
    credit = 0
    while len(statuses) < calls:
        head = recvn(tls, 9)
        payload = recvn(tls, int.from_bytes(head[:3], "big"))
        stream = int.from_bytes(head[5:9], "big")
        if head[3] == 7:
            raise CheckFailed(f"GOAWAY {payload.hex()} after {len(statuses)} statuses")
        if head[3] == 8 and stream == 0:
            credit += int.from_bytes(payload, "big")
        if head[3] == 1 and b"grpc-status" in payload:
            statuses[stream] = payload.split(b"grpc-status", 1)[1][1] - ord("0")
    return statuses, credit


def suite_grpc(host: str, port: int, cert: pathlib.Path, key: pathlib.Path) -> Suite:
    """Request sizes and bursts on the gRPC listener (2026-12-22)."""
    suite = Suite("gRPC")
    print(f"== gRPC suite (port {port}) ==")
    ok, exhausted = 0, 8
    cases = [
        ("a 4000-byte request → OK", [4000], 16_384, [ok]),
        ("a 5000-byte request → RESOURCE_EXHAUSTED", [5000], 16_384, [exhausted]),
        (
            "a 40000-byte request in full 16 KiB frames → RESOURCE_EXHAUSTED, "
            "the next request on the connection → OK",
            [40_000, 10],
            16_384,
            [exhausted, ok],
        ),
        ("a 40000-byte request in 1000-byte frames → RESOURCE_EXHAUSTED", [40_000], 1000, [exhausted]),
        ("40 requests, 8 at a time → all OK", [10] * 40, 16_384, [ok] * 40),
    ]
    for name, sizes, frame, want in cases:
        try:
            ctx = make_ctx(cert, key)
            ctx.set_alpn_protocols(["h2"])
            with connect(host, port, ctx) as tls:
                # As real clients do, grant the server a large window: that
                # must not change what the server grants to us.
                tls.sendall(
                    b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
                    + h2_frame(4, 0, 0, b"")
                    + h2_frame(8, 0, 0, struct.pack(">I", 4 << 20))
                )
                calls = [h2_health_call(2 * i + 1, n, frame) for i, n in enumerate(sizes)]
                statuses: dict[int, int] = {}
                credit = 0
                # The server allows 8 streams at a time.
                for at in range(0, len(calls), 8):
                    tls.sendall(b"".join(calls[at : at + 8]))
                    got_now, more = h2_statuses(tls, len(calls[at : at + 8]))
                    statuses.update(got_now)
                    credit += more
            got = [statuses.get(2 * i + 1) for i in range(len(sizes))]
            suite.check(name, got == want, f"statuses {got}")
            if sum(sizes) >= 40_000:
                suite.check("  … and the used connection window is granted again", credit > 0)
        except (OSError, ssl.SSLError, CheckFailed, struct.error) as exc:
            suite.check(name, False, str(exc))
    return suite


# ─── FHIR transport ──────────────────────────────────────────────────────────


def http_replies(tls: ssl.SSLSocket, limit: int) -> tuple[list[int], bool]:
    """Status codes until `limit` replies or the server closes (→ True)."""
    codes: list[int] = []
    buf = b""
    while len(codes) < limit:
        end = buf.find(b"\r\n\r\n")
        if end >= 0:
            need = end + 4
            for line in buf[:end].split(b"\r\n")[1:]:
                if line.lower().startswith(b"content-length:"):
                    need += int(line.split(b":", 1)[1])
            if len(buf) >= need:
                codes.append(int(buf.split(b" ", 2)[1]))
                buf = buf[need:]
                continue
        try:
            chunk = tls.recv(65_536)
        except ssl.SSLEOFError:
            chunk = b""
        if not chunk:
            return codes, True
        buf += chunk
    return codes, False


def fhir_transport_checks(
    suite: Suite, host: str, port: int, cert: pathlib.Path, key: pathlib.Path
) -> None:
    """Requests sent without waiting, and a body over the limit
    (2026-12-22: the second request was dropped, and the rest of a large
    body was read as further requests or ended the TLS session)."""
    get = b"GET /fhir/metadata HTTP/1.1\r\nHost: d\r\n\r\n"

    def post(size: int) -> bytes:
        return (
            b"POST /fhir/DeviceDefinition/$validate HTTP/1.1\r\nHost: d\r\n"
            b"Content-Type: application/fhir+json\r\nContent-Length: %d\r\n\r\n" % size
        ) + b'{"pad":"' + b"x" * (size - 10) + b'"}'

    for name, data, limit, want in (
        ("3 requests sent at once → 3 replies", get * 3, 3, ([200] * 3, False)),
        ("5 requests of 12 KB sent at once → 5 replies", post(12_000) * 5, 5, None),
        ("20 KB body → one 413, then closed", post(20_000), 9, ([413], True)),
        ("1 MB body → one 413, then closed", post(1_000_000), 9, ([413], True)),
    ):
        try:
            with connect(host, port, make_ctx(cert, key)) as tls:
                tls.sendall(data)
                got = http_replies(tls, limit)
            if want is None:
                # Each reply judges the same body, so all five are equal.
                good = len(got[0]) == 5 and len(set(got[0])) == 1 and not got[1]
            else:
                good = got == want
            suite.check(name, good, f"got {got}")
        except (OSError, ssl.SSLError, CheckFailed, ValueError) as exc:
            suite.check(name, False, str(exc))


# ─── Driver ──────────────────────────────────────────────────────────────────


def suite_ssh_banner(host: str, port: int) -> Suite:
    suite = Suite("SSH banner")
    print(f"== SSH identification suite (port {port}) ==")
    data = b""
    try:
        with socket.create_connection((host, port), timeout=5) as sock:
            sock.settimeout(5)
            while b"\n" not in data and len(data) < 256:
                chunk = sock.recv(256)
                if not chunk:
                    break
                data += chunk
    except OSError as exc:
        data = repr(exc).encode()
    suite.check("server sends SSH-2.0 identification within 5 s", data.startswith(b"SSH-2.0-"), repr(data[:64]))
    return suite


def suite_ssh_preauth(host: str, port: int) -> Suite:
    """A silent client must be disconnected by the 30 s pre-auth deadline."""
    suite = Suite("SSH pre-auth deadline")
    print(f"== SSH pre-auth deadline suite (port {port}) ==")
    start = time.monotonic()
    closed_after = None
    try:
        with socket.create_connection((host, port), timeout=5) as sock:
            sock.settimeout(50)
            banner = sock.recv(256)
            # The server may wait for the client's identification before it
            # sends its own, so a silent client can see no banner at all.
            suite.check("banner, when sent, is SSH-2.0",
                        banner == b"" or banner.startswith(b"SSH-2.0-"), repr(banner[:64]))
            if banner == b"":
                closed_after = time.monotonic() - start
            try:
                while True:
                    if not sock.recv(256):
                        closed_after = time.monotonic() - start
                        break
            except socket.timeout:
                pass
            except OSError:
                closed_after = time.monotonic() - start
    except OSError as exc:
        suite.check("connect", False, str(exc))
        return suite
    suite.check("silent pre-auth connection closed within 25-45 s",
                closed_after is not None and 25 <= closed_after <= 45, f"closed_after={closed_after}")
    return suite


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--fhir-port", type=int, default=8443)
    parser.add_argument("--mllp-port", type=int, default=2575)
    parser.add_argument("--dicom-port", type=int, default=11112)
    parser.add_argument("--phd-port", type=int, default=11073)
    parser.add_argument("--grpc-port", type=int, default=50051)
    parser.add_argument(
        "--state-dir",
        type=pathlib.Path,
        default=DEFAULT_STATE_DIR,
        help="directory holding client.crt/client.key (from provision.py)",
    )
    parser.add_argument(
        "--server-cert",
        type=pathlib.Path,
        default=None,
        help="provisioned device certificate to verify the server against (KEYS-5)",
    )
    parser.add_argument("--suites", default="fhir,mllp,fhirdata,dicom,ieee11073,grpc,hl7types")
    parser.add_argument("--ssh-banner-port", type=int, default=0)
    parser.add_argument("--ssh-preauth-port", type=int, default=0)
    args = parser.parse_args()
    global SERVER_CERT
    SERVER_CERT = args.server_cert

    if "LibreSSL" in ssl.OPENSSL_VERSION:
        print(
            f"clients: error: this Python is linked against {ssl.OPENSSL_VERSION}; "
            "LibreSSL cannot negotiate the device's TLS 1.3 Ed25519/"
            "ChaCha20-Poly1305 profile. Use an OpenSSL-backed Python 3 "
            "(e.g. Homebrew python or the project .venv)."
        )
        return 2

    client_cert = args.state_dir / "client.crt"
    client_key = args.state_dir / "client.key"
    if not (client_cert.exists() and client_key.exists()):
        print(
            f"clients: error: {client_cert} / {client_key} missing — "
            "run tools/medical_test_env/provision.py first"
        )
        return 2

    builders = {
        "fhir": lambda: suite_fhir(args.host, args.fhir_port, client_cert, client_key),
        "mllp": lambda: suite_mllp(args.host, args.mllp_port, client_cert, client_key),
        "fhirdata": lambda: suite_fhir_patient_data(
            args.host, args.fhir_port, args.mllp_port, client_cert, client_key, args.state_dir
        ),
        "dicom": lambda: suite_dicom(args.host, args.dicom_port, client_cert, client_key),
        "ieee11073": lambda: suite_ieee11073(args.host, args.phd_port, client_cert, client_key),
        "hl7types": lambda: suite_hl7_types(args.host, args.fhir_port, args.mllp_port, client_cert, client_key),
        "grpc": lambda: suite_grpc(args.host, args.grpc_port, client_cert, client_key),
    }
    selected = [s.strip() for s in args.suites.split(",") if s.strip()]
    unknown = [s for s in selected if s not in builders]
    if unknown:
        print(f"clients: error: unknown suite(s) {unknown}; known: {sorted(builders)}")
        return 2
    suites = [builders[name]() for name in selected]
    if args.ssh_banner_port:
        suites.append(suite_ssh_banner(args.host, args.ssh_banner_port))
    if args.ssh_preauth_port:
        suites.append(suite_ssh_preauth(args.host, args.ssh_preauth_port))

    print()
    failed = 0
    for suite in suites:
        if suite.failures:
            failed += 1
            print(f"{suite.name}: FAIL ({len(suite.failures)} check(s))")
        else:
            print(f"{suite.name}: PASS")
    if failed:
        print(f"clients: {failed}/{len(suites)} suites FAILED")
        return 1
    print(f"clients: all {len(suites)} suites PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
