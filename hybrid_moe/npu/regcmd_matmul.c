/* regcmd_matmul.c — CNA/CORE/DPU register-descriptor packers for the RK3588
 * NPU: INT4/INT8 matmul regcmd generation, target shape [M=4, K=1536,
 * N=8960] (Qwen2.5-1.5B fused gate/up class projections on the shared
 * backbone).
 *
 * Clean-room C20 re-implementation of the descriptor layer the kernel
 * already proves on silicon: every precision/banking value below is decoded
 * from real vendor regcmd captures (docs/npu/int4-native-bitexact-selftest.md,
 * assets/rknpu_matvec/1536x8960x5600_m10.rknnblob) and matches the Rust
 * generator src/drivers/rknpu/int4_gen.rs op-for-op on the CNA+CORE portion.
 * The vendored tools/rknpu_int8_gen tree is GPL — this file is NOT derived
 * from it; it is the project's own descriptor vocabulary.
 *
 * regcmd stream format: 64-bit NPUOP words
 *   [63:48] op   (block | PC_OP_01)
 *   [47:16] value (32-bit register payload)
 *   [15:0]  register offset
 * One task = 104 config ops + 4-op PC trailer = 108 slots, emitted into a
 * 112-slot buffer (trailing 4 slots zero — the hardware always fetches
 * PC_DATA_AMOUNT + 4 words, RKNPU_PC_DATA_EXTRA_AMOUNT).
 *
 * Single-task ceilings that drive the task splitter:
 *   - DPU_DATA_CUBE_CHANNEL / WDMA_SIZE_0 are 13-bit → N ≤ 8192 per task.
 *     [M=4, K=1536, N=8960] therefore runs as 2 tasks × 4480 rows
 *     (32-aligned, matching the TILED weight layout's slice contiguity).
 *   - weight_bytes_per_kernel ≤ one 32 KiB CBUF bank → K ≤ 65536 (int4) /
 *     32768 (int8); K = 1536 needs no K-chunking (the vendor's m10 capture
 *     K-splits 1536 → 768+768 for latency, not capacity — we don't).
 *
 * Build: clang -target aarch64-unknown-none -march=armv8.2-a -O2 \
 *          -ffreestanding -nostdlib -I../include -c regcmd_matmul.c
 */
#include "hmoe_common.h"

/* ---- NPUOP op codes ------------------------------------------------------*/
#define HMOE_BLOCK_PC   0x0100
#define HMOE_BLOCK_CNA  0x0200
#define HMOE_BLOCK_CORE 0x0800
#define HMOE_BLOCK_DPU  0x1000

#define HMOE_PC_OP_01     0x01
#define HMOE_PC_OP_40     0x40
#define HMOE_PC_OP_ENABLE 0x80

#define HMOE_OP_REG_PC   (HMOE_BLOCK_PC | HMOE_PC_OP_01)
#define HMOE_OP_REG_CNA  (HMOE_BLOCK_CNA | HMOE_PC_OP_01)
#define HMOE_OP_REG_CORE (HMOE_BLOCK_CORE | HMOE_PC_OP_01)
#define HMOE_OP_REG_DPU  (HMOE_BLOCK_DPU | HMOE_PC_OP_01)
#define HMOE_OP_40       (HMOE_PC_OP_40 | HMOE_PC_OP_01)
#define HMOE_OP_ENABLE   (HMOE_PC_OP_ENABLE | HMOE_PC_OP_01)
#define HMOE_OP_NONE     0x0

/* PC trailer payload: task-enable + CNA/DPU interrupt lines. */
#define HMOE_PC_ENABLE     0x01
#define HMOE_PC_ENABLE_CNA 0x04
#define HMOE_PC_ENABLE_DPU 0x08

/* ---- Precision codes (capture-decoded; int4 = 6 resolved 2026-07-19) -----*/
#define HMOE_PREC_INT8  0
#define HMOE_PREC_FP16  2
#define HMOE_PREC_INT32 4
#define HMOE_PREC_FP32  5
#define HMOE_PREC_INT4  6
#define HMOE_PREC_INT16 1 /* DPU out_precision only (native int4 matvec)   */

/* ---- Register offsets (TRM v1.0 2022-03-09 numbering) --------------------*/
enum {
    HMOE_PC_OPERATION_ENABLE  = 0x0008,
    HMOE_PC_BASE_ADDRESS      = 0x0010,
    HMOE_PC_REGISTER_AMOUNTS  = 0x0014,

