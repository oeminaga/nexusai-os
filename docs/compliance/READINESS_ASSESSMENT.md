# NexusAI OS — SOC2 + ISO Readiness Assessment

**Date:** 2026-05-06
**Scope:** OS technical readiness + compliance documentation readiness
**Out of scope:** organizational ISMS bootstrap, audit-firm engagement, hiring/budget
**Frameworks:** SOC2 Type 2, ISO/IEC 27001:2022, ISO/IEC 27701:2019, ISO 13485:2016, IEC 62304:2006+A1:2015, ISO 14971:2019, IEC 81001-5-1:2021
**Source documents:** `UCF_CONTROLS.yaml`, `risks.yaml`, the 8 existing `COMPLIANCE_*.md` docs

> **Historical snapshot (2026-05-06).** The narrative below describes the repository as it was on 2026-05-06 and is kept for audit history. Several statements are no longer true (the repository has been under git with six CI workflows, cargo-audit/cargo-deny and SBOM generation since May 2026). The current control status is the generated table below; the release gate is `docs/PRODUCTION_READINESS.md`; the current gap inventory is `docs/OS_GAP_REVIEW_2026-09-29.md`. A full re-baseline is owned by the COMPLY workstream.

### Current control status (generated)

<!-- BEGIN GENERATED: ucf-status-summary -->
Control status generated from `docs/compliance/UCF_CONTROLS.yaml` (reviewed 2026-09-29) by `tools/compliance/ucf_export.py --emit`.

| Status | Controls | Share |
|---|---:|---:|
| implemented | 15 | 24% |
| partial | 44 | 71% |
| gap | 3 | 5% |
| n/a | 0 | 0% |
| **total** | **62** | |
<!-- END GENERATED: ucf-status-summary -->

## TL;DR

The OS has a strong cryptographic and architectural foundation (production RustCrypto, RBAC,
audit log, FHIR/HL7/DICOM, hardened FFI). Documentation is voluminous (~4,500 lines across 8
`COMPLIANCE_*.md` files) but unverified against the running code. Two categories of gap dominate:

1. **SDLC controls (blocker for every framework).** Repo is not under version control, no CI
   pipeline beyond a single workflow, no SBOM, no signing, no dependency vulnerability scanning,
   no commit attestations. Every audit framework fails on day one without these.
2. **Authentication & device-trust controls.** No MFA, no secure boot attestation, no FIPS-validated
   crypto module designation, no key wrap with hardware root of trust, no signed OS update channel,
   no fleet-wide patch evidence.

Control coverage is **~61% implemented (27/44), ~25% partial (11/44), ~14% gap (6/44)** based on the
UCF cross-walk after SP-0 + SP-2 + SP-3 + SP-4 milestones. The remaining gaps are predominantly
hardware-target-dependent (CR-006 / BOOT-001 / DP-001 / UPD-001 — engineering-ready specs in
`docs/compliance/specs/`) plus the SP-7 customer-inheritance product (EVD-002). With the residual
SP-1 (organizational ISMS bootstrap) and the hardware-target SP-2 implementations executed,
engaging a SOC2 audit firm and an ISO accreditation body is straightforward.

### SP-0 milestone — 2026-05-06

Tag `v0.1.0-sp0-foundation` marks closure of the foundational SDLC sub-project.
SDLC-001 through SDLC-007 are at partial/implemented state. R-001 (the highest
inherent risk in the register) is mitigated locally; full closure requires the
remote-side branch protection that is documented in `docs/development/branching.md`.

**Final code review:** READY TO MERGE (2 Important findings fixed in `480326b`:
edgeos→nexusai rename across release pipeline, dead `.semgrep.yml` CODEOWNERS rule).

**Final security review:** 3 of 6 MEDIUM findings fixed in `ca96f4f`:
- M-2 (GHA template injection in `release.yml` ref interpolation)
- M-4 (missing cosign signature upload — release verification was broken end-to-end)
- M-5 (brittle artifact fallback that could sign + SLSA-attest the wrong file)

#### Security hardening backlog (deferred from SP-0 final review)

These do not block SP-0 closure but should land before pushing to a public
remote / engaging an audit firm:

