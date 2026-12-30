# ISO/IEC 27001:2022 — Control Cross-Walk

> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**

| UCF id | Title | Citations | Status | Evidence |
|---|---|---|---|---|
| `SDLC-001` | Source code under version control with branch protection | A.8.32, A.5.37 | partial | `Branch protection config (screenshot or API export)`<br>`Repo audit log: PR merges with reviewer + signature`<br>`Sample commit signature verification` |
| `SDLC-002` | Pull request review with mandatory status checks | A.8.32, A.8.28 | partial | `.github/workflows/ci.yml`<br>`Sample CI run output for last 10 merges`<br>`Branch protection rule export` |
| `SDLC-003` | Software Bill of Materials (SBOM) generated per build | A.8.30, A.8.8 | partial | `dist/sbom/*/spdx.json`<br>`dist/sbom/*/cyclonedx.json` |
| `SDLC-004` | Continuous dependency vulnerability scanning | A.8.8, A.8.30 | implemented | `Last 30 days of scan results`<br>`Open issues tagged compliance/cve with SLA timestamp` |
| `SDLC-005` | Build provenance and signed artifacts (SLSA Level 3) | A.8.30 | partial | `Signed artifacts in dist/`<br>`in-toto provenance documents`<br>`Public verification key` |
| `SDLC-007` | Secret scanning with push protection | A.8.24, A.5.10 | implemented | `.gitleaks.toml`<br>`Push protection settings export`<br>`Last 90 days of secret scan results` |
| `AC-001` | Role-based access control (RBAC) for all privileged operations | A.5.15, A.5.18, A.8.2, A.8.3 | partial | `src/kernel/rbac.rs`<br>`src/kernel/security_config.rs`<br>`AUDIT_LOG sample showing denied access events` |
| `AC-002` | Multi-factor authentication for privileged accounts | A.5.17, A.8.5 | partial | `src/kernel/auth/mfa.rs`<br>`src/kernel/auth/step_up.rs`<br>`AUDIT_LOG filter action=MfaEnroll, MfaVerify, StepUpGranted, MfaLockout` |
| `AC-003` | Privileged access provisioning + quarterly review | A.5.16, A.5.18 | implemented | `Quarterly access review attestation reports`<br>`User add/remove audit log` |
| `AC-005` | Session timeout for admin sessions | A.8.5 | implemented | `src/kernel/auth/session.rs`<br>`tests/real_modules.rs (mounts src/kernel/auth; kernel_auth::session::tests)` |
| `CR-001` | Encryption at rest using AES-256-GCM | A.8.24 | partial | `src/kernel/crypto.rs`<br>`Cargo.toml aes-gcm version`<br>`tests/real_modules.rs (crypto_real_tests: FIPS 180-4 / RFC 4231 known answers)` |
| `CR-002` | Encryption in transit using TLS 1.3 | A.8.24, A.8.20 | implemented | `src/kernel/webhook.rs`<br>`TLS handshake log samples` |
| `CR-003` | HMAC-SHA256 for message authentication | A.8.24 | implemented | `src/kernel/crypto.rs`<br>`src/kernel/crypto.rs #[cfg(test)] test_hmac_sha256_* (run via tests/real_modules.rs, CI job test)`<br>`tests/real_modules.rs crypto_real_tests::hmac_sha256_rfc4231_case2` |
| `CR-004` | PBKDF2-HMAC-SHA256 password derivation | A.8.24, A.5.17 | implemented | `src/kernel/crypto.rs`<br>`src/kernel/crypto.rs #[cfg(test)] test_derive_key_* (run via tests/real_modules.rs, CI job test)` |
| `CR-006` | Key wrap with hardware root of trust | A.8.24 | partial | `src/kernel/keystore.rs`<br>`Key ceremony record (KEY-002)` |
| `KEY-002` | Key ceremony and recovery procedure | A.8.24, A.5.30 | partial | `docs/compliance/KEY_CEREMONY.md`<br>`Most-recent ceremony attestation (signed)`<br>`Recovery rehearsal report` |
| `CR-007` | Cryptographic module statement (FIPS 140-3 designation or rationale) | A.8.24 | implemented | `docs/compliance/CRYPTO_MODULE_STATEMENT.md`<br>`Cargo.toml crypto dependencies` |
| `RNG-001` | Cryptographically secure RNG seeded from hardware entropy | A.8.24 | partial | `src/kernel/rng/mod.rs`<br>`src/drivers/trng_rk3588.rs`<br>`tests/kernel_unit_tests.rs` |
| `RNG-002` | NIST SP 800-90B continuous health tests, fail-closed for long-term keys | A.8.24 | partial | `src/kernel/rng/health.rs` |
| `RNG-003` | Cryptographic power-on known-answer self-tests | A.8.24 | partial | `src/kernel/crypto_kat.rs`<br>`tests/kernel_unit_tests.rs crypto_kat_tests` |
| `BOOT-001` | Verified / measured boot with attestation | A.8.5, A.8.30 | partial | `Bootloader signature verification logs`<br>`TPM quote samples` |
| `UPD-001` | Signed OS update channel with rollback | A.8.8, A.8.32 | partial | `Update manifest format spec`<br>`A/B partition layout doc`<br>`Fleet update attestation API` |
| `LOG-001` | Comprehensive audit logging of security-relevant events | A.8.15, A.8.16 | partial | `src/kernel/audit.rs`<br>`AUDIT_LOG sample (1000 entries)` |
| `LOG-003` | Tamper-evident audit log with hash chain + offsite ship | A.8.15 | partial | `Hash chain verification report (last 30 days)`<br>`Offsite ship logs` |
| `LOG-005` | Log retention meeting regulatory minima | A.5.33, A.8.15 | partial | `Storage lifecycle policy`<br>`Sample log retrieval from >6mo back` |
| `TIME-001` | Trusted, monitored wall-clock time for audit records, protocol timestamps and auth timers | A.8.17, A.8.15 | partial | `src/kernel/wallclock.rs`<br>`src/kernel/time_service.rs`<br>`src/kernel/time_policy.rs` |
| `MON-001` | Centralized log aggregation + SIEM-style alerting | A.8.15, A.8.16 | partial | `SIEM alert rule export`<br>`Last 30 days of fired alerts` |
| `AVL-002` | Redundancy group — one owner of the outputs across several devices | A.8.14 | partial | `.state/group-serial-*.log and .state/group-dual-*.log (QEMU transcripts)`<br>`tools/nxgroup.py report output for the shipped declaration` |
| `SBX-001` | MicroPython capability sandbox | A.8.22, A.8.31 | partial | `src/kernel/sandbox/capability.rs`<br>`src/kernel/sandbox/manifest.rs`<br>`Sandbox escape test suite` |
| `SBX-002` | NPU DMA isolation behind the IOMMU (deny-by-default device address space) | A.8.22 | partial | `src/kernel/iommu.rs`<br>`src/drivers/rknpu/isolation.rs`<br>`tests/kernel_unit_tests.rs` |
| `HWB-001` | Hardware bus (I2C/SPI) access gating for apps, operators and agents | A.8.3, A.8.32 | partial | `src/kernel/hw_bus_policy.rs`<br>`tools/qemu_harness/scenarios/hw_bus.py`<br>`tests/kernel_unit_tests.rs` |
| `USB-001` | USB recording export to a PC (MTP, sign-in gated, encrypted, per-file audit) | A.8.12, A.8.24 | partial | `src/kernel/usb_export.rs`<br>`tools/qemu_harness/scenarios/usb_mtp.py`<br>`tests/fixtures/zip_aes/hello.zip` |
| `DP-001` | Full-disk encryption at block layer | A.8.24, A.5.10 | partial | `FDE configuration`<br>`Cold-boot attack test report` |
| `DP-002` | Data classification + DLP on Python FFI | A.5.12, A.5.13, A.5.14, A.8.10 | partial | `src/kernel/python.rs DLP checks`<br>`DLP test suite` |
| `NET-001` | Default-deny network policy with explicit allow | A.8.20, A.8.22, A.8.23 | partial | `Network policy manifest`<br>`Block log samples` |
| `PRIV-001` | Data Protection Impact Assessment process | A.5.34 | implemented | `docs/compliance/DPIA_TEMPLATE.md`<br>`Worked example DPIA-2026-001 inside docs/compliance/DPIA_TEMPLATE.md` |
| `VDP-001` | Coordinated vulnerability disclosure policy | A.8.30, A.5.5 | implemented | `SECURITY.md`<br>`docs/compliance/VULN_DISCLOSURE.md`<br>`Disclosure intake log` |
| `THM-001` | Threat model refreshed per release | A.5.7 | partial | `docs/compliance/THREAT_MODEL.md`<br>`Per-release threat-model deltas` |
| `RM-001` | ISO/IEC 27005 information security risk register with treatment | 6.1.2, 6.1.3, 8.2, 8.3 | implemented | `docs/compliance/risks.yaml`<br>`docs/compliance/RISK_REGISTER.md`<br>`Risk treatment closure tracker` |
| `EVD-001` | Continuous-control evidence emission API | 9.1, 9.2 | partial | `src/kernel/compliance/collector.rs`<br>`src/kernel/compliance/runtime.rs`<br>`Sample evidence packs` |
| `EVD-002` | Customer-inheritance attestation generator | A.5.31 | gap | `Attestation pack format spec`<br>`Sample attestation pack` |
| `AC-006` | Certificate service tenant isolation, RBAC and two-person approval | A.5.15, A.5.18, A.8.2, A.8.3, A.8.5 | partial | `server/certsvc/tests/auth_rbac.rs`<br>`server/certsvc/tests/issuance.rs`<br>`server/certsvc/tests/audit.rs` |
| `CR-008` | Certificate service key custody and hybrid bundle signing | A.8.24, A.5.17 | partial | `server/certsvc/src/signer.rs`<br>`server/certsvc/tests/bundles.rs`<br>`server/certsvc/tests/issuance.rs` |
| `LOG-006` | Certificate service per-tenant hash-chained audit with CSV export | A.8.15, A.8.32 | partial | `server/certsvc/src/audit.rs`<br>`server/certsvc/tests/audit.rs`<br>`server/certsvc/tests/bundles.rs` |
| `CR-009` | Board trust-bundle online check-in (pinned mTLS) and renewed identity adoption | A.5.17, A.8.15, A.8.20, A.8.24 | partial | `tools/qemu_harness/scenarios/cert_sync.py`<br>`tests/real_modules.rs`<br>`tests/tls_client_certverify.rs` |
| `AC-007` | Zero-trust client authorization from the signed trust bundle | A.5.15, A.8.3, A.8.5 | partial | `tools/qemu_harness/scenarios/cert_bundle.py`<br>`tests/real_modules.rs`<br>`server/certsvc/tests/zt_clients.rs` |
| `AC-014` | Medical listener reply policy and script access to listener messages | A.5.15, A.8.3, A.8.15 | partial | `tests/medical_gui_tests.rs`<br>`tools/medical_test_env/medstream_e2e.py`<br>`docs/superpowers/specs/2026-12-06-medical-stream-python-design.md` |
| `AC-015` | Remote read of kept patient data over FHIR | A.5.15, A.8.3, A.8.15 | partial | `tests/kernel_unit_tests.rs`<br>`tests/medical_gui_tests.rs`<br>`tools/medical_test_env/clients.py` |
| `AC-016` | Read-only access to a hospital's FHIR and HL7 servers | A.5.15, A.8.3, A.8.15, A.8.24 | partial | `tests/kernel_unit_tests.rs`<br>`tests/tls_client_certverify.rs`<br>`tools/qemu_harness/scenarios/medical_remote.py` |
| `AC-017` | Access tokens from the hospital's SMART server on remote patient reads | A.5.15, A.8.3, A.8.15, A.8.24 | partial | `tests/smart_rs_tests.rs`<br>`tools/medical_test_env/smart_e2e.py`<br>`tools/fhir_check/keycloak.py` |
| `AC-018` | Controlled release of measurements to a hospital's EHR | A.5.15, A.8.3, A.8.15, A.8.24 | partial | `tests/kernel_unit_tests.rs`<br>`tools/qemu_harness/scenarios/medical_send.py`<br>`tools/qemu_harness/scenarios/medical_send_fhir.py` |
| `AC-019` | An Admin approves an app or the agent for patient records and EHR sends | A.5.15, A.5.18, A.8.3, A.8.15 | partial | `tests/kernel_unit_tests.rs`<br>`tools/qemu_harness/scenarios/app_identity.py`<br>`tools/qemu_harness/scenarios/app_records.py` |
| `AC-020` | Signed management profiles, approved by a second person, control unattended devices | A.5.15, A.8.9, A.8.15, A.8.32 | partial | `crates/nxmdm/tests/rules.rs`<br>`server/certsvc/tests/mdm_admin.rs`<br>`tools/qemu_harness/scenarios/mdm.py` |
| `AC-021` | A signed policy decides which Bluetooth sensors a device may use | A.5.15, A.8.9, A.8.32 | partial | `crates/nxmdm/tests/rules.rs`<br>`crates/nxbt/tests/stack.rs`<br>`tools/qemu_harness/scenarios/bt_policy.py` |
| `CR-010` | Client revocation propagation from certsvc to the board listeners | A.5.18, A.8.20 | partial | `tools/qemu_harness/scenarios/cert_bundle.py`<br>`server/certsvc/tests/zt_clients.rs`<br>`server/certsvc/tests/bundles.rs` |
| `LOG-007` | Interaction log for model and external exchanges (metadata only) | A.8.15, A.8.16 | partial | `src/kernel/interaction_log.rs`<br>`src/kernel/interaction_svc.rs`<br>`src/kernel/interaction_backup.rs` |
| `LOG-008` | Check and record of agent plans against the device state | A.8.15, A.8.32 | partial | `src/kernel/world_state.rs`<br>`tests/world_model_tests.rs`<br>`tools/qemu_harness/scenarios/agent_world.py` |
| `DP-003` | Source-image integrity — overlays only, never changed pixels | A.8.24 | partial | `.state/source-integrity-serial.log (QEMU transcript)` |
