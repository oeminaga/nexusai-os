# KEY_CEREMONY — Org Root Key Generation, Protection, Rotation, Recovery

**UCF Control:** KEY-002 (Key Ceremony / Root-Key Lifecycle)
**Status:** Procedural document (not a future spec). Active.
**Owner:** Crypto Officer (CO) — currently <unassigned> (see §10 first-ceremony status)
**Reviewers:** CISO; Compliance Officer; Hardware Lead
**Frameworks:** NIST SP 800-57 Part 2 Rev 1 (Key Management — Best Practices); FIPS
140-3 §6 (Key Management); ISO 27001 A.5.30 + A.8.24; IEC 81001-5-1 §5.5.6; FDA
Premarket Cybersecurity §VI.D; ISO 13485 §4.2.5 (Document control / DHF retention);
21 CFR §820.181 (Device Master Record).

---

## 1. Purpose

This document defines, and records the execution of, the ceremony for generating,
protecting, rotating, and recovering the organization's root cryptographic keys. The
"root keys" are:

- **Org Root Signing Key** (RSA-4096 or ECDSA-P384) — anchors all release signatures
- **Org Root HMAC Key** — anchors the audit-log chain integrity (audit::AUDIT_HMAC_KEY)
- **Per-Tenant BAA Master Key** — wrapped per tenant, used to derive tenant-scoped
  encryption keys (only generated for customers with executed BAA)

The ceremony is the security event of highest consequence in the org's lifecycle:
the root key bootstraps every other trust relationship (releases, attestation, audit
integrity, customer encryption). A compromised root means the entire system must be
re-bootstrapped (new keys, new releases, new fleet provisioning).

---

## 2. Roles (M-of-N Split Knowledge)

| Role | Count | Responsibilities | Independence requirement |
|---|---|---|---|
| **Crypto Officer (CO)** | 1 | Runs the ceremony; writes the key-generation script; verifies HSM/airgapped workstation integrity; communicates outcomes | Reports to CISO; cannot also be a Custodian |
| **Custodians** | ≥ 3 | Each holds one share of the wrap-around secret (Shamir 2-of-3 default; 3-of-5 for higher-assurance customers) | Geographically separated; not in same reporting chain; never in same physical location with their share present |
| **Witness** | 1 | Independent observer (external auditor, board member, or independent senior eng); verifies ceremony followed this procedure; signs the attestation | Not employed in the same reporting chain as CO |
| **Recorder** | 1 | Writes the ceremony log; takes (sanitized) photographs; retains the log per §8 | Reports separately to Compliance |

**Threshold for share reconstruction.** Default M-of-N = 2-of-3 (Shamir Secret Sharing
over GF(2^256), per Shamir 1979). M-of-N may be raised to 3-of-5 or 4-of-7 for higher-
assurance deployments; document the chosen threshold in the ceremony log.

**Conflict of interest.** No single individual may hold more than one role in a single
ceremony. CO + CISO is permitted only if the CISO is not also a Custodian.

---

## 3. Pre-Ceremony Checklist

Complete and sign off ≥ 48 h before ceremony.

**Hardware**
- [ ] Airgapped HSM (e.g., YubiHSM 2 with FIPS 140-3 cert) OR airgapped TPM 2.0-equipped
      workstation (Stage 0 verified; PCRs measured)
- [ ] Dedicated USB hardware tokens (e.g., FIDO2 with secure element) for each Custodian
- [ ] Sealed evidence bags for share transport
- [ ] Tamper-evident envelopes for ceremony log

**Software**
- [ ] Key-generation script reviewed by ≥ 2 engineers; checked into a separate, audited
      repository; SHA-256 hash known and pre-published in the ceremony plan
- [ ] Toolchain hashes pre-published (compiler, HSM driver versions); will be verified
      again at ceremony time against published values
- [ ] Recovery procedure tested in dry-run (using throwaway keys) within last 30 days

**Physical**
- [ ] Secure room reserved (locked; CCTV-monitored entry/exit; no recording during share
      generation phase — camera is OFF for the share-generation steps; entry/exit is
      logged)
- [ ] Witness physically present (or, if remote-witnessed under exceptional circumstance,
      via two independent video links + signed attestation; record reason in log)
- [ ] All personal electronic devices (phones, laptops not used in ceremony) checked at
      door

**Process**
- [ ] All parties scheduled with ≥ 48 h notice
- [ ] Threat model review completed since last ceremony (or since inception for first)
- [ ] Customer notification policy confirmed (no notification needed for routine root
      generation; see §7 for revocation)
- [ ] Recorder template prepared
- [ ] Witness has signed an NDA covering the ceremony content

---

## 4. Ceremony Steps