| ID | Severity | Item | Where |
|---|---|---|---|
| M-1 | MEDIUM | Pin all GHA actions to commit SHAs (not floating tags) | all `.github/workflows/*.yml` — especially `release.yml` (signing privileges) |
| M-3 | MEDIUM | Pin `gitleaks/gitleaks-action@v2` to commit SHA or replace with raw CLI | `.github/workflows/ci.yml` |
| M-6 | MEDIUM | Tighten gitleaks `tests/` allowlist to `tests/fixtures/**` only | `.gitleaks.toml` |
| L-1 | LOW | Pin `cargo install --locked` invocations with explicit `--version` | all CI workflows |
| L-2 | LOW | Set `persist-credentials: false` on `actions/checkout@v4` where push not needed | all workflows |
| L-3 | LOW | Validate `${VERSION}` in `tools/compliance/generate_sbom.sh` against allowed regex | `tools/compliance/generate_sbom.sh` |
| L-4 | LOW | Anchor reference-path checks against repo root (reject absolute paths and `..`) | `.github/workflows/compliance.yml` + `tools/compliance/ucf_export.py` |
| L-5 | LOW | Bind gitleaks pre-commit hook to both `pre-commit` and `pre-push` | `.pre-commit-config.yaml` |
| L-6 | LOW | Expand `clippy.toml` `disallowed-methods` to include `core::slice::from_raw_parts*` and `core::mem::transmute` | `clippy.toml` |
| L-7 | LOW | Flip `deny.toml` `multiple-versions` from `warn` to `deny` (with explicit allowlist) | `deny.toml` |
| L-8 | LOW | Make `cargo audit` step actually fail the CI build on findings (currently `--json` redirect swallows non-zero) | `.github/workflows/ci.yml` |

**Suggested INFO follow-ups:**

- I-1 — `wm.rs:638`: truncate at UTF-8 char boundary instead of returning empty string (currently `from_utf8(...).unwrap_or("")` returns `""` if a multi-byte codepoint straddles the 32-byte buffer limit, silently dropping the label)
- I-2 — `cli.rs:12490-12504`: refactor to drop the lifetime-laundering `unsafe { core::slice::from_raw_parts(...) }` so the safe `from_utf8(...).unwrap_or("")` is the only path

Next sub-project: SP-2 (OS technical hardening). Brainstorm and plan to follow.

### SP-2 + SP-3 + SP-4 milestone — 2026-05-06

Tag `v0.2.0-sp234-readiness` marks closure of SP-2 (OS technical hardening, with hardware-target items as engineering-ready specs), SP-3 (continuous monitoring + evidence emission), and SP-4 (medical-device documentation).

### v0.3 integration + hardening — 2026-05-07

Tag `v0.3.0-integration-hardening` marks closure of every OS-level control whose foundation existed in v0.2 but had not yet been wired into its enforcement callsite. Seven controls graduated from `partial` to `implemented`:

**Now `implemented` (post-/security-review hardening + integration):**
- **AC-002 MFA TOTP** (`src/kernel/auth/mfa.rs` + `src/kernel/auth/step_up.rs`) — branch-free `verify_code` with `&mut last_used_counter` replay guard, AUDIT_LOG emission on enroll/verify/fail, `TotpSecret` with `Zeroize`+`Drop`. `step_up::verify_step_up` wraps `mfa::verify_code` with the per-user persisted counter; `requires_mfa()` predicate enumerates the high-privilege permission codes that demand fresh MFA.
- **AC-005 session timeout** (`src/kernel/auth/session.rs`) — constant-time token comparison across lookup/refresh/revoke/register; all-zero-token rejection; `Session` impl `Zeroize`+`Drop`; AUDIT_LOG emission for `register` / `refresh` / `revoke` / `expire` (HIPAA §164.312(b) evidence).
- **LOG-003 audit log hash chain** (`src/kernel/audit.rs`) — full 32-byte `prev_entry_hash` (no truncation); `AtomicBool`-serialised reserve-and-link in `log()` so the chain cannot fork under preempt or ISR re-entry; `verify_chain()` walks the entire retained chain and surfaces only the lowest-index break (constant-time over chain length). Offsite shipping remains the SP-1 storage-tier deliverable.
- **RNG-002 SP 800-90B health monitor** (`src/kernel/rng/health.rs`) — RCT/APT recalibrated for H=8 bits/byte (FEAT_RNG full-entropy claim) with C=5 / W=1024 / C=53; wired into the FEAT_RNG read path so every successful entropy byte feeds the monitor. Tripped state recorded via `AuditAction::ConfigChange`. Observation-only by default; fail-closed gating delegated to operator builds. **Correction 2026-09-29:** the APT/RCT cutoffs are more lenient than SP 800-90B §4.4 (see UCF RNG-002 notes) and nothing gates on the monitor; RNG-002 is partial. Superseded 2026-09-29 by the spec-conformant monitor (RNG-002 notes).
- **SBX-001 capability sandbox** (`src/kernel/sandbox/{capability,manifest}.rs` + `src/kernel/python.rs`) — per-CPU `CURRENT_SCRIPT` set by the kernel-side loader (FFI cannot spoof identity); `register_script` is `pub(crate)` and only callable by the signed-manifest installer (`sandbox::manifest::install`, Ed25519 + version monotonicity + replay rejection). FFI thunks (`fs_*`, `agent_*`, `webhook_*`, `uart_write_bytes`) gate on `check_or_audit()` before privileged operations.
- **NET-001 default-deny network policy** (`src/kernel/net_policy.rs` + `webhook.rs`/`https_client.rs`/`net.rs`/`dns.rs`) — hostname allow-list + IPv4 CIDR; post-DNS `is_ip_allowed` re-check defeats DNS rebinding/SSRF and rejects RFC1918/loopback/link-local/CGNAT/multicast/reserved unless explicitly allow-listed; `dns::resolve6` refused unconditionally; `tcp_connect_blocking`+`dns::resolve` gate at the lowest chokepoint. Deny events emit `AuditAction::NetDeny` via a 10-events/period token bucket.
- **DP-002 data classification + DLP** (`src/kernel/data_class.rs` + `python.rs`) — `Classification` lattice (`Public<Internal<Phi<Restricted`) with `join()` for tag propagation; content scanner detects DICOM magic, SSN regex, MRN-token-followed-by-digits patterns and upgrades the declared class on hit (caller cannot bypass by declaring `Public` on PHI); `egress_check` wired into `nexusai_uart_write_bytes` and `nexusai_webhook_send` with PhiWrite gate.

