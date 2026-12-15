#!/usr/bin/env python3
# native_probe.py — read off the RKNPU int4 weight packing directly from the
# vendor library, with NO regcmd capture, NO kprobe, NO kernel dependency.
#
# rknn_B_normal_layout_to_native_layout(B_in, B_out, K, N, info) transforms a
# normal-layout weight buffer into the exact native-layout bytes the NPU CNA
# consumes. We feed it a buffer whose every byte is its own offset (byte b =
# b & 0xFF), run the conversion, and dump both buffers as base64. The host
# decoder (native_decode.py) then recovers the byte permutation and nibble
# order by matching output bytes back to input offsets.
#
# Two probes in one run so the host can solve BOTH questions:
#   P1 "byteidx": B_in[b] = b & 0xFF        -> byte-level permutation
#   P2 "nibble" : low nibbles = 0x1, high nibbles = 0xE, per 32-K block index
#                 in the low nibble stream  -> nibble order within a byte
#
# Header facts we encode (rknn_matmul_api.h, verified 2026-07-12):
#   int4: K aligned 32, N aligned 64; native layout (N/64, K/32, 64, 32);
#   B_layout must be 1 (native output), B_quant_type 2 (per-channel).
import ctypes, os, base64, sys
from ctypes import *

LIB = os.environ.get("RKNPU_LIBRT", "/root/int4-capture/librknnrt.so")
lib = CDLL(LIB)
NL, ND = 256, 16
K, N = 64, 64                      # min aligned int4 shape (K%32==0, N%64==0)
# Every mode below takes INT4 as the WEIGHT (B) operand — only the activation
# type differs (RKNN mode table):
#   7  FP16 x INT4 -> FP32     8  FP16 x INT4 -> FP16
#   10 INT4 x INT4 -> INT16    11 INT8 x INT4 -> INT32  (W4A8, the engine's mode)
#   12 FP16 x INT4 -> BF16     15 INT8 x INT4 -> FP16
# The int4 weight native layout should be identical across all of them (same
# CNA weight-decompress path). Run the layout conversion for each and diff:
# if they all agree, NativeN64K32 is mode-invariant and valid for mode 11.
# matmul_create rejected 11/15 on-board, but the pure reshape fn may accept
# them — and 7/8/12 (FP16xINT4) may create+run fully, giving extra cross-checks.
TYPES = [int(t) for t in os.environ.get("MM_TYPES", "7,8,10,11,12,15").split(",")]

class Info(Structure):
    _fields_ = [("M", c_int32), ("K", c_int32), ("N", c_int32), ("type", c_int32),
                ("B_layout", c_int16), ("B_quant_type", c_int16),
                ("AC_layout", c_int16), ("AC_quant_type", c_int16),
                ("iommu_domain_id", c_int32), ("group_size", c_int16),
                ("reserved", c_int8 * 34)]

def make_info(mm_type, blayout=1, bquant=2, gsize=0):
    i = Info()
    i.M, i.K, i.N, i.type = 1, K, N, mm_type
    i.B_layout, i.B_quant_type = blayout, bquant
    i.AC_layout, i.AC_quant_type = 0, 0
    i.iommu_domain_id, i.group_size = 0, gsize
    return i

# int4 packed weight buffer size = K*N/2 bytes.
NB = K * N // 2

# rknn_B_normal_layout_to_native_layout may not have a fixed prototype in
# older headers; bind loosely and pass byte buffers.
fn = getattr(lib, "rknn_B_normal_layout_to_native_layout", None)
if fn is None:
    print("FATAL no rknn_B_normal_layout_to_native_layout in", LIB); sys.exit(1)
fn.restype = c_int32
fn.argtypes = [c_void_p, c_void_p, c_int32, c_int32, POINTER(Info)]

def run(tag, mm_type, fill, blayout=1, bquant=2, gsize=0):
    bi = (c_ubyte * NB)()
    bo = (c_ubyte * NB)()
    for b in range(NB):
        bi[b] = fill(b)
    info = make_info(mm_type, blayout, bquant, gsize)
    rc = fn(cast(bi, c_void_p), cast(bo, c_void_p), K, N, byref(info))
    print(f"{tag} type={mm_type} B_layout={blayout} B_quant={bquant} gs={gsize} rc={rc}")
    if rc != 0:
        print(f"{tag} FAIL rc={rc}")
        return None
    inp = bytes(bytearray(bi)); out = bytes(bytearray(bo))
    print(f"{tag}_IN  {base64.b64encode(inp).decode()}")
    print(f"{tag}_OUT {base64.b64encode(out).decode()}")
    return out

# For each matmul type (10=int4xint4, 11=W4A8) run the same probes so the host
# can (a) decode the layout and (b) compare type 10 vs 11 for mode-invariance.
outs = {}
for t in TYPES:
    # P1: each byte = its own offset (mod 256). Recovers byte permutation.
    outs[(t, "P1")] = run(f"T{t}_P1", t, lambda b: b & 0xFF)
    # P2: low nibble=1, high nibble=14. 0x1E out => nibble order preserved;
    #     0xE1 => halves swapped; mixed => reorder crosses nibble boundaries.
    outs[(t, "P2")] = run(f"T{t}_P2", t, lambda b: (14 << 4) | 1)
    # P3: quant-type variants, in case B_layout=1/B_quant=2 is rejected.
    for bl, bq, gs in [(1, 0, 0), (1, 4, 32), (0, 2, 0)]:
        run(f"T{t}_P3_bl{bl}_bq{bq}", t, lambda b: b & 0xFF, bl, bq, gs)

# Mode-invariance verdict across every int4-weight mode that converted.
ok_types = [t for t in TYPES if outs.get((t, "P1")) is not None]
print(f"LAYOUT_CONVERTED_MODES: {ok_types}")
if len(ok_types) >= 2:
    ref = outs[(ok_types[0], "P1")]
    allsame = all(outs[(t, "P1")] == ref for t in ok_types)
    if allsame:
        print(f"LAYOUT_ALL_IDENTICAL across modes {ok_types} "
              f"-> weight layout is mode-invariant; NativeN64K32 valid for mode 11")
    else:
        groups = {}
        for t in ok_types:
            groups.setdefault(outs[(t, "P1")], []).append(t)
        print("LAYOUT_DIFFERS — distinct layouts by mode group:",
              [g for g in groups.values()],
              "-> pick the group containing mode 11 (or 15) for the engine")
elif len(ok_types) == 1:
    print(f"LAYOUT_ONLY mode {ok_types[0]} converted; use it "
          f"({'IS the engine mode' if ok_types[0] in (11,15) else 'cross-check needed for mode 11'})")
else:
    print("LAYOUT_NONE converted — no int4-weight mode accepted by the reshape fn")
print("DONE_NATIVE_PROBE")
