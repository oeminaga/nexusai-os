//! DMA-coherent buffer allocator for the RKNPU2.
//!
//! Port of the relevant bits of `drivers/rknpu/rknpu_mem.c` (GPL-2.0).
//! The Linux driver wraps each DMA buffer in a DRM GEM object
//! (`drm_gem_object`) and exposes them via `dma_buf_export`; that
//! whole layer is Linux-userspace plumbing.  In `NexusAI` the kernel
//! is the only consumer, so we skip the GEM/DMA-BUF wrappers and
//! return plain `(va, pa, len)` triples.
//!
//! What we do mirror from the Linux side:
//!
//!   * Alignment: page-align all sizes (RKNPU2 IOMMU operates on
//!     4 KiB pages; non-aligned allocations would either get
//!     rejected by the IOMMU or silently truncated).
//!   * Cache management: explicit clean/invalidate hooks so the
//!     caller can match the GPL driver's `dma_sync_*` calls
//!     pre/post submit.
//!   * VA→PA translation: use `kernel::memory::virt_to_phys` so
//!     device-visible addresses stay correct on both identity-mapped
//!     and remapped kernels.

use crate::arch::aarch64;
use core::alloc::Layout;
use core::sync::atomic::{AtomicU64, Ordering};

/// One DMA-coherent buffer, lifecycle-bound to the caller.  Holds
/// the kernel VA, the PA, the NPU-visible IOVA and the byte length; drop
/// the value to unmap it from the NPU IOMMU domain and free the backing
/// memory.
pub struct DmaBuffer {
    va: *mut u8,
    pa: u32,
    /// Address the NPU must be given (regcmd fields, `PC_DATA_ADDR`).  Equal
    /// to `pa` when not mapped; identity-mapped (still equal) when mapped —
    /// see `rknpu::isolation` for why — but callers must not rely on that.
    iova: u32,
    /// In the NPU IOMMU domain; `Drop` unmaps before freeing.
    mapped: bool,
    /// `Some(map_len)` for a buffer from [`alloc_coherent_high`]: its pages
    /// are in the high-DRAM `MODEL_HEAP` (PA >= 4 GiB) and the NPU reaches
    /// them ONLY through the IOMMU, at an aperture IOVA.  `pa` is 0 for
    /// such a buffer: it has no 32-bit physical address.
    high: Option<usize>,
    len: usize,
    layout: Layout,
}

// SAFETY: pointers to the buffer are device-visible memory; passing
// the handle across cores is fine as long as the caller doesn't
// concurrently mutate.  The NPU dispatch is mailbox-serialised so
// concurrent access doesn't happen in practice.
unsafe impl Send for DmaBuffer {}
unsafe impl Sync for DmaBuffer {}

const PAGE_SIZE: usize = 4096;

/// Bytes of live DMA buffers in the low heap / in the model heap (`mem`).
static LIVE_LOW: AtomicU64 = AtomicU64::new(0);
static LIVE_HIGH: AtomicU64 = AtomicU64::new(0);

/// `(low heap, model heap)` bytes held by live DMA buffers.
pub fn live_bytes() -> (u64, u64) {
    (
        LIVE_LOW.load(Ordering::Relaxed),
        LIVE_HIGH.load(Ordering::Relaxed),
    )
}

/// Allocate a page-aligned, zero-initialised DMA-coherent buffer of
/// at least `bytes` bytes.  Returns `None` when the heap allocator
/// rejects the request or when the buffer's PA exceeds the
/// addressable range of the NPU's 32-bit register interface.
///
/// The buffer is suitable as input/output staging for an RKNPU job;
/// callers wanting the NPU to read the contents must
/// `sync_to_device()` before submitting, and `sync_from_device()`
/// after the job completes if they want CPU reads to see the
/// device-written result.
pub fn alloc_coherent(bytes: usize) -> Option<DmaBuffer> {
    alloc_inner(bytes, true)
}

/// `alloc_coherent` for a buffer that is NOT handed to the NPU (the Mali GPU
/// borrows this allocator for its BOs; Mali has its own MMU).  Keeping those
/// pages out of the NPU IOMMU domain is deny-by-default: the NPU can reach
/// only NPU buffers (2026-11-01 IOMMU isolation, UCF SBX-002).
pub fn alloc_coherent_unmapped(bytes: usize) -> Option<DmaBuffer> {
    alloc_inner(bytes, false)
}

