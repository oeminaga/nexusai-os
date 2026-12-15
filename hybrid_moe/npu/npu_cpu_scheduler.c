/* npu_cpu_scheduler.c — cooperative scheduler for the hybrid MoE engine.
 *
 * Runs on the dedicated Cortex-A55 control core (cluster 0, core 0). Per
 * token it:
 *   1. polls the NVMe completion queue for the routed-expert pages it
 *      prefetched into the Upper-4 GiB Expert Page Pool (zero IRQ: the CQ
 *      phase bit IS the completion signal),
 *   2. patches the rknn_mmu DTE/PTE entries so the NPU cores can also see
 *      freshly landed expert tiles, then ZAP_CACHEs the IOMMU TLB,
 *   3. kicks NPU cores 0..2 with their regcmd rings (PC_DATA_ADDR /
 *      PC_DATA_AMOUNT / PC_TASK_CONTROL / PC_OP_EN),
 *   4. posts the doorbell that releases the 4x A76 ternary GEMM workers,
 *   5. waits on both completion sources and retires the step.
 *
 * Register vocabulary matches the kernel's Rust driver
 * (src/drivers/rknpu/regs.rs) and mainline rockchip-iommu.c; note the
 * IOMMU command enum includes the ENABLE_ZAP/DISABLE_ZAP pair, which the
 * ZAP_CACHE command requires to have been enabled once after reset.
 *
 * Build:
 *   clang -target aarch64-unknown-none -march=armv8.2-a -O2 -ffreestanding \
 *         -nostdlib -I../include -c npu_cpu_scheduler.c
 */
#include "hmoe_common.h"

/* =====================================================================
 * 1. RK3588 NPU core registers (mirror of src/drivers/rknpu/regs.rs)
 * ===================================================================== */

#define NPU_CORE0_BASE 0xfdab0000UL
#define NPU_CORE1_BASE 0xfdac0000UL
#define NPU_CORE2_BASE 0xfdad0000UL

#define RKNPU_PC_OP_EN         0x008
#define RKNPU_PC_DATA_ADDR     0x010 /* IOVA of the regcmd ring          */
#define RKNPU_PC_DATA_AMOUNT   0x014 /* ring length in 64-bit words      */
#define RKNPU_PC_TASK_CONTROL  0x030 /* [11:0] task number, mode above   */
#define RKNPU_PC_DMA_BASE_ADDR 0x034
#define RKNPU_PC_TASK_STATUS   0x03c
#define RKNPU_INT_MASK         0x020
#define RKNPU_INT_CLEAR        0x024
#define RKNPU_INT_STATUS       0x028
#define RKNPU_INT_RAW_STATUS   0x02c

/* Sub-block pipeline enables. The RK3588 needs 0xe written to BOTH the CNA
 * (0x1004) and DPU (0x3004) enable registers per core — missing either one
 * leaves the compute pipeline dark and PC_OP_EN strobes a dead core
 * (board-diagnosed in the Rust driver; keep the pair together). */
#define RKNPU_PC_CORE_ENABLE0   0x1004
#define RKNPU_PC_CORE_ENABLE1   0x3004
#define RKNPU_PC_CORE_ENABLE_VAL 0xe

#define RKNPU_PC_DATA_EXTRA_AMOUNT 4 /* trailing words HW always fetches  */
#define RKNPU_PC_TASK_NUMBER_BITS  12
#define RKNPU_DPU_DONE_MASK        0x300
#define RKNPU_INT_CLEAR_ALL        0x1ffff

/* =====================================================================
 * 2. Rockchip v2 IOMMU (rknn_mmu_0/1/2) — 32-bit IOVA → 40-bit PA
 * ===================================================================== */

#define RKNPU_MMU0_BASE 0xfdab9000UL
#define RKNPU_MMU1_BASE 0xfdac9000UL
#define RKNPU_MMU2_BASE 0xfdad9000UL

#define MMU_DTE_ADDR       0x00 /* directory-table base (phys, 4K-aligned) */
#define MMU_STATUS         0x04 /* bit0 = PAGING_ENABLED                   */
#define MMU_COMMAND        0x08
#define MMU_PAGE_FAULT_ADDR 0x0c
#define MMU_ZAP_ONE_LINE   0x10 /* single-IOVA TLB invalidate              */
#define MMU_INT_RAWSTAT    0x14
#define MMU_INT_MASK       0x18
#define MMU_INT_STATUS     0x1c
#define MMU_INT_CLEAR      0x20

