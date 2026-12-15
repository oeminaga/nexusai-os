# SP-2 Engineering Spec: UPD-001 Signed OTA + A/B Partitions

**UCF Control:** UPD-001 (Secure Update / OTA / Patch Management)
**Status:** Decision-ready engineering spec — implementation gated on D1–D3
**Owner:** Platform / Update lead
**Reviewers:** Security architect, Cryptography lead, Compliance officer, Clinical lead
**Frameworks:** IEC 62304 §6 (Software Maintenance Process); ISO 14971 §10 (Production
+ Post-production); IEC 81001-5-1 §9.4, §9.6; FDA Premarket Cybersecurity §VI.E + §IX;
NIST SP 800-193 (Platform Firmware Resiliency); EO 14028 §4 (SBOM, SLSA).

---

## 1. Goal

OTA updates are delivered as cryptographically-signed manifests describing each artifact
to install. Devices verify signatures, install to an alternate A/B partition, run health
checks, and either commit or auto-rollback. All update events are audit-logged. Fleet
patch coverage is reportable via the compliance API (EVD-001) so customers and auditors
can answer: "what version is each device running, and are there known CVEs against it?"

This is the production runtime side of the SDLC story (release.yml = SDLC-005 produces
artifacts; UPD-001 consumes them).

---

## 2. Manifest Format

Signed manifest (JSON canonicalization: RFC 8785 JCS, then signed). CBOR encoding is a
future option for bandwidth-constrained deployments.

```json
{
  "schema_version": 1,
  "version": "0.3.0",
  "previous_version": "0.2.0",
  "release_date": "2026-08-15T00:00:00Z",
  "channels": ["stable"],
  "min_compatible_version": "0.1.0",
  "kernel": {
    "url": "https://updates.example.com/0.3.0/kernel.bin",
    "sha256": "ab12...",
    "size_bytes": 14857216,
    "cosign_signature_url": "https://updates.example.com/0.3.0/kernel.bin.sig"
  },
  "rootfs": {
    "url": "https://updates.example.com/0.3.0/rootfs.img",
    "sha256": "...",
    "size_bytes": 524288000,
    "cosign_signature_url": "https://updates.example.com/0.3.0/rootfs.img.sig"
  },
  "metadata": {
    "url": "https://updates.example.com/0.3.0/metadata.tar",
    "sha256": "...",
    "size_bytes": 1048576
  },
  "post_install_health_check": {
    "timeout_s": 300,
    "checks": ["service_up", "self_test", "audit_writable", "key_unwrap_ok"]
  },
  "rollback_policy": "auto_on_health_check_fail",
  "advisory_ids": ["CVE-2026-XXXXX", "RUSTSEC-2026-NNNN"],
  "patient_safety_impact": "fix",
  "signed_provenance_url": "https://updates.example.com/0.3.0/provenance.json",
  "sbom_url": "https://updates.example.com/0.3.0/sbom.cdx.json",
  "anti_rollback_counter": 12,
  "blocked_during": {
    "active_clinical_session": true,
    "in_progress_procedure": true
  }
}
```

| Field | Purpose |
|---|---|
| `schema_version` | Forward-compat — devices reject unknown versions |
| `version` / `previous_version` | Display + compatibility check |
| `min_compatible_version` | Refuse to install if current < this |
| `channels` | "stable" / "beta" / "canary" / customer-specific |
| `kernel` / `rootfs` / `metadata` | Artifact descriptors with hash + cosign signature |
| `post_install_health_check` | Inputs to the on-device health check engine |
| `rollback_policy` | `auto_on_health_check_fail` (default) or `manual` (rare) |
| `advisory_ids` | CVE / RUSTSEC IDs this release addresses (drives CVE coverage report) |
| `patient_safety_impact` | `none` / `fix` / `enhancement` — IEC 62304 maintenance class |
| `signed_provenance_url` | SLSA Level 3 provenance from release.yml |
| `sbom_url` | CycloneDX SBOM for this release |
| `anti_rollback_counter` | Monotonic; bootloader compares with TPM NV counter |
| `blocked_during` | Patient-safety hold conditions |

---

## 3. Signature

Manifest signed with cosign keyless OIDC, identity bound to the release.yml workflow
(`token.actions.githubusercontent.com` + repo path + ref). Signature published to
Sigstore Rekor transparency log.

