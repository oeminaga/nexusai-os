#!/usr/bin/env python3
"""Sign NexusAI security-configuration files with detached NXSC records.

The default version-2 record binds (role, device path, counter, body) with both
Ed25519 and ML-DSA-65. The legacy 152-byte Ed25519-only version-1 record requires
`--allow-classical` for explicit N-1 migration.

  0  "NXSC" | 4 version=1 or 2 | 5 role tag | 6..8 zero | 8 counter u64 LE
  16 SHA-256(device path) | 48 SHA-256(body) | 80 body_len u32 LE | 84..88 zero
  88 v1: 64-byte Ed25519 signature; v2: 64-byte Ed25519 + 3309-byte ML-DSA-65

Roles: pin-manifest (tag 3, device slot 0xD605)
       config       (tag 6, device slot 0xD607)
       management   (tag 11, device slots 0xD609 and, for a key change, 0xD60A)

  sign_config.py keygen --out KEY.pem
  sign_config.py pubkey-hex (--key KEY.pem | --openssh id_ed25519.pub)
  sign_config.py sign --key KEY.pem --mldsa-key PQ.pem --file LOCAL \
      --device-path /etc/... --role pin-manifest [--counter N]
  sign_config.py verify --pubkey-hex HEX --mldsa-pubkey PQ.pub --file LOCAL \
      --device-path /etc/... --role pin-manifest

The counter defaults to the current Unix time. Keep signing keys offline;
never commit them. ML-DSA signing needs OpenSSL >= 3.5 on PATH.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import os
import pathlib
import struct
import sys
import time

from sign_ota_manifest import mldsa_sign, mldsa_verify

MAGIC = b"NXSC"
VERSION = 2
VERSION_CLASSICAL = 1
PREFIX_BYTES = 88
ED25519_SIG_BYTES = 64
MLDSA65_SIG_BYTES = 3309
RECORD_BYTES = 152
RECORD_BYTES_HYBRID = PREFIX_BYTES + ED25519_SIG_BYTES + MLDSA65_SIG_BYTES
ROLE_TAGS = {"pin-manifest": 3, "config": 6, "management": 11}


def _crypto():
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import (
            Ed25519PrivateKey,
            Ed25519PublicKey,
        )
    except ImportError as exc:  # pragma: no cover - environment problem
        raise SystemExit(
            "sign_config: the 'cryptography' package is required "
            "(.venv/bin/pip install cryptography)"
        ) from exc
    return serialization, Ed25519PrivateKey, Ed25519PublicKey


def build_prefix(body: bytes, device_path: str, role_tag: int, counter: int, version: int = VERSION) -> bytes:
    prefix = (
        MAGIC
        + bytes([version, role_tag, 0, 0])
        + struct.pack("<Q", counter)
        + hashlib.sha256(device_path.encode()).digest()
        + hashlib.sha256(body).digest()
        + struct.pack("<I", len(body))
        + b"\0" * 4
    )
    assert len(prefix) == PREFIX_BYTES
    return prefix


def sign_detached(
    body: bytes,
    device_path: str,
    role_tag: int,
    counter: int,
    private_key,
    mldsa_key: pathlib.Path | None = None,
    allow_classical: bool = False,
) -> bytes:
    if mldsa_key is None and not allow_classical:
        raise ValueError("hybrid signing needs mldsa_key; use allow_classical only for N-1 migration")
    if mldsa_key is None:
        prefix = build_prefix(body, device_path, role_tag, counter, VERSION_CLASSICAL)
        return prefix + private_key.sign(prefix)
    prefix = build_prefix(body, device_path, role_tag, counter, VERSION)
    return prefix + private_key.sign(prefix) + mldsa_sign(mldsa_key, prefix)


def verify_detached(
    body: bytes,
    record: bytes,
    device_path: str,
    role_tag: int,
    public_key,
    mldsa_pubkey: pathlib.Path | None = None,
    allow_classical: bool = False,
) -> int:
    """Return the counter; raise ValueError on any mismatch or disallowed version."""
    if len(record) < PREFIX_BYTES:
        raise ValueError("record is truncated")
    version = record[4]
    if version == VERSION_CLASSICAL:
        if not allow_classical:
            raise ValueError("classical NXSC v1 requires an explicit migration override")
        expected_len = RECORD_BYTES
    elif version == VERSION:
        expected_len = RECORD_BYTES_HYBRID
    else:
        raise ValueError("unsupported NXSC version")
    if len(record) != expected_len:
        raise ValueError(f"record must be {expected_len} bytes")
    counter = struct.unpack_from("<Q", record, 8)[0]
    if record[:PREFIX_BYTES] != build_prefix(body, device_path, role_tag, counter, version):
        raise ValueError("record does not match this path / role / body")
    try:
        public_key.verify(record[PREFIX_BYTES:PREFIX_BYTES + ED25519_SIG_BYTES], record[:PREFIX_BYTES])
    except Exception as exc:  # cryptography.exceptions.InvalidSignature
        raise ValueError("invalid Ed25519 signature") from exc
    if version == VERSION:
        if mldsa_pubkey is None:
            raise ValueError("NXSC v2 needs mldsa_pubkey")
        if not mldsa_verify(mldsa_pubkey.read_bytes(), record[:PREFIX_BYTES], record[PREFIX_BYTES + ED25519_SIG_BYTES:]):
            raise ValueError("invalid ML-DSA-65 signature")
    return counter


def load_private_key(path: pathlib.Path):
    serialization, Ed25519PrivateKey, _ = _crypto()
    key = serialization.load_pem_private_key(path.read_bytes(), password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise SystemExit("sign_config: the classical signing key must be Ed25519")
    return key


def pubkey_hex_from_private(key) -> str:
    serialization, _, _ = _crypto()
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def pubkey_hex_from_openssh(path: pathlib.Path) -> str:
    blob = base64.b64decode(path.read_text().split()[1])
    if not blob.startswith(b"\x00\x00\x00\x0bssh-ed25519"):
        raise SystemExit("sign_config: not an ssh-ed25519 public key")
    return blob[-32:].hex()


def _cmd_keygen(args) -> int:
    serialization, Ed25519PrivateKey, _ = _crypto()
    out = pathlib.Path(args.out)
    if out.exists():
        raise SystemExit(f"sign_config: refusing to overwrite {out}")
    out.parent.mkdir(parents=True, exist_ok=True)
    pem = Ed25519PrivateKey.generate().private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as fh:
        fh.write(pem)
    print(f"sign_config: wrote {out} (mode 0600)")
    return 0


def _cmd_pubkey_hex(args) -> int:
    if args.key:
        print(pubkey_hex_from_private(load_private_key(pathlib.Path(args.key))))
    else:
        print(pubkey_hex_from_openssh(pathlib.Path(args.openssh)))
    return 0


def _cmd_sign(args) -> int:
    if not args.mldsa_key and not args.allow_classical:
        raise SystemExit("sign_config: hybrid signing needs --mldsa-key; use --allow-classical only for N-1 migration")
    key = load_private_key(pathlib.Path(args.key))
    conf = pathlib.Path(args.file)
    counter = args.counter if args.counter is not None else int(time.time())
    record = sign_detached(
        conf.read_bytes(),
        args.device_path,
        ROLE_TAGS[args.role],
        counter,
        key,
        pathlib.Path(args.mldsa_key) if args.mldsa_key else None,
        args.allow_classical,
    )
    sig_path = pathlib.Path(str(conf) + ".sig")
    sig_path.write_bytes(record)
    print(f"sign_config: wrote {sig_path} role={args.role} counter={counter} version={record[4]}")
    return 0


def _cmd_verify(args) -> int:
    _, _, Ed25519PublicKey = _crypto()
    public_key = Ed25519PublicKey.from_public_bytes(bytes.fromhex(args.pubkey_hex))
    conf = pathlib.Path(args.file)
    record = pathlib.Path(str(conf) + ".sig").read_bytes()
    try:
        counter = verify_detached(
            conf.read_bytes(),
            record,
            args.device_path,
            ROLE_TAGS[args.role],
            public_key,
            pathlib.Path(args.mldsa_pubkey) if args.mldsa_pubkey else None,
            args.allow_classical,
        )
    except ValueError as exc:
        print(f"sign_config: FAIL {exc}", file=sys.stderr)
        return 1
    print(f"sign_config: OK counter={counter} version={record[4]}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("keygen")
    p.add_argument("--out", required=True)
    p.set_defaults(func=_cmd_keygen)
    p = sub.add_parser("pubkey-hex")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--key")
    g.add_argument("--openssh")
    p.set_defaults(func=_cmd_pubkey_hex)
    for name, func in (("sign", _cmd_sign), ("verify", _cmd_verify)):
        p = sub.add_parser(name)
        if name == "sign":
            p.add_argument("--key", required=True)
            p.add_argument("--mldsa-key")
            p.add_argument("--counter", type=int, default=None)
        else:
            p.add_argument("--pubkey-hex", required=True)
            p.add_argument("--mldsa-pubkey")
        p.add_argument("--allow-classical", action="store_true",
                       help="explicit N-1 migration: permit classical NXSC v1")
        p.add_argument("--file", required=True)
        p.add_argument("--device-path", required=True)
        p.add_argument("--role", choices=sorted(ROLE_TAGS), required=True)
        p.set_defaults(func=func)
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
