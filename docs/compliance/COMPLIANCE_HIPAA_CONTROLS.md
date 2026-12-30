# HIPAA — Control Cross-Walk

> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**

| UCF id | Title | Citations | Status | Evidence |
|---|---|---|---|---|
| `SDLC-001` | Source code under version control with branch protection | 164.312(c)(1) | partial | `Branch protection config (screenshot or API export)`<br>`Repo audit log: PR merges with reviewer + signature`<br>`Sample commit signature verification` |
| `AC-001` | Role-based access control (RBAC) for all privileged operations | 164.308(a)(3), 164.308(a)(4), 164.312(a)(1) | partial | `src/kernel/rbac.rs`<br>`src/kernel/security_config.rs`<br>`AUDIT_LOG sample showing denied access events` |
| `AC-002` | Multi-factor authentication for privileged accounts | 164.312(d) | partial | `src/kernel/auth/mfa.rs`<br>`src/kernel/auth/step_up.rs`<br>`AUDIT_LOG filter action=MfaEnroll, MfaVerify, StepUpGranted, MfaLockout` |
| `AC-003` | Privileged access provisioning + quarterly review | 164.308(a)(4)(ii)(B), 164.308(a)(4)(ii)(C) | implemented | `Quarterly access review attestation reports`<br>`User add/remove audit log` |
| `AC-005` | Session timeout for admin sessions | 164.312(a)(2)(iii) | implemented | `src/kernel/auth/session.rs`<br>`tests/real_modules.rs (mounts src/kernel/auth; kernel_auth::session::tests)` |
| `CR-001` | Encryption at rest using AES-256-GCM | 164.312(a)(2)(iv), 164.312(e)(2)(ii) | partial | `src/kernel/crypto.rs`<br>`Cargo.toml aes-gcm version`<br>`tests/real_modules.rs (crypto_real_tests: FIPS 180-4 / RFC 4231 known answers)` |
| `CR-002` | Encryption in transit using TLS 1.3 | 164.312(e)(1) | implemented | `src/kernel/webhook.rs`<br>`TLS handshake log samples` |
| `CR-003` | HMAC-SHA256 for message authentication | 164.312(c)(1) | implemented | `src/kernel/crypto.rs`<br>`src/kernel/crypto.rs #[cfg(test)] test_hmac_sha256_* (run via tests/real_modules.rs, CI job test)`<br>`tests/real_modules.rs crypto_real_tests::hmac_sha256_rfc4231_case2` |
| `CR-004` | PBKDF2-HMAC-SHA256 password derivation | 164.312(d) | implemented | `src/kernel/crypto.rs`<br>`src/kernel/crypto.rs #[cfg(test)] test_derive_key_* (run via tests/real_modules.rs, CI job test)` |
| `KEY-002` | Key ceremony and recovery procedure | 164.308(a)(7) | partial | `docs/compliance/KEY_CEREMONY.md`<br>`Most-recent ceremony attestation (signed)`<br>`Recovery rehearsal report` |
| `UPD-001` | Signed OS update channel with rollback | 164.308(a)(5)(ii)(B) | partial | `Update manifest format spec`<br>`A/B partition layout doc`<br>`Fleet update attestation API` |
| `LOG-001` | Comprehensive audit logging of security-relevant events | 164.312(b) | partial | `src/kernel/audit.rs`<br>`AUDIT_LOG sample (1000 entries)` |
| `LOG-003` | Tamper-evident audit log with hash chain + offsite ship | 164.312(c)(1) | partial | `Hash chain verification report (last 30 days)`<br>`Offsite ship logs` |
| `LOG-005` | Log retention meeting regulatory minima | 164.530(j)(2) | partial | `Storage lifecycle policy`<br>`Sample log retrieval from >6mo back` |
| `TIME-001` | Trusted, monitored wall-clock time for audit records, protocol timestamps and auth timers | 164.312(b) | partial | `src/kernel/wallclock.rs`<br>`src/kernel/time_service.rs`<br>`src/kernel/time_policy.rs` |
| `MON-001` | Centralized log aggregation + SIEM-style alerting | 164.308(a)(1)(ii)(D) | partial | `SIEM alert rule export`<br>`Last 30 days of fired alerts` |
| `SBX-002` | NPU DMA isolation behind the IOMMU (deny-by-default device address space) | 164.312(a)(1) | partial | `src/kernel/iommu.rs`<br>`src/drivers/rknpu/isolation.rs`<br>`tests/kernel_unit_tests.rs` |
| `HWB-001` | Hardware bus (I2C/SPI) access gating for apps, operators and agents | 164.312(a)(1) | partial | `src/kernel/hw_bus_policy.rs`<br>`tools/qemu_harness/scenarios/hw_bus.py`<br>`tests/kernel_unit_tests.rs` |
| `USB-001` | USB recording export to a PC (MTP, sign-in gated, encrypted, per-file audit) | 164.312(a)(1), 164.312(a)(2)(iii), 164.312(a)(2)(iv), 164.312(b), 164.312(c)(1), 164.312(d), 164.312(e)(1) | partial | `src/kernel/usb_export.rs`<br>`tools/qemu_harness/scenarios/usb_mtp.py`<br>`tests/fixtures/zip_aes/hello.zip` |
| `DP-001` | Full-disk encryption at block layer | 164.312(a)(2)(iv) | partial | `FDE configuration`<br>`Cold-boot attack test report` |
| `DP-002` | Data classification + DLP on Python FFI | 164.312(a)(1), 164.312(c)(2) | partial | `src/kernel/python.rs DLP checks`<br>`DLP test suite` |
| `PRIV-002` | Privacy notice + data subject rights handling | 164.520, 164.524, 164.526 | implemented | `Privacy notice`<br>`DSR handling procedure`<br>`DSR log (when DSRs occur)` |
| `AC-006` | Certificate service tenant isolation, RBAC and two-person approval | 164.308(a)(4)(ii)(B), 164.312(a)(1), 164.312(d) | partial | `server/certsvc/tests/auth_rbac.rs`<br>`server/certsvc/tests/issuance.rs`<br>`server/certsvc/tests/audit.rs` |
| `CR-008` | Certificate service key custody and hybrid bundle signing | 164.312(e)(2)(ii) | partial | `server/certsvc/src/signer.rs`<br>`server/certsvc/tests/bundles.rs`<br>`server/certsvc/tests/issuance.rs` |
| `LOG-006` | Certificate service per-tenant hash-chained audit with CSV export | 164.312(b), 164.312(c)(1) | partial | `server/certsvc/src/audit.rs`<br>`server/certsvc/tests/audit.rs`<br>`server/certsvc/tests/bundles.rs` |
| `CR-009` | Board trust-bundle online check-in (pinned mTLS) and renewed identity adoption | 164.312(b), 164.312(d), 164.312(e)(1) | partial | `tools/qemu_harness/scenarios/cert_sync.py`<br>`tests/real_modules.rs`<br>`tests/tls_client_certverify.rs` |
| `AC-007` | Zero-trust client authorization from the signed trust bundle | 164.312(a)(1), 164.312(d) | partial | `tools/qemu_harness/scenarios/cert_bundle.py`<br>`tests/real_modules.rs`<br>`server/certsvc/tests/zt_clients.rs` |
| `AC-014` | Medical listener reply policy and script access to listener messages | 164.312(a)(1), 164.312(b), 164.312(e)(1) | partial | `tests/medical_gui_tests.rs`<br>`tools/medical_test_env/medstream_e2e.py`<br>`docs/superpowers/specs/2026-12-06-medical-stream-python-design.md` |
| `AC-015` | Remote read of kept patient data over FHIR | 164.312(a)(1), 164.312(b), 164.312(d), 164.312(e)(1), 164.502(b) | partial | `tests/kernel_unit_tests.rs`<br>`tests/medical_gui_tests.rs`<br>`tools/medical_test_env/clients.py` |
| `AC-016` | Read-only access to a hospital's FHIR and HL7 servers | 164.312(a)(1), 164.312(b), 164.312(d), 164.312(e)(1), 164.502(b) | partial | `tests/kernel_unit_tests.rs`<br>`tests/tls_client_certverify.rs`<br>`tools/qemu_harness/scenarios/medical_remote.py` |
| `AC-017` | Access tokens from the hospital's SMART server on remote patient reads | 164.312(a)(1), 164.312(b), 164.312(d), 164.502(b) | partial | `tests/smart_rs_tests.rs`<br>`tools/medical_test_env/smart_e2e.py`<br>`tools/fhir_check/keycloak.py` |
| `AC-018` | Controlled release of measurements to a hospital's EHR | 164.312(a)(1), 164.312(b), 164.312(d), 164.312(e)(1), 164.502(b) | partial | `tests/kernel_unit_tests.rs`<br>`tools/qemu_harness/scenarios/medical_send.py`<br>`tools/qemu_harness/scenarios/medical_send_fhir.py` |
| `AC-019` | An Admin approves an app or the agent for patient records and EHR sends | 164.308(a)(4), 164.312(a)(1), 164.312(b), 164.312(d), 164.502(b) | partial | `tests/kernel_unit_tests.rs`<br>`tools/qemu_harness/scenarios/app_identity.py`<br>`tools/qemu_harness/scenarios/app_records.py` |
| `AC-020` | Signed management profiles, approved by a second person, control unattended devices | 164.308(a)(4), 164.312(a)(1), 164.312(b), 164.312(c)(1) | partial | `crates/nxmdm/tests/rules.rs`<br>`server/certsvc/tests/mdm_admin.rs`<br>`tools/qemu_harness/scenarios/mdm.py` |
| `AC-021` | A signed policy decides which Bluetooth sensors a device may use | 164.308(a)(4), 164.312(a)(1), 164.312(e)(1) | partial | `crates/nxmdm/tests/rules.rs`<br>`crates/nxbt/tests/stack.rs`<br>`tools/qemu_harness/scenarios/bt_policy.py` |
| `CR-010` | Client revocation propagation from certsvc to the board listeners | 164.312(a)(1), 164.308(a)(3)(ii)(C) | partial | `tools/qemu_harness/scenarios/cert_bundle.py`<br>`server/certsvc/tests/zt_clients.rs`<br>`server/certsvc/tests/bundles.rs` |
| `PRIV-003` | HIPAA business-associate determination for the certificate service | 160.103, 164.308(b)(1), 164.502(e), 164.504(e) | gap | `Legal determination memo on business-associate status (pending)`<br>`docs/superpowers/specs/2026-11-24-certificate-service-design.md` |
| `LOG-007` | Interaction log for model and external exchanges (metadata only) | 164.312(b), 164.308(a)(1)(ii)(D) | partial | `src/kernel/interaction_log.rs`<br>`src/kernel/interaction_svc.rs`<br>`src/kernel/interaction_backup.rs` |
| `DP-003` | Source-image integrity — overlays only, never changed pixels | 164.312(c)(1) | partial | `.state/source-integrity-serial.log (QEMU transcript)` |
