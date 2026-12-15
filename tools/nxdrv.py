#!/usr/bin/env python3
"""Package and sign static AArch64 EL0 and native EL1 NexusAI drivers."""

from __future__ import annotations

import argparse
import base64
import datetime
import hashlib
import json
import pathlib
import re
import struct
import sys

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import load_pem_private_key

import sign_sandbox_manifest


TRAILER_BYTES = 64
ABI_VERSION = 1
NAME = re.compile(r"[a-z0-9_-]{1,24}\Z")
BUS = re.compile(r"[a-z0-9_-]{1,8}\Z")


def validate_name(value: str, kind: str) -> str:
    pattern = NAME if kind == "driver" else BUS
    if not pattern.fullmatch(value):
        raise ValueError(f"invalid {kind} name: {value!r}")
    return value


def trailer(
    name: str,
    script_id: int,
    bus: str,
    address: int,
    *,
    native_el1: bool = False,
    resident: bool = False,
    irq: bool = False,
) -> bytes:
    validate_name(name, "driver")
    validate_name(bus, "bus")
    if not 32 <= script_id <= 63:
        raise ValueError("script id must be in 32..63")
    if native_el1:
        if bus != "gic":
            raise ValueError("native EL1 modules require --bus gic")
        if not 0 <= address < 1020:
            raise ValueError("GIC interrupt id must be in 0..1019")
        if not (resident or irq):
            raise ValueError("native EL1 modules must be resident and/or IRQ-driven")
    else:
        if bus == "gic" or resident or irq:
            raise ValueError("EL0 packages support only one-shot I2C probes")
        if not 0 <= address <= 0x7F:
            raise ValueError("I2C address must be in 0x00..0x7f")
    body = bytearray(TRAILER_BYTES)
    body[:8] = b"NXDRV001"
    body[8 : 8 + len(name)] = name.encode("ascii")
    struct.pack_into("<I", body, 32, script_id)
    body[36] = 2 if bus == "gic" else 1
    body[37] = len(bus)
    struct.pack_into("<H", body, 38, address)
    struct.pack_into("<I", body, 40, ABI_VERSION)
    flags = int(native_el1) | (int(resident) << 1) | (int(irq) << 2)
    struct.pack_into("<I", body, 52, flags)
    body[44 : 44 + len(bus)] = bus.encode("ascii")
    return bytes(body)


def pack(args: argparse.Namespace) -> int:
    elf = pathlib.Path(args.elf).read_bytes()
    if not elf.startswith(b"\x7fELF"):
        raise ValueError("--elf is not an ELF image")
    output = elf + trailer(
        args.name,
        args.script_id,
        args.bus,
        args.address,
        native_el1=args.native_el1,
        resident=args.resident,
        irq=args.irq,
    )
    pathlib.Path(args.out).write_bytes(output)
    print(f"pack: {args.out} bytes={len(output)} sha256={hashlib.sha256(output).hexdigest()}")
    return 0


def sign(args: argparse.Namespace) -> int:
    private = load_pem_private_key(pathlib.Path(args.priv).read_bytes(), password=None)
    package = pathlib.Path(args.package).read_bytes()
    blob = sign_sandbox_manifest.build(
        private,
        args.script_id,
        args.version,
        sign_sandbox_manifest.caps_bits("hw-bus"),
        package,
        allow_classical=True,
    )
    pathlib.Path(args.out).write_bytes(blob)
    print(f"sign: {args.out} script_id={args.script_id} version={args.version} caps=hw-bus")
    return 0


def verify(args: argparse.Namespace) -> int:
    package = pathlib.Path(args.package).read_bytes()
    blob = pathlib.Path(args.manifest).read_bytes()
    public = Ed25519PublicKey.from_public_bytes(pathlib.Path(args.pub).read_bytes())
    try:
        public.verify(blob[52:], hashlib.sha256(blob[:52]).digest())
    except InvalidSignature:
        print("verify: invalid manifest signature", file=sys.stderr)
        return 1
    if len(blob) != 116 or blob[20:52] != hashlib.sha256(package).digest():
        print("verify: package hash does not match its manifest", file=sys.stderr)
        return 1
    print("verify: ok; package hash and signature match")
    return 0


def public_key(path: str | pathlib.Path) -> bytes:
    raw = pathlib.Path(path).read_bytes()
    if len(raw) != 32:
        raise ValueError("publisher public key must contain exactly 32 raw bytes")
    return raw


