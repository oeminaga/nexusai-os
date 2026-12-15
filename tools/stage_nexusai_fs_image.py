#!/usr/bin/env python3

from __future__ import annotations

import argparse
import ast
import hashlib
import hmac
import os
import pathlib
import struct


# EFS2 (src/kernel/fs.rs, format v6 since 2026-11-26): superblock + append-
# only 4 KiB log records + 64 KiB extent units.  This tool emits exactly that
# layout; the field offsets below MUST match fs.rs (R_* / SB6_* constants)
# byte for byte, and the metadata keystream derivation MUST match
# src/kernel/efs2_siv.rs (`efs2_siv_params` below).  v6 replaced v5's
# positional metadata keystream, which reused keystream between neighbouring
# log slots and the superblock padding (P-1: names and inline files readable
# offline without the key); a v5 image is migrated in place by the kernel.
BLOCK_SIZE = 512
SB_SECTORS = 8
RECORD_SECTORS = 8
RECORD_BYTES = 4096
LOG_SECTORS_MAX = 262_144  # 128 MiB
EXTENT_UNIT_SECTORS = 128  # 64 KiB
MAX_NAME_LEN = 32
MAX_PATH_LEN = 192
FS_STATE_MAGIC = b"EFS2"
FS_STATE_VERSION = 6
FS_RECORD_MAGIC = b"EFR2"
# Metadata keystream domain (ASCII "EFS2Meta"); data area uses "EFS2Data".
FS_META_CHACHA_NONCE = 0x4546_5332_4D65_7461
FS_DATA_CHACHA_NONCE = 0x4546_5332_4461_7461
FS_KEY_DERIVATION_LABEL = b"nexusai-efs2-key-v1"
FS_HMAC_DERIVATION_LABEL = b"nexusai-efs2-hmac-v1"
FS_KEY_PERSISTENCE_EPHEMERAL = "ephemeral-random"
FS_KEY_PERSISTENCE_PROVISIONED = "provisioned-hmac"

# Record types / field offsets (fs.rs).
REC_CREATE_FILE = 1
REC_CREATE_DIR = 2
R_VERSION = 4
R_TYPE = 5
R_FLAGS = 6
R_SEQ = 8
R_GENERATION = 16
R_INODE = 20
R_PARENT = 22
R_NAME_LEN = 24
R_NAME = 25
R_SIZE = 57
R_MODE = 65
R_INLINE_LEN = 67
R_EXT_COUNT = 69
R_PAYLOAD = 71
INLINE_MAX = RECORD_BYTES - R_PAYLOAD - 32  # 3993

NODE_FILE = 0
NODE_DIR = 1
MODE_DIR = 0o755
MODE_FILE = 0o644

CHACHA20_CONST = (
    0x6170_7865,
    0x3320_646E,
    0x7962_2D32,
    0x6B20_6574,
)


def parse_size(value: str) -> int:
    text = value.strip().upper()
    suffixes = {
        "K": 1024,
        "M": 1024 * 1024,
        "G": 1024 * 1024 * 1024,
    }
    if text and text[-1] in suffixes:
        return int(text[:-1]) * suffixes[text[-1]]
    return int(text)


def split_components(path: str) -> list[str]:
    if not path.startswith("/"):
        raise ValueError(f"guest path must be absolute: {path}")
    if len(path) > MAX_PATH_LEN:
        raise ValueError(f"guest path too long: {path}")
    components = [part for part in path.split("/") if part]
    for component in components:
        if len(component.encode("utf-8")) > MAX_NAME_LEN:
            raise ValueError(f"guest path component too long: {component}")
    return components


def parse_bool(value: str) -> bool:
    lowered = value.strip().lower()
    if lowered in {"1", "true", "yes", "on"}:
        return True
    if lowered in {"0", "false", "no", "off"}:
        return False
    raise ValueError(f"invalid boolean value: {value}")


