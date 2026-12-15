# ISO/IEC 27701:2019 — Control Cross-Walk

> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**

| UCF id | Title | Citations | Status | Evidence |
|---|---|---|---|---|
| `SDLC-001` | Source code under version control with branch protection | A.8.32 | partial | `Branch protection config (screenshot or API export)`<br>`Repo audit log: PR merges with reviewer + signature`<br>`Sample commit signature verification` |
| `AC-001` | Role-based access control (RBAC) for all privileged operations | A.7.2.1 | partial | `src/kernel/rbac.rs`<br>`src/kernel/security_config.rs`<br>`AUDIT_LOG sample showing denied access events` |
| `AC-002` | Multi-factor authentication for privileged accounts | A.7.2.2 | partial | `src/kernel/auth/mfa.rs`<br>`src/kernel/auth/step_up.rs`<br>`AUDIT_LOG filter action=MfaEnroll, MfaVerify, StepUpGranted, MfaLockout` |
| `AC-003` | Privileged access provisioning + quarterly review | A.7.2.1 | implemented | `Quarterly access review attestation reports`<br>`User add/remove audit log` |
| `CR-001` | Encryption at rest using AES-256-GCM | A.8.24 | partial | `src/kernel/crypto.rs`<br>`Cargo.toml aes-gcm version`<br>`tests/real_modules.rs (crypto_real_tests: FIPS 180-4 / RFC 4231 known answers)` |
| `KEY-002` | Key ceremony and recovery procedure | A.8.24 | partial | `docs/compliance/KEY_CEREMONY.md`<br>`Most-recent ceremony attestation (signed)`<br>`Recovery rehearsal report` |
| `LOG-001` | Comprehensive audit logging of security-relevant events | A.7.2.7 | partial | `src/kernel/audit.rs`<br>`AUDIT_LOG sample (1000 entries)` |
| `DP-002` | Data classification + DLP on Python FFI | A.7.2.5 | partial | `src/kernel/python.rs DLP checks`<br>`DLP test suite` |
| `PRIV-001` | Data Protection Impact Assessment process | A.7.2.5, B.8.2.1 | implemented | `docs/compliance/DPIA_TEMPLATE.md`<br>`Worked example DPIA-2026-001 inside docs/compliance/DPIA_TEMPLATE.md` |
| `PRIV-002` | Privacy notice + data subject rights handling | A.7.3.1, A.7.3.2, B.8.4.1 | implemented | `Privacy notice`<br>`DSR handling procedure`<br>`DSR log (when DSRs occur)` |
| `RM-001` | ISO/IEC 27005 information security risk register with treatment | 6.1.2 | implemented | `docs/compliance/risks.yaml`<br>`docs/compliance/RISK_REGISTER.md`<br>`Risk treatment closure tracker` |
| `LOG-006` | Certificate service per-tenant hash-chained audit with CSV export | A.7.2.7 | partial | `server/certsvc/src/audit.rs`<br>`server/certsvc/tests/audit.rs`<br>`server/certsvc/tests/bundles.rs` |
| `PRIV-003` | HIPAA business-associate determination for the certificate service | A.7.2.6 | gap | `Legal determination memo on business-associate status (pending)`<br>`docs/superpowers/specs/2026-11-24-certificate-service-design.md` |
| `LOG-007` | Interaction log for model and external exchanges (metadata only) | A.7.2.7 | partial | `src/kernel/interaction_log.rs`<br>`src/kernel/interaction_svc.rs`<br>`src/kernel/interaction_backup.rs` |
