"""
demo_medical_protocols.py — End-to-end demonstration of all six medical
protocol modules bundled with NexusAI OS.

Run on the device:
    import demo_medical_protocols

Or at the interactive REPL:
    exec(open("demo_medical_protocols.py").read())
"""

import fhir
import hl7
import mllp
import ieee11073
import dicom
import smart_auth


# ── shared demo constants ─────────────────────────────────────────────────────
PATIENT_REF  = "Patient/demo-001"
PATIENT_ID   = "MRN-DEMO-001"
PATIENT_LAST = "Doe"
PATIENT_FIRST = "Jane"
PATIENT_DOB  = "19850315"

HR_VALUE     = "72"
SPO2_VALUE   = "98"
TEMP_VALUE   = "36.8"

CALLING_AE   = "NEXUSAI"
CALLED_AE    = "PACS_SCP"

FHIR_SERVER  = "https://fhir.example.org/r4"
SYSTEM_ID    = b"\x00\x01\x02\x03\x04\x05\x06\x07"   # 8-byte device ID


def _sep(title):
    print()
    print("=" * 56)
    print("  " + title)
    print("=" * 56)


def _show(label, data):
    if isinstance(data, (bytes, bytearray)):
        print("  %-22s  %d bytes" % (label + ":", len(data)))
    else:
        print("  %-22s  %s" % (label + ":", data))


def _to_text(value):
    if value is None:
        return None
    if isinstance(value, str):
        return value
    if isinstance(value, (bytes, bytearray)):
        chars = []
        for b in value:
            chars.append(chr(b))
        return "".join(chars)
    return str(value)


# ── 1. FHIR R4 ───────────────────────────────────────────────────────────────
def demo_fhir():
    _sep("1 / 6  FHIR R4")

    hr_obs = fhir.build_observation(
        "obs-hr-001",
        PATIENT_REF,
        "8867-4",
        "Heart rate",
        HR_VALUE,
        "/min",
    )
    _show("Observation (HR)", hr_obs)

    spo2_obs = fhir.build_observation(
        "obs-spo2-001",
        PATIENT_REF,
        "59408-5",
        "Oxygen saturation",
        SPO2_VALUE,
        "%",
    )
    _show("Observation (SpO2)", spo2_obs)

    bundle = fhir.build_bundle("bundle-demo-001", [hr_obs, spo2_obs])
    _show("Bundle (2 obs)", bundle)


# ── 2. HL7 v2 ────────────────────────────────────────────────────────────────
def demo_hl7():
    _sep("2 / 6  HL7 v2")

    msg = hl7.build_oru_r01(
        "NEXUSAI",
        "WARD-A",
        "EHRS",
        "HOSPITAL",
        "MSG-0001",
        PATIENT_ID,
        PATIENT_LAST,
        PATIENT_FIRST,
        PATIENT_DOB,
        "ORD-0001",
        "VITALS",
        "Vital Signs",
        [
            ("NM", "8867-4",  "Heart rate",         HR_VALUE,   "/min"),
            ("NM", "59408-5", "Oxygen saturation",  SPO2_VALUE, "%"),
            ("NM", "8310-5",  "Body temperature",   TEMP_VALUE, "Cel"),
        ],
    )
    _show("ORU^R01 message", msg)


# ── 3. MLLP ──────────────────────────────────────────────────────────────────
def demo_mllp():
    _sep("3 / 6  MLLP  (HL7 transport layer)")

    raw_hl7 = hl7.build_oru_r01(
        "NEXUSAI",
        "WARD-A",
        "EHRS",
        "HOSPITAL",
        "MSG-0002",
        PATIENT_ID,
        PATIENT_LAST,
        PATIENT_FIRST,
        PATIENT_DOB,
        "ORD-0002",
        "VITALS",
        "Vital Signs",
        [("NM", "8867-4", "Heart rate", HR_VALUE, "/min")],
    )

    framed = mllp.wrap(raw_hl7)
    _show("MLLP framed", framed)
    print("  SB header byte:    0x%02x" % framed[0])
    print("  EB trailer byte:   0x%02x" % framed[-2])

    ack = mllp.build_ack(
        "EHRS",
        "HOSPITAL",
        "NEXUSAI",
        "WARD-A",
        "ACK-0002",
        "MSG-0002",
        0,
        "accepted",
    )
    _show("ACK frame (AA)", ack)