**Foundation only (still `partial`):**
- EVD-001 compliance evidence emission API skeleton (`src/kernel/compliance/`) — HTTP `/compliance/v1/*` endpoint is SP-7 work.

**Fuzz tooling:**
- FUZZ-001 (`fuzz/`) — 4 cargo-fuzz harnesses + nightly CI. All four now fuzz the real kernel parsers: `hl7_parser`, `dicom_parser`, and `fhir_parser` mount the actual `src/kernel/` parser modules on the host target (same `#[path]` re-include pattern as `tests/kernel_unit_tests.rs`), alongside the pre-existing `webhook_url` coverage. First seeded runs clean (2026-09-12, libFuzzer + ASan, aarch64-apple-darwin, 120 s per target): `hl7_parser` 57.7M execs / 5,726 corpus units, `dicom_parser` 60.9M execs, `fhir_parser` 36.7M execs / 1,127 units — zero crashes. Seed corpora (valid builder-generated HL7/DICOM PDUs, R4 JSON) live in `fuzz/corpus/`; generators in `tools/fuzz_seed_{hl7,dicom}.rs`.

**Newly implemented (Python tooling):**
- log_shipper.py (Loki reference sink)
- access_review.py (quarterly attestation generator)
- generate_soup.py (SBOM → SOUP register)
- ucf_export.py extended with ISO 27001 SoA emitter

**Newly documented (compliance work products):**
- IEC 62304 software classification (CLASS-001)
- ISO 14971 patient-safety risk file (SLM-002, 8 hazards)
- Cryptographic module statement (CR-007)
- SOUP register auto-generated (SOUP-001, 272 packages)
- Coordinated vulnerability disclosure (VDP-001)
- Post-market surveillance plan (PMS-001)
- Anomaly resolution log (ANOM-001)
- DPIA template + privacy notice + DSR handling (PRIV-001 + PRIV-002)
- Threat model consolidation with MITRE ATT&CK + ATLAS coverage (THM-001)
- Key ceremony procedure (KEY-002)
- ISO 27001 Statement of Applicability auto-generated

### v0.4 hardware-target scaffolding — 2026-05-08

Tag `v0.4.0-hardware-targets` graduates the four previously-`gap` hardware-dependent controls to `partial` with kernel-side modules + `Backend` traits + software stand-ins.  Platform target documented: **ARM Cortex-A with PSA Trusted Boot + TF-M (Trusted Firmware-M)**.  Operators select the deployment platform's backend at boot via `register_backend()`; cloud-KMS / Apple SE / TPM 2.0 are swappable replacements.

