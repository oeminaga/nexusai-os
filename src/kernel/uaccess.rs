//! User-space pointer access primitives (`copy_from_user` / `copy_to_user`).
//!
//! Background — vm/ipc multi-agent review (commit 7348d18) flagged that the
//! pipe / shm / signal syscall surface was passing raw `&[u8]` slices straight
//! through from EL0 register-frame arguments to `kernel::ipc`.  A malicious
//! user could supply a kernel-resident pointer (kernel BSS, heap, another
//! process's stack) and either read kernel memory back out of the pipe or
//! poison a pipe that another EL0 process subsequently reads — a direct path
//! to PHI / key disclosure across the security boundary.
//!
//! These primitives close that gap.  They do *two* things, in order:
//!
//!   1. **Range validation.**  The (`user_ptr`, `len`) tuple is rejected if it
//!      overflows `usize`, lies (in whole or in part) outside the calling
//!      process's user VA region, or addresses memory the kernel marks
//!      EL0-inaccessible.  See [`validate_user_range`].
//!
//!   2. **Page-table proof of mapping.**  When the calling process has its own
//!      [`crate::kernel::vm::ProcessPageTable`] (`ttbr0 != 0`) every 4 KiB
//!      page covered by the range is walked through the active TTBR0 and
//!      checked for an EL0-accessible (AP[1]=1) translation with the required
//!      direction (read for `copy_from_user`, write for `copy_to_user`).  If
//!      *any* page along the range is unmapped, kernel-only, or read-only when
//!      a write was requested, the call returns `Err(NotMapped)` *before* the
//!      copy starts.
//!
//! Limitations / TODOs:
//!
//!   * Fault-tolerant copy.  A page that the table-walker says is mapped can
//!     still SEA at access time (e.g. AT-fault, hardware error).  Catching
//!     that in-flight requires a fixup table the data-abort path can consult
//!     to bounce the kernel out of the copy with `Err(AccessFault)`.  That
//!     change is intentionally out-of-scope for this commit; the validation
//!     step alone closes the kernel-pointer disclosure CVE class.
//!
//!   * PAN.  `AArch64` `FEAT_PAN` (Privileged Access Never) blocks EL1 from
//!     touching EL0-accessible pages by default once enabled.  This kernel
//!     currently boots with PAN cleared in `SCTLR_EL1`, so a plain
//!     `core::ptr::copy_nonoverlapping` works.  Once PAN is turned on the
//!     copy paths must wrap the access in `msr pan, #0` … `msr pan, #1`
//!     with appropriate ISBs.  Tracked in vm.rs TODO(vm-pan).

#![allow(dead_code)]

use crate::kernel::vm::USER_VA_START;

/// `AArch64` 4 KiB page granule.  Kept private to this module; the kernel
/// otherwise refers to [`crate::kernel::memory::PAGE_SIZE_4K`].
const PAGE_SIZE: usize = 4096;

/// Highest VA representable in the 39-bit TTBR0 region this kernel configures
/// in `TCR_EL1.T0SZ = 25` (see `vm.rs::bootstrap_identity_map`).  Everything
/// above this is either unused or reserved for the kernel; user pointers must
/// not extend past it.
pub const USER_VA_END: usize = 1usize << 39;

/// User-pointer access errors, surfaced to syscall layers as `EFAULT`.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum UserAccessError {
    /// The (ptr, len) tuple is invalid: zero pointer with non-zero length,
    /// `ptr + len` overflows `usize`, or the range extends past the user VA
    /// region's upper bound.
    InvalidRange,
    /// The pointer (or some byte in the range) lies in kernel-owned VA.
    /// "Kernel-owned" here means **below** [`USER_VA_START`] — that low region
    /// holds the kernel's own identity map and the EL0 PTEs deny EL0 access,
    /// but a syscall that *takes* a user pointer must reject it before any
    /// kernel-mode read/write turns into a kernel-memory disclosure.
    KernelMemory,
    /// The range is in user VA but at least one 4 KiB page is not mapped, is
    /// not EL0-accessible, or is not writable when a write was requested.
    NotMapped,
    /// A data abort or external abort fired during the copy itself.  Reserved
    /// for the future fixup-handler path; not currently produced (validation
    /// alone catches the unmapped-page case).
    AccessFault,
}

