#!/usr/bin/env python3
"""
Differential X.509 fixture generator for the NexusAI audit toolkit.

Generates a set of Ed25519 and P-256 certificates using the Python
`cryptography` library (which wraps OpenSSL), extracts the canonical
SPKI bytes per RFC 5280, and emits a JSON fixture file.  A companion
Rust test (`audit_differential_tests::vectors_round_trip`) loads the
fixture and asserts our hand-rolled `x509_spki::parse_*_spki` parsers
extract exactly the same SPKI bytes.

Why differential testing matters: an external auditor will probe the
parser with inputs from a *different* implementation to find disagree-
ments.  Disagreements are the exact shape of CVEs in TLS stacks
(Heartbleed, the various OpenSSL ASN.1 issues, the GnuTLS off-by-ones).
By generating the fixture from a well-known reference and asserting
the parsers agree byte-for-byte, we catch the same class of issue
before the audit runs.

The fixture also includes a battery of *malformed* certificates the
reference rejects — round-trip rule: if `cryptography` refuses to load
a blob, our parser must not return Some().  Failure modes that pass
cryptography but fail our parser (or vice versa) are the audit's prize.

Usage:
    # Regenerate fixtures (run once when reference impl changes):
    python3 tools/audit_differential.py generate

    # Run the cross-check (cargo path is the authoritative pass/fail):
    cargo test-host audit_differential_tests
"""

from __future__ import annotations

import argparse
import base64
import datetime as _dt
import hashlib
import json
import pathlib
import sys
from typing import Optional

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
FIXTURE_PATH = REPO_ROOT / "tests" / "audit" / "x509_fixtures.json"


def _hex(b: bytes) -> str:
    return b.hex()


def _b64(b: bytes) -> str:
    return base64.b64encode(b).decode("ascii")


def _load_cryptography():
    """Lazy-import + version-gate `cryptography`.  Older versions don't
    expose every primitive we need; the fixture generation fails fast
    rather than silently producing partial coverage.
    """
    try:
        from cryptography import x509
        from cryptography.hazmat.primitives import serialization, hashes
        from cryptography.hazmat.primitives.asymmetric import ed25519, ec
    except ImportError as e:
        sys.exit(
            "audit_differential: missing 'cryptography' package; install "
            "with `pip install cryptography>=3.0` and re-run."
        )
    return x509, serialization, hashes, ed25519, ec


def _spki_der_from_cert(cert_obj) -> bytes:
    """Extract the SubjectPublicKeyInfo DER from a parsed cert.

    `cryptography.x509.Certificate.public_key()` gives a key object;
    serialising it with `Encoding.DER, PublicFormat.SubjectPublicKeyInfo`
    produces the canonical RFC 5280 SPKI bytes — same shape our kernel
    parser walks the cert to find.
    """
    from cryptography.hazmat.primitives import serialization
    pk = cert_obj.public_key()
    return pk.public_bytes(
        encoding=serialization.Encoding.DER,
        format=serialization.PublicFormat.SubjectPublicKeyInfo,
    )


def _generate_cert(kind: str, hostname: str, *, validity_days: int = 30) -> bytes:
    """Generate a self-signed leaf certificate.  Returns the cert DER.

    Self-signed is fine here — we're testing parser shape, not chain
    validation.  Each cert is fresh per call so SPKI bytes differ across
    generations.
    """
    x509, serialization, hashes, ed25519, ec = _load_cryptography()
    if kind == "ed25519":
        priv = ed25519.Ed25519PrivateKey.generate()
        sig_alg = None  # ed25519 takes None for hash_algorithm
    elif kind == "p256":
        priv = ec.generate_private_key(ec.SECP256R1())
        sig_alg = hashes.SHA256()
    else:
        raise ValueError(f"unknown kind: {kind}")

    name = x509.Name([
        x509.NameAttribute(x509.NameOID.COMMON_NAME, hostname),
    ])
    not_before = _dt.datetime.now(_dt.timezone.utc) - _dt.timedelta(minutes=1)
    not_after = not_before + _dt.timedelta(days=validity_days)

    builder = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)  # self-signed
        .public_key(priv.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(not_before)
        .not_valid_after(not_after)
        .add_extension(
            x509.SubjectAlternativeName([x509.DNSName(hostname)]),
            critical=False,
        )
    )
    cert = builder.sign(private_key=priv, algorithm=sig_alg)
    return cert.public_bytes(serialization.Encoding.DER)


def _entry(kind: str, der: bytes, *, accept: bool, label: str) -> dict:
    """Shape one fixture row.

    Includes the cert DER (as hex), the canonical SPKI DER (also hex),
    and the *raw public-key* extracted from the SPKI — the latter is
    what our parser actually returns.  The Rust side compares against
    `pubkey_hex` byte-for-byte.
    """
    e = {
        "kind": kind,
        "label": label,
        "accept": accept,
        "cert_der_hex": _hex(der),
        "cert_der_sha256": hashlib.sha256(der).hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    }
    if not accept:
        return e
    # Walk the cert to extract SPKI + raw key bytes.
    from cryptography import x509 as _x509
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ed25519, ec
    cert = _x509.load_der_x509_certificate(der)
    spki = _spki_der_from_cert(cert)
    e["spki_der_hex"] = _hex(spki)
    pk = cert.public_key()
    if isinstance(pk, ed25519.Ed25519PublicKey):
        raw = pk.public_bytes(
            encoding=serialization.Encoding.Raw,
            format=serialization.PublicFormat.Raw,
        )
    elif isinstance(pk, ec.EllipticCurvePublicKey):
        # Uncompressed point encoding — what our P-256 parser returns.
        raw = pk.public_bytes(
            encoding=serialization.Encoding.X962,
            format=serialization.PublicFormat.UncompressedPoint,
        )
    else:
        raise ValueError(f"unexpected public-key type: {type(pk).__name__}")
    e["pubkey_hex"] = _hex(raw)
    return e