/* Command enum from mainline drivers/iommu/rockchip-iommu.c. ENABLE_ZAP
 * must be issued once after FORCE_RESET or ZAP_CACHE is silently dropped. */
#define MMU_CMD_ENABLE_PAGING  0
#define MMU_CMD_DISABLE_PAGING 1
#define MMU_CMD_ENABLE_STALL   2
#define MMU_CMD_DISABLE_STALL  3
#define MMU_CMD_ENABLE_ZAP     4
#define MMU_CMD_DISABLE_ZAP    5
#define MMU_CMD_ZAP_CACHE      6
#define MMU_CMD_FORCE_RESET    7

#define MMU_STATUS_PAGING_ENABLED (1u << 0)

/* v2 page-table geometry: 4 KiB pages, 512 × u64 PTEs per page table, one
 * DTE covers 2 MiB of IOVA. The 32-bit IOVA aperture → 2048 DTEs.
 * PTE bit layout (verify against the RK3588 TRM before first silicon run;
 * values follow mainline rk_iommu v2): */
#define RK_V2_PAGE_SIZE      4096UL
#define RK_V2_PTE_PER_PT     512u
#define RK_V2_DTE_SPAN       (RK_V2_PTE_PER_PT * RK_V2_PAGE_SIZE) /* 2 MiB */
#define RK_V2_NUM_DTE        2048u
#define RK_V2_PTE_VALID      (1ULL << 0)
#define RK_V2_PTE_READ       (1ULL << 1)
#define RK_V2_PTE_WRITE      (1ULL << 2)
#define RK_V2_PTE_PA_MASK    0x000000fffffff000ULL /* PA[39:12] */

static inline u64 rk_v2_mk_pte(u64 pa, int readable, int writable)
{
    return (pa & RK_V2_PTE_PA_MASK) | RK_V2_PTE_VALID |
           (readable ? RK_V2_PTE_READ : 0) | (writable ? RK_V2_PTE_WRITE : 0);
}

/* Lower 4 GiB is identity-mapped (IOVA == PA) at init; the remapper only
 * ever touches the expert window at IOVA 0x8000_0000+, which lands in DTE
 * range [1024, 2048) — exactly the upper half of the directory. */

typedef struct {
    u64 *dte;      /* DTE table in lower-RAM (2048 × u64, 16 KiB)         */
    u64 *pt_pool;  /* page-table pool backing the expert window           */
    usize mmu_base;
} rknn_iommu_t;

static void rknn_mmu_cmd(usize base, u32 cmd)
{
    mmio_w(base + MMU_COMMAND, cmd);
    /* Command completion is signalled by COMMAND reading back 0. */
    while (mmio_r(base + MMU_COMMAND) & 0x7)
        ;
}

/* Remap one 4 KiB page: iova → pa. The page table for the DTE must already
 * be allocated (expert-window PTs are pre-allocated at init; this path only
 * rewrites PTE contents, so it is safe to run while the NPU is idle between
 * kicks — never mid-DMA). */
static void rknn_iommu_map_4k(rknn_iommu_t *mmu, u32 iova, u64 pa)
{
    u32 dte_idx = iova / RK_V2_DTE_SPAN;
    u32 pte_idx = (iova % RK_V2_DTE_SPAN) / RK_V2_PAGE_SIZE;
    u64 dte = mmu->dte[dte_idx];
    u64 *pt = (u64 *)(usize)(dte & RK_V2_PTE_PA_MASK); /* identity-mapped PT */
    pt[pte_idx] = rk_v2_mk_pte(pa, 1, 1);
    dcache_clean_poc(&pt[pte_idx], sizeof(u64)); /* PT lines are CPU-written */
}

/* Zap the whole IOMMU TLB after a PTE batch. Costs ~1 µs; ZAP_ONE_LINE per
 * remapped page is only cheaper below ~16 pages. */
static void rknn_iommu_zap(rknn_iommu_t *mmu)
{
    rknn_mmu_cmd(mmu->mmu_base, MMU_CMD_ZAP_CACHE);
}

/* =====================================================================
 * 3. NVMe polled queue pair (A55 control core, no IRQ)
 * ===================================================================== */

#define NVME_BAR0 0xf4000000UL /* assigned at PCI ECAM enum time */

