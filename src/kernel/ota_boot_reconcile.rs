// src/kernel/ota_boot_reconcile.rs — pure boot-state reconciliation (OTA-4a)
//
// RFC 0002 Phase 4 / design-and-contracts.md §D2 (2026-09-29, gap-ota-real
// media): the BCB (plus the measured-boot handoff on RK3588) is the source
// of truth for slot identity, not the kernel's own `/ota/state.bin` — that
// blob lives in EFS2, which reformats fail-soft on any mount error, and the
// skeleton cannot read it at all.  This module computes, from three plain
// snapshots, which of nine `BootVerdict`s the kernel should act on.  It is
// deliberately a pure, dependency-light, host-testable module in the same
// family as `block_dev.rs` and `ota_doorbell_plan.rs`: no `crate::`
// imports, no allocation, no I/O, no panics.  The caller is `main.rs`'s
// boot sequence (OTA-4b): it builds `KernelView`/`BcbRead`/`BootedSlot`
// from `ota.rs`, `ota_doorbell::read_bcb_for_reconcile` and the
// `boot_measurement` handoff, and applies the verdict through
// `ota::adopt_boot_verdict` (+ `ota_probation::start` for `Probation`).
// The verdict NAMES and `reconcile()`'s signature are load-bearing for
// that wiring and must not be casually renamed.
//
// `TRIES_DEFAULT` below is a literal duplicate of
// `boot/rk3588-skeleton/src/bootctl.rs::TRIES_DEFAULT` (= 3) — the same
// "stay import-free" tradeoff `ota_doorbell_plan::bcb_slot_for` documents
// for the slot constants.  If bootctl.rs ever changes that value, this
// duplicate must be updated by hand; nothing automatically keeps them in
// sync.
#![allow(dead_code)]

pub const TRIES_DEFAULT: u8 = 3;

/// Sentinel for "no pending slot", matching `bootctl::SLOT_NONE` (0xFF) —
/// kept as a bare literal here for the same reason as `TRIES_DEFAULT`.
pub const SLOT_NONE: u8 = 0xFF;

/// What the kernel's own persisted OTA state (`/ota/state.bin`, OTA-owned
/// format v3) believes, going into reconcile.  Deliberately NOT a mirror of
/// `ota::OtaStage`'s full enum — that enum carries payload (digests,
/// manifests) this pure module has no business touching, and mirroring it
/// here would create a second place that must track every stage the real
/// enum ever grows.  Instead this is the minimal flat projection reconcile
/// actually branches on; OTA-4b's caller does the enum -> struct projection.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct KernelView {
    /// True when the persisted stage is `PendingBoot` (a candidate was
    /// staged and the kernel expects to be reconciling a probationary or
    /// freshly-rolled-back boot). False for `Normal`/`Confirmed`/any state
    /// that isn't "I staged something and rebooted".
    pub is_pending_boot: bool,
    /// Slot the kernel believes is currently active (0 = A, 1 = B).
    pub active_slot: u8,
    /// Slot the kernel believes it staged as a candidate, valid only when
    /// `is_pending_boot` is true.
    pub candidate_slot: u8,
    /// Manifest version the kernel expects `candidate_slot` to hold, valid
    /// only when `is_pending_boot` is true. Used to detect the power-cut
    /// window between persisting state and writing the BCB
    /// (`ota_doorbell.rs` write-order step 3->4).
    pub pending_version: u32,
    /// Monotonic downgrade floor the kernel currently enforces. `Adopted`
    /// reports a proposed new floor the caller raises to at least this
    /// value (never lowers it) — `max(min_accepted_manifest_version,
    /// bcb.slot_version[active])`.
    pub min_accepted_manifest_version: u32,
}

/// What was read from the BCB — both mirror copies already reconciled to
/// the single newest-valid one by `bootctl.rs`'s own pick-newest-valid
/// logic (D4). This is that winning block's relevant fields, not raw
/// sectors.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BcbRead {
    pub active_slot: u8,
    /// `SLOT_NONE` (0xFF) when nothing is staged — the same sentinel
    /// convention as `bootctl::BootControlBlock::pending_slot`, chosen over
    /// `Option<u8>` so this struct can be built directly from the real
    /// field without an Option wrap/unwrap at the OTA-4b call site.
    pub pending_slot: u8,
    pub tries_remaining: u8,
    pub slot_version: [u32; 2],
}

