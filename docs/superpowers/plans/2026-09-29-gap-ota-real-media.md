# OTA A/B on the Real Boot Medium — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** Make the RFC 0002 A/B update path real on the Orange Pi 5B. The kernel stages, confirms and rolls back kernel slots on the boot microSD (DWMMC), not only on QEMU virtio-blk. The kernel reads the boot-control block (BCB) at boot instead of assuming slot A. A candidate slot is confirmed only after it passes health checks, within a probation deadline, backed by a watchdog. Downgrade, replay, tries-exhausted and health-fail rollback all have executed tests (host, then multi-boot QEMU, then one board rehearsal).

**Architecture:** A new block-device trait (`src/kernel/block_dev.rs`, contract **C-BLK**) sits in front of `blk_virtio` and `blk_dwmmc`. The doorbell, the BCB I/O and the slot read-back all go through it, and a write fence protects the skeleton/BL31 area. The BCB and the skeleton's measured-boot handoff become the source of truth for slot identity. A pure reconciliation module (`ota_boot_reconcile.rs`) turns (persisted kernel state, BCB, handoff) into a boot verdict. It replaces `init_boot(Slot::A)` plus the unconditional early confirm. A pure health evaluator (`ota_health.rs`) and its glue (`ota_probation.rs`) replace "we reached kmain, so it is healthy". The glue confirms, or abandons the slot and resets through **C-FAULT**. The skeleton gets a mirrored BCB and falls back to the other slot when the chosen slot fails, instead of halting. It also arms the watchdog on probationary boots.

**Spec:** docs/OS_GAP_REVIEW_2026-09-29.md + docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md

**Entry criteria:**
- **Not blocked, land early:** OTA-1 (C-BLK; EFS2 and FAULT can consume it), OTA-2 (host-mount of `ota.rs`) and OTA-3 (BCB v2 in the shared `bootctl.rs`). All three are pure or host-testable and do not depend on Tier-1 work.
- **FAULT** (C-FAULT): `safe_reset(ResetReason::OtaRollback)` must work on the 5B. Today `reboot` aborts at the PSCI SMC (src/kernel/psci.rs:38-50, src/kernel/power.rs:180-190). The RK3588 watchdog must be armed and fed from a verified heartbeat. `last_reset_reason()` must survive reset. Required by OTA-5, OTA-8, OTA-11 and OTA-15.
- **SVC** (C-SVC): `service_pump` must keep listeners and the supervisor serviced while the GUI or Python is running. Until then `task_service_io` and `task_supervisor` return early (src/main.rs:545-551, 369-371), so a health gate would reject good images on any unit with a focused window.
- **KEYS** (C-KEYROLES, C-SIGNEDCONF): a dedicated `KeyRole::OtaVerify` slot replaces overloaded 0xD604 (src/main.rs:2342 provisions it from `NEXUSAI_OTA_TRUSTED_PUBKEY`), plus `signed_conf::load_verified` for `/etc/nexusai/ota.conf`.
- **NET** (C-NET): needed only for the TLS pull transport (OTA-10) and for `ota fetch` on the board. The SFTP-push install path (OTA-4) works without it.
- **TIME** (C-TIME, soft): `monotonic_ms()` for probation deadlines. The arch counter is an acceptable interim.
- **TRUTH** (C-UCFCHECK) and **CI** (the QEMU job that will run `test-ota-ab`).

---

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Planned task |
|---|---|---|---|
| storage-fs-ota-01 | blocker | **confirmed.** `src/kernel/ota_doorbell.rs:48` imports only `blk_virtio`. `:286-289` returns `NoDisk` unless `blk_virtio::init()`. `:389/:397/:403` do BCB read/stage/confirm through `blk_virtio`. `:422/:433` write the slot image through `blk_virtio::write_blocks`. `:349` skips the BCB confirm without virtio. `src/drivers/blk_dwmmc.rs:2383/2394` already exposes `write_block`/`write_blocks`. | OTA-1, OTA-4 |
| storage-fs-ota-02 | high | **confirmed.** `src/main.rs:3449` calls `kernel::ota::init_boot(kernel::ota::Slot::A)`. `ota_doorbell.rs:338-345` confirms on `stage == PendingBoot` without reading the BCB. `src/kernel/ota.rs:918-927` `trigger_rollback` and `:899-915` `decrement_tries_remaining` have no callers. The skeleton's `booted_slot` reaches the kernel (`boot/rk3588-skeleton/src/measurement.rs:29`, `src/main.rs:2416-2424`) but is used only for PCR3. | OTA-4 |
| storage-fs-ota-03 | high | **confirmed.** Doc comment at `ota_doorbell.rs:332-334` says the boot is "healthy by definition (we reached the kernel)". `src/main.rs:3531` calls `confirm_pending_boot()` before `net::init` (3721), `sshd::init` (3792) and the medical listeners (3907/3930/3953). | OTA-5 |
| storage-fs-ota-04 | medium | **confirmed.** `src/kernel/fs.rs:2799` VirtioBlk arm calls `configure_region(0, capacity)`. `log_sectors_for` is at `fs.rs:897`. `bootctl.rs:53-55` fixes BCB 16383 / A 16384 / B 81920. The comment at `Makefile:3814-3817` ("kernel FS is RAM-backed") is wrong because `main.rs:2511` prefers VirtioBlk. | OTA-6 |
| storage-fs-ota-14 | high | **confirmed.** The skeleton halts with no other-slot fallback: `boot/rk3588-skeleton/src/main.rs:1204-1208` (header read), `:1216-1220` (bad header), `:1238-1243` (kernel read), `:1281-1300` (verified-boot). The BCB is one sector, CRC-only (`bootctl.rs:16-31`). The skeleton CMD24 path is marked UNTESTED-ON-SILICON (`sdmmc.rs:981-986`) and has never run, because no image carries a BCB (see board-support-v04). BCB writeback failure is non-fatal (`main.rs:1187-1196`). The "no bootloader A/B" part (skeleton/BL31 self-update) is out of scope, see open decision 8. | OTA-3, OTA-11 (bootloader A/B → decision 8) |
| storage-fs-ota-15 | medium | **confirmed.** `ota_doorbell.rs:499-503` sends a plain `GET … HTTP/1.1` over `net::client_send`, with no TLS. `ota_doorbell_plan.rs:18` caps at 31 MiB with whole-image `Vec` buffering (`:198`). The skeleton's `MAX_KERNEL` is 64 MiB (`boot/rk3588-skeleton/src/main.rs:1118`), larger than the 32 MiB slot stride. `Makefile:194` `LLM_REAL_FLAT_PACK_LBA ?= 65535` overlaps slot B on QEMU disks. The 5B uses 262144 (`Makefile:4917`). | OTA-6 (overlap), OTA-7 (size coherence), OTA-10 (TLS + streaming), OTA-12 (resume) |
| board-support-06 | high | **confirmed.** Same virtio-only evidence as storage-fs-ota-01. In addition, `docs/deployment/AB_PARTITION_LAYOUT.md:91-92` ticks "Boot-pointer convention on FAT volumes" but no FAT reader exists in `src/`. `scripts/package_boot_media.sh:17` `--ab-layout` writes `boot-active.txt`, which nothing reads. | OTA-4, OTA-7, OTA-14, OTA-15 (FAT/U-Boot boards → **BOARD**) |
| testing-ci-release-v03 | high | **confirmed.** `tests/kernel_unit_tests.rs:4609` `ota_version_must_be_monotonic` simulates the floor check with local constants. `ota.rs` is not mounted by any test crate (only `ota_artifact.rs` at `:35664`, `bootctl.rs` at `:35982`, `ota_doorbell_plan.rs` at `:36145`). `Makefile:3855` checks only the success path. | OTA-2, OTA-8 |
| reliability-resilience-16 | low | **confirmed** (verifier-corrected form). The `TODO(bootloader)` at `src/kernel/ota.rs:23-27` is stale: `bootctl.rs` `choose()` is wired in the skeleton at `main.rs:1164-1197`. Automatic rollback has never been rehearsed on silicon. | OTA-4 (delete dead tries code + TODO), OTA-15 |
| APPX:platform-boot-time-power-v01 (@4708) | high | **confirmed** (duplicate of storage-fs-ota-01). The comment at `src/main.rs:3525-3530` still says "with no virtio-blk attached it skips the BCB write". | OTA-1, OTA-4 |
| APPX:reliability-resilience-v01 (@4728) | high | **confirmed** (duplicate of storage-fs-ota-01). Its `docs/PRODUCTION_READINESS.md:20` claim ("rollback guard … already strong") also stands. | OTA-4, OTA-14 |
| APPX:storage-fs-ota-v02 (@4801) | high | **confirmed.** `bootctl.rs:203-209` `stage()` has no `slot != active_slot` guard, but `decode()` rejects `pending == active` (`bootctl.rs:181`). `ota_doorbell.rs:387-399` stages onto whatever it reads, falling back to `initial()` with active=A. The skeleton then silently boots slot A with no probation (`main.rs:1164-1170`). | OTA-3 (`try_stage`), OTA-4 (kernel↔BCB agreement gate) |
| APPX:board-support-v04 (@4896) | medium | **confirmed, magnitude corrected.** No Makefile or script passes `--ab` to `tools/rk3588_make_sdimage.py`: the only `--ab*` hits are the FAT `--ab-layout` scripts, and `:134` writes the BCB only `if ab`. There is no kernel size bound (`:46-47` guards only the skeleton and BL31). The finding's "31.4 MiB" came from a June debug artifact (`.state/rk3588-boot/kernel-rkvdec.bin`, 2026-06-16). The current `.state/kernel.bin` (2026-09-28) is 16,444,040 B. However, `.state/kernel-payload.img` (2026-07-14) is 33 MiB, so builds have already exceeded the 32 MiB slot stride. The guard is needed. | OTA-7 |
| APPX:reliability-resilience-v02 (@5095) | medium | **confirmed** (duplicate of storage-fs-ota-03). The confirm at `main.rs:3531` precedes `net::init` at `:3721` and `sshd::init` at `:3792`. | OTA-5 |
| APPX:storage-fs-ota-v05 (@5296) | low | **confirmed.** `ota_doorbell.rs:298-302` says the doorbell "is deliberately byte-agnostic". `ota_doorbell_plan.rs:77-95` checks size and shape only. The skeleton halts on a bad header at `main.rs:1216-1220`. The `target` field is "informational" (`ota_artifact.rs:50`) and never enforced. | OTA-9 |

