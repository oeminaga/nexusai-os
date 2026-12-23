"""JWT access tokens and SMART settings files for tests (2026-12-23).

Plays the hospital's authorization server.  Shares no code with the kernel:
the signatures come from the `cryptography` package, so a token the device
accepts was made by an independent implementation.  Test keys only.
"""

from __future__ import annotations

import base64
import json
import os
import pathlib

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, mldsa, padding, rsa
from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


class Signer:
    """One signing key of the hospital's server."""

    def __init__(self, kid: str, alg: str, keep: pathlib.Path | None = None):
        """With `keep` the private key is read from, or written to, a file."""
        self.kid, self.alg = kid, alg
        if keep and keep.exists():
            self.key = serialization.load_pem_private_key(keep.read_bytes(), None)
            return
        if alg in ("RS256", "RS384"):
            self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        elif alg == "ES384":
            self.key = ec.generate_private_key(ec.SECP384R1())
        elif alg == "ML-DSA-65":
            self.key = mldsa.MLDSA65PrivateKey.generate()
        else:
            raise ValueError(alg)
        if keep:
            pem = self.key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            )
            with open(os.open(keep, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "wb") as f:
                f.write(pem)

    def conf_key(self) -> dict:
        """The public half, as the settings file lists it."""
        pub = self.key.public_key()
        out = {"kid": self.kid, "alg": self.alg}
        if self.alg.startswith("RS"):
            n = pub.public_numbers()
            out["n"] = b64(n.n.to_bytes((n.n.bit_length() + 7) // 8, "big"))
            out["e"] = b64(n.e.to_bytes((n.e.bit_length() + 7) // 8, "big"))
        elif self.alg == "ES384":
            n = pub.public_numbers()
            out["x"], out["y"] = b64(n.x.to_bytes(48, "big")), b64(n.y.to_bytes(48, "big"))
        else:
            out["pub"] = b64(pub.public_bytes_raw())
        return out

    def sign(self, data: bytes) -> bytes:
        if self.alg == "RS256":
            return self.key.sign(data, padding.PKCS1v15(), hashes.SHA256())
        if self.alg == "RS384":
            return self.key.sign(data, padding.PKCS1v15(), hashes.SHA384())
        if self.alg == "ES384":
            r, s = decode_dss_signature(self.der_es384(data))
            return r.to_bytes(48, "big") + s.to_bytes(48, "big")
        return self.key.sign(data)

    def der_es384(self, data: bytes) -> bytes:
        return self.key.sign(data, ec.ECDSA(hashes.SHA384()))

    def token(self, claims: dict, **header) -> str:
        head = {"alg": self.alg, "kid": self.kid, "typ": "at+jwt", **header}
        text = b64(json.dumps(head).encode()) + "." + b64(json.dumps(claims).encode())
        return text + "." + b64(self.sign(text.encode()))


def settings(seq: int, base_url: str, issuer: str, signers: list[Signer],
             clients: dict[str, list[str]], max_token_seconds: int = 300) -> bytes:
    """A settings file.  `clients` = client id -> certificate SHA-256, hex."""
    root = issuer.split("/realms/")[0]
    return json.dumps({
        "format": "nxsmart/1",
        "seq": seq,
        "base_url": base_url,
        "issuer": issuer,
        "authorization_endpoint": root + "/authorize",
        "token_endpoint": root + "/token",
        "capabilities": ["launch-standalone", "launch-ehr", "client-confidential-asymmetric",
                         "permission-user", "permission-v2"],
        "grants": ["authorization_code", "client_credentials"],
        "max_token_seconds": max_token_seconds,
        "keys": [s.conf_key() for s in signers],
        "clients": [{"id": i, "certs": c} for i, c in clients.items()],
    }, indent=1).encode()