/// What the skeleton reported it actually booted, when known (RK3588 only
/// — `None` on legacy disk-less QEMU where there is no skeleton at all).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BootedSlot {
    pub slot: u8,
    /// From handoff v2 `FLAG_ROLLED_BACK`. Always false when
    /// `is_v1_handoff` is true (the bit doesn't exist in v1).
    pub rolled_back: bool,
    /// From handoff v2 `FLAG_FALLBACK`. Always false when `is_v1_handoff`.
    pub fallback: bool,
    /// From handoff v2 `FLAG_BCB_INVALID`. Always false when
    /// `is_v1_handoff`.
    pub bcb_invalid: bool,
    /// True when the handoff decoded as `format_version == 1` — the
    /// probation/rollback/fallback/invalid bits are unavailable (not just
    /// unset) and the booted slot's provenance must instead be inferred
    /// from the BCB's `tries_remaining` (see `reconcile()`).
    pub is_v1_handoff: bool,
}

/// Why `RolledBack` fired. Distinguishes the three BCB/handoff
/// configurations that all collapse to "the staged candidate did not
/// survive, and the floor must not rise" — kept distinct instead of a
/// single reason so OTA-5's health-gate audit record can say which one
/// happened without re-deriving it from a `BootVerdict` it no longer has.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RollbackCause {
    /// BCB `tries_remaining` is zero with the pending slot still staged,
    /// and the pending slot is NOT the one running. Either the kernel's
    /// reject (`abandon()`) zeroed it and the skeleton's rollback writeback
    /// has not landed, or there is no v2 handoff to tell (the ambiguous
    /// v1/no-handoff case, resolved conservatively to this cause). See
    /// `reconcile()`.
    TriesExhausted,
    /// Handoff v2 `FLAG_FALLBACK` — the skeleton fell back from a failed
    /// boot attempt, a distinct cause from plain tries-exhaustion.
    Fallback,
    /// The BCB's own pending slot was already cleared (`SLOT_NONE`) by the
    /// time the kernel observed it, with no stale kernel-side candidate
    /// version match — the BCB itself reports the rollback already
    /// happened, independent of any handoff.
    BcbReportedRollback,
}

/// The nine boot-reconciliation outcomes (design doc §D2). Every verdict
/// name and the function's signature are load-bearing for OTA-4b — do not
/// rename without updating that task's brief.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BootVerdict {
    /// Nothing pending; kernel and BCB agree; no handoff anomalies.
    Normal,
    /// The skeleton's first stage chose the BCB's pending slot this boot,
    /// so the health gate (`ota_probation`, OTA-5b) runs. Either
    /// `0 < tries_remaining < TRIES_DEFAULT`, or `tries_remaining == 0`
    /// with a v2 handoff naming the pending slot as the slot booted. The
    /// second case is the candidate's last probationary boot
    /// (`tries_left == 0`, I1, see `reconcile()`).
    Probation {
        slot: u8,
        version: u32,
        tries_left: u8,
    },
    /// The staged candidate did not survive. Effect intended for the
    /// caller (OTA-4b): `ota::trigger_rollback`, audit — the floor is
    /// never raised on this path.
    RolledBack {
        active: u8,
        abandoned_slot: u8,
        abandoned_version: u32,
        cause: RollbackCause,
    },
    /// Kernel says `PendingBoot` but the BCB's staged version for the
    /// candidate disagrees with what the kernel expected — a power cut
    /// landed between persisting state and writing the BCB. Effect
    /// intended for the caller: cancel, never confirm.
    StagedNotArmed,
    /// Kernel state is missing, replayed, or has diverged from the BCB.
    /// Adopt the BCB's active slot; `floor` is the proposed new downgrade
    /// floor — `max(kernel.min_accepted_manifest_version,
    /// bcb.slot_version[active])` — which the caller raises monotonically
    /// (never lowers).
    Adopted { active: u8, floor: u32 },
    /// BCB shows probation but the kernel's persisted state was lost —
    /// operator-only health-gate mode (enforcement is not this module's
    /// concern).
    PendingUnknownToKernel,
    /// BCB shows a pending slot with `tries_remaining == TRIES_DEFAULT`
    /// unchanged — no first-stage `choose()` ever ran against it (e.g.
    /// plain QEMU staged a candidate but booted without a real or
    /// simulated first stage). The caller must never confirm in this
    /// state.
    NotChosen,
    /// No valid BCB was readable from either mirror copy (bootctl.rs's
    /// pick-newest-valid already failed, or the handoff explicitly
    /// reported `FLAG_BCB_INVALID`).
    BcbInvalid,
    /// No BCB and no handoff at all — legacy disk-less QEMU, no skeleton.
    NoMedium,
}