Each binary blob (kernel, rootfs, metadata) ALSO has its own cosign signature — the
manifest's hashes provide a "rendezvous" so a device can detect mismatches before
download completes.

Verification chain on-device:

1. Fetch `manifest.json` + `manifest.json.sig` + `manifest.json.cert` + `manifest.json.bundle`
2. Verify cosign signature: cert chains to Fulcio root; identity matches expected
   issuer + repo path; Rekor inclusion proof valid
3. Cross-check identity is on the allow-list (e.g., release branch only; no PR builds)
4. Hash check artifacts as they download against manifest's `sha256`
5. Verify each artifact's own cosign signature
6. Verify SLSA provenance: `subject.digest.sha256` matches; `builder.id` is our hosted runner

Any failure → reject, log to audit, alert via SIEM.

---

## 4. A/B Partition Layout

```
+------------------+--------+------+------+------+------+----------+
| /boot (FAT/EFI)  | meta_a | krn_a| rfs_a| krn_b| rfs_b| user_data|
+------------------+--------+------+------+------+------+----------+
                   |        slot A         |        slot B        |
```

- Slot A and Slot B are functionally identical. Bootloader flag (in TBB-bound config or
  EFI variable) selects active slot.
- `meta_a` / `meta_b` hold per-slot metadata: version, install timestamp, health-check
  state (`unbooted` / `trial` / `committed` / `bad`).
- Update writes to alternate slot. Active slot remains bootable until promotion.
- Bootloader's slot decision logic:

```
on boot:
    if active_slot.state == "trial" and trial_boot_count++ > 3:
        # device is failing to commit a new install
        active_slot = swap()
    boot active_slot
```

- After kernel completes post-boot health check, kernel writes `state = "committed"`
  to active slot's meta. Next boot is normal.
- On manual rollback request, kernel writes `active_slot = swap()` and reboots.

---

## 5. Update Flow

```
[poll] ──► [verify manifest] ──► [check preconditions] ──► [download to alt slot]
                                                                      │
                                                                      v
[reboot to alt slot] ◄── [flash + verify] ◄── [verify artifact sigs] ◄┘
       │
       v
[first boot of alt] ──► [health check] ──► commit (state=committed) ──► [report]
                              │
                              └── fail ──► auto-rollback to original slot ──► [report]
```

Detailed:

1. **Poll** update channel (or accept push notification). Configurable interval; default
   24 h. Polling uses HTTPS with mTLS pinning (configurable).
2. **Verify manifest** per §3. Reject unknown channels, mismatched device class.
3. **Check preconditions:**
   - Disk space available in alt slot
   - `min_compatible_version ≤ current_version`
   - `anti_rollback_counter ≥ current` (blocks downgrade)
   - SBOM check: any DENY-listed components? (per `SOUP_REGISTER.md`)
   - Patient-safety hold: if `blocked_during.active_clinical_session && session_active`
     → queue, don't install
4. **Download** kernel, rootfs, metadata. Resumable via HTTP Range. Each chunk checked
   against running SHA-256.
5. **Verify artifact signatures** (cosign). Verify SBOM against manifest's stated SBOM.
   Verify SLSA provenance.
6. **Flash to alt slot.** Write atomically (block-level); compute final SHA-256; compare
   with manifest. Mismatch → wipe and retry.
7. **Mark alt slot `state = "trial"`**, increment trial_boot_count, request reboot.
8. **Reboot.** Bootloader picks alt slot per slot-flag. BOOT-001 verifies; on success
   kernel boots.
9. **Run post-install health check** (timeout from manifest):
   - Service-up: critical kernel modules respond
   - Self-test: built-in self-test (BIST) passes
   - Audit-writable: write a test entry to AUDIT_LOG; verify hash chain integrity
   - Key-unwrap-ok: unseal MEK, unwrap a test VK, encrypt+decrypt 1 KB
10. **On success**: write `state = "committed"`, report to fleet manager via EVD-001
    endpoint, log audit entry, resume normal operation.
11. **On failure** (health check times out OR returns failure): bootloader detects
    incomplete commit at next reboot, swaps slots, boots original. Telemetry reports
    failure. Customer notified.

