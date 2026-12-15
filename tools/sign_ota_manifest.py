#!/usr/bin/env python3
"""sign_ota_manifest.py — offline signer for NexusAI OTA artifacts (RFC 0002 Phase 1).

Produces the `NXOTAMF1` wire format parsed by `src/kernel/ota_artifact.rs`
and verified by `ota::verify_artifact`.  Keep the byte layout here in sync
with that module's header comment — the host test round-trips a fixture
produced by this tool against the Rust parser.

Artifact layout (all integers little-endian):

    8B  magic "NXOTAMF1"
    4B  key_id            trusted-key registry slot (0xD604 Ed25519 default)
    4B  manifest_version  anti-rollback floor
    1B  algorithm         1 = Ed25519, 2 = ECDSA-P256
    4B  payload_len
    NB  payload ("NXOTAPL1": 8B magic, 32B image_sha256, 8B image_len,
                 16B NUL-padded target, 8B timestamp, optional notes)
    32B manifest_hash     SHA-256(version_BE4 || len_BE8 || payload)
    64B signature         Ed25519 R||S (RFC 8032) or ECDSA-P256 r||s prehashed
    32B image_sha256      duplicate of the payload field (binding check)

PQC-4a (2026-10-11) hybrid envelope `NXOTAMF2` (Ed25519 AND ML-DSA-65 over
the same manifest hash; both must verify on the device):

    8B  magic "NXOTAMF2"
    4B  key_id            Ed25519 slot (0xD604)
    4B  manifest_version
    1B  algorithm         3 = hybrid Ed25519 + ML-DSA-65 (the only MF2 value)
    4B  pq_key_id         ML-DSA-65 anchor slot (0xF706)
    4B  payload_len
    NB  payload           (NXOTAPL1 as above)
    32B manifest_hash
    64B ed25519 signature
    3309B ML-DSA-65 signature (FIPS 204 pure mode, empty context — what
          `openssl pkeyutl -sign -rawin` produces)
    32B image_sha256

ML-DSA keys and signatures go through the `openssl` CLI (>= 3.5): pyca
`cryptography` has no ML-DSA.  `keygen --algorithm ml-dsa-65 --seed HEX`
is deterministic (`-pkeyopt hexseed`), like the Ed25519 fixture seeds.

Usage:
    # one-time dev keypair (NEVER commit the private key; production keys
    # come from the key ceremony, docs/compliance/KEY_CEREMONY.md)
    sign_ota_manifest.py keygen --out dev-ota-key.pem

    # sign a kernel image
    sign_ota_manifest.py sign --key dev-ota-key.pem \
        --image target/aarch64-unknown-none/release/nexusai \
        --version 3 --target orangepi-5b \
        --out nexusai-v3.nxota

    # inspect an artifact
    sign_ota_manifest.py verify --artifact nexusai-v3.nxota --image <image> \
        --pubkey dev-ota-key.pub
"""

import argparse
import hashlib
import struct
import sys
import time
from pathlib import Path

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)
from cryptography.hazmat.primitives.asymmetric.ec import (
    ECDSA,
    SECP256R1,
    derive_private_key,
    generate_private_key,
)
from cryptography.hazmat.primitives.asymmetric.utils import (
    Prehashed,
    decode_dss_signature,
    encode_dss_signature,
)
from cryptography.hazmat.primitives.hashes import SHA256

ARTIFACT_MAGIC = b"NXOTAMF1"
ARTIFACT_MAGIC_V2 = b"NXOTAMF2"
PAYLOAD_MAGIC = b"NXOTAPL1"
ALG_ED25519 = 1
ALG_ECDSA_P256 = 2
ALG_HYBRID_ED25519_MLDSA65 = 3
KEY_ID_ED25519 = 0xD604
KEY_ID_ECDSA_P256 = 0xE705
KEY_ID_MLDSA65 = 0xF706
MAX_MANIFEST_PAYLOAD = 64 * 1024
MLDSA65_PK_LEN = 1952
MLDSA65_SIG_LEN = 3309
# SubjectPublicKeyInfo prefix OpenSSL emits for id-ml-dsa-65 (2.16.840.1.101.3.4.3.18).
MLDSA65_SPKI_PREFIX = bytes.fromhex("308207b2300b0609608648016503040312038207a100")
TRAILER_V1 = 128
TRAILER_V2 = 32 + 64 + MLDSA65_SIG_LEN + 32
ALG_LABEL = {ALG_ED25519: "ed25519", ALG_ECDSA_P256: "ecdsa-p256",
             ALG_HYBRID_ED25519_MLDSA65: "hybrid-ed25519-mldsa65"}