    HMOE_CNA_CONV_CON1        = 0x100C,
    HMOE_CNA_CONV_CON2        = 0x1010,
    HMOE_CNA_CONV_CON3        = 0x1014,
    HMOE_CNA_DATA_SIZE0       = 0x1020,
    HMOE_CNA_DATA_SIZE1       = 0x1024,
    HMOE_CNA_DATA_SIZE2       = 0x1028,
    HMOE_CNA_DATA_SIZE3       = 0x102C,
    HMOE_CNA_WEIGHT_SIZE0     = 0x1030,
    HMOE_CNA_WEIGHT_SIZE1     = 0x1034,
    HMOE_CNA_WEIGHT_SIZE2     = 0x1038,
    HMOE_CNA_CBUF_CON0        = 0x1040,
    HMOE_CNA_CBUF_CON1        = 0x1044,
    HMOE_CNA_CVT_CON0         = 0x104C,
    HMOE_CNA_CVT_CON1         = 0x1050,
    HMOE_CNA_CVT_CON2         = 0x1054,
    HMOE_CNA_CVT_CON3         = 0x1058,
    HMOE_CNA_CVT_CON4         = 0x105C,
    HMOE_CNA_FC_CON0          = 0x1060,
    HMOE_CNA_FC_CON1          = 0x1064,
    HMOE_CNA_PAD_CON0         = 0x1068,
    HMOE_CNA_FEATURE_DATA_ADDR = 0x1070,
    HMOE_CNA_FC_CON2          = 0x1074,
    HMOE_CNA_DMA_CON0         = 0x1078,
    HMOE_CNA_DMA_CON1         = 0x107C,
    HMOE_CNA_DMA_CON2         = 0x1080,
    HMOE_CNA_FC_DATA_SIZE0    = 0x1084,
    HMOE_CNA_FC_DATA_SIZE1    = 0x1088,
    HMOE_CNA_DCOMP_CTRL       = 0x1100,
    HMOE_CNA_DCOMP_REGNUM     = 0x1104,
    HMOE_CNA_DCOMP_ADDR0      = 0x1110,
    HMOE_CNA_DCOMP_AMOUNT0    = 0x1140, /* .. 0x117C (16 regs) */
    HMOE_CNA_CVT_CON5         = 0x1180,
    HMOE_CNA_PAD_CON1         = 0x1184,

    HMOE_CORE_MISC_CFG        = 0x3010,
    HMOE_CORE_DATAOUT_SIZE_0  = 0x3014,
    HMOE_CORE_DATAOUT_SIZE_1  = 0x3018,
    HMOE_CORE_CLIP_TRUNCATE   = 0x301C,
    HMOE_CORE_3030            = 0x3030,

    HMOE_DPU_S_POINTER        = 0x4004,
    HMOE_DPU_FEATURE_MODE_CFG = 0x400C,
    HMOE_DPU_DATA_FORMAT      = 0x4010,
    HMOE_DPU_OFFSET_PEND      = 0x4014,
    HMOE_DPU_DST_BASE_ADD     = 0x4020,
    HMOE_DPU_DST_SURF_STRIDE  = 0x4024,
    HMOE_DPU_DATA_CUBE_WIDTH  = 0x4030,
    HMOE_DPU_DATA_CUBE_HEIGHT = 0x4034,
    HMOE_DPU_DATA_CUBE_NOTCH  = 0x4038,
    HMOE_DPU_DATA_CUBE_CHANNEL = 0x403C,
    HMOE_DPU_BS_CFG           = 0x4040,
    HMOE_DPU_BS_OW_CFG        = 0x4050,
    HMOE_DPU_WDMA_SIZE_0      = 0x4058,
    HMOE_DPU_WDMA_SIZE_1      = 0x405C,
    HMOE_DPU_BN_CFG           = 0x4060,
    HMOE_DPU_EW_CFG           = 0x4070,
    HMOE_DPU_EW_CVT_SCALE_VALUE = 0x4078,
    HMOE_DPU_OUT_CVT_SCALE    = 0x4084,
    HMOE_DPU_EW_OP_VALUE_0    = 0x4090, /* .. 0x40AC (8 regs) */
    HMOE_DPU_SURFACE_ADD      = 0x40C0,
    HMOE_DPU_40C4             = 0x40C4,
    HMOE_DPU_LUT_ACCESS_CFG   = 0x4100, /* .. 0x412C (12 regs) */
};

#define HMOE_CBUF_BANK_SIZE 32768u
#define HMOE_CBUF_BANKS     12u

/* ---- NPUOP word ----------------------------------------------------------*/
static inline u64 hmoe_npuop(u16 op, u32 value, u16 reg)
{
    return ((u64)op << 48) | ((u64)value << 16) | (u64)reg;
}
static inline u16 hmoe_npuop_reg(u64 w) { return (u16)(w & 0xFFFF); }
static inline u32 hmoe_npuop_value(u64 w) { return (u32)((w >> 16) & 0xFFFFFFFF); }

