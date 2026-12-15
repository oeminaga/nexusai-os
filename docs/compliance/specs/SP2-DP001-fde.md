# SP-2 Engineering Spec: DP-001 Full-Disk Encryption

**UCF Control:** DP-001 (Data-at-rest encryption / Full-Disk Encryption)
**Status:** Decision-ready engineering spec — implementation gated on D1–D3
**Owner:** Storage / Kernel lead
**Reviewers:** Cryptography lead, Security architect, Compliance officer
**Frameworks:** NIST SP 800-111 (Storage Encryption); FIPS 140-3 §6.4; ISO 27001 A.8.24;
HIPAA Security Rule 45 CFR §164.312(a)(2)(iv); IEC 81001-5-1 §5.5.6; FDA Premarket
Cybersecurity §VI.D.

---

## 1. Goal

All persistent storage holding PHI, configuration, audit logs, model weights, or any
non-public state is encrypted at the block layer. Volume keys are sealed by hardware
(CR-006). Boot-time unlock requires the platform integrity check to pass (BOOT-001).

This is the data-at-rest leg of the defense-in-depth triangle: even with physical
access to the device's storage media, an attacker reads ciphertext only.

---

## 2. Layer Choice

| Approach | Pros | Cons | Verdict |
|---|---|---|---|
| **dm-crypt + LUKS2** (Linux block layer) | Mature; AES-NI / ARMv8 CE acceleration; standard tooling (cryptsetup); well-audited | Requires Linux block device abstraction in the kernel | **DEFAULT** |
| fscrypt (file-level, ext4/f2fs) | Per-user / per-directory keys; live re-keying | Multi-tenant model — not our deployment | Skip |
| Hardware Self-Encrypting Drive (TCG Opal) | Wire-speed throughput; key still must come from somewhere | Requires SED hardware; key-wrapping problem unchanged | Optional add-on (defense-in-depth) |
| eCryptfs / overlay encryption | Userspace; flexible | Slower; more complex threat model | Skip |

**Decision: dm-crypt with LUKS2 metadata for v1.** SED layer added for sites that have
the hardware (treated as defense-in-depth — even if dm-crypt key leaks, SED key is
held by the drive).

---

## 3. Key Hierarchy

Three levels, matching industry practice and FIPS 140-3 conventions.

```
[MEK — Master Encryption Key]              random; 256-bit; sealed by HW (CR-006)
       │
       ▼ wraps
[VK — Volume Key]                          per-partition; 512-bit (AES-256-XTS uses 2 keys)
       │
       ▼ encrypts
[on-disk sectors]                          AES-256-XTS, 4096-byte block tweak
```

- **MEK** lives only in HW-sealed form. Never on plaintext disk; never in software vault.
- **VK** lives in the LUKS2 partition header, wrapped under MEK with AES-256-GCM. The
  LUKS2 header has multiple "key slots" — one slot per authorized MEK; supports rotation.
- **DEK** is not used in this design (no fscrypt). Each file's encryption is implicit in
  the partition's VK.

---

## 4. Unlock Flow

```
+---------------------+
| Boot completes      |    BOOT-001 verifies firmware → bootloader → kernel chain.
| (BOOT-001 verified) |    Kernel only runs if signature chain succeeds.
+---------+-----------+
          |
          v
+---------------------+
| Read sealed MEK     |    Sealed blob lives at /boot/keystore/mek.bin (plaintext disk).
| from /boot          |    Sealed format is opaque (CR-006 §5).
+---------+-----------+
          |
          v
+---------------------+
| Unseal MEK via      |    KeyStore::unseal() with PCR policy {0,2,4,7} (prod) or {0,2,4} (dev).
| TPM/TBB (CR-006)    |    Failure here aborts boot — fail-closed in HIPAA mode.
+---------+-----------+
          |
          v
+---------------------+
| Read LUKS2 header   |    Each partition's header lists key slots; each slot wraps VK
| from each partition |    under a different MEK. Pick the slot whose MEK matches.
+---------+-----------+
          |
          v
+---------------------+
| Unwrap VK with MEK  |    AES-256-GCM decrypt; integrity-checked.
+---------+-----------+
          |
          v
+---------------------+
| Activate dm-crypt   |    Kernel sets up /dev/mapper/<name> backed by encrypted block dev.
| device-mapper       |    All subsequent I/O is transparent to filesystem layer.
+---------+-----------+
          |
          v
+---------------------+
| Mount filesystem    |    ext4 / f2fs mounts on /dev/mapper/<name>; normal POSIX I/O.
+---------------------+
```