/// Direction of a user-memory access; passed to the page-table walker so
/// `copy_to_user` can additionally check the EL0 PTE is writable.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AccessDir {
    Read,
    Write,
}

// ── Pure-logic validation (host-testable) ───────────────────────────────────

/// Validate that `[user_ptr, user_ptr + len)` is a structurally well-formed
/// user-VA range.  Does *not* consult any page table.
///
/// Pure: depends only on its arguments, so the host-side test harness can
/// exercise it directly via `#[path]`-included compilation.
///
/// Rules:
///
/// * `len == 0` → `Ok(())` (caller will treat as a no-op copy).
/// * `user_ptr == 0` with `len > 0` → `InvalidRange` (null is never a valid
///   user buffer; the EL0 layout deliberately leaves 0..[`USER_VA_START`)
///   inaccessible).
/// * `user_ptr.checked_add(len)` overflows → `InvalidRange`.
/// * `user_ptr < USER_VA_START` → `KernelMemory` (range starts inside the
///   kernel-only low VA window).
/// * `user_ptr + len > USER_VA_END` → `InvalidRange` (range extends past the
///   39-bit TTBR0 region this kernel configures).
pub fn validate_user_range(user_ptr: usize, len: usize) -> Result<(), UserAccessError> {
    if len == 0 {
        return Ok(());
    }
    if user_ptr == 0 {
        return Err(UserAccessError::InvalidRange);
    }
    let Some(end) = user_ptr.checked_add(len) else {
        return Err(UserAccessError::InvalidRange);
    };
    // Reject ranges that touch (or live entirely within) the kernel's low-VA
    // identity-map window.  USER_VA_START = 4 GiB by convention in this
    // kernel; anything below that is kernel-only.
    if user_ptr < USER_VA_START {
        return Err(UserAccessError::KernelMemory);
    }
    // Reject ranges that extend past the TTBR0 user VA limit (T0SZ=25 → 39
    // bits).  An end-of-range exactly at USER_VA_END is allowed (one-past).
    if end > USER_VA_END {
        return Err(UserAccessError::InvalidRange);
    }
    Ok(())
}

// ── Page-table walk (kernel-only, no_std) ───────────────────────────────────
//
// Cross-compiled into the bare-metal kernel only; the host-side test harness
// `#[cfg(not(test))]`-stubs it out below so the pure logic above can still
// link in `cargo test-host`.

#[cfg(not(test))]
mod walker {
    use super::{AccessDir, UserAccessError, PAGE_SIZE};

    /// Descriptor type bits (`AArch64` stage-1 4 KiB granule).
    const DESC_VALID_TABLE: u64 = 0b11;
    const DESC_VALID_BLOCK: u64 = 0b01;
    const DESC_VALID_PAGE: u64 = 0b11;
    /// AP[1] (bit 6) — when set, EL0 has access (read at minimum).
    const DESC_AP_EL0: u64 = 1 << 6;
    /// AP[2] (bit 7) — when set, the page is read-only at the chosen EL.
    const DESC_AP_RO: u64 = 1 << 7;
    /// 2 MiB block size — the L2-block descriptor PA mask.
    const L2_BLOCK_PA_MASK: u64 = 0x0000_FFFF_FFE0_0000;
    /// 4 KiB page PA mask (used for L1/L2 table pointers and L3 page output).
    const PAGE_PA_MASK: u64 = 0x0000_FFFF_FFFF_F000;