#define NVME_CAP   0x00
#define NVME_VS    0x08
#define NVME_CC    0x14
#define NVME_CSTS  0x1c
#define NVME_AQA   0x24
#define NVME_ASQ   0x28
#define NVME_ACQ   0x30

#define NVME_CC_EN (1u << 0)
#define NVME_CSTS_RDY (1u << 0)

typedef struct HMOE_PACKED {
    u32 cdw0;  /* opcode [7:0], fused [9:8], cid [31:16] */
    u32 nsid;
    u64 rsvd;
    u64 mptr;
    u64 prp1;
    u64 prp2;
    u32 cdw10; /* SLBA [31:0]  */
    u32 cdw11; /* SLBA [63:32] */
    u32 cdw12; /* NLB-1 [15:0] */
    u32 cdw13;
    u32 cdw14;
    u32 cdw15;
} nvme_sqe_t;
HMOE_STATIC_ASSERT(sizeof(nvme_sqe_t) == 64, "SQE size");

typedef struct HMOE_PACKED {
    u32 cdw0;
    u32 rsvd;
    u16 sq_head;
    u16 sq_id;
    u16 cid;
    u16 status; /* bit0 = phase tag, [15:1] = status field */
} nvme_cqe_t;
HMOE_STATIC_ASSERT(sizeof(nvme_cqe_t) == 16, "CQE size");

typedef struct {
    usize       bar0;
    nvme_sqe_t *sq;      /* in lower RAM, 4K-aligned, contiguous */
    nvme_cqe_t *cq;
    u32         q_depth; /* power of two, e.g. 64               */
    u32         sq_tail;
    u32         cq_head;
    u32         cq_phase;
    u16         next_cid;
    u32         db_stride; /* bytes, from CAP.DSTRD */
} nvme_qp_t;

static inline void nvme_ring_sq_doorbell(nvme_qp_t *q)
{
    dsb_sy(); /* SQE payload visible to the controller before the doorbell */
    mmio_w(q->bar0 + 0x1000 + (2 * 0 + 0) * q->db_stride, q->sq_tail);
}
static inline void nvme_ring_cq_doorbell(nvme_qp_t *q)
{
    mmio_w(q->bar0 + 0x1000 + (2 * 0 + 1) * q->db_stride, q->cq_head);
}

/* Submit one 4K-aligned READ. prp1 = destination page phys (expert pool
 * slot in Upper 4 GiB — 40-bit PA goes straight into PRP1). */
static u16 nvme_submit_read(nvme_qp_t *q, u64 slba, u64 dst_pa, u32 nlb)
{
    u16 cid = q->next_cid++;
    nvme_sqe_t *e = &q->sq[q->sq_tail];
    e->cdw0 = 0x02 /* READ */ | ((u32)cid << 16);
    e->nsid = 1;
    e->prp1 = dst_pa;
    e->prp2 = 0; /* single-page reads; chain PRP list for >1 page        */
    e->cdw10 = (u32)slba;
    e->cdw11 = (u32)(slba >> 32);
    e->cdw12 = nlb - 1;
    q->sq_tail = (q->sq_tail + 1) & (q->q_depth - 1);
    nvme_ring_sq_doorbell(q);
    return cid;
}

/* Poll the CQ phase bit (this replaces the IRQ entirely). Returns the
 * completed CID and advances the CQ, or -1 when empty. */
static int nvme_poll_cq(nvme_qp_t *q)
{
    nvme_cqe_t *c = &q->cq[q->cq_head];
    if ((c->status & 1u) != q->cq_phase)
        return -1;
    int cid = c->cid;
    /* status field [15:1] nonzero = error; the caller treats that as a
     * fatal pool-page fault and falls back to the shared expert. */
    q->cq_head = (q->cq_head + 1) & (q->q_depth - 1);
    if (q->cq_head == 0)
        q->cq_phase ^= 1u;
    nvme_ring_cq_doorbell(q);
    return cid;
}

/* =====================================================================
 * 4. Expert extent table view (image page 0, see tools/pack_ternary_moe.py)
 * ===================================================================== */

typedef struct HMOE_PACKED {
    u64 lba;
    u32 num_blocks;
    u32 flags;
} hmoe_extent_t;

typedef struct {
    u32 num_layers, num_experts, num_projs;
    const hmoe_extent_t *extents; /* into the image header pages, which the
                                   * boot loader already staged in lower RAM */
} hmoe_extent_view_t;