def parse_scalar(raw_value: str) -> object:
    value = raw_value.strip()
    if not value:
        return ""
    if value[0] in {"\"", "'"}:
        return ast.literal_eval(value)
    lowered = value.lower()
    if lowered in {"true", "false"}:
        return lowered == "true"
    return value


def load_branding_config(path: pathlib.Path) -> dict[str, object]:
    config: dict[str, object] = {}
    for raw_line in path.read_text().splitlines():
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if raw_line[:1].isspace() or ":" not in raw_line:
            continue
        key, raw_value = raw_line.split(":", 1)
        config[key.strip()] = parse_scalar(raw_value)
    return config


def get_env_string(name: str) -> str | None:
    value = os.environ.get(name)
    if value is None:
        return None
    trimmed = value.strip()
    return trimmed or None


def derive_provisioned_fs_key(seed: bytes, *, label: bytes, device_id: str, serial_number: str, manufacturer: str, model: str) -> bytes:
    """Mirror of the kernel's HKDF-SHA256 derivation in `key_hierarchy::derive_key_material`.

    The kernel migrated to HKDF-SHA256 (RFC 5869) with a length-prefixed `info`
    parameter to close a length-extension hazard the prior `0x00`-separated
    custom HMAC-counter KDF had.  The staging tool MUST mirror that exactly so
    the FDE master key derived here matches the kernel's at-rest key — otherwise
    every block decrypts to garbage and the kernel reformats the disk on boot.
    """
    # Root key: the on-disk seed, zero-padded to 32 bytes (mirrors
    # `ensure_root_key` in key_hierarchy.rs).
    root_key = bytearray(32)
    copy_len = min(len(seed), 32)
    root_key[:copy_len] = seed[:copy_len]

    # `info` = concat(u16-BE length, bytes) for each component, in the exact
    # order key_hierarchy::derive_key_material uses them.
    components: list[bytes] = [
        label,
        device_id.encode("utf-8"),
        serial_number.encode("utf-8"),
        manufacturer.encode("utf-8"),
        model.encode("utf-8"),
    ]
    info = bytearray()
    for comp in components:
        comp_len = min(len(comp), 0xFFFF)
        info.extend(comp_len.to_bytes(2, "big"))
        info.extend(comp[:comp_len])

    # HKDF-Extract: PRK = HMAC-SHA256(salt, IKM).  When salt is None the kernel's
    # `Hkdf::<Sha256>::new(None, root_key)` follows RFC 5869 §2.2 and uses
    # HashLen (32) zero bytes as the salt.
    salt = bytes(32)
    prk = hmac.new(salt, bytes(root_key), hashlib.sha256).digest()

    # HKDF-Expand for L = 32 (single SHA-256 block):
    #   T(1) = HMAC(PRK, info || 0x01)
    expand_input = bytes(info) + bytes([1])
    okm = hmac.new(prk, expand_input, hashlib.sha256).digest()
    return okm[:32]


def rotl32(value: int, shift: int) -> int:
    return ((value << shift) & 0xFFFF_FFFF) | (value >> (32 - shift))


def quarter_round(state: list[int], a: int, b: int, c: int, d: int) -> None:
    state[a] = (state[a] + state[b]) & 0xFFFF_FFFF
    state[d] ^= state[a]
    state[d] = rotl32(state[d], 16)

    state[c] = (state[c] + state[d]) & 0xFFFF_FFFF
    state[b] ^= state[c]
    state[b] = rotl32(state[b], 12)

    state[a] = (state[a] + state[b]) & 0xFFFF_FFFF
    state[d] ^= state[a]
    state[d] = rotl32(state[d], 8)

    state[c] = (state[c] + state[d]) & 0xFFFF_FFFF
    state[b] ^= state[c]
    state[b] = rotl32(state[b], 7)


