/* rga_clut_expand.c — RGA color-palette CLUT decompressor: packed 2-bit
 * ternary weights → 32-bit staging pixels → INT8 NPU tile, asynchronously.
 *
 * Engine: the palette-capable RGA at 0xFDB80000. NOTE ON NAMING: the board
 * documentation (src/drivers/rga_rk3588.rs, design spec
 * docs/superpowers/specs/2026-06-15-rga2-fill-accelerator-design.md)
 * identifies 0xFDB80000 as **RGA2** (rga2e) — RGA3 has no color-fill and a
 * different command interface. The CLUT/palette mode below is an
 * RGA2-class feature (vendor rga2_reg_info.c RGA2_set_reg_color_palette),
 * so this driver targets the repo-proven slave-mode RGA2 register map.
 *
 * Pipeline per expert tile:
 *   1. rga_clut_init() once: UPDATE_PALETTE_TABLE (render_mode=3) DMA-loads
 *      a 256×u32 CLUT from lower RAM into the engine's palette SRAM.
 *      Entries (indexed by the 2-bit code, matching pack_ternary_moe.py):
 *        0b00 → 0x00000000 ( 0)   0b01 → 0x00000001 (+1)
 *        0b10 → 0x00000000 (reserved, decodes to 0 — same policy as the
 *        NEON LUT)  0b11 → 0x000000FF (−1, two's-complement byte)
 *   2. rga_clut_expand_submit(): COLOR_PALETTE (render_mode=1) BITBLT-style
 *      op: source = packed codes (fmt = palette_mode|0xC = 0xD for BPP2,
 *      CP_ENDAIN=1 little-endian → code c0 at bits[1:0], the packer's
 *      canonical order — NO repack needed), dst = 32-bit staging pixels
 *      (fmt 0x1, the repo-proven byte-container format), one pixel per
 *      weight. Non-blocking: the A55 control core kicks and comes back.
 *   3. hmoe_compact_u32_to_s8(): NEON gather of byte 0 of each staging word
 *      (vqtbl4q_u8, 64 B → 16 B) producing the INT8 tile the NPU consumes.
 *      Runs on an A76 while the RGA expands the NEXT chunk (double-buffer).
 *
 * HARD CONSTRAINT (RGA2 internal MMU is 32-bit): both the packed source
 * and the staging/tile buffers must be < 4 GiB PA. The Upper-4 GiB Expert
 * Page Pool is NOT directly reachable — the A55 NVMe core lands packed
 * pages into a lower-RAM bounce window (double-buffered, 2×2 MiB) for this
 * path. If the expert must stream straight from Upper RAM, use the A76
 * TBL/SDOT kernel (cpu/ternary_gemv_a76.c) — it needs no expansion at all
 * and is the faster route for Top-K ≤ 4 anyway. This RGA path wins when the
 * NPU itself consumes the expert (INT8 CBUF tiles) and the A76s are busy.
 *
 * Register programming follows the vendor rga2_reg_info.c palette recipe
 * and the repo's board-proven slave-mode kick sequence. HW-UNVERIFIED
 * fields are marked TRM-VERIFY.
 *
 * Build:
 *   clang -target aarch64-unknown-none -march=armv8.2-a -O2 -ffreestanding \
 *         -nostdlib -I../include -c rga_clut_expand.c
 */
#include <arm_neon.h>

#include "hmoe_common.h"

#define HMOE_RGA2_BASE 0xFDB80000UL

/* Register offsets — repo board-proven slave-mode map (rga_rk3588.rs) */
#define RGA_SYS_CTRL   0x000
#define RGA_STATUS     0x00C
#define RGA_INT        0x010
#define RGA_MMU_CTRL0  0x014
#define RGA_MODE_CTRL  0x100
#define RGA_SRC_INFO   0x104
#define RGA_SRC_BASE0  0x108
#define RGA_SRC_VIR_INFO 0x118
#define RGA_SRC_ACT_INFO 0x11C
#define RGA_SRC_X_FACTOR 0x120
#define RGA_SRC_Y_FACTOR 0x124
#define RGA_SRC_BG_COLOR 0x128
#define RGA_SRC_FG_COLOR 0x12C
#define RGA_DST_INFO   0x138
#define RGA_DST_BASE0  0x13C
#define RGA_DST_VIR_INFO 0x148
#define RGA_DST_ACT_INFO 0x14C
#define RGA_ALPHA_CTRL0 0x150
#define RGA_ALPHA_CTRL1 0x154
#define RGA_FADING_CTRL 0x158
#define RGA_MASK_BASE  0x168
#define RGA_MMU_CTRL1  0x16C

