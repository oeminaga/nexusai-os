# Risk Treatment Plan

> Auto-generated from `docs/compliance/risks.yaml`. **Do not edit by hand.**

Generated for ISO 27001 §6.1.3.e and ISO/IEC 27005 risk-treatment evidence.

| Risk | Treatment | Controls planned | Owner | Target | Status |
|---|---|---|---|---|---|
| `R-001` Source-code tampering — repo not under version control | mitigate | SDLC-001, SDLC-002, SDLC-005, SDLC-007 | platform-engineering | 2026-06-30 | open |
| `R-002` Unauthorized kernel-admin access via stolen credential | mitigate | AC-002, AC-005 | security-engineering | 2026-09-30 | open |
| `R-003` Supply-chain compromise of Rust dependency | mitigate | SDLC-003, SDLC-004, SDLC-005 | platform-engineering | 2026-06-30 | open |
| `R-004` DICOM parser memory corruption → arbitrary code execution | mitigate | FUZZ-001 | security-engineering | 2026-09-30 | open |
| `R-005` MicroPython sandbox escape → kernel compromise | mitigate | SBX-001, FUZZ-001 | security-engineering | 2026-09-30 | open |
| `R-007` AES key compromise via memory dump (no HSM, no FDE) | mitigate | CR-006, DP-001, KEY-002 | security-engineering | 2026-12-31 | open |
| `R-010` Patient-safety harm from unpatched CVE in deployed fleet | mitigate | UPD-001, EVD-001 | security-engineering | 2026-12-31 | open |
| `R-012` Incident response missing — MTTR exceeds HIPAA breach 60-day clock | mitigate | — | deferred-SP-1 | deferred | open |
| `R-008` Audit log tampering by privileged insider | mitigate | LOG-003, LOG-005 | security-engineering | 2026-09-30 | open |
| `R-009` RNG failure → predictable nonces | mitigate | RNG-001, RNG-002, RNG-003 | security-engineering | 2026-09-30 | open |
| `R-011` Insider exfiltrates PHI via unaudited Python script | mitigate | DP-002, SBX-001 | security-engineering | 2026-12-31 | open |
| `R-015` Loss of cryptographic root of trust — no documented key ceremony or recovery | mitigate | CR-006 | security-engineering | 2026-12-31 | open |
| `R-013` Social engineering succeeds — no employee security training | mitigate | — | deferred-SP-1 | deferred | open |
| `R-014` Vendor without security review introduces supply risk | mitigate | — | deferred-SP-1 | deferred | open |
| `R-016` Adversarial ML attack on medical imaging pipeline | mitigate | — | security-engineering | 2027-Q1 | open |
| `R-006` Webhook URL SSRF / cleartext fallback | accept | NET-001 | security-engineering | n/a | monitored |
| `R-017` HL7/FHIR parser DoS via malformed payloads | accept | FUZZ-001 | security-engineering | 2026-Q3 | monitored |
| `R-018` Path-traversal in filesystem FFI | accept | — | security-engineering | n/a | monitored |
| `R-019` WiFi credential exposure via memory or logs | accept | — | security-engineering | n/a | closed |
| `R-020` Unauthorized webhook config modification | accept | — | security-engineering | n/a | closed |
| `R-021` Webhook payload encryption disabled in non-HIPAA mode | accept | — | security-engineering | n/a | monitored |
| `R-022` Audit log buffer overflow under burst load | monitor | LOG-003 | security-engineering | 2026-Q3 | monitored |
| `R-023` Stale SOUP / outdated dependencies introduce known CVEs | monitor | SDLC-004, SOUP-001, VDP-001 | platform-engineering | 2026-Q3 | monitored |
| `R-024` Inadequate code coverage hides defects | mitigate | SDLC-006, SLM-001 | platform-engineering | 2026-Q3 | open |
| `R-025` GDPR / 27701 data-subject-rights non-compliance | mitigate | PRIV-001, PRIV-002 | regulatory | 2026-Q4 | open |
| `R-026` Secrets accidentally committed to repo (when repo lands) | mitigate | SDLC-007 | platform-engineering | 2026-Q2 | open |
| `R-027` Cleartext PHI in logs or debug output | monitor | DP-002 | security-engineering | 2026-Q4 | open |
| `R-035` Quantum-vulnerable asymmetric cryptography — harvest-now-decrypt-later and forge-later | mitigate | CR-007 | security-engineering | 2027-Q2 | open |
| `R-028` Use of unsafe Rust without justification | accept | — | security-engineering | n/a | monitored |
| `R-029` Time-of-check-time-of-use on user_id in permission check | accept | — | security-engineering | n/a | closed |
| `R-030` BAA missing for processor/sub-processor | monitor | — | deferred-SP-1 | deferred | open |
| `R-031` Multi-tenant data leakage if multi-tenant deployment becomes a requirement | monitor | — | product | revisit-on-demand | monitored |
| `R-032` Webhook reply-attack / replay | accept | — | security-engineering | n/a | monitored |
| `R-033` FDA premarket cybersecurity submission gap | mitigate | CR-007, SOUP-001, PMS-001, VDP-001, CLASS-001, ANOM-001, SLM-001, SLM-002 | regulatory | 2026-Q4 | open |
| `R-034` ISO 27001 Statement of Applicability missing or inconsistent | mitigate | — | regulatory | 2026-Q4 | open |
| `R-036` External header device misbehaves, or an app writes the wrong device on a hardware bus | mitigate | HWB-001 | security-engineering | 2026-Q4 | open |
| `R-037` Operator-supplied Wasm app escapes its sandbox or exhausts the device | mitigate | — | security-engineering | 2026-Q4 | open |
| `R-038` PHI leaves the device over the USB export to the wrong person or unprotected | mitigate | — | security-engineering | 2026-Q4 | open |
| `R-039` The board drives 5 V VBUS into a PC's USB port | mitigate | USB-001 | hardware-engineering | 2026-Q4 | open |
| `R-040` AI detection overlay misleads the operator (missed, false, stale or mismatched result) | mitigate | — | clinical-engineering | 2027-Q1 | open |
| `R-041` Kept patient data read by a remote FHIR client that should not have it | mitigate | AC-015, AC-017 | security-engineering | 2027-Q1 | open |
| `R-042` An agent re-plan adds a changing step the operator never saw | mitigate | — | security-engineering | 2027-Q1 | open |
| `R-043` Patient data read from a hospital server by, or shown to, the wrong party | mitigate | AC-016, AC-019 | security-engineering | 2027-Q1 | open |
| `R-044` A wrongly issued or forged access token opens kept patient data | mitigate | AC-017 | security-engineering | 2027-Q1 | open |
| `R-045` A result is sent to an EHR wrongly, twice, or believed sent when it was not | mitigate | AC-018 | security-engineering | 2027-Q1 | open |
| `R-046` The agent's plan check is wrong and the operator relies on it | mitigate | LOG-008 | security-engineering | 2027-Q1 | open |
| `R-047` An app or the agent sends results nobody checked, or of another person, or misleads with an answer from the records | mitigate | AC-019 | security-engineering | 2027-Q1 | open |
| `R-048` A management profile restarts or locks a device somebody depends on, or is signed by the wrong person | mitigate | AC-020 | security-engineering | 2027-Q1 | open |
| `R-049` A device uses the wrong Bluetooth sensor, or loses the right one through a policy | mitigate | AC-021 | security-engineering | 2027-Q1 | open |
| `R-050` An app or the agent joins the device to a Wi-Fi network nobody chose, or a Wi-Fi password leaves the device | mitigate | NET-001, SBX-001 | security-engineering | 2027-Q1 | open |