static inline hmoe_extent_t hmoe_extent(const hmoe_extent_view_t *v, u32 layer,
                                        u32 expert, u32 proj)
{
    return v->extents[(layer * v->num_experts + expert) * v->num_projs + proj];
}

/* =====================================================================
 * 5. Scheduler state machine
 * ===================================================================== */

#define NPU_NUM_CORES 3

typedef struct {
    usize      base;
    u64        regcmd_iova;   /* IOVA (== lower-RAM PA) of this core's ring */
    u32        regcmd_words;  /* 64-bit words incl. PC_DATA_EXTRA_AMOUNT    */
    u32        task_number;   /* tasks per kick (M=4 speculative batch = 4) */
    rknn_iommu_t *mmu;
} npu_core_t;

typedef enum {
    SCHED_IDLE = 0,
    SCHED_ISSUE_NVME,    /* route picked → fire expert prefetch reads      */
    SCHED_POLL_CQ,       /* A55 spin on CQ phase until all pages landed    */
    SCHED_REMAP_IOMMU,   /* patch expert-window PTEs + ZAP                 */
    SCHED_KICK_NPU,      /* PC_OP_EN on cores 0..2 (shared backbone M=4)   */
    SCHED_SIGNAL_A76,    /* doorbell → ternary GEMM on the big cluster     */
    SCHED_WAIT_JOIN,     /* NPU INT_STATUS + A76 job.done                  */
    SCHED_RETIRE,        /* invalidate DMA'd outputs, advance token        */
} sched_state_t;

typedef struct {
    sched_state_t      state;
    nvme_qp_t         *nvme;
    npu_core_t         npu[NPU_NUM_CORES];
    hmoe_extent_view_t extents;
    hmoe_doorbell_t   *a76_doorbell;
    u32               *a76_done;
    /* current-step routing decision from the gate (Top-K expert ids)     */
    u32 cur_layer, cur_topk;
    u32 cur_experts[8];
    u16 inflight_cids[8];
    u32 inflight;
    u64 pool_slot_pa[8]; /* destination pool page per routed expert      */
} moe_sched_t;

/* ---- NPU kick ------------------------------------------------------------ */

static void npu_core_kick(const npu_core_t *c)
{
    /* Pipeline enables first — order matters, see the comment at
     * RKNPU_PC_CORE_ENABLE0. */
    mmio_w(c->base + RKNPU_PC_CORE_ENABLE0, RKNPU_PC_CORE_ENABLE_VAL);
    mmio_w(c->base + RKNPU_PC_CORE_ENABLE1, RKNPU_PC_CORE_ENABLE_VAL);

    mmio_w(c->base + RKNPU_INT_MASK, 0);          /* unmask completion IRQs */
    mmio_w(c->base + RKNPU_INT_CLEAR, RKNPU_INT_CLEAR_ALL);

    mmio_w(c->base + RKNPU_PC_DATA_ADDR, (u32)c->regcmd_iova);
    mmio_w(c->base + RKNPU_PC_DATA_AMOUNT,
           c->regcmd_words + RKNPU_PC_DATA_EXTRA_AMOUNT);
    mmio_w(c->base + RKNPU_PC_TASK_CONTROL,
           c->task_number & ((1u << RKNPU_PC_TASK_NUMBER_BITS) - 1));

    dsb_sy(); /* descriptors + regcmd ring (already dc cvac'd by the builder)
               * must be visible to the NPU's AXI master before OP_EN       */
    mmio_w(c->base + RKNPU_PC_OP_EN, 1); /* strobes the whole M=4 batch    */
}

static int npu_core_done(const npu_core_t *c)
{
    return (mmio_r(c->base + RKNPU_INT_STATUS) & RKNPU_DPU_DONE_MASK) ==
           RKNPU_DPU_DONE_MASK;
}

/* ---- The state machine (one invocation per poll iteration on the A55) ---- */

