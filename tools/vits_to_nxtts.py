#!/usr/bin/env python3
"""Convert a Piper VITS voice (.onnx + .onnx.json) to a .nxtts pack.

The kernel never reads ONNX; it sees only the hardened .nxtts format.
Weights are extracted from the ONNX initializer list by name, cast to
float16, 64-byte aligned. Directory keys are FNV-1a hashes of the
original initializer names (collision-checked here at build time).

Pack layout (all little-endian; see src/kernel/tts_pack_header.rs for the
canonical doc comment the kernel-side parser is written against):

    [0..8)   magic b"NXTTSPK1"
    [8..12)  sample_rate   (u32)
    [12..16) phoneme_count (u32)
    [16..20) hidden_dim    (u32)
    [20..24) tensor_count  (u32)
    [24..28) dir_offset    (u32) -- byte offset from file start to directory
    [28..32) data_offset   (u32) -- byte offset from file start to tensor data
                                    (always 64-byte aligned)

    Directory: tensor_count x 40-byte entries starting at dir_offset:
        [0..4)   fnv1a(name)     (u32)
        [4]      rank            (u8, 1..=4)
        [5..8)   pad             (zero)
        [8..24)  dims[4]         (u32 x4, unused dims beyond `rank` are 0)
        [24..32) offset          (u64, relative to data_offset)
        [32..40) byte_len        (u64)

    Tensor data: raw f16 LE bytes, each tensor's *absolute* file offset
    (data_offset + entry.offset) is 64-byte aligned.

Usage:
    python3 tools/vits_to_nxtts.py voice.onnx voice.onnx.json out.nxtts

Dependencies:
    pip install onnx numpy
"""
from __future__ import annotations

import argparse
import json
import pathlib
import struct
import sys

import numpy as np
import onnx
from onnx import numpy_helper

MAGIC = b"NXTTSPK1"
HEADER_BYTES = 32
TENSOR_ENTRY_BYTES = 40
ALIGN = 64
EXPECTED_HIDDEN_DIM = 192

# Candidate names for the encoder phoneme-embedding tensor, used to sanity
# check hidden_dim against the trailing dim of a known weight. In the
# exported Piper VITS ONNX graph (verified against en_US-lessac-medium) the
# phoneme embedding table is the initializer named "sid", consumed by the
# `/enc_p/emb/Gather` node as `Gather(sid, input)` where `input` is the
# phoneme id sequence; its shape is [phoneme_count, hidden_dim]. Other
# naming conventions are included as fallbacks for other Piper exports.
EMBED_TENSOR_CANDIDATES = (
    "sid",
    "enc_p.emb.weight",
    "emb.weight",
    "text_encoder.emb.weight",
)


def fnv1a(name: bytes) -> int:
    h = 0x811C9DC5
    for c in name:
        h = ((h ^ c) * 0x01000193) & 0xFFFFFFFF
    return h


def align_up(n: int, align: int) -> int:
    return (n + align - 1) // align * align


def _find_hidden_dim_tensor(initializers) -> tuple[str, np.ndarray] | None:
    by_name = {init.name: init for init in initializers}
    for candidate in EMBED_TENSOR_CANDIDATES:
        if candidate in by_name:
            arr = numpy_helper.to_array(by_name[candidate])
            return candidate, arr
    # Fall back: any initializer whose name contains "emb" and has rank >= 2.
    for init in initializers:
        if "emb" in init.name.lower():
            arr = numpy_helper.to_array(init)
            if arr.ndim >= 2:
                return init.name, arr
    return None


def verify_hidden_dim(initializers, expected: int) -> None:
    found = _find_hidden_dim_tensor(initializers)
    if found is None:
        sys.exit(
            "error: could not locate a phoneme-embedding tensor to verify "
            f"hidden_dim={expected} (looked for: {EMBED_TENSOR_CANDIDATES}, "
            "or any initializer name containing 'emb')"
        )
    name, arr = found
    actual = arr.shape[-1]
    if actual != expected:
        sys.exit(
            f"error: hidden_dim assertion failed — tensor {name!r} has "
            f"trailing dim {actual}, expected {expected}. This voice is not "
            "a 192-hidden VITS (lessac-medium) model; refusing to convert."
        )
    print(f"hidden_dim {expected} verified via tensor {name!r} (shape {arr.shape})")


