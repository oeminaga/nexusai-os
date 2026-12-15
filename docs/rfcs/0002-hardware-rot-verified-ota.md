# RFC 0002 — Hardware Root of Trust and Verified OTA Bootloader (RK3588)

**Status:** Phases 1–4 implemented (2026-08-13, commits a33692e/3fb48d4/b13671d
+ Phase-3 bootctl); Phases 5–6 blocked on RK3588 hardware access

**Implementation notes (2026-08-13):**
- P1: `NXOTAMF1` artifact format + `src/kernel/ota_artifact.rs` parser +
  `tools/sign_ota_manifest.py` (Ed25519/ECDSA-P256), host round-trip tests.
- P2: `verified-boot` skeleton feature — v2 signed image headers for kernel
  and BL31, Ed25519 verification fail-closed, build-time-pinned
  `NEXUSAI_BOOT_PUBKEY`; `tools/sign_boot_image.py` + packer `--signed`.
- P3: A/B boot-control block at LBA 16383 (`bootctl.rs`, single source of
  truth) with probation/tries/auto-rollback; skeleton CMD24 write path
  (marked UNTESTED-ON-SILICON); packer `--ab`.
- P4: measured-boot handoff at 0x0047F000 → PCR1 (BL31), PCR2 (kernel),
  PCR3 (slot/flags/counter); `ota::lock_ota()` now latched at boot.
- P3 kernel-side complement (2026-08-13, commit TBD): the kernel→BCB
  doorbell + delivery path landed — `src/kernel/ota_doorbell.rs` owns all
  I/O (CLI `ota fetch` HTTP GET of the NXOTAMF1 artifact + image →
  `ota_artifact::parse_artifact` → `ota::verify_artifact` → candidate-slot
  write over virtio-blk → `stage_candidate` → `mark_pending_boot` →
  `/ota/state.bin` persist → BCB stage write at LBA 16383), plus the
  boot-time `confirm_pending_boot()` wiring after the state import.
  `bootctl.rs` is now genuinely shared with the kernel
  (`kernel::boot_control` via `#[path]`, as its header always claimed).
  QEMU coverage: `make test-ota-delivery` (serial transcript + host-side
  BCB sector check via `tools/check_ota_bcb.py`).  Dev/test trusted-key
  provisioning via build-time `NEXUSAI_OTA_TRUSTED_PUBKEY` (public half of
  the committed fixture only; production keys still require Phase 5).
- Deviations: no QEMU path exists for the skeleton, so P2–P4 skeleton
  wiring is compile-verified + host-contract-tested only.  (The second
  deviation originally recorded here — the kernel OTA machine having no
  live delivery caller — was closed by the P3 kernel-side complement
  above on 2026-08-13.)
**Author:** platform-engineering (analysis by Kimi Code agent, 2026-08-13)
**Reviewers:** @platform-engineering @security-engineering @compliance
**Created:** 2026-08-13
**Last updated:** 2026-08-13
**Supersedes:** —
**Related:** RFC 0001 (EL0 dispatch — accepted Option A),
`docs/compliance/specs/SP2-BOOT001-verified-boot.md`,
`docs/deployment/VERIFIED_BOOT_PER_BOARD.md`,
`docs/deployment/AB_PARTITION_LAYOUT.md`,
`docs/compliance/KEY_CEREMONY.md`

## Summary

The kernel already implements a full OTA A/B state machine with
anti-rollback floors, replay-protected persistence, signature
verification plumbing, and an attestation surface — but the entire boot
chain below the kernel is unsigned: the RK3588 BootROM loads the EL3
skeleton unauthenticated, the skeleton loads BL31 and the kernel with
only magic-word checks, the OTA slot metadata is never read before
kernel start, and every "hardware" trust primitive (monotonic counter,
trusted-key registry, attestation backend) is a software stub. This RFC
specifies the hardware-rooted verified-boot + verified-OTA design that
closes production-readiness blocker #4 ("hardware-rooted deployment
story") and pulls UCF controls BOOT-001, UPD-001 and CR-006 from
`partial` to `implemented`.