/// Decide the boot verdict from the three independent snapshots. Pure: no
/// side effects, no I/O, totals over every input combination.
pub fn reconcile(
    kernel: KernelView,
    bcb: Option<BcbRead>,
    booted: Option<BootedSlot>,
) -> BootVerdict {
    let Some(bcb) = bcb else {
        return match booted {
            // The skeleton ran (it produced a handoff) but had no
            // valid BCB to read either — or it explicitly says so.
            Some(_) => BootVerdict::BcbInvalid,
            // No BCB and no handoff: legacy disk-less QEMU.
            None => BootVerdict::NoMedium,
        };
    };

    if let Some(b) = &booted {
        if b.bcb_invalid {
            return BootVerdict::BcbInvalid;
        }
    }

    let has_pending = bcb.pending_slot != SLOT_NONE;

    // Explicit handoff anomalies take priority over BCB-only inference,
    // since they come from what actually happened on *this* boot attempt.
    if let Some(b) = &booted {
        if !b.is_v1_handoff && (b.rolled_back || b.fallback) {
            let cause = if b.fallback {
                RollbackCause::Fallback
            } else {
                RollbackCause::BcbReportedRollback
            };
            // Abandoned slot/version: whichever slot the BCB still names
            // as pending (if any) is the one that failed; if the BCB has
            // already cleared it, fall back to reporting the booted slot
            // as the active side and the *other* slot's version as the
            // abandoned one is not knowable, so report 0 instead of
            // guessing — the caller is expected to already know this from
            // its own persisted candidate, this verdict only carries the
            // BCB-visible half.
            let (abandoned_slot, abandoned_version) = if has_pending {
                (
                    bcb.pending_slot,
                    bcb.slot_version[bcb.pending_slot as usize],
                )
            } else {
                (kernel.candidate_slot, kernel.pending_version)
            };
            return BootVerdict::RolledBack {
                active: bcb.active_slot,
                abandoned_slot,
                abandoned_version,
                cause,
            };
        }
    }

    if has_pending {
        if bcb.tries_remaining == TRIES_DEFAULT {
            // No `choose()` ever decremented this — never confirm.
            return BootVerdict::NotChosen;
        }
        if bcb.tries_remaining == 0 {
            // I1 (final whole-branch review, 2026-10-10): `choose()`
            // decrements BEFORE the boot it grants (tries 3 -> 2 -> 1 -> 0
            // over the three probationary boots) and writes that back. So
            // on the THIRD probationary boot the kernel running on the
            // candidate reads pending = candidate, tries = 0. That is not a
            // rollback: the candidate is the slot actually executing. The
            // rollback happens on the NEXT boot, when `choose()` sees
            // tries == 0, clears pending and boots `active_slot`.
            // Before this fix the case was mapped to
            // `RolledBack { TriesExhausted }`. `adopt_boot_verdict` then
            // recorded the running candidate as rolled back and never
            // started the health gate, so a candidate's third (last) chance
            // could never confirm.
            //
            // A v2 handoff carries the slot the skeleton actually booted
            // (`MeasurementHandoff::booted_slot`, set from
            // `BootDecision::slot` on every OTA-4a+ skeleton boot), and
            // that disambiguates. `booted.slot == pending_slot` means the
            // candidate is running its last probationary boot, so this is
            // `Probation { tries_left: 0 }` (or `PendingUnknownToKernel`
            // if the kernel lost its state, same as the tries > 0 case).
            // `booted.slot != pending_slot` means the candidate is not
            // running: the kernel's own `abandon()` (reject) zeroed tries
            // and the skeleton's rollback writeback has not landed yet, or
            // the skeleton fell back. That is still a rollback.
            //
            // This option was chosen over having the skeleton set
            // `FLAG_PROBATIONARY` and adding a `probationary` field to
            // `BootedSlot`. Comparing the booted slot needs no skeleton
            // change or reflash and no new `BootedSlot` field. It leaves
            // every existing verdict untouched: the only new outcome is v2
            // handoff + pending + tries == 0 + booted == pending. The
            // skeleton's handoff-flag comment in
            // `boot/rk3588-skeleton/src/main.rs` records this.
            //
            // Without a v2 handoff (plain QEMU, or a v1 skeleton) the
            // booted slot is unknown. That is the explicitly flagged
            // ambiguous case: "the candidate is on its last try" cannot be
            // told from "the candidate was abandoned and the rollback
            // writeback is pending". It is resolved conservatively to
            // RolledBack, never to a state that could look confirmable.
            let candidate_running = booted
                .as_ref()
                .is_some_and(|b| !b.is_v1_handoff && b.slot == bcb.pending_slot);
            if candidate_running {
                if !kernel.is_pending_boot {
                    return BootVerdict::PendingUnknownToKernel;
                }
                return BootVerdict::Probation {
                    slot: bcb.pending_slot,
                    version: bcb.slot_version[bcb.pending_slot as usize],
                    tries_left: 0,
                };
            }
            return BootVerdict::RolledBack {
                active: bcb.active_slot,
                abandoned_slot: bcb.pending_slot,
                abandoned_version: bcb.slot_version[bcb.pending_slot as usize],
                cause: RollbackCause::TriesExhausted,
            };
        }

        // 0 < tries_remaining < TRIES_DEFAULT: the first stage picked this
        // slot for a probationary boot.
        if !kernel.is_pending_boot {
            // BCB is on probation but the kernel's own state was lost.
            return BootVerdict::PendingUnknownToKernel;
        }
        return BootVerdict::Probation {
            slot: bcb.pending_slot,
            version: bcb.slot_version[bcb.pending_slot as usize],
            tries_left: bcb.tries_remaining,
        };
    }

    // No pending slot in the BCB.
    if kernel.is_pending_boot {
        // Kernel thinks a candidate is staged, but the BCB disagrees.
        if bcb.active_slot == kernel.candidate_slot
            && bcb.slot_version[bcb.active_slot as usize] == kernel.pending_version
        {
            // The candidate was promoted to active and the BCB cleared
            // pending cleanly — kernel state is simply stale relative to a
            // confirm that already happened; treat as adoption so the
            // floor catches up.
            return BootVerdict::Adopted {
                active: bcb.active_slot,
                floor: max_floor(
                    kernel.min_accepted_manifest_version,
                    bcb.slot_version[bcb.active_slot as usize],
                ),
            };
        }
        if bcb.slot_version[kernel.candidate_slot as usize] != kernel.pending_version {
            // Power cut between persisting PendingBoot and writing the
            // BCB: the BCB never got the kernel's staged version at all.
            return BootVerdict::StagedNotArmed;
        }
        // BCB pending is clear and versions match what the kernel staged,
        // but the BCB never shows a probation in progress — the staged
        // candidate was abandoned (rolled back) without a handoff anomaly
        // to confirm it (e.g. v1 skeleton, or QEMU with no skeleton).
        return BootVerdict::RolledBack {
            active: bcb.active_slot,
            abandoned_slot: kernel.candidate_slot,
            abandoned_version: kernel.pending_version,
            cause: RollbackCause::BcbReportedRollback,
        };
    }

    // Kernel is not expecting anything pending. Agreement check: if the
    // kernel's active slot matches the BCB's, and the floor already covers
    // the BCB's active version, this is the ordinary steady state.
    if kernel.active_slot == bcb.active_slot
        && kernel.min_accepted_manifest_version >= bcb.slot_version[bcb.active_slot as usize]
    {
        return BootVerdict::Normal;
    }

    // Kernel state is missing, replayed from before a confirm, or has
    // otherwise diverged from the BCB (active slot disagreement, or a
    // stale floor behind the BCB's active version). Adopt the BCB.
    BootVerdict::Adopted {
        active: bcb.active_slot,
        floor: max_floor(
            kernel.min_accepted_manifest_version,
            bcb.slot_version[bcb.active_slot as usize],
        ),
    }
}

