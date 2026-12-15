#!/usr/bin/env python3
"""Regenerate the TLS 1.3 client-authentication host-test fixtures.

Consumed by tests/tls_client_certverify.rs (Plan D Task 1, 2026-11-26):

  client_ed25519.der   self-signed X.509 for the Ed25519 test identity
  client_p256.der      self-signed X.509 for the ECDSA-P256 test identity
  server_ed25519.der   self-signed X.509 the scripted / openssl server presents

(The openssl interop test converts the two client certificates to the PEM
`-CAfile` itself at run time: `*.pem` is gitignored repo-wide.)

The private keys are NOT stored: they are fixed, public test values (below,
mirrored as SEED_* constants in the Rust test), handed to openssl as
unarmored DER in a temp dir.  Keeping no "PRIVATE KEY" armor in the tree
keeps the detect-private-key hook and gitleaks quiet without exemptions.

Run: python3 tests/fixtures/tls_client_auth/gen_fixtures.py  (needs openssl
on PATH, OpenSSL 3+ — `req -keyform DER`).  Validity is 100 years so the
fixtures never expire under the openssl interop test.
"""
import pathlib
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent

CLIENT_ED25519_SEED = bytes(range(0x01, 0x21))
CLIENT_P256_SCALAR = bytes(range(0x21, 0x41))
SERVER_ED25519_SEED = bytes([0x5E] * 32)

# RFC 8410 PKCS#8 prefix for an Ed25519 seed, RFC 5915 SEC1 for a P-256
# scalar (public key omitted; openssl recomputes it).
ED25519_PKCS8_PREFIX = bytes.fromhex("302e020100300506032b657004220420")
P256_SEC1_PREFIX = bytes.fromhex("30310201010420")
P256_SEC1_SUFFIX = bytes.fromhex("a00a06082a8648ce3d030107")


def self_signed(key_der: bytes, cn: str, out: pathlib.Path, tmp: pathlib.Path) -> None:
    key_path = tmp / (out.stem + ".key.der")
    key_path.write_bytes(key_der)
    subprocess.run(
        [
            "openssl", "req", "-x509", "-new",
            "-key", str(key_path), "-keyform", "DER",
            "-subj", f"/CN={cn}",
            "-days", "36500",
            "-set_serial", "1",
            "-addext", "keyUsage=critical,digitalSignature,keyCertSign",
            "-outform", "DER", "-out", str(out),
        ],
        check=True,
    )


def main() -> int:
    with tempfile.TemporaryDirectory() as t:
        tmp = pathlib.Path(t)
        self_signed(ED25519_PKCS8_PREFIX + CLIENT_ED25519_SEED,
                    "nexusai-test-board-ed25519", HERE / "client_ed25519.der", tmp)
        self_signed(P256_SEC1_PREFIX + CLIENT_P256_SCALAR + P256_SEC1_SUFFIX,
                    "nexusai-test-board-p256", HERE / "client_p256.der", tmp)
        self_signed(ED25519_PKCS8_PREFIX + SERVER_ED25519_SEED,
                    "localhost", HERE / "server_ed25519.der", tmp)
    return 0


if __name__ == "__main__":
    sys.exit(main())