/* ===========================================================================
 * Descriptor structs — one field per TRM register field. The packers below
 * are the only place bit positions live, so a TRM erratum touches exactly
 * one function.
 * =========================================================================*/

typedef struct {
    /* CNA_CONV_CON1 */
    u32 proc_precision; /* [9:7]  */
    u32 in_precision;   /* [6:4]  */
    u32 conv_mode;      /* [3:0] 0 = direct */
    /* CNA_CONV_CON2 */
    u32 kernel_groups;  /* [23:16] */
    u32 feature_grains; /* [13:4] = M+1 for matmul */
    /* CNA_CONV_CON3 */
    u32 conv_y_stride;  /* [6:4] */
    u32 conv_x_stride;  /* [2:0] */
    /* feature cube geometry */
    u32 datain_width;   /* DATA_SIZE0 [26:16] */
    u32 datain_height;  /* DATA_SIZE0 [10:0] = M */
    u32 datain_channel; /* DATA_SIZE1 = K(chunk) */
    u32 dataout_width;
    u32 dataout_atomics;
    /* weight geometry */
    u32 weight_bytes;
    u32 weight_bytes_per_kernel;
    u32 weight_width;
    u32 weight_height;
    u32 weight_kernels; /* N(chunk) */
    /* CBUF banking */
    u32 weight_bank;
    u32 data_bank;
    u32 data_entries;
    /* input CVT (unity scale, bypass) */
    u32 data_sign;
    /* DMA */
    u32 weight_burst_len;
    u32 data_burst_len;
    u32 line_stride;    /* 4-byte units */
    s32 surf_stride;    /* signed quirk: negative stored +1 (vendor parity) */
    u32 dma_width;
    u32 dma_height;
    u32 dma_channel;
    /* baked addresses (IOVA; identity-mapped lower 4 GiB or the remapped
     * expert window at 0x8000_0000+) */
    u32 feature_base_addr;
    u32 decompress_addr0; /* weight base */
} hmoe_cna_desc_t;

typedef struct {
    u32 proc_precision;   /* MISC_CFG [10:8] */
    u32 qd_en;            /* MISC_CFG [0] — gates the int4 weight path */
    u32 dataout_height;   /* M-1 */
    u32 dataout_width;    /* 0 */
    u32 dataout_channel;  /* N-1 */
    u32 clip_truncate;    /* accumulator right-shift before write */
} hmoe_core_desc_t;

typedef struct {
    u32 burst_len;        /* FEATURE_MODE_CFG [8:5] */
    u32 conv_mode;        /* [4:3] */
    u32 output_mode;      /* [2:1] = 2 */
    u32 flying_mode;      /* [0] */
    u32 out_precision;    /* DATA_FORMAT [31:29] */
    u32 in_precision;     /* DATA_FORMAT [28:26] */
    u32 proc_precision;   /* DATA_FORMAT [2:0] */
    u32 dst_base_addr;
    u32 dst_surf_stride;  /* dataout_height*dataout_width, <<4 encoded */
    u32 width;            /* dataout - 1 */
    u32 height;
    u32 channel;
    u32 size_e;           /* BS_OW_CFG element size code (int32 → 7) */
    u32 channel_wdma;     /* WDMA_SIZE_0 = N-1 (the all-rows fix) */
    u32 height_wdma;      /* WDMA_SIZE_1 [28:16] = M-1 */
    u32 width_wdma;       /* WDMA_SIZE_1 [12:0] */
    u32 surf_add;         /* dst_surf_stride * output element bytes, <<4 */
} hmoe_dpu_desc_t;

/* ===========================================================================
 * Bitfield packers — TRM field layout, one function per register
 * =========================================================================*/