The boot UI shows progress only ("Verifying ... Decrypting ... Mounting ..."); never
shows key material or partition structure to a user observing the screen.

---

## 5. What's Encrypted (and What Isn't)

| Path / partition | Encrypted? | Why |
|---|---|---|
| `/` (rootfs) | YES (and dm-verity protected) | Contains binaries that aren't strictly secret but mustn't leak version/config to attackers with physical access |
| `/var/audit` | YES | Audit logs may contain user_id mappings |
| `/var/medimg` | YES | DICOM cache including PHI |
| `/etc/secrets` | YES | Configuration secrets |
| `/home`-equivalent (user state) | YES | All user-generated state |
| swap | YES (random per-boot key — never reuse) | RAM pages with PHI may swap |
| `/boot` (kernel image, sealed MEK blob) | NO — integrity-protected by BOOT-001 instead | Stage 1 measures and verifies; encryption would create a chicken-and-egg unlock problem |
| EFI variables / TBB-bound config | NO — integrity-protected by platform | Same |

Rule of thumb: anything readable by software AFTER unlock-time should be encrypted;
anything required to compute the unlock should be integrity-protected (signed + measured).

---

## 6. Performance

Target hardware: RK3588 (8 × Cortex-A76/A55, ARMv8.2 with Crypto Extensions).

| Cipher | Target throughput (sequential) | Justification |
|---|---|---|
| AES-256-XTS w/ ARMv8 CE | ≥ 1 GB/s | Vendor benchmarks; sufficient for medical imaging I/O |
| Adiantum (no CE fallback) | ~250 MB/s | Acceptable for low-end ARM if CE absent |
| ChaCha20-Poly1305 | ~400 MB/s | Fallback if AES side-channel concerns |

Block size: 4096 bytes (matches typical filesystem block; aligns with XTS sector tweak).
Throughput verified by benchmark suite during integration; acceptance gate is "no
measurable degradation in DICOM read/write workflows" against unencrypted baseline.

---

## 7. Recovery Key Strategy

The MEK is a single point of failure. Three independent recovery paths:

1. **Recovery USB key.** A second sealed copy of MEK on an offline USB token, sealed
   under a different policy (e.g., bound to a recovery PCR profile + customer PIN).
   Stored in customer's safe. Can rebuild a device whose TPM seal is corrupted.
2. **Org-side escrow.** Shamir secret-sharing M-of-N (default M=2, N=3) of the MEK,
   shares held by trusted custodians (KEY-002). Used only for catastrophic recovery
   (customer requests it via authenticated channel; CO + custodians reconstruct MEK in
   airgapped HSM).
3. **Customer-side escrow.** Customer's own choice — could be their KMS, their own
   M-of-N, or their compliance vault. We provide the MEK to the customer at provisioning
   time inside an HW-sealed container the customer must unseal at their own facility.

All three paths are documented in customer onboarding. Customers may choose any subset
(some customers refuse our org-side escrow; some refuse USB recovery for theft reasons).

---

## 8. Cold-Boot Resistance

Threat: attacker chills DRAM, transplants chips, reads MEK / VK from RAM.

Mitigations:

- **Wipe MEK from kernel RAM after unwrap.** MEK is needed only to unwrap the VK at
  mount; after that, the dm-crypt machinery uses VK directly. We zeroize MEK pages
  after unwrap completes (using `zeroize` crate on Rust side).
- **Suspend/resume.** On suspend, kernel zeroizes VK from dm-crypt state and tears down
  the mapping. On resume, full unlock flow runs again. Trade-off: resume latency
  increases by ~1 second; security posture matches power-off.
- **Key residency in secure RAM (where available).** ARMv8 secure-monitor mode has its
  own RAM region; on RK3588 we MAY relocate VK there. Requires TBB integration; deferred
  to v2.
- **Memory-encryption (CXL.mem / TDX-style).** Not available on RK3588 v1 silicon; track
  for v2 if hardware ships.

Document the residual risk: while normal-mode kernel is running, VK is in DRAM. Cold-
boot defense is therefore "force the attacker to be present and active during operation"
— consistent with HIPAA threat model.

---

## 9. Test Plan

Tests under `tests/fde/`. Hardware-in-loop tests run weekly.

