// src/kernel/ota_doorbell.rs — kernel→BCB doorbell + OTA delivery path
//
// RFC 0002 Phase 3 (kernel doorbell, 2026-08-13): the first LIVE caller of
// the `ota.rs` state machine.  Until this module landed, `verify_artifact` /
// `stage_candidate` / `mark_pending_boot` / `confirm_boot_success` were pure
// functions with no I/O anywhere — the RFC's status note literally said "the
// kernel OTA machine still has no live delivery caller, so the kernel→BCB
// doorbell lands with the delivery path".  This is that landing.
//
// Layering contract: `ota.rs` stays PURE (state machine + crypto gates);
// `ota_doorbell_plan.rs` stays PURE (write geometry, host-test-includable);
// `ota_doorbell_gate.rs` stays PURE (the refusal gates `deliver()` applies);
// `ota_bcb_io.rs` is the one BCB read/modify/durable-write path, pure over
// the C-BLK trait. The I/O lives here: HTTP fetch over the kernel TCP
// client, candidate-slot image write and read-back, `/ota/state.bin`
// persistence through the kernel FS, and the mirrored A/B boot-control
// block (BCB, `boot_control::BCB_LBA` 16383 + `BCB_MIRROR_LBA` 16382)
// shared with the RK3588 skeleton. All block I/O goes through the C-BLK
// boot medium (`block_dev::boot_medium()`, OTA-1/4b): virtio-blk on QEMU,
// the boot microSD (DWMMC) on RK3588 `blk-tf-sdmmc` builds, behind the
// write fence below the OTA window.
//
// # Write order (power-cut safety — mirrors ota.rs:1-27 atomic-switch contract)
//
// 1. Write the image bytes to the CANDIDATE slot region FIRST.  Never arm
//    any pointer at an unwritten slot: a power cut after the BCB write but
//    before the image write would otherwise boot garbage.
// 2. `stage_candidate` → `mark_pending_boot` (ota.rs state transitions).
// 3. Persist `export_persistent_state()` to /ota/state.bin — the contract
//    REQUIRES this write to complete before the BCB is touched.
// 4. Write the BCB (.stage(slot, version)) LAST: the moment the skeleton
//    can observe pending=slot, everything it needs to boot that slot
//    (image bytes, persistent blob) is already on stable storage.
//
// A power cut between steps lands in a safe state at every boundary: before
// (3) the blob still shows the old stage so the next boot ignores the
// half-written slot; between (3) and (4) the blob says PendingBoot but the
// BCB never got the candidate's version, so the skeleton boots the old
// slot and the next boot's reconcile reports `BootVerdict::StagedNotArmed`,
// whose effect is `ota::cancel_pending_boot()` + persist (final whole-branch
// review, 2026-10-10, C2) — the candidate is dropped, never confirmed, and
// the next `ota install`/`ota fetch` is accepted. (Before that fix nothing
// settled it: the stale PendingBoot stayed persisted forever.) A failed or
// unflushed step-4 write is cancelled the same way, immediately, inside
// `deliver()`.
//
// Disk-less operation (plain `make run` without -drive, the existing
// test-cli target) is fully supported: every block-I/O path starts from
// `block_dev::boot_medium()` and fails (`DeliverError::NoMedium`) or skips
// (`BcbUpdateOutcome::NoMedium`) cleanly when it is `None`, never panics.
//
// Compliance traceability: delivery/staging/confirmation transitions emit
// audit-chain records (`audit.rs`, UCF AC-005 / SOC2 CC7.2 family, HIPAA
// §164.312(b)) with `AuditAction::ConfigChange` — the closest existing
// action class for a system-configuration mutation; no new audit
// infrastructure was added.

use alloc::format;
use alloc::vec::Vec;

use crate::drivers::uart::Uart;
use crate::kernel::{
    audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES},
    block_dev::{self, BlockDevice},
    boot_control::{self, BootControlBlock},
    fs, net, net_policy, ota, ota_artifact,
    ota_bcb_io::{self, BcbUpdateOutcome, OnBothInvalid},
    ota_boot_reconcile, ota_doorbell_gate, ota_doorbell_plan as plan,
};

/// Where the atomic-switch contract's persistent blob lives (same path the
/// boot-time import in main.rs reads).
const OTA_STATE_PATH: &str = "/ota/state.bin";

/// Fetch cap for the signed artifact blob: fixed header + max payload +
/// fixed trailer.  Anything larger is structurally impossible for a valid
/// NXOTAMF1 artifact, so this bounds the HTTP buffer regardless of what the
/// server claims.  `pub` (OTA-4b): the `ota install` CLI subcommand reads
/// an artifact file from the kernel FS into a buffer capped at this same
/// bound, rather than inventing a second limit.
// PQC-4a (2026-10-11): the hybrid NXOTAMF2 trailer is 3437 B, so the cap
// is the larger envelope's maximum (header 25 + 64 KiB payload + 3437).
pub const MAX_ARTIFACT_BYTES: usize = ota_artifact::MAX_ARTIFACT_BYTES_ANY;

/// Wall-clock fetch deadline and idle-poll escape hatch, mirroring the
/// weather.rs fetch loop (the image leg can be tens of MiB, hence 30 s).
const OTA_HTTP_TIMEOUT_MS: u64 = 30_000;
const OTA_HTTP_IDLE_MAX_POLLS: usize = 500_000;
/// Console stays responsive during long fetches (weather.rs precedent).
const OTA_COOP_INPUT_POLL_INTERVAL: usize = 32;

/// Audit resource label; `user_id` `u32::MAX` marks kernel/system-initiated
/// records, matching the prompts.rs convention.
const AUDIT_RESOURCE: &str = "ota/doorbell";