---

## 6. Patient-Safety Hold

For IEC 62304 Class C software (we are Class C in HIPAA / patient-care contexts), the
post-install health check MUST verify clinical-relevant state before committing.
Updates MUST be blocked during active clinical use.

Block conditions (configurable via `blocked_during`):

- `active_clinical_session = true`: a clinician is logged in and within an active
  patient context; queue update for end-of-session
- `in_progress_procedure = true`: device is mid-procedure (e.g., DICOM acquisition,
  measurement in flight); queue update until idle
- `quiet_hours = "00:00-06:00"` (configurable per site): only install during off-hours

A queued update reports back: "Pending install at next idle window". The customer's
fleet manager can override (e.g., emergency security patch); override requires a signed
operator authorization (RBAC + audit).

Health check after install MUST include:

- Last patient session metadata still readable
- Current procedure state (if any) recovered correctly
- Clinical decision-support modules pass self-test

If the post-install health check fails any of these, auto-rollback fires immediately —
clinical safety > update success.

---

## 7. Fleet Attestation

Every device reports via the compliance API (EVD-001):

```json
{
  "device_id": "...",
  "current_version": "0.3.0",
  "previous_version": "0.2.0",
  "last_update_at": "2026-08-15T03:14:00Z",
  "last_update_result": "success",
  "active_slot": "B",
  "anti_rollback_counter": 12,
  "advisory_coverage": {
    "applied": ["CVE-2026-XXXXX", "RUSTSEC-2026-NNNN"],
    "missing": [],
    "n_a": ["CVE-2026-YYYYY"]
  },
  "health": "ok"
}
```

