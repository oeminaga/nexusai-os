# Verified-boot enablement per board

**Frameworks:** SOC2 CC6.6 + CC7.1, ISO 27001 A.5.30 + A.8.32,
HIPAA §164.312(c)(1), IEC 81001-5-1 §5.4.4 + §5.4.5,
FDA premarket §VI.B + §VI.C, NIST SP 800-193, ARM PSA Trusted Boot.

**UCF control:** BOOT-001 (Verified / measured boot with attestation).

The kernel-side measurement + attestation pipeline ([`src/kernel/attestation.rs`](../../src/kernel/attestation.rs)) ships with each release but signs quotes with a software key (`SoftwareBackend`); no hardware-rooted backend exists (security-crypto-trust-09). **Verified boot itself happens
BEFORE the kernel runs** — every supported board needs a board-specific
bootloader configuration that refuses to load a tampered kernel image.
This document is the operator playbook for each board.

The default `attestation::SoftwareBackend` does not satisfy the
underlying framework requirement on its own; production deployments
must replace it with a hardware-rooted backend at boot via
`attestation::register_backend()`.

---

## Common requirements

For every board:

1. **Sign the kernel image.** Output of `make kernel-bin` (typically
   `.state/board-images/<board>/kernel.bin` or `kernel8.img`) must be
   signed with the operator's signing key.
2. **Embed the verifier public key in the bootloader.** The bootloader
   build is board-specific (U-Boot, RPi firmware, etc.).
3. **Refuse-on-mismatch.** Configure the bootloader so signature
   verification failure halts boot and surfaces a recoverable error
   path (rescue partition, signed-recovery image, or operator-only
   fallback).
4. **Log measurement to PCR0.** Once the kernel runs, call
   `attestation::extend(0, &boot_measurement)` from the early boot path
   so the attestation quote includes a record of which kernel image was
   loaded.
5. **Provision the kernel-side attestation backend.** Replace
   `register_default_software_backend()` with the hardware backend
   appropriate for the board.

---

## Orange Pi 5B (RK3588S) — the only board in the lab

**Chain:** RK3588 mask ROM → DDR-init blob (rkbin) → NexusAI EL3 skeleton
(`boot/rk3588-skeleton`) → optional TF-A BL31 → kernel at `0x00480000`.
There is no U-Boot and no FIT image on this path.

**Verification:** the skeleton checks a signed header and its signature(s)
(`tools/sign_boot_image.py` → `boot/rk3588-skeleton/src/verify.rs`): a
512-byte v2 header (Ed25519) in migration mode or a 4096-byte v3 header
(hybrid Ed25519 + ML-DSA-65, both halves required, domain-separated digest
so v2/v3 signatures cannot be re-wrapped). Since 2026-12-03,
`SKELETON_VERIFIED_BOOT=pq` is the default on `image-orangepi-5b*` targets:
only v3 is accepted and no feature flag needs enabling. `=1` is an explicit
N-1 migration mode accepting v2 and v3; `=0` explicitly disables
verification. The recipe signs the kernel (and BL31) with
`tools/sign_boot_image.py` and packs with `--signed`, so the card actually
boots — a verified-boot skeleton refuses the legacy unsigned header the
plain recipe writes. Inputs:

```bash
python3 tools/sign_ota_manifest.py keygen --out keys/boot.pem                     # Ed25519
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out keys/boot_mldsa65.pem
make image-orangepi-5b \
     NEXUSAI_BOOT_SIGN_KEY_PEM=keys/boot.pem NEXUSAI_BOOT_MLDSA65_KEY_PEM=keys/boot_mldsa65.pem \
     BOOT_IMAGE_VERSION=1
```

`NEXUSAI_BOOT_PUBKEY` (pinned Ed25519 anchor) is derived from the signing
PEM and `NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH` defaults to the `.pub` keygen
writes next to the ML-DSA PEM; both can be overridden. A missing input fails
the build in `check-skeleton-vb-inputs` before anything is compiled. Dev
keys only — production keys come from the key ceremony. The mask ROM does
not verify the skeleton — no OTP key hash is programmed (ROT workstream).

