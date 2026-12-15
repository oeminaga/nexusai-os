//! Boot-stack layout constants — the single documented mirror of the
//! `.boot_stack` reservation and per-core SP arithmetic in `src/boot.S`.
//! Host-testable so the arithmetic is checked; the asm/linker values MUST
//! match these. Crate-free / no MMIO.
//!
//! Layout (matches src/boot.S `.Lsecondary_cpu` and `.Lprimary_cpu`):
//!   secondary core N (N>=1): slot [start+(N-1)*1MiB, start+N*1MiB), SP grows
//!     down from start + N*1MiB.
//!   core 0: SP = `__boot_stack_end` (top); region [start+8MiB, start+12MiB) = 4MiB.
//! 8 secondary slots are reserved (cores 1..=7 + one unused) so core 0's SP at
//! `__boot_stack_end` leaves a clean 4 MiB above the secondary region.

/// Per-secondary boot stack (was 512 KiB in SP0; 1 MiB in SP1).
pub const SECONDARY_STACK_BYTES: usize = 1 << 20; // 1 MiB
/// Core 0 (primary) boot stack.
pub const PRIMARY_STACK_BYTES: usize = 4 << 20; // 4 MiB
/// Reserved secondary slots (cores 1..=7 + one unused).
pub const SECONDARY_SLOTS: usize = 8;
/// Total `.boot_stack` reservation = the `.space` directive in src/boot.S.
pub const BOOT_STACK_TOTAL_BYTES: usize =
    SECONDARY_SLOTS * SECONDARY_STACK_BYTES + PRIMARY_STACK_BYTES;