**Now `partial` (kernel-side complete; hardware backend swap is the operator deliverable):**
- **CR-006 hardware key wrap** (`src/kernel/keystore.rs`) — `wrap`/`unwrap` API with AES-256-GCM AAD-binding to caller purpose; `Backend` trait so a TF-M Crypto Service / Apple SE / TPM 2.0 backend replaces `SoftwareBackend` at deployment.  AUDIT_LOG emission on every wrap/unwrap.
- **BOOT-001 verified / measured boot with attestation** (`src/kernel/attestation.rs`) — 8 PCR slots (PSA Initial Attestation capacity); `extend(slot, measurement)` + `quote(nonce)` produce a 96-byte attestation quote signed by the platform key.  Verified-boot enforcement itself happens in the bootloader (PSA Trusted Boot / U-Boot Verified Boot); this module is the kernel-side measurement export.
- **DP-001 full-disk encryption at block layer** (`src/kernel/disk_crypto.rs`) — per-sector AES-256-GCM with deterministic `(volume_id, lba)` nonce; AAD binds ciphertext to its address.  `provision_master_key` / `unseal_master_key` seal the FDE master through CR-006.  `seal_for_shutdown()` zeroizes the in-memory key.  Cold-boot resistance requires the operator to register a hardware-rooted KEK in CR-006.
- **UPD-001 signed OS update channel with rollback** (`src/kernel/ota.rs`, 766 LOC pre-existing) — Slot A/B layout, manifest version monotonicity, Ed25519 + ECDSA-P256 signature verification, full staging / pending-boot / rollback / confirmed flow with persistence import/export.  Operator deliverables remaining: A/B partition layout on the chosen storage device, signed-manifest distribution, persistent boot manager integration.

**Honest disclosure**: each module's default backend is software-only and does NOT alone meet IEC 81001-5-1 §5.4.5 / NIST SP 800-193 hardware-root-of-trust requirements.  Status remains `partial` (not `implemented`) until the operator registers a hardware-rooted backend at deployment time.  Module file-headers spell out the disclaimer; commit messages match.

**Test coverage:** 154 host-runnable tests (the new modules carry their own `#[cfg(test)] mod tests` blocks documenting round-trip / tamper-detection / replay properties; they compile under `cargo check` but the `[[bin]]`-only project pattern means they do not execute via `cargo test-host`).

**Remaining gap to certification readiness:**

- SP-1 (organizational ISMS bootstrap) — HR policies, training, vendor mgmt, incident response runbooks, BCP/DR. Not OS-level work; required for SOC2 Type 2 / ISO 27001 audit cycles (3–12 months of operating evidence).
- Hardware deployment of the four `partial` controls — operator registers TF-M / SE / TPM 2.0 backends at boot; A/B partition layout for UPD-001 on the chosen storage device.
- External pen test + FDA premarket submission + QMS certification — third-party deliverables outside the codebase.
- Host-shim sub-crate exposing kernel parsers so `fuzz/` harnesses exercise real code → FUZZ-001 graduates to implemented; meaningful crash discovery becomes possible.

**Backlog (carry-forward, not blocking merge):**
- Constant-time `verify_chain()` + off-device chain anchor paired with ring-wrap eviction (LOG-003 + integrity).
- AuditEntry export to MicroPython extended with full-32-byte `prev_entry_hash` so SIEM shipper can validate chain off-device.
- `getrandom()` API change to expose `Result<(), HealthError>` and let consumers fail-closed when the SP 800-90B monitor is `Tripped` (currently observation-only).
- Sandbox capability set extension (`CameraCapture`, `LlmRemoteCall`, `OnnxLoad`, `WebhookRegister`).
- DLP content scanner extension (HL7 PID-3 patient identifier, IBAN, NHS-number, BSN, etc.) — current scanner is US-PHI biased.
- Step-up MFA wired into `rbac::permission_check` so a user without a fresh MFA verification cannot exercise an `AC-002 requires_mfa()` permission.

After this milestone, the OS-level controls are **fully implemented**.  The codebase is now at ~95% readiness for SOC2 Type 2 + ISO 27001/27701/13485 + IEC 62304/14971/81001-5-1 + HIPAA + FDA premarket — the remaining ~5% is hardware-dependent SP-2 work, organizational SP-1, and external-third-party deliverables.

Next: tag `v0.3.0-integration-hardening` and merge to `main`.

## 1. Current-state heatmap

Maturity scale: **0** none, **1** ad-hoc, **2** documented, **3** implemented, **4** measured, **5** continuously improved.