def build_payload(image_sha256: bytes, image_len: int, target: str, notes: bytes) -> bytes:
    target_raw = target.encode("ascii", "strict")
    if len(target_raw) > 16:
        raise SystemExit("error: --target must be <= 16 ASCII bytes")
    payload = (
        PAYLOAD_MAGIC
        + image_sha256
        + struct.pack("<Q", image_len)
        + target_raw.ljust(16, b"\0")
        + struct.pack("<Q", int(time.time()))
        + notes
    )
    if len(payload) > MAX_MANIFEST_PAYLOAD:
        raise SystemExit("error: payload exceeds 64 KiB manifest bound")
    return payload


def manifest_hash(payload: bytes, version: int) -> bytes:
    h = hashlib.sha256()
    h.update(struct.pack(">I", version))
    h.update(struct.pack(">Q", len(payload)))
    h.update(payload)
    return h.digest()


def load_private_key(path: Path):
    from cryptography.hazmat.primitives.asymmetric.ec import EllipticCurvePrivateKey

    data = path.read_bytes()
    key = serialization.load_pem_private_key(data, password=None)
    if isinstance(key, Ed25519PrivateKey):
        return ALG_ED25519, key
    if isinstance(key, EllipticCurvePrivateKey):
        if not isinstance(key.curve, SECP256R1):
            raise SystemExit("error: EC key must be P-256 (secp256r1)")
        return ALG_ECDSA_P256, key
    raise SystemExit("error: unsupported key type (need Ed25519 or P-256)")


def sign_digest(alg: int, key, digest: bytes) -> bytes:
    if alg == ALG_ED25519:
        return key.sign(digest)
    # ECDSA prehashed: the kernel verifier treats the 32-byte manifest hash
    # as the message digest (p256 PrehashVerifier), so sign with Prehashed.
    sig_der = key.sign(digest, ECDSA(Prehashed(SHA256())))
    r, s = decode_dss_signature(sig_der)
    return r.to_bytes(32, "big") + s.to_bytes(32, "big")


def public_key_bytes(alg: int, key) -> bytes:
    if alg == ALG_ED25519:
        return key.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw
        )
    numbers = key.public_key().public_numbers()
    # Kernel stores the 32-byte x-coordinate only (parity recovered by trying
    # both compressed forms); see crypto_backend.rs ecdsa_p256_verify.
    return numbers.x.to_bytes(32, "big")


def _openssl(*args: str) -> bytes:
    import shutil
    import subprocess

    exe = shutil.which("openssl")
    if exe is None:
        raise SystemExit("error: ML-DSA needs an `openssl` >= 3.5 on PATH")
    out = subprocess.run([exe, *args], capture_output=True)
    if out.returncode != 0:
        raise SystemExit(f"error: openssl {args[0]} failed: "
                         f"{out.stderr.decode(errors='replace').strip()}")
    return out.stdout


def _require_openssl_mldsa() -> None:
    algs = _openssl("list", "-signature-algorithms").decode(errors="replace")
    if "ML-DSA-65" not in algs:
        raise SystemExit("error: this openssl has no ML-DSA-65 (need OpenSSL >= 3.5)")


def mldsa_keygen(out: Path, seed: bytes | None) -> bytes:
    """Write an ML-DSA-65 PKCS#8 PEM to `out`; return the raw 1952-byte public key."""
    _require_openssl_mldsa()
    args = ["genpkey", "-algorithm", "ML-DSA-65", "-out", str(out)]
    if seed is not None:
        args += ["-pkeyopt", f"hexseed:{seed.hex()}"]
    _openssl(*args)
    der = _openssl("pkey", "-in", str(out), "-pubout", "-outform", "DER")
    if not der.startswith(MLDSA65_SPKI_PREFIX) or len(der) != len(MLDSA65_SPKI_PREFIX) + MLDSA65_PK_LEN:
        raise SystemExit("error: unexpected ML-DSA-65 SPKI encoding from openssl")
    return der[len(MLDSA65_SPKI_PREFIX):]


