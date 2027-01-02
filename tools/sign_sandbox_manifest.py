#!/usr/bin/env python3
"""
Offline signer for NexusAI OS sandbox capability manifests (UCF SBX-001).

Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4.

Builds the 116-byte NSMF v1 blob consumed by
`kernel::sandbox::manifest::install` (layout documented in
src/kernel/sandbox/manifest.rs) and signs it with an Ed25519 key the
operator keeps offline.  The matching 32-byte raw public key is provisioned
on the device as `nexusai-ops/keys/sandbox.pub.raw` (src/kernel/ops_bundle.rs).
The manifest binds a capability set to the SHA-256 of one exact module, so a
rebuilt `.wasm` must be re-signed.

    offset  size  field
         0     4  magic            = b"NSMF"
         4     2  format_version   = 1
         6     2  reserved         = 0
         8     4  manifest_version (strictly increasing per script_id)
        12     4  script_id        (Wasm and Python apps: 32..63)
        16     4  caps_bits        (Capability repr order, below)
        20    32  source_hash      (SHA-256 of the script / Wasm module bytes)
        52    64  signature        (Ed25519 over SHA-256 of bytes [0..52])

Usage
-----
    python3 tools/sign_sandbox_manifest.py keygen --priv-out k.priv --pub-out k.pub.raw
    python3 tools/sign_sandbox_manifest.py sign --priv k.priv --script-id 40 \
        --version 1 --caps fs-read,fs-write --module hello.wasm --out hello.nsmf
    python3 tools/sign_sandbox_manifest.py verify --pub k.pub.raw \
        --manifest hello.nsmf --module hello.wasm

`keygen` exists for tests and labs.  A production signing key is generated
and held under the operator's key-custody process, never in this repo.

Dependencies: pip install cryptography
"""
from __future__ import annotations

import argparse
import hashlib
import os
import struct
import sys
from pathlib import Path

from sign_ota_manifest import mldsa_sign, mldsa_verify
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import (
    Encoding,
    NoEncryption,
    PrivateFormat,
    PublicFormat,
    load_pem_private_key,
)

MAGIC = b"NSMF"
FORMAT_VERSION = 2
FORMAT_VERSION_CLASSICAL = 1
HEADER_BYTES = 52
TOTAL_BYTES = 116
TOTAL_BYTES_HYBRID = HEADER_BYTES + 64 + 3309

# Bit index = `Capability` repr in src/kernel/sandbox/capability.rs.
CAPS = {
    "network-out": 0,
    "network-in": 1,
    "fs-read": 2,
    "fs-write": 3,
    "phi-read": 4,
    "phi-write": 5,
    "key-export": 6,
    "audit-write": 7,
    "rbac-change": 8,
    "hw-bus": 9,
    # 2026-12-02: microphone capture (speech strategy); the device switch
    # `speech ambient` must also be on.
    "microphone": 10,
    # Continuous listening without a key press / tap (never default).
    "ambient-listen": 11,
    # 2026-12-06: message channel on a medical listener (mllp / ieee11073 /
    # dicom `open()`); the operator switch `medstream enable` must also be on.
    "med-stream": 12,
    # 2026-12-19: the Bluetooth radio from a script (`bluetooth` module);
    # the Admin switch `bt on` must also be on, pairing is never a script's.
    "bluetooth": 13,
    # 2026-12-24 (app medical access), only ever from a signed manifest: ask a
    # hospital's record server, propose results for sending, send them without
    # a person's yes where an Admin allowed it.
    "records-ask": 14,
    "results-send": 15,
    "results-unattended": 16,
    # 2026-12-24: raw records of a hospital's server (`fhir.remote_*`,
    # `hl7.remote_patients`), not part of `records-ask`.
    "records-search": 17,
    # 2026-12-30 (owner: apps get full access to Bluetooth and Wi-Fi): switch
    # the Bluetooth radio, pair, forget; join / save / forget a Wi-Fi network.
    "bluetooth-manage": 18,
    "wifi": 19,
    # 2027-01-01 (owner: an app starts the detector with its own models):
    # `cv2.detect_on` / `detect_off`.
    "detect": 20,
}


def caps_bits(spec: str) -> int:
    bits = 0
    for name in filter(None, (s.strip() for s in spec.split(","))):
        if name not in CAPS:
            raise SystemExit(f"unknown capability {name!r}; known: {', '.join(CAPS)}")
        bits |= 1 << CAPS[name]
    return bits


def build(
    priv: Ed25519PrivateKey,
    script_id: int,
    version: int,
    bits: int,
    module: bytes,
    mldsa_key: Path | None = None,
    allow_classical: bool = False,
) -> bytes:
    if not 1 <= script_id <= 0xFFFF_FFFF:
        raise SystemExit("script id must be 1..2^32-1 (0 is reserved)")
    if not 0 <= version <= 0xFFFF_FFFF:
        raise SystemExit("version must fit u32")
    if mldsa_key is None and not allow_classical:
        raise SystemExit("hybrid signing needs --mldsa-key; use --allow-classical only for N-1 migration")
    format_version = FORMAT_VERSION_CLASSICAL if mldsa_key is None else FORMAT_VERSION
    header = MAGIC + struct.pack("<HHIII", format_version, 0, version, script_id, bits)
    header += hashlib.sha256(module).digest()
    assert len(header) == HEADER_BYTES
    digest = hashlib.sha256(header).digest()
    signature = priv.sign(digest)
    if mldsa_key is not None:
        signature += mldsa_sign(mldsa_key, digest)
    return header + signature


