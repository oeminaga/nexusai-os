#!/usr/bin/env python3
"""Vendor-side tool for the NexusAI interaction log's raw regions (UCF LOG-007).

Owner decisions 2026-12-09: text capture (level 3) is allowed on every
channel, retention is the vendor's setting, and the text goes to a COLLECTOR
region on vendor-designated storage.  The device seals every text record to
the vendor's ML-KEM-768 public key (HPKE base mode, KEM 0x0041 /
HKDF-SHA256 / AES-128-GCM) and can never read it back; this tool is the
reader, run by whoever holds the private key.

    keygen <dir>                       ML-KEM-768 key pair (OpenSSL >= 3.5):
                                       <dir>/iolog-seal.pem (PRIVATE, keep
                                       off the device) and <dir>/iolog-seal.pub
                                       (raw 1184 bytes, for the build:
                                       NEXUSAI_IO_LOG_SEAL_PUBKEY)
    mark <image> <lba> <sectors> (--pub <file> | --no-key)
                                       write the collector marker (the region
                                       must be space nothing else uses).  The
                                       image may be a whole device (eMMC, SSD,
                                       /dev/rdiskN); the kernel looks at LBA
                                       2048 there by default
                                       (NEXUSAI_IO_COLLECTOR_DEV_LBA) and at
                                       NEXUSAI_IO_COLLECTOR_LBA on the boot
                                       medium.  --pub = the sealing public key
                                       the build carries: a device marked for
                                       another key is refused (foreign-key).
    rows <image> <lba>                 print the rows in the region
    read <image> <lba> --key <pem>     print rows and decrypt the text records

Shares no code with the kernel (src/kernel/interaction_backup.rs is the
layout, src/kernel/interaction_text.rs the text lines, src/kernel/hpke.rs the
sealing).  Needs the `cryptography` package for AES-GCM and `openssl` on
PATH for ML-KEM decapsulation.
"""
import argparse
import base64
import hashlib
import hmac
import pathlib
import re
import struct
import subprocess
import sys
import tempfile
import zlib

SECTOR = 512
HEADER = 26
DATA = SECTOR - HEADER
HEAD_SECTORS = 2
MIN_REGION = 64
MARKER_MAGIC = b"NXIOBKR1"
VERSION = 2
INFO = b"nexusai interaction-log text v1"
KEM_ID, KDF_ID, AEAD_ID = 0x0041, 0x0001, 0x0001


COLLECTOR_VERSION = 3
KEY_ID_LEN = 16


def marker(sectors: int) -> bytes:
    """Backup-region marker (version 2, written by the kernel)."""
    return (MARKER_MAGIC + struct.pack("<IQ", VERSION, sectors)).ljust(SECTOR, b"\0")


def key_id(pub: bytes | None) -> bytes:
    """First 16 bytes of sha256(sealing public key); zeros = no key."""
    return hashlib.sha256(pub).digest()[:KEY_ID_LEN] if pub else bytes(KEY_ID_LEN)


def collector_marker(sectors: int, kid: bytes) -> bytes:
    """Collector marker (version 3, src/kernel/io_collector_pick.rs)."""
    return (MARKER_MAGIC + struct.pack("<IQ", COLLECTOR_VERSION, sectors) + kid).ljust(SECTOR, b"\0")


def region_size(fh, lba: int) -> int:
    fh.seek(lba * SECTOR)
    first = fh.read(SECTOR)
    sectors = struct.unpack_from("<Q", first, 12)[0]
    ok = sectors >= MIN_REGION and (
        first == marker(sectors) or first == collector_marker(sectors, first[20:36])
    )
    if not ok:
        sys.exit(f"iolog: no region marker at LBA {lba}")
    return sectors


def ring_lines(image: pathlib.Path, lba: int) -> list[str]:
    with image.open("rb") as fh:
        sectors = region_size(fh, lba)
        n = sectors - HEAD_SECTORS
        fh.seek((lba + HEAD_SECTORS) * SECTOR)
        data = fh.read(n * SECTOR)
    found = {}
    for i in range(n):
        s = data[i * SECTOR:(i + 1) * SECTOR]
        if s[:4] != b"IOB2":
            continue
        seq, used = struct.unpack_from("<QH", s, 4)
        (crc,) = struct.unpack_from("<I", s, 14)
        if seq == 0 or used > DATA or seq % n != i:
            continue
        if zlib.crc32(s[:14] + s[18:]) != crc:
            continue
        found[seq] = s[HEADER:HEADER + used]
    if not found:
        return []
    out, cur, last = [], b"", None
    for seq in sorted(found):
        if last is not None and seq != last + 1:
            cur = None  # gap: drop the partial line on either side
        last = seq
        chunk = found[seq]
        for b in chunk:
            if b == 0x0A:
                if cur:
                    out.append(cur.decode("ascii", "replace"))
                cur = b""
            elif cur is not None:
                cur += bytes([b])
        if len(chunk) < DATA and seq != max(found):
            cur = None  # an older copy left by a failed rewrite: its tail is gone
    return out


# ── HPKE (RFC 9180) receiver side, ML-KEM-768 ─────────────────────────────

def _extract(salt: bytes, ikm: bytes) -> bytes:
    return hmac.new(salt or b"\0" * 32, ikm, hashlib.sha256).digest()


def _expand(prk: bytes, info: bytes, length: int) -> bytes:
    out, t, i = b"", b"", 1
    while len(out) < length:
        t = hmac.new(prk, t + info + bytes([i]), hashlib.sha256).digest()
        out += t
        i += 1
    return out[:length]