```
   Step 1   Bring-up + integrity verify airgapped workstation/HSM
   Step 2   Witness verifies all participants' identities
   Step 3   CO generates org root key inside HSM
   Step 4   Generate Shamir shares; Custodians take possession
   Step 5   Generate first intermediate key signed by root
   Step 6   Wipe workstation RAM + power-cycle
   Step 7   Witness signs ceremony attestation
   Step 8   Recorder publishes (sanitized) ceremony log
```

### Step 1 — Bring-up + integrity verify

1. CO powers on airgapped workstation. Verifies firmware + bootloader + kernel hashes
   against pre-published values (BOOT-001 measured-boot read-out).
2. Toolchain hashes verified again against the pre-published manifest.
3. HSM enumerated; firmware version verified against pre-published value; HSM tamper
   indicator read (must be "intact").
4. Recorder logs all hashes + HSM serial + firmware version + tamper status.

If any check fails, ABORT. Reschedule. Investigate the discrepancy as a potential
supply-chain incident (consult the incident-response procedure — no UCF control yet; tracked as cyber risk R-012).

### Step 2 — Identity verification

Witness verifies each Custodian's, the CO's, and the Recorder's identity using:
- Government-issued photo ID
- Org employment verification (current within 30 days)
- Cross-reference against the participant list authorized by CISO

Recorder logs name, role, ID type, and time of verification (do NOT log ID number).

### Step 3 — Generate org root key inside HSM

1. CO loads pre-reviewed key-generation script onto airgapped workstation via signed
   removable media. Verifies SHA-256 against the published value.
2. Script runs; HSM generates root key (RSA-4096 or ECDSA-P384) entirely on-device.
   Private material does not leave HSM boundary.
3. HSM exports public key + cert signed by HSM's attestation key; CO records this.
4. HSM is configured to require an M-of-N quorum to perform any future operation with
   the root key (sign, export wrapped, etc.).
5. Recorder logs key algorithm, public key fingerprint, HSM operation log entry.

### Step 4 — Generate Shamir shares

**Camera OFF for this step.** Recorder notes start time.

1. Script generates a wrap-around secret (256-bit AES key) inside HSM.
2. HSM splits secret into N shares using Shamir Secret Sharing over GF(2^256), threshold
   M.
3. Each Custodian inserts their USB hardware token; HSM writes their share, encrypts
   with the token's hardware-wrapped per-token key.
4. Custodians verify their token light/display indicates write success, remove their
   token, place in sealed evidence bag, and sign the bag in front of Witness.
5. Camera ON again. Each Custodian holds up their sealed bag for the camera (bag is
   opaque; only the seal-signature is visible).
6. Custodians depart by separate routes home; never together in one location with
   shares present.

Recorder logs: number of shares, threshold, evidence-bag seal numbers, departure routes
agreed (high-level only, e.g., "via separate flights through different airports").

### Step 5 — Generate first intermediate key

1. CO requests HSM generate an intermediate key (separately, with shorter lifetime).
2. HSM signs the intermediate's certificate with the root key (this requires the
   M-of-N quorum to be assembled — but for the FIRST ceremony, the M-of-N is the just-
   generated shares, so a special path applies: the HSM is permitted to use the
   freshly-generated shares before they are removed; this special path is logged and
   then disabled).
3. Intermediate cert and intermediate signing capability are provisioned to the
   release.yml CI environment (online HSM with separate quorum).
4. CO verifies cosign keyless OIDC chain validates against the new intermediate.

### Step 6 — Wipe workstation RAM + power-cycle

1. Script overwrites all RAM regions used during ceremony (zeroize).
2. CO powers off workstation; pulls battery if applicable; waits 60 seconds.
3. Workstation goes back into the secure storage cage.
4. HSM is sealed in a tamper-evident bag and placed in the secure storage cage.

### Step 7 — Witness signs ceremony attestation

Witness reviews the ceremony log written by Recorder. If complete and accurate per this
procedure, Witness signs an attestation document (paper signature; cryptographic
signature on the digital log if Witness has a personal signing key).

Attestation includes:
- Date, time, location, participants (names + roles)
- Hashes verified at Step 1
- Public key fingerprint(s) generated at Steps 3 and 5
- Confirmation of Steps 4 and 6 procedure compliance
- Any deviations from this document (with explanations)

### Step 8 — Publish sanitized log

Recorder publishes a sanitized version of the ceremony log to
`docs/compliance/ceremony_logs/<YYYY-MM-DD>.md`.

Sanitized = full names redacted to "Custodian A / B / C", routes redacted, but ALL
hashes, fingerprints, attestation signatures, and procedure-compliance confirmations
preserved. The unsanitized log is held by Compliance under retention policy (§8).

---

## 5. Recovery Rehearsal (Annual)

**Cadence: every 12 months ± 30 days.** Tracked in compliance calendar.

Purpose: verify the ceremony actually works — Custodians are reachable, shares are
intact, HSM still functions, ceremony procedure is current.