**Additional defects found while verifying (in scope, no finding id):**
- (a) A failed `/ota/state.bin` import, including `ReplayDetected`, or a missing file after an EFS2 reformat resets the anti-rollback floor to 1 and persists it (`src/main.rs:3486-3520`, `ota::init_boot` → `MIN_ACCEPTED_MANIFEST_VERSION` stays 1). Fixed by OTA-4 (floor raised from BCB `slot_version[active]`).
- (b) `tools/rk3588_make_sdimage.py:47` `_MAX_BL31 = 4 MiB − 512` lets BL31 data run up to byte 8 MiB, which covers the BCB sector 16383. The current BL31 is 275,360 B, so this is latent. Fixed by OTA-7.
- (c) The kernel-only fast flash `flash-orangepi-5b-llm-kernel` (`Makefile:5141-5169`, `tools/rk3588_kernel_payload.py`) writes slot A only. Once a device is confirmed onto slot B, a fast flash is silently ignored. Fixed by OTA-7.
- (d) `blk_virtio` writes 0 to guest-feature word 0 (`src/drivers/blk_virtio.rs:188-189`), so `VIRTIO_BLK_F_FLUSH` (bit 9) is never negotiated. OTA-1 documents the resulting write-through semantics and relies on them for `flush()`.

---

## Design

### D1. One block-device seam for everything that writes the boot medium (C-BLK)

`src/kernel/block_dev.rs` defines the trait (signatures in **Contracts**). It has two zero-sized implementations that wrap the existing free functions:
- `VirtioBlkDevice` wraps `blk_virtio::{init, capacity_sectors, read_blocks, write_blocks}`.
- `DwmmcSdDevice` wraps `blk_dwmmc::*` and is gated `#[cfg(feature = "blk-tf-sdmmc")]`. Its `capacity_sectors` returns `blk_dwmmc::real_capacity_sectors()` (CSD-decoded), never the 2 TiB read floor at `blk_dwmmc.rs:2303`. `write_blocks` re-slices `&[u8]` as `&[[u8; 512]]` exactly as `fs.rs:814-822` already does.

`block_dev::boot_medium()` selects the medium the first stage actually reads. That is `DwmmcSdDevice` under `all(feature = "soc-rk3588", feature = "blk-tf-sdmmc")`, otherwise `VirtioBlkDevice` when `blk_virtio::init()` succeeds, otherwise `None`.

The boot-medium wrapper enforces a **write fence**: writes below `bootctl::OTA_WINDOW_START_LBA` (16382) are refused with `OutOfRange`. That range holds the RKNS skeleton from sector 64 and BL31 at 8192. A stray write there bricks the board with no watchdog recovery. The doc comment on `blk_dwmmc::write_block` (`blk_dwmmc.rs:2379-2382`, "nothing else should mutate the boot media") is updated to name the OTA window as the second sanctioned writer.

*Rejected:*
- **Route through `fs::disk_write`.** It is a private method of `FileSystem` bound to the EFS2 region (`fs.rs:804`). OTA must not go through EFS2 locking or format semantics.
- **Add `#[cfg]` branches inside `ota_doorbell.rs`.** The same switch is needed by EFS2 (flush ordering, storage-fs-ota-06) and possibly FAULT (reset-reason sector). A single trait is the contract.

