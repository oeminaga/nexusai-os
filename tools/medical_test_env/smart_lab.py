"""The hospital's side of `make test-smart` (2026-12-23): signing keys, the
two apps and the settings files.  `provision.py` stages the files into the
guest image, `smart_e2e.py` makes tokens with the same keys.  Test keys only,
under .state/medical_test_env/ (git-ignored).
"""

from __future__ import annotations

import hashlib
import pathlib

from smart_tokens import Signer, settings

BASE = "https://nexusai-device:8443/fhir"
ISSUER = "https://login.hospital.example/realms/clinical"
DEVICE_PATH = "/var/nxsmart/incoming/smart.conf"
ROUNDS, STATION = "rounds-app", "ward-station"
MAX_TOKEN_SECONDS = 300


def fingerprint(cert_pem: pathlib.Path) -> str:
    from cryptography import x509
    from cryptography.hazmat.primitives.serialization import Encoding

    cert = x509.load_pem_x509_certificate(cert_pem.read_bytes())
    return hashlib.sha256(cert.public_bytes(Encoding.DER)).hexdigest()


def signers(state: pathlib.Path) -> dict[str, Signer]:
    """Kept in the state folder: two programs of one run use them."""
    out = {}
    for kid, alg in (("es-1", "ES384"), ("rs-1", "RS256"), ("pq-1", "ML-DSA-65"), ("es-2", "ES384")):
        out[kid] = Signer(kid, alg, state / f"smart_{kid}.pem")
    return out


def files(state: pathlib.Path, rounds_pin: str, station_pin: str) -> list[tuple[str, bytes, bool]]:
    """(name, body, signature is good), in the order the scenario loads
    them: the signer's counter must rise with every accepted file."""
    k = signers(state)

    def conf(seq: int, *kids: str) -> bytes:
        return settings(seq, BASE, ISSUER, [k[i] for i in kids],
                        {ROUNDS: [rounds_pin], STATION: [station_pin]}, MAX_TOKEN_SECONDS)

    return [
        ("badsig", conf(5, "es-1"), False),
        ("first", conf(5, "es-1", "rs-1", "pq-1"), True),
        ("damaged", b'{"format": "nxsmart/1", "seq": 6', True),
        ("older", conf(4, "es-1"), True),
        ("badkey", conf(6, "es-1").replace(k["es-1"].conf_key()["y"].encode(), k["es-2"].conf_key()["y"].encode()), True),
        ("both", conf(7, "es-1", "es-2"), True),
        ("new", conf(8, "es-2"), True),
    ]