fn alloc_inner(bytes: usize, npu_visible: bool) -> Option<DmaBuffer> {
    let aligned = (bytes + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    if aligned == 0 {
        return None;
    }
    let layout = Layout::from_size_align(aligned, PAGE_SIZE).ok()?;
    // Pinned to the low-DRAM BOOT_ALLOCATOR, NOT the global DualHeap:
    // once the high-DRAM MODEL_HEAP is online, the global router sends
    // >=128 MiB allocations high, where the PA exceeds the NPU's 32-bit
    // register interface — the 1.5B classifier int8 cache (~233 MB)
    // would silently drop to CPU SDOT (part of the 2026-07-04 0.11 tok/s
    // incident).  DMA staging must always come from u32-addressable DRAM.
    // SAFETY: layout is non-zero and properly aligned; the explicit
    // zero-fill below makes the backing memory observably-defined for
    // the NPU.
    let va = unsafe {
        <crate::kernel::allocator::LinkedListAllocator as core::alloc::GlobalAlloc>::alloc(
            &crate::kernel::allocator::BOOT_ALLOCATOR,
            layout,
        )
    };
    if va.is_null() {
        return None;
    }
    // SAFETY: `va` points to `aligned` freshly allocated bytes.
    unsafe { core::ptr::write_bytes(va, 0, aligned) };
    // Write the zeros through and drop them from the cache.  Without this
    // the fill leaves `aligned` bytes of DIRTY lines behind, and any of them
    // evicted after the device has written the buffer puts zeros back over
    // the device's data.  The single-buffer dispatchers hid it by invalidating
    // the whole output right after the job; the pipelined K-chunk readback
    // (2026-12-05) reads a half one job later, and its first run on a freshly
    // grown scratch failed the load-time self-check on the 5B (`stage=kchunk
    // mismatches=794`).  Cause inferred from the code, not yet board-confirmed.
    aarch64::flush_data_cache_range(va as usize, va as usize + aligned);
    let pa_full = crate::kernel::memory::virt_to_phys(va as usize)?;
    // Full DMA window check: above the BL31 carve-out floor AND inside the
    // NPU's 32-bit register interface (kernel::memory::dma_pa_ok).
    if !crate::kernel::memory::dma_pa_ok(pa_full as u64) {
        // SAFETY: alloc succeeded with `layout`; freeing with same.
        unsafe { alloc::alloc::dealloc(va, layout) };
        return None;
    }
    let pa = pa_full as u32;
    // Coupling note (review M1, 2026-11-01): the `dma_pa_ok` window check
    // above is ALSO the IOVA window check, valid only because
    // `isolation::map_buffer` maps identity (IOVA == PA) and `dma_pa_ok`'s
    // range sits inside `isolation::IOVA_WINDOW`.  A remapping IOVA
    // allocator must validate its own IOVAs instead.
    // NPU IOMMU domain (rknpu::isolation): mapped after the 4 KiB
    // alignment above, before the buffer can reach any regcmd.  A refusal
    // means a core is translating and the buffer would be unreachable —
    // fail the allocation cleanly (callers fall back to CPU) rather than
    // hand out an address that faults.
    let (iova, mapped) = if npu_visible {
        match super::isolation::map_buffer(pa, aligned) {
            super::isolation::MapOutcome::Mapped(iova) => (iova, true),
            super::isolation::MapOutcome::Unmapped => (pa, false),
            super::isolation::MapOutcome::Refused => {
                // SAFETY: alloc succeeded with `layout`; freeing with same.
                unsafe { alloc::alloc::dealloc(va, layout) };
                return None;
            }
        }
    } else {
        (pa, false)
    };
    LIVE_LOW.fetch_add(aligned as u64, Ordering::Relaxed);
    Some(DmaBuffer {
        va,
        pa,
        iova,
        mapped,
        high: None,
        len: aligned,
        layout,
    })
}

/// A DMA buffer whose pages come from the high-DRAM `MODEL_HEAP` (2026-12-19).
///
/// The low heap that [`alloc_coherent`] draws from ends at
/// `memory::RK3588_HEAP_CEILING` and cannot grow: DRAM below 4 GiB stops at
/// the peripheral window.  A model larger than that heap (Qwen3-4B stages
/// ~3.8 GiB of int8 weights) gets more NPU-visible memory this way: pages
/// above 4 GiB, mapped by the NPU IOMMU into the IOVA aperture
/// (`isolation::map_high_buffer`, 768 MiB, shared with the `MoE` expert
/// maps).  The V2 page-table entry holds a 40-bit PA; only the IOVA is
/// 32-bit.
///
/// `None` when no NPU IOMMU bank translates (bypass: the NPU would read the
/// IOVA as a physical address), the `MODEL_HEAP` is not online or is full, or
/// the aperture is full.  WEIGHTS ONLY: a buffer the NPU writes must stay
/// low, because a dispatch after `iommu off` treats this buffer's IOVA as a
/// PA (see [`DmaBuffer::npu_reachable`], which callers check).
/// BOARD-UNVERIFIED.
pub fn alloc_coherent_high(bytes: usize) -> Option<DmaBuffer> {
    let aligned = (bytes + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    if aligned == 0 || !super::isolation::iommu_translating() {
        return None;
    }
    let layout = Layout::from_size_align(aligned, PAGE_SIZE).ok()?;
    // SAFETY: layout is non-zero and page-aligned; a MODEL_HEAP that is not
    // online returns null.
    let va = unsafe {
        <crate::kernel::allocator::LinkedListAllocator as core::alloc::GlobalAlloc>::alloc(
            &crate::kernel::allocator::MODEL_HEAP,
            layout,
        )
    };
    if va.is_null() {
        return None;
    }
    // SAFETY: `va` points to `aligned` freshly allocated bytes.
    unsafe { core::ptr::write_bytes(va, 0, aligned) };
    aarch64::flush_data_cache_range(va as usize, va as usize + aligned);
    let mapped = crate::kernel::memory::virt_to_phys(va as usize)
        .and_then(|pa| super::isolation::map_high_buffer(pa as u64, aligned));
    let Some((iova, off, map_len)) = mapped else {
        // SAFETY: allocated above with `layout`.
        unsafe { alloc::alloc::dealloc(va, layout) };
        return None;
    };
    debug_assert_eq!(off, 0, "page-aligned allocation");
    LIVE_HIGH.fetch_add(aligned as u64, Ordering::Relaxed);
    Some(DmaBuffer {
        va,
        pa: 0,
        iova: iova + off,
        mapped: false,
        high: Some(map_len),
        len: aligned,
        layout,
    })
}

impl DmaBuffer {
    /// Kernel virtual address of the buffer's first byte.
    #[inline]
    pub fn va(&self) -> *mut u8 {
        self.va
    }

    /// Physical address.  NOT what the NPU should be given once the IOMMU
    /// translates — use [`Self::iova`] for regcmd / `PC_DATA_ADDR` fields;
    /// `pa` is for CPU-side bookkeeping and non-NPU masters (Mali).
    #[inline]
    pub fn pa(&self) -> u32 {
        self.pa
    }

    /// NPU-visible bus address: the value to load into `reg_input_ptr` /
    /// `reg_model_ptr` / `PC_DATA_ADDR` etc.  Equals `pa()` when the buffer
    /// is not in an IOMMU domain (QEMU, non-RK3588, isolation off).  Since
    /// 2026-11-01 the `npu.rs` / `llm_engine.rs` locals named `*_pa` that feed
    /// regcmd patching carry this value.
    #[inline]
    pub fn iova(&self) -> u32 {
        self.iova
    }

    /// True for a buffer from [`alloc_coherent_high`].
    #[inline]
    pub fn is_high(&self) -> bool {
        self.high.is_some()
    }

    /// False when handing [`Self::iova`] to the NPU now would be wrong: a
    /// high buffer exists for the NPU only while its IOMMU translates.
    /// After `iommu off` the caller must compute on the CPU instead.
    #[inline]
    pub fn npu_reachable(&self) -> bool {
        self.high.is_none() || super::isolation::iommu_translating()
    }

    /// Byte length, page-aligned.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Push pending CPU stores to the Point of Coherency so the NPU
    /// sees the latest data.  Mirrors `dma_sync_single_for_device`
    /// in the Linux driver.  Call after writing the buffer's
    /// contents and before submitting a job that reads from it.
    pub fn sync_to_device(&self) {
        // Clean-only (`dc cvac`), NOT clean+invalidate (`dc civac`).
        // Every `sync_to_device` caller is a CPU→NPU buffer (regcmd
        // scratch, input activations, staged weights): the CPU is the
        // last writer and the NPU only READS these, so a clean alone
        // is architecturally sufficient — there is no device-written
        // data an invalidate would be needed to observe (CPU reads of
        // NPU-written buffers go through `sync_from_device`, which
        // stays invalidate-only).  The invalidate half of CIVAC was
        // pure loss on the decode hot path (2026-08-21): it evicted
        // the pooled regcmd/input scratch lines after every matvec,
        // forcing a DRAM re-fetch of the whole template on the next
        // matvec's copy+PA-patch — extra DDR traffic on a path that
        // is ~98% DDR-bandwidth-bound on weight streaming
        // (docs/npu/int4-finalize-prompt.md).  With CVAC the pooled
        // scratch stays cache-resident between matvecs.
        // SAFETY: 1:1 identity mapping; va/len are the same range
        // we allocated.
        aarch64::clean_data_cache_range(self.va as usize, self.va as usize + self.len);
    }

    /// Invalidate the CPU's view of the buffer so subsequent reads
    /// pick up NPU-written data.  Mirrors
    /// `dma_sync_single_for_cpu`.  Call after job completion.
    pub fn sync_from_device(&self) {
        // SAFETY: same as above.  For device-written buffers we need
        // invalidate-only semantics; clean+invalidate can push stale CPU
        // lines back to RAM and clobber freshly DMA-written results.
        aarch64::invalidate_data_cache_range(self.va as usize, self.va as usize + self.len);
    }

    /// Ranged variant of `sync_to_device`: clean only the first `len` bytes
    /// (the LIVE region), clamped to the allocation.  Pooled dispatch buffers
    /// (`npu::Int8Scratch` / `GroupedRegcmdScratch`) grow to a per-boot
    /// high-water mark — the qwen2.5-1.5b classifier grows the output pool to
    /// 151936×8 ≈ 1.16 MiB — while a typical small matvec (wo 1536×1536) is
    /// live for only a few KiB.  Syncing the whole pool per matvec issues
    /// ~19k `dc cvac`/`dc ivac` + a `dsb sy` drain for data the NPU never
    /// touches: the dominant share of the ~600 µs fixed per-submit cost
    /// measured on the 5B (2026-10-06, `npu bench-matvec` 897 µs for a
    /// 2048×2048 whose weight DMA is ~300 µs).  Coherency of the skipped tail
    /// is preserved: for CPU→NPU buffers every CPU write is followed by a
    /// clean covering it (a grown buffer is zero-filled at alloc time, and
    /// that dirty zero-fill beyond the live region is never read by the blob
    /// geometries — K is 32-aligned in every bundled mode-2 blob, so the
    /// feature/weight DMA sizes equal the live lengths exactly).
    pub fn sync_to_device_len(&self, len: usize) {
        let n = len.min(self.len);
        // SAFETY: 1:1 identity mapping; [va, va+n) is inside the allocation.
        aarch64::clean_data_cache_range(self.va as usize, self.va as usize + n);
    }

    /// Ranged variant of `sync_from_device`: invalidate only the first `len`
    /// bytes.  Safe for the NPU→CPU output scratch because the DPU writes
    /// exactly `rows*4` live bytes and the CPU reads back only that prefix;
    /// the covering cache line at the tail contains only buffer slack that
    /// holds no CPU-dirty data (the CPU never writes the output scratch), so
    /// the invalidate cannot discard anything of value.
    pub fn sync_from_device_len(&self, len: usize) {
        let n = len.min(self.len);
        // SAFETY: 1:1 identity mapping; [va, va+n) is inside the allocation.
        aarch64::invalidate_data_cache_range(self.va as usize, self.va as usize + n);
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        // Unmap BEFORE the memory returns to the heap: a freed page that the
        // NPU could still reach would be a DMA window into whatever the
        // kernel stores there next.
        if self.mapped {
            super::isolation::unmap_buffer(self.iova, self.len);
        }
        if let Some(map_len) = self.high {
            super::isolation::unmap_high_buffer(self.iova, map_len);
            LIVE_HIGH.fetch_sub(self.len as u64, Ordering::Relaxed);
        } else {
            LIVE_LOW.fetch_sub(self.len as u64, Ordering::Relaxed);
        }
        // SAFETY: allocated via the same global allocator + layout.
        unsafe { alloc::alloc::dealloc(self.va, self.layout) };
    }
}
