# ISO 13485:2016 — Control Cross-Walk

> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**

| UCF id | Title | Citations | Status | Evidence |
|---|---|---|---|---|
| `CR-001` | Encryption at rest using AES-256-GCM | 7.5.6 | partial | `src/kernel/crypto.rs`<br>`Cargo.toml aes-gcm version`<br>`tests/real_modules.rs (crypto_real_tests: FIPS 180-4 / RFC 4231 known answers)` |
| `LOG-005` | Log retention meeting regulatory minima | 4.2.5 | partial | `Storage lifecycle policy`<br>`Sample log retrieval from >6mo back` |
| `ANOM-001` | Anomaly resolution log (IEC 62304 §6.2) | 8.5.2, 8.5.3 | implemented | `docs/compliance/ANOMALY_LOG.md`<br>`Issue tracker export` |
| `SLM-001` | Requirements ↔ design ↔ code ↔ test traceability matrix | 7.3.10 | gap | `docs/compliance/IEC62304_TRACEABILITY.csv` |
| `SLM-002` | ISO 14971 risk file (medical device patient-safety risk) | 7.1 | partial | `docs/compliance/RISK_FILE_14971.md` |
| `PMS-001` | Post-market surveillance plan | 8.2.1, 8.5.1 | implemented | `docs/compliance/POST_MARKET_SURVEILLANCE.md`<br>`Complaint log (when fielded)` |
