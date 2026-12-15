#!/usr/bin/env python3
"""rknpu_decode_regcmd.py — decode an RKNPU2 regcmd blob (NPUOP u64 stream)
into (op index, block, register name, raw value, field breakdown) per the
field packings in tools/rknpu_int8_gen/vendor/npu_hw.h + npu_matmul.c.

Usage: python3 tools/rknpu_decode_regcmd.py <blob> [--tasklens <sidecar>]

Written 2026-10-07 for the vendor-vs-generated int4 perf diff (the
`npu bench-capture` 3.5x vendor advantage).  The field decoders mirror
gen_matmul_task()'s value packing — extend as needed.
"""
import struct
import sys

REG = {}
for name, addr in [
    ("PC_OPERATION_ENABLE", 0x0008), ("PC_BASE_ADDRESS", 0x0010), ("PC_REGISTER_AMOUNTS", 0x0014),
    ("CNA_S_POINTER", 0x1004), ("CNA_CONV_CON1", 0x100C), ("CNA_CONV_CON2", 0x1010),
    ("CNA_CONV_CON3", 0x1014), ("CNA_DATA_SIZE0", 0x1020), ("CNA_DATA_SIZE1", 0x1024),
    ("CNA_DATA_SIZE2", 0x1028), ("CNA_DATA_SIZE3", 0x102C), ("CNA_WEIGHT_SIZE0", 0x1030),
    ("CNA_WEIGHT_SIZE1", 0x1034), ("CNA_WEIGHT_SIZE2", 0x1038), ("CNA_CBUF_CON0", 0x1040),
    ("CNA_CBUF_CON1", 0x1044), ("CNA_CVT_CON0", 0x104C), ("CNA_CVT_CON1", 0x1050),
    ("CNA_CVT_CON2", 0x1054), ("CNA_CVT_CON3", 0x1058), ("CNA_CVT_CON4", 0x105C),
    ("CNA_FC_CON0", 0x1060), ("CNA_FC_CON1", 0x1064), ("CNA_PAD_CON0", 0x1068),
    ("CNA_FEATURE_DATA_ADDR", 0x1070), ("CNA_FC_CON2", 0x1074), ("CNA_DMA_CON0", 0x1078),
    ("CNA_DMA_CON1", 0x107C), ("CNA_DMA_CON2", 0x1080), ("CNA_FC_DATA_SIZE0", 0x1084),
    ("CNA_FC_DATA_SIZE1", 0x1088), ("CNA_DCOMP_CTRL", 0x1100), ("CNA_DCOMP_REGNUM", 0x1104),
    ("CNA_DCOMP_ADDR0", 0x1110), ("CNA_CVT_CON5", 0x1180), ("CNA_PAD_CON1", 0x1184),
    ("CORE_MISC_CFG", 0x3010), ("CORE_DATAOUT_SIZE_0", 0x3014), ("CORE_DATAOUT_SIZE_1", 0x3018),
    ("CORE_CLIP_TRUNCATE", 0x301C), ("CORE_3030", 0x3030),
    ("DPU_S_POINTER", 0x4004), ("DPU_FEATURE_MODE_CFG", 0x400C), ("DPU_DATA_FORMAT", 0x4010),
    ("DPU_OFFSET_PEND", 0x4014), ("DPU_DST_BASE_ADD", 0x4020), ("DPU_DST_SURF_STRIDE", 0x4024),
    ("DPU_DATA_CUBE_WIDTH", 0x4030), ("DPU_DATA_CUBE_HEIGHT", 0x4034),
    ("DPU_DATA_CUBE_NOTCH_ADDR", 0x4038), ("DPU_DATA_CUBE_CHANNEL", 0x403C),
    ("DPU_BS_CFG", 0x4040), ("DPU_BS_OW_CFG", 0x4050), ("DPU_BS_OW_OP", 0x4054),
    ("DPU_WDMA_SIZE_0", 0x4058), ("DPU_WDMA_SIZE_1", 0x405C), ("DPU_BN_CFG", 0x4060),
    ("DPU_EW_CFG", 0x4070), ("DPU_EW_CVT_SCALE_VALUE", 0x4078), ("DPU_OUT_CVT_SCALE", 0x4084),
    ("DPU_OUT_CVT_SHIFT", 0x4088), ("DPU_SURFACE_ADD", 0x40C0), ("DPU_40C4", 0x40C4),
]:
    REG[addr] = name

TARGET = {0x0101: "PC", 0x0201: "CNA", 0x0801: "CORE", 0x1001: "DPU", 0x0041: "OP40", 0x0081: "ENABLE"}

# Field decoders: register -> fn(value) -> str.  Mirror gen_matmul_task().
def dec_conv_con1(v):
    return f"proc={(v >> 7) & 7} in={(v >> 4) & 7} conv_mode={v & 0xF}"
def dec_conv_con2(v):
    return f"kernel_groups={(v >> 16) & 0xFF} feature_grains={(v >> 4) & 0x3FF}"
def dec_conv_con3(v):
    return f"y_stride={(v >> 3) & 7} x_stride={v & 7}"
def dec_data_size0(v):
    return f"datain_w={(v >> 16) & 0x7FF} datain_h={v & 0x7FF}"
def dec_data_size1(v):
    return f"datain_ch-1={(v >> 16) & 0xFFFF} datain_ch={v & 0xFFFF}"
def dec_wsize2(v):
    return f"w_width={(v >> 24) & 0x1F} w_height={(v >> 16) & 0x1F} w_kernels={v & 0x3FFF}"