## Motivation

`docs/PRODUCTION_READINESS.md:48-54` blocks production on a
target-specific trust story for secure boot, key storage and rollback
protection, plus signed release artifacts. Today:

- Any actor with SD/eMMC write access can replace the kernel image; the
  skeleton (`boot/rk3588-skeleton/src/main.rs:988-1079`) checks only a
  magic word and size before jumping in.
- The OTA machine's tries-remaining counter (`src/kernel/ota.rs:133,
  890-916`) and persistent blob are explicitly written for a "ROM-side
  complement" that does not exist (`ota.rs:23-27`); slot selection is
  kernel self-bookkeeping (`main.rs:3033` hardcodes `Slot::A`).
- All five trusted-key slots ship zeroed (`src/kernel/security.rs:23-49`)
  and `provision_trusted_key()` has no call site, so OTA verification is
  fail-closed — no update can ever verify in production posture.
- The monotonic counter runs the Simulated RAM backend on all real
  builds (`src/arch/monotonic.rs:147-167, 194-229`); the TPM/SE/eFuse
  "profiles" are invented MMIO stubs behind disabled features.
- Attestation PCRs start zeroed; nothing measures boot stages
  (`attestation.rs` default backend is software, `:28-35`).

The cost of not doing this: a HIPAA-bound device whose entire software
stack can be silently replaced by anyone with media access, and whose
rollback protection is one reboot's worth of RAM.

## Current-state inventory (verified 2026-08-13)

Reusable as-is (real kernel code with host test coverage):

- OTA A/B state machine, anti-rollback floors, TOCTOU image re-binding,
  tries-remaining semantics, 72-byte bootloader persistence contract
  (`ota.rs:1-27, 230-280, 684-916`).
- Ed25519 / ECDSA-P-256 verifier registration, one-shot latchable
  (`ota.rs:555-607`, `crypto_backend.rs:29-30`; note `lock_ota()` is
  currently never called — the bootloader flow must call it).
- Attestation PCR extend/quote with one-shot hardware backend hook
  (`attestation.rs:142-175`).
- Keystore / key-hierarchy backend traits and provisioned-seed gating
  (`keystore.rs:82-101`, `key_hierarchy.rs:105-110`).
- Monotonic counter backend registry — a real driver drops in without
  touching consumers (`monotonic.rs:187-242`).
- Compliance scaffolding: BOOT-001/UPD-001/CR-006/KEY-002 specs, the
  per-board verified-boot playbook, A/B layout spec, key ceremony doc.

Net-new (nothing reusable exists):

1. Boot-time signature verification at every stage (BootROM→skeleton,
   skeleton→BL31, skeleton→kernel).
2. RK3588 secure-board bring-up: eFuse/OTP key-hash burn flow, Rockchip
   signed-image format support in tooling.
3. Bootloader slot selection: skeleton reads the OTA persistent blob /
   `boot-active.txt`, picks slot, decrements tries-remaining.
4. A real RK3588 OTP/eFuse driver for the monotonic counter backend
   (replacing the invented MMIO stubs).
5. Measured boot: each stage hashes the next into PCRs before jumping.
6. Trusted-key provisioning flow feeding `provision_trusted_key()` at
   manufacturing; offline OTA manifest/image signing tool; CI
   signed-release path.

Doc/code drift to reconcile while implementing: `SECURITY.md:87`
("OTA state HMAC'd but plaintext") vs. the bespoke XOR keystream in
`ota.rs:358-378`; `AB_PARTITION_LAYOUT.md:87-107` claims
`stage_candidate` writes slot directories, but the code performs no I/O.

## Detailed design

### Trust chain

```
Stage 0  RK3588 BootROM (vendor RoT, not customizable)
           verifies Stage 1 signature against eFuse-burned key hash
Stage 1  EL3 skeleton (boot/rk3588-skeleton, extended)
           measures+verifies BL31 and the selected kernel image,
           selects A/B slot, decrements tries-remaining