*Flush:* On virtio, `flush()` returns `Ok(())` with a dated rationale. The driver deliberately does not negotiate `VIRTIO_BLK_F_FLUSH` (bit 9), so the device runs write-through: QEMU enables the write cache only when that feature is acked (virtio 1.2 §5.2.3/§5.2.5, https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html; QEMU `hw/block/virtio-blk.c` `virtio_blk_set_features`, https://gitlab.com/qemu-project/qemu/-/blob/master/hw/block/virtio-blk.c). On DWMMC, `flush()` polls CMD13 SEND_STATUS until `READY_FOR_DATA` (bit 8) and `CURRENT_STATE` is `tran` (4) (SD Physical Layer Simplified Spec §4.10.1, https://www.sdcard.org/downloads/pls/) — **board-verify**. The SD cache (CMD48/49) is never enabled, so no cache-flush command is needed.

### D2. The BCB (plus the handoff on RK3588) is the source of truth for slot identity

Today the kernel restores its slot view from `/ota/state.bin` only (`main.rs:3470-3520`). That file lives in EFS2, which reformats on any mount error, and the skeleton cannot read it. The kernel therefore diverges from the skeleton after any rollback or state loss (storage-fs-ota-02, APPX v02).

New pure module `src/kernel/ota_boot_reconcile.rs` (`core` only; takes `boot_control::BootControlBlock` by value plus two plain structs) computes:

```
reconcile(kernel: KernelView, bcb: BcbRead, booted: Option<BootedSlot>) -> BootVerdict
```

`BootVerdict` has these variants:
- **`Normal`** — nothing is pending.
- **`Probation{slot, version, tries_left}`** — the skeleton chose the pending slot. The health gate starts.
- **`RolledBack{active, abandoned_slot, abandoned_version, cause}`** — the kernel says PendingBoot but the BCB pending is NONE, or the handoff reports ROLLED_BACK/FALLBACK. Effect: `ota::trigger_rollback`, the floor is **not** raised, audit.
- **`StagedNotArmed`** — the kernel says PendingBoot but `bcb.slot_version[candidate] != pending_version`. This is a power cut between persist and BCB write, i.e. write-order step 3→4 at `ota_doorbell.rs:17-33`. Effect: cancel.
- **`Adopted{active, floor}`** — the state is missing, replayed or diverged. The kernel adopts the BCB active slot and sets the floor to `max(floor, bcb.slot_version[active])`. This fixes extra defect (a).
- **`PendingUnknownToKernel`** — the BCB is on probation but the kernel state was lost. The health gate runs in operator-only mode.
- **`NotChosen`** — pending with `tries == TRIES_DEFAULT`, meaning no first stage ran `choose()`. This happens on plain QEMU without the simulator. The kernel must never confirm in this state.
- **`BcbInvalid`** — both copies are bad. The kernel rewrites the BCB from its own state, audits, and raises a supervisor fault.
- **`NoMedium`** — legacy disk-less QEMU. Current behaviour is kept.

`booted` comes from `boot_measurement` handoff v2. `measurement.rs` gains flag bits: bit2 PROBATIONARY, bit3 ROLLED_BACK, bit4 FALLBACK, bit5 BCB_INVALID. `HANDOFF_VERSION` becomes 2, and `decode` accepts 1 and 2 so that a new kernel still boots behind an old skeleton. On QEMU (no skeleton) and with v1 handoffs, the booted slot is inferred from the post-`choose()` BCB: a pending slot with tries below the default means the pending slot booted; otherwise the active slot booted. The one ambiguous state (pending, tries 0, v1 handoff) is resolved conservatively as `RolledBack`.

`ota.rs` gains `adopt_boot_verdict(&BootVerdict)` and `raise_floor(u32)`; `raise_floor` is monotonic and never lowers the floor. It loses the dead kernel-side tries (`TRIES_REMAINING`, `tries_remaining`, `decrement_tries_remaining`, `ota.rs:160, 890-915`), because the BCB owns tries. The stale `TODO(bootloader)` header (`ota.rs:23-27`) is rewritten to describe the real split.

*Rejected:*
- **Keep `/ota/state.bin` authoritative.** It is volatile under the current EFS2 fail-soft mount, and the skeleton cannot read it.
- **Have the skeleton parse the EFS2 blob.** The blob is encrypted and HMAC'd with kernel keys.
- **Trust the handoff alone.** It exists only on RK3588, and v1 skeletons carry no probation flags.

### D3. Health-gated confirm with a probation deadline, replacing "we reached kmain"

`src/kernel/ota_health.rs` is pure. It holds a `Criterion` bitmask, the required mask per build profile, the monotonic deadline, the stable window, and `evaluate(state, now_ms) -> Pending | Confirm | Reject(Reason)`.

Criteria:

| Criterion | Reported from |
|---|---|
| `FsPersistent` | `fs::storage_backend()` ∉ {Ram, PersistentStub} after `main.rs:2511-2527` |
| `OtaStatePersisted` | successful `/ota/state.bin` write |
| `SupervisorClean` | no service `Faulted`/`Quarantined` during the window (`supervisor::state`) |
| `WatchdogArmed` | C-FAULT |
| `ServicePumpLive` | C-SVC pump observed within N ms |
| `SshdListening` | `sshd::init()` true at `main.rs:3792` |
| `NetDriverUp` | driver probe, **not** DHCP lease (see decision 2) |
| `MedicalListenersBound` | feature `medical-device`: `mllpd::init`, `dicom_scp::init`, `ieee11073d::init`, `fhir` route registration at `main.rs:3907/3930/3953` |
| `AuditPersistReady` | added once AUDIT lands |

`src/kernel/ota_probation.rs` is the glue. It receives the criterion reports, runs as a new **ungated** scheduler task `task_ota_probation`, registered next to `task_supervisor` in `src/main.rs`, and emits a real `supervisor::heartbeat(ServiceId::OtaManager)`. This replaces the self-issued one at `main.rs:393`. It executes the verdict:
- **Confirm:** `ota::confirm_boot_success` → persist → BCB `confirm()` to both copies → `flush` → audit.
- **Reject:** BCB `abandon()` (tries=0) → flush → persist (the stage stays PendingBoot, so the next boot reconciles to `RolledBack`) → audit → `safe_reset(ResetReason::OtaRollback)`.

Operator mode is set by a signed `/etc/nexusai/ota.conf` via C-SIGNEDCONF. In that mode auto-confirm is disabled and `ota confirm` / `ota reject` are required. Both are console-only and never delegable to the agent (**AGENT** verb set), and both are audited with the operator identity (**CONSOLE**). `ota fetch`/`ota install` are refused while probation is active.

*Rejected:*
- **Confirm in kmain** (the finding itself).
- **Operator-only confirm.** An unattended unit would sit in probation until three power cycles.
- **A kernel-only timeout with no watchdog.** A hung kernel cannot time itself out, which is why FAULT is an entry criterion and OTA-11 arms the WDT from the skeleton on probationary boots.

### D4. BCB v2: mirrored, sequence-numbered, guarded — still one shared file

`boot/rk3588-skeleton/src/bootctl.rs` stays the single source of truth (skeleton `mod bootctl`, kernel `#[path]` at `src/kernel/mod.rs:166-167`, host tests at `tests/kernel_unit_tests.rs:35982`).

Format v2 layout:
- a `seq: u32` at offset 20,
- a `flags: u8` at 24,
- CRC32 over 0..28 at offset 28.

Placement and update rules:
- **Copies:** copy 0 at LBA 16383 and copy 1 at LBA 16382, the new `BCB_MIRROR_LBA`. Both sit in the zero padding that `rk3588_make_sdimage.py` leaves before the kernel header.
- **Read:** decode both, choose the valid copy with the newest `seq` (wrapping compare). A v1 block decodes as `seq=0`, for migration.
- **Write:** write `seq+1` into the **stale** copy (`write_target()`), so a torn write never destroys the newest valid copy.

New pure operations:
- `try_stage(slot, version) -> Result<Self, BcbError>` refuses `slot == active_slot` (APPX v02).
- `abandon()` sets `tries_remaining = 0` so the next `choose()` rolls back immediately.
- `fallback_decision(failed_slot) -> Option<BootDecision>` is used by the skeleton in OTA-11.
- `OTA_WINDOW_START_LBA` / `OTA_WINDOW_END_LBA = SLOT_B_HDR_LBA + (SLOT_B_HDR_LBA − SLOT_A_HDR_LBA)` = 147456, and `SLOT_CAPACITY_BYTES`.

*Rejected:*
- **MAC or signature on the BCB.** The skeleton has no secret storage until ROT's OTP work lands, and a key in the skeleton image on the same card adds nothing. The integrity control is verified boot (SUPPLY): the BCB only chooses between two signed images. The residual downgrade risk is recorded under Risks.
- **A GPT partition for the BCB.** RKNS images have no GPT.

### D5. QEMU: separate the EFS2 region from the OTA window and use the silicon LBAs

EFS2 on virtio currently covers the whole device from LBA 0 (`fs.rs:2799`), so the OTA test writes into a live FS log (storage-fs-ota-04).

Change to the VirtioBlk arm:
1. Probe the superblock at `VIRTIO_FS_BASE_LBA = OTA_WINDOW_END_LBA` (72 MiB) first.
2. If that fails, probe the legacy base 0. A legacy volume keeps working; OTA is simply refused on it.
3. If neither mounts, format at the new base when `capacity ≥ base + MIN_REGION_SECTORS`, else at 0.

`read_superblock` already works with a non-zero `region_base` (`fs.rs:861-889`, used by DwmmcSd at 4 GiB).

The doorbell refuses to stage when the OTA window overlaps `fs::region_bounds()` or any compile-time blob LBA (`NEXUSAI_LLM_DISK_BLOB_LBA`, `…_PLANNER_…`, `…_TTS_…`, build.rs:1270-1301). The check is `ota_doorbell_plan::window_conflicts`.

*Rejected:* a QEMU-only tail window. QEMU would then test different LBAs than silicon, and the byte-exact contract with the skeleton would never be exercised off-board.

### D6. Transport: authenticated delivery first, with the pipeline reused

`deliver()` is already split from HTTP (`ota_doorbell.rs:227-231`). Two authenticated ways in:
1. **`ota install <artifact-path> <image-path>`** reads both files from EFS2 after an SFTP push over the existing key-only SSH server. Inbound works on the 5B today, so this path needs neither NET nor TLS. This is the board rehearsal path.
2. **`ota fetch https://host[:port]/artifact /image`** uses `https_client` with a mandatory host pin. It needs a new sink API, because `HTTPS_RESPONSE_MAX` is 16 MiB and `on_body_chunk` fires only for chunked bodies (`https_client.rs:279-282, 498-510`). It also needs a port parameter, because `HTTPS_PORT` is fixed at 443 (`:275`). The image streams straight into the inactive slot with an incremental SHA-256.

Both paths end in a **read-back digest from the medium**: `ota::stage_candidate_digest(readback)` re-binds against what is actually on the SD card. This keeps the TOCTOU guarantee of `stage_candidate` (`ota.rs:780-803`) and also catches write corruption. Plain `http://` survives only under a test-only feature, `ota-http-insecure`.

*Rejected:* keeping plain HTTP in any shipped build. The payload is signed, but HIPAA §164.312(e)(1) transmission security and the confidentiality of firmware IP argue against it.

### D7. Refuse unbootable or incompatible payloads before arming probation

`boot/rk3588-skeleton/src/verify.rs` is pure and already host-mounted at `tests/kernel_unit_tests.rs:35823`. The kernel gains `#[path]` to it as `kernel::boot_image_verify`, the same pattern as `bootctl`. On `soc-rk3588` builds the doorbell requires all of the following before writing the slot:
- the image parses as a boot header (`parse_header`);
- `image_size + 512 == image.len()`;
- `header.image_version == manifest_version`, which binds the two version namespaces;
- when a boot pubkey is compiled in (**SUPPLY** verified-boot images), `verify_image` passes.

The manifest `target` becomes enforced against a compile-time board id. A payload v2 (`NXOTAPL2`) adds `image_kind`, `min_bootloader_abi` and `state_format_{min,max}` (see D8). `NXOTAPL1` is accepted only in non-production builds.

### D8. Persisted-format compatibility across A/B

A candidate on probation must keep every persisted format readable by the slot it may roll back to. Upgrading a format happens in an `ota_probation::on_confirmed()` hook, never at boot.

Concrete hazard today: adding an `OtaError` variant makes the previous kernel's `valid_error()` (`ota.rs:388`) reject the blob as `BadMetadata`. The previous kernel then resets to defaults, which is extra defect (a) again.

The OTA-owned formats are the state blob v3, BCB v1/v2, handoff v1/v2 and NXOTAPL1/2. They are registered in `docs/architecture/persisted-formats.md`. The unversioned conf files named by the completeness critic are listed there with their owning workstream (KEYS, AGENT, EGRESS, CONSOLE).

---

## Contracts

**Produced — C-BLK** (owner OTA). Module `src/kernel/block_dev.rs`. It depends only on `crate::drivers::{blk_virtio, blk_dwmmc}` and is host-mountable against the mock drivers at `tests/kernel_unit_tests.rs:2377` and `:2501`.

```rust
pub const SECTOR_BYTES: usize = 512;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlkError { Io, Timeout, OutOfRange, NotPresent }

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MediumKind { VirtioBlk, DwmmcSd }

pub trait BlockDevice: Sync {
    /// `buf.len()` must be a non-zero multiple of 512.
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError>;
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError>;
    /// Returns only when every completed write is durable on the medium.
    fn flush(&self) -> Result<(), BlkError>;
    /// Trustworthy for WRITERS (DWMMC: CSD-decoded, never the 2 TiB read floor).
    fn capacity_sectors(&self) -> Option<u64>;
    fn kind(&self) -> MediumKind;
}

pub struct VirtioBlkDevice;  pub static VIRTIO_BLK: VirtioBlkDevice;
#[cfg(any(feature = "blk-tf-sdmmc", test))]
pub struct DwmmcSdDevice;    pub static DWMMC_SD: DwmmcSdDevice;

/// The medium the first stage boots from; wraps it in the < OTA_WINDOW_START_LBA write fence.
pub fn boot_medium() -> Option<&'static dyn BlockDevice>;
```

Adaptations from the sketch:
- `kind()` is added so callers can log and choose layout policy.
- The existing drivers return `Result<(), ()>`, so driver faults map to `Io`. `Timeout` is reserved until a driver reports it separately.
- `OutOfRange` is also used for the boot-medium write fence.

EFS2 may migrate `fs.rs:786-825` `disk_read`/`disk_write` onto this trait. FAULT may use `boot_medium()` for a reset-reason sector inside the OTA window only if OTA allocates it. OTA reserves LBA 16381 for that purpose and documents it in `bootctl.rs`.

**Produced (OTA-internal API, used by other workstreams' call sites):** `ota_probation::report(Criterion)` and `ota_probation::probation_active() -> bool`. MED, SVC and AUDIT call `report` from their own init paths. AGENT and CONSOLE read `probation_active()` to refuse risky verbs during probation.

**Consumed — used exactly as named, with the adaptations requested below:**
- **C-FAULT:** `safe_reset(ResetReason::OtaRollback) -> !`, `last_reset_reason()`, `supervisor::heartbeat(ServiceId::OtaManager)`. *Request:* a `watchdog_armed() -> bool` query for the `WatchdogArmed` criterion. *Request:* a pure DW-WDT register module with no `crate::` imports, includable by the skeleton via `#[path]`. If FAULT prefers otherwise, OTA-11 adds `boot/rk3588-skeleton/src/wdt.rs` as the shared file, following the `bootctl.rs` pattern. `safe_reset` must call `blk_dwmmc::prepare_for_reboot()` first, as `power.rs:174-179` already does for `reboot`.
- **C-SVC:** `service_pump(PumpOrigin)`. *Request:* a `last_pump_ms() -> u64` accessor so `ServicePumpLive` can prove the listeners are actually serviced.
- **C-TIME:** `monotonic_ms()` for the deadline and the stable window. The fallback is `metrics::uptime_ticks()` divided by `counter_frequency_hz()`.
- **C-NET:** `resolve_mac` / DNS for the OTA-10 fetch host on a real LAN.
- **C-KEYROLES:** `KeyRole::OtaVerify` for `ota::verify_artifact` (`ota.rs:717-719`) and for the `sign_ota_manifest.py` default key id. *Request* two additional roles: `KeyRole::OtaStateHmac` (today's literal 0xA501 at `ota.rs:243`) and `KeyRole::BootImageVerify` (the public key the skeleton pins as `NEXUSAI_BOOT_PUBKEY`, reused by the doorbell pre-check in OTA-9).
- **C-SIGNEDCONF:** `signed_conf::load_verified("/etc/nexusai/ota.conf", <role KEYS assigns to device policy>)`.
- **C-UCFCHECK:** UPD-001 edits go in `docs/compliance/UCF_CONTROLS.yaml:797-835`, followed by `python3 tools/compliance/ucf_export.py --emit`.

---

## Tasks

### OTA-1 — C-BLK block-device trait, write fence and flush semantics
- **Files:** `src/kernel/block_dev.rs` (new), `src/kernel/mod.rs`, `src/drivers/blk_dwmmc.rs` (CMD13 `wait_ready` helper; `write_block` doc at 2379-2382), `src/drivers/blk_virtio.rs` (document the write-through choice at 188-189), `tests/kernel_unit_tests.rs` (add `flush` and `real_capacity_sectors` to the mocks at 2377/2501; mount `block_dev.rs`).
- **Approach:**
  - Implement the trait exactly as in **Contracts**.
  - The DWMMC wrapper re-slices sectors as `fs.rs:814-822` does and checks `lba + n ≤ real_capacity_sectors()`.
  - `boot_medium()` returns a `FencedDevice<'static>` that refuses any write range starting below `OTA_WINDOW_START_LBA`. Until OTA-3 adds the constant, OTA-1 defines it locally, then switches to the bootctl import.
  - Map `Err(())` to `BlkError::Io` and a failed `init()` to `NotPresent`.
  - No caller changes in this task, so it lands independently and unblocks EFS2 and FAULT.
- **Tests (host):**
  - `block_dev_virtio_roundtrip`
  - `block_dev_rejects_unaligned_and_empty`
  - `block_dev_out_of_range_vs_capacity`
  - `block_dev_not_present_when_init_fails` (mock `AVAILABLE` hook)
  - `block_dev_fence_refuses_skeleton_region`
  - `block_dev_dwmmc_uses_csd_capacity`
- **Board:** `flush()` CMD13 polling is exercised in OTA-15 B-3.
- **Size:** M
- **Depends on:** —

### OTA-2 — Mount the real `ota.rs` on the host; negative-path suite
- **Files:** `tests/kernel_unit_tests.rs`: add a settable `arch::monotonic` shim (`load_counter`, `ensure_at_least`, `test_set`) to `mod arch` at 2596; extend the `kernel::security` stub at 2046 with a test registry (`find_trusted_key`, `is_key_revoked`, `test_install`, `test_revoke`), default empty so the tls_pinfile tests keep getting `None`; add `sha256` and `hmac_sha256` to the `kernel::cpufeatures` shim at 2079 via the `sha2`/`hmac` crates; `#[path = "../src/kernel/ota.rs"] mod kernel_ota_real;`; delete the simulation at 4609.
- **Approach:**
  - Tests serialise on a mutex and reset with `ota::init_boot` plus `__test_reset_backend_latches` (`ota.rs:616`).
  - Register the Ed25519 verifier with ed25519-dalek, as the verify.rs mount at 35823 does.
  - Fixtures are signed with a new **seeded** fixture key (`tools/sign_ota_manifest.py keygen --seed …`, public by construction per `:136-141`). New artifacts v5, v7 and v8 go into `tests/fixtures/ota/` with a README recording the seed and the commands.
- **Tests (host):**
  - `ota_rejects_downgrade_below_floor`
  - `ota_equal_version_reinstall_is_accepted` (documents current semantics)
  - `ota_floor_moves_only_on_confirm`
  - `ota_replay_older_sequence_rejected`
  - `ota_replay_below_monotonic_rejected`
  - `ota_import_rejects_tampered_tag`
  - `ota_import_rejects_revoked_hinted_key`
  - `ota_stage_rejects_image_swapped_after_verify`
  - `ota_trigger_rollback_keeps_floor`
  - `ota_state_blob_v3_roundtrip`
- **Size:** M
- **Depends on:** — (independent of CI's C-AUDITSHIM because `ota.rs` does not audit)

### OTA-3 — BCB v2 (mirrored, seq, guards) in shared `bootctl.rs`
- **Files:** `boot/rk3588-skeleton/src/bootctl.rs`, `boot/rk3588-skeleton/src/main.rs` (read/write at 1164-1197 via `bootctl::read_pair`/`write_target`), `tools/rk3588_make_sdimage.py` (`build_bcb` v2 plus mirror), `tools/check_ota_bcb.py` (v2, both copies, `--expect-active`, `--expect-seq-advanced`), `tests/fixtures/ota/bcb_vectors.json` (new), `tests/kernel_unit_tests.rs` (`bootctl_tests` at 35985).
- **Approach:**
  - Implement D4.
  - `encode` always writes v2. `decode` accepts v1 (as `seq=0`) and v2.
  - `try_stage` returns `Err(BcbError::BadSlotFields)` on `slot == active_slot`.
  - The skeleton writes back into the stale copy every boot, which also spreads wear across the two sectors.
  - A shared JSON vector file drives both the Rust tests and the Python simulator's self-test (OTA-8), so the two `choose()` implementations cannot drift.
- **Tests (host):**
  - `bcb_v2_roundtrip`
  - `bcb_v1_decodes_for_migration`
  - `bcb_pair_picks_newest_valid`
  - `bcb_torn_write_keeps_previous_copy`
  - `bcb_seq_wraps`
  - `bcb_try_stage_refuses_active_slot`
  - `bcb_abandon_rolls_back_next_choose`
  - `bcb_vectors_match_json`
- **Tests (python):** `tests/python/test_rk3588_sdimage.py` checks both BCB sectors in a built image.
- **Size:** M
- **Depends on:** —

### OTA-4 — Kernel reads the BCB at boot; reconcile; `ota install`; route the doorbell through C-BLK
- **Files:**
  - `src/kernel/ota_boot_reconcile.rs` (new, pure)
  - `boot/rk3588-skeleton/src/measurement.rs` (v2 flags; decode accepts v1 and v2) and skeleton `main.rs` (sets the flags from `BootDecision`)
  - `src/kernel/ota.rs` (`adopt_boot_verdict`, `raise_floor`, `stage_candidate_digest`; remove tries code; rewrite header 1-27)
  - `src/kernel/ota_doorbell.rs`:
    - replace every `blk_virtio::*` with `block_dev::boot_medium()`;
    - `read_bcb_or_initial` → `read_pair`;
    - add the kernel↔BCB agreement gate;
    - add read-back digest;
    - `DeliverError::{NoMedium, WindowConflict, StateDiverged, ProbationActive}`;
    - delete `confirm_pending_boot`, which moves to OTA-5
  - `src/main.rs` (replace the block at 3449-3545 with: read handoff (2409-2438, now also under non-rk3588 as `None`) → import state → `ota_boot_reconcile::reconcile` → `ota::adopt_boot_verdict` → persist → hand the verdict to `ota_probation`)
  - `src/kernel/cli.rs` (`handle_ota_command` at 40170: `install`, `bcb`, and `status` extended with floor, BCB and verdict)
  - `tests/kernel_unit_tests.rs`
- **Approach:**
  - Implement D2.
  - `ota install` reads both files with `fs::read_file_path` into `try_reserve` buffers bounded by `MAX_ARTIFACT_BYTES` and `SLOT_CAPACITY_BYTES`, then calls the existing `deliver()`.
  - The doorbell refuses to stage when:
    - `ota::snapshot().active_slot != bcb.active_slot`,
    - the stage is `PendingBoot`, or
    - `try_stage` fails.
  - After the slot write, the doorbell hashes the slot back through `read_blocks`, 64-sector chunks per `ota_doorbell_plan::IMAGE_WRITE_CHUNK_SECTORS`.
  - Every verdict other than `Normal`/`NoMedium` produces an audit record (resource `ota/boot-verdict`) and a single UART line with a stable prefix, `nexusai: ota verdict=<name> …`, so QEMU tests can grep it.
  - Until OTA-5 lands, `Probation` keeps today's behaviour behind a `// TEMP` note. That ordering is intentional so OTA-4 and OTA-5 can land as two reviewable commits.
- **Tests (host):** `reconcile_*` table tests, one per verdict, plus:
  - `reconcile_power_cut_between_persist_and_bcb`
  - `reconcile_state_lost_after_confirm_b_raises_floor`
  - `reconcile_replayed_blob_older_than_bcb`
  - `reconcile_v1_handoff_uses_bcb_inference`
  - `reconcile_not_chosen_never_confirms`
  - `doorbell_refuses_stage_onto_active_slot` (via the pure plan helpers)
- **Tests (QEMU):** existing `make test-ota-delivery` still passes, retargeted to the ≥256 MiB disk from OTA-6.
- **Size:** L
- **Depends on:** OTA-1, OTA-2, OTA-3, OTA-6

### OTA-5 — Health-gated confirm, probation deadline, operator mode
- **Files:**
  - `src/kernel/ota_health.rs` (new, pure)
  - `src/kernel/ota_probation.rs` (new)
  - `src/main.rs`: criterion reports after backend selection (2511-2527), `sshd::init` (3792), `mllpd`/`dicom_scp`/`ieee11073d` (3907/3930/3953, feature-gated); register an ungated `task_ota_probation`; remove the self-issued OtaManager heartbeat at 393
  - `src/kernel/cli.rs`: `ota confirm | reject | probation`; add the new verbs to the never-delegable set next to `ota` at 16285 (coordinate with AGENT)
  - `build.rs`: pass-through `NEXUSAI_OTA_PROBATION_{STABLE,DEADLINE}_S`, test builds only
  - `Cargo.toml`: `ota-test-hooks` feature, commented as test-only
  - `tests/kernel_unit_tests.rs`
- **Approach:**
  - Implement D3.
  - Defaults are stable 120 s and deadline 600 s, overridable by signed `ota.conf` (decision 3).
  - The required mask is a `const` chosen by `cfg`: base, plus `MedicalListenersBound` under `medical-device`.
  - Confirm and reject are idempotent and ordered persist → BCB → flush, following the atomic-switch contract at `ota.rs:1-21`.
  - In operator mode, `ota reject` performs the same abandon-and-reset sequence as a failed gate.
  - `ota-test-hooks` adds `ota test fail <criterion>`, `ota test stop-after-persist` and `ota test corrupt-slot`. `build.rs` refuses the feature together with any `board-*` feature unless `ota-rehearsal` is also set (OTA-15).
- **Tests (host):**
  - `health_confirms_after_stable_window`
  - `health_fault_restarts_window`
  - `health_deadline_rejects_with_missing_criteria`
  - `health_operator_mode_never_autoconfirms`
  - `health_ignores_criteria_outside_profile`
  - `health_monotonic_only`
- **Tests (QEMU):** OTA-8 scenarios (a), (c) and (d).
- **Size:** L
- **Depends on:** OTA-4, FAULT, SVC, KEYS (signed conf), TIME (soft), AGENT/CONSOLE (tiering, attribution)

### OTA-6 — Separate the QEMU EFS2 region from the OTA window; overlap guards
- **Files:** `src/kernel/fs.rs` (VirtioBlk arm at 2785-2800: probe new base, then legacy 0; `pub fn region_bounds()`), `src/kernel/ota_doorbell_plan.rs` (`window_conflicts(window, fs_region, blob_lbas)`), `build.rs` (under `CARGO_FEATURE_SOC_RK3588`, fail if any `NEXUSAI_*_BLOB_LBA < OTA_WINDOW_END_LBA`), `tools/stage_nexusai_fs_image.py` (`--region-start-lba`, next to `--region-end-lba` at 509-531), `Makefile` (fix the comment at 3814-3817), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - Implement D5.
  - The reformat-on-failure policy itself belongs to **EFS2**. This task changes only which base is probed and formatted, and must be reviewed by EFS2.
- **Tests (host)** in `kernel_fs_backend_tests` near 39889:
  - `fs_virtio_new_volume_starts_after_ota_window`
  - `fs_virtio_legacy_volume_at_lba0_still_mounts`
  - `fs_virtio_small_disk_formats_at_zero`
  - `window_conflict_detects_fs_overlap`
  - `window_conflict_detects_blob_overlap`
- **Size:** M
- **Depends on:** OTA-1, OTA-3; EFS2 review

### OTA-7 — Board image builders emit A/B; size and region guards; fast-flash resets the BCB
- **Files:** `Makefile` (every `rk3588_make_sdimage.py` call at 4804, 4862, 4942, 5063 gains `--ab`), `tools/rk3588_make_sdimage.py` (kernel guard: `512 + len(kern) ≤ SLOT_CAPACITY_BYTES`; `_MAX_BL31` ends before LBA 16381), `tools/rk3588_kernel_payload.py` + `flash-orangepi-5b-llm-kernel` (5141-5169), `boot/rk3588-skeleton/src/main.rs` (`MAX_KERNEL` at 1118 → `bootctl::SLOT_CAPACITY_BYTES − 512`), `src/kernel/ota_doorbell_plan.rs` (derive `MAX_OTA_IMAGE_BYTES` from the same constant, keeping a one-sector margin), `tests/python/test_rk3588_sdimage.py`.
- **Approach:**
  - The Python constants mirror `bootctl.rs`. The existing Rust test `python_packer_bcb_decodes` (36114) is updated to check the v2 layout.
  - The fast-flash payload starts at LBA 16382 and carries a fresh initial BCB pair (active A). The target prints `BCB reset to slot A`, and `dd` switches to `bs=512 seek=16382`.
- **Tests:**
  - python: `test_sdimage_writes_bcb_pair`, `test_sdimage_rejects_oversize_kernel`, `test_sdimage_rejects_bl31_into_bcb`, `test_kernel_payload_resets_bcb`
  - host: `plan_max_image_fits_slot`
- **Size:** M
- **Depends on:** OTA-3

### OTA-8 — Multi-boot QEMU A/B harness with negative cases
- **Files:** `tools/ota_skeleton_sim.py` (new: `choose`, `hang N`, `show`; implements `bootctl` semantics and self-tests against `bcb_vectors.json`), `Makefile` (new target `test-ota-ab`, modelled on `test-ota-delivery` at 3803; disk ≥ 256 MiB; `-no-reboot`; the same FS-seed/HIPAA prerequisites), `tests/fixtures/ota/` (seeded-key artifacts v5/v7/v8, images, `target=qemu-virt`).
- **Scenarios**, each a separate boot sequence on a fresh disk (the harness runs `ota_skeleton_sim.py choose` between boots):
  - **(a) Happy path.** Stage v7 → sim choose → boot 2. Expect `nexusai: ota verdict=probation slot=B`, then `ota: probation passed`. Check with `check_ota_bcb.py --expect-active 1 --expect-pending 255`.
  - **(b) Downgrade.** After (a), `ota install` v5 → expect `manifest version below anti-rollback floor` and the BCB unchanged.
  - **(c) Tries exhausted.** Stage v7 → `sim hang 3` → sim choose → boot. Expect `verdict=rolled-back` and a floor that is unchanged in `ota status`. Re-staging v7 is accepted onto B.
  - **(d) Health fail.** Build with `ota-test-hooks`, fail `sshd`, deadline 20 s → expect `ota: probation failed (timeout: sshd)`. QEMU exits through `safe_reset` → sim choose → boot → `verdict=rolled-back`.
  - **(e) Power cut.** `ota test stop-after-persist` → reboot → expect `verdict=staged-not-armed`.
  - **(f) Legacy volume.** A legacy LBA-0 volume → `ota install` → expect `window conflict`.
  - **(g) Plain reboot without the sim.** Expect `verdict=not-chosen` and no confirm.
- **Size:** L
- **Depends on:** OTA-4, OTA-5, OTA-6, FAULT (QEMU `safe_reset` via PSCI SYSTEM_RESET); CI adds the target to its QEMU job

### OTA-9 — Refuse unbootable or incompatible payloads; manifest compatibility fields
- **Files:** `src/kernel/mod.rs` (`#[path = "../../boot/rk3588-skeleton/src/verify.rs"] pub mod boot_image_verify;`), `src/kernel/ota_doorbell.rs`, `src/kernel/ota_artifact.rs` (NXOTAPL2 fields; PL1 gated by `cfg(not(feature = "production"))`, or by whichever production marker SUPPLY/TRUTH settle on), `tools/sign_ota_manifest.py` (`--image-kind`, `--min-bootloader-abi`, `--state-format-min/max`, default `--target` required), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - Implement D7.
  - The board id is a `const` set by `cfg`: `board-orangepi-5b` → `"orangepi-5b"`, otherwise `"qemu-virt"`.
  - `image_kind` = 1 means an RK3588 signed boot image. `min_bootloader_abi` is compared against a new skeleton ABI byte carried in handoff v2 (byte 7, currently reserved).
- **Tests (host):**
  - `doorbell_rejects_non_boot_image_on_rk3588_profile`
  - `doorbell_rejects_version_mismatch_header_vs_manifest`
  - `artifact_pl2_roundtrip`
  - `artifact_rejects_wrong_target`
  - `artifact_pl1_rejected_in_production_profile`
- **Size:** M
- **Depends on:** OTA-2, OTA-4, KEYS (`BootImageVerify` role), SUPPLY (signed 5B boot images)

### OTA-10 — Authenticated pull transport (TLS), streaming to the slot
- **Files:** `src/kernel/https_client.rs` (`https_get_to_sink(host, dst_ip, port, path, max_body, sink)`, firing for Content-Length and chunked bodies without accumulating), `src/kernel/ota_doorbell.rs` (`fetch_and_deliver` takes a URL; pre-verify the manifest before the image leg; stream through `block_dev` with an incremental SHA-256; then the read-back digest), `src/kernel/ota.rs` (`verify_manifest` split out of `verify_artifact` so the manifest is authenticated before any slot write), `Cargo.toml` (`ota-http-insecure`, test-only, refused with `board-*` in `build.rs`), `src/kernel/cli.rs`, `Makefile` (`test-ota-delivery` moves to TLS using a Python `ssl` TLS 1.3 file server with a cert from `tools/medical_test_env/provision.py`, plus a pin install over the console).
- **Approach:**
  - The unverified bytes land only in the inactive slot. The BCB is not touched until the digest matches.
  - A host pin is mandatory, managed by EGRESS's signed pin file.
  - DNS and the gateway come from C-NET.
- **Tests:**
  - host: `https_sink_receives_content_length_body_in_order`, `https_sink_enforces_max_body`
  - QEMU: TLS `test-ota-delivery`
  - board: B-10
- **Size:** L
- **Depends on:** OTA-1, OTA-4, NET, EGRESS, KEYS

### OTA-11 — Skeleton: other-slot fallback and probation watchdog
- **Files:** `boot/rk3588-skeleton/src/main.rs` (factor 1199-1300 into `load_slot(sd, slot) -> Result<Loaded, &'static str>`; on a probationary failure use `bootctl::fallback_decision` → write back → load active and set handoff `FALLBACK`; on an active-slot failure follow decision 4; arm the WDT before ERET on probationary boots), a WDT register module (from FAULT, or `boot/rk3588-skeleton/src/wdt.rs`), `tests/kernel_unit_tests.rs` (`fallback_decision` tests).
- **WDT facts (board-verify; the driver belongs to FAULT):**
  - Base 0xFEAF0000, compatible `rockchip,rk3588-wdt`/`snps,dw-wdt`, clocks `TCLK_WDT0`/`PCLK_WDT0`, SPI 315 (mainline DT patch, https://www.spinics.net/lists/kernel/msg4740103.html).
  - DW-WDT registers CR 0x00 (bit0 EN), TORR 0x04, CCVR 0x08, CRR 0x0C (kick 0x76). Timeout is `2^(16+TOP)` tclk cycles (https://github.com/torvalds/linux/blob/master/drivers/watchdog/dw_wdt.c).
  - WDT_EN cannot be cleared by software, so the candidate kernel **must** pet. OTA-9's `min_bootloader_abi` lets the doorbell refuse a candidate that predates FAULT's petting.
- **Tests:** host `fallback_probationary_failure_rolls_back_immediately`, `fallback_active_failure_policy`; board B-6 and B-7.
- **Size:** M
- **Depends on:** OTA-3, OTA-4, FAULT

### OTA-12 — Resumable fetch (optional; see decision 1)
- **Files:** `src/kernel/ota_doorbell.rs`, `src/kernel/ota_doorbell_plan.rs` (cursor math), `/ota/fetch.cursor` format (manifest_hash, bytes_committed).
- **Approach:** On `ota fetch` with the same manifest hash, re-hash the committed sectors by read-back and request `Range: bytes=N-`. If the server does not answer 206, restart from zero. Loss of the cursor is harmless because the BCB is unarmed.
- **Tests:** host `cursor_resume_offsets_sector_aligned`, `cursor_mismatch_restarts`; QEMU optional.
- **Size:** M
- **Depends on:** OTA-10

### OTA-13 — Persisted-format compatibility rule and registry
- **Files:** `docs/architecture/persisted-formats.md` (new), `src/kernel/ota_probation.rs` (`on_confirmed` hook list), `src/kernel/ota.rs` (doc rule next to `format_version != 3` at 1059), `tests/kernel_unit_tests.rs`.
- **Approach:**
  - Implement D8.
  - The registry lists the version, the readers and the N-1 rule for every OTA-owned format.
  - The unversioned confs from the completeness critic (security_config, agent.conf, rbac, peer-pins.conf, server-pins.conf, nexusai.conf) are listed with their owners (KEYS, AGENT, EGRESS, CONSOLE) to adopt.
- **Tests (host):** `export_during_probation_uses_rollback_readable_format`, `n_minus_1_reader_accepts_current_blob`, which keeps a frozen copy of the v3 reader constants.
- **Size:** S
- **Depends on:** OTA-5

### OTA-14 — Documentation and UCF truth for the OTA path
- **Files:**
  - `docs/rfcs/0002-hardware-rot-verified-ota.md` (status block 3-35)
  - `docs/deployment/AB_PARTITION_LAYOUT.md`: add the real RK3588 raw-LBA layout; un-tick the FAT boot pointer at 91-92 and mark it unimplemented; U-Boot/FAT boards go to **BOARD**
  - `README.md:64,103`
  - `HANDBOOK.md:315` (new `ota` verbs)
  - `docs/PRODUCTION_READINESS.md:20`
  - `docs/compliance/UCF_CONTROLS.yaml` UPD-001 (797-835): `current_state.notes` and `references` point at the new tests; the note "None of these are kernel-side work" is removed
  - regenerate with `ucf_export.py --emit`; never hand-edit `COMPLIANCE_*_CONTROLS.md`
- **Tests:** `python3 tools/compliance/ucf_export.py --check` (C-UCFCHECK validates evidence paths).
- **Size:** S
- **Depends on:** TRUTH, OTA-4, OTA-5, OTA-8

### OTA-15 — Board rehearsal: one flash, stage → boot → confirm → rollback
- **Files:** `Makefile` (new `image-orangepi-5b-ota-rehearsal` = `image-orangepi-5b-llm` + `--ab` + features `ota-test-hooks,ota-rehearsal`, and a helper that builds and signs the candidate kernels `k2`/`k3`), `docs/deployment/ota-board-rehearsal.md` (procedure plus expected transcript), transcript archived at SOAK's evidence location (not the git-ignored `.state/`).
- **Approach:** The steps are in **Board verification needs**. One flash covers B-1 to B-9. B-10 needs NET.
- **Size:** M
- **Depends on:** OTA-1…OTA-11, FAULT, SOAK (archive), NET (B-10 only)

---

## Board verification needs

One flash of `make image-orangepi-5b-ota-rehearsal` (OTA-15), with the owner's usual picocom session on the 5B debug UART. Two candidate artifacts are prepared on the host:
- `k2` is the same kernel with a build tag, signed by `tools/sign_boot_image.py` then `tools/sign_ota_manifest.py sign --version 2 --target orangepi-5b`.
- `k3` is the same at version 3.

Both are pushed with `sftp` to `/ota/incoming/` over the wired LAN. Inbound SSH already works on the 5B, so C-NET is not needed until B-10.

| # | What | Console commands | Expected output | Failure means |
|---|---|---|---|---|
| B-1 | Skeleton BCB writeback (first silicon run of `sdmmc.rs:987` CMD24) | power-cycle twice; `ota bcb` | each boot: `bootctl: slot=A`; `ota bcb` → `copy0 LBA16383 v2 ok`, `copy1 LBA16382 v2 ok`, `seq` advanced by 2, `boot_counter` +2 | no seq advance → skeleton write path broken; **stop**, rollback impossible (debug `sdmmc.rs` write) |
| B-2 | Kernel BCB read over DWMMC + verdict | `ota status` | `verdict=normal active=A floor=1` and `medium=dwmmc` | `medium=none` → `boot_medium()` cfg wrong |
| B-3 | Slot write + read-back + flush on SD | `ota install /ota/incoming/k2.nxota /ota/incoming/k2.bin`; `ota bcb` | `wrote N sectors at LBA 81920 (slot 1)`, `read-back digest OK`, `candidate staged slot=B version=2`; BCB `pending=B tries=3` | digest mismatch → DWMMC multi-block write (`blk_dwmmc.rs:2037`) corrupting; do not proceed |
| B-4 | Probation → health-gated confirm | reboot (FAULT `safe_reset`; power-cycle if still broken); wait; `ota probation`; `ota bcb` | skeleton `bootctl: slot=B (probation, tries left=2)`; kernel `ota verdict=probation slot=B`; criteria all `ok`; after the stable window `ota: probation passed — slot B v2 confirmed`; BCB `active=B pending=none`; `ota status floor=2` | a criterion never `ok` → that subsystem is unhealthy on silicon (record which); auto-rollback would follow at the deadline |
| B-5 | Downgrade refused on silicon | `ota install …v1…` | `manifest version below anti-rollback floor`; BCB unchanged | floor not persisted/restored → OTA-4 regression |
| B-6 | Kernel-initiated rollback | `ota install k3…` → reboot → `ota test fail sshd` (hook) and wait for the deadline, or `ota reject` | `ota: probation failed (…)` or `rejected by operator`; reset; skeleton `bootctl: slot=B (ROLLBACK: pending slot exhausted)`; kernel `verdict=rolled-back abandoned=A v3`; floor stays 2 | no reset → FAULT `safe_reset` not working on 5B; wrong verdict → OTA-4 |
| B-7 | Skeleton fallback on unbootable candidate | stage k3 again; `ota test corrupt-slot`; reboot | skeleton `bootctl: slot=A load failed → fallback to slot B`; kernel `verdict=rolled-back cause=fallback` | HALT → OTA-11 fallback not wired |
| B-8 | Watchdog reset during probation with SD in UHS (see Risks) | stage k3; reboot; during probation `ota test hang` (IRQs masked) | within WDT timeout + boot time the skeleton banner returns; `tries left=1` | **no banner** → card stuck at 1.8 V after SoC-only reset (`blk_dwmmc.rs:2343-2348`, `power.rs:174-179`); take decision 6 mitigation before shipping auto-rollback |
| B-9 | Fast flash resets the BCB | host `make flash-orangepi-5b-llm-kernel`; boot | `BCB reset to slot A` on host; board `bootctl: slot=A`, `verdict=adopted` or `normal` | board still boots B → OTA-7 payload offset wrong |
| B-10 | TLS pull on a real LAN (needs NET, EGRESS) | `ota fetch https://<host-ip>:8443/k3.nxota /k3.bin` | `tls13 … pin ok`, streamed write, `read-back digest OK`, staged | gateway/ARP → NET; handshake → EGRESS/TLS |

Everything else (state machine, reconcile, BCB format, health evaluator, builders, the QEMU multi-boot scenarios) is verified in host tests and QEMU first.

---

## Open decisions for the owner

1. **Production transport.** Options: SFTP push (`ota install`) only, TLS pull only, or both. *Recommendation:* both. Ship SFTP push first because it is authenticated by the existing key-only SSH and works without NET. Add TLS pull (OTA-10) for fleets. Treat OTA-12 resume as optional.
2. **Network health criterion.** Options: require a DHCP lease, or require only NIC driver probe. *Recommendation:* driver probe. Additionally require a lease only if the previously confirmed boot had one (persist a `last_confirm_net_ok` bit). An unplugged cable must not roll back a good image.
3. **Default confirm mode.** Options: auto health-gated, or operator. *Recommendation:* auto by default, with signed `ota.conf` able to switch clinical sites to operator mode. Defaults stable 120 s and deadline 600 s; revisit after the SOAK data.
4. **Active-slot failure policy in the skeleton.** Options: fall back to the older slot (availability), or HALT (no downgrade). *Recommendation:* fall back only on `verified-boot` skeletons. Set handoff `FALLBACK`, and have the kernel refuse to confirm anything, raise a supervisor fault and audit ("degraded"). HALT otherwise.
5. **Slot geometry.** Options: keep 32 MiB slots, or widen to 64 MiB, which would also move `ORANGEPI5B_LLM_LBA` above 278528 and reflash every card. *Recommendation:* keep 32 MiB with the OTA-7 guards. The release kernel is 16.4 MB today. Revisit if it passes 28 MiB.
6. **SD UHS during probation.** Options: keep SDR104 (1.8 V) on probationary boots and trust FAULT's reset path to power-cycle the card, or run probationary boots at 3.3 V high-speed. The second guarantees the BootROM can reboot after a watchdog reset, at the cost of roughly halving SD reads during probation. *Recommendation:* 3.3 V during probation until B-8 proves the watchdog reset recovers with UHS on.
7. **Legacy `NXOTAPL1` payloads.** *Recommendation:* reject in production builds; accept in dev/QEMU.
8. **Skeleton/BL31 update path** (the "no bootloader A/B" half of storage-fs-ota-14). *Recommendation:* out of scope for this workstream. Document a reflash-only service procedure. Ask **SUPPLY/ROT** to evaluate whether the RK3588 BootROM scans backup idbloader copies (board-verify) before designing dual skeletons.
9. **Plain HTTP.** *Recommendation:* keep it only behind `ota-http-insecure` for QEMU tests, refused alongside `board-*` in `build.rs` and checked by CI's feature matrix.
10. **QEMU virtio EFS2 base move** (OTA-6). *Recommendation:* accept. Legacy LBA-0 volumes still mount (OTA is refused on them). New volumes form at 72 MiB. The host staging tool gains `--region-start-lba`.

---

## Risks

- **Watchdog reset may not reboot the 5B while the SD card is at 1.8 V.** The BootROM cannot read a card left in UHS mode across an SoC-only reset (`blk_dwmmc.rs:2343-2348`), and a watchdog reset cannot run `prepare_for_reboot()`. Without mitigation (decision 6, or a FAULT PMIC-reset path), automatic rollback after a hang needs a manual power cycle. B-8 settles it.
- **The skeleton CMD24 write has never run on silicon** (`sdmmc.rs:981-986`). If B-1 fails, every A/B behaviour on the board is blocked. B-1 is first in the board session for this reason.
- **FAULT dependency.** `reboot` aborts at the SMC today (`psci.rs:38-50`). Until FAULT fixes it, B-4 and B-6 need manual power cycles, and auto-reject cannot complete by itself.
- **False rejections.** A health gate that measures the environment instead of the image (cable, DHCP, a GUI starving listeners before SVC lands) would roll back good images. Mitigated by decision 2, the SVC entry criterion, and an ungated probation task.
- **The BCB is unauthenticated.** A media writer can flip slots between two signed images or inflate `slot_version` to block updates (DoS). Accepted until ROT (OTP key hash, eFuse counter). Verified boot (SUPPLY) is the integrity control.
- **The monotonic counter is simulated** (`src/arch/monotonic.rs:227`). State-blob replay is detected only through the BCB cross-check in OTA-4, and a media writer who rewrites both defeats it. Full closure belongs to ROT.
- **Format churn.** BCB v2 and handoff v2 must stay decodable by older and newer peers. Mitigated by v1 decoding and the shared JSON vectors, but a skeleton built before OTA-3 plus a kernel after it runs without the mirror. That combination is documented as supported but degraded.
- **Kernel growth.** Debug builds have exceeded 32 MiB (`.state/kernel-payload.img` 2026-07-14 is 33 MiB). After OTA-7 such builds fail the image target instead of silently overlapping slot B, so the dev workflow needs release/fast profiles for A/B images.
- **Merge contention.** `src/main.rs` boot sequencing (3440-3560) is also touched by FAULT, SVC, AUDIT and EFS2, and the tree carries large uncommitted work (Makefile, `cli.rs`). OTA keeps its `main.rs` change to one call-site block per task and lands after FAULT/SVC rebase.
- **Board time.** B-1 to B-9 are designed for one flash. If B-1 or B-8 fails, the session stops early and the rest waits for a fix flash.
- **A dev-only reformat.** OTA-6 changes where QEMU formats new virtio volumes. Stale host-staged images built without `--region-start-lba` keep mounting at LBA 0 but cannot receive OTA.