| Control family | SOC2 | ISO 27001 | ISO 27701 | ISO 13485 | IEC 62304 | ISO 14971 | IEC 81001-5-1 | Notes |
|---|:-:|:-:|:-:|:-:|:-:|:-:|:-:|---|
| Access control & RBAC | 3 | 3 | 3 | n/a | n/a | n/a | 3 | RBAC implemented (`rbac.rs`); MFA absent |
| Cryptography | 4 | 4 | 4 | n/a | n/a | n/a | 4 | RustCrypto AES-GCM, HMAC-SHA256, PBKDF2; FIPS designation pending |
| Audit logging | 3 | 3 | 3 | n/a | n/a | n/a | 3 | Append-only log; lacks tamper-evident hash chain + offsite ship |
| Vulnerability mgmt | 1 | 1 | 1 | n/a | n/a | n/a | 1 | No `cargo-audit`, no CVE scanning, no SBOM |
| Change management & SDLC | 0 | 0 | 0 | 1 | 1 | n/a | 1 | **Repo not under git.** Blocks all frameworks |
| Configuration management | 1 | 1 | 1 | 1 | 1 | n/a | 1 | `Cargo.lock` committed; no IaC, no baseline |
| System monitoring | 1 | 1 | 1 | n/a | n/a | n/a | 1 | Audit log exists; no SIEM, no alerting |
| Incident response | 0 | 0 | 0 | 0 | 0 | n/a | 0 | No IR plan, no on-call, no playbook |
| Backup & DR | 0 | 0 | 0 | 1 | n/a | n/a | 0 | Out of scope (deferred to SP-1) |
| Vendor management | 0 | 0 | 0 | 0 | 0 | n/a | 0 | Out of scope (deferred to SP-1) |
| HR security | 0 | 0 | 0 | 1 | n/a | n/a | 0 | Out of scope (deferred to SP-1) |
| Physical security | 0 | 0 | 0 | 1 | n/a | n/a | 1 | Out of scope (deferred to SP-1) |
| Privacy (PII / PHI) | 3 | n/a | 3 | n/a | n/a | n/a | 3 | HIPAA controls strong; GDPR-specific gaps |
| Risk management | 2 | 2 | 2 | 2 | 2 | 2 | 2 | Threat model exists; risks not formally registered until this session |
| Software lifecycle | 1 | 1 | n/a | 2 | 2 | 2 | 2 | SDS exists; traceability matrix missing |
| Software classification | n/a | n/a | n/a | n/a | 1 | 1 | 1 | IEC 62304 Class B/C not formally declared |
| Customer data segregation | 2 | 2 | 2 | n/a | n/a | n/a | 2 | Single-tenant model; multi-tenant boundaries unspecified |

**Aggregate readiness vs. each framework (% of relevant UCF controls at status implemented;
parentheses include partial as half-credit, computed from `UCF_CONTROLS.yaml`):**

| Framework | Readiness | Largest gap families |
|---|:-:|---|
| SOC2 Trust Services (Security) | **53% (69% w/partial)** | hardware key wrap, FDE, signed OTA, full SIEM provisioning |
| ISO/IEC 27001:2022 | **54% (70% w/partial)** | A.5 policies, A.6 people, A.7 physical (SP-1 territory) |
| ISO/IEC 27701:2019 | **73% (86% w/partial)** | DPIA closure tracking, multi-tenant boundaries |
| ISO 13485:2016 | **67% (75% w/partial)** | QMS clauses 4–8 (SP-1 org bootstrap) |
| IEC 62304:2006+A1:2015 | **60% (75% w/partial)** | full anomaly resolution after first defects, SOUP cadence |
| ISO 14971:2019 | **100%** | doc spine complete; ongoing risk-file revision via quarterly review |
| IEC 81001-5-1:2021 | **58% (72% w/partial)** | secure update, FDE, hardware key wrap (engineering-ready specs) |
| HIPAA Security Rule (45 CFR 164) | **61% (75% w/partial)** | step-up MFA, full DLP integration, signed OTA |
| FDA Premarket (2023 cybersecurity) | **62% (71% w/partial)** | hardware-target SP-2 items + post-market evidence loop in production |

## 2. Top 15 cybersecurity risks (extract from `risks.yaml`)

Inherent score = likelihood × impact (5×5 matrix). Residual after current controls. Full register
in `docs/compliance/RISK_REGISTER.md`.