/// Why a delivery attempt failed.  Each variant maps to one operator-visible
/// reason string (`as_str`); the CLI prints it as `ota fetch: failed (<…>)`.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum DeliverError {
    /// NXOTAMF1 structural parse rejected the blob.
    ArtifactMalformed,
    /// Image failed the pre-crypto structural checks (size/shape).
    ImageRejected(plan::ImageRejection),
    /// `ota::verify_artifact` refused (signature/hash/floor — see
    /// `ota::snapshot().last_error` for the crypto detail).
    VerifyFailed,
    /// No boot medium attached at all (`block_dev::boot_medium()` returned
    /// `None` — plain `make run` with no `-drive`, test-cli, or no DWMMC
    /// card on RK3588).  OTA-4b: renamed from `NoDisk` now that the medium
    /// may be virtio-blk OR the RK3588 boot SD, not just virtio.
    NoMedium,
    /// `ota::snapshot().candidate_slot` was not A/B — corrupted state.
    InvalidSlot,
    /// Candidate slot region extends past the attached disk.
    SlotBeyondDisk,
    /// Write to the candidate slot failed.
    ImageWriteFailed,
    /// `ota::stage_candidate` rejected (image re-binding mismatch).
    StageRejected,
    /// `ota::mark_pending_boot` rejected (stage not Staged).
    PendingBootRejected,
    /// /ota/state.bin persist failed AFTER `mark_pending_boot` — the
    /// atomic-switch contract is violated; operator must NOT reboot.
    StatePersistFailed,
    /// BCB sector write failed after everything else succeeded.
    BcbWriteFailed,
    /// The OTA window (BCB pair + both slots, LBA 16382..147456) intersects the
    /// mounted EFS2 region on the same boot medium — writing would
    /// corrupt the filesystem (gap review 2026-10-10, N1).  Reformat the
    /// disk ≥ 128 MiB so the FS mounts past the window.  OTA-4b: this is
    /// the SAME check the plan module's `region_overlaps_ota_window`
    /// performs (via `ota_window_overlaps_fs`) — a separate
    /// `WindowConflict` variant was considered and rejected as a redundant
    /// alias for this one, not a distinct failure mode.
    OverlapsFilesystem,
    /// OTA-4b (kernel↔BCB agreement gate, `ota_doorbell_gate`): the
    /// kernel is already mid-`PendingBoot` (a second `deliver()` must not
    /// re-arm over an unconfirmed one — checked on entry, before
    /// `verify_artifact` touches the stage, C2), its active slot disagrees
    /// with the BCB's, or its candidate slot equals its active slot
    /// (`BootControlBlock::try_stage` refuses that too).  Refusing here,
    /// before any write, is strictly safer than racing a stage against
    /// state the BCB and the kernel no longer agree on.  Since the C2 fix
    /// no boot verdict leaves the kernel in one of these states without a
    /// way out: `ota::adopt_boot_verdict` re-derives the candidate on
    /// `Adopted` and cancels a `PendingBoot` that can never be confirmed.
    StateDiverged,
    /// OTA-4b: the SHA-256 of the just-written candidate-slot sectors,
    /// re-read from the medium, did not match the artifact's
    /// `image_sha256`.  Returned BEFORE any `ota.rs` state transition or
    /// BCB write, so a corrupted write is never armed for boot.
    ReadbackMismatch,
    /// OTA-5b: a health-gated probation is mid-flight for the
    /// already-pending-boot candidate. Staging a NEW candidate onto
    /// whichever slot is free while the current one is still proving
    /// itself would let a confirm/reject decision race a second delivery
    /// — refuse unconditionally until `ota_probation::probation_active()`
    /// clears (confirm or reject), regardless of which slot the new
    /// candidate targets. Distinct from `StateDiverged`'s
    /// `candidate == active` same-slot refusal: this one blocks ANY new
    /// cycle, same slot or not, purely because one is still on probation.
    ProbationActive,
    /// Owner decision 2 (2026-11-26): the boot is DEGRADED — the volume
    /// did not mount and the FS runs on the RAM store.  `/ota/state.bin`
    /// and the simulated monotonic floor would restart from genesis in RAM
    /// (replay protection weakened), and `fs::virtio_region` reports no
    /// region, so the OTA-window overlap check would pass blind (a legacy
    /// base-0 volume overlaps the window).  Refused until resolved.
    PersistenceOff,
}

impl DeliverError {
    pub fn as_str(self) -> &'static str {
        match self {
            DeliverError::ArtifactMalformed => "artifact malformed",
            DeliverError::ImageRejected(reason) => reason.as_str(),
            DeliverError::VerifyFailed => "artifact verification failed",
            DeliverError::NoMedium => "no boot medium attached",
            DeliverError::InvalidSlot => "candidate slot state corrupt",
            DeliverError::SlotBeyondDisk => "candidate slot region beyond disk capacity",
            DeliverError::ImageWriteFailed => "candidate slot write failed",
            DeliverError::StageRejected => "stage_candidate rejected",
            DeliverError::PendingBootRejected => "mark_pending_boot rejected",
            DeliverError::StatePersistFailed => "ota state persist failed — DO NOT REBOOT",
            DeliverError::BcbWriteFailed => "boot-control block write failed",
            DeliverError::OverlapsFilesystem => {
                "OTA window overlaps the mounted filesystem on this disk (use a >=128 MiB disk)"
            }
            DeliverError::StateDiverged => {
                "kernel/BCB state diverged — refusing to stage over unconfirmed or mismatched state"
            }
            DeliverError::ReadbackMismatch => {
                "post-write readback digest mismatch — candidate slot write aborted"
            }
            DeliverError::PersistenceOff => {
                "filesystem persistence is off (volume did not mount); resolve it first"
            }
            DeliverError::ProbationActive => {
                "a candidate is still on health probation — confirm or reject it before staging another"
            }
        }
    }
}