def cmd_keygen(a: argparse.Namespace) -> int:
    sk = Ed25519PrivateKey.generate()
    # Owner-only from creation (no umask window where the key is world
    # readable), and never overwrite an existing key - a signing key is
    # credential material (SOC 2 CC6.1, ISO 27001 A.8.24).
    try:
        fd = os.open(a.priv_out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        raise SystemExit(f"keygen: {a.priv_out} already exists - refusing to overwrite a key")
    with os.fdopen(fd, "wb") as fh:
        fh.write(sk.private_bytes(Encoding.PEM, PrivateFormat.PKCS8, NoEncryption()))
    Path(a.pub_out).write_bytes(sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw))
    print("keygen: lab/test key only - production keys follow the operator's key-custody process",
          file=sys.stderr)
    return 0


def cmd_sign(a: argparse.Namespace) -> int:
    if not a.mldsa_key and not a.allow_classical:
        raise SystemExit("sign: hybrid signing needs --mldsa-key; use --allow-classical only for N-1 migration")
    sk = load_pem_private_key(Path(a.priv).read_bytes(), password=None)
    if not isinstance(sk, Ed25519PrivateKey):
        raise SystemExit("--priv is not an Ed25519 private key")
    blob = build(
        sk,
        a.script_id,
        a.version,
        caps_bits(a.caps),
        Path(a.module).read_bytes(),
        Path(a.mldsa_key) if a.mldsa_key else None,
        a.allow_classical,
    )
    Path(a.out).write_bytes(blob)
    print(f"sign: {a.out} script_id={a.script_id} version={a.version} caps=0x{caps_bits(a.caps):x}")
    return 0


def cmd_verify(a: argparse.Namespace) -> int:
    blob = Path(a.manifest).read_bytes()
    if len(blob) < HEADER_BYTES or blob[:4] != MAGIC:
        print("verify: malformed NSMF manifest", file=sys.stderr)
        return 1
    version = int.from_bytes(blob[4:6], "little")
    if version == FORMAT_VERSION:
        expected_len = TOTAL_BYTES_HYBRID
    elif version == FORMAT_VERSION_CLASSICAL and a.allow_classical:
        expected_len = TOTAL_BYTES
    else:
        print("verify: classical or unsupported NSMF version", file=sys.stderr)
        return 1
    if len(blob) != expected_len:
        print(f"verify: wrong manifest length {len(blob)} (expected {expected_len})", file=sys.stderr)
        return 1
    pub = Ed25519PublicKey.from_public_bytes(Path(a.pub).read_bytes())
    digest = hashlib.sha256(blob[:HEADER_BYTES]).digest()
    try:
        pub.verify(blob[HEADER_BYTES:HEADER_BYTES + 64], digest)
    except InvalidSignature:
        print("verify: Ed25519 signature does not verify against --pub", file=sys.stderr)
        return 1
    if version == FORMAT_VERSION:
        if not a.mldsa_pubkey:
            print("verify: hybrid manifest needs --mldsa-pubkey", file=sys.stderr)
            return 1
        if not mldsa_verify(Path(a.mldsa_pubkey).read_bytes(), digest, blob[HEADER_BYTES + 64:]):
            print("verify: ML-DSA-65 signature does not verify", file=sys.stderr)
            return 1
    if a.module and blob[20:52] != hashlib.sha256(Path(a.module).read_bytes()).digest():
        print("verify: module hash does not match the manifest (re-sign it)", file=sys.stderr)
        return 1
    version, script_id, bits = struct.unpack_from("<III", blob, 8)
    print(f"verify: ok script_id={script_id} version={version} caps=0x{bits:x}")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[1].strip())
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("keygen")
    k.add_argument("--priv-out", required=True)
    k.add_argument("--pub-out", required=True)
    s = sub.add_parser("sign")
    s.add_argument("--priv", required=True)
    s.add_argument("--mldsa-key")
    s.add_argument("--allow-classical", action="store_true")
    s.add_argument("--script-id", type=int, required=True)
    s.add_argument("--version", type=int, required=True)
    s.add_argument("--caps", required=True, help="comma list: " + ",".join(CAPS))
    s.add_argument("--module", required=True)
    s.add_argument("--out", required=True)
    v = sub.add_parser("verify")
    v.add_argument("--pub", required=True)
    v.add_argument("--mldsa-pubkey")
    v.add_argument("--allow-classical", action="store_true")
    v.add_argument("--manifest", required=True)
    v.add_argument("--module")
    a = ap.parse_args(argv)
    return {"keygen": cmd_keygen, "sign": cmd_sign, "verify": cmd_verify}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