    /// Walk one VA through the active TTBR0 page table and confirm the page
    /// is mapped EL0-accessible (and writable if `dir == Write`).  Returns
    /// `Ok(())` on success, or `Err(NotMapped)` for any failure mode.
    ///
    /// # Safety
    ///
    /// `ttbr0` must be the physical address of a valid stage-1 L1 table, and
    /// the page-table memory it transitively points to must remain stable for
    /// the duration of this call.  Both invariants hold whenever the caller
    /// is running synchronously in the trapped EL0 thread's context — which
    /// is the only legitimate caller of `copy_from_user` / `copy_to_user`.
    pub unsafe fn walk_page(ttbr0: u64, va: usize, dir: AccessDir) -> Result<(), UserAccessError> {
        if ttbr0 == 0 {
            // No per-process page table installed.  Fall back to a coarse
            // "lies inside the frame allocator window" check so syscalls
            // issued before per-process address spaces are wired up still
            // get *some* validation.  See the syscall layer's
            // `validate_user_ptr` for the legacy guard this preserves.
            let fr = crate::kernel::memory::frame_allocator_range();
            if va >= fr.start && va < fr.end {
                return Ok(());
            }
            return Err(UserAccessError::NotMapped);
        }

        let l1_index = (va >> 30) & 0x1FF;
        let l2_index = (va >> 21) & 0x1FF;
        let l3_index = (va >> 12) & 0x1FF;

        // L1 entry: must be a table descriptor (block at L1 not used).
        let l1_ptr = (ttbr0 & PAGE_PA_MASK) as *const u64;
        // Safety: the pointer chain derives from the live TTBR0 page tables of the current EL0 context; index bits are masked to 9 and each table entry was validated as a descriptor above.
        let l1_entry = unsafe { l1_ptr.add(l1_index).read_volatile() };
        if l1_entry & 0b11 != DESC_VALID_TABLE {
            return Err(UserAccessError::NotMapped);
        }

        // L2 entry: either a 2 MiB block (final translation) or a table
        // pointing at an L3.
        let l2_phys = (l1_entry & PAGE_PA_MASK) as *const u64;
        // Safety: the pointer chain derives from the live TTBR0 page tables of the current EL0 context; index bits are masked to 9 and each table entry was validated as a descriptor above.
        let l2_entry = unsafe { l2_phys.add(l2_index).read_volatile() };
        match l2_entry & 0b11 {
            v if v == DESC_VALID_BLOCK => {
                // 2 MiB block descriptor — final translation at L2.  The same
                // EL0 / writable bits live in this descriptor as in an L3
                // page descriptor.
                check_el0_perms(l2_entry, dir)
            }
            v if v == DESC_VALID_TABLE => {
                let l3_phys = (l2_entry & PAGE_PA_MASK) as *const u64;
                // Safety: the pointer chain derives from the live TTBR0 page tables of the current EL0 context; index bits are masked to 9 and each table entry was validated as a descriptor above.
                let l3_entry = unsafe { l3_phys.add(l3_index).read_volatile() };
                if l3_entry & 0b11 != DESC_VALID_PAGE {
                    return Err(UserAccessError::NotMapped);
                }
                check_el0_perms(l3_entry, dir)
            }
            _ => Err(UserAccessError::NotMapped),
        }
    }

    /// Decode AP bits and confirm the descriptor allows EL0 access in the
    /// requested direction.
    fn check_el0_perms(desc: u64, dir: AccessDir) -> Result<(), UserAccessError> {
        if desc & DESC_AP_EL0 == 0 {
            // EL0-no-access — kernel-only mapping (the kernel installs all
            // its own L1 entries this way by leaving AP[1] clear).
            return Err(UserAccessError::NotMapped);
        }
        if dir == AccessDir::Write && desc & DESC_AP_RO != 0 {
            return Err(UserAccessError::NotMapped);
        }
        let _ = L2_BLOCK_PA_MASK; // silence dead_const lint when only PAGE_PA_MASK is used
        Ok(())
    }