Customers query the fleet ("show all devices < v0.3.0", "show advisory coverage for
CVE-2026-Z"). Auditors get a dashboard for patch hygiene compliance evidence.

The "missing" list drives renewed update polling — devices missing fixes for CVEs are
flagged for accelerated update windows.

---

## 8. Failure Modes + Recovery

| Failure | Detection | Response |
|---|---|---|
| Manifest signature invalid | cosign verify fails | Reject; log; alert via SIEM (SIEM-002) |
| Artifact hash mismatch | SHA-256 check post-download | Wipe alt slot; retry up to 3×; then reject |
| Anti-rollback counter violation | Bootloader manifest check | Refuse; alert |
| Health check timeout | Kernel health-check engine | Mark slot bad; bootloader rolls back next reboot |
| Both A and B fail to boot | Bootloader retry exhausted | Recovery mode (BOOT-001 §8) |
| Network failure mid-download | HTTP transport | Resume from last-good byte via Range; retry up to 5× with backoff |
| Disk write error during flash | Write returns error | Wipe alt slot; report disk error; do not retry blindly |
| Update queued indefinitely (clinical use) | Time since manifest fetch > 30d | Alert customer fleet manager; offer override |
| Storage exhaustion in alt slot | Pre-flight disk check fails | Reject; alert customer (drive nearing capacity) |
| Concurrent update during clinical session | Patient-safety hold engaged | Queue; report `pending`; install at next idle |

---

## 9. Test Plan

Tests under `tests/upd/`. Hardware-in-loop tests run weekly; unit tests on every PR.

| ID | Test | Pass criterion |
|---|---|---|
| UPD-T01 | Sign + ship test update; device installs, reboots, runs | Slot promoted; health checks pass; fleet API reports new version |
| UPD-T02 | Ship update with broken manifest signature | Device refuses; audit entry; SIEM alert |
| UPD-T03 | Ship update with broken artifact signature | Device refuses; cleans up partial download |
| UPD-T04 | Ship update with broken health check (intentional crash on first boot) | Auto-rollback; original slot active; failure reported |
| UPD-T05 | Concurrent update during clinical session | Update queued; installs after session ends |
| UPD-T06 | Both-slot failure (corrupt both kernels) | Recovery mode activates; user-visible recovery UI |
| UPD-T07 | Anti-rollback: install older signed version | Refused; counter check fires |
| UPD-T08 | Network failure mid-download | Resume; final hash matches |
| UPD-T09 | Storage exhaustion | Pre-flight check fails; clear error to user |
| UPD-T10 | Fleet API reports update result | Endpoint returns expected JSON envelope |
| UPD-T11 | Override clinical hold (with operator auth) | Update proceeds; audit entry records override + operator |
| UPD-T12 | SBOM denylist hit | Update refused with clear reason |

---

## 10. Implementation Effort

25–30 person-days — the largest SP-2 spec. Cannot start before BOOT-001 + CR-006 land.

Breakdown:
- Manifest format + signing pipeline integration with `release.yml`: 4–5 days
- A/B bootloader patches (u-boot for ARM TBB target): 5–7 days
- Update agent (kernel-side): 5–7 days
- Health-check engine + clinical-relevance plugins: 3–4 days
- Patient-safety hold logic + override flow: 2–3 days
- Fleet attestation reporter + EVD-001 endpoint integration: 3–4 days
- Test suite UPD-T01..UPD-T12 + hardware-in-loop wiring: 3–5 days

---

## 11. Decision Points (BLOCK implementation)

**D1 — Distribution channel: HTTPS pull vs mTLS push?**
Options:
- (a) HTTPS pull with signed manifests (devices poll). Simple; well-understood firewall
  story; works behind NAT.
- (b) mTLS-authenticated push from fleet management (devices subscribe). Lower latency
  for emergency patches; needs persistent connection.
- (c) Hybrid: pull by default; emergency push channel for critical CVEs.
Recommendation: **(c)**. Default pull (24 h interval); emergency push only for severity ≥
critical with operator authorization.
Decision owner: Platform lead + Customer success.

**D2 — Bootloader integration: u-boot patched vs custom?**
- (a) Patch upstream u-boot to support our A/B layout (mature; mainline upstream
  supports A/B via `bootcount` and slot-flags; we add anti-rollback counter)
- (b) Custom bootloader (control; smaller; harder to maintain)
Recommendation: **(a) u-boot**. Upstream A/B support is good enough. Our bespoke logic
is anti-rollback + verified-boot integration.
Decision owner: Platform / Bootloader lead.

**D3 — Fleet management backend: self-hosted vs SaaS?**
Options:
- (a) Self-hosted (Eclipse hawkBit, Mender) — keep all data on-prem
- (b) SaaS (Mender Cloud, Memfault) — operational simplicity
- (c) Build our own — complete control, large engineering cost
Recommendation: **(a) self-hosted Mender** for v1. Fits HIPAA BAA story; mature OSS;
plugin model lets us add the SBOM/SLSA/clinical-hold extensions. Revisit (c) only if
specific customer requirements force it.
Decision owner: Product + Platform lead.

---

## 12. Acceptance Criteria

UPD-001 evidence_artifacts (per `UCF_CONTROLS.yaml`) MUST exist:

- [ ] Manifest schema documented and stable (`schema_version = 1`)
- [ ] `release.yml` produces signed manifests + provenance + SBOM per release
- [ ] A/B bootloader integration deployed; slot promotion + rollback verified
- [ ] Update agent in kernel; tests UPD-T01..UPD-T12 passing on hardware-in-loop CI
- [ ] Health-check engine implements all default checks
- [ ] Patient-safety hold + operator override implemented + audit-logged
- [ ] Fleet attestation API reports expected JSON envelope
- [ ] CVE coverage report generated for at least 2 historical releases (proof of process)
- [ ] Customer onboarding doc covers update channels + override flow
- [ ] Recovery mode tested via UPD-T06 on hardware-in-loop
- [ ] `docs/compliance/specs/SP2-UPD001-signed-ota.md` (this file) signed off

When all checked, UPD-001 moves to `implemented` in `UCF_CONTROLS.yaml`.

---

## 13. References

- IEC 62304 §6 — Software Maintenance Process
- IEC 81001-5-1 §9.4 — Software updates; §9.6 — Vulnerability disclosure
- ISO 14971 §10 — Production and post-production
- FDA Premarket Cybersecurity Guidance §VI.E + §IX (postmarket)
- NIST SP 800-193 — Platform Firmware Resiliency Guidelines
- TUF (The Update Framework) — Reference threat model for software updates
- Sigstore cosign — current
- SLSA v1.0 — Build levels and provenance schema
- Eclipse hawkBit / Mender — fleet management OSS reference architectures
- EO 14028 §4 — SBOM, SLSA mandates
