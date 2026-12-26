"""NXCB0001 reader + hybrid signature check for the cert e2e harness.

Layout (crates/nxcert-bundle/src/format.rs, all integers little-endian):

    b"NXCB0001" | u32 len(signer) | signer | u32 len(body) | body
              | ed25519_sig[64] | mldsa65_sig[3309]
    signer = key_id u32 | not_before u64 | not_after u64 | revokes_below u32
           | ed25519_pk[32] | mldsa65_pk[1952] | root_ed25519_sig[64]
           | root_mldsa65_sig[3309]          (root signs b"NXCB-SIGNER-v1" | fields)
    body   = tenant[16] | group[16] | seq u64 | issued_at u64 | not_after u64
           | ca: u16 n, n x (u16 len, der)
           | recipients: u8 n, n x (u8 kind {1 ws, 2 recovery}, u8 name_len, name, u16 len, der)
           | revoked: u16 n, n x (u8 len, serial)
           | identities: u16 n, n x (u8 len, board_serial, u16 len, der)
    bundle signature message = b"NXCB-BUNDLE-v1" | key_id u32 | body

`verify()` checks the root -> signer -> bundle chain (Ed25519 AND ML-DSA-65,
both through the host `openssl` CLI, OpenSSL >= 3.5) against the ceremony root
public keys.  This is an independent host-side re-check for the harness only;
the board's acceptance decision is the kernel's `nxcert_bundle::verify`.
"""

from __future__ import annotations

import struct
import tempfile
import uuid
from dataclasses import dataclass, field
from pathlib import Path

from common import E2EError, openssl

MAGIC = b"NXCB0001"
MAGIC_V2 = b"NXCB0002"  # adds client policy sections (2026-12-01)
SIGNER_DOMAIN = b"NXCB-SIGNER-v1"
BUNDLE_DOMAIN = b"NXCB-BUNDLE-v1"
BUNDLE_DOMAIN_V2 = b"NXCB-BUNDLE-v2"
ED_SIG = 64
ML_SIG = 3309
ED_PK = 32
ML_PK = 1952
SIGNER_FIELDS_LEN = 4 + 8 + 8 + 4 + ED_PK + ML_PK
SIGNER_LEN = SIGNER_FIELDS_LEN + ED_SIG + ML_SIG
MAX_FILE = 524_288

# SubjectPublicKeyInfo prefixes for raw public keys (RFC 8410, FIPS 204 /
# draft-ietf-lamps-dilithium-certificates: id-ml-dsa-65 = 2.16.840.1.101.3.4.3.18).
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
MLDSA65_SPKI_PREFIX = bytes.fromhex("308207b2300b0609608648016503040312038207a100")


@dataclass
class Bundle:
    raw: bytes
    signer: bytes
    body: bytes
    ed_sig: bytes
    ml_sig: bytes
    key_id: int
    signer_not_before: int
    signer_not_after: int
    revokes_below: int
    signer_ed_pk: bytes
    signer_ml_pk: bytes
    tenant: str
    group: str
    seq: int
    issued_at: int
    not_after: int
    ca: list = field(default_factory=list)
    recipients: list = field(default_factory=list)  # (kind, name, der)
    revoked: list = field(default_factory=list)  # serial bytes
    identities: list = field(default_factory=list)  # (board_serial, der)
    clients: list = field(default_factory=list)  # v2: (fingerprint, scope_mask, client_id)
    revoked_fp: list = field(default_factory=list)  # v2: fingerprints

    @property
    def ed_sig_offset(self) -> int:
        return len(self.raw) - ML_SIG - ED_SIG

    @property
    def ml_sig_offset(self) -> int:
        """First byte of the signer's ML-DSA-65 signature over the bundle."""
        return len(self.raw) - ML_SIG

    @property
    def root_ml_sig_offset(self) -> int:
        """First byte of the root's ML-DSA-65 signature over the signer
        certificate (raw = magic[8] | u32 len | signer ...)."""
        return 8 + 4 + SIGNER_FIELDS_LEN + ED_SIG


class _Cursor:
    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def take(self, n: int) -> bytes:
        if self.pos + n > len(self.data):
            raise E2EError("NXCB truncated")
        chunk = self.data[self.pos:self.pos + n]
        self.pos += n
        return chunk

    def u8(self) -> int:
        return self.take(1)[0]

    def u16(self) -> int:
        return struct.unpack("<H", self.take(2))[0]

    def u32(self) -> int:
        return struct.unpack("<I", self.take(4))[0]

    def u64(self) -> int:
        return struct.unpack("<Q", self.take(8))[0]