def mldsa_sign(key_pem: Path, digest: bytes) -> bytes:
    import tempfile

    with tempfile.TemporaryDirectory() as td:
        msg = Path(td) / "msg.bin"
        msg.write_bytes(digest)
        sig = _openssl("pkeyutl", "-sign", "-inkey", str(key_pem), "-rawin", "-in", str(msg))
    if len(sig) != MLDSA65_SIG_LEN:
        raise SystemExit(f"error: ML-DSA-65 signature is {len(sig)} bytes, expected {MLDSA65_SIG_LEN}")
    return sig


def mldsa_verify(pub_raw: bytes, digest: bytes, sig: bytes) -> bool:
    import subprocess
    import tempfile

    if len(pub_raw) != MLDSA65_PK_LEN:
        raise SystemExit("error: --mldsa-pubkey must be the raw 1952-byte key")
    with tempfile.TemporaryDirectory() as td:
        td = Path(td)
        (td / "pk.der").write_bytes(MLDSA65_SPKI_PREFIX + pub_raw)
        (td / "msg.bin").write_bytes(digest)
        (td / "sig.bin").write_bytes(sig)
        r = subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER",
                            "-inkey", str(td / "pk.der"), "-rawin", "-in", str(td / "msg.bin"),
                            "-sigfile", str(td / "sig.bin")], capture_output=True)
    return r.returncode == 0


def cmd_keygen(args) -> int:
    out = Path(args.out)
    if out.exists() and not args.force:
        raise SystemExit(f"error: {out} exists (use --force to overwrite)")
    if args.algorithm == "ml-dsa-65":
        seed = None
        if args.seed is not None:
            seed = bytes.fromhex(args.seed)
            if len(seed) != 32:
                raise SystemExit("error: --seed must be 32 bytes hex")
            print("warning: seeded key is PUBLIC BY CONSTRUCTION — fixtures only")
        pub = mldsa_keygen(out, seed)
        out.chmod(0o600)
        pub_path = out.with_suffix(".pub")
        pub_path.write_bytes(pub)
        print(f"wrote {out} (KEEP PRIVATE) and {pub_path} (raw {len(pub)}-byte ML-DSA-65 public key)")
        print("warning: dev keys only — production keys come from the key ceremony")
        return 0
    if args.seed is not None:
        # Deterministic keys for checked-in test fixtures ONLY.  A seeded key
        # is by definition not secret — never use it for a real image.
        seed = bytes.fromhex(args.seed)
        if len(seed) != 32:
            raise SystemExit("error: --seed must be 32 bytes hex")
        print("warning: seeded key is PUBLIC BY CONSTRUCTION — fixtures only")
        if args.algorithm == "ed25519":
            key = Ed25519PrivateKey.from_private_bytes(seed)
        else:
            # P-256 group order; map the seed into [1, order-1].
            order = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
            d = int.from_bytes(seed, "big") % (order - 1) + 1
            key = derive_private_key(d, SECP256R1())
    elif args.algorithm == "ed25519":
        key = Ed25519PrivateKey.generate()
    else:
        key = generate_private_key(SECP256R1())
    out.write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    out.chmod(0o600)
    alg = ALG_ED25519 if args.algorithm == "ed25519" else ALG_ECDSA_P256
    pub_path = out.with_suffix(".pub")
    pub_path.write_bytes(public_key_bytes(alg, key))
    print(f"wrote {out} (KEEP PRIVATE) and {pub_path} (raw 32-byte public key)")
    print("warning: dev keys only — production keys come from the key ceremony")
    return 0