/// [`reconcile`] for a caller that also knows whether a boot medium exists
/// at all. `reconcile()` maps "no readable BCB and no handoff" to
/// `NoMedium`, which (correctly) means "legacy disk-less QEMU: confirm
/// immediately". On QEMU there is never a handoff, though, so a medium that
/// IS present but whose two BCB copies both fail to decode looked exactly
/// like a disk-less boot. That would confirm a pending candidate no
/// `choose()` ever ran against, a narrow version of the original
/// "confirm in kmain" defect, on a corrupted disk (final whole-branch
/// review, 2026-10-10, minor finding). When the kernel is `PendingBoot` on a
/// present medium, this reports `BcbInvalid` instead, which never confirms
/// and cancels the stale pending boot (`ota::adopt_boot_verdict`). A
/// present but blank disk with nothing pending keeps `NoMedium`. A fresh
/// scratch disk has never had a BCB, and calling it invalid on every boot
/// would only add noise.
pub fn reconcile_on_medium(
    kernel: KernelView,
    bcb: Option<BcbRead>,
    booted: Option<BootedSlot>,
    medium_present: bool,
) -> BootVerdict {
    let verdict = reconcile(kernel, bcb, booted);
    if verdict == BootVerdict::NoMedium && medium_present && kernel.is_pending_boot {
        BootVerdict::BcbInvalid
    } else {
        verdict
    }
}

