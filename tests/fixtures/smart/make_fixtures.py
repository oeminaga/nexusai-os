#!/usr/bin/env python3
"""Make the SMART token fixtures (2026-12-23): one token per algorithm and
the settings file that names their keys.  Run from anywhere; needs the
`cryptography` package (>= 47, for ML-DSA).  Every run makes new keys, and
no private key is ever written.
"""

import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "tools" / "medical_test_env"))

from smart_tokens import Signer, b64, settings  # noqa: E402

BASE = "https://monitor-12.hospital.example:8443/fhir"
ISSUER = "https://login.hospital.example/realms/clinical"
CLAIMS = {
    "iss": ISSUER, "aud": BASE, "iat": 1798041600, "exp": 1798041900,
    "client_id": "rounds-app", "sub": "dr-7", "scope": "user/Patient.rs",
}


def main() -> None:
    signers = [Signer(a.lower(), a) for a in ("RS256", "RS384", "ES384", "ML-DSA-65")]
    (HERE / "smart.conf").write_bytes(
        settings(1, BASE, ISSUER, signers, {"rounds-app": ["a1" * 32]}) + b"\n")
    for s in signers:
        (HERE / f"{s.kid}.jwt").write_text(s.token(CLAIMS) + "\n")
    es = signers[2]
    text = es.token(CLAIMS).rsplit(".", 1)[0]
    # The same key and a valid signature, in the encoding X.509 uses.
    (HERE / "es384-der.jwt").write_text(text + "." + b64(es.der_es384(text.encode())) + "\n")


if __name__ == "__main__":
    main()