def cmd_sign(args) -> int:
    if not args.mldsa_key and not args.allow_classical:
        raise SystemExit(
            "error: hybrid signing needs --mldsa-key; "
            "use --allow-classical only for an explicit N-1 migration"
        )
    image = Path(args.image).read_bytes()
    alg, key = load_private_key(Path(args.key))
    key_id = args.key_id
    if key_id is None:
        key_id = KEY_ID_ED25519 if alg == ALG_ED25519 else KEY_ID_ECDSA_P256
    image_hash = hashlib.sha256(image).digest()
    payload = build_payload(image_hash, len(image), args.target, args.notes.encode())
    digest = manifest_hash(payload, args.version)
    signature = sign_digest(alg, key, digest)
    if args.mldsa_key:
        # PQC-4a hybrid envelope: Ed25519 half from --key, ML-DSA-65 half
        # from --mldsa-key, both over the same manifest hash.
        if alg != ALG_ED25519:
            raise SystemExit("error: --mldsa-key needs an Ed25519 --key (the hybrid is Ed25519 + ML-DSA-65)")
        pq_sig = mldsa_sign(Path(args.mldsa_key), digest)
        artifact = (
            ARTIFACT_MAGIC_V2
            + struct.pack("<I", key_id)
            + struct.pack("<I", args.version)
            + struct.pack("B", ALG_HYBRID_ED25519_MLDSA65)
            + struct.pack("<I", args.pq_key_id)
            + struct.pack("<I", len(payload))
            + payload
            + digest
            + signature
            + pq_sig
            + image_hash
        )
        Path(args.out).write_bytes(artifact)
        print(f"wrote {args.out}: {len(artifact)} bytes "
              f"(alg=hybrid-ed25519-mldsa65, key_id=0x{key_id:04X}, "
              f"pq_key_id=0x{args.pq_key_id:04X}, version={args.version}, "
              f"image={len(image)} bytes)")
        return 0
    artifact = (
        ARTIFACT_MAGIC
        + struct.pack("<I", key_id)
        + struct.pack("<I", args.version)
        + struct.pack("B", alg)
        + struct.pack("<I", len(payload))
        + payload
        + digest
        + signature
        + image_hash
    )
    Path(args.out).write_bytes(artifact)
    print(f"wrote {args.out}: {len(artifact)} bytes "
          f"(alg={'ed25519' if alg == ALG_ED25519 else 'ecdsa-p256'}, "
          f"key_id=0x{key_id:04X}, version={args.version}, "
          f"image={len(image)} bytes)")
    return 0