/// Whether the EFS2 v5 -> v6 on-disk migration may run at this boot's
/// mount (R1, owner decision 2026-11-26: "the migration is deferred until
/// the running image is confirmed").  An OTA trial boot that migrated and
/// then failed probation would fall back to the previous slot, and a kernel
/// there older than c5acdf3f FORMATS a volume it cannot read.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FsMigrationGate {
    /// The running image is confirmed, or nothing is under OTA.
    Allow,
    /// A `choose()` granted a probationary boot of the BCB's pending slot
    /// (tries 2, 1 or 0 — the last try included): the running image is
    /// (or may be) the unconfirmed candidate.
    DeferProbation,
    /// The first stage read a BCB this kernel could not (or a v1 handoff
    /// that cannot say): confirmation state unknown.  BOUNDED by `fs`
    /// (migrates after `fs::DEFER_BOUND_BOOTS` such boots).
    DeferUnknown,
}

/// Decide [`FsMigrationGate`] from what exists OUTSIDE the volume, before
/// it is mounted: the BCB (`None` = no medium or both copies undecodable)
/// and the measured-boot handoff.  `/ota/state.bin` (the kernel's own view,
/// `KernelView`) lives inside the volume and is deliberately not an input —
/// the BCB is the source of truth for slot identity anyway (module header).
/// What the kernel learns after the mount is applied by `fs` instead
/// ([`trial_may_be_running`] -> `fs::note_ota_trial_pending`).
///
/// Deferral needs POSITIVE evidence of a trial boot (security review,
/// 2026-11-26): only a BCB that names a pending slot a `choose()` granted, or
/// a handoff that names the pending slot as booted, gives `DeferProbation` —
/// never overridden, a slot that never confirms is made loud after
/// `fs::DEFER_BOUND_BOOTS` boots.  An inconsistent picture gives
/// `DeferUnknown`, which `fs` BOUNDS: it migrates after
/// `fs::DEFER_BOUND_BOOTS` consecutive such boots (counted in the v5
/// superblock) or at the operator's `fs migrate CONFIRM`.
///
/// Allow needs the RUNNING slot to be the confirmed one (gate review I-1,
/// 2026-11-27).  The first stage boots slot A whenever it cannot decode the
/// BCB (`boot/rk3588-skeleton/src/main.rs`, `booted_slot = 0`), whatever
/// `active_slot` says, and the kernel's later read often succeeds — so on a
/// device whose active slot is B, one skeleton-side read failure runs slot
/// A's kernel (possibly a rejected candidate) while the BCB shows nothing
/// pending.  Migrating there and booting B's older kernel next would format
/// the volume.  So whenever a handoff names the booted slot (v1 or v2: the
/// slot field exists in both, only v2 has the flags — M-2), Allow requires
/// `booted == active` unless the pending rules below apply; anything else
/// is `DeferUnknown`.  Tries above `TRIES_DEFAULT` are no state any first
/// stage writes (corrupt or forged; `validate_slot_fields` does not bound
/// them): `DeferUnknown` unless a handoff names the pending slot as booted.
///
/// | #  | BCB (kernel read) | pending / tries | handoff                     | gate |
/// |----|-------------------|-----------------|-----------------------------|------|
/// | 1  | none              | -               | none (QEMU, no skeleton)    | Allow |
/// | 2  | none              | -               | v2, `bcb_invalid` set       | `DeferUnknown` (the skeleton booted its slot-A default) |
/// | 3  | none              | -               | v2, `bcb_invalid` clear     | `DeferUnknown` |
/// | 4  | none              | -               | v1                          | `DeferUnknown` |
/// | 5  | read              | nothing         | none                        | Allow |
/// | 6  | read              | nothing         | v1 / v2                     | booted == active: Allow; else `DeferUnknown` |
/// | 7  | read              | pending, 3      | none                        | Allow (no `choose()` ran; needs a failed skeleton writeback AND a lost handoff to be wrong) |
/// | 8  | read              | pending, 3      | v1                          | booted == pending: `DeferProbation`; booted == active: Allow; else `DeferUnknown` |
/// | 9  | read              | pending, 3      | v2, booted != pending       | booted == active: Allow; else `DeferUnknown` |
/// | 10 | read              | pending, 3      | v2, booted == pending       | `DeferProbation` |
/// | 11 | read              | pending, 2 / 1  | any                         | `DeferProbation` |
/// | 12 | read              | pending, 0      | v1 / v2, booted == pending  | `DeferProbation` (last try) |
/// | 13 | read              | pending, 0      | none / booted != pending    | `DeferProbation` (rollback whose writeback has not landed: safe direction) |
/// | 14 | read              | pending, > 3    | none / booted != pending    | `DeferUnknown` (corrupt); booted == pending: `DeferProbation` |
///
/// Deferral is the safe direction for the R1 hazard (a fallback to a
/// pre-c5acdf3f kernel formats v6): the volume stays a valid v5 volume every
/// kernel with the key can mount; only the P-1 v5 metadata leak persists
/// while deferred.  Residual (documented in the release rule,
/// `docs/development/releases.md`): the kernel cannot see the other slot's
/// kernel build, so a device that violates the rollout rule can still
/// migrate on a boot that is followed by a boot of an older kernel (row 7's
/// double fault; three unknown boots of rows 2-4/6/9/14 not separated by a
/// probation boot).
pub fn fs_migration_gate(bcb: Option<BcbRead>, booted: Option<BootedSlot>) -> FsMigrationGate {
    let Some(bcb) = bcb else {
        // Rows 1-4.  Gate review I-1 (2026-11-27): row 2 (`bcb_invalid`) was
        // Allow; that boot is the skeleton's slot-A default and can be a
        // non-active slot.
        return match booted {
            None => FsMigrationGate::Allow,
            Some(_) => FsMigrationGate::DeferUnknown,
        };
    };
    // Allow only when the running slot is the BCB's active slot (or no
    // handoff says otherwise: rows 5 and 7).
    let runs_active = booted.is_none_or(|b| b.slot == bcb.active_slot);
    if bcb.pending_slot == SLOT_NONE {
        // Rows 5, 6.
        return if runs_active {
            FsMigrationGate::Allow
        } else {
            FsMigrationGate::DeferUnknown
        };
    }
    // M-2 (2026-11-27): a v1 handoff's booted slot is valid too.
    if booted.is_some_and(|b| b.slot == bcb.pending_slot) {
        // Rows 8 (v1), 10, 12, 14 (booted == pending): the candidate runs.
        return FsMigrationGate::DeferProbation;
    }
    if bcb.tries_remaining > TRIES_DEFAULT {
        // Row 14.
        return FsMigrationGate::DeferUnknown;
    }
    if bcb.tries_remaining == TRIES_DEFAULT {
        // Rows 7, 8, 9: no `choose()` ran, so the active slot should run.
        return if runs_active {
            FsMigrationGate::Allow
        } else {
            FsMigrationGate::DeferUnknown
        };
    }
    // Rows 11, 13.
    FsMigrationGate::DeferProbation
}