static inline u32 hmoe_pack_cna_conv_con1(const hmoe_cna_desc_t *d)
{
    return ((d->proc_precision & 0x7) << 7) | ((d->in_precision & 0x7) << 4) |
           (d->conv_mode & 0xF);
}
static inline u32 hmoe_pack_cna_conv_con2(const hmoe_cna_desc_t *d)
{
    return ((d->kernel_groups & 0xFF) << 16) | ((d->feature_grains & 0x3FF) << 4);
}
static inline u32 hmoe_pack_cna_conv_con3(const hmoe_cna_desc_t *d)
{
    return ((d->conv_y_stride & 0x7) << 3) | (d->conv_x_stride & 0x7);
}
static inline u32 hmoe_pack_cna_data_size0(const hmoe_cna_desc_t *d)
{
    return ((d->datain_width & 0x7FF) << 16) | (d->datain_height & 0x7FF);
}
static inline u32 hmoe_pack_cna_data_size1(const hmoe_cna_desc_t *d)
{
    return ((d->datain_channel - 1) & 0xFFFF) << 16 | (d->datain_channel & 0xFFFF);
}
static inline u32 hmoe_pack_cna_weight_size2(const hmoe_cna_desc_t *d)
{
    return ((d->weight_width & 0x1F) << 24) | ((d->weight_height & 0x1F) << 16) |
           (d->weight_kernels & 0x3FFF);
}
static inline u32 hmoe_pack_cna_cbuf_con0(const hmoe_cna_desc_t *d)
{
    return ((d->weight_bank & 0xF) << 4) | (d->data_bank & 0xF);
}
/* CVT_CON0: data_sign[3] | cvt_type[1] | cvt_bypass[0] — unity-bypass = 0xB */
static inline u32 hmoe_pack_cna_cvt_con0(const hmoe_cna_desc_t *d)
{
    return ((d->data_sign & 0x1) << 3) | (1u << 1) | 1u;
}
static inline u32 hmoe_pack_cna_dma_con0(const hmoe_cna_desc_t *d)
{
    return ((d->weight_burst_len & 0xF) << 16) | (d->data_burst_len & 0xF);
}
static inline u32 hmoe_pack_cna_fc_data_size0(const hmoe_cna_desc_t *d)
{
    return ((d->dma_width & 0x7FF) << 16) | (d->dma_height & 0x7FF);
}

static inline u32 hmoe_pack_core_misc_cfg(const hmoe_core_desc_t *d)
{
    return ((d->proc_precision & 0x7) << 8) | (d->qd_en & 0x1);
}
static inline u32 hmoe_pack_core_dataout_size0(const hmoe_core_desc_t *d)
{
    return ((d->dataout_height & 0xFFFF) << 16) | (d->dataout_width & 0xFFFF);
}

static inline u32 hmoe_pack_dpu_feature_mode_cfg(const hmoe_dpu_desc_t *d)
{
    return ((d->burst_len & 0xF) << 5) | ((d->conv_mode & 0x3) << 3) |
           ((d->output_mode & 0x3) << 1) | (d->flying_mode & 0x1);
}
static inline u32 hmoe_pack_dpu_data_format(const hmoe_dpu_desc_t *d)
{
    return ((d->out_precision & 0x7) << 29) | ((d->in_precision & 0x7) << 26) |
           (d->proc_precision & 0x7);
}
/* BS_CFG/BN_CFG: full bypass = 0x53; EW_CFG: full bypass = 0x383 */
#define HMOE_DPU_BS_BYPASS_ALL 0x53
#define HMOE_DPU_EW_BYPASS_ALL 0x383
static inline u32 hmoe_pack_dpu_bs_ow_cfg(const hmoe_dpu_desc_t *d)
{
    return ((d->size_e & 0x7) << 8) | ((d->size_e & 0x7) << 5) |
           ((d->size_e & 0x7) << 2) | (1u << 1); /* od_bypass = 1 */
}
static inline u32 hmoe_pack_dpu_data_cube_channel(const hmoe_dpu_desc_t *d)
{
    return ((d->channel & 0x1FFF) << 16) | (d->channel & 0x1FFF);
}
static inline u32 hmoe_pack_dpu_wdma_size1(const hmoe_dpu_desc_t *d)
{
    return ((d->height_wdma & 0x1FFF) << 16) | (d->width_wdma & 0x1FFF);
}

/* ===========================================================================
 * Task emitter — 104 config ops + 4-op PC trailer (108 slots used of 112)
 * =========================================================================*/

#define HMOE_REGCMD_CONFIG_OPS 104
#define HMOE_REGCMD_SLOTS      112