Procedure (abbreviated; full rehearsal log retained):

1. Convene quorum (M Custodians + CO + Witness + Recorder).
2. In airgapped HSM, reconstruct the wrap-around secret from M shares **without
   exposing the shares to anyone** (HSM rebuilds internally; shares re-sealed onto
   tokens immediately after).
3. Use reconstructed secret to perform a test signature with the root key (over a
   throwaway nonce — never sign anything that could be confused with a real release).
4. Verify the test signature with the public key.
5. If any Custodian has left the org since last ceremony or rehearsal: **refresh shares**
   (re-share the wrap-around secret with new threshold-M-of-N₂ over the current
   custodian set; old shares become useless after refresh).
6. Document outcome in `docs/compliance/ceremony_logs/<date>-rehearsal.md`.

**Failure modes encountered in rehearsal trigger remediation:**
- Custodian unreachable → refresh shares with replacement custodian
- Token corrupted → reissue share; document
- HSM firmware update needed → schedule planned ceremony
- Procedure step ambiguous → revise this document; treat as a CAPA per ISO 13485

---

## 6. Rotation Cadence

| Key | Rotation period | Trigger |
|---|---|---|
| Org Root Signing Key | every 5 years (or compromise) | scheduled or incident-driven |
| Per-Release Intermediate Signing Key | annually (or compromise) | scheduled or incident-driven |
| Per-Image Leaf Signing Key | per release (cosign keyless OIDC handles automatically) | every CI build |
| Org Root HMAC Key (audit chain) | every 5 years (or compromise) | scheduled or incident-driven |
| Per-Tenant BAA Master Key | every 3 years (or per-customer policy) | tenant onboarding / scheduled |

Rotation procedure follows the full ceremony (§4) for root and intermediate keys.
Leaf keys are short-lived OIDC-issued and don't require ceremony.

---

## 7. Revocation Procedure

Revocation is triggered when compromise is detected or strongly suspected.

**Detection sources:**
- Custodian reports lost/destroyed share → quorum may be at risk; assess
- HSM tamper indicator triggered → assume root compromise
- External report (researcher / customer) of malicious release signed by our chain
- Internal forensics finding (unauthorized signing event in transparency log)
- Side-channel research disclosure affecting the algorithm or HSM model

**Decision authority:** Joint CISO + CO. Both must concur; in CISO's absence, CTO
substitutes.

**Execute (within 24 h of decision):**

1. **Publish revocation list** at well-known URL (`/.well-known/cosign-revocation.json`)
   covering specific keys / certs / time-windows revoked.
2. **Notify Sigstore** (Fulcio + Rekor) with revocation request.
3. **Rotate all leaf keys** (no-op for cosign keyless — already short-lived).
4. **Rotate intermediate keys** (full sub-ceremony).
5. **If root compromised**: rotate root (full ceremony); update fused public key in
   manufacturing pipeline; mark all devices in fleet as "trust anchor outdated";
   force fleet re-attestation under new root.
6. **Force fleet re-attestation**: every device must report attestation under new root
   chain within 30 days; non-attesting devices marked "stale" on the compliance
   dashboard.

**Communicate:**
- Customer notification within 72 h per HIPAA Breach Notification Rule (45 CFR §164.404)
  IF the compromise impacts PHI confidentiality / integrity — assess per the incident-response procedure (cyber risk R-012; no UCF control yet).
- Public advisory issued via the same channel as security advisories (per VULN_DISCLOSURE.md).
- Post-mortem published within 30 days; corrective actions tracked as CAPA per ISO 13485.

---

### 7.x Device key roles and the 2026-09-29 slot-0xD604 disclosure

The device's trusted-key slots are role-scoped; see `docs/security/KEY_ROLES.md`
§1 for the slot map and §5 for the rotation duty owed by any device whose slot
0xD604 held a secret before 2026-09-29.  The pin-manifest, config and OTA
signing keys are distinct ceremony outputs and must never share key material.

## 8. Audit + Retention

| Artifact | Retention | Location |
|---|---|---|
| Sanitized ceremony log | ≥ 10 years | `docs/compliance/ceremony_logs/` (this repo) |
| Unsanitized ceremony log | ≥ 10 years | Compliance secure storage (encrypted at rest) |
| Witness attestation (signed) | ≥ 10 years | Compliance secure storage; copy in `docs/compliance/ceremony_logs/<date>-attestation.pdf` |
| HSM operation log (relevant entries) | ≥ 10 years | Compliance secure storage |
| Photographs (sanitized; share-generation phase excluded) | ≥ 10 years | Compliance secure storage |
| Public key fingerprints + cert chain | indefinite | Public release notes |

Retention period of 10 years selected because it covers:
- FDA QSR / 21 CFR §820.181 Device Master Record (lifetime of device + 2 years OR
  2 years, whichever is longer; medical devices typically have 7-10 year lives)