/// Gate review I-2 (2026-11-27): whether, AFTER the mount, the kernel knows
/// an OTA trial is pending or may be running — its own `/ota/state.bin`
/// stage is `PendingBoot` (`kernel_pending_boot`, before adoption), or the
/// reconcile verdict is `Probation` / `PendingUnknownToKernel`.  Such a boot
/// must never count toward the `DeferUnknown` bound and refuses
/// `fs migrate CONFIRM` (`fs::note_ota_trial_pending`).
pub fn trial_may_be_running(kernel_pending_boot: bool, verdict: BootVerdict) -> bool {
    kernel_pending_boot
        || matches!(
            verdict,
            BootVerdict::Probation { .. } | BootVerdict::PendingUnknownToKernel
        )
}

/// Gate review M-3 (2026-11-27): a one-byte tag naming the trial the EFS2
/// probation count belongs to — from the pending slot's manifest version, so
/// a new trial restarts the count (v5 superblock byte 27).  Never 0 (0 = no
/// trial / no tag); 0 when the BCB names no (valid) pending slot.
/// Consecutive versions always differ; versions 255 apart collide, which
/// only continues a count (a louder warning, never a migration).
pub fn fs_trial_tag(bcb: Option<BcbRead>) -> u8 {
    let Some(bcb) = bcb else {
        return 0;
    };
    match bcb.slot_version.get(usize::from(bcb.pending_slot)) {
        Some(v) => (v % 255) as u8 + 1,
        None => 0,
    }
}