**Status:** mechanism implemented (v2 and v3) and covered by host tests,
three skeleton variants cross-build (plain 41.6 KB, verified-boot 157.9 KB,
verified-boot-pq 175.0 KB flat); hybrid v3 is the image-recipe default.
A first board run (2026-12-05) failed every verified boot with an image
hash mismatch: the assembly SHA-256 backend gave an all-zero digest at EL3.
The skeleton uses software SHA-256 since then (commit 81e053d3). No board
evidence record is filed under `docs/evidence/board/`, so the feature stays
lab-only: a recorded `verified-boot-pq` board boot must show no alignment
abort or stack overrun in the EL3 ML-DSA-65 verify and report its timing.

---

> The sections below describe boards that are **not in the lab** and have
> never booted this OS. They are unverified vendor-generic notes, kept only
> as a starting point.

## Raspberry Pi (RPi 4 / RPi 5)

**Bootloader:** RPi VideoCore firmware (`bootcode.bin`, `start*.elf`).

**Verified-boot path:**

- RPi 4: Use the **secure-boot eFuse** (one-shot, irreversible) and a
  signed `boot.img` produced via the official
  [`rpi-eeprom-config`](https://www.raspberrypi.com/documentation/computers/raspberry-pi.html#secure-boot-and-booting-from-an-encrypted-image)
  flow. Once fused, the firmware refuses any unsigned boot.img.
- RPi 5: Same flow, with the addition that the EEPROM itself is
  signed and verified by the SoC's mask-ROM (RP1 chip).

**Operator steps:**

1. Generate the RPi signing key:
   ```
   openssl genrsa -out rpi_boot_signing.pem 2048
   openssl rsa -pubout -in rpi_boot_signing.pem -out rpi_boot_signing.pub.pem
   ```
2. Build a signed boot image bundle from your kernel:
   ```
   rpi-eeprom-config --image firmware.img --config rpi_eeprom.conf
   rpi-sign-bootimg.sh --key rpi_boot_signing.pem \
                       --in  kernel8.img \
                       --out kernel8.signed.img
   ```
3. Burn the eFuse (irreversible, do this once per device fleet):
   ```
   rpi-eeprom-config --secure-boot --apply
   ```
4. Update `package_boot_media.sh`'s RPi branch (this repo) to copy the
   `kernel8.signed.img` instead of `kernel8.img` when secure-boot is
   enabled. Tracked as a follow-up TODO in
   [`package_boot_media.sh`](../../scripts/package_boot_media.sh).

**Attestation backend:** No attestation backend is identified for the Raspberry Pi 5; there is no `rp1_attest` driver in this repository or in mainline Linux. RPi 4
has no hardware TPM — operators on RPi 4 must accept the software
stand-in or add an external TPM via the SPI header.

**Status:** Procedure documented; signed-image substitution in
`package_boot_media.sh` is **TODO** (effort not estimated — board not in the lab).

---

## Orange Pi AI Station / 5 Ultra / 5 Plus (full RK3588) — not in the lab

**Bootloader (design note, never built):** TF-A + U-Boot FIT is one option; the in-tree RK3588 path is the skeleton in the Orange Pi 5B section, which these boards cannot reach yet (board-support-01).

**Verified-boot path:**

- TF-A's BL2 stage verifies BL31/BL32/BL33 signatures.
- U-Boot's FIT image (`boot.itb`) supports per-component signatures
  using the standard `fit-image-sign` flow.

**Operator steps:**

1. Generate the FIT signing key (RSA-2048 minimum):
   ```
   openssl genrsa -out fit_signing.key 2048
   openssl req -batch -new -x509 -key fit_signing.key -out fit_signing.crt
   ```
2. Embed the public key in U-Boot's control DTB at U-Boot build time:
   ```
   mkimage -G fit_signing.key -k . -K u-boot-control.dtb -r boot.itb
   ```
3. Lock the U-Boot environment so the embedded pubkey cannot be
   overwritten (RK3588: blow `secure_boot_eFuse`; RK3588S: same).
4. Replace the kernel-load step in `package_boot_media.sh`'s
   `write_uboot_payload` to emit a signed FIT image instead of raw
   `kernel.bin`. Tracked as **TODO**.

**Attestation backend:** The RK3588 has an on-chip Secure Element (RK
SE) accessible via OPTEE-OS in the secure world. Implement
`attestation::Backend` against the RK SE quote API.

**Status:** TF-A/U-Boot flow is well-documented upstream. The signed
FIT image emission in `package_boot_media.sh` is **TODO** (effort not estimated — board not in the lab).

---

## Arduino Ventuno Q — not in the lab (SoC unconfirmed)

The in-tree profile reuses the Raspberry Pi BCM2711 display and camera paths (`src/drivers/display_rpi.rs`, `src/drivers/camera.rs`), while this section previously assumed a Renesas R-Car boot chain; neither assumption has been checked against hardware.

**Bootloader:** Renesas IPL (mask-ROM verified) + U-Boot.

**Verified-boot path:**

- Renesas IPL verifies the BL2 signature against keys fused at
  manufacture.
- U-Boot built with `CONFIG_FIT_SIGNATURE=y` performs the same FIT
  signing as the RK3588 path.

**Operator steps:** Identical to the RK3588 instructions above —
signed FIT image, key embedded in U-Boot's control DTB.

**Attestation backend:** Renesas R-Car exposes a PSA-compliant TF-M
build. Implement `attestation::Backend` against the PSA Initial
Attestation Service.

**Status:** **TODO** (effort not estimated — board not in the lab).

---

## TI AM62x (Sitara)

**Bootloader:** TI ROM + tiboot3 + U-Boot.

**Verified-boot path:**

- TI ROM verifies tiboot3 against the SoC's master public key (set at
  fuse burn).