def dec_cbuf_con0(v):
    return f"weight_bank={(v >> 4) & 0xF} data_bank={v & 0xF}"
def dec_cvt_con0(v):
    return f"data_sign={(v >> 3) & 1} cvt_type={(v >> 1) & 1} cvt_bypass={v & 1}"
def dec_dma_con0(v):
    return f"weight_burst_len={(v >> 16) & 0xF} data_burst_len={v & 0xF}"
def dec_fc_data_size0(v):
    return f"dma_w={(v >> 16) & 0x7FF} dma_h={v & 0x7FF}"
def dec_core_misc(v):
    return f"proc={(v >> 8) & 7} qd_en={v & 1}"
def dec_core_dout0(v):
    return f"dout_h={(v >> 16) & 0xFFFF} dout_w={v & 0xFFFF}"
def dec_feature_mode(v):
    return f"burst={(v >> 5) & 0xF} conv_mode={(v >> 3) & 3} out_mode={(v >> 1) & 3} flying={v & 1}"
def dec_data_format(v):
    return f"out_prec={(v >> 29) & 7} in_prec={(v >> 26) & 7} proc_prec={v & 7}"
def dec_dpu_stride(v):
    return f"field={v >> 4} (<<4-baked; = {v} raw)"
def dec_cube_channel(v):
    return f"ch_hi={(v >> 16) & 0x1FFF} ch_lo={v & 0x1FFF}"
def dec_bs_ow_cfg(v):
    return f"size_e2={(v >> 8) & 7} size_e1={(v >> 5) & 7} size_e0={(v >> 2) & 7} od_bypass={(v >> 1) & 1}"
def dec_wdma1(v):
    return f"h={(v >> 16) & 0x1FFF} w={v & 0x1FFF}"
def dec_enable(v):
    return f"pc_enable={v & 1} cna={(v >> 2) & 1} dpu={(v >> 3) & 1} ppu={(v >> 4) & 1}"

DEC = {
    "CNA_CONV_CON1": dec_conv_con1, "CNA_CONV_CON2": dec_conv_con2,
    "CNA_CONV_CON3": dec_conv_con3, "CNA_DATA_SIZE0": dec_data_size0,
    "CNA_DATA_SIZE1": dec_data_size1, "CNA_WEIGHT_SIZE2": dec_wsize2,
    "CNA_CBUF_CON0": dec_cbuf_con0, "CNA_CVT_CON0": dec_cvt_con0,
    "CNA_DMA_CON0": dec_dma_con0, "CNA_FC_DATA_SIZE0": dec_fc_data_size0,
    "CNA_FC_DATA_SIZE1": lambda v: f"dma_ch={v & 0xFFFF}",
    "CNA_DMA_CON1": lambda v: f"line_stride={v}",
    "CNA_DMA_CON2": lambda v: f"surf_stride={v}",
    "CORE_MISC_CFG": dec_core_misc, "CORE_DATAOUT_SIZE_0": dec_core_dout0,
    "CORE_DATAOUT_SIZE_1": lambda v: f"dout_ch={v & 0xFFFF}",
    "DPU_FEATURE_MODE_CFG": dec_feature_mode, "DPU_DATA_FORMAT": dec_data_format,
    "DPU_DST_SURF_STRIDE": dec_dpu_stride, "DPU_SURFACE_ADD": dec_dpu_stride,
    "DPU_DATA_CUBE_WIDTH": lambda v: f"width={v & 0x1FFF}",
    "DPU_DATA_CUBE_HEIGHT": lambda v: f"height={v & 0x1FFF}",
    "DPU_DATA_CUBE_CHANNEL": dec_cube_channel, "DPU_BS_OW_CFG": dec_bs_ow_cfg,
    "DPU_WDMA_SIZE_0": lambda v: f"ch_wdma={v & 0x1FFF}",
    "DPU_WDMA_SIZE_1": dec_wdma1,
    "PC_OPERATION_ENABLE": dec_enable,
}

def decode(path, tasklens_path=None):
    data = open(path, "rb").read()
    lens = None
    if tasklens_path:
        txt = open(tasklens_path).read()
        import re
        lens = [int(m.group(1)) for m in re.finditer(r"len\d+=(\d+)", txt)]
        lens = [l for l in lens if l > 0]
    print(f"# {path} ({len(data)} bytes, {len(data)//8} ops)" + (f" task lens {lens}" if lens else ""))
    base_off = 0
    task_i = 0
    for i in range(len(data) // 8):
        if lens and base_off + i * 0 == 0:  # placeholder
            pass
        if lens and i * 8 >= sum(lens[: task_i + 1]) and task_i + 1 < len(lens):
            task_i += 1
            print(f"# ── task {task_i} begins at op {i} ──")
        op = struct.unpack("<Q", data[i * 8 : i * 8 + 8])[0]
        tgt = (op >> 48) & 0xFFFF
        val = (op >> 16) & 0xFFFFFFFF
        reg = op & 0xFFFF
        name = REG.get(reg, f"0x{reg:04x}")
        dec = DEC.get(name)
        extra = f"   [{dec(val)}]" if dec else ""
        print(f"op[{i:3}] {TARGET.get(tgt, hex(tgt)):7} {name:24} = 0x{val:08X}{extra}")

if __name__ == "__main__":
    tl = None
    args = sys.argv[1:]
    if "--tasklens" in args:
        k = args.index("--tasklens")
        tl = args[k + 1]
        del args[k : k + 2]
    decode(args[0], tl)
