#!/usr/bin/env python3
"""
Offline signer for NexusAI OS network-policy manifests (UCF NET-001).

Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4.

Builds the binary blob consumed by `kernel::net_policy::manifest::install`
and signs it with an Ed25519 private key the operator keeps offline.  The
matching public key is provisioned onto the device once at boot via
`kernel::net_policy::manifest::set_manifest_pubkey()`.

Wire format (matches `src/kernel/net_policy/manifest.rs`, all little-endian
unless noted):

    offset                size  field
    --------------------  ----  -----------------------------------------
    0                        4  magic            = b"NPMF"
    4                        2  format_version   = 1
    6                        2  reserved         = 0
    8                        4  manifest_version (monotonically increasing)
    12                       2  num_hosts        (≤ 128)
    14                       2  num_cidrs        (≤ 32)
    16  start                N  host entries:
                                  each: [len:u16 LE][bytes:len]
    end-of-hosts             M  cidr entries:
                                  each: [network:u32 BE][prefix:u8]
    tail-64                 64  signature (Ed25519 over SHA-256 of every
                                            byte before this field)

Caps in the kernel: MAX_HOSTS = 128, MAX_CIDRS = 32, MAX_HOST_LEN = 255.

Usage
-----

    # 1. Generate an offline keypair (do this ONCE, store the private key
    #    in your HSM / offline vault).
    python3 sign_net_policy_manifest.py keygen \
        --priv-out net_policy_signer.priv \
        --pub-out  net_policy_signer.pub

    # 2. Sign a manifest.
    python3 sign_net_policy_manifest.py sign \
        --priv      net_policy_signer.priv \
        --version   2 \
        --hosts     api.openai.com,api.anthropic.com,grafana.internal \
        --cidrs     10.0.0.0/8,172.16.0.0/12 \
        --out       net_policy_v2.bin

    # 3. Verify the produced manifest before shipping (sanity check).
    python3 sign_net_policy_manifest.py verify \
        --pub net_policy_signer.pub \
        --in  net_policy_v2.bin

The device's first allow-list provisioning is a chicken-and-egg problem —
typical resolutions:

    * Bake the trust-anchor public key into the kernel at build time
      (security_config.rs / branding.rs).
    * Ship the first manifest as part of the OTA payload that arrives
      via the existing UPD-001 signed-update channel (the OTA flow is
      already verified, so the bundled net-policy manifest inherits its
      trust path).

Dependencies
------------
    pip install cryptography
"""
from __future__ import annotations

import argparse
import hashlib
import struct
import sys
from pathlib import Path
from typing import List, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from sign_ota_manifest import mldsa_sign, mldsa_verify

try:
    from cryptography.hazmat.primitives.asymmetric.ed25519 import (
        Ed25519PrivateKey,
        Ed25519PublicKey,
    )
    from cryptography.hazmat.primitives.serialization import (
        Encoding,
        NoEncryption,
        PrivateFormat,
        PublicFormat,
        load_pem_private_key,
        load_pem_public_key,
    )
except ImportError:
    print(
        "error: missing dependency `cryptography`. install with:\n"
        "    pip install cryptography",
        file=sys.stderr,
    )
    sys.exit(2)


# Must match src/kernel/net_policy/mod.rs.
MAX_HOSTS = 128
MAX_CIDRS = 32
MAX_HOST_LEN = 255

# Must match src/kernel/net_policy/manifest.rs.
MAGIC = b"NPMF"
FORMAT_VERSION = 2
FORMAT_VERSION_CLASSICAL = 1
HEADER_BYTES = 16
SIGNATURE_BYTES = 64
HYBRID_SIG_BYTES = 64 + 3309
CIDR_ENTRY_BYTES = 5


# ---------------------------------------------------------------------------
# Manifest building
# ---------------------------------------------------------------------------