def chacha20_block(key_words: tuple[int, ...], counter: int, nonce: int) -> bytes:
    state = [
        CHACHA20_CONST[0],
        CHACHA20_CONST[1],
        CHACHA20_CONST[2],
        CHACHA20_CONST[3],
        *key_words,
        counter & 0xFFFF_FFFF,
        (counter >> 32) & 0xFFFF_FFFF,
        nonce & 0xFFFF_FFFF,
        (nonce >> 32) & 0xFFFF_FFFF,
    ]
    working = state.copy()

    for _ in range(10):
        quarter_round(working, 0, 4, 8, 12)
        quarter_round(working, 1, 5, 9, 13)
        quarter_round(working, 2, 6, 10, 14)
        quarter_round(working, 3, 7, 11, 15)
        quarter_round(working, 0, 5, 10, 15)
        quarter_round(working, 1, 6, 11, 12)
        quarter_round(working, 2, 7, 8, 13)
        quarter_round(working, 3, 4, 9, 14)

    output = [((working[index] + state[index]) & 0xFFFF_FFFF) for index in range(16)]
    return struct.pack("<16I", *output)


# v6 metadata SIV (mirror of src/kernel/efs2_siv.rs).
SIV_DOMAIN_RECORD = 0x52
SIV_DOMAIN_SUPERBLOCK = 0x53
SIV_MAC_LABEL_RECORD = b"EFS2-RC6"
SIV_MAC_LABEL_SUPERBLOCK = b"EFS2-SB6"
REC6_BODY = 32
REC6_BODY_LEN = RECORD_BYTES - REC6_BODY
SB6_TAG = 8
SB6_BODY = 40
# 2026-11-27 (crypto review I-2, fs.rs `record_binding` / SB6_B_VOLID): a
# random per-image volume id lives in the authenticated superblock body and is
# bound, with the slot index, into every record's MAC input, so a record
# verifies only in its own slot of its own volume.  A random id per image also
# makes identical staged trees encrypt differently on every card (review M-3).
VOLUME_ID_LEN = 16
SB6_B_VOLID = 32
# Clear scrub marker in superblock sector 1 (fs.rs SCRUB_MAGIC, review I-1):
# "EFS2SCRB" | log records u32 | region sectors u64 | high-water slot u32 |
# sha256([0..24))[0..4].  The image's log is zero past the staged records.
SCRUB_MAGIC = b"EFS2SCRB"
SCRUB_STEP_SLOTS = 256


def efs2_siv_params(domain: int, tag: bytes) -> tuple[int, int]:
    """(nonce, first counter) of the v6 stream for `tag` (efs2_siv::stream_params)."""
    a = int.from_bytes(tag[0:8], "little")
    b = int.from_bytes(tag[8:16], "little")
    nonce = (domain << 56) | (a & ((1 << 56) - 1))
    counter = (b & ((1 << 58) - 1)) << 6
    return nonce, counter


def chacha_stream(fs_key: bytes, nonce: int, counter: int, length: int) -> bytes:
    """`length` keystream bytes from 64-bit `counter` under 64-bit `nonce`."""
    try:
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms
        # The 16-byte "nonce" is ChaCha state words 12..15 = counter lo/hi,
        # nonce lo/hi.  v6 windows are 64-block aligned and <= 64 blocks, so
        # the low counter word never carries into the high one.
        ietf = struct.pack("<IIII", counter & 0xFFFF_FFFF, (counter >> 32) & 0xFFFF_FFFF,
                           nonce & 0xFFFF_FFFF, (nonce >> 32) & 0xFFFF_FFFF)
        return Cipher(algorithms.ChaCha20(fs_key, ietf), mode=None).encryptor().update(bytes(length))
    except ImportError:
        pass
    key_words = struct.unpack("<8I", fs_key)
    out = bytearray()
    block = 0
    while len(out) < length:
        out += chacha20_block(key_words, counter + block, nonce)
        block += 1
    return bytes(out[:length])


def xor_bytes(a: bytes, b: bytes) -> bytes:
    return bytes(x ^ y for x, y in zip(a, b))