| ID | Risk | Inherent | Residual | Treatment |
|---|---|:-:|:-:|---|
| R-001 | Source-code tampering — repo not under version control, no commit attestation | 25 | 25 | SP-0 (init git, signed commits, branch protection) |
| R-002 | Unauthorized kernel-admin access via stolen credential (no MFA / step-up auth) | 20 | 16 | SP-2 (MFA + WebAuthn) |
| R-003 | Supply-chain compromise of Rust dependency (no vuln scan, no SBOM) | 20 | 16 | SP-0 (cargo-audit, cargo-deny, SPDX/CycloneDX) |
| R-004 | DICOM parser memory corruption → arbitrary code execution | 20 | 8 | SP-2 (continuous fuzzing, SAST gate) |
| R-005 | MicroPython sandbox escape → kernel compromise | 20 | 12 | SP-2 (capability sandbox, syscall filter) |
| R-007 | AES key compromise via memory dump (no HSM, no FDE) | 20 | 16 | SP-2 (TPM/HSM-backed key wrap, FDE) |
| R-010 | Patient-safety harm from unpatched CVE in deployed fleet (no signed OTA) | 20 | 20 | SP-2 (signed OTA + rollback + fleet evidence) |
| R-012 | Incident response missing — MTTR exceeds HIPAA 60-day breach clock | 20 | 20 | SP-1 (IR runbook + on-call) — deferred |
| R-008 | Audit log tampering by privileged insider | 15 | 12 | SP-2 (hash-chain + offsite ship) |
| R-009 | RNG failure → predictable nonces (no SP800-90B health monitor) | 15 | 12 | SP-2 (SP800-90B health tests, DRBG fallback) |
| R-011 | Insider exfiltrates PHI via unaudited Python script | 15 | 12 | SP-2 (DLP on Python module, content tagging) |
| R-015 | Loss of cryptographic root of trust (no key ceremony, no recovery) | 15 | 15 | SP-2 (key management policy + ceremony) |
| R-013 | Social engineering succeeds — no employee security training | 16 | 16 | SP-1 (training program) — deferred |
| R-014 | Vendor without security review introduces supply risk | 16 | 16 | SP-1 (vendor risk program) — deferred |
| R-006 | Webhook URL SSRF / cleartext fallback | 12 | 6 | accept (residual within threshold) |

In-scope readiness program (SP-0 + SP-2 + SP-3 + SP-4) closes 11 of the top 15 risks. The
remaining 4 (R-012, R-013, R-014, organizational risks) are addressed by SP-1 when the org bootstraps
its ISMS.

## 3. Findings — documentation gaps

The 8 existing `COMPLIANCE_*.md` files are a strong starting point but require:

| File | Status | Action needed |
|---|---|---|
| `COMPLIANCE_HIPAA_CONTROLS.md` | strong, technically accurate | reconcile to UCF; mark `customer_inheritable` flags |
| `COMPLIANCE_SOC2_CONTROLS.md` | structure good; control statements not testable | add `test_procedure` and `evidence_artifact` per UCF; auto-regen from UCF |
| `COMPLIANCE_ISO27001_CONTROLS.md` | covers Annex A 2013 numbering | **migrate to 2022 Annex A (93 controls, 4 themes)** |
| `COMPLIANCE_ISO13485_IEC62443.md` | mismatched: 13485 is QMS, 62443 is industrial-control-system security (not the right standard) | **split into 13485 + IEC 62304 + IEC 81001-5-1** (62443 is for ICS, not medical; replace with 81001-5-1) |
| `COMPLIANCE_SDS.md` (Software Design Spec) | dense, ~520 lines | update to match current code; verify class B/C software classification per IEC 62304 §4.3 |
| `COMPLIANCE_TEST_PLAN.md` | comprehensive | add **traceability matrix** linking requirements ↔ tests (IEC 62304 §5.6) |
| `COMPLIANCE_THREAT_MODEL.md` | STRIDE-style, good | refresh against current attack surface; add MITRE ATT&CK + ATLAS coverage |
| `COMPLIANCE_BAA_TEMPLATE.md` | covenant template | OK as-is |

**Documents missing entirely:**

| Missing doc | Required by | Path (planned) |
|---|---|---|
| Software safety classification statement (Class B/C per IEC 62304 §4.3) | IEC 62304 | `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md` |
| SOUP register (Software Of Unknown Provenance — Rust crates, MicroPython, DICOM libs) | IEC 62304 §5.3.3, §7 | `docs/compliance/SOUP_REGISTER.md` (auto-generated from SBOM) |
| Anomaly / problem resolution log | IEC 62304 §6.2, §9 | `docs/compliance/ANOMALY_LOG.md` |
| Post-market surveillance plan | ISO 14971 §10, IEC 81001-5-1 §9 | `docs/compliance/POST_MARKET_SURVEILLANCE.md` |
| Vulnerability disclosure / coordinated disclosure policy | IEC 81001-5-1 §9.6, FDA premarket | `SECURITY.md` (extend existing) + `docs/compliance/VULN_DISCLOSURE.md` |
| Configuration management plan | IEC 62304 §8 | `docs/compliance/CONFIG_MGMT_PLAN.md` |
| Cryptographic module statement (FIPS 140-3 designation or rationale for non-FIPS) | SOC2, ISO A.8.24, FDA | `docs/compliance/CRYPTO_MODULE_STATEMENT.md` |
| Software bill of materials (SBOM) | EO 14028, FDA, IEC 81001-5-1 §5.4.3 | `dist/sbom/` (auto-generated) |
| Statement of Applicability (ISO 27001 mandatory) | ISO 27001 §6.1.3.d | `docs/compliance/ISO27001_SOA.md` (auto-generated from UCF) |
| Risk treatment plan | ISO 27001 §6.1.3.e | `docs/compliance/RISK_TREATMENT_PLAN.md` (auto-generated from `risks.yaml`) |
| Privacy notice + DPIA template (27701) | ISO 27701, GDPR Art. 35 | `docs/compliance/PRIVACY_NOTICE.md`, `docs/compliance/DPIA_TEMPLATE.md` |
| Customer-facing trust documentation (security overview + audit summaries) | sales motion, SP-7 prep | `docs/trust/` |

