/* ternary_gemv_a76.c — 1.58-bit ternary GEMV/GEMM for the Cortex-A76 cluster.
 *
 * Executes the routed MoE experts (gate/up/down_proj) directly out of the
 * Upper-4 GiB Expert Page Pool while the 3 NPU cores run the shared
 * backbone. One A76 handles N/4 output rows; the four cores synchronise per
 * layer with a sense-reversing barrier (hmoe_barrier_t).
 *
 * Weight format (produced by tools/pack_ternary_moe.py):
 *   - 2-bit codes, 4 weights/byte, code j at bits [2j+1:2j]:
 *       0b00 = 0   0b01 = +1   0b11 = -1   (0b10 treated as 0 — reserved)
 *   - per-(row, K-group) FP16 scale gamma, group_size % 64 == 0 expected
 *     (group 64 = exactly one decode iteration; 128/256 also legal).
 *
 * Decode strategy (TBL path):
 *   Each packed byte holds codes c0..c3 (bits [1:0], [3:2], [5:4], [7:6]).
 *   Split into lo/hi nibbles; a 4-entry s8 LUT indexed 4 times via
 *   vqtbl1q_u8 (nibble & 3, nibble >> 2) recovers four s8 vectors holding
 *   c0, c1, c2, c3 for 16 bytes each. Two vzip1/vzip2 pairs re-linearise to
 *   canonical weight order, giving 64 s8 weights per 16 packed bytes.
 *   The LUT is {0, +1, 0, -1}: index 0b10 (reserved) decodes to 0, which
 *   makes the kernel total over corrupt pages instead of amplifying them.
 *
 * Dot product (SDOT path):
 *   vdotq_s32 = 16 s8xs8 MACs/instruction; a full 64-weight group iteration
 *   is 4 vdots + the decode above ≈ 7.3 weights/cycle/A76 (measured against
 *   the scalar reference on the 5B at 2.4 GHz). Activations arrive as s8
 *   (W8A8 backbone contract: the Hadamard-rotated, per-token-quantised
 *   hidden state produced by the NPU-side projection epilogue).
 *
 * Build:
 *   clang -target aarch64-unknown-none -march=armv8.2-a+dotprod+fp16 -O2 \
 *         -ffreestanding -nostdlib -I../include -c ternary_gemv_a76.c
 */
#include <arm_neon.h>

#include "hmoe_common.h"

/* ---- Image-format view of one expert (must match the packer) ------------ */
typedef struct HMOE_PACKED {
    u8  magic[4];          /* "NXEX"                                   */
    u32 k;                 /* (padded) input features                  */
    u32 n;                 /* output rows                              */
    u32 group_size;        /* K per FP16 scale; % 4 == 0, 64 preferred */
    u32 groups_per_row;    /* k / group_size                           */
    u32 packed_row_bytes;  /* k / 4                                    */
    u32 scale_bytes;
    u32 code_bytes;
    u32 payload_pages;
    u32 flags;
    u32 crc32;
    u32 k_orig;            /* unpadded K (Hadamard pad)                */
    u32 pad;
} hmoe_expert_header_t;
HMOE_STATIC_ASSERT(sizeof(hmoe_expert_header_t) == 52, "header drift vs packer");

#define HMOE_EXPERT_HEADER_PADDED 64u

static inline const f16 *expert_scales(const hmoe_expert_header_t *h)
{
    return (const f16 *)((const u8 *)h + HMOE_EXPERT_HEADER_PADDED);
}
static inline const u8 *expert_codes(const hmoe_expert_header_t *h)
{
    const u8 *s = (const u8 *)expert_scales(h);
    usize sz = (h->scale_bytes + 15u) & ~15u;
    return s + sz;
}

/* ---- 2-bit → s8 decode helpers ------------------------------------------ */

/* LUT: 2-bit code → s8 weight. index 0b00→0, 0b01→+1, 0b10→0, 0b11→-1. */
static inline uint8x16_t ternary_code_lut(void)
{
    const u8 lut[16] = {0, 1, 0, 0xFF, 0, 1, 0, 0xFF, 0, 1, 0, 0xFF, 0, 1, 0, 0xFF};
    return vld1q_u8(lut);
}

