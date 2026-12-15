# SP-2 Engineering Spec: BOOT-001 Verified Boot

**UCF Control:** BOOT-001 (Verified / Measured Boot)
**Status:** Decision-ready engineering spec — implementation gated on D1–D3
**Owner:** Platform / Bootloader lead
**Reviewers:** Security architect, Hardware lead, Compliance officer
**Frameworks:** NIST SP 800-147B (BIOS Integrity); TCG PC Client Platform Firmware
Profile; UEFI Secure Boot 2.6; ARM TBSA-CLIENT 1.0; ISO 27001 A.8.32; IEC 62304 §5.4 +
§7.4; IEC 81001-5-1 §5.4.5; FDA Premarket Cybersecurity §VI.E.

---

## 1. Goal

The boot chain (firmware → bootloader → kernel → rootfs → user data) is cryptographically
verified at each stage. Stage failures halt boot or trigger A/B rollback (UPD-001).
Measurements are stored in TPM PCRs (or TBB equivalent) and a remote attestation export
allows fleet management to verify deployed devices match the released image.

This is the foundation that CR-006 (key wrap) and DP-001 (FDE) depend on: if the boot
chain isn't trustworthy, sealing keys to it adds nothing.

---

## 2. Boot Chain Decomposition

| Stage | Component | Trust source | Our scope |
|---|---|---|---|
| 0 | ROM-resident immutable boot (TBB-RoT for ARM; Boot Guard for Intel; iBoot for Apple) | Vendor trust anchor; not modifiable | NOT customizable. We provision platform with the right vendor RoT. |
| 1 | Bootloader (u-boot / shim / iBoot stage 2) | Verified by Stage 0 against vendor or our key fused into platform | We sign our bootloader image with our intermediate key (KEY-002). |
| 2 | Kernel (`edgeos_kernel`) | Verified by Stage 1 | We sign our kernel image. Stage 1 verifies before jumping. |
| 3 | Root filesystem | Verified by Stage 2 (kernel) | dm-verity (default) — Merkle tree over read-only rootfs. |
| 4 | User data partitions (PHI, configs, model weights) | Verified at mount; encrypted (DP-001) | LUKS2 with HMAC-protected metadata; key from CR-006. |

A stage failure at level N means level N+1 never executes. There is no graceful skip.

---

## 3. Hardware Option Matrix

Same per-target structure as CR-006, applied to the Stage 0/1 trust anchor.

| Target | Stage 0 RoT | Stage 1 sig format | Notes |
|---|---|---|---|
| Workstation / x86 (Linux) | UEFI Secure Boot + Boot Guard | shim-signed bootloader (PE/COFF) | shim trust anchor in UEFI db |
| Workstation / Apple Silicon | iBoot (vendor-fixed) | Apple-signed; we cannot replace iBoot | Use Apple's device attestation; NO custom boot chain |
| ARM SBC RK3588 (medical device default) | TBB-RoT (BootROM hash) | u-boot signed FIT image (RSA-4096 / ECDSA-P256) | Our intermediate key fused as part of TBB |
| ARM SBC Raspberry Pi 4/5 | EEPROM-resident first-stage | u-boot signed FIT image | RPi has weaker TBB story; MAY suffice for non-clinical |
| Embedded medical device (RK3588-class) | Same as RK3588 SBC | Same | DEFAULT path |
| Cloud (containerized) | Hypervisor + image registry trust | Container image signed via cosign keyless OIDC | "Boot chain" is image pull → admission control |

**Decision: ARM TBB on RK3588 is the primary medical-device path** (matches CR-006 D1).
UEFI x86 is the secondary path for general OS deployment. Apple Silicon and cloud are
tertiary.

---

## 4. Measurement Design

For TPM 2.0 / TBB-equivalent. Each stage measures the next stage's code+config into a
specific PCR. Our policy fixes which PCRs matter for which decision.