static void hmoe_emit_task(u64 *ops, const hmoe_cna_desc_t *cna,
                           const hmoe_core_desc_t *core,
                           const hmoe_dpu_desc_t *dpu)
{
    ops[0] = hmoe_npuop(HMOE_OP_REG_DPU, 0xE, HMOE_DPU_S_POINTER);

    /* ── CNA ── */
    ops[1] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_conv_con1(cna), HMOE_CNA_CONV_CON1);
    ops[2] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_conv_con2(cna), HMOE_CNA_CONV_CON2);
    ops[3] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_conv_con3(cna), HMOE_CNA_CONV_CON3);
    ops[4] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_data_size0(cna), HMOE_CNA_DATA_SIZE0);
    ops[5] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_data_size1(cna), HMOE_CNA_DATA_SIZE1);
    ops[6] = hmoe_npuop(HMOE_OP_REG_CNA, cna->dataout_width & 0x7FF, HMOE_CNA_DATA_SIZE2);
    ops[7] = hmoe_npuop(HMOE_OP_REG_CNA, cna->dataout_atomics & 0x3FFFF, HMOE_CNA_DATA_SIZE3);
    ops[8] = hmoe_npuop(HMOE_OP_REG_CNA, cna->weight_bytes, HMOE_CNA_WEIGHT_SIZE0);
    ops[9] = hmoe_npuop(HMOE_OP_REG_CNA, cna->weight_bytes_per_kernel & 0x7FFFF,
                        HMOE_CNA_WEIGHT_SIZE1);
    ops[10] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_weight_size2(cna),
                         HMOE_CNA_WEIGHT_SIZE2);
    ops[11] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_cbuf_con0(cna), HMOE_CNA_CBUF_CON0);
    ops[12] = hmoe_npuop(HMOE_OP_REG_CNA, cna->data_entries & 0x1FFF, HMOE_CNA_CBUF_CON1);
    ops[13] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_cvt_con0(cna), HMOE_CNA_CVT_CON0);
    /* CVT scale unity: 0x00010000 × 4 */
    ops[14] = hmoe_npuop(HMOE_OP_REG_CNA, 1u << 16, HMOE_CNA_CVT_CON1);
    ops[15] = hmoe_npuop(HMOE_OP_REG_CNA, 1u << 16, HMOE_CNA_CVT_CON2);
    ops[16] = hmoe_npuop(HMOE_OP_REG_CNA, 1u << 16, HMOE_CNA_CVT_CON3);
    ops[17] = hmoe_npuop(HMOE_OP_REG_CNA, 1u << 16, HMOE_CNA_CVT_CON4);
    ops[18] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_FC_CON0);  /* fc_skip_en */
    ops[19] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_FC_CON1);  /* data_offset */
    ops[20] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_PAD_CON0); /* pad l/t */
    ops[21] = hmoe_npuop(HMOE_OP_REG_CNA, cna->feature_base_addr,
                         HMOE_CNA_FEATURE_DATA_ADDR);
    ops[22] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_FC_CON2); /* weight_offset */
    ops[23] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_dma_con0(cna), HMOE_CNA_DMA_CON0);
    ops[24] = hmoe_npuop(HMOE_OP_REG_CNA, cna->line_stride & 0x0FFFFFFF, HMOE_CNA_DMA_CON1);
    ops[25] = hmoe_npuop(HMOE_OP_REG_CNA, (u32)cna->surf_stride & 0x0FFFFFFF,
                         HMOE_CNA_DMA_CON2);
    ops[26] = hmoe_npuop(HMOE_OP_REG_CNA, hmoe_pack_cna_fc_data_size0(cna),
                         HMOE_CNA_FC_DATA_SIZE0);
    ops[27] = hmoe_npuop(HMOE_OP_REG_CNA, cna->dma_channel & 0xFFFF, HMOE_CNA_FC_DATA_SIZE1);
    /* DCOMP: OFF (dense weights; the sparse path stays dark) */
    ops[28] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_DCOMP_CTRL);
    ops[29] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_DCOMP_REGNUM);
    ops[30] = hmoe_npuop(HMOE_OP_REG_CNA, cna->decompress_addr0, HMOE_CNA_DCOMP_ADDR0);
    for (u32 i = 0; i < 16; ++i)
        ops[31 + i] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_DCOMP_AMOUNT0 + i * 4);
    ops[47] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_CVT_CON5);
    ops[48] = hmoe_npuop(HMOE_OP_REG_CNA, 0, HMOE_CNA_PAD_CON1);

    /* ── CORE ── */
    ops[49] = hmoe_npuop(HMOE_OP_REG_CORE, hmoe_pack_core_misc_cfg(core),
                         HMOE_CORE_MISC_CFG);
    ops[50] = hmoe_npuop(HMOE_OP_REG_CORE, hmoe_pack_core_dataout_size0(core),
                         HMOE_CORE_DATAOUT_SIZE_0);
    ops[51] = hmoe_npuop(HMOE_OP_REG_CORE, core->dataout_channel & 0xFFFF,
                         HMOE_CORE_DATAOUT_SIZE_1);
    ops[52] = hmoe_npuop(HMOE_OP_REG_CORE, core->clip_truncate & 0x3F,
                         HMOE_CORE_CLIP_TRUNCATE);
    ops[53] = hmoe_npuop(HMOE_OP_REG_CORE, 0, HMOE_CORE_3030);

    /* ── DPU ── */
    ops[54] = hmoe_npuop(HMOE_OP_REG_DPU, hmoe_pack_dpu_feature_mode_cfg(dpu),
                         HMOE_DPU_FEATURE_MODE_CFG);
    ops[55] = hmoe_npuop(HMOE_OP_REG_DPU, hmoe_pack_dpu_data_format(dpu),
                         HMOE_DPU_DATA_FORMAT);
    ops[56] = hmoe_npuop(HMOE_OP_REG_DPU, 0, HMOE_DPU_OFFSET_PEND);
    ops[57] = hmoe_npuop(HMOE_OP_REG_DPU, dpu->dst_base_addr, HMOE_DPU_DST_BASE_ADD);
    ops[58] = hmoe_npuop(HMOE_OP_REG_DPU, (dpu->dst_surf_stride & 0x0FFFFFFF) << 4,
                         HMOE_DPU_DST_SURF_STRIDE);
    ops[59] = hmoe_npuop(HMOE_OP_REG_DPU, dpu->width & 0x1FFF, HMOE_DPU_DATA_CUBE_WIDTH);
    ops[60] = hmoe_npuop(HMOE_OP_REG_DPU, dpu->height & 0x1FFF, HMOE_DPU_DATA_CUBE_HEIGHT);
    ops[61] = hmoe_npuop(HMOE_OP_REG_DPU, 0, HMOE_DPU_DATA_CUBE_NOTCH);
    ops[62] = hmoe_npuop(HMOE_OP_REG_DPU, hmoe_pack_dpu_data_cube_channel(dpu),
                         HMOE_DPU_DATA_CUBE_CHANNEL);
    ops[63] = hmoe_npuop(HMOE_OP_REG_DPU, HMOE_DPU_BS_BYPASS_ALL, HMOE_DPU_BS_CFG);
    ops[64] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4044);
    ops[65] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4048);
    ops[66] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x404C);
    ops[67] = hmoe_npuop(HMOE_OP_REG_DPU, hmoe_pack_dpu_bs_ow_cfg(dpu), HMOE_DPU_BS_OW_CFG);
    ops[68] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4054);
    ops[69] = hmoe_npuop(HMOE_OP_REG_DPU, dpu->channel_wdma & 0x1FFF, HMOE_DPU_WDMA_SIZE_0);
    ops[70] = hmoe_npuop(HMOE_OP_REG_DPU, hmoe_pack_dpu_wdma_size1(dpu), HMOE_DPU_WDMA_SIZE_1);
    ops[71] = hmoe_npuop(HMOE_OP_REG_DPU, HMOE_DPU_BS_BYPASS_ALL, HMOE_DPU_BN_CFG);
    ops[72] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4064);
    ops[73] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4068);
    ops[74] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x406C);
    ops[75] = hmoe_npuop(HMOE_OP_REG_DPU, HMOE_DPU_EW_BYPASS_ALL, HMOE_DPU_EW_CFG);
    ops[76] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4074);
    ops[77] = hmoe_npuop(HMOE_OP_REG_DPU, 1, HMOE_DPU_EW_CVT_SCALE_VALUE);
    ops[78] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x407C);
    ops[79] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4080);
    ops[80] = hmoe_npuop(HMOE_OP_REG_DPU, 1, HMOE_DPU_OUT_CVT_SCALE); /* scale=1, no fp32→16 */
    ops[81] = hmoe_npuop(HMOE_OP_REG_DPU, 0, 0x4088);
    for (u32 j = 0; j < 8; ++j)
        ops[82 + j] = hmoe_npuop(HMOE_OP_REG_DPU, 0, HMOE_DPU_EW_OP_VALUE_0 + j * 4);
    ops[90] = hmoe_npuop(HMOE_OP_REG_DPU, (dpu->surf_add & 0x0FFFFFFF) << 4,
                         HMOE_DPU_SURFACE_ADD);
    ops[91] = hmoe_npuop(HMOE_OP_REG_DPU, 0, HMOE_DPU_40C4);
    for (u32 l = 0; l < 12; ++l)
        ops[92 + l] = hmoe_npuop(HMOE_OP_REG_DPU, 0, HMOE_DPU_LUT_ACCESS_CFG + l * 4);

    /* ── PC trailer (ops[104..107]; slots 108..111 stay zero) ── */
    ops[104] = hmoe_npuop(HMOE_OP_NONE, 0, 0);
    ops[105] = hmoe_npuop(HMOE_OP_REG_PC, 0, HMOE_PC_REGISTER_AMOUNTS);
    ops[106] = hmoe_npuop(HMOE_OP_40, 0, 0);
    ops[107] = hmoe_npuop(HMOE_OP_ENABLE,
                          HMOE_PC_ENABLE_DPU | HMOE_PC_ENABLE_CNA | HMOE_PC_ENABLE,
                          HMOE_PC_OPERATION_ENABLE);
}