/// Result of the boot-time confirm path (`confirm_pending_boot`).
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// No `PendingBoot` stage after the state import — normal boot.
    NotPending,
    /// `ota::confirm_boot_success` rejected (should not happen when the
    /// imported stage is `PendingBoot`; treated as a supervisor-visible fault).
    Rejected,
    /// Confirmed + persisted, and the BCB confirm landed (or there is no
    /// boot medium at all): `BcbUpdateOutcome::confirm_landed`.
    Confirmed,
    /// efs2 gate review M-1 (2026-11-27): confirmed + persisted, but the
    /// BCB confirm write was skipped (EFS2 overlap, unreadable) or failed.
    /// Tolerated for OTA — the skeleton's tries/rollback design absorbs it;
    /// the outcome is in the `ota/doorbell` audit record — but the BCB still
    /// shows probation, so the EFS2 v6 migration stays deferred (the next
    /// boot's gate defers too) and nobody may say otherwise.
    ConfirmedBcbNotWritten,
    /// Confirmed in RAM but the persistent blob write failed — the next boot
    /// would import stale `PendingBoot` state and re-confirm; flagged so the
    /// boot log shows the contract violation.
    PersistFailed,
}

/// CLI entry: fetch artifact + image over HTTP and run the full delivery
/// pipeline.  Prints its own progress/result lines on `uart`; returns
/// `true` only when the candidate is staged, pending-boot armed, state
/// persisted, and the BCB written.
pub fn fetch_and_deliver(
    ip: [u8; 4],
    port: u16,
    artifact_path: &str,
    image_path: &str,
    uart: &mut Uart,
) -> bool {
    if !net::is_up() {
        uart.write_line(
            "ota fetch: net is down — bring the link up first (boot DHCP lease or `wifi connect`)",
        );
        return false;
    }
    if !plan::valid_http_path(artifact_path) || !plan::valid_http_path(image_path) {
        uart.write_line("ota fetch: paths must be absolute printable ASCII starting with '/'");
        return false;
    }

    // NetPolicy is default-deny and blocks private/special ranges (UCF
    // NET-001, anti-SSRF) — which includes QEMU slirp's 10.0.2.2 host
    // address.  The operator typing an explicit dotted-quad at the
    // authenticated root console IS the authorisation, so allow exactly
    // that /32 before connecting — the same precedent as
    // `llm remote <host>` (llm_remote.rs:367), NOT a policy bypass: remote
    // or scripted code paths still cannot mint allow-list entries, the
    // grant is scoped to one address, and the mutation is audit-logged.
    let cidr = format!("{}.{}.{}.{}/32", ip[0], ip[1], ip[2], ip[3]);
    if net_policy::NET_POLICY.add_allow_cidr(&cidr).is_err() {
        uart.write_line("ota fetch: net-policy CIDR table full — cannot allow fetch host");
        audit(AuditResult::Failure, 0);
        return false;
    }
    audit(AuditResult::Success, boot_control::crc32(cidr.as_bytes()));
    if !net_policy::NET_POLICY.is_ip_allowed(ip) {
        uart.write_line("ota fetch: host still blocked by net policy after /32 allow — refusing");
        audit(AuditResult::Failure, 0);
        return false;
    }

    uart.write_line(&format!(
        "ota fetch: GET {} from {}.{}.{}.{}:{}",
        artifact_path, ip[0], ip[1], ip[2], ip[3], port
    ));
    let Some(artifact) = http_get_with_retry(ip, port, artifact_path, MAX_ARTIFACT_BYTES) else {
        uart.write_line("ota fetch: artifact download failed");
        audit(AuditResult::Failure, 0);
        return false;
    };
    uart.write_line(&format!("ota fetch: artifact {} bytes", artifact.len()));

    uart.write_line(&format!("ota fetch: GET {image_path}"));
    let Some(image) = http_get_with_retry(ip, port, image_path, plan::MAX_OTA_IMAGE_BYTES) else {
        uart.write_line("ota fetch: image download failed");
        audit(AuditResult::Failure, 0);
        return false;
    };
    uart.write_line(&format!("ota fetch: image {} bytes", image.len()));

    match deliver(&artifact, &image, uart) {
        Ok((slot, version)) => {
            let slot_name = if slot == boot_control::SLOT_B {
                "B"
            } else {
                "A"
            };
            uart.write_line(&format!(
                "ota: candidate staged slot={slot_name} version={version}"
            ));
            uart.write_line("ota: pending-boot armed — BCB staged; reboot to boot candidate");
            true
        }
        Err(error) => {
            uart.write_line(&format!("ota fetch: failed ({})", error.as_str()));
            audit(AuditResult::Failure, 0);
            false
        }
    }
}