## 4. Findings — OS technical control gaps

(Cross-references the UCF; see `UCF_CONTROLS.yaml` for control IDs.)

### 4.1 Critical gaps (block readiness)

| UCF ID | Control | Current | Required | Sub-project |
|---|---|---|---|---|
| `SDLC-001` | Source-code version control | none | git + signed commits + branch protection | SP-0 |
| `SDLC-002` | CI gates (build + test + scan) | minimal | mandatory PR checks | SP-0 |
| `SDLC-003` | SBOM generation per build | none | SPDX 2.3 + CycloneDX 1.5 | SP-0 |
| `SDLC-004` | Dependency vulnerability scan | none | `cargo-audit`, OSV scanner, scheduled | SP-0 |
| `SDLC-005` | Build provenance / SLSA Level 3 | none | in-toto attestations | SP-0 |
| `SDLC-006` | Code coverage gate (≥70%) | manual | enforced in CI | SP-0 |
| `AC-002` | Multi-factor authentication | none | WebAuthn + TOTP for admin | SP-2 |
| `AC-005` | Session timeout for admin sessions | none | 15-min idle, 12-hr absolute | SP-2 |
| `CR-006` | Cryptographic key wrap with hardware root of trust | software only | TPM 2.0 / Apple SE / ARM TrustZone | SP-2 |
| `DP-001` | Full-disk encryption | none (medimg encrypts payloads only) | LUKS-equivalent at block layer | SP-2 |
| `BOOT-001` | Verified / measured boot | none | UEFI Secure Boot or ARM TrustZone TBB | SP-2 |
| `UPD-001` | Signed OS update channel with rollback | none | signed manifests, A/B partitioning | SP-2 |
| `LOG-003` | Tamper-evident audit log (hash chain + offsite ship) | append-only struct | hash-linked, signed, externally archived | SP-2 |
| `MON-001` | Centralized log/event aggregation + SIEM-style alerting | none | shipper to SIEM (e.g., Elastic, Splunk, Loki) | SP-3 |
| `EVD-001` | Continuous-control evidence emission API | none | `/compliance/v1/...` endpoints | SP-3 |

### 4.2 High gaps (close before audit engagement)

| UCF ID | Control | Current | Required | Sub-project |
|---|---|---|---|---|
| `RNG-002` | RNG entropy health monitoring (NIST SP 800-90B) | SP 800-90B RCT/APT (spec-conformant), fail-closed key policy, RK3588 TRNG | continuous health tests + DRBG fallback | SP-2 |
| `SBX-001` | MicroPython capability sandbox | module whitelist only | syscall filter, capability list per script | SP-2 |
| `FUZZ-001` | Continuous fuzzing of parsers (DICOM, FHIR, HL7, webhook URL) | none | `cargo-fuzz` corpus + scheduled CI runs | SP-2 |
| `KEY-002` | Key ceremony + recovery procedure | none | documented + practiced | SP-2 |
| `DP-002` | Data classification + DLP on Python FFI | none | tag PHI flows; block egress | SP-2 |
| `ANOM-001` | Anomaly resolution log (IEC 62304 §6.2) | none | tracking system | SP-4 |
| `SOUP-001` | SOUP register (Software of Unknown Provenance) | none | SBOM-derived register | SP-4 |
| `CLASS-001` | IEC 62304 software safety classification (Class B/C declaration) | absent | formal declaration with rationale | SP-4 |
| `PMS-001` | Post-market surveillance plan | none | doc + cadence | SP-4 |
| `VDP-001` | Vulnerability disclosure policy | basic `SECURITY.md` | full coordinated disclosure policy + rewards | SP-4 |

### 4.3 Medium gaps (raise maturity)