def descriptor(package: bytes) -> dict[str, object]:
    if len(package) < TRAILER_BYTES + 4 or not package.startswith(b"\x7fELF"):
        raise ValueError("package is not an ELF with an NXDRV001 descriptor")
    body = package[-TRAILER_BYTES:]
    if body[:8] != b"NXDRV001" or struct.unpack_from("<I", body, 40)[0] != ABI_VERSION:
        raise ValueError("package has no supported NXDRV001 descriptor")
    name = body[8:32].split(b"\0", 1)[0].decode("ascii", "strict")
    bus_len = body[37]
    if not 1 <= bus_len <= 8:
        raise ValueError("descriptor has an invalid bus length")
    bus = body[44 : 44 + bus_len].decode("ascii", "strict")
    flags = struct.unpack_from("<I", body, 52)[0]
    result: dict[str, object] = {
        "name": name,
        "script_id": struct.unpack_from("<I", body, 32)[0],
        "bus": bus,
        "address": struct.unpack_from("<H", body, 38)[0],
        "native_el1": bool(flags & 1),
        "resident": bool(flags & 2),
        "irq": bool(flags & 4),
    }
    expected = trailer(
        name,
        int(result["script_id"]),
        bus,
        int(result["address"]),
        native_el1=bool(flags & 1),
        resident=bool(flags & 2),
        irq=bool(flags & 4),
    )
    if body != expected:
        raise ValueError("descriptor is not canonical or has an unsupported scope")
    return result


def verify_package(package: bytes, manifest: bytes, public: bytes) -> tuple[dict[str, object], int]:
    if len(manifest) != 116 or manifest[:4] != b"NSMF":
        raise ValueError("manifest is malformed")
    try:
        Ed25519PublicKey.from_public_bytes(public).verify(
            manifest[52:], hashlib.sha256(manifest[:52]).digest()
        )
    except InvalidSignature as error:
        raise ValueError("manifest signature is invalid") from error
    if manifest[20:52] != hashlib.sha256(package).digest():
        raise ValueError("package hash does not match its manifest")
    desc = descriptor(package)
    if struct.unpack_from("<I", manifest, 12)[0] != desc["script_id"]:
        raise ValueError("descriptor and manifest script ids differ")
    if struct.unpack_from("<I", manifest, 16)[0] != sign_sandbox_manifest.caps_bits("hw-bus"):
        raise ValueError("manifest does not contain exactly the hw-bus grant")
    return desc, struct.unpack_from("<I", manifest, 8)[0]


def canonical_json(value: object) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def review_payload(
    package: bytes,
    manifest: bytes,
    public: bytes,
    reviewer: str,
    review_date: str,
    targets: list[str],
    evidence: list[str],
) -> dict[str, object]:
    desc, version = verify_package(package, manifest, public)
    if not 1 <= len(reviewer) <= 128 or any(ord(char) < 32 for char in reviewer):
        raise ValueError("reviewer must be 1..128 printable characters")
    if datetime.date.fromisoformat(review_date).isoformat() != review_date:
        raise ValueError("review date must use YYYY-MM-DD")
    if not 1 <= len(targets) <= 16 or any(not 1 <= len(item) <= 64 for item in targets):
        raise ValueError("review requires 1..16 bounded target names")
    if not 1 <= len(evidence) <= 16 or any(not 1 <= len(item) <= 256 for item in evidence):
        raise ValueError("review requires 1..16 bounded evidence locations")
    return {
        "schema": "nexusai-driver-review/1",
        "driver": desc,
        "version": version,
        "package_sha256": hashlib.sha256(package).hexdigest(),
        "manifest_sha256": hashlib.sha256(manifest).hexdigest(),
        "reviewer": reviewer,
        "review_date": review_date,
        "targets": targets,
        "evidence": evidence,
    }


def no_duplicate_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def verify_certificate_bytes(
    public: bytes, certificate: bytes, package: bytes, manifest: bytes
) -> dict[str, object]:
    try:
        document = json.loads(certificate, object_pairs_hook=no_duplicate_object)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError("review certificate is not valid JSON") from error
    if not isinstance(document, dict) or set(document) != {"payload", "signature_algorithm", "signature"}:
        raise ValueError("review certificate has an invalid envelope")
    if document["signature_algorithm"] != "Ed25519" or not isinstance(document["signature"], str):
        raise ValueError("review certificate has an unsupported signature")
    payload = document["payload"]
    if not isinstance(payload, dict):
        raise ValueError("review certificate payload is not an object")
    required = {"reviewer", "review_date", "targets", "evidence"}
    if not required <= payload.keys() or not all(isinstance(payload[key], str) for key in ("reviewer", "review_date")):
        raise ValueError("review certificate is missing reviewer metadata")
    if not isinstance(payload["targets"], list) or not all(isinstance(item, str) for item in payload["targets"]):
        raise ValueError("review targets are invalid")
    if not isinstance(payload["evidence"], list) or not all(isinstance(item, str) for item in payload["evidence"]):
        raise ValueError("review evidence is invalid")
    expected = review_payload(
        package,
        manifest,
        public,
        payload["reviewer"],
        payload["review_date"],
        payload["targets"],
        payload["evidence"],
    )
    if payload != expected:
        raise ValueError("review certificate does not match the package and manifest")
    try:
        signature = base64.b64decode(document["signature"], validate=True)
    except ValueError as error:
        raise ValueError("review signature is not valid base64") from error
    if len(signature) != 64:
        raise ValueError("review signature has an invalid length")
    try:
        Ed25519PublicKey.from_public_bytes(public).verify(signature, canonical_json(payload))
    except InvalidSignature as error:
        raise ValueError("review certificate signature is invalid") from error
    return payload