/// The delivery pipeline proper: parse → verify → write image → stage →
/// mark pending → persist → BCB.  Split from `fetch_and_deliver` so any
/// future authenticated transport (SFTP pull, mgmt API push) reuses it
/// without the HTTP leg.  Returns `(bcb_slot, manifest_version)` on success.
pub fn deliver(artifact: &[u8], image: &[u8], uart: &mut Uart) -> Result<(u8, u32), DeliverError> {
    // Degraded final review item 5 (2026-11-27): one decision for both
    // states — persistence OFF (the OTA state and its replay floor would not
    // survive), and after `format fs CONFIRM` until the reboot (the in-memory
    // OTA state is the degraded session's; writing it onto the fresh volume
    // would seed the new A/B state from a session that never persisted).
    {
        use crate::kernel::persistence_policy::{decide, Decision, PersistOp, PersistState};
        let state = fs::persist_state();
        if let Decision::Refuse(_) = decide(PersistOp::OtaDelivery, state) {
            uart.write_line(if state == PersistState::RebootRequired {
                "ota doorbell: refusing - reboot REQUIRED after the volume format (OTA state is this session's)"
            } else {
                "ota doorbell: refusing - filesystem persistence is OFF (the volume did not mount); OTA state and its replay floor would not survive"
            });
            return Err(DeliverError::PersistenceOff);
        }
    }
    // Logic lives in the pure `ota_doorbell_gate` (host-testable without
    // this file's net/block_dev/crypto dependency chain) — this is just
    // the real signal plus the real error mapping.
    if ota_doorbell_gate::refuse_if_probation_active(
        crate::kernel::ota_probation::probation_active(),
    )
    .is_err()
    {
        uart.write_line("ota doorbell: refusing — a candidate is still on health probation");
        return Err(DeliverError::ProbationActive);
    }
    // Kernel-side half of the agreement gate, sampled ONCE here, before
    // `ota::verify_artifact` (below) overwrites `STAGE` on entry. Checking
    // after verify, as this function used to, made the `PendingBoot`
    // refusal unreachable (C2, final whole-branch review, 2026-10-10; see
    // `ota_doorbell_gate::refuse_if_pending_boot`). The same snapshot
    // feeds the BCB half further down. Verify never touches the slots, so
    // one sample is exact for both halves.
    let kernel_at_entry = ota::snapshot();
    let kernel_pending_boot = matches!(kernel_at_entry.stage, ota::OtaStage::PendingBoot);
    if ota_doorbell_gate::refuse_if_pending_boot(kernel_pending_boot).is_err() {
        uart.write_line(
            "ota doorbell: refusing — a candidate is already pending boot; reboot to reconcile it first",
        );
        return Err(DeliverError::StateDiverged);
    }
    let parsed = ota_artifact::parse_artifact(artifact).map_err(|e| {
        uart.write_line(&format!(
            "ota doorbell: artifact parse rejected ({})",
            artifact_parse_reason(e)
        ));
        DeliverError::ArtifactMalformed
    })?;
    let target_end = parsed
        .target
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(parsed.target.len());
    let target = core::str::from_utf8(&parsed.target[..target_end]).unwrap_or("?");
    uart.write_line(&format!(
        "ota doorbell: manifest v{} key={:#x} target={} image={} B alg={}",
        parsed.manifest_version,
        parsed.key_id,
        target,
        image.len(),
        algorithm_label(parsed.algorithm)
    ));

    // Structural image checks BEFORE any crypto (see plan_slot_write's note
    // on why burning SHA-256 over an over-cap blob first is wasted work).
    let write_plan = plan::plan_slot_write(image.len(), parsed.image_len)
        .map_err(DeliverError::ImageRejected)?;

    // Map the wire algorithm byte onto the ota.rs discriminant.  The parser
    // already rejected anything but 1/2, so the catch-all is unreachable;
    // it maps to VerifyFailed rather than panicking (doorbell stays total).
    let algorithm = match parsed.algorithm {
        ota_artifact::ALG_ED25519 => ota::SignatureAlgorithm::Ed25519,
        ota_artifact::ALG_ECDSA_P256 => ota::SignatureAlgorithm::EcdsaP256,
        // PQC-4a (2026-10-11): NXOTAMF2 hybrid — both halves verified in ota.rs.
        ota_artifact::ALG_HYBRID_ED25519_MLDSA65 => ota::SignatureAlgorithm::HybridEd25519MlDsa65,
        _ => return Err(DeliverError::VerifyFailed),
    };
    let signed = ota::SignedArtifact {
        key_id: parsed.key_id,
        payload: parsed.payload,
        manifest_version: parsed.manifest_version,
        algorithm,
        manifest_hash: parsed.manifest_hash,
        signature: parsed.signature,
        pq_key_id: parsed.pq_key_id,
        pq_signature: parsed.pq_signature,
        image_sha256: parsed.image_sha256,
    };
    if !ota::verify_artifact(signed, image) {
        uart.write_line(&format!(
            "ota doorbell: verify_artifact rejected ({})",
            ota_error_reason(ota::snapshot().last_error)
        ));
        return Err(DeliverError::VerifyFailed);
    }

    // ── Disk + slot geometry gate ────────────────────────────────────────
    // C-BLK (OTA-1): the boot medium is whichever of virtio-blk/DWMMC-SD
    // `block_dev::boot_medium()` selects, wrapped in its write fence.
    // `None` covers both "no virtio-blk attached" (plain `make run`,
    // test-cli) and "no DWMMC card" on RK3588 — hence `NoMedium`.
    let medium = block_dev::boot_medium().ok_or(DeliverError::NoMedium)?;
    let capacity = medium.capacity_sectors().ok_or(DeliverError::NoMedium)?;
    if ota_window_overlaps_fs() {
        return Err(DeliverError::OverlapsFilesystem);
    }
    let kernel_active = kernel_at_entry.active_slot as u8;
    let candidate = kernel_at_entry.candidate_slot as u8;
    let slot = plan::bcb_slot_for(candidate).ok_or(DeliverError::InvalidSlot)?;
    let base_lba = BootControlBlock::header_lba(slot);
    if base_lba.saturating_add(write_plan.total_sectors as u64) > capacity {
        return Err(DeliverError::SlotBeyondDisk);
    }

    // ── Kernel↔BCB agreement gate (OTA-4b) ───────────────────────────────
    // Read both mirrored BCB copies and refuse to stage over state the
    // kernel and the BCB no longer agree on: a diverged active slot, a
    // kernel already mid-PendingBoot (one unconfirmed candidate at a
    // time), or a candidate equal to the active slot (nothing to roll back
    // to). The rule is the pure `ota_doorbell_gate::check_agreement`, so
    // the host tests can drive it straight from `ota::adopt_boot_verdict`'s
    // output (C2). `try_stage` re-checks candidate != BCB active as a
    // second line of defence. This replaces the pre-4b blind `.stage()`,
    // which could silently re-arm probation over state nobody had
    // reconciled.
    let (bcb, stale_copy) = ota_bcb_io::read_pair_or_initial(medium);
    ota_doorbell_gate::check_agreement(
        kernel_pending_boot,
        kernel_active,
        candidate,
        bcb.active_slot,
    )
    .map_err(|_| DeliverError::StateDiverged)?;
    let staged_bcb = bcb
        .try_stage(slot, parsed.manifest_version)
        .map_err(|_| DeliverError::StateDiverged)?;

    // ── 1) image bytes to the candidate slot FIRST ───────────────────────
    // The slot is raw space: bytes are written verbatim from the slot's
    // header LBA, final partial sector zero-padded.  On RK3588 the blob is
    // the signed header+kernel produced by tools/sign_boot_image.py — the
    // doorbell is deliberately byte-agnostic and never interprets it.
    write_slot_image(medium, base_lba, image, &write_plan)
        .map_err(|()| DeliverError::ImageWriteFailed)?;
    uart.write_line(&format!(
        "ota doorbell: wrote {} sectors at LBA {} (slot {})",
        write_plan.total_sectors, base_lba, slot
    ));

    // ── read-back digest (OTA-4b) ─────────────────────────────────────────
    // Re-read exactly what was just written and re-hash it against the
    // artifact's `image_sha256` BEFORE any ota.rs state transition or BCB
    // write — a corrupted write (torn sector, flaky card) must never get
    // armed for boot.
    verify_readback(
        medium,
        base_lba,
        image.len(),
        &write_plan,
        &parsed.image_sha256,
    )?;

    // ── 2) ota.rs state transitions (image re-binding checked inside) ────
    if !ota::stage_candidate(image) {
        return Err(DeliverError::StageRejected);
    }
    if !ota::mark_pending_boot() {
        return Err(DeliverError::PendingBootRejected);
    }

    // ── 3) persist the blob — atomic-switch contract demands this land ───
    // before the BCB makes the pending slot visible to the skeleton.
    if !persist_state_blob() {
        // Nothing on disk points at the candidate: the blob write is what
        // failed, and the BCB was never touched. Un-pend RAM so an in-boot
        // retry isn't refused by the (now live) PendingBoot gate above (C2).
        let _ = ota::cancel_pending_boot();
        return Err(DeliverError::StatePersistFailed);
    }
    // efs2 gate review I-2 (2026-11-27): a trial is armed from here on.  A
    // v5 volume whose migration this boot deferred as "boot state unknown"
    // must not reach its bound and migrate at the next mount — the trial
    // boot — so take this boot out of the count (and refuse
    // `fs migrate CONFIRM` for the rest of the boot) BEFORE the BCB makes the
    // candidate visible.  A failed count write is reported, not ignored.
    if fs::note_ota_trial_pending().is_err() {
        uart.write_line(
            "ota doorbell: WARNING the EFS2 deferred-migration count write failed - the next boot may migrate the volume during the trial",
        );
    }

    // ── 4) BCB stage write LAST (see header write-order rationale) ───────
    // Durable: stale copy, then `flush()` (I2, final whole-branch review,
    // 2026-10-10).
    if ota_bcb_io::write_durable(medium, staged_bcb, stale_copy).is_err() {
        // The candidate is not (known to be) armed. Cancel the persisted
        // PendingBoot now rather than leaving it for the next boot's
        // `StagedNotArmed` reconcile, so a retry works this boot. If the
        // write did land and only the flush failed, the next boot runs the
        // candidate as `PendingUnknownToKernel`, which is never confirmed,
        // and the skeleton rolls it back after its tries run out.
        if ota::cancel_pending_boot() {
            let _ = persist_state_blob();
        }
        return Err(DeliverError::BcbWriteFailed);
    }

    audit(
        AuditResult::Success,
        boot_control::crc32(&parsed.image_sha256),
    );
    Ok((slot, parsed.manifest_version))
}

