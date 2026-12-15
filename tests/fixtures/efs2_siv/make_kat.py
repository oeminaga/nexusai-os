#!/usr/bin/env python3
"""Known-answer vectors for the EFS2 v6 metadata cipher (crypto review T-1,
2026-11-27), computed INDEPENDENTLY of the Rust code and of
tools/stage_nexusai_fs_image.py:

* HMAC-SHA256 from the standard library (`hmac`, `hashlib`);
* ChaCha20 twice — a from-scratch block function below (DJB layout: state
  words 12-13 = 64-bit block counter, 14-15 = 64-bit nonce), and, when the
  `cryptography` package is installed, its ChaCha20, which uses the RFC 8439
  layout (32-bit counter in word 12, 96-bit nonce in words 13-15).  Mapping:
  the 16-byte value `cryptography` takes is exactly state words 12..15 =
  le32(ctr_lo) || le32(ctr_hi) || le32(nonce_lo) || le32(nonce_hi); it then
  increments only word 12, which equals the DJB 64-bit counter as long as
  ctr_lo does not wrap inside the stream — true for every v6 window (64-block
  aligned, <= 64 blocks, so ctr_lo + 63 <= 0xFFFF_FFFF even at the top window
  (2^58 - 1) << 6) and for the vectors here.  The two must agree, and the
  block function must reproduce RFC 8439 section 2.3.2.

Regenerate: python3 tests/fixtures/efs2_siv/make_kat.py > tests/fixtures/efs2_siv/kat.txt
Consumed by `efs2_siv_known_answer_vectors` in tests/kernel_unit_tests.rs
(the real efs2_siv.rs + the real rng/drbg.rs ChaCha20, and the real fs.rs
record / superblock encoders).
"""
import hashlib
import hmac
import struct
import sys


def rotl(v, c):
    return ((v << c) & 0xFFFFFFFF) | (v >> (32 - c))


def block(key: bytes, counter: int, nonce: int) -> bytes:
    c = [0x61707865, 0x3320646E, 0x79622D32, 0x6B206574]
    k = list(struct.unpack("<8I", key))
    st = c + k + [counter & 0xFFFFFFFF, counter >> 32, nonce & 0xFFFFFFFF, nonce >> 32]
    w = st[:]

    def qr(a, b, cc, d):
        w[a] = (w[a] + w[b]) & 0xFFFFFFFF; w[d] = rotl(w[d] ^ w[a], 16)
        w[cc] = (w[cc] + w[d]) & 0xFFFFFFFF; w[b] = rotl(w[b] ^ w[cc], 12)
        w[a] = (w[a] + w[b]) & 0xFFFFFFFF; w[d] = rotl(w[d] ^ w[a], 8)
        w[cc] = (w[cc] + w[d]) & 0xFFFFFFFF; w[b] = rotl(w[b] ^ w[cc], 7)

    for _ in range(10):
        qr(0, 4, 8, 12); qr(1, 5, 9, 13); qr(2, 6, 10, 14); qr(3, 7, 11, 15)
        qr(0, 5, 10, 15); qr(1, 6, 11, 12); qr(2, 7, 8, 13); qr(3, 4, 9, 14)
    return struct.pack("<16I", *[(w[i] + st[i]) & 0xFFFFFFFF for i in range(16)])