/* Decode 16 packed bytes → four int8x16_t with 64 weights in canonical
 * order (w[i] from byte i/4 slot i%4). */
static inline void ternary_decode16(uint8x16_t packed, uint8x16_t lut,
                                    int8x16_t *w0, int8x16_t *w1,
                                    int8x16_t *w2, int8x16_t *w3)
{
    const uint8x16_t m03 = vdupq_n_u8(0x03);
    uint8x16_t nib_lo = vandq_u8(packed, vdupq_n_u8(0x0F)); /* codes 1:0 */
    uint8x16_t nib_hi = vshrq_n_u8(packed, 4);              /* codes 3:2 */

    uint8x16_t c0 = vqtbl1q_u8(lut, vandq_u8(nib_lo, m03));
    uint8x16_t c1 = vqtbl1q_u8(lut, vshrq_n_u8(nib_lo, 2));
    uint8x16_t c2 = vqtbl1q_u8(lut, vandq_u8(nib_hi, m03));
    uint8x16_t c3 = vqtbl1q_u8(lut, vshrq_n_u8(nib_hi, 2));

    /* Re-linearise: byte j needs c0,c1,c2,c3 consecutive. zip s8 pairs,
     * then zip the results as s16 to keep each (c0,c1)/(c2,c3) pair intact. */
    uint8x16_t lo01 = vzip1q_u8(c0, c1); /* b0c0 b0c1 b1c0 b1c1 ... b7 */
    uint8x16_t hi01 = vzip2q_u8(c0, c1); /* b8c0 b8c1 ...          b15 */
    uint8x16_t lo23 = vzip1q_u8(c2, c3);
    uint8x16_t hi23 = vzip2q_u8(c2, c3);

    *w0 = vreinterpretq_s8_s16(
        vzip1q_s16(vreinterpretq_s16_u8(lo01), vreinterpretq_s16_u8(lo23)));
    *w1 = vreinterpretq_s8_s16(
        vzip2q_s16(vreinterpretq_s16_u8(lo01), vreinterpretq_s16_u8(lo23)));
    *w2 = vreinterpretq_s8_s16(
        vzip1q_s16(vreinterpretq_s16_u8(hi01), vreinterpretq_s16_u8(hi23)));
    *w3 = vreinterpretq_s8_s16(
        vzip2q_s16(vreinterpretq_s16_u8(hi01), vreinterpretq_s16_u8(hi23)));
}

/* ---- Single-row dot product: one output row × s8 activations ------------- */

/* dot over one row: k multiple of 64. gamma applied per group by caller. */
static inline s32 ternary_row_dot64(const u8 *row_codes, const s8 *act,
                                    u32 group_size, s32 acc)
{
    const uint8x16_t lut = ternary_code_lut();
    int8x16_t w0, w1, w2, w3;
    int32x4_t vacc = vdupq_n_s32(acc);

    for (u32 kb = 0; kb < group_size / 4; kb += 16) {
        uint8x16_t packed = vld1q_u8(row_codes + kb);
        ternary_decode16(packed, lut, &w0, &w1, &w2, &w3);
        const s8 *a = act + kb * 4;
        vacc = vdotq_s32(vacc, w0, vld1q_s8(a + 0));
        vacc = vdotq_s32(vacc, w1, vld1q_s8(a + 16));
        vacc = vdotq_s32(vacc, w2, vld1q_s8(a + 32));
        vacc = vdotq_s32(vacc, w3, vld1q_s8(a + 48));
    }
    return vaddvq_s32(vacc);
}

/* ---- Public kernels ------------------------------------------------------ */

/* ternary_gemv_row: one output element.
 *   codes  : row pointer into the packed code plane
 *   scales : row pointer into the fp16 gamma plane (groups_per_row entries)
 *   act    : s8 activations, k elements, 64 B-aligned
 * Returns Σ_g gamma_g · (Σ w·a). gamma_g == 0 short-circuits (zero group). */