/// Confirm the pending candidate: `ota::confirm_boot_success`, persist the
/// flipped state, then clear the BCB probation (`BootControlBlock::confirm`
/// written durably to the stale copy).
///
/// Callers, since OTA-5b:
/// - `ota_probation::do_confirm` (health-gated). Reached only after
///   `ota_health::evaluate` returns `Confirm`, or after the operator's
///   `ota confirm`.
/// - `main.rs` on `BootVerdict::NoMedium` (legacy disk-less QEMU: no BCB
///   exists to track tries, so there is nothing to gate on).
///
/// Every other boot verdict blocks confirm (`ota::AdoptAction`).
///
/// D3 write order: persist → BCB `confirm()` → flush → audit. Persisting
/// first is the atomic-switch contract (`ota.rs` header).
pub fn confirm_pending_boot() -> ConfirmOutcome {
    if !matches!(ota::snapshot().stage, ota::OtaStage::PendingBoot) {
        return ConfirmOutcome::NotPending;
    }
    if !ota::confirm_boot_success() {
        return ConfirmOutcome::Rejected;
    }
    // Atomic-switch contract: persist BEFORE anything that could reboot.
    if !persist_state_blob() {
        return ConfirmOutcome::PersistFailed;
    }
    // The persisted blob (authoritative for the kernel machine) is already
    // correct, so every non-`Written` outcome below is tolerated, not
    // silent. The BCB keeps its probation, the skeleton keeps decrementing
    // tries, and the next boot reconciles (`PendingUnknownToKernel`, then
    // `Adopted` once the skeleton rolls back). That is the designed failure
    // mode for exactly this write failing. The outcome is in the audit
    // record either way (I4).
    let outcome = ota_bcb_io::update(
        block_dev::boot_medium(),
        ota_window_overlaps_fs(),
        OnBothInvalid::UseInitial,
        |bcb| bcb.confirm(),
    );
    let result = match outcome {
        BcbUpdateOutcome::Written | BcbUpdateOutcome::NoMedium => AuditResult::Success,
        _ => AuditResult::Failure,
    };
    audit(result, u32::from(outcome.audit_nibble()));
    if outcome.confirm_landed() {
        ConfirmOutcome::Confirmed
    } else {
        ConfirmOutcome::ConfirmedBcbNotWritten
    }
}