def _lx(suite, salt, label, ikm):
    return _extract(salt, b"HPKE-v1" + suite + label + ikm)


def _le(suite, prk, label, info, length):
    return _expand(prk, struct.pack(">H", length) + b"HPKE-v1" + suite + label + info, length)


def hpke_key(enc: bytes, pub: bytes, pem: pathlib.Path) -> tuple[bytes, bytes]:
    with tempfile.TemporaryDirectory() as d:
        e, ss = pathlib.Path(d, "enc"), pathlib.Path(d, "ss")
        e.write_bytes(enc)
        subprocess.run(["openssl", "pkeyutl", "-decap", "-inkey", str(pem), "-in", str(e),
                        "-out", str(ss)], check=True, capture_output=True)
        shared = ss.read_bytes()
    kem_suite = b"KEM" + struct.pack(">H", KEM_ID)
    eae = _lx(kem_suite, b"", b"eae_prk", shared)
    secret_kem = _le(kem_suite, eae, b"shared_secret", enc + pub, 32)
    suite = b"HPKE" + struct.pack(">HHH", KEM_ID, KDF_ID, AEAD_ID)
    ctx = b"\0" + _lx(suite, b"", b"psk_id_hash", b"") + _lx(suite, b"", b"info_hash", INFO)
    secret = _lx(suite, secret_kem, b"secret", b"")
    return _le(suite, secret, b"key", ctx, 16), _le(suite, secret, b"base_nonce", ctx, 12)


def public_raw(pem: pathlib.Path) -> bytes:
    der = subprocess.run(["openssl", "pkey", "-in", str(pem), "-pubout", "-outform", "DER"],
                         check=True, capture_output=True).stdout
    return der[-1184:]


def read_text(lines: list[str], pem: pathlib.Path) -> None:
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM

    pub = public_raw(pem)
    keys: dict[str, list] = {}
    ctxs: dict[str, tuple] = {}
    records: dict[tuple, dict] = {}
    for line in lines:
        if line.startswith("txkey "):
            m = re.match(r"txkey boot=(\d+) p=(\d+)/(\d+) d=(\S*)$", line)
            if m:
                parts = keys.setdefault(m[1], [None] * int(m[3]))
                parts[int(m[2]) - 1] = base64.b64decode(m[4])
                if all(p is not None for p in parts):
                    ctxs[m[1]] = hpke_key(b"".join(parts), pub, pem)
            continue
        if not line.startswith("tx "):
            print(line)
            continue
        head, _, data = line.partition(" d=")
        f = dict(t.split("=", 1) for t in head.split(" ")[1:])
        ctx = ctxs.get(f["boot"])
        if ctx is None:
            print(f"# text boot={f['boot']} id={f['id']}: no key line for this boot", file=sys.stderr)
            continue
        key, base = ctx
        nonce = base[:4] + bytes(a ^ b for a, b in zip(base[4:], struct.pack(">Q", int(f["c"]))))
        try:
            plain = AESGCM(key).decrypt(nonce, base64.b64decode(data), head.encode())
        except Exception:
            print(f"# text boot={f['boot']} id={f['id']} part {f['p']}: does not open "
                  "(changed, or another key)", file=sys.stderr)
            continue
        part, total = map(int, f["p"].split("/"))
        rec = records.setdefault((f["boot"], f["id"]), {"f": f, "parts": [None] * total})
        rec["parts"][part - 1] = plain
        if all(p is not None for p in rec["parts"]):
            text = b"".join(rec["parts"]).decode("utf-8", "replace")
            print(f"text boot={f['boot']} req={f['req']} ch={f['ch']} k={f['k']} "
                  f"id={f['id']} len={f['len']}: {text!r}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("keygen")
    k.add_argument("dir", type=pathlib.Path)
    m = sub.add_parser("mark")
    m.add_argument("image", type=pathlib.Path)
    m.add_argument("lba", type=int)
    m.add_argument("sectors", type=int)
    g = m.add_mutually_exclusive_group(required=True)
    g.add_argument("--pub", type=pathlib.Path, help="sealing public key the build carries")
    g.add_argument("--no-key", action="store_true", help="for a build without a sealing key")
    for name in ("rows", "read"):
        r = sub.add_parser(name)
        r.add_argument("image", type=pathlib.Path)
        r.add_argument("lba", type=int)
        if name == "read":
            r.add_argument("--key", type=pathlib.Path, required=True)
    a = ap.parse_args()
    if a.cmd == "keygen":
        a.dir.mkdir(parents=True, exist_ok=True)
        pem = a.dir / "iolog-seal.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ML-KEM-768", "-out", str(pem)], check=True)
        pem.chmod(0o600)
        (a.dir / "iolog-seal.pub").write_bytes(public_raw(pem))
        print(f"iolog: private key {pem} (keep it off the device), public {a.dir / 'iolog-seal.pub'}")
    elif a.cmd == "mark":
        if a.sectors < MIN_REGION:
            sys.exit(f"iolog: a region is at least {MIN_REGION} sectors")
        with a.image.open("r+b") as fh:
            fh.seek(a.lba * SECTOR)
            kid = key_id(None if a.no_key else a.pub.read_bytes())
            fh.write(collector_marker(a.sectors, kid) + bytes(SECTOR))  # + blank checkpoint
        print(f"iolog: collector marker at LBA {a.lba}, {a.sectors} sectors, key id {kid.hex()}")
    elif a.cmd == "rows":
        for line in ring_lines(a.image, a.lba):
            if not line.startswith(("tx ", "txkey ")):
                print(line)
    else:
        read_text(ring_lines(a.image, a.lba), a.key)


if __name__ == "__main__":
    main()