def crypt_block(block_index: int, block: bytes, fs_key: bytes, nonce: int) -> bytes:
    if len(block) != BLOCK_SIZE:
        raise ValueError(f"expected {BLOCK_SIZE}-byte block, got {len(block)} bytes")

    # Fast path: use the cryptography library's native ChaCha20 (C extension).
    # The IETF 16-byte nonce encodes: [counter_lo(4B)] [state13(4B)] [nonce_lo(4B)] [nonce_hi(4B)]
    # Our scheme uses a 64-bit counter and 64-bit nonce; for block sizes we encounter
    # counter < 2^32 so state[13] stays 0.  The nonce words map directly to state[14..15].
    try:
        from cryptography.hazmat.primitives.ciphers import Cipher, algorithms
        ietf_nonce = struct.pack(
            "<IIII",
            block_index * 8,                         # initial counter → state[12]
            0,                                        # state[13] = upper counter bits = 0
            nonce & 0xFFFF_FFFF,                      # state[14]
            (nonce >> 32) & 0xFFFF_FFFF,              # state[15]
        )
        cipher = Cipher(algorithms.ChaCha20(fs_key, ietf_nonce), mode=None)
        enc = cipher.encryptor()
        return enc.update(block)
    except ImportError:
        pass

    # Pure-Python fallback
    key_words = struct.unpack("<8I", fs_key)
    output = bytearray(block)
    base_counter = block_index * 8
    for chunk in range(8):
        keystream = chacha20_block(key_words, base_counter + chunk, nonce)
        start = chunk * 64
        end = start + 64
        for index in range(start, end):
            output[index] ^= keystream[index - start]
    return bytes(output)


def efs2_hmac_key(fs_key: bytes | None) -> bytes:
    """EFS2 record/superblock HMAC key — mirrors fs.rs::init_hmac_key.

    Encryption on (provisioned-hmac): the caller passes the HKDF-derived
    `nexusai-efs2-hmac-v1` key.  Encryption off: the deterministic EFS1-parity
    form sha256(label ++ zeros) so unencrypted volumes mount across reboots.
    """
    if fs_key is not None:
        return fs_key
    return hashlib.sha256(FS_HMAC_DERIVATION_LABEL + bytes(36)).digest()


def resolve_storage_encryption(args: argparse.Namespace) -> tuple[bytes | None, bytes, bool, str]:
    # Test-only escape hatch: force BOTH EFS2 keys (data + HMAC) to a fixed
    # value, bypassing derivation — used by the kernel host-test round trip,
    # whose key_hierarchy shim returns a fixed key for every label.
    if args.fs_key_hex:
        forced = bytes.fromhex(args.fs_key_hex)
        if len(forced) != 32:
            raise SystemExit("--fs-key-hex must be 64 hex chars (32 bytes)")
        return forced, forced, True, FS_KEY_PERSISTENCE_PROVISIONED
    branding_path = args.branding.resolve()
    config = load_branding_config(branding_path)

    fs_encryption_override = args.fs_encryption
    if fs_encryption_override is None:
        fs_encryption_override = get_env_string("NEXUSAI_FS_ENCRYPTION_OVERRIDE")
    if fs_encryption_override is not None:
        fs_encryption_enabled = parse_bool(fs_encryption_override)
    else:
        fs_encryption_enabled = bool(config.get("fs_encryption", False))

    strategy = (
        args.fs_key_persistence_strategy
        or get_env_string("NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY")
        or str(config.get("fs_key_persistence_strategy", FS_KEY_PERSISTENCE_EPHEMERAL)).strip().lower()
    )

    seed_path_value = args.fs_key_seed or get_env_string("NEXUSAI_FS_KEY_SEED_PATH") or str(config.get("fs_key_seed_path", "")).strip()

    if not fs_encryption_enabled:
        # EFS2 HMAC keys are still needed (records are always tagged); with
        # encryption off the kernel uses the deterministic zero-key form, so
        # no seed is required.
        return None, efs2_hmac_key(None), False, strategy

    if strategy == FS_KEY_PERSISTENCE_EPHEMERAL:
        raise RuntimeError(
            "offline staging is incompatible with fs_encryption=true and fs_key_persistence_strategy=ephemeral-random; use provisioned-hmac with a seed or transfer files inside the guest"
        )

    if strategy != FS_KEY_PERSISTENCE_PROVISIONED:
        raise RuntimeError(f"unsupported fs key persistence strategy: {strategy}")

    if not seed_path_value:
        raise RuntimeError(
            "provisioned-hmac requires a provisioning seed; set fs_key_seed_path in branding, NEXUSAI_FS_KEY_SEED_PATH, or --fs-key-seed"
        )

    seed_path = pathlib.Path(seed_path_value).expanduser()
    if not seed_path.is_absolute():
        seed_path = branding_path.parent / seed_path
    if not seed_path.is_file():
        raise RuntimeError(f"filesystem key seed does not exist: {seed_path}")

    seed = seed_path.read_bytes()
    if len(seed) < 32:
        raise RuntimeError(f"filesystem key seed must be at least 32 bytes: {seed_path}")

    identity = dict(
        device_id=str(config.get("device_id", "")),
        serial_number=str(config.get("serial_number", "")),
        manufacturer=str(config.get("manufacturer", "")),
        model=str(config.get("model", "")),
    )
    fs_key = derive_provisioned_fs_key(seed, label=FS_KEY_DERIVATION_LABEL, **identity)
    hmac_key = derive_provisioned_fs_key(seed, label=FS_HMAC_DERIVATION_LABEL, **identity)
    return fs_key, hmac_key, True, strategy