# ── 4. IEEE 11073 ─────────────────────────────────────────────────────────────
def demo_ieee11073():
    _sep("4 / 6  IEEE 11073  (device association)")

    aarq = ieee11073.build_aarq(SYSTEM_ID)
    _show("AARQ (assoc request)", aarq)
    print("  APDU type byte:    0x%02x" % aarq[0])

    prst_measurements = [
        (ieee11073.MDC_PULS_OXIM_PULS_RATE, ieee11073.MDC_DIM_BEAT_PER_MIN, 72, 0),
        (ieee11073.MDC_PULS_OXIM_SAT_O2,    ieee11073.MDC_DIM_PERCENT,      98, 0),
    ]
    prst = ieee11073.build_prst_measurements(prst_measurements, 1)
    _show("PRST (data report)", prst)

    rlrq = ieee11073.build_rlrq(reason=0)
    _show("RLRQ (release request)", rlrq)


# ── 5. DICOM ─────────────────────────────────────────────────────────────────
def demo_dicom():
    _sep("5 / 6  DICOM")

    assoc = dicom.build_associate_rq(CALLING_AE, CALLED_AE)
    _show("A-ASSOCIATE-RQ", assoc)
    print("  PDU type byte:     0x%02x  (expect 0x01)" % assoc[0])

    cecho = dicom.build_cecho_rq(1)
    _show("C-ECHO-RQ", cecho)


# ── 6. SMART on FHIR ─────────────────────────────────────────────────────────
def demo_smart_auth():
    _sep("6 / 6  SMART on FHIR")

    # 32-byte demo private key (all zeros — for wire-format demo only)
    privkey = bytes(32)

    jwt = smart_auth.build_jwt_assertion(
        iss="nexusai-device-client-001",
        sub="nexusai-device-client-001",
        aud=FHIR_SERVER + "/token",
        jti="jti-demo-001",
        exp=9999999999,
        private_key_bytes=privkey,
    )
    if jwt is None:
        print("  JWT assertion:           unavailable (crypto signer not present in this build)")
        jwt_for_request = "mock.demo.jwt"
    else:
        _show("JWT assertion", jwt)
        jwt_for_request = jwt

    token_req = smart_auth.build_token_request_body(jwt_for_request, "system/*.read")
    _show("Token request body", token_req)
    token_req_preview = _to_text(token_req[:80])
    print("  Body preview:      ", token_req_preview, "..." if len(token_req) > 80 else "")

    # Simulate a token response JSON
    mock_resp = b'{"access_token":"tok.abc","token_type":"Bearer","expires_in":3600}'
    access_token = smart_auth.parse_access_token(mock_resp)
    token_type = smart_auth.parse_token_type(mock_resp)
    expires_in = smart_auth.parse_expires_in(mock_resp)
    access_token_text = _to_text(access_token)
    token_type_text = _to_text(token_type)
    print("  access_token:      ", (access_token_text or "?")[:20] + "...")
    print("  token_type:        ", token_type_text or "?")
    print("  expires_in:        ", expires_in)
    if access_token_text:
        print("  Authorization hdr: ", ("Bearer " + access_token_text)[:40] + "...")


# ── Summary ───────────────────────────────────────────────────────────────────
def _summary():
    _sep("Summary")
    modules = ["fhir", "hl7", "mllp", "ieee11073", "dicom", "smart_auth"]
    for m in modules:
        print("  %-16s  imported OK" % m)
    print()
    print("  All 6 medical protocol modules exercised successfully.")
    print("  Connect to a live endpoint with:")
    print("    smart_auth.build_token_request_body(jwt, scope)")
    print("    fhir.build_bundle(id, observations)")
    print("    mllp.wrap(hl7_message)  -> send over TCP port 2575")


# ── Entry point ───────────────────────────────────────────────────────────────
print()
print("NexusAI Medical Protocol Demo")
print("==============================")

demo_fhir()
demo_hl7()
demo_mllp()
demo_ieee11073()
demo_dicom()
demo_smart_auth()
_summary()