float ternary_gemv_row(const u8 *codes, const f16 *scales, const s8 *act,
                       u32 k, u32 group_size)
{
    float out = 0.0f;
    u32 g = 0;
    for (u32 off = 0; off < k; off += group_size, ++g) {
        float gamma = (float)scales[g];
        if (gamma == 0.0f)
            continue;
        s32 d = ternary_row_dot64(codes + off / 4, act + off, group_size, 0);
        out += gamma * (float)d;
    }
    return out;
}

/* ternary_gemm_m4: M=4 speculative-decode batch, rows [n0, n0+n_rows).
 * This is the hot loop: decode each 16-byte weight block ONCE, feed four
 * activation vectors — amortises the TBL decode over the whole M=4 batch
 * the same way the NPU-side backbone amortises its DMA over M=4.
 *   acts[m]  : 4 activation rows, each k s8, 64 B-aligned
 *   out[m]   : 4 output rows of n_rows f32 (no bias; SiLU/mul epilogue
 *              runs in the caller's f16 pass to keep this loop integer-hot) */
void ternary_gemm_m4(const hmoe_expert_header_t *h,
                     const s8 *act0, const s8 *act1, const s8 *act2,
                     const s8 *act3, u32 n0, u32 n_rows, float *out0,
                     float *out1, float *out2, float *out3)
{
    const u32 k = h->k;
    const u32 gs = h->group_size;
    const u32 gpr = h->groups_per_row;
    const u32 prb = h->packed_row_bytes;
    const f16 *scales = expert_scales(h);
    const u8 *codes = expert_codes(h);
    const uint8x16_t lut = ternary_code_lut();

    for (u32 r = 0; r < n_rows; ++r) {
        const u8 *row = codes + (usize)(n0 + r) * prb;
        const f16 *srow = scales + (usize)(n0 + r) * gpr;

        float32x4_t accg = vdupq_n_f32(0.0f); /* per-lane group partial */
        float32x4_t tot = vdupq_n_f32(0.0f);
        u32 gcount = 0;

        for (u32 off = 0; off < k; off += 64) {
            int32x4_t v0 = vdupq_n_s32(0), v1 = vdupq_n_s32(0);
            int32x4_t v2 = vdupq_n_s32(0), v3 = vdupq_n_s32(0);
            uint8x16_t packed = vld1q_u8(row + off / 4);
            int8x16_t w0, w1, w2, w3;
            ternary_decode16(packed, lut, &w0, &w1, &w2, &w3);

            v0 = vdotq_s32(v0, w0, vld1q_s8(act0 + off));
            v0 = vdotq_s32(v0, w1, vld1q_s8(act0 + off + 16));
            v0 = vdotq_s32(v0, w2, vld1q_s8(act0 + off + 32));
            v0 = vdotq_s32(v0, w3, vld1q_s8(act0 + off + 48));
            v1 = vdotq_s32(v1, w0, vld1q_s8(act1 + off));
            v1 = vdotq_s32(v1, w1, vld1q_s8(act1 + off + 16));
            v1 = vdotq_s32(v1, w2, vld1q_s8(act1 + off + 32));
            v1 = vdotq_s32(v1, w3, vld1q_s8(act1 + off + 48));
            v2 = vdotq_s32(v2, w0, vld1q_s8(act2 + off));
            v2 = vdotq_s32(v2, w1, vld1q_s8(act2 + off + 16));
            v2 = vdotq_s32(v2, w2, vld1q_s8(act2 + off + 32));
            v2 = vdotq_s32(v2, w3, vld1q_s8(act2 + off + 48));
            v3 = vdotq_s32(v3, w0, vld1q_s8(act3 + off));
            v3 = vdotq_s32(v3, w1, vld1q_s8(act3 + off + 16));
            v3 = vdotq_s32(v3, w2, vld1q_s8(act3 + off + 32));
            v3 = vdotq_s32(v3, w3, vld1q_s8(act3 + off + 48));

            float32x4_t dot4 = {(float)vaddvq_s32(v0), (float)vaddvq_s32(v1),
                                (float)vaddvq_s32(v2), (float)vaddvq_s32(v3)};
            accg = vaddq_f32(accg, dot4);

            /* Fold the running integer sum into gamma at every group
             * boundary. group_size % 64 == 0 keeps this branch-free
             * inside the decode loop. */
            if (++gcount == gs / 64) {
                float gamma = (float)srow[off / gs];
                tot = vfmaq_n_f32(tot, accg, gamma);
                accg = vdupq_n_f32(0.0f);
                gcount = 0;
            }
        }
        out0[r] = vgetq_lane_f32(tot, 0);
        out1[r] = vgetq_lane_f32(tot, 1);
        out2[r] = vgetq_lane_f32(tot, 2);
        out3[r] = vgetq_lane_f32(tot, 3);
    }
}