def parse(raw: bytes) -> Bundle:
    if len(raw) > MAX_FILE:
        raise E2EError("NXCB larger than MAX_FILE")
    c = _Cursor(raw)
    magic = c.take(8)
    if magic not in (MAGIC, MAGIC_V2):
        raise E2EError("not an NXCB0001 or NXCB0002 file")
    signer = c.take(c.u32())
    if len(signer) != SIGNER_LEN:
        raise E2EError("NXCB signer section has the wrong length")
    body = c.take(c.u32())
    ed_sig = c.take(ED_SIG)
    ml_sig = c.take(ML_SIG)
    if c.pos != len(raw):
        raise E2EError("NXCB trailing bytes")
    s = _Cursor(signer)
    key_id, nb, na, rb = s.u32(), s.u64(), s.u64(), s.u32()
    ed_pk, ml_pk = s.take(ED_PK), s.take(ML_PK)
    b = _Cursor(body)
    tenant = str(uuid.UUID(bytes=b.take(16)))
    group = str(uuid.UUID(bytes=b.take(16)))
    seq, issued_at, not_after = b.u64(), b.u64(), b.u64()
    bundle = Bundle(raw, signer, body, ed_sig, ml_sig, key_id, nb, na, rb, ed_pk, ml_pk,
                    tenant, group, seq, issued_at, not_after)
    for _ in range(b.u16()):
        bundle.ca.append(b.take(b.u16()))
    for _ in range(b.u8()):
        kind = {1: "workstation", 2: "recovery"}.get(b.u8())
        if kind is None:
            raise E2EError("NXCB recipient kind byte invalid")
        name = b.take(b.u8()).decode("ascii")
        bundle.recipients.append((kind, name, b.take(b.u16())))
    for _ in range(b.u16()):
        bundle.revoked.append(b.take(b.u8()))
    for _ in range(b.u16()):
        serial = b.take(b.u8()).decode("ascii")
        bundle.identities.append((serial, b.take(b.u16())))
    if magic == MAGIC_V2:
        for _ in range(b.u16()):
            bundle.clients.append((b.take(32), b.u64(), b.u32()))
        for _ in range(b.u16()):
            bundle.revoked_fp.append(b.take(32))
    if b.pos != len(body):
        raise E2EError("NXCB body trailing bytes")
    return bundle


def load(path: Path) -> Bundle:
    return parse(Path(path).read_bytes())


def _verify_one(spki_der: bytes, message: bytes, signature: bytes) -> bool:
    with tempfile.TemporaryDirectory() as tmp:
        t = Path(tmp)
        (t / "pk.der").write_bytes(spki_der)
        (t / "msg").write_bytes(message)
        (t / "sig").write_bytes(signature)
        try:
            out = openssl("pkeyutl", "-verify", "-pubin", "-keyform", "DER",
                          "-inkey", str(t / "pk.der"), "-rawin", "-in", str(t / "msg"),
                          "-sigfile", str(t / "sig"))
        except E2EError:
            return False
        return b"Signature Verified Successfully" in out


def verify(bundle: Bundle, root_ed_pk: bytes, root_ml_pk: bytes) -> dict:
    """Hybrid chain check; returns {check: bool}."""
    signer_msg = SIGNER_DOMAIN + bundle.signer[:SIGNER_FIELDS_LEN]
    root_ed_sig = bundle.signer[SIGNER_FIELDS_LEN:SIGNER_FIELDS_LEN + ED_SIG]
    root_ml_sig = bundle.signer[SIGNER_FIELDS_LEN + ED_SIG:]
    domain = BUNDLE_DOMAIN_V2 if bundle.raw[:8] == MAGIC_V2 else BUNDLE_DOMAIN
    bundle_msg = domain + struct.pack("<I", bundle.key_id) + bundle.body
    return {
        "root_ed25519_over_signer": _verify_one(ED25519_SPKI_PREFIX + root_ed_pk, signer_msg, root_ed_sig),
        "root_mldsa65_over_signer": _verify_one(MLDSA65_SPKI_PREFIX + root_ml_pk, signer_msg, root_ml_sig),
        "signer_ed25519_over_bundle": _verify_one(ED25519_SPKI_PREFIX + bundle.signer_ed_pk, bundle_msg, bundle.ed_sig),
        "signer_mldsa65_over_bundle": _verify_one(MLDSA65_SPKI_PREFIX + bundle.signer_ml_pk, bundle_msg, bundle.ml_sig),
    }


def summary(bundle: Bundle) -> str:
    kinds = [k for k, _, _ in bundle.recipients]
    return (f"tenant={bundle.tenant} group={bundle.group} seq={bundle.seq} "
            f"key_id={bundle.key_id} recipients={len(kinds)} "
            f"(recovery={kinds.count('recovery')}) ca={len(bundle.ca)} "
            f"revoked={len(bundle.revoked)} identities={[s for s, _ in bundle.identities]}")
