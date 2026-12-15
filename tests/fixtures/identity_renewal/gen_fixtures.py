#!/usr/bin/env python3
"""Regenerate the renewed-identity host-test fixtures.

Consumed by tests/real_modules.rs `identity_renewal_tests` (Plan D Task 3,
2026-11-26): the board adopts a renewed TLS identity certificate from a
verified trust bundle only when it carries the board's key and a strictly
later notAfter.  Every fixture is a self-signed X.509 (the board never
validates its OWN chain; only the SPKI and the validity window matter):

  a_provisioned.der  key A, notAfter 2030-01-01  (the build-embedded cert)
  a_renewed.der      key A, notAfter 2035-01-01  (a renewal)
  a_renewed_2040.der key A, notAfter 2040-01-01  (a second renewal)
  a_older.der        key A, notAfter 2028-01-01  (older than provisioned)
  b_renewed.der      key B, notAfter 2035-01-01  (another board's key)
  a_expired.der      key A, notAfter 2026-01-01  (already past: a planted
                     overlay must not be served once the clock is set)
  a_future.der       key A, notBefore 2034-01-01, notAfter 2045-01-01
                     (not valid yet: never adopted while the clock is set,
                     Task 3 review m2)

The private keys are NOT stored: they are fixed public test values (below,
mirrored as constants in the Rust test), handed to openssl as unarmored DER
in a temp dir, as tests/fixtures/tls_client_auth/gen_fixtures.py does.

Run: python3 tests/fixtures/identity_renewal/gen_fixtures.py  (OpenSSL >= 3.4
for `req -not_before/-not_after`).
"""
import pathlib
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent

KEY_A_SEED = bytes(range(0x41, 0x61))
KEY_B_SEED = bytes([0x6B] * 32)
ED25519_PKCS8_PREFIX = bytes.fromhex("302e020100300506032b657004220420")

FIXTURES = [
    ("a_provisioned.der", KEY_A_SEED, "20300101000000Z"),
    ("a_renewed.der", KEY_A_SEED, "20350101000000Z"),
    ("a_renewed_2040.der", KEY_A_SEED, "20400101000000Z"),
    ("a_older.der", KEY_A_SEED, "20280101000000Z"),
    ("b_renewed.der", KEY_B_SEED, "20350101000000Z"),
    ("a_expired.der", KEY_A_SEED, "20260101000000Z"),
    ("a_future.der", KEY_A_SEED, "20450101000000Z", "20340101000000Z"),
]


def main() -> int:
    with tempfile.TemporaryDirectory() as t:
        tmp = pathlib.Path(t)
        for index, (name, seed, not_after, *rest) in enumerate(FIXTURES, start=1):
            not_before = rest[0] if rest else "20240101000000Z"
            key = tmp / f"{index}.key.der"
            key.write_bytes(ED25519_PKCS8_PREFIX + seed)
            subprocess.run(
                [
                    "openssl", "req", "-x509", "-new",
                    "-key", str(key), "-keyform", "DER",
                    "-subj", "/CN=NXTEST-BOARD-0001",
                    "-not_before", not_before, "-not_after", not_after,
                    "-set_serial", str(index),
                    "-addext", "keyUsage=critical,digitalSignature",
                    "-outform", "DER", "-out", str(HERE / name),
                ],
                check=True,
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