/// Reject-path BCB write for `ota_probation` (D3: BCB `abandon()` → flush,
/// then persist → reset). Uses the same guarded helper as the confirm path
/// above (I2, final whole-branch review, 2026-10-10). It refuses when the
/// OTA window overlaps the mounted EFS2 region, and it never invents a BCB
/// when both copies are unreadable (`OnBothInvalid::Skip`).
pub fn abandon_pending_bcb() -> BcbUpdateOutcome {
    ota_bcb_io::update(
        block_dev::boot_medium(),
        ota_window_overlaps_fs(),
        OnBothInvalid::Skip,
        |bcb| bcb.abandon(),
    )
}

/// `BlockDevice::flush()` on the boot medium, for callers whose last write
/// before a reset went through EFS2 (e.g. `ota_probation`'s post-abandon
/// `/ota/state.bin` persist). On the RK3588 boot SD that file and the BCB
/// share one card, so one CMD13 drain covers both. `true` when there is no
/// medium (nothing to drain) or the flush succeeded.
pub fn flush_boot_medium() -> bool {
    block_dev::boot_medium().is_none_or(|medium| medium.flush().is_ok())
}

/// The BCB as `main.rs`'s boot-time reconcile sees it. A missing medium is
/// kept distinct from an unreadable BCB on a present medium, so the caller
/// can refuse to treat a corrupted disk like a disk-less boot
/// (`ota_boot_reconcile::reconcile_on_medium`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum BcbForReconcile {
    /// `block_dev::boot_medium()` returned `None`.
    NoMedium,
    /// A medium is present but neither mirrored copy decodes.
    Unreadable([ota_bcb_io::CopyProbe; 2]),
    /// The newest valid copy's fields.
    Read(ota_boot_reconcile::BcbRead),
}

impl BcbForReconcile {
    pub fn bcb(self) -> Option<ota_boot_reconcile::BcbRead> {
        match self {
            BcbForReconcile::Read(read) => Some(read),
            BcbForReconcile::NoMedium | BcbForReconcile::Unreadable(_) => None,
        }
    }

    pub fn medium_present(self) -> bool {
        !matches!(self, BcbForReconcile::NoMedium)
    }
}

/// OTA-4b: read both mirrored BCB copies for `main.rs`'s boot-time
/// `ota_boot_reconcile` call. Unlike the delivery path, this deliberately
/// does NOT fall back to `BootControlBlock::initial()`. That fallback is
/// safe for `deliver()`, because its agreement gate re-validates against
/// the kernel's live state before writing anything. Reporting a fabricated
/// "fresh BCB" into the boot-time reconcile would mask a genuinely
/// unreadable BCB as `Normal`/`Adopted`, when the caller needs to see
/// `BcbInvalid`.
pub fn read_bcb_for_reconcile() -> BcbForReconcile {
    let Some(medium) = block_dev::boot_medium() else {
        return BcbForReconcile::NoMedium;
    };
    let (pair, probes) = ota_bcb_io::read_pair_probed(medium);
    match pair {
        Ok((block, _stale)) => BcbForReconcile::Read(ota_boot_reconcile::BcbRead {
            active_slot: block.active_slot,
            pending_slot: block.pending_slot,
            tries_remaining: block.tries_remaining,
            slot_version: block.slot_version,
        }),
        Err(_) => BcbForReconcile::Unreadable(probes),
    }
}

/// efs2 gate review I-2 (2026-11-27): the BCB read for the EFS2 migration
/// gate (`main.rs`, before the mount).  One retry when a medium is present
/// but neither copy decoded: a single transient read failure on a trial
/// boot must not turn positive evidence into "unknown" (board 2026-11-01
/// showed transient kernel-side failures, `report_bcb_invalid`).  The retry
/// never invents a BCB.
pub fn read_bcb_for_migration_gate() -> BcbForReconcile {
    match read_bcb_for_reconcile() {
        BcbForReconcile::Unreadable(_) => read_bcb_for_reconcile(),
        read => read,
    }
}

fn write_bcb_read_detail(uart: &mut Uart, label: &str, read: BcbForReconcile) {
    match read {
        BcbForReconcile::NoMedium => {
            uart.write_line(&format!("nexusai: ota bcb_invalid {label}=no_medium"));
        }
        BcbForReconcile::Read(block) => {
            uart.write_line(&format!(
                "nexusai: ota bcb_invalid {label}=read_ok active={} pending={} tries={}",
                block.active_slot, block.pending_slot, block.tries_remaining
            ));
        }
        BcbForReconcile::Unreadable(probes) => {
            uart.write_line(&format!("nexusai: ota bcb_invalid {label}=unreadable"));
            for probe in probes {
                uart.write_line(&format!(
                    "nexusai: ota bcb_invalid {label} lba={} outcome={:?} head={:02x?} buf={:#x}",
                    probe.lba, probe.outcome, probe.head, probe.buf_addr
                ));
            }
        }
    }
}

/// Report-only detail for a boot `verdict=bcb_invalid` (board 2026-11-01).
/// That verdict merges no medium, two undecodable copies and a handoff flag,
/// and the state had gone by the time an operator could run `ota bcb`, so it
/// is captured here: the failing read, the SD driver counters, then one
/// immediate re-read to separate a transient from a persistent failure. The
/// re-read never changes the verdict.
pub fn report_bcb_invalid(uart: &mut Uart, first: BcbForReconcile) {
    write_bcb_read_detail(uart, "first", first);
    #[cfg(all(feature = "soc-rk3588", feature = "blk-tf-sdmmc"))]
    if let Some(info) = crate::drivers::blk_dwmmc::info() {
        uart.write_line(&format!(
            "nexusai: ota bcb_invalid dwmmc idmac={} idmac_reads={} pio={} data_errors={} latches={}",
            info.idmac_available,
            info.idmac_reads,
            info.pio_fallback_reads,
            info.data_errors,
            info.idmac_latches
        ));
    }
    write_bcb_read_detail(uart, "retry", read_bcb_for_reconcile());
}