#define RGA_SYS_START     0x01
#define RGA_SYS_RESET     0x18
#define RGA_STATUS_BUSY   (1u << 0)
#define RGA_POLL_CAP      2000000u

/* MODE_CTRL render modes (vendor enum): palette table DMA + palette blit */
#define RGA_RENDER_COLOR_PALETTE        0x1
#define RGA_RENDER_UPDATE_PALETTE_TABLE 0x3

/* SRC_INFO: fmt field [3:0] = palette_mode | 0xC; palette_mode BPP2 = 1
 * (vendor: BPP1=0, BPP2=1, BPP4=2, BPP8=3) → fmt 0xD. CP_ENDAIN bit7 = 1
 * (little-endian code order: pixel 0 at bits[1:0], matching the packer;
 * TRM-VERIFY with a 16-code ramp pattern on board). */
#define RGA_SRC_INFO_PALETTE_2BPP ((0xDu) | (1u << 7))

/* DST_INFO: 32-bit byte-container format, repo-proven value 0x1. */
#define RGA_DST_INFO_STAGING 0x1

#define RGA_MAX_DIM 4096u /* per-axis engine limit (repo RGA2_MAX_DIM) */

/* ---- CLUT image (256×u32, lower RAM, 64 B-aligned) ------------------------*/

/* Only indices 0..3 are reachable for BPP2; the rest stay zeroed so a
 * corrupt source byte can never expand to a non-{-1,0,+1} byte. */
void hmoe_clut_build_ternary(u32 clut[256])
{
    for (u32 i = 0; i < 256; ++i)
        clut[i] = 0;
    clut[0] = 0x00000000; /* 0b00 →  0 */
    clut[1] = 0x00000001; /* 0b01 → +1 */
    clut[2] = 0x00000000; /* 0b10 → reserved → 0 */
    clut[3] = 0x000000FF; /* 0b11 → −1 */
}

/* ---- Pure register builders (host-testable) -------------------------------*/

typedef struct {
    u32 mode_ctrl;
    u32 mask_base;   /* LUT physical address */
    u32 fading_ctrl;
} hmoe_rga_lut_regs_t;

typedef struct {
    u32 mode_ctrl;
    u32 src_info;
    u32 src_base0;
    u32 src_vir_info;
    u32 src_act_info;
    u32 dst_info;
    u32 dst_base0;
    u32 dst_vir_info;
    u32 dst_act_info;
} hmoe_rga_expand_regs_t;

static inline hmoe_rga_lut_regs_t hmoe_rga_build_lut_regs(u32 lut_pa)
{
    hmoe_rga_lut_regs_t r;
    r.mode_ctrl = RGA_RENDER_UPDATE_PALETTE_TABLE;
    r.mask_base = lut_pa;
    /* vendor: FADING_CTRL = fading_g_value << 8 — palette-table upload
     * count encoding; 0 = full 256-entry table (TRM-VERIFY on board). */
    r.fading_ctrl = 0;
    return r;
}

/* One expand chunk: `width` codes per row (≤ 4096, multiple of 16 so the
 * packed row stride is 4-byte aligned), `rows` rows (≤ 4096).
 * src_stride_bytes = width/4 (2 bpp), staging row = width words. */