def parse_cidr(s: str) -> Tuple[int, int]:
    """Parse 'a.b.c.d/n' into (network_u32_be, prefix). Raises ValueError."""
    if "/" not in s:
        raise ValueError(f"missing '/' in CIDR: {s!r}")
    ip_str, prefix_str = s.split("/", 1)
    octets = ip_str.split(".")
    if len(octets) != 4:
        raise ValueError(f"IPv4 must have 4 octets: {s!r}")
    parts = []
    for o in octets:
        if not o.isdigit():
            raise ValueError(f"non-digit in octet: {o!r}")
        v = int(o)
        if not 0 <= v <= 255:
            raise ValueError(f"octet out of range: {v}")
        parts.append(v)
    if not prefix_str.isdigit():
        raise ValueError(f"non-digit in prefix: {prefix_str!r}")
    prefix = int(prefix_str)
    if not 0 <= prefix <= 32:
        raise ValueError(f"prefix out of range: {prefix}")
    network = (parts[0] << 24) | (parts[1] << 16) | (parts[2] << 8) | parts[3]
    return network, prefix


def build_unsigned_blob(
    manifest_version: int, hosts: List[str], cidrs: List[Tuple[int, int]], format_version: int = FORMAT_VERSION
) -> bytes:
    """Produce the bytes that will be SHA-256'd and signed (everything except
    the trailing 64-byte signature)."""
    if manifest_version <= 0 or manifest_version > 0xFFFF_FFFF:
        raise ValueError(f"manifest_version out of range: {manifest_version}")
    if len(hosts) > MAX_HOSTS:
        raise ValueError(f"too many hosts ({len(hosts)} > {MAX_HOSTS})")
    if len(cidrs) > MAX_CIDRS:
        raise ValueError(f"too many CIDRs ({len(cidrs)} > {MAX_CIDRS})")
    for h in hosts:
        b = h.encode("ascii")
        if not b:
            raise ValueError(f"empty hostname")
        if len(b) > MAX_HOST_LEN:
            raise ValueError(f"hostname too long ({len(b)} > {MAX_HOST_LEN}): {h!r}")

    out = bytearray()
    out += MAGIC
    out += struct.pack("<H", format_version)
    out += struct.pack("<H", 0)  # reserved
    out += struct.pack("<I", manifest_version)
    out += struct.pack("<H", len(hosts))
    out += struct.pack("<H", len(cidrs))
    for h in hosts:
        b = h.encode("ascii")
        out += struct.pack("<H", len(b))
        out += b
    for net, prefix in cidrs:
        out += struct.pack(">I", net)  # NETWORK byte order = big-endian
        out += struct.pack("<B", prefix)
    return bytes(out)


def sign(
    unsigned: bytes,
    priv: Ed25519PrivateKey,
    mldsa_key: Path | None = None,
    allow_classical: bool = False,
) -> bytes:
    """Append hybrid signatures by default, or classical only for N-1 migration."""
    if mldsa_key is None and not allow_classical:
        raise ValueError("hybrid signing needs mldsa_key; use allow_classical only for N-1 migration")
    digest = hashlib.sha256(unsigned).digest()
    sig = priv.sign(digest)
    if mldsa_key is not None:
        sig += mldsa_sign(mldsa_key, digest)
    return unsigned + sig


def verify(
    blob: bytes,
    pub: Ed25519PublicKey,
    mldsa_pubkey: Path | None = None,
    allow_classical: bool = False,
) -> bool:
    """Re-verify a produced manifest against both public keys."""
    if len(blob) < HEADER_BYTES + SIGNATURE_BYTES:
        raise ValueError("blob too short")
    if blob[0:4] != MAGIC:
        raise ValueError("bad magic")
    fv = struct.unpack("<H", blob[4:6])[0]
    if fv == FORMAT_VERSION:
        signature_bytes = HYBRID_SIG_BYTES
    elif fv == FORMAT_VERSION_CLASSICAL and allow_classical:
        signature_bytes = SIGNATURE_BYTES
    else:
        raise ValueError(f"classical or unexpected format_version: {fv}")
    num_hosts = struct.unpack("<H", blob[12:14])[0]
    num_cidrs = struct.unpack("<H", blob[14:16])[0]
    cursor = HEADER_BYTES
    for _ in range(num_hosts):
        if cursor + 2 > len(blob):
            raise ValueError("truncated host entry")
        host_len = struct.unpack("<H", blob[cursor:cursor + 2])[0]
        cursor += 2 + host_len
        if cursor > len(blob):
            raise ValueError("truncated host bytes")
    cursor += num_cidrs * CIDR_ENTRY_BYTES
    if cursor + signature_bytes != len(blob):
        raise ValueError(
            f"trailing bytes or wrong size: cursor={cursor}, total={len(blob)}"
        )
    digest = hashlib.sha256(blob[:cursor]).digest()
    from cryptography.exceptions import InvalidSignature

    try:
        pub.verify(blob[cursor:cursor + SIGNATURE_BYTES], digest)
    except InvalidSignature:
        return False
    if fv == FORMAT_VERSION:
        if mldsa_pubkey is None:
            raise ValueError("hybrid manifest needs mldsa_pubkey")
        if not mldsa_verify(mldsa_pubkey.read_bytes(), digest, blob[cursor + SIGNATURE_BYTES:]):
            return False
    return True