def certify(args: argparse.Namespace) -> int:
    public = public_key(args.pub)
    package = pathlib.Path(args.package).read_bytes()
    manifest = pathlib.Path(args.manifest).read_bytes()
    payload = review_payload(
        package, manifest, public, args.reviewer, args.review_date, args.target, args.evidence
    )
    private = load_pem_private_key(pathlib.Path(args.priv).read_bytes(), password=None)
    if not isinstance(private, Ed25519PrivateKey):
        raise ValueError("--priv is not an Ed25519 private key")
    document = {
        "payload": payload,
        "signature_algorithm": "Ed25519",
        "signature": base64.b64encode(private.sign(canonical_json(payload))).decode("ascii"),
    }
    verify_certificate_bytes(public, canonical_json(document), package, manifest)
    pathlib.Path(args.out).write_bytes(json.dumps(document, indent=2, sort_keys=True).encode("utf-8") + b"\n")
    print(f"certify: {args.out} driver={payload['driver']['name']} version={payload['version']}")
    return 0


def verify_cert(args: argparse.Namespace) -> int:
    payload = verify_certificate_bytes(
        public_key(args.pub),
        pathlib.Path(args.certificate).read_bytes(),
        pathlib.Path(args.package).read_bytes(),
        pathlib.Path(args.manifest).read_bytes(),
    )
    print(f"verify-cert: ok; driver={payload['driver']['name']} version={payload['version']}")
    return 0


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(dest="command", required=True)
    pack_parser = commands.add_parser("pack", help="append a signed-scope descriptor to an ELF")
    pack_parser.add_argument("--elf", required=True)
    pack_parser.add_argument("--name", required=True)
    pack_parser.add_argument("--script-id", type=int, required=True)
    pack_parser.add_argument("--bus", required=True)
    pack_parser.add_argument("--address", type=lambda value: int(value, 0), required=True)
    pack_parser.add_argument("--out", required=True)
    pack_parser.add_argument("--native-el1", action="store_true", help="load as a privileged native module")
    pack_parser.add_argument("--resident", action="store_true", help="poll from the service pump")
    pack_parser.add_argument("--irq", action="store_true", help="dispatch interrupts to the module")
    pack_parser.set_defaults(function=pack)
    sign_parser = commands.add_parser("sign", help="sign a package with an hw-bus NSMF grant")
    sign_parser.add_argument("--priv", required=True)
    sign_parser.add_argument("--package", required=True)
    sign_parser.add_argument("--script-id", type=int, required=True)
    sign_parser.add_argument("--version", type=int, required=True)
    sign_parser.add_argument("--out", required=True)
    sign_parser.set_defaults(function=sign)
    verify_parser = commands.add_parser("verify", help="verify a package and NSMF signature")
    verify_parser.add_argument("--pub", required=True)
    verify_parser.add_argument("--package", required=True)
    verify_parser.add_argument("--manifest", required=True)
    verify_parser.set_defaults(function=verify)
    certify_parser = commands.add_parser("certify", help="sign a publisher review of an exact package")
    certify_parser.add_argument("--priv", required=True)
    certify_parser.add_argument("--pub", required=True)
    certify_parser.add_argument("--package", required=True)
    certify_parser.add_argument("--manifest", required=True)
    certify_parser.add_argument("--reviewer", required=True)
    certify_parser.add_argument("--review-date", required=True)
    certify_parser.add_argument("--target", action="append", required=True)
    certify_parser.add_argument("--evidence", action="append", required=True)
    certify_parser.add_argument("--out", required=True)
    certify_parser.set_defaults(function=certify)
    cert_parser = commands.add_parser("verify-cert", help="verify a publisher review and package offline")
    cert_parser.add_argument("--pub", required=True)
    cert_parser.add_argument("--certificate", required=True)
    cert_parser.add_argument("--package", required=True)
    cert_parser.add_argument("--manifest", required=True)
    cert_parser.set_defaults(function=verify_cert)
    return root


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    try:
        return args.function(args)
    except (OSError, ValueError) as error:
        print(f"nxdrv: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