- ISO 13485 §4.2.5 Design History File retention
- HIPAA §164.316(b)(2) — 6 years from creation or last in effect (10 yr is more
  conservative)

Logs MUST be tamper-evident: each log entry hash-chained (SHA-256) and the chain head
is itself recorded in this repo's `audit_chain_head.txt` so any tampering of the
historical log is detectable by hash mismatch.

---

## 9. Threat Model (Per-Step)

| Threat | Step affected | Mitigation |
|---|---|---|
| Insider sabotage by single party | All | M-of-N split knowledge; no single party can use root key alone |
| Insider collusion of M parties | Steps 4, 7 | Custodian independence requirement (no shared reporting chain); witness present at ceremony; unannounced compliance audits of custodian conduct |
| Side-channel on HSM during key generation | Step 3 | FIPS 140-3 certified HSM; airgapped environment; no observation tools running |
| Supply-chain on HSM firmware | Step 1 | Pre-published firmware hashes verified at ceremony; second-source HSM model held in reserve as integrity check |
| Supply-chain on workstation toolchain | Step 1 | Pre-published toolchain hashes; rebuilt-from-source where feasible; hermetic build environment |
| Coerced ceremony (under duress) | All | "Duress code" agreed in advance — Witness or any Custodian may invoke (verbal phrase) to silently abort ceremony and trigger out-of-band alert |
| RAM remanence after wipe | Step 6 | Power-cycle + 60s wait; physical device-recovery rehearsal proves wipe is sufficient |
| Photographic capture of share value | Step 4 | Camera OFF; Recorder verifies no devices in room with hidden cameras |
| Loss of M custodians simultaneously | Recovery | Annual rehearsal + share refresh on personnel change |
| Compromise of recovery rehearsal procedure | §5 | Rehearsals use throwaway test keys, not root; root key never exposed in rehearsal |

---

## 10. First-Ceremony Status (As Of Today)

**Status: NOT YET EXECUTED. First ceremony is deferred until SP-1 (org bootstrap) is
formally complete; estimated date Q3 2026.**

Until the first ceremony is executed:

- Dev keys are software-resident on the lead maintainer's workstation
- Production deployment is GATED on first ceremony completion
- This dev-key arrangement is documented as a known risk in `risks.yaml` (entry
  `R-KEY-001` if not present — confirm and add via the risk-treatment-plan workflow if
  missing) with status `accepted-for-development-only`
- The risk treatment plan calls for ceremony execution before any HIPAA-mode
  production deployment

**Required before first ceremony:**
- [ ] Custodians identified (≥ 3) and confirmed
- [ ] Witness identified (independent)
- [ ] Recorder identified
- [ ] HSM acquired, firmware verified, tamper indicators recorded
- [ ] Airgapped workstation provisioned, BOOT-001 verified hashes published
- [ ] Key-generation script reviewed by ≥ 2 engineers; SHA-256 published
- [ ] Recovery dry-run executed with throwaway keys
- [ ] Secure room booked
- [ ] CISO + CO + Compliance Officer sign off on readiness

When all checked, schedule the ceremony with ≥ 48 h notice and proceed per §3–§4.

After first ceremony:
- Update KEY-002 status in `UCF_CONTROLS.yaml` from `planned` to `implemented`
- Record ceremony date, public key fingerprints, custodian count, threshold
- Replace dev keys in CI with the newly-issued intermediate
- Begin annual rehearsal cadence (§5)
- Begin tracking rotation due-dates (§6)

---

## 11. Document Control

| Field | Value |
|---|---|
| Document ID | `docs/compliance/KEY_CEREMONY.md` |
| Revision | 1 (initial) |
| Last reviewed | 2026-05-06 |
| Next review | 2026-11-06 (every 6 months until first ceremony; annually after) |
| Approvers | CISO; Crypto Officer; Compliance Officer |

Changes to this document require sign-off by all three approvers and are themselves
recorded in the document control log per ISO 13485 §4.2.4.

---

## 12. References

- NIST SP 800-57 Part 2 Rev 1 — Best Practices for Key Management Organizations
- NIST SP 800-130 — Framework for Designing Cryptographic Key Management Systems
- FIPS 140-3 §6 — Key Management
- Shamir, A. (1979). "How to Share a Secret". Communications of the ACM 22 (11): 612–613
- ISO 27001 A.5.30 — Cryptography; A.8.24 — Use of cryptography
- ISO 13485 §4.2.4 (Document control), §4.2.5 (Records control)
- 21 CFR §820.181 — Device Master Record retention
- HIPAA §164.316(b)(2) — Documentation retention; §164.404 — Breach notification
- IEC 81001-5-1 §5.5.6 — Secure storage of confidential data
- FDA Premarket Cybersecurity Guidance §VI.D — Cryptographic Module Use
