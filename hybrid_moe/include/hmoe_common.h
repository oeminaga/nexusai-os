/* hmoe_common.h — shared bare-metal primitives for the hybrid-MoE engine.
 *
 * Target: RK3588 (4x Cortex-A76 + 4x Cortex-A55), ARMv8.2-A, bare metal.
 * No libc, no POSIX: freestanding C20. Everything here compiles with
 *   clang -target aarch64-unknown-none -march=armv8.2-a+dotprod+fp16 \
 *         -ffreestanding -nostdlib
 *
 * Cache-line geometry: Cortex-A76/A55 L1/L2 lines are 64 B; the DSU L3 is
 * also 64 B. All shared structures below are 64-byte aligned so lock-free
 * flags never share a line with payload data (false sharing on the barrier
 * line cost us a full DSU ping-pong per token during the first M=4 bring-up).
 */
#ifndef HMOE_COMMON_H
#define HMOE_COMMON_H

typedef unsigned char       u8;
typedef unsigned short      u16;
typedef unsigned int        u32;
typedef unsigned long long  u64;
typedef signed char         s8;
typedef signed int          s32;
typedef __fp16              f16;
typedef unsigned long       usize;

#define HMOE_CACHELINE 64u
#define HMOE_ALIGN64 __attribute__((aligned(HMOE_CACHELINE)))
#define HMOE_PACKED  __attribute__((packed))
#define HMOE_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)

/* ---- MMIO (Device-nGnRnE mappings; the volatile pointer is the barrier) -- */
static inline void mmio_w(usize addr, u32 v)
{
    *(volatile u32 *)addr = v;
}
static inline u32 mmio_r(usize addr)
{
    return *(volatile u32 *)addr;
}
static inline void mmio_w64(usize addr, u64 v)
{
    *(volatile u64 *)addr = v;
}

/* ---- Architected barriers ------------------------------------------------ */
#define dmb_sy()  __asm__ volatile("dmb sy" ::: "memory")
#define dmb_st()  __asm__ volatile("dmb st" ::: "memory")
#define dmb_ld()  __asm__ volatile("dmb ld" ::: "memory")
#define dsb_sy()  __asm__ volatile("dsb sy" ::: "memory")
#define isb()     __asm__ volatile("isb" ::: "memory")
#define sev()     __asm__ volatile("sev" ::: "memory")
#define wfe()     __asm__ volatile("wfe" ::: "memory")

/* Data-cache clean to Point of Coherency — required before any NPU/RGA DMA
 * reads a buffer the CPU wrote (the NPU sits behind its own IOMMU on the
 * coherency fabric but does NOT snoop A76 L1; dc cvac + dsb is the minimum). */
static inline void dcache_clean_poc(const void *p, usize len)
{
    usize a = (usize)p & ~(usize)(HMOE_CACHELINE - 1);
    usize end = (usize)p + len;
    for (; a < end; a += HMOE_CACHELINE)
        __asm__ volatile("dc cvac, %0" ::"r"(a) : "memory");
    dsb_sy();
}
/* Invalidate to PoC — required before the CPU reads a buffer the NPU/RGA
 * wrote, otherwise stale L1 lines shadow the DMA result. */
static inline void dcache_inval_poc(const void *p, usize len)
{
    usize a = (usize)p & ~(usize)(HMOE_CACHELINE - 1);
    usize end = (usize)p + len;
    for (; a < end; a += HMOE_CACHELINE)
        __asm__ volatile("dc ivac, %0" ::"r"(a) : "memory");
    dsb_sy();
}

/* ---- Lock-free cross-core primitives ------------------------------------ */

/* Sense-reversing centralised barrier for the 4x A76 cluster (and any other
 * fixed participant set). One instance per pipeline stage; the struct MUST
 * live in normal-cacheable shared RAM on its own cache line.
 *
 * Lock-free by construction: arrivals are __atomic_fetch_add (LSE ldadd on
 * ARMv8.2, ldxr/stxr loop otherwise); the last arriver flips `sense` with
 * release semantics and everyone else spins on the acquire load. No
 * compare-exchange on the wait path → no livelock under DSU contention. */
typedef struct HMOE_ALIGN64 {
    u32 arrived;   /* accessed only via __atomic builtins */
    u32 sense;
    u32 count;
    u32 pad[13];
} hmoe_barrier_t;
HMOE_STATIC_ASSERT(sizeof(hmoe_barrier_t) == HMOE_CACHELINE, "barrier line");

static inline void hmoe_barrier_init(hmoe_barrier_t *b, u32 participants)
{
    b->arrived = 0;
    b->sense = 0;
    b->count = participants;
    dsb_sy();
}

static inline void hmoe_barrier_wait(hmoe_barrier_t *b)
{
    u32 s = __atomic_load_n(&b->sense, __ATOMIC_ACQUIRE);
    if (__atomic_fetch_add(&b->arrived, 1, __ATOMIC_ACQ_REL) == b->count - 1) {
        b->arrived = 0;
        __atomic_store_n(&b->sense, !s, __ATOMIC_RELEASE);
        sev(); /* wake WFE sleepers outside this barrier's users, if any */
    } else {
        while (__atomic_load_n(&b->sense, __ATOMIC_ACQUIRE) == s)
            __asm__ volatile("yield" ::: "memory");
    }
}

/* ---- Publish/subscribe doorbell (A55 control core → A76 worker cluster) -- */
typedef struct HMOE_ALIGN64 {
    u64 seq;      /* monotonically increasing job sequence; __atomic only  */
    u64 payload;  /* job word: packed layer/expert/m-slot selector         */
} hmoe_doorbell_t;

static inline void hmoe_doorbell_post(hmoe_doorbell_t *d, u64 payload)
{
    d->payload = payload;
    __atomic_fetch_add(&d->seq, 1, __ATOMIC_RELEASE);
    sev(); /* A76s park in WFE between tokens to stay out of the DSU */
}

/* Returns the payload once seq advances past *last_seen. */
static inline u64 hmoe_doorbell_wait(hmoe_doorbell_t *d, u64 *last_seen)
{
    for (;;) {
        u64 s = __atomic_load_n(&d->seq, __ATOMIC_ACQUIRE);
        if (s != *last_seen) {
            *last_seen = s;
            return d->payload;
        }
        wfe();
    }
}

/* ---- Topology ------------------------------------------------------------ */
static inline u64 read_mpidr(void)
{
    u64 v;
    __asm__ volatile("mrs %0, mpidr_el1" : "=r"(v));
    return v;
}
/* Affordable-cluster CPU index 0..7 on RK3588: aff1 = cluster (0 = A55,
 * 1 = A76), aff0 = core within cluster. A76 workers number themselves 0..3. */
static inline u32 mpidr_aff0(void) { return (u32)(read_mpidr() & 0xffu); }
static inline u32 mpidr_aff1(void) { return (u32)((read_mpidr() >> 8) & 0xffu); }

#endif /* HMOE_COMMON_H */