def _scalar_or_list(arr: np.ndarray):
    """JSON-friendly value for a skipped initializer: scalar for rank-0,
    list for small arrays (graph-control constants are all tiny)."""
    if arr.ndim == 0:
        return arr.item()
    return arr.tolist()


def collect_tensors(
    model: onnx.ModelProto,
) -> tuple[list[tuple[str, int, np.ndarray]], dict[str, dict]]:
    """Return (tensors, skipped) where `tensors` is (name, fnv1a_hash,
    f16_array) for every *weight* initializer (with a build-time collision
    check on the FNV-1a hash) and `skipped` records every excluded
    initializer as {name: {"reason": ..., "value": ...}} so downstream
    tasks (5-7) can recover the exact hyperparameter values (LayerNorm
    eps, attention scale, clamp bounds, ...) for numerical parity with
    the ONNX reference.

    ONNX exports of PyTorch control flow (e.g. `Slice`/`Split`/`Gather`
    bounds) show up as extra int32/int64 initializers alongside the real
    float weights (e.g. `Constant_81_output_0 == 9223372036854775807`, the
    int64 "unbounded slice" sentinel). Casting those to f16 silently
    overflows to `inf`/garbage and pollutes the tensor directory with
    entries that are not model weights, so only float32/float64
    initializers are treated as tensors here.
    """
    tensors: list[tuple[str, int, np.ndarray]] = []
    seen: dict[int, str] = {}
    skipped: dict[str, dict] = {}
    for init in model.graph.initializer:
        if init.data_type not in (onnx.TensorProto.FLOAT, onnx.TensorProto.DOUBLE):
            arr = numpy_helper.to_array(init)
            skipped[init.name] = {
                "reason": f"non-float dtype ({arr.dtype}): graph-control constant, not a weight",
                "value": _scalar_or_list(arr),
            }
            continue
        arr = numpy_helper.to_array(init)
        if arr.ndim == 0:
            # Rank-0 float initializers observed in this graph are traced
            # PyTorch hyperparameters (LayerNorm eps, sqrt(d_k) attention
            # scale, dp-flow clamp bounds, mask fill value, ...), not
            # learned weights -- e.g. `/enc_p/encoder/norm_layers_1.0/
            # Constant_1_output_0 == 9.999999747378752e-06` (LayerNorm eps).
            # No real weight in this architecture is rank 0.
            skipped[init.name] = {
                "reason": "rank-0 float scalar: traced hyperparameter, not a weight",
                "value": arr.item(),
            }
            continue
        arr = arr.astype(np.float16)
        h = fnv1a(init.name.encode())
        if h in seen:
            sys.exit(f"error: FNV-1a collision: {init.name!r} vs {seen[h]!r} (hash {h:#010x})")
        seen[h] = init.name
        tensors.append((init.name, h, arr))
    if skipped:
        print(
            f"skipped {len(skipped)} non-weight initializer(s) "
            "(graph-control constants / scalar hyperparameters; recorded in manifest)"
        )
    return tensors, skipped


