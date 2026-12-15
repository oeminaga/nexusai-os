#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0
"""
Trigger RKNPU2 Q4 matvec submissions for every geometry our on-device
LLMs use, so that a side-car capture helper (rknpu_capture_regcmd.sh)
can snapshot the regcmd instruction stream the kernel receives and
write it out as a `.rknnblob` file.

  Reads:  tools/rknpu_geometries.json
  Calls:  librknnrt.so via ctypes (rknn_matmul_create / set / run / destroy)
  Writes: assets/rknpu_matvec/<rows>x<cols>x<row_bytes>_m<mode>.rknnblob
          (written by the capture helper, not by this script directly)

  This tool does NOT touch ONNX, does NOT produce `.rknn` files, does
  NOT try to parse Rockchip's closed container format.  All it does is
  walk down to `rknn_matmul_api`'s `rknn_matmul_run` for each
  geometry — that's the one call where librknnrt.so emits a regcmd
  buffer and hands it to the kernel via DRM_IOCTL_RKNPU_SUBMIT.  Our
  capture helper kprobes that ioctl and dumps the buffer.

  Why we replaced the old ONNX-build path: the previous tool built an
  ONNX MatMul graph, called rknn.build(), exported a `.rknn` file, and
  tried to parse a regcmd section out of the resulting container.
  That container format is undocumented and the matmul fast-path in
  librknnrt is reached via `rknn_matmul_api`, NOT via the full graph
  compiler.  Going through the matmul API is both simpler and gets us
  the actually-correct regcmd for INT4-MM-INT4 dispatch.

  Honest status (2026-05-17): rewritten to use rknn_matmul_api;
  validated for argv/ctypes correctness on Apple Silicon dev host.
  Real run requires:
    - Linux aarch64 on RK3588 / RK3588S (Orange Pi 5, Radxa Rock 5, etc.)
    - librknnrt.so present (apt install rockchip-rknpu2 or similar)
    - tools/rknpu_capture_regcmd.sh running in another terminal as root

  Reference:
    - rknpu2/runtime/Linux/librknn_api/include/rknn_matmul_api.h
      (airockchip/rknn-toolkit2)
    - tools/rknpu_capture_regcmd.sh for the capture side
    - docs/architecture/rknpu-llm-offload.md for the bring-up plan
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import sys
import time
from ctypes import (
    POINTER,
    Structure,
    c_char,
    c_float,
    c_int16,
    c_int32,
    c_int8,
    c_uint32,
    c_uint64,
    c_void_p,
)
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
GEOMETRY_FILE = REPO_ROOT / "tools" / "rknpu_geometries.json"
OUTPUT_DIR = REPO_ROOT / "assets" / "rknpu_matvec"

# Capture coordination — capture helper polls this file between matvec
# runs.  Each line: "<basename-of-blob>\n".  See rknpu_capture_regcmd.sh.
MARKER_FILE = Path(os.environ.get("RKNPU_CAPTURE_MARKER", "/tmp/rknpu_capture_marker"))

# Default search paths for librknnrt.so on a typical RK3588 rootfs.
DEFAULT_LIBRKNNRT_PATHS = [
    "/usr/lib/librknnrt.so",
    "/usr/lib/aarch64-linux-gnu/librknnrt.so",
    "/usr/local/lib/librknnrt.so",
]

# rknn_matmul_api.h constants — kept in sync with airockchip/rknn-toolkit2.
RKNN_MAX_NAME_LEN = 256
RKNN_MAX_DIMS = 16

# rknn_matmul_type enum.  Mode 10 (INT4-MM-INT4 → INT16) is what every
# Q4 LLM matvec uses on RKNPU2; the other modes are listed only so an
# error message can give a human-readable name on misconfiguration.
RKNN_MATMUL_TYPES = {
    1: "RKNN_FLOAT16_MM_FLOAT16_TO_FLOAT32",
    2: "RKNN_INT8_MM_INT8_TO_INT32",
    3: "RKNN_INT8_MM_INT8_TO_INT8",
    4: "RKNN_FLOAT16_MM_FLOAT16_TO_FLOAT16",
    5: "RKNN_FLOAT16_MM_INT8_TO_FLOAT32",
    6: "RKNN_FLOAT16_MM_INT8_TO_FLOAT16",
    7: "RKNN_FLOAT16_MM_INT4_TO_FLOAT32",
    8: "RKNN_FLOAT16_MM_INT4_TO_FLOAT16",
    9: "RKNN_INT8_MM_INT8_TO_FLOAT32",
    10: "RKNN_INT4_MM_INT4_TO_INT16",
    11: "RKNN_INT8_MM_INT4_TO_INT32",
    12: "RKNN_FLOAT16_MM_INT4_TO_BFLOAT16",
    15: "RKNN_INT8_MM_INT4_TO_FLOAT16",
}


# ── ctypes mirrors of the librknnrt.so structs ────────────────────────
# Field order, sizes, and padding all match rknn_matmul_api.h exactly.
# The trailing `reserved[34]` in rknn_matmul_info matters: librknnrt
# memcpys the whole struct internally, so a short struct → garbage tail.


class RknnMatmulInfo(Structure):
    _fields_ = [
        ("M", c_int32),
        ("K", c_int32),
        ("N", c_int32),
        ("type", c_int32),  # rknn_matmul_type enum
        ("B_layout", c_int16),
        ("B_quant_type", c_int16),
        ("AC_layout", c_int16),
        ("AC_quant_type", c_int16),
        ("iommu_domain_id", c_int32),
        ("group_size", c_int16),
        ("reserved", c_int8 * 34),
    ]


# int4-WEIGHT matmul modes: these need native B layout + a per-layer quant
# config or set_io_mem(B) fails "Unsupport type bits 0". int8 modes (e.g. 2)
# must stay B_layout=0 / no quant — leave them untouched.
INT4_WEIGHT_MODES = frozenset({7, 8, 10, 11, 12, 15})


class RknnQuantParams(Structure):
    # Mirror of rknn_quant_params from rknn_matmul_api.h. Field order/padding
    # MUST match the on-board header exactly — a mismatched struct silently
    # corrupts the call. Verified layout (rknn-toolkit2): name, then scale ptr,
    # scale_len, zp ptr, zp_len. If the board header differs, fix this.
    _fields_ = [
        ("name", c_char * RKNN_MAX_NAME_LEN),
        ("scale", POINTER(c_float)),
        ("scale_len", c_int32),
        ("zp", POINTER(c_int32)),
        ("zp_len", c_int32),
    ]


class RknnMatmulTensorAttr(Structure):
    _fields_ = [
        ("name", c_char * RKNN_MAX_NAME_LEN),
        ("n_dims", c_uint32),
        ("dims", c_uint32 * RKNN_MAX_DIMS),
        ("size", c_uint32),
        ("type", c_uint32),  # rknn_tensor_type enum
    ]


class RknnMatmulIoAttr(Structure):
    _fields_ = [
        ("A", RknnMatmulTensorAttr),
        ("B", RknnMatmulTensorAttr),
        ("C", RknnMatmulTensorAttr),
    ]


class RknnTensorMem(Structure):
    _fields_ = [
        ("virt_addr", c_void_p),
        ("phys_addr", c_uint64),
        ("fd", c_int32),
        ("offset", c_int32),
        ("size", c_uint32),
        ("flags", c_uint32),
        ("priv_data", c_void_p),
    ]


def load_geometries(geometry_file: Path, filter_substr: str = "") -> list[dict]:
    if not geometry_file.exists():
        print(f"error: {geometry_file} missing", file=sys.stderr)
        sys.exit(1)
    with geometry_file.open() as f:
        data = json.load(f)
    geoms = data.get("geometries", [])
    if filter_substr:
        geoms = [g for g in geoms if filter_substr in g.get("model", "")]
    return geoms


def effective_geom(
    geom: dict, mode_override: int | None = None, row_bytes_policy: str = "geometry"
) -> dict:
    out = dict(geom)
    if mode_override is not None:
        out["mode"] = mode_override
    if row_bytes_policy == "cols":
        out["row_bytes"] = int(out["cols"])
    elif row_bytes_policy == "half":
        out["row_bytes"] = int(out["cols"]) // 2
    elif row_bytes_policy != "geometry":
        raise ValueError(f"unknown row-bytes policy: {row_bytes_policy}")
    return out


def blob_basename(geom: dict) -> str:
    return f"{geom['rows']}x{geom['cols']}x{geom['row_bytes']}_m{geom['mode']}.rknnblob"


def find_librknnrt(override: str | None) -> Path:
    """Locate librknnrt.so or exit with a clear error.

    Order: --librknnrt CLI arg → RKNPU_LIBRT env var → standard paths.
    """
    candidates: list[str] = []
    if override:
        candidates.append(override)
    env_path = os.environ.get("RKNPU_LIBRT")
    if env_path:
        candidates.append(env_path)
    candidates.extend(DEFAULT_LIBRKNNRT_PATHS)

    for c in candidates:
        if c and Path(c).exists():
            return Path(c)

    print(
        "error: librknnrt.so not found.\n"
        "  Looked in: " + ", ".join(candidates) + "\n"
        "  Install rknpu2 runtime on the Orange Pi 5, or pass --librknnrt /path.",
        file=sys.stderr,
    )
    sys.exit(2)


def bind_api(lib: ctypes.CDLL) -> dict:
    """Bind the small slice of librknnrt.so we need.

    Returns a dict of callable function objects with argtypes/restype
    set.  Bind failures (function missing) are reported with the symbol
    name so a librknnrt.so version skew is obvious.
    """

    def bind(name: str, restype, argtypes):
        try:
            f = getattr(lib, name)
        except AttributeError:
            print(f"error: librknnrt.so missing symbol {name!r}", file=sys.stderr)
            sys.exit(3)
        f.restype = restype
        f.argtypes = argtypes
        return f

    # rknn_matmul_ctx is a uint64 handle (opaque, treated as u64 by the
    # C header — `typedef uint64_t rknn_matmul_ctx;`).  We hold it in a
    # ctypes.c_uint64 and pass &ctx to create, ctx-by-value to others.
    return {
        "create": bind(
            "rknn_matmul_create",
            c_int32,
            [POINTER(c_uint64), POINTER(RknnMatmulInfo), POINTER(RknnMatmulIoAttr)],
        ),
        "set_io_mem": bind(
            "rknn_matmul_set_io_mem",
            c_int32,
            [c_uint64, POINTER(RknnTensorMem), POINTER(RknnMatmulTensorAttr)],
        ),
        "run": bind("rknn_matmul_run", c_int32, [c_uint64]),
        "destroy": bind("rknn_matmul_destroy", c_int32, [c_uint64]),
        # int4 weights require a per-layer quant config (scale_len=1, zp=0)
        # set after create, before set_io_mem.
        "set_quant_params": bind(
            "rknn_matmul_set_quant_params",
            c_int32,
            [c_uint64, POINTER(RknnQuantParams)],
        ),
        # Memory helpers — rknn_create_mem takes a rknn_context not a
        # matmul ctx, but the runtime accepts the matmul ctx cast to
        # rknn_context (same uint64 handle space).
        "create_mem": bind(
            "rknn_create_mem", POINTER(RknnTensorMem), [c_uint64, c_uint32]
        ),
        "destroy_mem": bind(
            "rknn_destroy_mem", c_int32, [c_uint64, POINTER(RknnTensorMem)]
        ),
    }


def write_marker(geom: dict, phase: str) -> None:
    """Atomically write a marker so the capture helper can attribute
    the next regcmd capture to this geometry.

    Format: "<phase> <basename>\n".  Phase is "begin" before
    rknn_matmul_run and "end" after.  Capture helper treats every
    regcmd seen between begin and end as belonging to this geometry.
    """
    line = f"{phase} {blob_basename(geom)}\n"
    tmp = MARKER_FILE.with_suffix(".tmp")
    tmp.write_text(line)
    tmp.replace(MARKER_FILE)


def compile_one(api: dict, geom: dict) -> None:
    """Run rknn_matmul_create → set_io_mem → run → destroy for one
    geometry.  All the heavy lifting (regcmd generation) happens inside
    librknnrt during create+run; the capture helper picks it up.
    """
    rows = int(geom["rows"])
    cols = int(geom["cols"])
    mode = int(geom["mode"])
    mode_name = RKNN_MATMUL_TYPES.get(mode, f"UNKNOWN({mode})")

    info = RknnMatmulInfo()
    info.M = 1
    info.K = cols
    info.N = rows
    info.type = mode
    is_int4 = mode in INT4_WEIGHT_MODES
    if is_int4:
        # int4 weights: native B layout (N/64,K/32) is REQUIRED — B_layout=0
        # is the cause of the "Unsupport type bits 0" set_io_mem failure. The
        # runtime only supports per-layer quant here, so B_quant_type=0.
        info.B_layout = 1
        info.B_quant_type = 0
    else:
        # B_layout=0 (NORMAL): row-major weight; matches our Q4_0 packing
        # convention so the captured regcmd's addressing matches what our
        # kernel-side dispatcher will hand it at runtime. (int8 path.)
        info.B_layout = 0
        info.B_quant_type = 0
    info.AC_layout = 0
    info.AC_quant_type = 0
    info.iommu_domain_id = 0
    info.group_size = 0  # per-layer quant → no grouping (int8: unused)

    io_attr = RknnMatmulIoAttr()
    ctx = c_uint64(0)

    rc = api["create"](ctypes.byref(ctx), ctypes.byref(info), ctypes.byref(io_attr))
    if rc != 0:
        raise RuntimeError(
            f"rknn_matmul_create failed: rc={rc}, "
            f"shape M=1 K={cols} N={rows} mode={mode_name}"
        )

    # int4 weights need a per-layer quant config before set_io_mem, or the
    # runtime rejects the B tensor ("Unsupport type bits 0"). Static RE of
    # rknn_matmul_set_quant_params: per-layer, scale_len==1, zp==0 (signed
    # int4). The captured regcmd encodes addresses/strides, not values, so a
    # unit scale + zero zp only needs to satisfy the API gate.
    if is_int4:
        qp = RknnQuantParams()
        qp.name = b"B"
        scale_arr = (c_float * 1)(1.0)
        zp_arr = (c_int32 * 1)(0)
        qp.scale = scale_arr
        qp.scale_len = 1
        qp.zp = zp_arr
        qp.zp_len = 1
        rc = api["set_quant_params"](ctx.value, ctypes.byref(qp))
        if rc != 0:
            api["destroy"](ctx.value)
            raise RuntimeError(
                f"rknn_matmul_set_quant_params failed: rc={rc} (mode={mode_name}) "
                f"— verify RknnQuantParams struct vs the on-board "
                f"rknn_matmul_api.h, and that this platform exposes int4 matmul"
            )

    # Allocate placeholder DMA buffers for A (input) and B (weight) and
    # C (output).  We don't care about the data values — the regcmd
    # encodes addresses and strides, not weight values.  Sizes are
    # taken from the per-tensor attrs that rknn_matmul_create filled in.
    mems: list[tuple] = []  # list of (mem_ptr, tensor_attr) for cleanup
    try:
        for label, attr in (
            ("A", io_attr.A),
            ("B", io_attr.B),
            ("C", io_attr.C),
        ):
            if attr.size == 0:
                continue
            mem = api["create_mem"](ctx.value, attr.size)
            if not mem:
                raise RuntimeError(
                    f"rknn_create_mem failed for tensor {label!r} (size={attr.size})"
                )
            # Zero the buffer for determinism.  Driver may have done
            # this for us via RKNPU_MEM_ZEROING but we don't rely on it.
            ctypes.memset(mem.contents.virt_addr, 0, attr.size)
            rc = api["set_io_mem"](ctx.value, mem, ctypes.byref(attr))
            if rc != 0:
                raise RuntimeError(
                    f"rknn_matmul_set_io_mem({label}) failed: rc={rc}"
                )
            mems.append((mem, attr))

        write_marker(geom, "begin")
        # Tiny delay so the capture helper's polling loop sees the
        # marker before the ioctl fires.  100ms is well below human
        # latency and irrelevant on the NPU's microsecond timescale.
        time.sleep(0.1)
        rc = api["run"](ctx.value)
        write_marker(geom, "end")
        if rc != 0:
            raise RuntimeError(f"rknn_matmul_run failed: rc={rc}")
    finally:
        for mem, _attr in mems:
            api["destroy_mem"](ctx.value, mem)
        api["destroy"](ctx.value)


def main() -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Trigger RKNPU2 matvec submissions for every geometry our "
            "on-device LLMs use, so the capture helper can snapshot the "
            "regcmd buffer the kernel receives."
        )
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="List geometries without loading librknnrt.so or running anything.",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Run even when a matching output blob already exists.",
    )
    parser.add_argument(
        "--filter",
        default="",
        help="Only run geometries whose model name contains this substring.",
    )
    parser.add_argument(
        "--geometry-file",
        default=str(GEOMETRY_FILE),
        help="Path to a geometry JSON file (default: tools/rknpu_geometries.json).",
    )
    parser.add_argument(
        "--mode",
        type=int,
        default=None,
        help=(
            "Override rknn_matmul_type for every geometry, e.g. 11 for "
            "RKNN_INT8_MM_INT4_TO_INT32 W4A8."
        ),
    )
    parser.add_argument(
        "--row-bytes",
        choices=("geometry", "cols", "half"),
        default="geometry",
        help=(
            "Override filename row_bytes discriminator: geometry keeps JSON, "
            "cols uses one byte/element, half uses packed INT4 cols/2."
        ),
    )
    parser.add_argument(
        "--librknnrt",
        default="",
        help="Path to librknnrt.so (default: search standard paths + $RKNPU_LIBRT).",
    )
    parser.add_argument(
        "--inter-geometry-pause",
        type=float,
        default=0.5,
        help=(
            "Seconds to pause between geometries.  Gives the capture helper "
            "time to flush the previous regcmd before the next ioctl arrives."
        ),
    )
    args = parser.parse_args()

    geometry_file = Path(args.geometry_file)
    geoms = [
        effective_geom(g, args.mode, args.row_bytes)
        for g in load_geometries(geometry_file, args.filter)
    ]
    if not geoms:
        print("no geometries to run (after filter)", file=sys.stderr)
        return 1

    print(f"output dir: {OUTPUT_DIR} (capture helper writes here)")
    print(f"marker file: {MARKER_FILE} (capture helper reads here)")
    modes = sorted({int(g["mode"]) for g in geoms})
    mode_desc = ", ".join(
        f"{m}={RKNN_MATMUL_TYPES.get(m, f'UNKNOWN({m})')}" for m in modes
    )
    print(f"geometry file: {geometry_file}")
    print(f"running {len(geoms)} geometries ({mode_desc})")
    print()

    if args.dry_run:
        for g in geoms:
            print(
                f"  [DRY] {g['model']:20s} {g['rows']:>6}x{g['cols']:<6} "
                f"row_bytes={g['row_bytes']:<5} → {blob_basename(g)}"
            )
        print()
        print(f"DRY RUN — {len(geoms)} matmuls would be triggered.")
        return 0

    # Need to actually run — load librknnrt.so.
    lib_path = find_librknnrt(args.librknnrt or None)
    print(f"loaded: {lib_path}")
    lib = ctypes.CDLL(str(lib_path))
    api = bind_api(lib)

    # Reset the marker file so a leftover from a prior run isn't
    # mis-attributed.
    MARKER_FILE.write_text("idle\n")

    succeeded = 0
    failed = 0
    for g in geoms:
        out = OUTPUT_DIR / blob_basename(g)
        if out.exists() and not args.force:
            print(f"  [SKIP] {out.name} (already captured; delete to recapture)")
            succeeded += 1
            continue
        try:
            print(
                f"  [RUN ] {g['model']:20s} {g['rows']:>6}x{g['cols']:<6} → {out.name}"
            )
            compile_one(api, g)
            time.sleep(args.inter_geometry_pause)
            succeeded += 1
        except Exception as e:  # noqa: BLE001
            print(f"        FAILED: {e}", file=sys.stderr)
            failed += 1

    MARKER_FILE.write_text("idle\n")
    print()
    print(f"done: {succeeded} ok, {failed} failed.")
    if succeeded > 0:
        print()
        print("Next step:")
        print("  1. Confirm the capture helper wrote .rknnblob files into")
        print(f"     {OUTPUT_DIR.relative_to(REPO_ROOT)}/")
        print("  2. Copy the blobs back to your dev host.")
        print("  3. `cargo build` — build.rs bundles them into the kernel image.")
    return 0 if failed == 0 else 2


if __name__ == "__main__":
    sys.exit(main())
