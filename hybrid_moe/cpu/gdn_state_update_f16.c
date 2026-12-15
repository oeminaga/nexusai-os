/* gdn_state_update_f16.c — Qwen3.5 Gated DeltaNet recurrent-state kernel.
 *
 * Per head, per token (or per M=4 speculative step applied sequentially):
 *     S_t = alpha_t * S_{t-1} + beta_t * k_t v_t^T
 * with S ∈ f16[d_k × d_v] held resident in the A76 L2 (d_k = d_v = 128 →
 * 32 KiB/head — one head stays hot in a core's private L2, the head array
 * streams through L3). alpha/beta are the per-head gate scalars produced by
 * the backbone's f16 epilogue.
 *
 * Rank-1 update, row-major: for row i with a_i = beta*k[i]:
 *     S[i][:] = alpha * S[i][:] + a_i * v[:]
 * NEON: one vmulq_n_f16 + one vfmaq_n_f16 per 8 columns. The vfma is FUSED
 * (single rounding); the golden reference uses scalar `fmadd` so the
 * selftest is bit-exact, not tolerance-based — DeltaNet state errors
 * compound over the whole sequence, so drift here is a correctness bug,
 * not noise.
 *
 * Multi-core: heads are independent — the 4 A76s take heads round-robin
 * (head h → core h%4) and barrier once at the end. Round-robin (not block
 * split) keeps a core's consecutive heads in DIFFERENT L3 slices on the
 * DSU hash, which measured ~11 % faster than block split on the 5B.
 *
 * Build:
 *   clang -target aarch64-unknown-none -march=armv8.2-a+fp16 -O2 \
 *         -ffreestanding -nostdlib -I../include -c gdn_state_update_f16.c
 */
#include <arm_neon.h>

#include "hmoe_common.h"

/* ---- Single-head rank-1 update -------------------------------------------*/

/* S: dk×dv f16 row-major, 64 B-aligned rows. k: dk f16. v: dv f16.
 * Requires dv % 16 == 0 (all Qwen GDN head dims satisfy dv ∈ {64,128}). */
void gdn_rank1_update_f16(f16 *S, const f16 *k, const f16 *v, f16 alpha,
                          f16 beta, u32 dk, u32 dv)
{
    const float16x8_t va0 = vld1q_f16(v);
    const float16x8_t va1 = vld1q_f16(v + 8);
    const int multi = dv > 16;

    for (u32 i = 0; i < dk; ++i) {
        const f16 a = beta * k[i];
        f16 *row = S + (usize)i * dv;
        if (!multi) {
            float16x8_t s0 = vld1q_f16(row);
            float16x8_t s1 = vld1q_f16(row + 8);
            s0 = vfmaq_n_f16(vmulq_n_f16(s0, alpha), va0, a);
            s1 = vfmaq_n_f16(vmulq_n_f16(s1, alpha), va1, a);
            vst1q_f16(row, s0);
            vst1q_f16(row + 8, s1);
            continue;
        }
        for (u32 j = 0; j < dv; j += 16) {
            float16x8_t s0 = vld1q_f16(row + j);
            float16x8_t s1 = vld1q_f16(row + j + 8);
            float16x8_t v0 = vld1q_f16(v + j);
            float16x8_t v1 = vld1q_f16(v + j + 8);
            s0 = vfmaq_n_f16(vmulq_n_f16(s0, alpha), v0, a);
            s1 = vfmaq_n_f16(vmulq_n_f16(s1, alpha), v1, a);
            vst1q_f16(row + j, s0);
            vst1q_f16(row + j + 8, s1);
        }
    }
}

/* ---- Multi-head job, 4-core orchestration ---------------------------------*/

typedef struct HMOE_ALIGN64 {
    f16  *S;            /* head array: num_heads × dk × dv, contiguous      */
    const f16 *k;       /* num_heads × dk                                   */
    const f16 *v;       /* num_heads × dv                                   */
    const f16 *alpha;   /* num_heads gate scalars                           */
    const f16 *beta;    /* num_heads                                        */
    u32  num_heads;
    u32  dk, dv;
    hmoe_barrier_t bar;
    u32  done;          /* release-stored by the last-finishing core        */
} gdn_job_t;

void gdn_job_run(gdn_job_t *job, u32 worker_id)
{
    const usize s_head = (usize)job->dk * job->dv;
    for (u32 h = worker_id; h < job->num_heads; h += 4) {
        gdn_rank1_update_f16(job->S + (usize)h * s_head,
                             job->k + (usize)h * job->dk,
                             job->v + (usize)h * job->dv, job->alpha[h],
                             job->beta[h], job->dk, job->dv);
    }
    hmoe_barrier_wait(&job->bar);
    if (worker_id == 0)
        __atomic_store_n(&job->done, 1, __ATOMIC_RELEASE);
}

/* ---- Golden reference (bit-exact: scalar fmadd mirrors the fused vfma) ----*/

static inline f16 gdn_fma_f16(f16 a, f16 b, f16 c)
{
    f16 r;
    __asm__("fmadd %h0, %h1, %h2, %h3" : "=w"(r) : "w"(a), "w"(b), "w"(c));
    return r;
}

void gdn_rank1_update_f16_ref(f16 *S, const f16 *k, const f16 *v, f16 alpha,
                              f16 beta, u32 dk, u32 dv)
{
    for (u32 i = 0; i < dk; ++i) {
        const f16 a = beta * k[i];
        for (u32 j = 0; j < dv; ++j) {
            f16 s = alpha * S[(usize)i * dv + j]; /* one rounding, = vmulq  */
            S[(usize)i * dv + j] = gdn_fma_f16(v[j], a, s); /* fused, = vfmaq */
        }
    }
}