/* ===========================================================================
 * Geometry planner + task splitter
 * =========================================================================*/

typedef enum {
    HMOE_MM_INT8 = 0, /* W8A8: int8 acts × int8 weights → int32 (mode 2)   */
    HMOE_MM_INT4 = 1, /* W4A4: int4-packed acts × int4 weights → int32
                       * (type-10 capture contract; proc=6, in=6, qd_en=1) */
} hmoe_mm_mode_t;

typedef struct {
    u32 m, k, n;          /* matmul shape: [M,K] × [K,N] → [M,N]          */
    hmoe_mm_mode_t mode;
    u32 input_iova;       /* M×K activation tile (int4-packed for INT4)   */
    u32 weight_iova;      /* TILED weights, 32-aligned rows               */
    u32 output_iova;      /* int32 accumulators, [N][M] flat              */
    u32 clip_truncate;    /* accumulator shift (0 for selftest-scale sums) */
} hmoe_matmul_req_t;

#define HMOE_MM_MAX_TASK_ROWS 8192u /* 13-bit DPU channel ceiling          */
#define HMOE_MM_ROW_ALIGN     32u   /* TILED weight slice contiguity       */

static u32 hmoe_mm_weight_bytes_per_kernel(const hmoe_matmul_req_t *r, u32 k_chunk)
{
    return r->mode == HMOE_MM_INT4 ? k_chunk / 2 : k_chunk;
}