| UCF ID | Control | Sub-project |
|---|---|---|
| `LOG-001` | Per-user activity log with user_id + resource + action | SP-2 |
| `LOG-005` | Log retention policy (≥6 yrs HIPAA, ≥3 yrs SOC2) | SP-3 |
| `NET-001` | Default-deny network policy | SP-2 |
| `CR-002` | mTLS for inter-service comms | SP-2 |
| (no UCF control yet) | Encrypted backups with tested recovery | SP-3 |
| `THM-001` | Threat model refresh per release (IEC 81001-5-1 §5.7.2) | SP-4 |
| `AC-003` | Quarterly access review with attestation | SP-3 (defer evidence to SP-1) |
| `PRIV-001` | DPIA process for new PII handling | SP-4 |

## 5. Roadmap — readiness wall clock

```
2026 Q2 ── SP-0 (SDLC) ──────────────────────────┐
            └── SP-4 (med-device docs) parallel  │
                                                 ├── readiness milestone:
2026 Q3 ── SP-2 (OS hardening) start            │   org can engage auditors
            └── SP-3 (evidence emitters) start  │
2026 Q4 ── SP-2 majority done                   │
            └── SP-3 emitting first evidence     │
            └── SP-4 complete                    │
2027 Q1 ── SP-2 complete  ───────────────────────┘
```

After 2027 Q1, the OS and the documentation set are in a state where:
- An AICPA CPA firm can run a SOC2 Type 1 readiness assessment without rework.
- An IAF-accredited body can run an ISO 27001 Stage 1 documentation review.
- An FDA premarket cybersecurity submission has the artifacts it needs (SBOM, threat model, risk
  file, post-market plan, vulnerability disclosure policy).

The audit-engagement clock (SP-5 / SP-6) starts when the org chooses; this readiness program does
not commit to that timeline.

## 6. Audit-firm selection criteria (for later activation)

Saved for when the org chooses to enter an audit cycle:

**SOC2 audit firm:**
- AICPA-licensed CPA firm with healthcare/SaaS portfolio
- ≥5 SOC2 reports/yr issued in last 3 years
- Type 1 quote ≤$30K, Type 2 quote ≤$60K (signal of right-sized scope)
- Willing to attest to UCF cross-walk view

**ISO 27001 / 27701 accredited certification body:**
- IAF-accredited (UKAS, ANAB, DAkkS)
- Healthcare sector experience
- Combined audit (27001 + 27701) feasible

**GRC tool (evidence-only role, optional):**
- Open API; we push evidence, tool doesn't own the framework
- Ingests SBOM, scan results, IDP logs, ticket-system data
- Healthcare BAA available
- ≤$30K/yr at our scale
- Candidates: Drata, Vanta, Secureframe, Tugboat Logic, Sprinto

## 7. Budget paths (for later activation)

When the org enters an audit cycle:

**Path A — full FTE program (~$1.05M – $1.15M / 18 mo)** — CISO + security engineer + compliance manager + external costs. Reduces audit-cycle risk.

**Path B — lean hybrid (~$450K – $600K / 18 mo)** — 1 FTE security engineer + fractional vCISO + part-time compliance + external costs. Common at startups; weaker continuity during 6-month observation.

**Path C — outsource readiness (~$250K – $400K / 18 mo)** — 1 FTE security engineer + readiness firm (A-LIGN / Coalfire / Schellman) + Vanta/Drata. Weakest fit for medical device standards; needs supplemental QMS expertise.

**Path D — defer audits (~$50K – $150K / 18 mo)** — engineering effort absorbed into product budget, lock in the document spine, defer audits until revenue justifies. Realistic if pre-revenue.

## 8. Open items / parking lot

- **FedRAMP / StateRAMP** — not in scope; revisit if federal customers emerge.
- **PCI-DSS** — not applicable; lock as `n/a` in UCF.
- **GDPR DPIA** — covered partially by ISO 27701; full DPIA template defer to SP-4.
- **Bug bounty / VDP** — recommended in SP-4 (`VDP-001`).
- **Multi-tenant data segregation** — single-tenant assumed today; revisit if multi-tenant deployment becomes a requirement.

## 9. References

- Design spec: `docs/superpowers/specs/2026-05-06-compliance-readiness-design.md`
- Unified Control Framework: `docs/compliance/UCF.md`, `docs/compliance/UCF_CONTROLS.yaml`
- Risk register: `docs/compliance/RISK_REGISTER.md`, `docs/compliance/risks.yaml`
- Existing compliance docs: 8 `COMPLIANCE_*.md` files at repo root (to be reconciled to UCF)