class Efs2ImageBuilder:
    """Builds an EFS2 volume image: superblock + log records + extent data.

    The record encoding MUST match src/kernel/fs.rs byte for byte (R_*
    offsets, LE fields, v6 SIV records and superblock — see efs2_siv.rs —,
    data under the FS_DATA domain at the data-area-relative sector index).
    """

    def __init__(self, data_key: bytes | None, hmac_key: bytes, region_sectors: int,
                 region_start: int = 0) -> None:
        self.data_key = data_key  # None = encryption disabled (plaintext)
        self.hmac_key = hmac_key
        self.region_sectors = region_sectors
        # Mirrors src/kernel/fs.rs's `configure_region(base, sectors)`: the
        # region may start anywhere on the device (OTA-6, 2026-10-10 — lets
        # a host-staged image deliberately skip the OTA window the same way
        # the kernel's own virtio mount does), so every absolute write below
        # is offset by `region_start` instead of assuming sector 0.
        self.region_start = region_start
        self.log_sectors = min((region_sectors - SB_SECTORS) // 4, LOG_SECTORS_MAX) & ~(RECORD_SECTORS - 1)
        self.log_records = self.log_sectors // RECORD_SECTORS
        self.data_base = region_start + SB_SECTORS + self.log_sectors
        self.data_sectors = (region_sectors - SB_SECTORS - self.log_sectors) // EXTENT_UNIT_SECTORS * EXTENT_UNIT_SECTORS
        self.records: list[bytes] = []
        self.data_writes: dict[int, bytes] = {}  # data-area-relative sector -> plaintext 512 B
        self.next_inode = 1
        self.alloc_cursor = 0  # data-area-relative sector, unit-aligned
        self.path_to_inode: dict[str, int] = {"/": 0}
        self.volume_id = os.urandom(VOLUME_ID_LEN)
        if self.volume_id == bytes(VOLUME_ID_LEN):  # all-zero = pre-binding dev volume
            self.volume_id = b"\x01" + self.volume_id[1:]

    def _crypt_data(self, index: int, block: bytes) -> bytes:
        if self.data_key is None:
            return block
        return crypt_block(index, block, self.data_key, FS_DATA_CHACHA_NONCE)

    def _siv(self, domain: int, tag: bytes, data: bytes) -> bytes:
        if self.data_key is None:
            return data
        nonce, counter = efs2_siv_params(domain, tag)
        return xor_bytes(data, chacha_stream(self.data_key, nonce, counter, len(data)))

    def _v5_prefix_keystream(self) -> bytes:
        """v5 keystream bytes 0..8 (META nonce, counter 0) over the superblock
        magic + version in BOTH formats (fs.rs v6 layout note)."""
        if self.data_key is None:
            return bytes(8)
        return chacha_stream(self.data_key, FS_META_CHACHA_NONCE, 0, 8)

    def _record(self, rtype: int, inode: int, parent: int, name: bytes, size: int, mode: int,
                inline: bytes, extents: list[tuple[int, int]]) -> None:
        buf = bytearray(REC6_BODY_LEN)
        buf[0:4] = FS_RECORD_MAGIC
        buf[R_VERSION] = FS_STATE_VERSION
        buf[R_TYPE] = rtype
        struct.pack_into("<Q", buf, R_SEQ, len(self.records))
        struct.pack_into("<I", buf, R_GENERATION, 0)
        struct.pack_into("<H", buf, R_INODE, inode)
        struct.pack_into("<H", buf, R_PARENT, parent)
        buf[R_NAME_LEN] = len(name)
        buf[R_NAME:R_NAME + len(name)] = name
        struct.pack_into("<Q", buf, R_SIZE, size)
        struct.pack_into("<H", buf, R_MODE, mode)
        struct.pack_into("<H", buf, R_INLINE_LEN, len(inline))
        struct.pack_into("<H", buf, R_EXT_COUNT, len(extents))
        off = R_PAYLOAD
        buf[off:off + len(inline)] = inline
        off += len(inline)
        for start, length in extents:
            struct.pack_into("<II", buf, off, start, length)
            off += 8
        # v6: SIV tag over label || volume id || slot (u32 LE) || whole body
        # (padding included), in clear in front of the encrypted body.  The
        # tool writes record i into slot i (seq i, generation 0).
        slot = len(self.records)
        binding = self.volume_id + struct.pack("<I", slot)
        tag = hmac.new(self.hmac_key, SIV_MAC_LABEL_RECORD + binding + bytes(buf), hashlib.sha256).digest()
        if len(self.records) >= self.log_records:
            raise RuntimeError("staged tree exceeds the log capacity of this image size")
        self.records.append(tag + self._siv(SIV_DOMAIN_RECORD, tag, bytes(buf)))

    def _alloc_inode(self) -> int:
        inode = self.next_inode
        self.next_inode += 1
        if self.next_inode >= 4096:
            raise RuntimeError("filesystem ran out of inodes (EFS2 cap 4096)")
        return inode

    def ensure_dir(self, guest_dir: str) -> int:
        components = split_components(guest_dir)
        current_path = "/"
        current_inode = 0
        for component in components:
            current_path = f"{current_path.rstrip('/')}/{component}"
            existing = self.path_to_inode.get(current_path)
            if existing is not None:
                current_inode = existing
                continue
            inode = self._alloc_inode()
            self._record(REC_CREATE_DIR, inode, current_inode, component.encode("utf-8"),
                         0, MODE_DIR, b"", [])
            self.path_to_inode[current_path] = inode
            current_inode = inode
        return current_inode

    def write_file(self, guest_path: str, data: bytes) -> None:
        components = split_components(guest_path)
        if not components:
            raise RuntimeError("cannot write to root path")
        parent_path = "/" if len(components) == 1 else "/" + "/".join(components[:-1])
        parent_inode = self.ensure_dir(parent_path)
        name = components[-1].encode("utf-8")
        inode = self._alloc_inode()

        if len(data) <= INLINE_MAX:
            # Small file: content lives IN the create record; no data area.
            self._record(REC_CREATE_FILE, inode, parent_inode, name, len(data), MODE_FILE,
                         data, [])
            return

        units = (len(data) + EXTENT_UNIT_SECTORS * BLOCK_SIZE - 1) // (EXTENT_UNIT_SECTORS * BLOCK_SIZE)
        start = self.alloc_cursor
        length = units * EXTENT_UNIT_SECTORS
        if start + length > self.data_sectors:
            raise RuntimeError("staged tree exceeds the image's data area")
        self.alloc_cursor += length
        padded = bytearray(length * BLOCK_SIZE)
        padded[:len(data)] = data
        for i in range(length):
            sector = bytes(padded[i * BLOCK_SIZE:(i + 1) * BLOCK_SIZE])
            self.data_writes[start + i] = sector
        self._record(REC_CREATE_FILE, inode, parent_inode, name, len(data), MODE_FILE,
                     b"", [(start, length)])

    def stage_tree(self, source_dir: pathlib.Path, guest_dir: str) -> None:
        self.ensure_dir(guest_dir)
        for path in sorted(source_dir.rglob("*")):
            relative = path.relative_to(source_dir)
            guest_path = f"{guest_dir.rstrip('/')}/{relative.as_posix()}"
            if path.is_dir():
                self.ensure_dir(guest_path)
            elif path.is_file():
                self.write_file(guest_path, path.read_bytes())

    def write_image(self, image_path: pathlib.Path, image_size: int) -> None:
        minimum_size = (self.region_start + self.region_sectors) * BLOCK_SIZE
        if image_size < minimum_size:
            raise RuntimeError(f"image size {image_size} is too small; need at least {minimum_size} bytes")

        # v6 superblock, sector 0 only: prefix (magic, version) under the v5
        # keystream bytes 0..8, SIV tag in clear, SIV-encrypted body
        # (region u64 @0, log records u32 @8, generation u32 @12 = 0, flags
        # @16 = 0, checkpoint records @20 = 0, scratch LBA @24 = 0, volume id
        # @32..48); sector 1 the clear scrub marker, sectors 2-7 zero.
        prefix = FS_STATE_MAGIC + bytes([FS_STATE_VERSION, 0, 0, 0])
        body = bytearray(BLOCK_SIZE - SB6_BODY)
        struct.pack_into("<Q", body, 0, self.region_sectors)
        struct.pack_into("<I", body, 8, self.log_records)
        body[SB6_B_VOLID:SB6_B_VOLID + VOLUME_ID_LEN] = self.volume_id
        tag = hmac.new(self.hmac_key, SIV_MAC_LABEL_SUPERBLOCK + prefix + bytes(body), hashlib.sha256).digest()
        sb = bytearray(SB_SECTORS * BLOCK_SIZE)
        sb[0:8] = xor_bytes(prefix, self._v5_prefix_keystream())
        sb[SB6_TAG:SB6_TAG + 32] = tag
        sb[SB6_BODY:BLOCK_SIZE] = self._siv(SIV_DOMAIN_SUPERBLOCK, tag, bytes(body))
        # Sector 1: the scrub marker (no slot at or past H was written).
        hw = min(self.log_records, -(-len(self.records) // SCRUB_STEP_SLOTS) * SCRUB_STEP_SLOTS)
        marker = bytearray(BLOCK_SIZE)
        marker[0:8] = SCRUB_MAGIC
        struct.pack_into("<I", marker, 8, self.log_records)
        struct.pack_into("<Q", marker, 12, self.region_sectors)
        struct.pack_into("<I", marker, 20, hw)
        marker[24:28] = hashlib.sha256(bytes(marker[:24])).digest()[:4]
        sb[BLOCK_SIZE:2 * BLOCK_SIZE] = marker

        with image_path.open("wb") as handle:
            handle.truncate(image_size)
            handle.seek(self.region_start * BLOCK_SIZE)
            handle.write(bytes(sb))
            for slot, record in enumerate(self.records):
                handle.seek((self.region_start + SB_SECTORS + slot * RECORD_SECTORS) * BLOCK_SIZE)
                handle.write(record)
            for rel_sector, payload in self.data_writes.items():
                handle.seek((self.data_base + rel_sector) * BLOCK_SIZE)
                handle.write(self._crypt_data(rel_sector, payload))


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Stage a host directory tree into a fresh NexusAI virtio filesystem image")
    parser.add_argument("--image", required=True, type=pathlib.Path, help="Output raw disk image path")
    parser.add_argument("--image-size", default="64M", help="Raw image size, e.g. 64M")
    parser.add_argument("--source-dir", required=True, type=pathlib.Path, help="Host directory to copy into the image")
    parser.add_argument("--guest-dir", required=True, help="Absolute guest destination directory, e.g. /models/tinystories20m")
    parser.add_argument("--branding", default=pathlib.Path("branding.yaml"), type=pathlib.Path, help="Branding config used to resolve device identity and FS encryption policy")
    parser.add_argument("--fs-encryption", choices=["true", "false"], help="Override branding fs_encryption for this image build")
    parser.add_argument("--fs-key-persistence-strategy", choices=[FS_KEY_PERSISTENCE_EPHEMERAL, FS_KEY_PERSISTENCE_PROVISIONED], help="Override filesystem key persistence strategy for this image build")
    parser.add_argument("--fs-key-seed", help="Override path to per-device FS key provisioning seed")
    parser.add_argument("--fs-key-hex", help=argparse.SUPPRESS)  # test-only: force both EFS2 keys
    parser.add_argument(
        "--region-end-lba",
        type=int,
        default=0,
        help="Cap the EFS2 region below this LBA (e.g. the run-llm disk-blob pack LBA); 0 = whole image. The kernel adopts the on-disk region when it fits the device.",
    )
    parser.add_argument(
        "--region-start-lba",
        type=int,
        default=0,
        help="Start the EFS2 region at this LBA instead of sector 0 (OTA-6, 2026-10-10) -- e.g. past the QEMU A/B OTA window (ota_doorbell_plan::OTA_WINDOW_HI_LBA, 147456) so a staged image never overlaps it, the same way the kernel's own virtio mount does. 0 = start of image.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    source_dir = args.source_dir.resolve()
    if not source_dir.is_dir():
        raise SystemExit(f"source directory does not exist: {source_dir}")

    fs_block_key, hmac_key, fs_encryption_enabled, fs_key_strategy = resolve_storage_encryption(args)

    image_sectors = parse_size(args.image_size) // BLOCK_SIZE
    region_start = args.region_start_lba
    if region_start < 0 or region_start > image_sectors:
        raise SystemExit(f"--region-start-lba {region_start} outside the image")
    region_end = image_sectors
    if args.region_end_lba:
        if args.region_end_lba <= 0 or args.region_end_lba > image_sectors:
            raise SystemExit(f"--region-end-lba {args.region_end_lba} outside the image")
        region_end = args.region_end_lba
    if region_end <= region_start:
        raise SystemExit(
            f"--region-start-lba {region_start} must be before --region-end-lba {region_end}"
        )
    region_sectors = region_end - region_start

    builder = Efs2ImageBuilder(data_key=fs_block_key, hmac_key=hmac_key, region_sectors=region_sectors,
                                region_start=region_start)
    builder.stage_tree(source_dir, args.guest_dir)
    args.image.parent.mkdir(parents=True, exist_ok=True)
    builder.write_image(args.image, parse_size(args.image_size))

    print(f"image={args.image}")
    print(f"guest_dir={args.guest_dir}")
    print(f"region_start={builder.region_start}")
    print(f"region_sectors={builder.region_sectors}")
    print(f"log_records={builder.log_records}")
    print(f"fs_encryption={str(fs_encryption_enabled).lower()}")
    print(f"fs_key_persistence_strategy={fs_key_strategy}")
    print(f"fs_payload_encrypted={'yes' if fs_block_key is not None else 'no'}")
    print(f"files_staged={sum(1 for path in source_dir.rglob('*') if path.is_file())}")
    print(f"records={len(builder.records)}")
    print(f"data_sectors_used={builder.alloc_cursor}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
