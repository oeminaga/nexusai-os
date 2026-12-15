#!/usr/bin/env python3
"""pack_ternary_moe.py — Qwen MoE expert FFN → 1.58-bit ternary raw-LBA image.

Converts HuggingFace Qwen2.5-/Qwen3.x-MoE routed expert weights
(gate_proj / up_proj / down_proj) into the 4096-byte-page raw image that the
bare-metal hybrid-MoE engine on the RK3588 streams straight off NVMe into the
Upper-4 GiB Expert Page Pool. No filesystem: the on-device A55 NVMe polling
core translates [Layer_ID][Expert_ID][Proj] through the extent table in
page 0+ into (Starting_LBA, Num_Blocks) and issues raw READ commands.

Quantisation (BitNet-b1.58 / "1.58-bit" scheme):
    gamma_g = mean(|w_g|)          per (row, K-group), stored as FP16
    t       = clamp(round(w / gamma_g), -1, +1)

2-bit packing (little-endian bit order inside each byte):
    0b00 = 0   0b01 = +1   0b11 = -1   (0b10 is reserved; decoder maps it to 0)
    4 weights per byte, code j of byte at bits [2j+1 : 2j].

Per-expert payload layout (all page-aligned):
    offset 0   : ExpertHeader (64 bytes, see EXPERT_HEADER_STRUCT)
    offset 64  : scales  fp16[n][groups_per_row]   row-major
    (pad 16)   : codes   u8[n][k // 4]             row-major
    (pad page) : next expert / EOF

The canonical decode order (weight i of row n sits in byte i//4, code slot
i%4) matches the NEON TBL kernel in cpu/ternary_gemv_a76.c; the kernel's
vzip1q_s16 pair re-linearises the decode stream, so NO pre-swizzle is needed
on this side.

Optional --hadamard applies the orthonormal Walsh-Hadamard rotation along K
BEFORE quantisation (requires K to be a power of two, or pads K to the next
power of two — padded inputs must be zeroed at runtime, which the Gated
DeltaNet / attention output projection already guarantees via its zero-init
staging tile). Runtime must apply the same rotation to activations; the flag
is recorded in the image header so the on-device loader can reject a
mismatched pipeline.

Usage:
    python3 pack_ternary_moe.py --hf /path/to/qwen-moe --out moe_ternary.img \
        --layers 24 28 --experts 64 --projs gate_proj up_proj down_proj
    python3 pack_ternary_moe.py --synthetic 2 4 1536 896 --out test.img --verify

Host-side verification only needs numpy; --hf additionally needs safetensors.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import struct
import sys
import zlib

import numpy as np

# ---------------------------------------------------------------------------
# Image format constants — keep in sync with hybrid_moe/include/hmoe_image.h
# and hybrid_moe/npu/npu_cpu_scheduler.c.
# ---------------------------------------------------------------------------

IMAGE_MAGIC = b"NXMTERN1"
EXPERT_MAGIC = b"NXEX"
IMAGE_VERSION = 1

PAGE_SIZE = 4096          # NPU IOMMU page granularity + NVMe-friendly chunk
LBA_SIZE = 512            # logical block the A55 NVMe core programs in PRPs

# ImageHeader (page 0, little-endian):
#   8s magic | I version | I page | I lba | I num_layers | I num_experts
#   I num_projs | I group_size | I flags | 3xI pad | Q extent_entries | Q pad
IMAGE_HEADER_STRUCT = "<8s11I2Q"
IMAGE_HEADER_SIZE = struct.calcsize(IMAGE_HEADER_STRUCT)  # 68

FLAG_HADAMARD = 1 << 0

# ExtentEntry: Q starting_lba | I num_blocks | I flags
EXTENT_STRUCT = "<QII"
EXTENT_SIZE = struct.calcsize(EXTENT_STRUCT)  # 16

# ExpertHeader (64 bytes):
#   4s magic | I k | I n | I group_size | I groups_per_row | I packed_row_bytes
#   I scale_bytes | I code_bytes | I payload_pages | I flags | I crc32 | I k_padded | I pad
EXPERT_HEADER_STRUCT = "<4s12I"
EXPERT_HEADER_SIZE = struct.calcsize(EXPERT_HEADER_STRUCT)
assert EXPERT_HEADER_SIZE == 52
EXPERT_HEADER_PADDED = 64

PROJ_ORDER = ("gate_proj", "up_proj", "down_proj")

# 2-bit code map: value -> code
_CODE = {-1: 0b11, 0: 0b00, +1: 0b01}


# ---------------------------------------------------------------------------
# Quantisation + packing (golden reference for the NEON kernel)
# ---------------------------------------------------------------------------

def hadamard_matrix(n: int) -> np.ndarray:
    """Orthonormal Walsh-Hadamard matrix, n must be a power of two."""
    if n & (n - 1):
        raise ValueError(f"Hadamard size {n} is not a power of two")
    h = np.array([[1.0]], dtype=np.float64)
    while h.shape[0] < n:
        h = np.block([[h, h], [h, -h]])
    return h / math.sqrt(n)


def quantize_tensor_ternary(
    w: np.ndarray, group_size: int
) -> tuple[np.ndarray, np.ndarray]:
    """w: (n, k) float32 → (codes u4 as int8 in {-1,0,1} (n,k), scales f16 (n, k/g)).

    gamma = mean(|w|) per (row, group); t = clamp(round(w/gamma), -1, 1).
    A zero-energy group quantises to all-zeros with gamma 0 (decoder short-
    circuits on gamma == 0, so no divide-by-zero anywhere downstream).
    """
    n, k = w.shape
    if k % group_size:
        raise ValueError(f"k={k} not divisible by group_size={group_size}")
    g = w.reshape(n, k // group_size, group_size).astype(np.float64)
    gamma = np.mean(np.abs(g), axis=-1)  # (n, k/g)
    safe = np.where(gamma > 0.0, gamma, 1.0)
    t = np.clip(np.rint(g / safe[..., None]), -1.0, 1.0)
    t = np.where(gamma[..., None] > 0.0, t, 0.0)
    return t.astype(np.int8).reshape(n, k), gamma.astype(np.float16)


def pack_codes_2bit(t: np.ndarray) -> np.ndarray:
    """(n, k) int8 in {-1,0,1} → (n, k//4) uint8. Code j at bits [2j+1:2j]:
    -1 → 0b11, 0 → 0b00, +1 → 0b01. Canonical order, no swizzle (the NEON
    kernel re-linearises in-register)."""
    n, k = t.shape
    if k % 4:
        raise ValueError(f"k={k} not divisible by 4")
    flat = t.reshape(-1)
    codes = np.empty(flat.shape, dtype=np.uint8)
    codes[flat == 0] = 0b00
    codes[flat == 1] = 0b01
    codes[flat == -1] = 0b11
    if not np.isin(flat, (-1, 0, 1)).all():
        raise ValueError("tensor contains values outside {-1,0,+1}")
    c = codes.reshape(n, k // 4, 4).astype(np.uint32)
    packed = (
        c[..., 0]
        | (c[..., 1] << 2)
        | (c[..., 2] << 4)
        | (c[..., 3] << 6)
    ).astype(np.uint8)
    return packed


def unpack_codes_2bit(packed: np.ndarray, k: int) -> np.ndarray:
    """Inverse of pack_codes_2bit — used by --verify and as the decode
    reference for cpu/ternary_gemv_a76.c."""
    n = packed.shape[0]
    p = packed.reshape(n, k // 4, 1)
    shifts = np.array([0, 2, 4, 6], dtype=np.uint8)
    codes = ((p >> shifts) & 0b11).reshape(n, k)
    out = np.zeros_like(codes, dtype=np.int8)
    out[codes == 0b01] = 1
    out[codes == 0b11] = -1
    return out


# ---------------------------------------------------------------------------
# Expert source: HuggingFace safetensors or synthetic
# ---------------------------------------------------------------------------

def load_hf_experts(
    model_dir: str,
    layers: list[int],
    num_experts: int,
    projs: list[str],
) -> dict[tuple[int, int, int], np.ndarray]:
    """Returns {(layer, expert, proj_idx): (n, k) float32 tensor}.

    Qwen2/Qwen3 MoE naming: model.layers.{l}.mlp.experts.{e}.{proj}.weight
    (safetensors stores the projection as (out_features, in_features) = (n, k),
    which is exactly the GEMV row-major layout the A76 kernel wants).
    """
    from safetensors import safe_open  # deferred: only needed for --hf

    wanted = {
        f"model.layers.{l}.mlp.experts.{e}.{p}.weight": (l, e, pi)
        for l in layers
        for e in range(num_experts)
        for pi, p in enumerate(projs)
    }
    out: dict[tuple[int, int, int], np.ndarray] = {}
    shards = sorted(
        f for f in os.listdir(model_dir) if f.endswith(".safetensors")
    )
    if not shards:
        raise FileNotFoundError(f"no .safetensors under {model_dir}")
    remaining = dict(wanted)
    for shard in shards:
        with safe_open(os.path.join(model_dir, shard), framework="numpy") as f:
            for name in list(remaining):
                if name in f.keys():
                    out[remaining.pop(name)] = f.get_tensor(name).astype(np.float32)
        if not remaining:
            break
    if remaining:
        sample = sorted(remaining)[:4]
        raise KeyError(f"{len(remaining)} expert tensors missing, e.g. {sample}")
    return out


def synthetic_experts(
    layers: list[int], num_experts: int, projs: list[str], k: int, n: int,
    seed: int = 1,
) -> dict[tuple[int, int, int], np.ndarray]:
    rng = np.random.default_rng(seed)
    return {
        (l, e, pi): rng.standard_normal((n, k), dtype=np.float32) * 0.02
        for l in layers
        for e in range(num_experts)
        for pi in range(len(projs))
    }


# ---------------------------------------------------------------------------
# Image assembly
# ---------------------------------------------------------------------------

def align_up(x: int, a: int) -> int:
    return (x + a - 1) & ~(a - 1)


def build_image(
    experts: dict[tuple[int, int, int], np.ndarray],
    layers: list[int],
    num_experts: int,
    projs: list[str],
    group_size: int,
    hadamard: bool,
) -> tuple[bytes, dict]:
    num_layers = len(layers)
    num_projs = len(projs)
    total_entries = num_layers * num_experts * num_projs

    extent_table_bytes = total_entries * EXTENT_SIZE
    front_pages = align_up(IMAGE_HEADER_SIZE + extent_table_bytes, PAGE_SIZE) // PAGE_SIZE

    payloads: list[tuple[tuple[int, int, int], bytes, dict]] = []
    had_cache: dict[int, np.ndarray] = {}

    for key in sorted(experts):
        l, e, pi = key
        w = experts[key]
        n, k = w.shape
        k_padded = k
        if hadamard:
            k_pow2 = 1 << (k - 1).bit_length()
            if k_pow2 != k:
                pad = np.zeros((n, k_pow2 - k), dtype=np.float32)
                w = np.concatenate([w, pad], axis=1)
                k_padded = k_pow2
            if k_pow2 not in had_cache:
                had_cache[k_pow2] = hadamard_matrix(k_pow2)
            w = (w.astype(np.float64) @ had_cache[k_pow2].T).astype(np.float32)
        if k_padded % group_size:
            raise ValueError(
                f"expert {key}: k={k_padded} not divisible by group {group_size}"
            )

        t, scales = quantize_tensor_ternary(w, group_size)
        codes = pack_codes_2bit(t)
        groups_per_row = k_padded // group_size
        scale_bytes = n * groups_per_row * 2
        code_bytes = n * (k_padded // 4)

        body = scales.tobytes()
        body += b"\x00" * (align_up(len(body), 16) - len(body))
        body += codes.tobytes()
        crc = zlib.crc32(body) & 0xFFFFFFFF

        header = struct.pack(
            EXPERT_HEADER_STRUCT,
            EXPERT_MAGIC,
            k_padded,
            n,
            group_size,
            groups_per_row,
            k_padded // 4,
            scale_bytes,
            code_bytes,
            0,  # payload_pages, patched below
            0,  # flags
            crc,
            k,  # original (unpadded) K
            0,
        )
        header += b"\x00" * (EXPERT_HEADER_PADDED - len(header))
        payload = header + body
        payload_pages = align_up(len(payload), PAGE_SIZE) // PAGE_SIZE
        # patch payload_pages (int field index 7: byte offset 4 + 7*4 = 32)
        header = header[:32] + struct.pack("<I", payload_pages) + header[36:]
        payload = header + body
        payload += b"\x00" * (payload_pages * PAGE_SIZE - len(payload))
        payloads.append((key, payload, {"k": k_padded, "n": n, "crc": crc}))

    # Extent table: entry index = ((layer_slot * num_experts) + expert) * num_projs + proj
    extents = []
    offset = front_pages * PAGE_SIZE
    payload_blobs = []
    for key, payload, meta in payloads:
        l, e, pi = key
        idx = (layers.index(l) * num_experts + e) * num_projs + pi
        while len(extents) <= idx:
            extents.append(None)
        lba = offset // LBA_SIZE
        blocks = len(payload) // LBA_SIZE
        extents[idx] = (lba, blocks)
        payload_blobs.append(payload)
        offset += len(payload)

    if any(x is None for x in extents):
        missing = [i for i, x in enumerate(extents) if x is None]
        raise RuntimeError(f"extent table has holes at indices {missing[:8]}...")

    flags = FLAG_HADAMARD if hadamard else 0
    header = struct.pack(
        IMAGE_HEADER_STRUCT,
        IMAGE_MAGIC,
        IMAGE_VERSION,
        PAGE_SIZE,
        LBA_SIZE,
        num_layers,
        num_experts,
        num_projs,
        group_size,
        flags,
        0,
        0,
        0,
        total_entries,
        0,
    )
    front = header + b"".join(struct.pack(EXTENT_STRUCT, lba, blk, 0) for lba, blk in extents)
    front += b"\x00" * (front_pages * PAGE_SIZE - len(front))

    image = front + b"".join(payload_blobs)
    manifest = {
        "layers": layers,
        "num_experts": num_experts,
        "projs": projs,
        "group_size": group_size,
        "hadamard": hadamard,
        "extent_entries": total_entries,
        "image_bytes": len(image),
        "image_lbas": len(image) // LBA_SIZE,
        "experts": {
            f"{l}/{e}/{projs[pi]}": meta for (l, e, pi), _, meta in payloads
        },
    }
    return image, manifest


# ---------------------------------------------------------------------------
# Verification: decode the written image and check bit-exact round-trip
# ---------------------------------------------------------------------------

def verify_image(
    image: bytes,
    experts: dict[tuple[int, int, int], np.ndarray],
    layers: list[int],
    num_experts: int,
    projs: list[str],
    group_size: int,
    hadamard: bool,
) -> None:
    (
        magic, _ver, page, _lba, nl, ne, npj, gs, flags,
        _p0, _p1, _p2, entries, _q1,
    ) = struct.unpack_from(IMAGE_HEADER_STRUCT, image, 0)
    assert magic == IMAGE_MAGIC, "bad image magic"
    assert nl == len(layers) and ne == num_experts and npj == len(projs)
    assert bool(flags & FLAG_HADAMARD) == hadamard and gs == group_size
    front_bytes = align_up(IMAGE_HEADER_SIZE + entries * EXTENT_SIZE, page)

    had_cache: dict[int, np.ndarray] = {}
    checked = 0
    for (l, e, pi), w0 in sorted(experts.items()):
        idx = (layers.index(l) * num_experts + e) * len(projs) + pi
        lba, blocks, _f = struct.unpack_from(EXTENT_STRUCT, image, IMAGE_HEADER_SIZE + idx * EXTENT_SIZE)
        off = lba * LBA_SIZE
        assert off >= front_bytes, "payload overlaps front matter"
        (
            emagic, k, n, egs, gpr, prb, scale_b, code_b, pages, _ef, crc, k_orig, _pad,
        ) = struct.unpack_from(EXPERT_HEADER_STRUCT, image, off)
        assert emagic == EXPERT_MAGIC, f"bad expert magic at {l}/{e}/{pi}"
        assert egs == group_size and gpr == k // egs and prb == k // 4

        body_off = off + EXPERT_HEADER_PADDED
        scales = np.frombuffer(
            image, dtype=np.float16, count=n * gpr, offset=body_off
        ).reshape(n, gpr)
        codes_off = body_off + align_up(scale_b, 16)
        packed = np.frombuffer(image, dtype=np.uint8, count=code_b, offset=codes_off).reshape(n, k // 4)
        assert zlib.crc32(image[body_off : codes_off + code_b]) & 0xFFFFFFFF == crc

        t = unpack_codes_2bit(packed, k)
        deq = (t.reshape(n, gpr, k // gpr).astype(np.float64) * scales.astype(np.float64)[..., None]).reshape(n, k)

        # Re-derive the expected quantisation from the source tensor.
        w = w0
        if hadamard:
            k2 = 1 << (w.shape[1] - 1).bit_length()
            if k2 != w.shape[1]:
                w = np.concatenate([w, np.zeros((w.shape[0], k2 - w.shape[1]), np.float32)], 1)
            if k2 not in had_cache:
                had_cache[k2] = hadamard_matrix(k2)
            w = (w.astype(np.float64) @ had_cache[k2].T).astype(np.float32)
        assert w.shape[1] == k
        t_ref, s_ref = quantize_tensor_ternary(w, group_size)
        assert np.array_equal(t, t_ref), f"code mismatch {l}/{e}/{pi}"
        assert np.array_equal(scales, s_ref), f"scale mismatch {l}/{e}/{pi}"

        # Fidelity report: SNR of ternary dequant vs rotated source.
        err = deq - w.reshape(n, k).astype(np.float64)
        sig = float(np.sum(w**2))
        snr = 10.0 * math.log10(sig / float(np.sum(err**2))) if np.sum(err**2) > 0 else 99.0
        print(
            f"  ok L{l} E{e} {projs[pi]:<10} k={k:<6} n={n:<6} "
            f"pages={pages:<5} snr={snr:5.1f} dB"
        )
        checked += 1
    print(f"verify: {checked}/{entries} expert tensors bit-exact")


# ---------------------------------------------------------------------------

def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--hf", metavar="DIR", help="HuggingFace model directory (safetensors)")
    src.add_argument(
        "--synthetic",
        nargs=4,
        type=int,
        metavar=("LAYERS", "EXPERTS", "K", "N"),
        help="generate random experts (self-test)",
    )
    ap.add_argument("--out", required=True, help="output raw image path")
    ap.add_argument("--layers", nargs=2, type=int, metavar=("FIRST", "LAST"), help="inclusive layer range (default: all MoE layers 0..N)")
    ap.add_argument("--experts", type=int, default=None, help="routed experts per layer")
    ap.add_argument("--projs", nargs="+", default=list(PROJ_ORDER), choices=PROJ_ORDER)
    ap.add_argument("--group-size", type=int, default=64, help="K-group per FP16 scale (must be a multiple of 4; 64 recommended: one NEON decode iteration = 64 weights)")
    ap.add_argument("--hadamard", action="store_true", help="pre-rotate weights with orthonormal WHT along K")
    ap.add_argument("--verify", action="store_true", help="decode image and check bit-exact round-trip")
    ap.add_argument("--manifest", help="optional JSON manifest output path")
    args = ap.parse_args()

    if args.group_size % 4:
        ap.error("--group-size must be a multiple of 4")

    if args.synthetic:
        nl, ne, k, n = args.synthetic
        layers = list(range(nl))
        experts = synthetic_experts(layers, ne, args.projs, k, n)
    else:
        cfg_path = os.path.join(args.hf, "config.json")
        with open(cfg_path) as f:
            cfg = json.load(f)
        ne = args.experts or cfg.get("num_experts") or cfg.get("n_routed_experts")
        if ne is None:
            ap.error("cannot determine routed expert count; pass --experts")
        if args.layers:
            layers = list(range(args.layers[0], args.layers[1] + 1))
        else:
            layers = list(range(cfg["num_hidden_layers"]))
        print(f"loading {len(layers)} layers x {ne} experts x {len(args.projs)} projs from {args.hf}")
        experts = load_hf_experts(args.hf, layers, ne, args.projs)

    print(f"quantising {len(experts)} expert tensors (group={args.group_size}, hadamard={args.hadamard})")
    image, manifest = build_image(
        experts, layers, ne, args.projs, args.group_size, args.hadamard
    )

    with open(args.out, "wb") as f:
        f.write(image)
    print(
        f"wrote {args.out}: {manifest['image_bytes']} bytes "
        f"({manifest['image_lbas']} LBAs, {manifest['extent_entries']} extents)"
    )
    if args.manifest:
        with open(args.manifest, "w") as f:
            json.dump(manifest, f, indent=1)
        print(f"wrote {args.manifest}")

    if args.verify:
        verify_image(image, experts, layers, ne, args.projs, args.group_size, args.hadamard)
    return 0


if __name__ == "__main__":
    sys.exit(main())