def build_pack(
    sample_rate: int,
    phoneme_count: int,
    hidden_dim: int,
    tensors: list[tuple[str, int, np.ndarray]],
) -> tuple[bytes, dict]:
    tensor_count = len(tensors)
    dir_offset = HEADER_BYTES
    dir_bytes_len = tensor_count * TENSOR_ENTRY_BYTES
    data_offset = align_up(dir_offset + dir_bytes_len, ALIGN)

    dir_entries = bytearray()
    data_blob = bytearray()
    manifest: dict[str, dict] = {}
    rel_offset = 0

    for name, h, arr in tensors:
        rank = arr.ndim
        if rank == 0:
            # Unreachable-but-defensive: collect_tensors filters ndim==0
            # (scalars are recorded in the manifest's "skipped" section).
            # Kept so build_pack stays safe if called with unfiltered input.
            arr = arr.reshape(1)
            rank = 1
        if rank > 4:
            sys.exit(f"error: tensor {name!r} has rank {rank} > 4 (dims {arr.shape})")

        dims = list(arr.shape) + [0] * (4 - rank)
        raw = np.ascontiguousarray(arr, dtype="<f2").tobytes()
        byte_len = len(raw)

        # Pad the data blob so this tensor's *absolute* file offset
        # (data_offset + rel_offset) is 64-byte aligned.
        pad_needed = (-((data_offset + rel_offset))) % ALIGN
        if pad_needed:
            data_blob.extend(b"\x00" * pad_needed)
            rel_offset += pad_needed

        entry = bytearray(TENSOR_ENTRY_BYTES)
        entry[0:4] = struct.pack("<I", h)
        entry[4] = rank
        # entry[5:8] left zero (pad)
        for i, d in enumerate(dims):
            entry[8 + i * 4 : 12 + i * 4] = struct.pack("<I", d)
        entry[24:32] = struct.pack("<Q", rel_offset)
        entry[32:40] = struct.pack("<Q", byte_len)
        dir_entries.extend(entry)

        data_blob.extend(raw)
        manifest[name] = {
            "hash": h,
            "dims": dims[:rank],
            "rank": rank,
            "offset": rel_offset,
            "byte_len": byte_len,
        }
        rel_offset += byte_len

    header = bytearray(HEADER_BYTES)
    header[0:8] = MAGIC
    header[8:12] = struct.pack("<I", sample_rate)
    header[12:16] = struct.pack("<I", phoneme_count)
    header[16:20] = struct.pack("<I", hidden_dim)
    header[20:24] = struct.pack("<I", tensor_count)
    header[24:28] = struct.pack("<I", dir_offset)
    header[28:32] = struct.pack("<I", data_offset)

    pad_before_data = data_offset - (dir_offset + dir_bytes_len)
    pack_bytes = bytes(header) + bytes(dir_entries) + (b"\x00" * pad_before_data) + bytes(data_blob)

    assert len(pack_bytes) == data_offset + len(data_blob)
    return pack_bytes, manifest


def convert(onnx_path: pathlib.Path, json_path: pathlib.Path, out_path: pathlib.Path) -> tuple[int, int]:
    cfg = json.loads(json_path.read_text(encoding="utf-8"))
    sample_rate = int(cfg["audio"]["sample_rate"])
    phoneme_count = int(cfg["num_symbols"])

    model = onnx.load(str(onnx_path))
    verify_hidden_dim(model.graph.initializer, EXPECTED_HIDDEN_DIM)
    hidden_dim = EXPECTED_HIDDEN_DIM

    tensors, skipped = collect_tensors(model)
    if not tensors:
        sys.exit("error: ONNX model has no initializers to convert")

    pack_bytes, manifest = build_pack(sample_rate, phoneme_count, hidden_dim, tensors)

    out_path.write_bytes(pack_bytes)
    manifest_path = out_path.with_suffix(out_path.suffix + ".manifest.json")
    manifest_path.write_text(
        json.dumps(
            {
                "source_onnx": str(onnx_path),
                "source_json": str(json_path),
                "sample_rate": sample_rate,
                "phoneme_count": phoneme_count,
                "hidden_dim": hidden_dim,
                "tensor_count": len(tensors),
                "tensors": manifest,
                "skipped": skipped,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    print(f"wrote {out_path} ({len(pack_bytes)} bytes, {len(tensors)} tensors)")
    print(f"wrote manifest {manifest_path}")
    return len(pack_bytes), len(tensors)


def main() -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("onnx_path", type=pathlib.Path, help="Input Piper VITS .onnx file")
    ap.add_argument("json_path", type=pathlib.Path, help="Input Piper .onnx.json config")
    ap.add_argument("out_path", type=pathlib.Path, help="Output .nxtts pack path")
    args = ap.parse_args()

    if not args.onnx_path.exists():
        print(f"error: ONNX not found: {args.onnx_path}", file=sys.stderr)
        return 1
    if not args.json_path.exists():
        print(f"error: config json not found: {args.json_path}", file=sys.stderr)
        return 1

    convert(args.onnx_path, args.json_path, args.out_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
