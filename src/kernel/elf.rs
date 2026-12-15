//! Minimal ELF64 loader for `AArch64` user-space binaries.
//!
//! Parses ELF64 headers and maps `PT_LOAD` segments into a per-process page
//! table.  Does NOT support dynamic linking, relocations, or TLS — only
//! statically-linked flat binaries.

#![allow(dead_code)]

use crate::kernel::frame_allocator;
use crate::kernel::memory;
use crate::kernel::vm::{ProcessPageTable, UserMapFlags};

// ---------------------------------------------------------------------------
// ELF64 constants
// ---------------------------------------------------------------------------

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1; // little-endian
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;

/// ELF64 file header.
#[repr(C)]
#[derive(Copy, Clone)]
struct Elf64Ehdr {
    e_ident: [u8; 16],
    e_type: u16,
    e_machine: u16,
    e_version: u32,
    e_entry: u64,
    e_phoff: u64,
    e_shoff: u64,
    e_flags: u32,
    e_ehsize: u16,
    e_phentsize: u16,
    e_phnum: u16,
    e_shentsize: u16,
    e_shnum: u16,
    e_shstrndx: u16,
}

/// ELF64 program header.
#[repr(C)]
#[derive(Copy, Clone)]
struct Elf64Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

/// Segment permission flags.
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const _PF_R: u32 = 4;

/// Result of a successful ELF load.
///
/// `page_table` is the owning handle for the per-process address space.
/// The caller must store it inside the process's descriptor so that the
/// `Drop` impl runs on `reap_zombies` and reclaims every frame allocated
/// for code, data, and intermediate page tables.
pub struct LoadedElf {
    /// Entry-point virtual address.
    pub entry: u64,
    /// Page table for the loaded process (TTBR0 value).
    pub ttbr0: u64,
    /// Owning page table — keep alive for the lifetime of the process.
    pub page_table: ProcessPageTable,
}

/// Errors that can occur during ELF loading.
#[derive(Debug)]
pub enum ElfError {
    /// Not a valid ELF file.
    InvalidMagic,
    /// Not a 64-bit ELF.
    Not64Bit,
    /// Not little-endian.
    NotLittleEndian,
    /// Not an `AArch64` binary.
    WrongArch,
    /// File is too small to contain headers.
    TooSmall,
    /// A `PT_LOAD` segment exceeds the file bounds.
    SegmentOutOfBounds,
    /// Could not allocate physical frames for a segment.
    OutOfMemory,
}

/// Load an ELF64 binary from `image` into a fresh per-process page table.
///
/// Returns the entry point and TTBR0 value for the new process.
pub fn load_elf(image: &[u8]) -> Result<LoadedElf, ElfError> {
    let ehdr_size = core::mem::size_of::<Elf64Ehdr>();
    if image.len() < ehdr_size {
        return Err(ElfError::TooSmall);
    }

    // Parse header
    // Safety: image.len() >= size_of::<Elf64Ehdr>() checked above; the header read stays in bounds (unaligned read tolerated by the MMU config).
    let ehdr = unsafe { &*image.as_ptr().cast::<Elf64Ehdr>() };

    // Validate magic
    if ehdr.e_ident[0..4] != ELF_MAGIC {
        return Err(ElfError::InvalidMagic);
    }
    if ehdr.e_ident[4] != ELFCLASS64 {
        return Err(ElfError::Not64Bit);
    }
    if ehdr.e_ident[5] != ELFDATA2LSB {
        return Err(ElfError::NotLittleEndian);
    }
    if ehdr.e_machine != EM_AARCH64 {
        return Err(ElfError::WrongArch);
    }

    let phdr_size = core::mem::size_of::<Elf64Phdr>();
    let ph_offset = ehdr.e_phoff as usize;
    let ph_count = ehdr.e_phnum as usize;

    // Overflow-checked: a crafted e_phoff/e_phnum must not wrap past image.len()
    // and let the per-phdr deref below read out of bounds.
    let ph_table_end = ph_count
        .checked_mul(phdr_size)
        .and_then(|b| ph_offset.checked_add(b))
        .ok_or(ElfError::TooSmall)?;
    if ph_table_end > image.len() {
        return Err(ElfError::TooSmall);
    }

    // Create a new page table for this process
    let pt = ProcessPageTable::new().ok_or(ElfError::OutOfMemory)?;

    // Map each PT_LOAD segment
    for i in 0..ph_count {
        // (1) The file region must lie within the image (overflow-checked).
        // (2) p_filesz must not exceed p_memsz — else the copy_nonoverlapping
        //     below writes file_size bytes into a buffer allocated for mem_size
        //     pages (kernel heap overflow).
        // (3) The segment must map strictly inside user VA space and not
        //     overflow — a low/huge p_vaddr could otherwise install pages over
        //     the kernel's shared L1 entries in the process page table.
        const USER_VA_END: usize = 0x80_0000_0000; // top of the 39-bit user VA space

        // Safety: ph_offset + i*phdr_size was validated against image.len() above (phnum/phentsize checks).
        let phdr_ptr = unsafe { image.as_ptr().add(ph_offset + i * phdr_size) };
        // Safety: phdr_ptr points inside `image` per the bounds check above.
        let phdr = unsafe { &*phdr_ptr.cast::<Elf64Phdr>() };

        if phdr.p_type != PT_LOAD {
            continue;
        }

        let file_offset = phdr.p_offset as usize;
        let file_size = phdr.p_filesz as usize;
        let mem_size = phdr.p_memsz as usize;
        let vaddr = phdr.p_vaddr;

        let file_end = file_offset
            .checked_add(file_size)
            .ok_or(ElfError::SegmentOutOfBounds)?;
        let seg_va_end = (vaddr as usize)
            .checked_add(mem_size)
            .ok_or(ElfError::SegmentOutOfBounds)?;
        if file_end > image.len()
            || file_size > mem_size
            || (vaddr as usize) < crate::kernel::vm::USER_VA_START
            || seg_va_end > USER_VA_END
        {
            return Err(ElfError::SegmentOutOfBounds);
        }

        let flags = UserMapFlags {
            writable: phdr.p_flags & PF_W != 0,
            executable: phdr.p_flags & PF_X != 0,
        };

        // Allocate physical pages for the segment
        let page_size = memory::PAGE_SIZE_4K;
        let total_pages = mem_size.div_ceil(page_size);
        let phys_base = frame_allocator::PAGE_FRAMES
            .alloc_frames(total_pages)
            .ok_or(ElfError::OutOfMemory)?;

        // Zero the allocated memory
        // Safety: phys_base covers total_pages freshly allocated frames owned by this loader; zeroing them is the documented handout scrub.
        unsafe {
            core::ptr::write_bytes(phys_base as *mut u8, 0, total_pages * page_size);
        }

        // Copy file data
        if file_size > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    image.as_ptr().add(file_offset),
                    phys_base as *mut u8,
                    file_size,
                );
            }
        }

        // Map pages into the process page table.  Propagate a mapping failure
        // (e.g. an intermediate L2/L3 table could not be allocated) instead of
        // ignoring it — otherwise the segment is left partially mapped, the
        // frames leak, and the process runs with an unmapped hole.
        for page_idx in 0..total_pages {
            let page_va = vaddr as usize + page_idx * page_size;
            let page_pa = phys_base + page_idx * page_size;
            if pt.map_user_page_4k(page_va, page_pa, flags).is_err() {
                return Err(ElfError::OutOfMemory);
            }
        }
    }

    let ttbr0 = pt.ttbr0();

    Ok(LoadedElf {
        entry: ehdr.e_entry,
        ttbr0,
        page_table: pt,
    })
}