/* Fill the three descriptors for one task (n_rows ≤ 8192, 32-aligned).
 * Returns 0, or negative on a geometry violation the caller must fix
 * (feature tile > 11 banks, weight kernel > 1 bank, 13-bit overflow). */
static int hmoe_matmul_plan_task(const hmoe_matmul_req_t *r, u32 n_rows,
                                 u32 input_iova, u32 weight_iova, u32 output_iova,
                                 hmoe_cna_desc_t *cna, hmoe_core_desc_t *core,
                                 hmoe_dpu_desc_t *dpu)
{
    const u32 in_prec = r->mode == HMOE_MM_INT4 ? HMOE_PREC_INT4 : HMOE_PREC_INT8;
    const u32 wbk = hmoe_mm_weight_bytes_per_kernel(r, r->k);
    if (wbk > HMOE_CBUF_BANK_SIZE || wbk == 0)
        return -2; /* K-chunk needed (not implemented: K=1536 never hits it) */
    if (n_rows > HMOE_MM_MAX_TASK_ROWS || (n_rows % HMOE_MM_ROW_ALIGN) != 0)
        return -3;

    /* Feature tile bytes: int4 packs two activations per byte. */
    const u32 fd_bytes = r->m * (r->mode == HMOE_MM_INT4 ? r->k / 2 : r->k);
    const u32 fd_banks = (fd_bytes + HMOE_CBUF_BANK_SIZE - 1) / HMOE_CBUF_BANK_SIZE;
    if (fd_banks > HMOE_CBUF_BANKS - 1)
        return -1;

    cna->proc_precision = in_prec;
    cna->in_precision = in_prec;
    cna->conv_mode = 0;
    cna->kernel_groups = 0;
    cna->feature_grains = r->m + 1;
    cna->conv_y_stride = 1;
    cna->conv_x_stride = 1;
    cna->datain_width = 1;
    cna->datain_height = r->m;
    cna->datain_channel = r->k;
    cna->dataout_width = 1;
    cna->dataout_atomics = r->m; /* dataout_width(1) × dataout_height(m) */
    cna->weight_width = 1;
    cna->weight_height = 1;
    cna->weight_kernels = n_rows;
    cna->weight_bytes_per_kernel = wbk;
    cna->weight_bytes = wbk * n_rows;
    cna->weight_bank = HMOE_CBUF_BANKS - fd_banks;
    cna->data_bank = fd_banks;
    /* Vendor-proven CBUF entry law: packed feature bytes / 64 (int4 type-10
     * captures: K=2048→16, K=768→6, K=8192→64 at M=1; the int8 M=1 blobs use
     * the same law, W*C/64). For M>1 we generalise "feature bytes" over all
     * M rows (int4 M=4 K=1536 → 48, int8 M=4 → 96) — capture-unverified for
     * M>1, the batched-prefill tier gates it on-board. */
    cna->data_entries = (fd_bytes + 63) / 64;
    cna->data_sign = 1;
    cna->weight_burst_len = 0xF;
    cna->data_burst_len = 0xF;
    cna->line_stride = 4; /* datain_width × 4 */
    {
        /* Vendor surf-stride quirk: line_stride×(H/4 − 1), negative +1.
         * M=4 → 0; M=1 → −3 stored as 0x0FFFFFFD (capture-verified). */
        s32 s = (s32)cna->line_stride * ((s32)(r->m / 4) - 1);
        cna->surf_stride = s < 0 ? s + 1 : s;
    }
    cna->dma_width = 1;
    cna->dma_height = r->m;
    cna->dma_channel = r->k;
    cna->feature_base_addr = input_iova;
    cna->decompress_addr0 = weight_iova;

    core->proc_precision = in_prec;
    core->qd_en = r->mode == HMOE_MM_INT4 ? 1 : 0;
    core->dataout_height = r->m - 1;
    core->dataout_width = 0;
    core->dataout_channel = n_rows - 1;
    core->clip_truncate = r->clip_truncate;

    dpu->burst_len = 0xF;
    dpu->conv_mode = 0;
    dpu->output_mode = 2;
    dpu->flying_mode = 0;
    dpu->out_precision = HMOE_PREC_INT32; /* flat-i32 readback contract */
    dpu->in_precision = in_prec;
    dpu->proc_precision = in_prec;
    dpu->dst_base_addr = output_iova;
    dpu->dst_surf_stride = r->m; /* dataout_height(m) × dataout_width(1) */
    dpu->width = 0;
    dpu->height = r->m - 1;
    dpu->channel = n_rows - 1;
    dpu->size_e = 7; /* int32 board-swept value */
    dpu->channel_wdma = n_rows - 1;
    dpu->height_wdma = r->m - 1;
    dpu->width_wdma = 0;
    dpu->surf_add = r->m * 8; /* dst_surf_stride × 8 (int32 surf convention) */
    return 0;
}

