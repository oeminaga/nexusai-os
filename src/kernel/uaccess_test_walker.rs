//! Host-side stub for the AArch64 page-table walker.
//!
//! Pulled in via `#[cfg(test)] #[path = ...]` from `uaccess.rs` so the
//! pure-logic validation tests can exercise `copy_from_user` /
//! `copy_to_user` end-to-end on the host without dereferencing any
//! TTBR0-resident page tables (which don't exist outside the kernel).
//!
//! The stub is permissive on purpose: any range that survives
//! `validate_user_range` is treated as mapped.  Tests therefore only
//! assert on the validation gate's behaviour; the in-kernel walker
//! provides the actual safety property.

use super::{AccessDir, UserAccessError};

#[allow(dead_code)]
pub unsafe fn walk_page(_ttbr0: u64, _va: usize, _dir: AccessDir) -> Result<(), UserAccessError> {
    Ok(())
}

pub unsafe fn validate_pages(
    _ttbr0: u64,
    _user_ptr: usize,
    _len: usize,
    _dir: AccessDir,
) -> Result<(), UserAccessError> {
    Ok(())
}