Stage 2  TF-A BL31 (unchanged upstream binary, hash-pinned)
Stage 3  NexusAI kernel (existing OTA machine takes over:
           confirm_boot_success bumps floors, imports state.bin)
```

Stage 0 uses the Rockchip secure-boot format (RSA-signed image header,
key hash burned to OTP). Vendor-specific parameters are **to be
validated against the RK3588 TRM and Rockchip secure-boot application
note on a sacrificial dev board** — eFuse burning is one-way.

### Stage 1 (skeleton) changes

- Embed the SHA-256 hash of the Stage-1 public key (self-hash pinned by
  BootROM flow) and the release signing public key hash for Stage 2/3
  verification. Keys are compile-time injected from the key ceremony
  outputs, never stored in the repo.
- Verify BL31 and kernel images (RSA-2048/ECDSA-P-256 per Rockchip
  format decision in Phase 1) before loading; on failure, fall back to
  the other slot if its image verifies, else halt into maskrom.
- Slot selection: parse the 72-byte OTA persistent blob
  (`ota.rs:240-242` layout is the contract — version, sequence, HMAC
  tag), honor tries-remaining, decrement and re-write the blob before
  jumping. This is the "ROM-side complement" the kernel header
  documents.
- Measured boot: extend PCR0 with the skeleton hash (self,
  BootROM-reported where available), PCR1 with BL31 hash, PCR2 with the
  kernel hash + slot id, into the attestation backend's initial state
  handed to the kernel via a reserved memory descriptor (format TBD in
  Phase 4; must be integrity-protected or re-measured by the kernel).

### Kernel changes (small)

- New `monotonic-efuse-rk3588` backend: real OTP driver replacing the
  stub; `init_auto` preference order unchanged.
- Call `lock_ota()` after first successful verification pass.
- Consume the Stage-1 measurement handoff into `attestation` PCRs
  instead of starting zeroed.
- Reconcile the OTA-state-at-rest story (`SECURITY.md:87` vs the XOR
  keystream): either document the keystream as obfuscation-only and keep
  HMAC as the integrity anchor, or replace with AEAD.

### Manufacturing / signing

- `tools/sign_ota_manifest.py` (new): offline Ed25519/ECDSA-P-256
  manifest+image signer matching `ota.rs:526-535` digest construction.
- `tools/rk3588_make_sdimage.py` and `package_boot_media.sh`: emit
  signed Stage-1/2/3 images per `VERIFIED_BOOT_PER_BOARD.md` TODOs.
- Key ceremony per `docs/compliance/KEY_CEREMONY.md` (airgapped HSM,
  M-of-N); device provisioning (`tools/provision_device.py`) extended to
  burn the OTP key hash and call the trusted-key provisioning path.
- CI: release workflow signs artifacts (private key via CI secret/HSM
  KMS, never in-repo).

### Phasing

| Phase | Content | Hardware needed |
|-------|---------|-----------------|
| 1 | Rockchip secure-boot format decision, signing tool, signed-image emission | No (QEMU-verifiable format logic) |
| 2 | Skeleton verification of BL31+kernel, fail-closed halts | No (testable in QEMU with a stub stage-0) |
| 3 | Slot selection + tries-remaining in skeleton, blob contract test | No (QEMU + host unit tests) |
| 4 | Measured-boot handoff, kernel PCR consumption, `lock_ota()` call | No |
| 5 | Real OTP/eFuse monotonic backend, trusted-key provisioning | **Yes — dev board** |
| 6 | BootROM secure-boot enablement (OTP key-hash burn), end-to-end on silicon | **Yes — sacrificial board** |

Phases 1-4 are fully implementable and testable in this repo today
(QEMU + host tests). Phases 5-6 require RK3588 hardware access; Phase 6
is one-way and must be rehearsed on a sacrificial board per
`VERIFIED_BOOT_PER_BOARD.md`.

### Addendum — PQC-4b hybrid header (2026-10-11)

Phase 2's signed header gained a post-quantum successor: header version 3
(4096 bytes, 8 sectors) carries an Ed25519 signature AND an ML-DSA-65
(FIPS 204) signature, both over
`SHA-256("NXKL3SIG" ‖ magic ‖ header_version ‖ algorithm ‖ key_id ‖
pq_key_id ‖ image_version ‖ image_size ‖ image_sha256)`. Naming the
envelope, algorithm and key ids inside the digest means a v3 Ed25519 half
is not a valid v2 signature and vice versa (the OTA `NXOTAMF2` format
learned this the hard way: its manifest hash omits them and its halves
re-wrap). The loader reads sector 0, derives the header length from the
version byte, and only then reads the rest; `verified-boot` accepts v2 and
v3, the new `verified-boot-pq` feature refuses v2, and a v3 header is never
accepted on one half (a build without a pinned ML-DSA anchor refuses it).
Anchors are pinned at build time (`NEXUSAI_BOOT_PUBKEY`,
`NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH`). Status: host-tested and cross-built,
lab-only until the EL3 MMU-off verify is exercised on a board. Design:
`docs/superpowers/specs/2026-10-11-boot-header-hybrid-mldsa-design.md`.

## UCF / risk register impact

- Controls: **BOOT-001** (verified/measured boot — `partial`→
  `implemented` after Phase 4/6), **UPD-001** (signed update channel —
  `partial`→`implemented` after Phase 1/3), **CR-006** (hardware-rooted
  key wrap — `partial`→`implemented` after Phase 5), **KEY-002**
  (already implemented; ceremony outputs become load-bearing).
- Risks: R-015 (loss of cryptographic root of trust) — mitigated by
  HSM-held ceremony keys + OTP hash burn; T1542 / I4 / I10 threat-model
  gaps close with Phases 2/5/6.
- New risk to register: **irreversible OTP mis-burn bricks the board**
  — mitigations: sacrificial-board rehearsal, burn only in the
  manufacturing fixture, documented unlock/development posture.

## Patient-safety impact (ISO 14971)

- Mitigates: malicious or corrupted firmware execution (update-channel
  compromise, media tampering) — a direct hazard for a clinical-adjacent
  device.
- Introduces: bricked-device hazard from mis-burned OTP or failed
  dual-slot fallback; controlled by tries-remaining semantics, maskrom
  recovery, and the Phase-6 rehearsal gate.

## Alternatives considered

- **Unsigned skeleton + kernel-side-only verification (status quo)**:
  rejected — kernel-side verification cannot protect the kernel itself;
  fails blocker #4.
- **Upstream U-Boot/TianoCore as Stage 1 with UEFI secure boot**:
  rejected — larger TCB than the skeleton, brings its own key-management
  baggage, and abandons the existing skeleton investment; the skeleton
  is small enough to audit completely.
- **dm-verity rootfs in scope of this RFC**: deferred — the kernel FS is
  already encrypted/HMAC-tagged (format v4); verity adds little until
  third-party content exists (see RFC 0001 Option A). Revisit with the
  SP2-BOOT001 Stage-3 row.

## Migration / rollout plan

- All phases behind Cargo feature `verified-boot` (skeleton: build
  profile) — default off; unsigned dev flow untouched.
- Dev boards ship with secure boot disabled (no OTP burn); only
  manufacturing fixtures burn OTP. Rollback of a Phase ≤5 change is a
  reflash; there is no rollback of Phase 6 per board.
- Customer impact: none until Phase 6; OTA blob format is unchanged (the
  72-byte contract is already what the kernel writes).

## Open questions

- Rockchip signed-image format specifics (RSA vs ECC, header layout,
  OTP hash bank) — TRM/app-note validation, Phase 1 gate.
- Does the RK3588 OTP offer enough freely-programmable monotonic bits
  for the counter backend, or does Phase 5 need a discrete SE/TPM on the
  Orange Pi 5 carrier?
- Measurement handoff format between skeleton and kernel (Phase 4) —
  fixed struct vs TLV; needs an owner.
- Who runs the key ceremony and where ceremony artifacts live
  (KEY-002 is documented but unscheduled).
