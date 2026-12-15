//! OTA-5b — pure `deliver()` refusal gates (probation in flight; and, since
//! the C2 fix of the final whole-branch review, 2026-10-10, the kernel/BCB
//! agreement gate), split out of `ota_doorbell.rs` for the same reason
//! `ota_required_mask.rs` was split out of `ota_probation.rs`:
//! `ota_doorbell.rs::deliver()` pulls
//! in `net`/`block_dev`/`ota`/`ota_artifact`/crypto and cannot compile for
//! the host target, so the actual regression surface this guards against
//! (the refusal condition itself — inverted logic, or a call site that
//! slips past it) would otherwise be untestable without mounting that
//! entire dependency chain for a one-line check. `core`-only, no
//! allocation, no I/O, no `crate::` imports.
#![allow(dead_code)]

/// Mirrors the meaning of `ota_doorbell::DeliverError::ProbationActive`
/// without needing that (non-pure) enum here. `ota_doorbell.rs::deliver()`
/// maps this back to its own `DeliverError::ProbationActive` at its one
/// call site, right before any artifact parsing or I/O.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ProbationActive;

/// `deliver()`'s first gate: refuse staging a NEW OTA candidate while one
/// is still on health probation, regardless of which slot it targets —
/// distinct from the kernel/BCB `StateDiverged` same-slot refusal further
/// down the real pipeline.
pub fn refuse_if_probation_active(active: bool) -> Result<(), ProbationActive> {
    if active {
        Err(ProbationActive)
    } else {
        Ok(())
    }
}

/// Why `deliver()`'s kernel/BCB agreement gate refused. Every variant maps
/// to `ota_doorbell::DeliverError::StateDiverged`. The split exists so the
/// host tests can pin exactly which condition fired.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Diverged {
    /// The kernel is already `PendingBoot`: one unconfirmed candidate at a
    /// time. A second `deliver()` must not re-arm over it.
    PendingBoot,
    /// The kernel's active slot disagrees with the BCB's.
    ActiveSlotMismatch,
    /// The kernel would stage into its own active slot (candidate ==
    /// active). There is nothing to roll back to, and the BCB's
    /// `try_stage` refuses it too.
    CandidateIsActive,
}

/// The kernel-side half of the agreement gate, checked at the very top of
/// `deliver()`, BEFORE `ota::verify_artifact`.
///
/// C2 (final whole-branch review, 2026-10-10): `verify_artifact`
/// unconditionally overwrites `STAGE` (`Verifying`, then `Failed` on any
/// reject) on entry. The old gate read `ota::snapshot().stage` after
/// verify had already run, so its `PendingBoot` refusal could never fire.
/// A second delivery silently re-armed over an unconfirmed one, and a
/// rejected artifact clobbered a live `PendingBoot` to `Failed` in RAM.
/// `deliver()` now samples the stage once on entry and refuses here,
/// before any mutation.
pub fn refuse_if_pending_boot(kernel_pending_boot: bool) -> Result<(), Diverged> {
    if kernel_pending_boot {
        Err(Diverged::PendingBoot)
    } else {
        Ok(())
    }
}

/// The full agreement gate, checked once the BCB has been read: the kernel
/// is not mid-`PendingBoot`, its active slot matches the BCB's, and the
/// candidate it would stage into is not its active slot. Slot numbers use
/// the shared 0 = A / 1 = B encoding of `ota::Slot` and `bootctl`.
/// `deliver()` still calls `BootControlBlock::try_stage` afterwards as a
/// second line of defence. Given `kernel_active == bcb_active`, the two
/// agree on `CandidateIsActive`.
pub fn check_agreement(
    kernel_pending_boot: bool,
    kernel_active: u8,
    kernel_candidate: u8,
    bcb_active: u8,
) -> Result<(), Diverged> {
    refuse_if_pending_boot(kernel_pending_boot)?;
    if kernel_active != bcb_active {
        return Err(Diverged::ActiveSlotMismatch);
    }
    if kernel_candidate == kernel_active {
        return Err(Diverged::CandidateIsActive);
    }
    Ok(())
}