    /// Validate that *every* 4 KiB page covered by `[user_ptr, user_ptr+len)`
    /// is mapped with EL0 permission for the requested direction.
    pub unsafe fn validate_pages(
        ttbr0: u64,
        user_ptr: usize,
        len: usize,
        dir: AccessDir,
    ) -> Result<(), UserAccessError> {
        if len == 0 {
            return Ok(());
        }
        let first_page = user_ptr & !(PAGE_SIZE - 1);
        let end = user_ptr + len; // overflow already rejected by caller
        let last_page = (end - 1) & !(PAGE_SIZE - 1);
        let mut page = first_page;
        loop {
            // Safety: walk_page's contract — page iterates first_page..=last_page of the validated user range.
            unsafe { walk_page(ttbr0, page, dir)? };
            if page == last_page {
                break;
            }
            page += PAGE_SIZE;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "uaccess_test_walker.rs"]
mod walker;

// ── Public copy primitives ──────────────────────────────────────────────────

/// Validate a user buffer without copying it. Legacy syscall handlers use this
/// before constructing a slice directly, so they get the same range and TTBR0
/// permission proof as the copy primitives instead of only a VA-window check.
pub fn validate_user_buffer(
    user_ptr: usize,
    len: usize,
    dir: AccessDir,
) -> Result<(), UserAccessError> {
    validate_user_range(user_ptr, len)?;
    if len == 0 {
        return Ok(());
    }
    let ttbr0 = crate::arch::aarch64::read_ttbr0() & 0x0000_FFFF_FFFF_F000;
    // Safety: this is a synchronous syscall in the address space being walked.
    unsafe { walker::validate_pages(ttbr0, user_ptr, len, dir) }
}

/// Copy `len` bytes from EL0 user memory at `user_ptr` into a kernel buffer.
///
/// The caller is the **calling EL0 thread's syscall context** — i.e. `TTBR0_EL1`
/// still references that thread's address space.  Steps:
///
///   1. [`validate_user_range`] — reject malformed (ptr, len) pairs.
///   2. [`walker::validate_pages`] — walk the active TTBR0 and confirm every
///      page is mapped EL0-readable.
///   3. `core::ptr::copy_nonoverlapping` — perform the copy itself.
///
/// On any failure the kernel buffer is left untouched (no partial copy).
///
/// # Safety
///
/// `user_ptr` is dereferenced if validation passes.  The caller MUST be in
/// the syscall context of the process whose page table is referenced by
/// `TTBR0_EL1`; calling this from an asynchronous kernel thread (e.g. an
/// IRQ handler) would walk an arbitrary address space.
pub unsafe fn copy_from_user(
    user_ptr: *const u8,
    len: usize,
    kernel_dst: &mut [u8],
) -> Result<(), UserAccessError> {
    if len > kernel_dst.len() {
        return Err(UserAccessError::InvalidRange);
    }
    validate_user_range(user_ptr as usize, len)?;
    if len == 0 {
        return Ok(());
    }
    let ttbr0 = crate::arch::aarch64::read_ttbr0() & 0x0000_FFFF_FFFF_F000;
    // Safety: validate_user_range passed above; copy_from_user's contract (current EL0 context owns TTBR0).
    unsafe {
        walker::validate_pages(ttbr0, user_ptr as usize, len, AccessDir::Read)?;
        core::ptr::copy_nonoverlapping(user_ptr, kernel_dst.as_mut_ptr(), len);
    }
    Ok(())
}

/// Copy `len` bytes from a kernel buffer to EL0 user memory at `user_ptr`.
///
/// Same validation flow as [`copy_from_user`], but the per-page walk also
/// requires the EL0 PTE to be writable (AP[2] clear).
///
/// # Safety
///
/// Same context restriction as [`copy_from_user`]: must be called from the
/// syscall context of the EL0 thread that owns the address space currently
/// installed in `TTBR0_EL1`.
pub unsafe fn copy_to_user(
    user_ptr: *mut u8,
    len: usize,
    kernel_src: &[u8],
) -> Result<(), UserAccessError> {
    if len > kernel_src.len() {
        return Err(UserAccessError::InvalidRange);
    }
    validate_user_range(user_ptr as usize, len)?;
    if len == 0 {
        return Ok(());
    }
    let ttbr0 = crate::arch::aarch64::read_ttbr0() & 0x0000_FFFF_FFFF_F000;
    // Safety: validate_pages passed; copy_to_user's contract (current EL0 context owns TTBR0; writable check ran).
    unsafe {
        walker::validate_pages(ttbr0, user_ptr as usize, len, AccessDir::Write)?;
        core::ptr::copy_nonoverlapping(kernel_src.as_ptr(), user_ptr, len);
    }
    Ok(())
}

// ── Host-side stub for the page walker ─────────────────────────────────────
//
// In `cargo test-host` we don't have a real TTBR0 to walk, but we still want
// the validation logic to be exercised end-to-end (so tests can confirm that
// `validate_user_range` is the gate that rejects kernel pointers, overflow,
// etc., before a host-mode page-walk would NPE).  The stub crate-includes
// this module via `#[cfg(test)] #[path = ...]`; the on-target build uses the
// real `walker` module above.

// (No body here — the host-side stub lives in `uaccess_test_walker.rs` and is
// pulled in via `#[cfg(test)] #[path = ...]` above.)

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_length_is_ok() {
        assert!(validate_user_range(0, 0).is_ok());
        assert!(validate_user_range(USER_VA_START, 0).is_ok());
        assert!(validate_user_range(0xDEAD_BEEF_DEAD_BEEFusize, 0).is_ok());
    }

    #[test]
    fn null_ptr_with_len_rejected() {
        assert_eq!(
            validate_user_range(0, 1),
            Err(UserAccessError::InvalidRange)
        );
    }

    #[test]
    fn overflow_rejected() {
        // ptr + len overflows usize.
        assert_eq!(
            validate_user_range(usize::MAX, 1),
            Err(UserAccessError::InvalidRange)
        );
        assert_eq!(
            validate_user_range(usize::MAX - 10, 100),
            Err(UserAccessError::InvalidRange)
        );
    }

    #[test]
    fn kernel_low_va_rejected() {
        // Anything below USER_VA_START is kernel-only.
        assert_eq!(
            validate_user_range(0x4000_0000, 16),
            Err(UserAccessError::KernelMemory)
        );
        assert_eq!(
            validate_user_range(USER_VA_START - 1, 1),
            Err(UserAccessError::KernelMemory)
        );
    }

    #[test]
    fn range_past_user_va_end_rejected() {
        // A range that crosses the 39-bit TTBR0 limit.
        assert_eq!(
            validate_user_range(USER_VA_END - 1, 2),
            Err(UserAccessError::InvalidRange)
        );
    }

    #[test]
    fn well_formed_user_range_ok() {
        assert!(validate_user_range(USER_VA_START, 1).is_ok());
        assert!(validate_user_range(USER_VA_START + PAGE_SIZE, 4096).is_ok());
        // Exactly up to (one-past) the limit is acceptable.
        assert!(validate_user_range(USER_VA_END - 1024, 1024).is_ok());
    }

    #[test]
    fn copy_from_user_zero_len_skips_walk() {
        // len == 0 must short-circuit before the (host-stub) walker runs.
        let mut dst = [0u8; 8];
        // Safety: len == 0 means the pointer is never dereferenced.
        let r = unsafe { copy_from_user(core::ptr::null::<u8>(), 0, &mut dst) };
        assert!(r.is_ok());
    }

    #[test]
    fn copy_from_user_rejects_undersized_dst() {
        let mut dst = [0u8; 4];
        // Safety: validation rejects before any deref.
        let r = unsafe { copy_from_user(USER_VA_START as *const u8, 8, &mut dst) };
        assert_eq!(r, Err(UserAccessError::InvalidRange));
    }

    #[test]
    fn copy_to_user_rejects_undersized_src() {
        let src = [0u8; 4];
        let r = unsafe { copy_to_user(USER_VA_START as *mut u8, 8, &src) };
        assert_eq!(r, Err(UserAccessError::InvalidRange));
    }

    #[test]
    fn copy_from_user_rejects_kernel_ptr() {
        let mut dst = [0u8; 8];
        // Safety: validation rejects before any deref.
        let r = unsafe { copy_from_user(0x4000_0000 as *const u8, 8, &mut dst) };
        assert_eq!(r, Err(UserAccessError::KernelMemory));
    }

    #[test]
    fn copy_to_user_rejects_overflow() {
        let src = [0u8; 8];
        let r = unsafe { copy_to_user(usize::MAX as *mut u8, 8, &src) };
        assert_eq!(r, Err(UserAccessError::InvalidRange));
    }
}