static inline hmoe_rga_expand_regs_t
hmoe_rga_build_expand_regs(u32 src_pa, u32 dst_pa, u32 width, u32 rows)
{
    hmoe_rga_expand_regs_t r;
    const u32 src_stride = ((width >> 2) + 3) & ~3u; /* align4(width/4) */
    r.mode_ctrl = RGA_RENDER_COLOR_PALETTE;
    r.src_info = RGA_SRC_INFO_PALETTE_2BPP;
    r.src_base0 = src_pa;
    r.src_vir_info = src_stride >> 2; /* vendor: stride in words */
    r.src_act_info = (width - 1) | ((rows - 1) << 16);
    r.dst_info = RGA_DST_INFO_STAGING;
    r.dst_base0 = dst_pa;
    r.dst_vir_info = width; /* words per staging row */
    r.dst_act_info = (width - 1) | ((rows - 1) << 16);
    return r;
}

/* ---- MMIO submit/poll (bare metal only) -----------------------------------*/

static void rga_w(u32 off, u32 v) { mmio_w(HMOE_RGA2_BASE + off, v); }
static u32 rga_r(u32 off) { return mmio_r(HMOE_RGA2_BASE + off); }

static int rga_wait_idle(void)
{
    u32 n = RGA_POLL_CAP;
    while (rga_r(RGA_STATUS) & RGA_STATUS_BUSY) {
        if (--n == 0) {
            rga_w(RGA_SYS_CTRL, RGA_SYS_RESET);
            return -1;
        }
        __asm__ volatile("yield" ::: "memory");
    }
    return 0;
}

static void rga_kick(void)
{
    rga_w(RGA_ALPHA_CTRL0, 0);
    rga_w(RGA_ALPHA_CTRL1, 0);
    rga_w(RGA_INT, 0); /* polling mode */
    dsb_sy();          /* descriptors + CLUT/source cache cleans visible */
    rga_w(RGA_SYS_CTRL, 0x00);
    rga_w(RGA_SYS_CTRL, RGA_SYS_START);
}

/* Load the 256-entry CLUT into the palette SRAM. Call once per boot (the
 * SRAM is not documented as persistent across PD_VDPU power cycles, so
 * re-issue after every RGA power-on). */
int rga_clut_init(u32 lut_pa)
{
    hmoe_rga_lut_regs_t r = hmoe_rga_build_lut_regs(lut_pa);
    if (rga_wait_idle())
        return -1;
    dcache_clean_poc((const void *)(usize)lut_pa, 256 * sizeof(u32));
    rga_w(RGA_MMU_CTRL0, 0); /* physical addressing, all channels */
    rga_w(RGA_MMU_CTRL1, 0);
    rga_w(RGA_MODE_CTRL, r.mode_ctrl);
    rga_w(RGA_MASK_BASE, r.mask_base);
    rga_w(RGA_FADING_CTRL, r.fading_ctrl);
    rga_kick();
    return rga_wait_idle();
}

/* Submit ONE expand chunk; non-blocking (the A55 comes back to poll).
 * Buffers must be < 4 GiB and the source cache-cleaned. */
int rga_clut_expand_submit(const hmoe_rga_expand_regs_t *r)
{
    if (rga_wait_idle())
        return -1;
    rga_w(RGA_MMU_CTRL0, 0);
    rga_w(RGA_MMU_CTRL1, 0);
    rga_w(RGA_MODE_CTRL, r->mode_ctrl);
    rga_w(RGA_SRC_INFO, r->src_info);
    rga_w(RGA_SRC_BASE0, r->src_base0);
    rga_w(RGA_SRC_VIR_INFO, r->src_vir_info);
    rga_w(RGA_SRC_ACT_INFO, r->src_act_info);
    rga_w(RGA_SRC_X_FACTOR, 0); /* no scaling: scale_mode = 0 */
    rga_w(RGA_SRC_Y_FACTOR, 0);
    rga_w(RGA_SRC_BG_COLOR, 0);
    rga_w(RGA_SRC_FG_COLOR, 0);
    rga_w(RGA_DST_INFO, r->dst_info);
    rga_w(RGA_DST_BASE0, r->dst_base0);
    rga_w(RGA_DST_VIR_INFO, r->dst_vir_info);
    rga_w(RGA_DST_ACT_INFO, r->dst_act_info);
    rga_kick();
    return 0;
}

