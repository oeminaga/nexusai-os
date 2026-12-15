#!/usr/bin/env python3
"""Append a flat NXLLMPK1 pack to a virtio-blk disk image as a raw blob.

The kernel filesystem (`src/kernel/fs.rs`) is hard-capped at ~16 MB, so a
multi-hundred-megabyte LLM pack cannot be stored as an FS file. Instead, we
keep the FS in the first ~16 MB of the disk image and write the model pack as
a raw blob starting at a high LBA. The kernel reads the blob via
`blk_virtio::read_block` (no driver/FS changes required).

On-disk layout written by this tool:
  LBA  start_lba       : 512-byte header sector
                         [0..12]  magic = b"NXLLMPK1BLOB"
                         [12..16] reserved (zeros)
                         [16..24] pack_bytes (u64 little-endian)
                         [24..32] reserved (zeros)
                         [32..512] zero pad
  LBA  start_lba + 1 .. : contiguous pack bytes (zero-padded to 512)

The host disk image file is grown as needed to fit the blob.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import sys

SECTOR_SIZE = 512
BLOB_MAGIC = b"NXLLMPK1BLOB"  # 12 bytes; matches BLOB_HEADER_MAGIC in llm_engine.rs
# 12 bytes (mirrors NXLLMPK1BLOB length). Padded with NUL so the on-disk magic
# slot has a single canonical layout the kernel-side loader can `memcmp` cheaply.
GGUF_BLOB_MAGIC = b"NXGGUFBLOB\x00\x00"
DEFAULT_START_LBA = 65535  # 32 MB into the image; well past the 16 MB FS region


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--image", required=True, type=pathlib.Path,
                    help="Disk image file to modify in place")
    # `--pack` is the historical name; `--blob` is accepted as an alias so the
    # CLI reads cleanly when shipping a raw GGUF (`--blob in.gguf --gguf`).
    ap.add_argument("--pack", "--blob", dest="pack", type=pathlib.Path,
                    required=True,
                    help="Source blob: flat NXLLMPK1 pack (default), or a GGUF "
                         "file when --gguf is given")
    ap.add_argument("--start-lba", "--lba", dest="start_lba", type=int,
                    default=DEFAULT_START_LBA,
                    help=f"LBA at which to place the blob header (default: {DEFAULT_START_LBA})")
    ap.add_argument("--gguf", action="store_true",
                    help="Treat the source blob as a raw GGUF file: write the "
                         "NXGGUFBLOB magic in the header sector and skip the "
                         "NXLLMPK1 prefix check. The kernel-side GGUF loader "
                         "discovers this blob via the GGUFBlobLocator scan.")
    # Generic override for non-LLM blob kinds (e.g. TTS voice packs), so this
    # single tool serves every `NX...BLOB`-style disk-blob loader instead of
    # each engine growing its own copy of the header-writing logic.
    ap.add_argument("--magic", default=None,
                     help="Exactly-12-byte header magic to write in the blob "
                          "header sector (default: NXLLMPK1BLOB, or "
                          f"{GGUF_BLOB_MAGIC!r} when --gguf is set). Pass "
                          "NXTTSPK1BLOB for a Milestone-1 TTS voice-pack blob "
                          "(read by tts_engine.rs::load_from_disk_blob). When "
                          "set without --gguf, the pack sanity check verifies "
                          "the pack starts with the magic's body prefix (the "
                          "magic with a trailing 'BLOB' stripped) instead of "
                          "the hardcoded NXLLMPK1 check.")
    args = ap.parse_args()

    if not args.image.exists():
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 1
    if not args.pack.exists():
        print(f"error: pack not found: {args.pack}", file=sys.stderr)
        return 1

    pack_bytes = args.pack.stat().st_size
    if pack_bytes == 0:
        print("error: pack is empty", file=sys.stderr)
        return 1

    if args.magic is not None:
        header_magic = args.magic.encode("ascii")
        if len(header_magic) != 12:
            print(f"error: --magic must be exactly 12 bytes (got "
                  f"{len(header_magic)}: {args.magic!r})", file=sys.stderr)
            return 1
        if args.gguf:
            # GGUF files start with the ASCII magic b"GGUF" regardless of the
            # header magic chosen for the disk-blob sector.
            with args.pack.open("rb") as fpack:
                magic = fpack.read(4)
            if magic != b"GGUF":
                print(f"error: --gguf set but blob does not start with GGUF "
                      f"magic (got {magic!r})", file=sys.stderr)
                return 1
        else:
            # Body prefix = the header magic with a trailing "BLOB" stripped
            # (NXLLMPK1BLOB -> NXLLMPK1, NXTTSPK1BLOB -> NXTTSPK1); every
            # pack format in this repo follows that naming convention.
            prefix = header_magic[:-4] if header_magic.endswith(b"BLOB") else header_magic
            with args.pack.open("rb") as fpack:
                head = fpack.read(len(prefix))
            if head != prefix:
                print(f"error: pack does not start with {prefix!r} (got "
                      f"{head!r})", file=sys.stderr)
                return 1
    elif args.gguf:
        # GGUF files start with the ASCII magic b"GGUF" (followed by a u32
        # version). We sanity-check this so a mis-flagged invocation fails
        # loudly rather than silently corrupting the disk image.
        with args.pack.open("rb") as fpack:
            magic = fpack.read(4)
        if magic != b"GGUF":
            print(f"error: --gguf set but blob does not start with GGUF magic "
                  f"(got {magic!r})", file=sys.stderr)
            return 1
        header_magic = GGUF_BLOB_MAGIC
    else:
        # Sanity check: the embedded pack should start with NXLLMPK1.
        with args.pack.open("rb") as fpack:
            magic = fpack.read(8)
        if magic != b"NXLLMPK1":
            print(f"error: pack does not start with NXLLMPK1 (got {magic!r})", file=sys.stderr)
            return 1
        header_magic = BLOB_MAGIC

    sector_count = (pack_bytes + SECTOR_SIZE - 1) // SECTOR_SIZE
    end_lba = args.start_lba + 1 + sector_count
    required_size = end_lba * SECTOR_SIZE

    # Grow the image if needed.
    current_size = args.image.stat().st_size
    if current_size < required_size:
        with args.image.open("r+b") as f:
            f.truncate(required_size)
        print(f"grew image: {current_size} -> {required_size} bytes "
              f"({required_size / (1024 * 1024):.1f} MiB)")

    # Build the 512-byte header sector. The magic at bytes 0..12 selects the
    # blob type (NXLLMPK1BLOB for a pack, NXGGUFBLOB\0\0 for a raw GGUF); the
    # u64 size field at bytes 16..24 has identical semantics in both modes.
    header = bytearray(SECTOR_SIZE)
    header[0:len(header_magic)] = header_magic
    # bytes 12..16: reserved zeros (already)
    header[16:24] = pack_bytes.to_bytes(8, "little")
    # bytes 24..32: reserved zeros (already)

    # Write header, then stream the pack payload.
    header_offset = args.start_lba * SECTOR_SIZE
    payload_offset = (args.start_lba + 1) * SECTOR_SIZE
    with args.image.open("r+b") as fimg:
        fimg.seek(header_offset)
        fimg.write(header)
        fimg.seek(payload_offset)
        with args.pack.open("rb") as fpack:
            chunk = 1 * 1024 * 1024
            while True:
                buf = fpack.read(chunk)
                if not buf:
                    break
                fimg.write(buf)
        # Pad final sector with zeros to a full 512-byte boundary.
        tail = pack_bytes % SECTOR_SIZE
        if tail != 0:
            fimg.write(b"\x00" * (SECTOR_SIZE - tail))

    blob_kind = "gguf" if args.gguf else "pack"
    print(f"appended {blob_kind}: image={args.image} start_lba={args.start_lba} "
          f"pack_bytes={pack_bytes} sectors={sector_count} "
          f"end_lba={end_lba} image_bytes={os.path.getsize(args.image)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