def _generate_malformed() -> list[dict]:
    """Hand-curated malformed inputs the parser MUST reject.

    Each entry's `accept: False` tells the Rust side that
    `parse_*_spki(cert) == None` is required.  These are the corner
    cases auditors poke at — over-large lengths, missing fields,
    truncations, wrong OIDs, etc.
    """
    cases: list[dict] = []
    # 1. Empty input.
    cases.append({
        "kind": "malformed",
        "label": "empty",
        "accept": False,
        "cert_der_hex": "",
        "cert_der_sha256": hashlib.sha256(b"").hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    })
    # 2. Pure noise with valid-looking outer SEQUENCE.
    noise = bytes([0x30, 0x82, 0x01, 0x00] + [0xAA] * 256)
    cases.append({
        "kind": "malformed",
        "label": "outer-sequence-noise-body",
        "accept": False,
        "cert_der_hex": _hex(noise),
        "cert_der_sha256": hashlib.sha256(noise).hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    })
    # 3. Truncated to first 2 bytes.
    trunc = bytes([0x30, 0x82])
    cases.append({
        "kind": "malformed",
        "label": "truncated-2-bytes",
        "accept": False,
        "cert_der_hex": _hex(trunc),
        "cert_der_sha256": hashlib.sha256(trunc).hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    })
    # 4. Length prefix claiming 16 MiB — must never trigger an alloc.
    huge = bytes([0x30, 0x83, 0x01, 0x00, 0x00])
    cases.append({
        "kind": "malformed",
        "label": "outer-length-16MiB",
        "accept": False,
        "cert_der_hex": _hex(huge),
        "cert_der_sha256": hashlib.sha256(huge).hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    })
    # 5. Indefinite-length — DER (vs. BER) must reject these.
    indef = bytes([0x30, 0x80, 0x00, 0x00])
    cases.append({
        "kind": "malformed",
        "label": "indefinite-length",
        "accept": False,
        "cert_der_hex": _hex(indef),
        "cert_der_sha256": hashlib.sha256(indef).hexdigest(),
        "spki_der_hex": "",
        "pubkey_hex": "",
    })
    return cases


def cmd_generate(args: argparse.Namespace) -> int:
    """Regenerate the fixture JSON.  Idempotent up to RNG output for
    the per-call certs (the certs themselves change every time, but
    their *shape* is stable, so the Rust test passes on every fresh
    generation).
    """
    _load_cryptography()  # fail fast if dependency is missing
    FIXTURE_PATH.parent.mkdir(parents=True, exist_ok=True)

    entries: list[dict] = []
    # Valid certs — vary count + hostname to expose any input-length
    # sensitivity in the parser.
    for i in range(args.count):
        host = f"audit-{i:03d}.example.com"
        entries.append(_entry(
            "ed25519",
            _generate_cert("ed25519", host),
            accept=True,
            label=f"ed25519-fresh-{i:03d}",
        ))
        entries.append(_entry(
            "p256",
            _generate_cert("p256", host),
            accept=True,
            label=f"p256-fresh-{i:03d}",
        ))

    # Malformed inputs — must round-trip as REJECTED on both sides.
    entries.extend(_generate_malformed())

    fixture = {
        "schema_version": 1,
        "generator": "tools/audit_differential.py",
        "generated_at_utc": _dt.datetime.now(_dt.timezone.utc).isoformat(),
        "reference_implementation": "python-cryptography (OpenSSL backend)",
        "entries": entries,
    }
    FIXTURE_PATH.write_text(json.dumps(fixture, indent=2, sort_keys=True) + "\n")
    print(f"audit_differential: wrote {len(entries)} fixture entries to "
          f"{FIXTURE_PATH.relative_to(REPO_ROOT)}")
    print(
        "Next step: `cargo test-host audit_differential_tests` to verify our "
        "parser agrees with the reference."
    )
    return 0


def cmd_inspect(args: argparse.Namespace) -> int:
    """Print a one-line summary of the existing fixture."""
    if not FIXTURE_PATH.exists():
        print(f"audit_differential: no fixture at {FIXTURE_PATH}; run "
              "`generate` first.", file=sys.stderr)
        return 2
    fixture = json.loads(FIXTURE_PATH.read_text())
    accept = sum(1 for e in fixture["entries"] if e["accept"])
    reject = sum(1 for e in fixture["entries"] if not e["accept"])
    print(f"fixture entries: {len(fixture['entries'])} "
          f"(accept={accept}, reject={reject})")
    print(f"generated:       {fixture['generated_at_utc']}")
    print(f"reference:       {fixture['reference_implementation']}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="audit_differential.py",
        description="Differential X.509 fixture generator for the audit toolkit.",
    )
    sub = p.add_subparsers(dest="cmd", required=True)
    sp_gen = sub.add_parser("generate",
                            help="regenerate fixture JSON from python-cryptography")
    sp_gen.add_argument("--count", type=int, default=20,
                        help="number of certs per kind (default 20 of each)")
    sp_gen.set_defaults(func=cmd_generate)
    sp_ins = sub.add_parser("inspect",
                            help="print a summary of the existing fixture")
    sp_ins.set_defaults(func=cmd_inspect)
    return p


def main(argv: Optional[list[str]] = None) -> int:
    args = build_parser().parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