/* Non-zero when the engine has finished the last submit. */
int rga_clut_expand_done(void)
{
    return !(rga_r(RGA_STATUS) & RGA_STATUS_BUSY);
}

/* Expand a full tile of `width × total_rows` codes (width ≤ 4096, mult of
 * 16), chunking rows at the 4096-per-op engine limit. Synchronous wrapper
 * over submit/poll for the bring-up path; the pipelined path calls
 * submit/done per chunk itself. Caller must dcache_inval_poc() the staging
 * buffer before the CPU-side compaction reads it. */
int rga_clut_expand_tile(u32 src_pa, u32 dst_pa, u32 width, u32 total_rows)
{
    const u32 src_stride = ((width >> 2) + 3) & ~3u;
    u32 done_rows = 0;
    while (done_rows < total_rows) {
        u32 rows = total_rows - done_rows;
        if (rows > RGA_MAX_DIM)
            rows = RGA_MAX_DIM;
        hmoe_rga_expand_regs_t r = hmoe_rga_build_expand_regs(
            src_pa + (u64)done_rows * src_stride,
            dst_pa + (u64)done_rows * width * 4, width, rows);
        int rc = rga_clut_expand_submit(&r);
        if (rc)
            return rc;
        while (!rga_clut_expand_done())
            __asm__ volatile("yield" ::: "memory");
        done_rows += rows;
    }
    return 0;
}

/* ---- EXPERIMENTAL Y4 path: 2bpp → 4-bit packed NPU tile, no compaction ----
 *
 * The RGA2e dst pipeline supports Y4 (4-bit grey, 2 pixels/byte) with a
 * 16-entry × 4-bit remap LUT (DST_Y4MAP_LUT0/1), and the vendor driver
 * programs the generic dst-info block for color_palette_mode too — so the
 * CLUT→Y4 composition is legal in the vendor programming model:
 *
 *   2-bit code → CLUT (32-bit pixel, high-nibble-tagged bytes, replicated
 *   across all 4 bytes so whichever channel feeds the Y4 stage is
 *   irrelevant) → Y4 LUT (index = pixel high nibble) → 4-bit signed weight
 *   packed 2 per byte.
 *
 * Output IS the NPU INT4 tile format (two's-complement: −1=0xF, 0=0x0,
 * +1=0x1) — this eliminates hmoe_compact_u32_to_s8 entirely and cuts
 * staging traffic 4× vs the u32 path (13.8 MB → 6.9 MB for a 1536×8960
 * expert).
 *
 * TRM-VERIFY (sweep with a 16-code ramp on first silicon):
 *   - which byte/nibble of the CLUT pixel indexes the Y4 LUT (assumed: the
 *     grey byte's high nibble — the replicated-nibble CLUT makes any
 *     single-byte pick work),
 *   - nibble order in the packed output byte (even pixel low or high?),
 *   - dst_vir_info units for the Y4 stride (assumed words, as raster).
 */
#define RGA_DST_INFO_Y4 ((0x8u) | (1u << 24) | (1u << 25)) /* fmt + YUV400_EN + Y4_EN */
#define RGA_DST_Y4MAP_LUT0 0x160 /* absolute (descriptor-relative 0x60) */
#define RGA_DST_Y4MAP_LUT1 0x164

/* CLUT for the Y4 path: each entry replicates a high-nibble-tagged byte
 * across all 4 pixel bytes. +1 → nibble 0x1, −1 → nibble 0xF, 0 → 0x0. */
void hmoe_clut_build_ternary_y4(u32 clut[256])
{
    for (u32 i = 0; i < 256; ++i)
        clut[i] = 0;
    clut[0] = 0x00000000; /* 0b00 →  0 → nibble 0x0 */
    clut[1] = 0x10101010; /* 0b01 → +1 → nibble 0x1 */
    clut[2] = 0x00000000; /* 0b10 reserved → 0 */
    clut[3] = 0xF0F0F0F0; /* 0b11 → −1 → nibble 0xF */
}