/* Generate the full multi-task program for req into `ops` (capacity
 * max_slots). Tasks are concatenated 112-slot programs; the scheduler
 * submits them as one grouped job (PC_TASK_NUMBER = n_tasks).
 * Output tile per task: [n_rows][M] int32 at
 * output_iova + task_row_start × M × 4.
 * Returns task count, or negative on a geometry violation. */
int hmoe_gen_matmul(const hmoe_matmul_req_t *req, u64 *ops, u32 max_slots)
{
    const u32 wbk = hmoe_mm_weight_bytes_per_kernel(req, req->k);

    /* Balanced task split: n_tasks = ceil(N / 8192), rows = 32-aligned
     * ceil(N / n_tasks). For N = 8960 this gives 2 × 4480 — halving the
     * per-task critical path vs the naive 8192 + 768 split (the 768-row
     * straggler task would idle two NPU cores in a grouped submit). The
     * final task takes the (possibly short, 32-misaligned) remainder. */
    u32 n_tasks = (req->n + HMOE_MM_MAX_TASK_ROWS - 1) / HMOE_MM_MAX_TASK_ROWS;
    u32 rows_balanced =
        ((req->n + n_tasks - 1) / n_tasks + HMOE_MM_ROW_ALIGN - 1) &
        ~(HMOE_MM_ROW_ALIGN - 1);

    u32 n_done = 0, task = 0;
    while (n_done < req->n) {
        u32 rows = req->n - n_done;
        if (rows > rows_balanced)
            rows = rows_balanced;
        if ((task + 1) * HMOE_REGCMD_SLOTS > max_slots)
            return -4;

        hmoe_cna_desc_t cna;
        hmoe_core_desc_t core;
        hmoe_dpu_desc_t dpu;
        int rc = hmoe_matmul_plan_task(
            req, rows, req->input_iova, req->weight_iova + (u64)n_done * wbk,
            req->output_iova + (u64)n_done * req->m * 4, &cna, &core, &dpu);
        if (rc)
            return rc;

        u64 *slot = ops + (usize)task * HMOE_REGCMD_SLOTS;
        for (u32 i = 0; i < HMOE_REGCMD_SLOTS; ++i)
            slot[i] = 0;
        hmoe_emit_task(slot, &cna, &core, &dpu);

        n_done += rows;
        ++task;
    }
    return (int)task;
}

/* Introspection helper (host tests): value of the last op writing `reg`. */
int hmoe_regcmd_reg_value(const u64 *ops, u32 n_slots, u16 reg, u32 *out)
{
    int found = 0;
    for (u32 i = 0; i < n_slots; ++i) {
        if (hmoe_npuop_reg(ops[i]) == reg) {
            *out = hmoe_npuop_value(ops[i]);
            found = 1;
        }
    }
    return found;
}