- tiboot3 then verifies U-Boot against the operator's customer key.
- U-Boot's FIT signature flow handles the kernel + DTB.

**Operator steps:**

1. Use TI's `imx_image_signer` (or the AM62x equivalent) to sign
   tiboot3.
2. Same FIT-signing flow as RK3588 / R-Car for the kernel itself.

**Attestation backend:** AM62x has TF-M support; implement
`attestation::Backend` against the PSA Initial Attestation Service.

**Status:** **TODO** (effort not estimated — board not in the lab).

---

## Cross-board summary

| Board | TPM-equiv | Bootloader | FIT signing? | Status |
|---|---|---|---|---|
| Orange Pi 5B | none (no OTP key hash — RFC 0002 Phase 5) | NexusAI skeleton (+ TF-A BL31) | hybrid v3 implemented and default in image recipes | host-tested; no board evidence record |
| Raspberry Pi 4 | external SPI TPM (optional) | RPi VC firmware | no (boot.img signing) | docs only |
| Raspberry Pi 5 | RP1 chip | RPi VC firmware | no (boot.img signing) | docs only |
| Orange Pi AI Station | RK SE (OPTEE) | TF-A + U-Boot | yes | docs only |
| Orange Pi 5 Ultra | RK SE (OPTEE) | TF-A + U-Boot | yes | docs only |
| Arduino Ventuno Q | TF-M | Renesas IPL + U-Boot | yes | docs only |
| TI AM62x | TF-M | TI ROM + tiboot3 + U-Boot | yes | docs only |

**Code changes pending on the other boards:** `package_boot_media.sh` needs
per-board signed-image emission. The Orange Pi 5B skeleton recipes sign the
kernel and BL31 by default when the required key inputs are present; the other
boards still emit unsigned kernel images.

The effort is not estimated — no board other than the 5B is in the lab (signing-tool integration, FIT/boot.img emission and a hardware test each), and it is gated on operator selection of which boards to deploy on.