def stream(key: bytes, nonce: int, counter: int, n: int) -> bytes:
    out = b"".join(block(key, counter + i, nonce) for i in range((n + 63) // 64))[:n]
    try:
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms
        iv = struct.pack("<IIII", counter & 0xFFFFFFFF, counter >> 32, nonce & 0xFFFFFFFF, nonce >> 32)
        other = Cipher(algorithms.ChaCha20(key, iv), mode=None).encryptor().update(bytes(n))
        assert other == out, "cryptography ChaCha20 disagrees with the DJB block function"
    except ImportError:
        pass
    return out


def siv_params(domain: int, tag: bytes):
    a = int.from_bytes(tag[0:8], "little")
    b = int.from_bytes(tag[8:16], "little")
    return (domain << 56) | (a & ((1 << 56) - 1)), (b & ((1 << 58) - 1)) << 6


def xor(a, b):
    return bytes(x ^ y for x, y in zip(a, b))


# RFC 8439 section 2.3.2 in the DJB layout: counter word 12 = 1, nonce bytes
# 00 00 00 09 | 00 00 00 4a | 00 00 00 00 -> word 13 = 0x09000000 (counter
# high), words 14/15 = 0x4a000000, 0.
RFC_KEY = bytes(range(32))
RFC_OUT = bytes.fromhex(
    "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e"
    "d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e")
assert block(RFC_KEY, 1 | (0x09000000 << 32), 0x4A000000) == RFC_OUT

lines = []
emit = lambda k, v: lines.append(f"{k} {v.hex() if isinstance(v, bytes) else v}")
emit("rfc8439_key", RFC_KEY)
emit("rfc8439_counter", f"{1 | (0x09000000 << 32):x}")
emit("rfc8439_nonce", f"{0x4A000000:x}")
emit("rfc8439_block", RFC_OUT)

# 1. A full record-size SIV stream (efs2_siv::xor_meta, V6, DOMAIN_RECORD).
key = bytes(range(32))
tag = bytes((7 * i + 3) & 0xFF for i in range(32))
pt = bytes(i % 251 for i in range(4064))
nonce, ctr = siv_params(0x52, tag)
emit("siv1_key", key); emit("siv1_domain", "52"); emit("siv1_tag", tag)
emit("siv1_nonce", f"{nonce:x}"); emit("siv1_counter", f"{ctr:x}")
emit("siv1_plain", pt); emit("siv1_cipher", xor(pt, stream(key, nonce, ctr, len(pt))))

# 2. The TOP counter window (2^58 - 1) << 6, superblock domain, 472 bytes.
tag2 = b"\xff" * 16 + bytes(range(16))
nonce2, ctr2 = siv_params(0x53, tag2)
assert ctr2 == ((1 << 58) - 1) << 6 and (ctr2 & 0xFFFFFFFF) + 63 <= 0xFFFFFFFF
emit("siv2_key", key); emit("siv2_domain", "53"); emit("siv2_tag", tag2)
emit("siv2_nonce", f"{nonce2:x}"); emit("siv2_counter", f"{ctr2:x}")
emit("siv2_cipher", stream(key, nonce2, ctr2, 472))

# 3. The v5 positional stream at first_index 6 (slot 5), 4096 bytes.
V5_NONCE = 0x4546_5332_4D65_7461
emit("v5_first_index", "6")
emit("v5_stream", b"".join(block(key, (6 + s) * 8 + b, V5_NONCE) for s in range(8) for b in range(8)))

# 4. A whole v6 record as fs.rs writes it: K_enc = K_mac = 0x5c * 32 (the
#    host test's `test_rekey(0x5c)`), volume id 16..31, slot 7.
k = b"\x5c" * 32
vid = bytes(range(16, 32))
slot = 7
body = bytes((13 * i + 1) & 0xFF for i in range(4064))
rtag = hmac.new(k, b"EFS2-RC6" + vid + struct.pack("<I", slot) + body, hashlib.sha256).digest()
n4, c4 = siv_params(0x52, rtag)
emit("rec_vid", vid); emit("rec_slot", str(slot)); emit("rec_body", body)
emit("rec_raw", rtag + xor(body, stream(k, n4, c4, 4064)))

# 5. A v6 superblock sector: region 100000, 1024 records, generation 9,
#    flags 0x02, no scratch, the same volume id.
prefix = b"EFS2" + bytes([6, 0, 0, 0])
sbody = bytearray(472)
struct.pack_into("<QII", sbody, 0, 100000, 1024, 9)
sbody[16] = 0x02
sbody[32:48] = vid
stag = hmac.new(k, b"EFS2-SB6" + prefix + bytes(sbody), hashlib.sha256).digest()
n5, c5 = siv_params(0x53, stag)
ks0 = block(k, 0, V5_NONCE)[:8]
emit("sb_sector", xor(prefix, ks0) + stag + xor(bytes(sbody), stream(k, n5, c5, 472)))

sys.stdout.write("# generated by tests/fixtures/efs2_siv/make_kat.py - do not edit\n")
sys.stdout.write("\n".join(lines) + "\n")
