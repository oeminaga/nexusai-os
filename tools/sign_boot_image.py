#!/usr/bin/env python3
"""sign_boot_image.py — sign RK3588 boot images for the verified-boot skeleton (RFC 0002 P2).

Emits a signed blob = header + image bytes, consumed by
`tools/rk3588_make_sdimage.py --signed` and verified by
`boot/rk3588-skeleton/src/verify.rs`.  Keep the byte layouts in sync with
verify.rs — the host tests round-trip fixtures from this tool.

Two header versions (little-endian):

  v2 — 512 bytes, Ed25519 only (RFC 0002 Phase 2):
    0   4   magic ("NXKL" kernel / "BL31" bl31)
    4   4   image_size
    8   1   header_version = 2
    9   1   flags: bit0 = signature present
    10  2   reserved (0)
    12  4   key_id
    16  4   image_version   (anti-rollback floor; enforced from Phase 5)
    20  32  image_sha256
    52  64  Ed25519 signature over
            SHA-256("NXKL2SIG" || key_id_LE || image_version_LE ||
                    image_size_LE || image_sha256)
    116 396 zero padding

  v3 — 4096 bytes (8 sectors), hybrid Ed25519 + ML-DSA-65 (PQC-4b, 2026-10-11):
    0..52   as v2, but header_version = 3 and flags = 0x03 (bit1 = pq present)
    52  64  Ed25519 signature
    116 4   pq_key_id        (ML-DSA-65 anchor id, default 0xF706)
    120 1   algorithm = 3    (hybrid-ed25519-mldsa65, same code as OTA)
    121 7   reserved (0)
    128 3309 ML-DSA-65 signature (pure mode, empty context)
    3437 659 zero padding
    Both signatures cover
            SHA-256("NXKL3SIG" || magic || header_version || algorithm ||
                    key_id_LE || pq_key_id_LE || image_version_LE ||
                    image_size_LE || image_sha256)
    The envelope, algorithm and both key ids are inside the digest, so a v3
    Ed25519 half is not a valid v2 signature and vice versa.

Usage:
    sign_boot_image.py --key boot.pem --mldsa-key boot_mldsa65.pem \
        --image kernel.bin --kind kernel --image-version 1 --out kernel.signed.bin   # v3 (default)
    sign_boot_image.py --key boot.pem --allow-classical --image kernel.bin --kind kernel \
        --image-version 1 --out kernel.signed.bin                      # v2 (explicit N-1 migration)
    sign_boot_image.py --verify-blob kernel.signed.bin --pubkey boot.pub \
        [--mldsa-pubkey boot_mldsa65.pub]                               # check without a board

Keys are the same PEM files as tools/sign_ota_manifest.py (`keygen`, Ed25519
and `--algorithm ml-dsa-65`; the latter needs OpenSSL >= 3.5 on PATH).
"""

import argparse
import hashlib
import struct
import sys
from pathlib import Path

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)

sys.path.insert(0, str(Path(__file__).resolve().parent))
from sign_ota_manifest import (  # noqa: E402
    MLDSA65_PK_LEN,
    MLDSA65_SIG_LEN,
    mldsa_sign,
    mldsa_verify,
)

MAGICS = {"kernel": b"NXKL", "bl31": b"BL31"}
HDR_VERSION_SIGNED = 2
HDR_VERSION_HYBRID = 3
FLAG_SIGNATURE = 1
FLAG_PQ_SIGNATURE = 2
SIG_DOMAIN = b"NXKL2SIG"
SIG_DOMAIN_V3 = b"NXKL3SIG"
ALG_HYBRID = 3
HDR_BYTES = {HDR_VERSION_SIGNED: 512, HDR_VERSION_HYBRID: 4096}
V3_PQ_SIG_AT = 128
DEFAULT_KEY_ID = 0xD604
DEFAULT_PQ_KEY_ID = 0xF706


def signed_digest(key_id: int, image_version: int, image_size: int, image_sha256: bytes) -> bytes:
    """v2 digest."""
    h = hashlib.sha256()
    h.update(SIG_DOMAIN)
    h.update(struct.pack("<I", key_id))
    h.update(struct.pack("<I", image_version))
    h.update(struct.pack("<I", image_size))
    h.update(image_sha256)
    return h.digest()