/* 16×4-bit Y4 remap LUT packed into the two hardware words: entry i at
 * bits [4i+3:4i] of LUT0 (i<8) / LUT1 (i≥8). Maps nibble → int4 weight. */
static inline void hmoe_y4_lut_build(u32 *lut0, u32 *lut1)
{
    *lut0 = 0x00000010; /* entry 0 → 0x0 (0), entry 1 → 0x1 (+1) */
    *lut1 = 0xF0000000; /* entry 15 → 0xF (−1) */
}

typedef struct {
    hmoe_rga_expand_regs_t base;
    u32 y4_lut0;
    u32 y4_lut1;
} hmoe_rga_expand_y4_regs_t;

/* Same geometry as the u32 builder, but dst is the packed Y4 tile:
 * row = width/2 bytes (width even — already guaranteed by mult-of-16). */
hmoe_rga_expand_y4_regs_t
hmoe_rga_build_expand_regs_y4(u32 src_pa, u32 dst_pa, u32 width, u32 rows)
{
    hmoe_rga_expand_y4_regs_t r;
    r.base = hmoe_rga_build_expand_regs(src_pa, dst_pa, width, rows);
    r.base.dst_info = RGA_DST_INFO_Y4;
    r.base.dst_vir_info = ((width / 2) + 3) >> 2; /* TRM-VERIFY: stride words */
    hmoe_y4_lut_build(&r.y4_lut0, &r.y4_lut1);
    return r;
}

/* Submit one Y4 expand chunk (non-blocking). Identical to the u32 submit
 * plus the two Y4 LUT registers. */
int rga_clut_expand_submit_y4(const hmoe_rga_expand_y4_regs_t *r)
{
    if (rga_wait_idle())
        return -1;
    rga_w(RGA_MMU_CTRL0, 0);
    rga_w(RGA_MMU_CTRL1, 0);
    rga_w(RGA_MODE_CTRL, r->base.mode_ctrl);
    rga_w(RGA_SRC_INFO, r->base.src_info);
    rga_w(RGA_SRC_BASE0, r->base.src_base0);
    rga_w(RGA_SRC_VIR_INFO, r->base.src_vir_info);
    rga_w(RGA_SRC_ACT_INFO, r->base.src_act_info);
    rga_w(RGA_SRC_X_FACTOR, 0);
    rga_w(RGA_SRC_Y_FACTOR, 0);
    rga_w(RGA_SRC_BG_COLOR, 0);
    rga_w(RGA_SRC_FG_COLOR, 0);
    rga_w(RGA_DST_INFO, r->base.dst_info);
    rga_w(RGA_DST_BASE0, r->base.dst_base0);
    rga_w(RGA_DST_VIR_INFO, r->base.dst_vir_info);
    rga_w(RGA_DST_ACT_INFO, r->base.dst_act_info);
    rga_w(RGA_DST_Y4MAP_LUT0, r->y4_lut0);
    rga_w(RGA_DST_Y4MAP_LUT1, r->y4_lut1);
    rga_kick();
    return 0;
}

/* ---- NEON compaction: 32-bit staging → s8 tile ----------------------------*/

/* Gather byte 0 of every u32 in `staging` into `out`: 64 staging bytes →
 * 16 output bytes per iteration via vqtbl4q_u8. n multiple of 16. */
void hmoe_compact_u32_to_s8(const u32 *staging, s8 *out, usize n)
{
    static const u8 idx[16] = {0, 4, 8, 12, 16, 20, 24, 28,
                               32, 36, 40, 44, 48, 52, 56, 60};
    const uint8x16_t vidx = vld1q_u8(idx);
    const u8 *s = (const u8 *)staging;
    for (usize i = 0; i < n; i += 16) {
        uint8x16x4_t w;
        w.val[0] = vld1q_u8(s + 0);
        w.val[1] = vld1q_u8(s + 16);
        w.val[2] = vld1q_u8(s + 32);
        w.val[3] = vld1q_u8(s + 48);
        vst1q_s8(out + i, vreinterpretq_s8_u8(vqtbl4q_u8(w, vidx)));
        s += 64;
    }
}