| PCR | Measures | Sealed-key policy uses it? (CR-006) | Attestation reports it? |
|---|---|---|---|
| 0 | Firmware (vendor SRTM) | yes | yes |
| 1 | Firmware config | no | yes (informational) |
| 2 | Option ROMs (drivers in firmware) | yes | yes |
| 3 | Option ROM config | no | yes |
| 4 | Bootloader code (our signed image) | yes | yes |
| 5 | Bootloader config (kernel-cmdline, devicetree overlay) | no in v1 | yes |
| 7 | Secure-boot policy + key db | yes (prod only) | yes |
| 8 | Kernel + initrd (extended at jump from Stage 1) | no in v1 | yes |
| 9 | Initrd alone | no | yes |
| 14 | Root partition dm-verity root hash | optional in v2 | yes |
| 23 | Debug override; in production must read 0 | no | yes (auditor verifies =0) |

Measurements use SHA-256. Each PCR value is the iterative hash:
`PCR_new = SHA256(PCR_old || event_digest)`. Event digests are SHA-256 of the canonical
component bytes (for code) or canonical config encoding (for config).

Event log written alongside (TCG Crypto Agile Log Format). Replaying the event log
reproduces the PCR values; auditors verify both.

---

## 5. Trust Anchors

The signing chain is rooted in the org's offline keys (KEY-002). Three levels:

```
    [Org Root Key]                     stored: HSM, airgapped, ceremony-only
           │                           rotation: every 5 years (or compromise)
           ▼ signs
    [Per-Release Intermediate]         stored: HSM (online or near-online)
           │                           rotation: annually
           ▼ signs
    [Per-Image Leaf]                   issued via cosign keyless OIDC (Sigstore Fulcio)
                                       lifetime: per-build (minutes); identity-bound
```

The platform's vendor RoT is independent. We fuse the **org root public key** (or its
SHA-256 hash, depending on platform) into the device's TBB so Stage 0 can verify
Stage 1 against our chain. This is a one-time provisioning step at manufacturing.