def signed_digest_v3(magic: bytes, key_id: int, pq_key_id: int, image_version: int,
                     image_size: int, image_sha256: bytes) -> bytes:
    """v3 digest — names the envelope, algorithm and both key ids."""
    h = hashlib.sha256()
    h.update(SIG_DOMAIN_V3)
    h.update(magic)
    h.update(bytes([HDR_VERSION_HYBRID, ALG_HYBRID]))
    h.update(struct.pack("<I", key_id))
    h.update(struct.pack("<I", pq_key_id))
    h.update(struct.pack("<I", image_version))
    h.update(struct.pack("<I", image_size))
    h.update(image_sha256)
    return h.digest()


def build_header(kind: str, image: bytes, key: Ed25519PrivateKey, key_id: int, image_version: int,
                 mldsa_key: Path | None = None, pq_key_id: int = DEFAULT_PQ_KEY_ID) -> bytes:
    magic = MAGICS[kind]
    image_hash = hashlib.sha256(image).digest()
    if mldsa_key is None:
        digest = signed_digest(key_id, image_version, len(image), image_hash)
        header = (
            magic
            + struct.pack("<I", len(image))
            + struct.pack("BBH", HDR_VERSION_SIGNED, FLAG_SIGNATURE, 0)
            + struct.pack("<I", key_id)
            + struct.pack("<I", image_version)
            + image_hash
            + key.sign(digest)
        )
        return header.ljust(HDR_BYTES[HDR_VERSION_SIGNED], b"\0")
    digest = signed_digest_v3(magic, key_id, pq_key_id, image_version, len(image), image_hash)
    pq_sig = mldsa_sign(mldsa_key, digest)
    header = (
        magic
        + struct.pack("<I", len(image))
        + struct.pack("BBH", HDR_VERSION_HYBRID, FLAG_SIGNATURE | FLAG_PQ_SIGNATURE, 0)
        + struct.pack("<I", key_id)
        + struct.pack("<I", image_version)
        + image_hash
        + key.sign(digest)
        + struct.pack("<I", pq_key_id)
        + bytes([ALG_HYBRID])
        + b"\0" * 7
        + pq_sig
    )
    assert len(header) == V3_PQ_SIG_AT + MLDSA65_SIG_LEN, len(header)
    return header.ljust(HDR_BYTES[HDR_VERSION_HYBRID], b"\0")


