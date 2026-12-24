"""tools/medical_lab_hospital.py: the made-up hospital for a board test."""
import json
import os
import sys

import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", "tools"))
import medical_lab_hospital as lab  # noqa: E402

hospital = lab.hospital


@pytest.fixture(autouse=True)
def _address():
    was = hospital.HOST, hospital.BIND
    yield
    hospital.HOST, hospital.BIND = was


def console_copy():
    key = ec.generate_private_key(ec.SECP384R1())
    pem = hospital.make_client_cert("nexusai-device", key).public_bytes(serialization.Encoding.PEM).decode()
    jwks = '{"keys":[{"kty":"EC","crv":"P-384","kid":"k1","x":"' + "A" * 64 + '","y":"' + "B" * 64 + '"}]}'
    # Broken at the width of a terminal, with CRs, as copied from a serial console.
    broken = "\r\n".join(jwks[i:i + 80] for i in range(0, len(jwks), 80))
    return f"medical remote: key set\r\n{broken}\r\n" + pem.replace("\n", "\r\n") + "nexusai> "


def test_the_key_is_read_from_a_console_copy(tmp_path):
    lab.save_device(console_copy(), str(tmp_path))
    assert lab.LabHospital([], str(tmp_path)).jwks["keys"][0]["y"] == "B" * 64
    hospital.x509.load_pem_x509_certificate((tmp_path / "device.pem").read_bytes())


def test_half_a_copy_registers_nothing(tmp_path):
    for text in ("", console_copy().split("-----BEGIN")[0]):
        with pytest.raises(ValueError):
            lab.save_device(text, str(tmp_path))
    assert not list(tmp_path.iterdir())


def test_certificates_stay_until_the_address_changes(tmp_path):
    one = lab.certificates("192.168.1.5", str(tmp_path))
    assert lab.certificates("192.168.1.5", str(tmp_path)) == one
    assert lab.certificates("192.168.1.6", str(tmp_path)) != one
    assert (tmp_path / "fhir.pem").stat().st_mode & 0o077 == 0


def test_it_serves_the_patients_and_prints_the_commands(tmp_path):
    h, web, _, stop, lines = lab.start("127.0.0.1", "127.0.0.1", (0, 0), str(tmp_path))
    try:
        assert f"https://127.0.0.1:{h.port}/fhir/r4 client=" in lines[0] and "leaf=" in lines[1]
        found = json.loads(h.answer("/fhir/r4/Patient?family=Miller"))["entry"]
        assert [e["resource"]["id"] for e in found] == ["a1", "a2"]
        assert "Miller^Ann" in h.pdq["MRN-a1"][0]
        assert h.jwks is None
        assert lab.reachable("127.0.0.1", h.port) is None
        assert lab.reachable("127.0.0.1", 1)
    finally:
        stop.set()
        web.shutdown()


def test_a_request_cannot_steer_the_terminal():
    assert lab.printable("fhir GET /x\x1b[2J\r\n\x9b1m\u202eM\u00fcller") == "fhir GET /x?[2J???1m?M\u00fcller"
    assert len(lab.printable("a" * 9999)) == 300