# ---------------------------------------------------------------------------
# Key I/O — PEM format so the operator can store keys in their HSM /
# vault as standard files.  The kernel only ever ingests the 32 raw
# bytes via `set_manifest_pubkey()`.
# ---------------------------------------------------------------------------


def write_priv_pem(priv: Ed25519PrivateKey, path: Path) -> None:
    pem = priv.private_bytes(
        encoding=Encoding.PEM,
        format=PrivateFormat.PKCS8,
        encryption_algorithm=NoEncryption(),
    )
    path.write_bytes(pem)
    path.chmod(0o600)


def write_pub_pem_and_raw(pub: Ed25519PublicKey, pub_path: Path) -> None:
    pem = pub.public_bytes(
        encoding=Encoding.PEM, format=PublicFormat.SubjectPublicKeyInfo
    )
    pub_path.write_bytes(pem)
    raw_path = pub_path.with_suffix(pub_path.suffix + ".raw")
    raw_path.write_bytes(pub.public_bytes(Encoding.Raw, PublicFormat.Raw))


def load_priv(path: Path) -> Ed25519PrivateKey:
    pem = path.read_bytes()
    sk = load_pem_private_key(pem, password=None)
    if not isinstance(sk, Ed25519PrivateKey):
        raise SystemExit(f"{path}: not an Ed25519 private key")
    return sk


def load_pub(path: Path) -> Ed25519PublicKey:
    raw = path.read_bytes()
    # Accept PEM or raw 32-byte form.
    if raw.startswith(b"-----BEGIN"):
        pk = load_pem_public_key(raw)
        if not isinstance(pk, Ed25519PublicKey):
            raise SystemExit(f"{path}: not an Ed25519 public key")
        return pk
    if len(raw) == 32:
        return Ed25519PublicKey.from_public_bytes(raw)
    raise SystemExit(f"{path}: unrecognised key format ({len(raw)} bytes)")


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def cmd_keygen(args: argparse.Namespace) -> None:
    priv = Ed25519PrivateKey.generate()
    pub = priv.public_key()
    write_priv_pem(priv, Path(args.priv_out))
    write_pub_pem_and_raw(pub, Path(args.pub_out))
    print(f"wrote private key: {args.priv_out} (mode 0600)")
    print(f"wrote public key:  {args.pub_out}")
    print(f"wrote raw 32-byte public key: {args.pub_out}.raw")
    print()
    print("Provision the raw 32-byte public key into the device at boot via")
    print("  kernel::net_policy::manifest::set_manifest_pubkey(&[...; 32]);")
    print(
        "either by baking it into branding.rs / security_config.rs at build time"
    )
    print("or by shipping it through the existing OTA-signed payload.")


