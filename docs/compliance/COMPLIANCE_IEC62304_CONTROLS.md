# IEC 62304:2006+A1:2015 — Control Cross-Walk

> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**

| UCF id | Title | Citations | Status | Evidence |
|---|---|---|---|---|
| `SDLC-001` | Source code under version control with branch protection | 5.1.1, 8.1, 8.2 | partial | `Branch protection config (screenshot or API export)`<br>`Repo audit log: PR merges with reviewer + signature`<br>`Sample commit signature verification` |
| `SDLC-002` | Pull request review with mandatory status checks | 5.5.2, 5.6.2, 8.2.4 | partial | `.github/workflows/ci.yml`<br>`Sample CI run output for last 10 merges`<br>`Branch protection rule export` |
| `SDLC-006` | Code coverage threshold enforced in CI | 5.5.5, 5.6.2, 5.7.4 | partial | `Coverage HTML report archived per PR`<br>`Coverage trend chart` |
| `LOG-005` | Log retention meeting regulatory minima | 8.2 | partial | `Storage lifecycle policy`<br>`Sample log retrieval from >6mo back` |
| `AVL-001` | Defined fault response — watchdog, persisted crash record, safe reset / safe hold | 7.2.2, 9.1 | partial | `tools/qemu_fault_test.py transcript (.state/fault-serial.log)`<br>`Board batch transcripts (archived by SOAK)` |
| `AVL-002` | Redundancy group — one owner of the outputs across several devices | 5.3.3, 7.2.2 | partial | `.state/group-serial-*.log and .state/group-dual-*.log (QEMU transcripts)`<br>`tools/nxgroup.py report output for the shipped declaration` |
| `AVL-003` | Declared recovery of the operator application | 5.3.3 | partial | `make test-app-profile transcript (.state/app-profile-serial.log)` |
| `SBX-002` | NPU DMA isolation behind the IOMMU (deny-by-default device address space) | 5.5.2 | partial | `src/kernel/iommu.rs`<br>`src/drivers/rknpu/isolation.rs`<br>`tests/kernel_unit_tests.rs` |
| `HWB-001` | Hardware bus (I2C/SPI) access gating for apps, operators and agents | 5.5.2 | partial | `src/kernel/hw_bus_policy.rs`<br>`tools/qemu_harness/scenarios/hw_bus.py`<br>`tests/kernel_unit_tests.rs` |
| `USB-001` | USB recording export to a PC (MTP, sign-in gated, encrypted, per-file audit) | 5.5.2 | partial | `src/kernel/usb_export.rs`<br>`tools/qemu_harness/scenarios/usb_mtp.py`<br>`tests/fixtures/zip_aes/hello.zip` |
| `FUZZ-001` | Continuous fuzzing of network/file parsers | 5.5.4, 5.6.5 | partial | `fuzz/ directory`<br>`Last 30 days fuzz logs`<br>`Coverage of fuzzed code` |
| `CLASS-001` | IEC 62304 software safety classification declaration (Class B/C) | 4.3 | implemented | `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md` |
| `SOUP-001` | SOUP register (Software of Unknown Provenance) | 5.3.3, 7.1.2, 7.1.3 | partial | `docs/compliance/SOUP_REGISTER.md` |
| `ANOM-001` | Anomaly resolution log (IEC 62304 §6.2) | 6.2, 9 | implemented | `docs/compliance/ANOMALY_LOG.md`<br>`Issue tracker export` |
| `SLM-001` | Requirements ↔ design ↔ code ↔ test traceability matrix | 5.1, 5.2, 5.5, 5.6, 5.7 | gap | `docs/compliance/IEC62304_TRACEABILITY.csv` |
| `SLM-002` | ISO 14971 risk file (medical device patient-safety risk) | 7 | partial | `docs/compliance/RISK_FILE_14971.md` |
| `CR-009` | Board trust-bundle online check-in (pinned mTLS) and renewed identity adoption | 5.5.2 | partial | `tools/qemu_harness/scenarios/cert_sync.py`<br>`tests/real_modules.rs`<br>`tests/tls_client_certverify.rs` |
| `DP-003` | Source-image integrity — overlays only, never changed pixels | 5.2.2, 5.5.3 | partial | `.state/source-integrity-serial.log (QEMU transcript)` |