def verify_blob(blob: bytes, pub_raw: bytes, mldsa_pub: bytes | None) -> str:
    """Host-side check mirroring verify.rs; raises SystemExit on any defect."""
    if len(blob) < 512:
        raise SystemExit("error: blob shorter than one header sector")
    version = blob[8]
    hlen = HDR_BYTES.get(version)
    if hlen is None:
        raise SystemExit(f"error: unsupported header_version {version}")
    if len(blob) <= hlen:
        raise SystemExit(f"error: blob must be header({hlen}) + image")
    hdr, image = blob[:hlen], blob[hlen:]
    magic = hdr[:4]
    if magic not in MAGICS.values():
        raise SystemExit(f"error: unknown magic {magic!r}")
    (size,) = struct.unpack_from("<I", hdr, 4)
    if size != len(image):
        raise SystemExit(f"error: image_size {size} != {len(image)} image bytes")
    key_id, image_version = struct.unpack_from("<II", hdr, 12)
    image_hash = hdr[20:52]
    sig = hdr[52:116]
    if hashlib.sha256(image).digest() != image_hash:
        raise SystemExit("error: image_sha256 mismatch")
    if version == HDR_VERSION_SIGNED:
        if hdr[9] & FLAG_SIGNATURE == 0:
            raise SystemExit("error: v2 header without signature flag")
        digest = signed_digest(key_id, image_version, size, image_hash)
        pq_key_id = None
    else:
        (pq_key_id,) = struct.unpack_from("<I", hdr, 116)
        if hdr[9] != FLAG_SIGNATURE | FLAG_PQ_SIGNATURE or hdr[120] != ALG_HYBRID \
                or hdr[10:12] != b"\0\0" or hdr[121:V3_PQ_SIG_AT] != b"\0" * 7:
            raise SystemExit("error: bad v3 flags/algorithm/reserved bytes")
        digest = signed_digest_v3(magic, key_id, pq_key_id, image_version, size, image_hash)
    if len(pub_raw) != 32:
        raise SystemExit("error: --pubkey must be the raw 32-byte Ed25519 key")
    try:
        Ed25519PublicKey.from_public_bytes(pub_raw).verify(sig, digest)
    except InvalidSignature:
        raise SystemExit("error: Ed25519 signature INVALID") from None
    if version == HDR_VERSION_HYBRID:
        if mldsa_pub is None:
            raise SystemExit("error: v3 blob needs --mldsa-pubkey (raw 1952-byte ML-DSA-65 key)")
        if len(mldsa_pub) != MLDSA65_PK_LEN:
            raise SystemExit("error: --mldsa-pubkey must be the raw 1952-byte key")
        if not mldsa_verify(mldsa_pub, digest, hdr[V3_PQ_SIG_AT:V3_PQ_SIG_AT + MLDSA65_SIG_LEN]):
            raise SystemExit("error: ML-DSA-65 signature INVALID")
    pq = f" pq_key_id=0x{pq_key_id:04X}" if pq_key_id is not None else ""
    return (f"OK: v{version} {magic!r} image={size} key_id=0x{key_id:04X}{pq} "
            f"image_version={image_version}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--key", help="PEM Ed25519 private key (sign_ota_manifest.py keygen)")
    ap.add_argument("--mldsa-key", default=None,
                    help="PEM ML-DSA-65 private key (keygen --algorithm ml-dsa-65): emit the default v3 hybrid header")
    ap.add_argument("--allow-classical", action="store_true",
                    help="explicit N-1 migration: permit a v2 Ed25519-only header when --mldsa-key is absent")
    ap.add_argument("--image")
    ap.add_argument("--kind", choices=sorted(MAGICS))
    ap.add_argument("--key-id", type=lambda s: int(s, 0), default=DEFAULT_KEY_ID)
    ap.add_argument("--pq-key-id", type=lambda s: int(s, 0), default=DEFAULT_PQ_KEY_ID,
                    help="ML-DSA-65 anchor id written into a v3 header (default 0xF706)")
    ap.add_argument("--image-version", type=int)
    ap.add_argument("--out", help="output blob: header (512 B v2 / 4096 B v3) + image")
    ap.add_argument("--verify-blob", default=None, help="verify an existing signed blob instead of signing")
    ap.add_argument("--pubkey", default=None, help="(--verify-blob) raw 32-byte Ed25519 public key")
    ap.add_argument("--mldsa-pubkey", default=None, help="(--verify-blob) raw 1952-byte ML-DSA-65 public key")
    args = ap.parse_args()

    if args.verify_blob is not None:
        if args.pubkey is None:
            raise SystemExit("error: --verify-blob needs --pubkey")
        mldsa_pub = Path(args.mldsa_pubkey).read_bytes() if args.mldsa_pubkey else None
        print(verify_blob(Path(args.verify_blob).read_bytes(), Path(args.pubkey).read_bytes(), mldsa_pub))
        return 0

    missing = [n for n in ("key", "image", "kind", "image_version", "out") if getattr(args, n) is None]
    if missing:
        raise SystemExit("error: signing needs --" + ", --".join(m.replace("_", "-") for m in missing))
    if not args.mldsa_key and not args.allow_classical:
        raise SystemExit(
            "error: hybrid signing needs --mldsa-key; "
            "use --allow-classical only for an explicit N-1 migration"
        )

    key = serialization.load_pem_private_key(Path(args.key).read_bytes(), password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise SystemExit("error: the classical boot signature is Ed25519 only")

    image = Path(args.image).read_bytes()
    mldsa_key = Path(args.mldsa_key) if args.mldsa_key else None
    header = build_header(args.kind, image, key, args.key_id, args.image_version, mldsa_key, args.pq_key_id)
    Path(args.out).write_bytes(header + image)
    pub = key.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    version = header[8]
    print(f"wrote {args.out}: v{version} header ({len(header)} B) + {len(image)}-byte {args.kind} image, "
          f"key_id=0x{args.key_id:04X}, image_version={args.image_version}")
    print(f"public key (build with NEXUSAI_BOOT_PUBKEY={pub.hex()})")
    if version == HDR_VERSION_HYBRID:
        print(f"ML-DSA-65 anchor pq_key_id=0x{args.pq_key_id:04X}: build the skeleton with "
              "NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw .pub written next to the PEM by keygen>")
    return 0


if __name__ == "__main__":
    sys.exit(main())