def cmd_sign(args: argparse.Namespace) -> None:
    hosts = [h for h in args.hosts.split(",") if h.strip()] if args.hosts else []
    cidrs_raw = (
        [c for c in args.cidrs.split(",") if c.strip()] if args.cidrs else []
    )
    cidrs = [parse_cidr(c) for c in cidrs_raw]
    if not hosts and not cidrs:
        print(
            "warning: signing an empty manifest (deny-all). this is allowed but "
            "deliberate.",
            file=sys.stderr,
        )

    if not args.mldsa_key and not args.allow_classical:
        raise SystemExit("sign: hybrid signing needs --mldsa-key; use --allow-classical only for N-1 migration")
    unsigned = build_unsigned_blob(
        args.version,
        hosts,
        cidrs,
        FORMAT_VERSION_CLASSICAL if args.allow_classical and not args.mldsa_key else FORMAT_VERSION,
    )
    priv = load_priv(Path(args.priv))
    blob = sign(
        unsigned,
        priv,
        Path(args.mldsa_key) if args.mldsa_key else None,
        args.allow_classical,
    )
    Path(args.out).write_bytes(blob)
    print(f"wrote {len(blob)}-byte manifest: {args.out}")
    print(f"  manifest_version = {args.version}")
    print(f"  hosts            = {len(hosts)}")
    print(f"  cidrs            = {len(cidrs)}")
    print(f"  unsigned digest  = {hashlib.sha256(unsigned).hexdigest()}")


def cmd_verify(args: argparse.Namespace) -> None:
    blob = Path(args.input).read_bytes()
    pub = load_pub(Path(args.pub))
    try:
        ok = verify(
            blob,
            pub,
            Path(args.mldsa_pubkey) if args.mldsa_pubkey else None,
            args.allow_classical,
        )
    except ValueError as e:
        print(f"verify: malformed manifest — {e}", file=sys.stderr)
        sys.exit(1)
    if ok:
        # Print parsed contents on success so operators can eyeball.
        manifest_version = struct.unpack("<I", blob[8:12])[0]
        num_hosts = struct.unpack("<H", blob[12:14])[0]
        num_cidrs = struct.unpack("<H", blob[14:16])[0]
        print(f"verify: OK")
        print(f"  manifest_version = {manifest_version}")
        print(f"  hosts            = {num_hosts}")
        print(f"  cidrs            = {num_cidrs}")
    else:
        print("verify: FAILED — signature does not match", file=sys.stderr)
        sys.exit(1)


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="cmd", required=True)

    p_keygen = sub.add_parser("keygen", help="Generate an Ed25519 signing keypair")
    p_keygen.add_argument("--priv-out", required=True, help="Write private key to this file (PEM, mode 0600)")
    p_keygen.add_argument("--pub-out", required=True, help="Write public key to this file (PEM); also writes <pub-out>.raw with the 32-byte raw form")
    p_keygen.set_defaults(func=cmd_keygen)

    p_sign = sub.add_parser("sign", help="Sign a net-policy manifest")
    p_sign.add_argument("--priv", required=True, help="Path to PEM-encoded Ed25519 private key")
    p_sign.add_argument("--mldsa-key", help="Path to ML-DSA-65 private key (required by default)")
    p_sign.add_argument("--allow-classical", action="store_true", help="Explicit N-1 migration: permit Ed25519-only output")
    p_sign.add_argument("--version", type=int, required=True, help="manifest_version (must be > the device's last installed)")
    p_sign.add_argument("--hosts", default="", help="Comma-separated allow-list hostnames (e.g. api.openai.com,grafana.internal)")
    p_sign.add_argument("--cidrs", default="", help="Comma-separated allow-list IPv4 CIDRs (e.g. 10.0.0.0/8,172.16.0.0/12)")
    p_sign.add_argument("--out", required=True, help="Output path for the signed manifest blob")
    p_sign.set_defaults(func=cmd_sign)

    p_verify = sub.add_parser("verify", help="Verify a signed manifest blob")
    p_verify.add_argument("--pub", required=True, help="Path to PEM or raw-32-byte Ed25519 public key")
    p_verify.add_argument("--mldsa-pubkey", help="Path to the raw 1952-byte ML-DSA-65 public key")
    p_verify.add_argument("--allow-classical", action="store_true", help="Explicit N-1 migration: permit a classical manifest")
    p_verify.add_argument("--in", dest="input", required=True, help="Manifest blob to verify")
    p_verify.set_defaults(func=cmd_verify)

    args = p.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