For UEFI, our org root certificate is enrolled into the UEFI db (or shim's MOK store)
during initial provisioning.

For Apple Silicon, the chain is iBoot → Apple-controlled. We do not get to sign Stage 1
on this platform; instead we ship a notarized application and rely on Apple's chain.

---

## 6. Signing Pipeline

Releases are produced by `release.yml` (SDLC-005). The signing flow:

1. **Build** kernel + bootloader + rootfs in a hermetic CI runner; produce SBOM (CycloneDX).
2. **Sign leaf** with cosign keyless OIDC (Sigstore). Identity = workflow's OIDC issuer
   (`token.actions.githubusercontent.com` + repo + ref). Sigstore Fulcio issues a
   short-lived cert; signature published to Rekor transparency log.
3. **Sign bootloader image** for the target's Stage 0 verifier:
   - ARM TBB / RK3588: sign the FIT image with the **intermediate** key (held in CI's
     online HSM); chain anchored to the org root via the intermediate cert.
   - UEFI: sign the PE/COFF bootloader; produce a `.sig` file consumable by shim.
   - Apple: notarization via Apple's notary service.
4. **Generate SLSA Level 3 provenance** (`provenance.json` per Slsa-spec v1.0).
5. **Generate manifest** (UPD-001 spec) referencing signed artifacts + SBOM + provenance.
6. **Publish** to OCI registry with cosign attestation attached.

Verification artifacts shipped alongside binary in the release:
- `<artifact>.sig` — cosign signature
- `<artifact>.cert` — Fulcio cert chain
- `<artifact>.bundle` — Rekor transparency proof
- `<artifact>.spdx.json` / `.cdx.json` — SBOM
- `provenance.json` — SLSA provenance

---

## 7. Attestation API

The kernel exposes a measured-boot attestation endpoint via the planned compliance API
(EVD-001). On request, the device:

1. Reads current PCR values from the TPM (or TBB measurement table).
2. Reads the boot event log.
3. Generates a TPM Quote: PCR digest signed by an attestation key (AK), bound by the
   trust chain rooted in the EK (Endorsement Key) cert provisioned at manufacturing.
4. Returns a JSON envelope:

```json
{
  "device_id": "...",
  "ak_pubkey": "...",
  "ak_cert_chain": ["..."],
  "pcr_values": {"0": "<hex>", "2": "<hex>", "4": "<hex>", "7": "<hex>", ...},
  "event_log": "<base64>",
  "quote": {"data": "<base64>", "signature": "<base64>", "nonce": "<caller-supplied>"},
  "expected_release": {"version": "0.3.0", "manifest_url": "..."}
}
```

5. The auditor / customer re-computes expected PCR values from the released image and
   the published event-log template, verifies the quote signature against `ak_pubkey`,
   and confirms the AK cert chains to a manufacturer-asserted EK CA. Match → device is
   running the released image. No match → tamper or out-of-date device.

A fleet management UI (EVD-001 dashboard) automates this for hundreds of devices; the
JSON envelope is the per-device input.

---

## 8. Recovery / Rollback

A/B partition layout (matches UPD-001 spec). The bootloader holds two slots; each has
a complete kernel + rootfs.

- **Slot active = A.** Update writes to B. Bootloader marks B "trial" and reboots.
- First boot of B: kernel runs post-flash health checks. Pass → mark B "active",
  fall back to A on next failure. Fail → bootloader reverts to A on next reboot.
- If both A and B fail Stage 1/2 verification, bootloader enters **recovery mode**:
  - Limited UI on display ("Device failed verification. Insert recovery USB.")
  - USB recovery image must itself be signed by the org root.

Anti-rollback counter: TPM NV monotonic counter; manifests carry a minimum-counter
field; bootloader refuses to load a kernel whose counter < current. This prevents
attackers from re-flashing an old vulnerable signed image.

---

## 9. Failure Modes

| Mode | Detection | Response |
|---|---|---|
| Stage 1 sig fail (corrupted bootloader) | TBB / UEFI verification | Stage 0 refuses; device hangs at platform splash; visible to user |
| Stage 2 sig fail (corrupted kernel) | Bootloader verification | A/B rollback; if both fail → recovery mode |
| dm-verity hash mismatch | Kernel rootfs mount | Mount read-only emergency partition; emit telemetry; force recovery |
| LUKS2 unlock fails | DP-001 unlock flow | Refuse to mount user data; require recovery key (M-of-N) |
| TPM PCR drift after legitimate update | Sealed-key unseal failure | KEY-002 rotation procedure re-binds policy; not a security failure |
| Anti-rollback counter violation | Bootloader manifest check | Refuse to install; alert fleet manager |
| Recovery USB sig fail | Bootloader recovery loader | Refuse; device displays "contact support" |

---

## 10. Test Plan

Tests live under `tests/boot/` and a hardware-in-loop rig. Hardware tests run weekly;
unit tests on every PR.

| ID | Test | Pass criterion |
|---|---|---|
| BT-T01 | Sign + boot known-good image | Device starts; PCRs match expected |
| BT-T02 | Tamper with bootloader binary (flip 1 bit) | Stage 0 refuses; device hangs at splash; observable via debug UART |
| BT-T03 | Tamper with kernel binary | Bootloader refuses; A/B rollback fires |
| BT-T04 | Inspect PCR values post-boot | Match values computed from released artifacts + event log template |
| BT-T05 | Request remote attestation | Returns valid TPM Quote; signature verifies; PCR set matches |
| BT-T06 | Anti-rollback: install older signed kernel | Bootloader refuses with `RollbackBlocked` |
| BT-T07 | dm-verity: corrupt 1 sector of rootfs after boot | Read fails; telemetry emits; device enters recovery |
| BT-T08 | Recovery USB: boot with broken slots A and B | Recovery UI appears; USB image (signed) loads; USB image (unsigned) refused |
| BT-T09 | Apple Silicon: notarized app starts | Apple's chain validates; our app receives valid attestation token |
| BT-T10 | UEFI: shim → grub → kernel chain | Each stage's measurement appears in event log |

---

## 11. Implementation Effort

20–25 person-days, depending heavily on target hardware and prior bootloader experience.

Breakdown for the default ARM TBB / RK3588 path:
- u-boot patches for FIT image verification + TBB integration: 5–7 days
- TPM 2.0 measurement injection (or RK3588 secure-storage equivalent): 3–4 days
- Kernel-side dm-verity wiring: 2–3 days
- A/B partition handling in bootloader: 3–4 days
- Anti-rollback counter integration: 1–2 days
- Attestation API (kernel side): 3–4 days
- Hardware-in-loop test rig + CI integration: 3–5 days

Per additional target (UEFI, Apple Silicon, cloud), add 8–12 person-days.

---

## 12. Decision Points (BLOCK implementation)

**D1 — Target hardware?**
Drives the entire bootloader stack and signature toolchain.
Default: **ARM TBB on RK3588** (medical-device path).
Decision owner: Product + Hardware lead.

**D2 — Rootfs integrity: dm-verity vs IMA-EVM?**
- (a) dm-verity: read-only Merkle tree at block layer; mature; great for fixed rootfs.
- (b) IMA-EVM: per-file HMAC + signature; flexible (allows mutable rootfs); more complex.
Recommendation: **dm-verity** for v1. Rootfs is read-only; mutable state goes into the
LUKS2-encrypted user data partition (DP-001).
Decision owner: Platform lead.

**D3 — Development build handling?**
Dev builds need to boot on engineer workstations without provisioning. Options:
- (a) Use dev keys (separate org root) and require secure-boot disabled on dev devices.
- (b) Use the same chain but with PCR 23 (debug override) extended; production seals
  refuse to unseal when PCR 23 ≠ 0.
Recommendation: **(b)**. Cleaner, no separate key management; dev images cannot accept
production sealed data.
Decision owner: DevEx + Security architect.

---

## 13. Acceptance Criteria

BOOT-001 evidence_artifacts (per `UCF_CONTROLS.yaml`) MUST exist:

- [ ] Signed bootloader image in CI release pipeline (`release.yml` produces it)
- [ ] Signed kernel image with detached cosign signature
- [ ] Hardware-in-loop test rig running BT-T01..BT-T10 weekly
- [ ] Attestation endpoint (kernel side) returns valid TPM Quote on real hardware
- [ ] Event log replay tool published; reproduces PCR values from released image
- [ ] Anti-rollback counter wired in u-boot and tested via BT-T06
- [ ] Recovery mode UI implemented and tested via BT-T08
- [ ] `docs/compliance/specs/SP2-BOOT001-verified-boot.md` (this file) signed off
- [ ] First customer device produced with provisioned RoT (manufacturing process documented)

When all checked, BOOT-001 status moves from `planned` to `implemented` in
`UCF_CONTROLS.yaml`.

---

## 14. References

- TCG PC Client Platform Firmware Profile Specification, Family "2.0", Level 00 Rev 1.05
- UEFI Secure Boot 2.6
- ARM Trusted Base System Architecture (TBSA-CLIENT) 1.0
- NIST SP 800-147B — BIOS Protection Guidelines for Servers
- NIST SP 800-155 — BIOS Integrity Measurement Guidelines
- Sigstore Project — cosign / Fulcio / Rekor specifications (current)
- SLSA Specification v1.0 — Build Levels 1–4
- IEC 81001-5-1 §5.4.5 — Boot integrity of HEALTH SOFTWARE
- FDA Premarket Cybersecurity Guidance §VI.E — Authenticity (boot integrity)