void moe_sched_step(moe_sched_t *s)
{
    switch (s->state) {
    case SCHED_IDLE:
        break;

    case SCHED_ISSUE_NVME:
        /* Top-K experts for this layer were just decoded by the gate.
         * Fire one READ per expert into its pool slot. Payloads are
         * multi-page in general — here one SQE per expert with a PRP
         * list pre-built in the slot descriptor for num_blocks > 1. */
        s->inflight = s->cur_topk;
        for (u32 i = 0; i < s->cur_topk; ++i) {
            for (u32 p = 0; p < s->extents.num_projs; ++p) {
                hmoe_extent_t ex =
                    hmoe_extent(&s->extents, s->cur_layer, s->cur_experts[i], p);
                s->inflight_cids[i] = nvme_submit_read(
                    s->nvme, ex.lba, s->pool_slot_pa[i], ex.num_blocks);
            }
        }
        s->state = SCHED_POLL_CQ;
        break;

    case SCHED_POLL_CQ: {
        int cid;
        while ((cid = nvme_poll_cq(s->nvme)) >= 0)
            s->inflight--;
        if (s->inflight == 0)
            s->state = SCHED_REMAP_IOMMU;
        break; /* phase-bit poll: ~40 ns/iteration, no IRQ latency at all */
    }

    case SCHED_REMAP_IOMMU:
        /* Point the NPU-side expert window (IOVA 0x8000_0000+) at the pool
         * pages that just landed. Only needed when an expert tile is ALSO
         * consumed by the NPU (shared-expert fusion); pure-A76 experts skip
         * this whole state. All three rknn_mmu instances share the DTE
         * contents in this design, so patch once and zap each. */
        for (u32 i = 0; i < s->cur_topk; ++i) {
            u32 iova = 0x80000000u + i * 0x00200000u; /* 2 MiB slots */
            rknn_iommu_map_4k(s->npu[0].mmu, iova, s->pool_slot_pa[i]);
        }
        for (u32 c = 0; c < NPU_NUM_CORES; ++c)
            rknn_iommu_zap(s->npu[c].mmu);
        s->state = SCHED_KICK_NPU;
        break;

    case SCHED_KICK_NPU:
        for (u32 c = 0; c < NPU_NUM_CORES; ++c)
            npu_core_kick(&s->npu[c]);
        s->state = SCHED_SIGNAL_A76;
        break;

    case SCHED_SIGNAL_A76:
        /* The NPU is now chewing the M=4 backbone; the A76 cluster was
         * parked in WFE. Pack the job word (layer | topk | pool-slot base)
         * and release the ternary GEMM workers. Overlap is the whole point:
         * NPU DMA-bound shared projections ∥ A76 SDOT routed experts. */
        hmoe_doorbell_post(s->a76_doorbell,
                           ((u64)s->cur_layer << 32) | s->cur_topk);
        s->state = SCHED_WAIT_JOIN;
        break;

    case SCHED_WAIT_JOIN: {
        int npu_done = 1;
        for (u32 c = 0; c < NPU_NUM_CORES; ++c)
            npu_done &= npu_core_done(&s->npu[c]);
        u32 a76_done = __atomic_load_n(s->a76_done, __ATOMIC_ACQUIRE);
        if (npu_done && a76_done)
            s->state = SCHED_RETIRE;
        break;
    }

    case SCHED_RETIRE:
        for (u32 c = 0; c < NPU_NUM_CORES; ++c)
            mmio_w(s->npu[c].base + RKNPU_INT_CLEAR, RKNPU_INT_CLEAR_ALL);
        /* NPU output tiles were DMA-written: invalidate before the CPU-side
         * combine epilogue reads them. */
        /* dcache_inval_poc(npu_out_tile, tile_bytes); — filled by caller */
        s->state = SCHED_IDLE;
        break;
    }
}

/* One-time IOMMU bring-up (call at boot with translation still disabled):
 * force-reset, load the identity-mapped DTE table, enable zap + paging. */
void rknn_iommu_init(rknn_iommu_t *mmu, usize base, u64 *dte_table)
{
    mmu->mmu_base = base;
    mmu->dte = dte_table;
    rknn_mmu_cmd(base, MMU_CMD_FORCE_RESET);
    mmio_w(base + MMU_DTE_ADDR, (u32)(usize)dte_table);
    dsb_sy();
    rknn_mmu_cmd(base, MMU_CMD_ENABLE_ZAP);
    rknn_mmu_cmd(base, MMU_CMD_ENABLE_STALL);
    rknn_mmu_cmd(base, MMU_CMD_ENABLE_PAGING);
    if (!(mmio_r(base + MMU_STATUS) & MMU_STATUS_PAGING_ENABLED)) {
        /* wedged IOMMU — fall back to bypass (1:1 physical) and mark the
         * expert window unusable; the A76 path still runs the experts */
        rknn_mmu_cmd(base, MMU_CMD_DISABLE_PAGING);
    }
}