| ID | Test | Pass criterion |
|---|---|---|
| FDE-T01 | Encrypt + reboot + decrypt round-trip | All filesystem content recovered exactly |
| FDE-T02 | Power off, mount disk on attacker workstation (Linux dd → cryptsetup luksOpen with random key) | Unreadable; no plaintext sector matches known plaintext markers |
| FDE-T03 | Tamper with LUKS2 partition header (flip 1 bit in keyslot area) | luksOpen fails; recovery key flow fires |
| FDE-T04 | Recovery key works when MEK seal corrupt | Customer can mount using recovery USB or escrow shares |
| FDE-T05 | Suspend/resume cycle | VK is zeroed during suspend (verify by `/proc/<pid>/maps` scan after suspend); resume re-unlocks |
| FDE-T06 | dm-crypt throughput benchmark | ≥ 1 GB/s sequential read on RK3588; ≥ 500 MB/s sequential write |
| FDE-T07 | Concurrent I/O under load (16 threads × 4 GB random R/W) | No data corruption; no kernel panic |
| FDE-T08 | Anti-rollback of LUKS2 header | Old header backup cannot replace current (anti-rollback counter) |
| FDE-T09 | Cipher fallback path | If AES CE unavailable, fall back to Adiantum; no security failure |
| FDE-T10 | Audit log entry on each unlock attempt (success / failure) | AUDIT_LOG contains entries with user_id and result |

---

## 10. Implementation Effort

12–15 person-days **after CR-006 + BOOT-001 land**. Cannot start before CR-006 because
the unlock flow assumes a working `KeyStore` trait. Cannot start before BOOT-001
because PCR policy is meaningless without measured boot.

Breakdown:
- LUKS2 integration in our kernel + initrd: 4–5 days
- Sealed-MEK workflow (call into KeyStore): 2 days
- Recovery USB unsealer: 2 days
- Suspend/resume zeroize wiring: 2 days
- Test suite FDE-T01..FDE-T10: 2–3 days
- Performance tuning + benchmark: 1–2 days

---

## 11. Decision Points (BLOCK implementation)

**D1 — dm-crypt LUKS2 vs custom?**
LUKS2 brings tooling compatibility (cryptsetup), well-audited header format, multi-key-
slot support out of the box.
Recommendation: **LUKS2**. Rolling our own header format is unjustified risk.
Decision owner: Storage lead.

**D2 — Cipher selection?**
- AES-256-XTS + ARMv8 CE — mature, fast, FIPS 140-3 approved
- Adiantum — better on low-end ARM without CE; not FIPS-approved
- ChaCha20-Poly1305 — useful as cipher-mode for some niche threat models; not the
  industry default for FDE
Recommendation: **AES-256-XTS** with Adiantum auto-fallback when CE is detected absent.
Decision owner: Cryptography lead.

**D3 — Where to store partition header backup?**
LUKS2 supports a backup of the partition header (so a partial-corruption attack on the
keyslot area doesn't permanently lock the device).
Options:
- (a) Second LUKS2 header replica at end of partition (built-in)
- (b) External: backup on the recovery USB + on the org's secure backup service
- (c) Both
Recommendation: **(c)**. Belt-and-suspenders is cheap. Both backups must be sealed
(signed at rest) so an attacker can't replace them with a header that has weakened
parameters.
Decision owner: Storage lead + Security architect.

---

## 12. Acceptance Criteria

DP-001 evidence_artifacts (per `UCF_CONTROLS.yaml`) MUST exist:

- [ ] LUKS2 partitions provisioned during manufacturing process
- [ ] Sealed MEK in `/boot/keystore/mek.bin` per CR-006 wire format
- [ ] Tests FDE-T01..FDE-T10 passing on hardware-in-loop CI
- [ ] Performance benchmark report: ≥ 1 GB/s seq read on RK3588
- [ ] Recovery USB image format documented + signed by intermediate key
- [ ] Customer onboarding docs cover the three recovery paths
- [ ] Audit log entries on unlock attempts (pass/fail)
- [ ] Cold-boot threat model documented in `THREAT_MODEL.md`
- [ ] `docs/compliance/specs/SP2-DP001-fde.md` (this file) signed off

When all checked, DP-001 moves to `implemented` in `UCF_CONTROLS.yaml`.

---

## 13. References

- NIST SP 800-111 — Storage Encryption Technologies
- NIST SP 800-38E — XTS-AES
- LUKS2 On-Disk Format Specification (current)
- TCG Storage Architecture Core Specification (Opal SSC)
- Halderman et al., "Lest We Remember" (cold-boot attacks)
- HIPAA Security Rule 45 CFR §164.312(a)(2)(iv) — Encryption and Decryption
- IEC 81001-5-1 §5.5.6 — Secure storage of confidential data
- FDA Premarket Cybersecurity Guidance §VI.D — Cryptographic Module Use