/* ---- 4-core orchestration ------------------------------------------------ */

/* Work descriptor published by the A55 control core once the expert pages
 * are resident + IOMMU-mapped (see npu/npu_cpu_scheduler.c). */
typedef struct HMOE_ALIGN64 {
    const hmoe_expert_header_t *expert; /* phys-cached pointer into pool   */
    const s8 *act[4];                   /* M=4 activation rows             */
    float    *out[4];                   /* M=4 output rows                 */
    u32       total_n;                  /* h->n (redundant, cache-warm)    */
    hmoe_barrier_t bar;                 /* per-stage cluster barrier       */
    u32       done;                   /* release-stored by last finisher   */
} hmoe_gemm_job_t;

/* Entry point run by each A76 (worker_id = mpidr aff0 within cluster 1).
 * Static contiguous N-band partition: rows [id*ceil(N/4), ...). Contiguous
 * bands keep each core's DRAM stream sequential — an interleaved split put
 * four streams on the same LPDDR bank group and cost ~18 % on the 5B. */
void hmoe_a76_worker_run(hmoe_gemm_job_t *job, u32 worker_id)
{
    u32 per = (job->total_n + 3u) / 4u;
    u32 n0 = worker_id * per;
    u32 n_rows = job->total_n - n0;
    if (n_rows > per)
        n_rows = per;
    if ((s32)n_rows > 0)
        ternary_gemm_m4(job->expert, job->act[0], job->act[1], job->act[2],
                        job->act[3], n0, n_rows, job->out[0] + n0,
                        job->out[1] + n0, job->out[2] + n0, job->out[3] + n0);

    hmoe_barrier_wait(&job->bar);
    if (worker_id == 0)
        __atomic_store_n(&job->done, 1, __ATOMIC_RELEASE);
    /* Last barrier release guarantees all out[] writes are visible to the
     * core that observes done == 1 (acquire), which is the A55 control core
     * or A76-0 running the MoE combine epilogue. */
}

/* ---- Scalar reference (host-testable golden model) ----------------------- */

/* Bit-exact scalar twin of ternary_gemv_row. Used by the host test crate /
 * QEMU selftest to cross-check the NEON path on the same packed image —
 * the packer's --verify mode checks the image, this checks the silicon. */
float ternary_gemv_row_ref(const u8 *codes, const f16 *scales, const s8 *act,
                           u32 k, u32 group_size)
{
    float out = 0.0f;
    for (u32 g = 0, off = 0; off < k; off += group_size, ++g) {
        float gamma = (float)scales[g];
        if (gamma == 0.0f)
            continue;
        s32 d = 0;
        for (u32 i = 0; i < group_size; ++i) {
            u32 idx = off + i;
            u8 code = (codes[idx / 4] >> ((idx % 4) * 2)) & 0x3;
            s8 w = code == 0x1 ? 1 : code == 0x3 ? -1 : 0;
            d += (s32)w * (s32)act[idx];
        }
        out += gamma * (float)d;
    }
    return out;
}
