#!/usr/bin/env python3
"""Reserve the raw KV-snapshot region in a board SD image (2026-10-29).

The kernel (src/kernel/kv_raw_region.rs) persists system-prompt KV vectors in
a 384 MiB raw region that ends exactly at the EFS2 base (LBA 8388608), but only
when the region's first sector carries the reservation marker this tool writes.
Before writing it, the tool proves the image has NOTHING non-zero inside the
region (a model pack appended there would be destroyed by the first snapshot
write) and refuses otherwise.

    reserve_kv_region.py --image IMG [--base-lba 7602176] [--seed kv-region.bin]

--seed splices a region exported from a warmed card (tools/kv_region_export.py)
into the image, so the system-prompt KV vectors generated ON a device ship in
every later image and no first-boot prefill is needed.  The kernel re-validates
every restored snapshot against the model-card hash, manifest path, backend tag
and token SHA-256, so a stale seed (different model / prompt / backend) is a
clean miss that re-warms, never a wrong answer.
"""
import argparse
import hashlib
import json
import os
import struct
import sys

SECTOR = 512
REGION_SECTORS = 786_432  # keep in sync with kv_raw_region::REGION_SECTORS
FS_SD_BASE_LBA = 8_388_608  # keep in sync with fs::FS_SD_BASE_LBA
VERSION = 1


# Every cached prefix is built from the agentic seed data under .agents/nexusai:
# the synthesis prompts (gui/plain), the planner prompts + the tools / skills /
# router registry (plan prefix, and the gate's capability-meta block).  Any
# change to that tree can change a prefix's tokens, so the whole tree is the
# freshness key.
SEED_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".agents", "nexusai")


def prompt_digest() -> str:
    h = hashlib.sha256()
    for root, dirs, files in os.walk(SEED_DIR):
        dirs.sort()
        for name in sorted(files):
            full = os.path.join(root, name)
            rel = os.path.relpath(full, SEED_DIR).replace(os.sep, "/")
            with open(full, "rb") as fh:
                h.update(rel.encode() + b"\0" + fh.read() + b"\0")
    return h.hexdigest()


def meta_path(seed: str) -> str:
    return seed + ".meta.json"


def stamp_seed(seed: str, lba) -> None:
    """Record which prompt text (and pack LBA) a seed was generated from."""
    with open(meta_path(seed), "w") as fh:
        json.dump({"prompt_sha256": prompt_digest(), "pack_lba": lba}, fh)


def check_seed_fresh(seed: str) -> bool:
    """False when the seed was stamped from DIFFERENT prompt text: shipping it
    would make the board reject it and fall back to a minutes-long cold warm."""
    mp = meta_path(seed)
    if not os.path.exists(mp):
        print(f"reserve_kv_region: WARNING no {mp}: cannot prove the seed matches the current prompt", file=sys.stderr)
        return True
    with open(mp) as fh:
        meta = json.load(fh)
    return meta.get("prompt_sha256") == prompt_digest()


def reservation_sector() -> bytes:
    return (b"NXKVRSV1" + struct.pack("<IQ", VERSION, REGION_SECTORS)).ljust(SECTOR, b"\0")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--image")
    # EFS2 base LBA the region must end at.  Default matches
    # fs::FS_SD_BASE_LBA (4 GiB); images built with NEXUSAI_FS_SD_BASE_LBA
    # (e.g. the MoE layout, FS at 8.5 GiB) pass it explicitly so the kernel
    # and this tool agree (the region lives directly below the FS volume).
    ap.add_argument("--fs-base-lba", type=int, default=FS_SD_BASE_LBA)
    ap.add_argument("--base-lba", type=int, default=None)
    ap.add_argument("--seed", help="region dump from kv_region_export.py to splice in")
    ap.add_argument("--stamp-seed", metavar="FILE", help="write FILE.meta.json (current prompt digest) and exit")
    ap.add_argument("--pack-lba", type=int, help="with --stamp-seed: the pack LBA the seed is pinned to")
    ap.add_argument(
        "--check-seed",
        metavar="FILE",
        help="exit 0 if FILE matches the current agentic seed data, 3 if stale, 4 if missing (used by scripts/flash.sh)",
    )
    args = ap.parse_args()
    fs_base = args.fs_base_lba
    base_lba = args.base_lba if args.base_lba is not None else fs_base - REGION_SECTORS
    if args.check_seed:
        if not os.path.exists(args.check_seed):
            print(f"reserve_kv_region: no seed at {args.check_seed}")
            return 4
        if not os.path.exists(meta_path(args.check_seed)):
            # Unstamped: freshness cannot be proven, treat as stale so the
            # flasher regenerates rather than ship an unknown seed.
            print(f"reserve_kv_region: {args.check_seed} has no {meta_path(args.check_seed)}; freshness unknown")
            return 3
        if not check_seed_fresh(args.check_seed):
            print(f"reserve_kv_region: {args.check_seed} is STALE (agentic seed data changed since it was generated)")
            return 3
        print(f"reserve_kv_region: {args.check_seed} is fresh")
        return 0
    if args.stamp_seed:
        stamp_seed(args.stamp_seed, args.pack_lba)
        print(f"reserve_kv_region: stamped {meta_path(args.stamp_seed)}")
        return 0
    if not args.image:
        ap.error("--image is required")
    if args.seed and not check_seed_fresh(args.seed) and os.environ.get("KV_SEED_ALLOW_STALE") != "1":
        print(
            f"reserve_kv_region: ERROR seed {args.seed} was generated from DIFFERENT agentic seed data (prompts / tools / skills); "
            "the board would reject it and cold-prefill for ~26 min. Re-run `make gen-kv-seed-mac` "
            "(or KV_SEED_ALLOW_STALE=1 to ship it anyway).",
            file=sys.stderr,
        )
        return 1
    if base_lba + REGION_SECTORS != fs_base:
        print(f"reserve_kv_region: base LBA {base_lba} + region must end at the EFS2 base {fs_base}", file=sys.stderr)
        return 1
    start = base_lba * SECTOR
    length = REGION_SECTORS * SECTOR
    size = os.path.getsize(args.image)
    marker = reservation_sector()
    with open(args.image, "r+b") as fh:
        if size > start:
            fh.seek(start)
            remaining = min(length, size - start)
            first = True
            while remaining > 0:
                chunk = fh.read(min(remaining, 1 << 20))
                if not chunk:
                    break
                if first:
                    # An already-reserved image is fine (idempotent re-run).
                    if chunk[:SECTOR] == marker:
                        chunk = b"\0" * SECTOR + chunk[SECTOR:]
                    first = False
                if chunk.strip(b"\0"):
                    print(
                        f"reserve_kv_region: ERROR image has data inside the KV region (LBA {base_lba}..{fs_base}); "
                        "a model pack or blob overlaps it - move it or lower the pack LBAs",
                        file=sys.stderr,
                    )
                    return 1
                remaining -= len(chunk)
        fh.seek(start)
        if args.seed:
            with open(args.seed, "rb") as sh:
                seed = sh.read()
            if len(seed) != length or seed[:SECTOR] != marker:
                print(
                    f"reserve_kv_region: ERROR seed {args.seed} is not a {length}-byte region dump with the reservation marker",
                    file=sys.stderr,
                )
                return 1
            fh.write(seed)
            print(f"reserve_kv_region: spliced seed {args.seed}")
        else:
            fh.write(marker)
    print(f"reserve_kv_region: reserved LBA {base_lba} (+{REGION_SECTORS} sectors) in {args.image}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