def cmd_verify(args) -> int:
    blob = Path(args.artifact).read_bytes()
    pq_sig = None
    pq_key_id = 0
    if blob[:8] == ARTIFACT_MAGIC:
        key_id, version, alg, payload_len = struct.unpack_from("<IIBI", blob, 8)
        header, trailer = 21, TRAILER_V1
    elif blob[:8] == ARTIFACT_MAGIC_V2:
        key_id, version, alg, pq_key_id, payload_len = struct.unpack_from("<IIBII", blob, 8)
        header, trailer = 25, TRAILER_V2
        if alg != ALG_HYBRID_ED25519_MLDSA65:
            raise SystemExit("error: NXOTAMF2 carries only the hybrid algorithm (3)")
    else:
        raise SystemExit("error: bad artifact magic")
    if len(blob) != header + payload_len + trailer:
        raise SystemExit("error: length mismatch (truncated or trailing garbage)")
    payload = blob[header:header + payload_len]
    t = header + payload_len
    digest, signature = blob[t:t + 32], blob[t + 32:t + 96]
    if trailer == TRAILER_V2:
        pq_sig = blob[t + 96:t + 96 + MLDSA65_SIG_LEN]
        image_hash = blob[t + 96 + MLDSA65_SIG_LEN:t + TRAILER_V2]
        alg = ALG_ED25519  # the classical half below is Ed25519
    else:
        image_hash = blob[t + 96:t + 128]
    if payload[:8] != PAYLOAD_MAGIC:
        raise SystemExit("error: bad payload magic")
    if manifest_hash(payload, version) != digest:
        raise SystemExit("error: manifest hash mismatch")
    if payload[8:40] != image_hash:
        raise SystemExit("error: payload/trailer image hash binding mismatch")
    if args.image:
        actual = hashlib.sha256(Path(args.image).read_bytes()).digest()
        if actual != image_hash:
            raise SystemExit("error: image bytes do not match artifact")
    pub = Path(args.pubkey).read_bytes()
    if alg == ALG_ED25519:
        Ed25519PublicKey.from_public_bytes(pub).verify(signature, digest)
    else:
        r, s = int.from_bytes(signature[:32], "big"), int.from_bytes(signature[32:], "big")
        x = int.from_bytes(pub, "big")
        # Recover both parity candidates and try each (mirrors the kernel).
        from cryptography.hazmat.primitives.asymmetric.ec import (
            EllipticCurvePublicKey,
            EllipticCurvePublicNumbers,
        )

        p = SECP256R1()
        # y^2 = x^3 - 3x + b mod p
        field_p = 2**256 - 2**224 + 2**192 + 2**96 - 1
        b_coef = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
        rhs = (pow(x, 3, field_p) - 3 * x + b_coef) % field_p
        y = pow(rhs, (field_p + 1) // 4, field_p)
        verified = False
        for cand in (y, field_p - y):
            try:
                EllipticCurvePublicNumbers(x, cand, p).public_key().verify(
                    encode_dss_signature(r, s), digest, ECDSA(Prehashed(SHA256()))
                )
                verified = True
                break
            except Exception:
                continue
        if not verified:
            raise SystemExit("error: ECDSA signature verification failed")
    if pq_sig is not None:
        if not args.mldsa_pubkey:
            raise SystemExit("error: NXOTAMF2 needs --mldsa-pubkey (raw 1952-byte ML-DSA-65 key)")
        if not mldsa_verify(Path(args.mldsa_pubkey).read_bytes(), digest, pq_sig):
            raise SystemExit("error: ML-DSA-65 signature verification failed")
        alg = ALG_HYBRID_ED25519_MLDSA65
    target = payload[48:64].rstrip(b"\0").decode("ascii", "replace")
    extra = f" pq_key_id=0x{pq_key_id:04X}" if pq_sig is not None else ""
    print(f"OK: version={version} key_id=0x{key_id:04X}{extra} "
          f"alg={ALG_LABEL[alg]} "
          f"target={target!r} image_len={struct.unpack_from('<Q', payload, 40)[0]}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    kg = sub.add_parser("keygen", help="generate a dev signing keypair")
    kg.add_argument("--out", required=True)
    kg.add_argument("--algorithm", choices=["ed25519", "ecdsa-p256", "ml-dsa-65"], default="ed25519")
    kg.add_argument("--force", action="store_true")
    kg.add_argument("--seed", default=None,
                    help="FIXTURES ONLY: 32-byte hex seed for a deterministic, public key "
                         "(ML-DSA-65: openssl -pkeyopt hexseed)")
    kg.set_defaults(fn=cmd_keygen)

    sg = sub.add_parser("sign", help="sign a firmware image into an OTA artifact")
    sg.add_argument("--key", required=True, help="PEM private key")
    sg.add_argument("--image", required=True)
    sg.add_argument("--version", type=int, required=True, help="manifest version (anti-rollback floor)")
    sg.add_argument("--target", default="generic", help="board target, <=16 ASCII chars")
    sg.add_argument("--notes", default="", help="operator notes embedded in the payload")
    sg.add_argument("--key-id", type=lambda s: int(s, 0), default=None,
                    help="trusted-key slot (default 0xD604 ed25519 / 0xE705 ecdsa)")
    sg.add_argument("--mldsa-key", default=None,
                    help="ML-DSA-65 PEM; required with an Ed25519 --key for the default hybrid NXOTAMF2 envelope")
    sg.add_argument("--allow-classical", action="store_true",
                    help="explicit N-1 migration: permit a classical NXOTAMF1 envelope when --mldsa-key is absent")
    sg.add_argument("--pq-key-id", type=lambda s: int(s, 0), default=KEY_ID_MLDSA65,
                    help="ML-DSA-65 anchor slot (default 0xF706)")
    sg.add_argument("--out", required=True)
    sg.set_defaults(fn=cmd_sign)

    vf = sub.add_parser("verify", help="structurally verify + signature-check an artifact")
    vf.add_argument("--artifact", required=True)
    vf.add_argument("--pubkey", required=True, help="raw 32-byte public key (.pub from keygen)")
    vf.add_argument("--mldsa-pubkey", default=None,
                    help="PQC-4a: raw 1952-byte ML-DSA-65 public key (needed for NXOTAMF2)")
    vf.add_argument("--image", default=None, help="also bind-check these image bytes")
    vf.set_defaults(fn=cmd_verify)

    args = ap.parse_args()
    return args.fn(args)


if __name__ == "__main__":
    sys.exit(main())
