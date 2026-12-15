//! GPU buffer objects + GPU-VA bump allocator (PURE). The coherent DRAM backing
//! (alloc_bo over rknpu::mem::alloc_coherent + mmu mapping) is #[cfg none].

/// Mirror of `kernel::memory::DMA_FLOOR_PA`. This file is `#[path]`-included
/// by the host test crates, where `crate::kernel::memory` does not resolve,
/// so the shared guard cannot be referenced. Keep the value in sync.
const DMA_FLOOR_PA: u64 = 0x20_0000;

/// A firmware section joined with its DRAM backing: map `va -> pa` for
/// `map_size` bytes with `flags` (fw.rs IFACE RD/WR/EX). `va` is the
/// firmware-specified address the MCU expects — NOT a bump-allocated gpu_va.
#[derive(Copy, Clone, Debug)]
pub struct MappedSection {
    pub va: u64,
    pub pa: u64,
    pub map_size: u32,
    pub flags: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct Bo {
    pub cpu_va: usize,
    pub pa: u64,
    pub gpu_va: u64,
    pub len: usize,
}

impl Bo {
    /// Zero placeholder for fixed-size section arrays; never mapped/used.
    pub const fn null() -> Self {
        Self {
            cpu_va: 0,
            pa: 0,
            gpu_va: 0,
            len: 0,
        }
    }
}

/// Bump allocator over a fixed GPU-virtual-address window (M0: no freeing).
#[derive(Copy, Clone, Debug)]
pub struct GpuVaAllocator {
    next: u64,
    end: u64,
}

impl GpuVaAllocator {
    pub fn new(base: u64, size: u64) -> Self {
        Self {
            next: base,
            end: base + size,
        }
    }
    pub fn alloc(&mut self, size: u64, align: u64) -> Option<u64> {
        let aligned = (self.next + (align - 1)) & !(align - 1);
        let new_next = aligned.checked_add(size)?;
        if new_next > self.end {
            return None;
        }
        self.next = new_next;
        Some(aligned)
    }
}

/// Create a non-owning BO for a caller-provided physical range.
///
/// This is used when the GPU must render into memory already owned/scanned by
/// another block, such as the RK3588 VOP2 framebuffer. It allocates only GPU VA;
/// it does not allocate, free, or otherwise manage the physical backing.
pub fn fixed_physical_bo(
    va_alloc: &mut GpuVaAllocator,
    cpu_va: usize,
    pa: u64,
    bytes: usize,
) -> Option<Bo> {
    // Range check on the physical backing: the GPU DMAs into it through its
    // own MMU, bypassing the CPU MMU — a PA under the BL31 carve-out floor
    // (board 2026-10-09) or above the 32-bit window the scanout/BO producers
    // guarantee is rejected like any other invalid range (None, matching the
    // page-alignment rejection).
    if bytes == 0
        || (cpu_va & 0xFFF) != 0
        || (pa & 0xFFF) != 0
        || pa < DMA_FLOOR_PA
        || pa > u32::MAX as u64
    {
        return None;
    }
    let gpu_va = va_alloc.alloc(bytes as u64, 0x1000)?;
    Some(Bo {
        cpu_va,
        pa,
        gpu_va,
        len: bytes,
    })
}

/// Allocate a GPU buffer object backed by a DMA-coherent DRAM region.
///
/// Calls `rknpu::mem::alloc_coherent` for the physical backing, then
/// allocates a GPU-VA from `va_alloc`.
///
/// # MMU mapping gap (hardware-iteration anchor)
/// For the GPU to access the BO via its `gpu_va`, the page-table entry
/// (gpu_va → pa) must be installed in AS0 before the GPU reads or writes
/// the buffer.  In M0 the caller is responsible for wiring this via
/// `mmu::block_desc` + `mmu::program_as0`.
/// // HARDWARE-ITERATION: install AS0 page-table entry gpu_va->pa before GPU
/// // access (use mmu::block_desc(pa, memattr_idx) + program_as0 in mod.rs init).
///
/// # DmaBuffer lifetime
/// `DmaBuffer` frees its backing memory on `Drop`.  Since the M0 GPU-VA bump
/// allocator never frees, we call `core::mem::forget(dma)` to intentionally
/// leak the `DmaBuffer` so the GPU-visible pages remain live for the lifetime
/// of the kernel.
// M0: BO memory is never freed; leak the DmaBuffer so the GPU-visible pages stay live.
#[cfg(target_os = "none")]
pub fn alloc_bo(va_alloc: &mut GpuVaAllocator, bytes: usize) -> Option<Bo> {
    // Not NPU-visible: Mali BOs stay out of the NPU IOMMU domain
    // (2026-11-01 IOMMU isolation).
    let dma = crate::drivers::rknpu::mem::alloc_coherent_unmapped(bytes)?;
    let cpu_va = dma.va() as usize;
    let pa = dma.pa() as u64;
    let len = dma.len();
    // M0: BO memory is never freed; leak the DmaBuffer so the GPU-visible pages stay live.
    core::mem::forget(dma);
    let gpu_va = va_alloc.alloc(bytes as u64, 0x1000)?;
    // HARDWARE-ITERATION: install AS0 page-table entry gpu_va->pa before GPU access
    // (mmu::block_desc(pa, memattr_idx) + program_as0 wired in mali::init).
    Some(Bo {
        cpu_va,
        pa,
        gpu_va,
        len,
    })
}