// ── internals ─────────────────────────────────────────────────────────────

/// True when the mounted EFS2 region on the shared virtio-blk device
/// intersects the OTA window, so any BCB/slot write would corrupt the FS.
fn ota_window_overlaps_fs() -> bool {
    fs::virtio_region()
        .is_some_and(|(base, sectors)| plan::region_overlaps_ota_window(base, sectors))
}

fn audit(result: AuditResult, data_hash: u32) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::ConfigChange,
        resource: AUDIT_RESOURCE,
        result,
        data_hash,
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// OTA-4b: audit record for a boot-time `ota_boot_reconcile::BootVerdict`
/// other than `Normal`/`NoMedium` (the two "nothing happened" verdicts the
/// brief exempts — called from `main.rs`'s boot sequence, not from this
/// module's own delivery path, hence the separate `ota/boot-verdict`
/// resource label instead of `AUDIT_RESOURCE`).
pub fn audit_boot_verdict(result: AuditResult, data_hash: u32) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::ConfigChange,
        resource: "ota/boot-verdict",
        result,
        data_hash,
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

fn persist_state_blob() -> bool {
    let _ = fs::create_dir_path("/ota");
    let blob = ota::export_persistent_state();
    fs::upsert_file_path(OTA_STATE_PATH, &blob).is_ok()
}

/// Chunked verbatim image write at the slot's header LBA.  All chunks use
/// one bulk request each; the final partial sector is zero-padded in a
/// heap bounce buffer (raw slot space — the padding below the image end is
/// never interpreted by the loader, which reads the length from the signed
/// image header).
fn write_slot_image(
    medium: &dyn BlockDevice,
    base_lba: u64,
    image: &[u8],
    write_plan: &plan::SlotWritePlan,
) -> Result<(), ()> {
    let chunk_bytes = plan::IMAGE_WRITE_CHUNK_SECTORS * plan::SECTOR_BYTES;
    for chunk in 0..write_plan.chunks {
        let (sector_offset, padded_len) = plan::chunk_span(write_plan, chunk);
        let byte_offset = chunk * chunk_bytes;
        let available = image.len() - byte_offset;
        if available >= padded_len {
            medium
                .write_blocks(
                    base_lba + sector_offset as u64,
                    &image[byte_offset..byte_offset + padded_len],
                )
                .map_err(|_| ())?;
        } else {
            let mut padded = Vec::new();
            if padded.try_reserve_exact(padded_len).is_err() {
                return Err(());
            }
            padded.extend_from_slice(&image[byte_offset..]);
            padded.resize(padded_len, 0);
            medium
                .write_blocks(base_lba + sector_offset as u64, &padded)
                .map_err(|_| ())?;
        }
    }
    Ok(())
}

/// Read back exactly the sectors `write_slot_image` just wrote and SHA-256
/// the unpadded prefix (the first `image_len` bytes — the rest is zero
/// padding the writer added to round up to a sector boundary and was never
/// part of the signed image), comparing against `expected`
/// (`parsed.image_sha256`).  Called BEFORE any `ota.rs` state transition or
/// BCB write so a corrupted write (torn sector, flaky card) is caught while
/// it is still just a candidate slot nobody has armed yet.
fn verify_readback(
    medium: &dyn BlockDevice,
    base_lba: u64,
    image_len: usize,
    write_plan: &plan::SlotWritePlan,
    expected: &[u8; 32],
) -> Result<(), DeliverError> {
    let mut buf = Vec::new();
    if buf.try_reserve_exact(write_plan.padded_len).is_err() {
        return Err(DeliverError::ImageWriteFailed);
    }
    buf.resize(write_plan.padded_len, 0);
    for chunk in 0..write_plan.chunks {
        let (sector_offset, padded_len) = plan::chunk_span(write_plan, chunk);
        let byte_offset = sector_offset * plan::SECTOR_BYTES;
        medium
            .read_blocks(
                base_lba + sector_offset as u64,
                &mut buf[byte_offset..byte_offset + padded_len],
            )
            .map_err(|_| DeliverError::ImageWriteFailed)?;
    }
    let take = core::cmp::min(image_len, buf.len());
    let digest = crate::kernel::cpufeatures::sha256(&buf[..take]);
    if &digest != expected {
        return Err(DeliverError::ReadbackMismatch);
    }
    Ok(())
}

/// Up to 3 attempts per GET with a pump-and-wait gap between them: a fresh
/// TCP connect immediately after `client_close` intermittently loses the
/// handshake on QEMU slirp (observed 2026-08-13 — the artifact GET succeeds
/// and the image GET right after it times out).  Retries are cheap here;
/// the operator asked for the bytes explicitly and each attempt is bounded
/// by the same deadline/caps as a single fetch.
fn http_get_with_retry(
    dst_ip: [u8; 4],
    port: u16,
    path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    for attempt in 0..3 {
        if let Some(body) = http_get_bounded(dst_ip, port, path, max_bytes) {
            return Some(body);
        }
        if attempt < 2 {
            pump_delay_ms(250);
        }
    }
    None
}

/// Cooperative busy-wait: keeps the network stack and console pumped while
/// waiting out `ms` on the arch counter (falls back to a bounded spin when
/// the counter frequency reads 0, matching the fetch loop's escape hatch).
fn pump_delay_ms(ms: u64) {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let start = crate::kernel::metrics::uptime_ticks();
    let ticks = ms.saturating_mul(freq) / 1_000;
    let mut spins = 0usize;
    loop {
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        crate::kernel::cli::poll();
        if ticks != 0 && crate::kernel::metrics::uptime_ticks() >= start.saturating_add(ticks) {
            return;
        }
        spins += 1;
        if spins > 2_000_000 {
            return;
        }
    }
}