/// I4 (final whole-branch review, 2026-10-10): the `data_hash` of the
/// `ota/boot-verdict` audit record. Before this, every non-`Normal`
/// verdict logged the same record (`AuditResult::Success`, `data_hash`
/// 0), so the chain could not tell a rollback from an adoption from a
/// cancelled stage after the fact. Layout (u32, append-only; never
/// renumber a tag or cause):
///
/// | bits  | field                                                        |
/// |-------|--------------------------------------------------------------|
/// | 31:28 | verdict tag: 1 Normal, 2 Probation, 3 RolledBack,            |
/// |       | 4 StagedNotArmed, 5 Adopted, 6 PendingUnknownToKernel,       |
/// |       | 7 NotChosen, 8 BcbInvalid, 9 NoMedium                        |
/// | 27:24 | RolledBack cause: 1 TriesExhausted, 2 Fallback,              |
/// |       | 3 BcbReportedRollback; 0 otherwise                           |
/// | 23:20 | slot: Probation.slot / RolledBack.abandoned_slot /           |
/// |       | Adopted.active; 0xF when the verdict names none              |
/// | 19:16 | Probation.tries_left; RolledBack.active; 0 otherwise         |
/// | 15:0  | low 16 bits of Probation.version /                           |
/// |       | RolledBack.abandoned_version / Adopted.floor; 0 otherwise    |
pub fn audit_code(verdict: BootVerdict) -> u32 {
    const NO_SLOT: u32 = 0xF;
    let (tag, cause, slot, nibble, version): (u32, u32, u32, u32, u32) = match verdict {
        BootVerdict::Normal => (1, 0, NO_SLOT, 0, 0),
        BootVerdict::Probation {
            slot,
            version,
            tries_left,
        } => (2, 0, u32::from(slot), u32::from(tries_left), version),
        BootVerdict::RolledBack {
            active,
            abandoned_slot,
            abandoned_version,
            cause,
        } => (
            3,
            match cause {
                RollbackCause::TriesExhausted => 1,
                RollbackCause::Fallback => 2,
                RollbackCause::BcbReportedRollback => 3,
            },
            u32::from(abandoned_slot),
            u32::from(active),
            abandoned_version,
        ),
        BootVerdict::StagedNotArmed => (4, 0, NO_SLOT, 0, 0),
        BootVerdict::Adopted { active, floor } => (5, 0, u32::from(active), 0, floor),
        BootVerdict::PendingUnknownToKernel => (6, 0, NO_SLOT, 0, 0),
        BootVerdict::NotChosen => (7, 0, NO_SLOT, 0, 0),
        BootVerdict::BcbInvalid => (8, 0, NO_SLOT, 0, 0),
        BootVerdict::NoMedium => (9, 0, NO_SLOT, 0, 0),
    };
    (tag << 28)
        | ((cause & 0xF) << 24)
        | ((slot & 0xF) << 20)
        | ((nibble & 0xF) << 16)
        | (version & 0xFFFF)
}

/// Monotonic floor combinator: never lowers. `reconcile()` only ever
/// *proposes* the new value; the actual, authoritative monotonic raise
/// happens in the caller's persisted state (OTA-4b, `ota::raise_floor`).
fn max_floor(current: u32, candidate: u32) -> u32 {
    if candidate > current {
        candidate
    } else {
        current
    }
}
