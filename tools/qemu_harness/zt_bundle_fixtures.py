#!/usr/bin/env python3
"""test-cert-bundle fixtures for the zero-trust client policy (2026-12-01).

Makes, under ``--dir`` (all disposable, under .state/):

  tls/server.key + server.crt   device TLS identity (Ed25519, self-signed),
                                baked into the kernel via NEXUSAI_TLS_*_PATH
  tls/client-{a,b,c,d}.key/.crt four Ed25519 mTLS client certificates with
                                fixed serials; client C's certificate is also
                                listed as a bundle CA so the board can match a
                                serial revocation against its issuer
  zt_clients.json               fp = sha256(client cert DER) per client, C's
                                serial, the scope mask granted

and signs five bundles with the dev-only ``mkbundle`` into ``--stage``:

  zt3.nxcb  seq 3 v2  grants A (FHIR read + GraphQL)
  zt4.nxcb  seq 4 v2  revokes A by fingerprint, grants B
  zt5.nxcb  seq 5 v2  grants B, C and D, revokes A by fp and C by serial
                      (D is never revoked: the positive restore proof)
  zt6.nxcb  seq 6 v1  legacy body -> must be refused (version-downgrade)
  zt7.nxcb  seq 7 v2  NO clients and NO revoked fp -> once a client policy
                      was enforced this is an empty allowlist (D refused),
                      never a hand-back to the legacy pins (final review I1)

Private keys never leave ``--dir``; nothing private is printed.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import pathlib
import shlex
import subprocess

from cryptography import x509
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.x509.oid import NameOID

# session.rs: SCOPE_FHIR_READ (1 << 16) | SCOPE_FHIR_GRAPHQL (1 << 18).
FHIR_MASK = 0x50000
SERIALS = {"a": 0x5A0001, "b": 0x5A0002, "c": 0x5A0003, "d": 0x5A0004}


def cert(dirp: pathlib.Path, name: str, cn: str, serial: int) -> bytes:
    key = Ed25519PrivateKey.generate()
    now = datetime.datetime.now(datetime.timezone.utc)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])
    crt = (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(subject)
        .public_key(key.public_key())
        .serial_number(serial)
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=3650))
        .sign(key, None)
    )
    keyp = dirp / f"{name}.key"
    keyp.write_bytes(key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption()))
    keyp.chmod(0o600)
    (dirp / f"{name}.crt").write_bytes(crt.public_bytes(serialization.Encoding.PEM))
    der = crt.public_bytes(serialization.Encoding.DER)
    (dirp / f"{name}.der").write_bytes(der)
    return der


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", required=True)
    ap.add_argument("--stage", required=True)
    ap.add_argument("--tenant", required=True)
    ap.add_argument("--group", required=True)
    ap.add_argument("--mkbundle", required=True, help="mkbundle command line")
    a = ap.parse_args()
    base = pathlib.Path(a.dir)
    tls = base / "tls"
    tls.mkdir(parents=True, exist_ok=True)
    cert(tls, "server", "NexusAI cert-bundle test device", 0x5A0000)
    ders = {n: cert(tls, f"client-{n}", f"zt test client {n}", s) for n, s in SERIALS.items()}
    fps = {n: hashlib.sha256(d).hexdigest() for n, d in ders.items()}
    c_serial = format(SERIALS["c"], "x")
    if len(c_serial) % 2:
        c_serial = "0" + c_serial
    (base / "zt_clients.json").write_text(json.dumps(
        {"fp": fps, "c_serial": c_serial, "mask": FHIR_MASK}, indent=2))

    now = int(datetime.datetime.now(datetime.timezone.utc).timestamp())
    common = {
        "tenant": a.tenant, "group": a.group, "issued_at": now,
        "not_after": now + 31536000, "ca": ["ca.der"],
        "recipients": [
            {"kind": "workstation", "name": "workstation-1", "cert": "workstation.der"},
            {"kind": "recovery", "name": "recovery-1", "cert": "recovery.der"},
        ],
        "revoked": ["aabbcc"], "identities": [],
    }
    (base / "client-c.der").write_bytes(ders["c"])
    grant = lambda n, i: ["--client", f"{fps[n]}:{FHIR_MASK:#x}:{i}"]  # noqa: E731
    plans = [
        ("zt3", {"seq": 3}, grant("a", 1)),
        ("zt4", {"seq": 4}, grant("b", 2) + ["--revoke-fp", fps["a"]]),
        ("zt5", {"seq": 5, "ca": ["ca.der", "client-c.der"], "revoked": ["aabbcc", c_serial]},
         grant("b", 2) + grant("c", 3) + grant("d", 4) + ["--revoke-fp", fps["a"]]),
        ("zt6", {"seq": 6}, ["--v1"]),
        ("zt7", {"seq": 7}, []),
    ]
    mk = shlex.split(a.mkbundle)
    for name, over, flags in plans:
        spec = base / f"{name}.json"
        spec.write_text(json.dumps({**common, **over}))
        subprocess.run(mk + ["bundle", "--signer", str(base / "signer.bin"),  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment
                             "--key", str(base / "signer"), "--spec", str(spec),
                             "-o", str(pathlib.Path(a.stage) / f"{name}.nxcb"), *flags],
                       check=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