/// Bounded HTTP/1.x GET over the kernel TCP client, modelled on
/// weather.rs's `http_get_with_limits` (private there, hence reimplemented):
/// CLI-pumped cooperative polling, wall-clock deadline via the arch counter,
/// hard byte cap with `try_reserve` so a hostile/runaway server can neither
//  wedge the console nor OOM the kernel.  Accepts both HTTP/1.0 and 1.1
/// status lines (python3 -m http.server speaks 1.0 by default) and treats
/// the body as close-delimited, which is what `Connection: close` requests.
fn http_get_bounded(dst_ip: [u8; 4], port: u16, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if !net::is_up() {
        return None;
    }
    let slot = net::tcp_connect_blocking(dst_ip, port)?;
    let host = format!(
        "{}.{}.{}.{}:{}",
        dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], port
    );
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: nexusai-ota-doorbell/1.0\r\nConnection: close\r\n\r\n"
    );
    if net::client_send_all(slot, request.as_bytes(), net::CLIENT_SEND_TIMEOUT_MS).is_err() {
        net::client_close(slot);
        return None;
    }

    let counter_freq = crate::arch::aarch64::counter_frequency_hz();
    let now_ticks = crate::kernel::metrics::uptime_ticks();
    let deadline = if counter_freq == 0 {
        0
    } else {
        let extra = OTA_HTTP_TIMEOUT_MS.saturating_mul(counter_freq) / 1_000;
        now_ticks.saturating_add(extra)
    };

    let mut raw: Vec<u8> = Vec::new();
    let mut idle = 0usize;
    loop {
        if idle.is_multiple_of(OTA_COOP_INPUT_POLL_INTERVAL) {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if incoming.is_empty() {
            idle += 1;
        } else {
            idle = 0;
            // Bytes arriving = proof of life for the watchdog petter (FAULT
            // final review I3: a slow/cellular fetch past
            // MAIN_LOOP_STALL_SECS is not a hang).
            crate::kernel::fault::note_checkpoint(
                crate::kernel::fault_policy::ProgressSource::LongOperation,
                crate::arch::aarch64::counter_value(),
            );
            if raw.len().saturating_add(incoming.len()) > max_bytes {
                net::client_close(slot);
                return None;
            }
            if raw.try_reserve_exact(incoming.len()).is_err() {
                net::client_close(slot);
                return None;
            }
            raw.extend_from_slice(&incoming);
        }
        if idle > OTA_HTTP_IDLE_MAX_POLLS
            || (deadline != 0 && crate::kernel::metrics::uptime_ticks() >= deadline)
        {
            break;
        }
    }
    net::client_close(slot);

    let header_end = find_subsequence(&raw, b"\r\n\r\n")?;
    let status = parse_http_status(&raw)?;
    if !(200..300).contains(&status) {
        return None;
    }
    let body = &raw[header_end + 4..];
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(body.len()).ok()?;
    out.extend_from_slice(body);
    Some(out)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// "HTTP/1.0 200 OK" and "HTTP/1.1 200 OK" both parse; the status code is
/// the three digits after the first space.
fn parse_http_status(raw: &[u8]) -> Option<u16> {
    if !raw.starts_with(b"HTTP/") {
        return None;
    }
    let space = raw.iter().position(|&b| b == b' ')?;
    let code = raw.get(space + 1..space + 4)?;
    if !(code[0].is_ascii_digit() && code[1].is_ascii_digit() && code[2].is_ascii_digit()) {
        return None;
    }
    Some(
        u16::from(code[0] - b'0') * 100
            + u16::from(code[1] - b'0') * 10
            + u16::from(code[2] - b'0'),
    )
}

/// PQC-4a: console label of the artifact's algorithm byte (operator evidence).
fn algorithm_label(alg: u8) -> &'static str {
    match alg {
        ota_artifact::ALG_ED25519 => "ed25519",
        ota_artifact::ALG_ECDSA_P256 => "ecdsa-p256",
        ota_artifact::ALG_HYBRID_ED25519_MLDSA65 => "hybrid-ed25519-mldsa65",
        _ => "?",
    }
}

fn artifact_parse_reason(error: ota_artifact::ArtifactParseError) -> &'static str {
    match error {
        ota_artifact::ArtifactParseError::TooShort => "too short",
        ota_artifact::ArtifactParseError::BadArtifactMagic => "bad artifact magic",
        ota_artifact::ArtifactParseError::BadPayloadMagic => "bad payload magic",
        ota_artifact::ArtifactParseError::UnsupportedAlgorithm => "unsupported algorithm",
        ota_artifact::ArtifactParseError::LengthMismatch => "length mismatch",
        ota_artifact::ArtifactParseError::PayloadTooLarge => "payload too large",
        ota_artifact::ArtifactParseError::PayloadTooShort => "payload too short",
        ota_artifact::ArtifactParseError::DigestMismatch => "manifest digest mismatch",
        ota_artifact::ArtifactParseError::ImageBindingMismatch => "image binding mismatch",
    }
}

fn ota_error_reason(error: ota::OtaError) -> &'static str {
    match error {
        ota::OtaError::None => "none",
        ota::OtaError::UntrustedKey => "untrusted key",
        ota::OtaError::UnsupportedAlgorithm => "unsupported algorithm",
        ota::OtaError::RollbackRejected => "manifest version below anti-rollback floor",
        ota::OtaError::DigestMismatch => "manifest digest mismatch",
        ota::OtaError::SignatureMismatch => "signature mismatch",
        ota::OtaError::InvalidStage => "invalid stage",
        ota::OtaError::CryptoBackendUnavailable => "crypto backend unavailable",
        ota::OtaError::ImageHashMismatch => "image hash mismatch",
        ota::OtaError::ManifestTooLarge => "manifest too large",
    }
}
