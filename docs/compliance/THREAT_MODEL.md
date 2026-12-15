# NexusAI OS — Threat Model

**Document ID:** THM-001
**Version:** 2.1 (2.0 consolidated `COMPLIANCE_THREAT_MODEL.md` v1.0 + `docs/security/THREAT_MODEL_REFRESH.md` v2.0; 2.1 = 2026-09-29 truth pass)
**Date:** 2026-09-29
**Status:** Active
**Owner:** Security Engineering (deferred to organizational bootstrap)
**Cadence:** refreshed per major release per UCF **THM-001** + IEC 81001-5-1:2021 §5.7.2.
**Frameworks:** IEC 81001-5-1:2021 §5.7.2 + Annex C, ISO/IEC 27001:2022 A.5.7 (threat intelligence) + A.8.8 (technical-vulnerability management), FDA 2023 Premarket Cybersecurity Guidance §II.A (threat modeling), ISO 14971:2019 §4–§5 (integrated via IEC 81001-5-1 §4.6), NIST SP 800-30 Rev. 1 (risk-assessment guide), MITRE ATT&CK Enterprise v15, MITRE ATLAS v4, OWASP IoT Top 10 (2018), AAMI TIR57:2016.
**Cross-references:** `docs/compliance/risks.yaml`, `docs/compliance/RISK_FILE_14971.md`, `docs/compliance/UCF_CONTROLS.yaml`, `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md`, `docs/compliance/SOUP_REGISTER.md`.

---

## 1. Scope and assumptions

### 1.1 System under analysis

NexusAI OS is a bare-metal AArch64 kernel written in safe Rust, hosting a MicroPython 1.22 interpreter and medical workloads:

- **Imaging pipeline** — DICOM parser/serializer (`src/kernel/medimg.rs`, `src/kernel/dicom.rs`), filters (blur, Sobel), encryption-at-rest of pixel data.
- **Healthcare interop** — FHIR R4 builders (`src/kernel/fhir.rs`), HL7 v2.5.1 ORU^R01 (`src/kernel/hl7.rs`), webhook delivery with TLS 1.3 + HMAC-SHA256 (`src/kernel/webhook.rs`).
- **Security stack** — RBAC (`src/kernel/rbac.rs`), audit logging (`src/kernel/audit.rs`), AES-256-GCM / HMAC-SHA256 / PBKDF2 (`src/kernel/crypto.rs`), SecureVault with `Zeroize` on drop (`src/kernel/security_config.rs`).
- **Plugin runtime** — MicroPython interpreter exposing FFI to the kernel via `micropython_port/edgeos_mp.c` ↔ `src/kernel/python.rs`.
- **Network surface** — TLS 1.3 stack, optional SSH server, optional MLLP HL7 listener, outbound HTTPS for webhooks.

### 1.2 Deployment context

- **Form factor:** medical device in a clinical setting OR clinical-software customer environment.
- **Tenancy:** single-tenant per device. No multi-tenant isolation primitives today (R-031 forward-looking).
- **Network position:** connected to hospital network and (optionally) cloud webhook endpoints.
- **Operator model:** clinicians operate the device. Customer IT operates the network and physical environment. Manufacturer operates updates and back-end webhook services.

### 1.3 Trust boundaries

See §3 for the data-flow picture.

### 1.4 Out of scope

- Physical security of the host facility.
- Network infrastructure beyond the device's NIC (switches, hospital firewalls, BGP relationships).
- SaaS back-ends consumed via outbound webhook (those services maintain their own threat models).
- Hospital identity-provider compromise (passes through normal customer threat model).

### 1.5 Assumptions

- The ARM CPU is genuine; chip-level adversaries (Rowhammer, fault injection, JTAG over de-soldered package) are out of scope for software controls and addressed only by labeling + tamper-evident packaging.
- Hardware entropy (RK3588 TRNG_NS or ARM FEAT_RNG) is functional. If the SP 800-90B monitor (RNG-002) trips, the crypto POST (RNG-003) fails, or no hardware source is present, the device refuses long-term key generation and HIPAA images halt at boot; session material continues from the already-seeded DRBG. (Board evidence status: see UCF RNG-001.)
- The supply chain is verified via cargo-audit (continuous), cargo-deny (license + advisory denylist), SPDX/CycloneDX SBOM, in-toto attestations, and SLSA L3 build provenance (per UCF SDLC-003 / SDLC-004 / SDLC-005).
- The clinician retains diagnostic authority; ML outputs are advisory only (per `RISK_FILE_14971.md` §5.7).
- The customer signs a BAA before PHI processing begins.

### 1.6 Security objectives

| Objective | Source | Owning UCF family |
|-----------|--------|-------------------|
| Confidentiality of PHI at rest and in transit | HIPAA §164.312(a)(2)(iv), §164.312(e)(1) | CR, NET, AC |
| Integrity of clinical computations (imaging, FHIR/HL7) | IEC 62304 §5.5/§5.6, ISO 14971 H-01, H-04 | TEST, CHG, CLASS |
| Availability of the device during a clinical workflow | ISO 14971 H-03 | NET, MON, RM |
| Non-repudiation of safety-relevant events | HIPAA §164.312(b), 21 CFR Part 11 | LOG |
| Authenticity of code and data flowing into the device | FDA premarket §IV (SBOM, signed updates) | SDLC, UPD, SOUP |
| Patient-safety hazards mitigated to the **A** zone of the ISO 14971 acceptability matrix | ISO 14971:2019 | RM, SLM |

---

## 2. Attack surface inventory

Each surface is analysed in §4 (STRIDE per surface). The inventory below names the surface, its reachable attacker classes, and the data crossing it.

| # | Surface | Attacker classes | Data crossing |
|---|---------|------------------|---------------|
| AS-1 | **Boot chain** (firmware → bootloader → kernel) | physical attacker, firmware supply chain | boot images, signing keys (post-UPD-001) |
| AS-2 | **Network ingress** — SSH (22), gRPC over TLS (50051), HTTPS/FHIR R4 read-only routes (8443), HL7 MLLP over TLS (2575), DICOM TLS SCP (11112), ISO/IEEE 11073-20601 manager over TLS (11073), DHCP client replies, DNS responses, optional inbound webhook callbacks | network attacker (LAN), MITM | clinical data (DICOM, HL7, FHIR, 11073), credentials, control commands |
| AS-3 | **Network egress** — DNS queries (UDP/53), SNTP, webhook calls, cloud storage, remote LLM endpoints, pip HTTPS installs, OTA HTTP fetch | network MITM, DNS spoofer, malicious / impersonated endpoint | PHI in webhook payloads and LLM prompts, diagnostic/heartbeat traffic |
| AS-4 | **MicroPython VM** — operator scripts, third-party plugins, and Python synthesised by the on-device agent from LLM output and executed with `exec` | malicious plugin author, supply-chain on Python deps, prompt-injection author | plugin / generated source, FFI arguments |
| AS-5 | **Storage / persistent state** — encrypted volumes, key store, audit log | physical attacker, lost-device scenario, software exploit reading raw blocks | PHI, master key wrap, audit entries |
| AS-6 | **Display + input** — HDMI, USB, keyboard, touch | physical attacker, shoulder-surfer | screen contents (PHI), input strokes |
| AS-7 | **Cellular / WiFi / Bluetooth radios** | RF-adjacent attacker | network traffic in clear before TLS, credential negotiation |
| AS-8 | **Update channel** (UPD-001, planned) | supply-chain, MITM, downgrade adversary | OS images, signing keys, manifest |
| AS-9 | **Compliance evidence API** (EVD-001, planned) | privileged customer auditor | audit log, SBOM, attestations |
| AS-11 | **USB recording export** (feature `usb-mtp`, MTP over the USB-C data port; transport code-complete, board-unverified until gates G1–G3) | workstation malware, unauthorised staff at the device, lost workstation | exported recordings (PHI), MTP commands |
| AS-10 | **AI/ML inference** (ML imaging analysis if/when deployed) | adversarial-input attacker, model-IP thief | image inputs, model weights, inference output |

---

## 3. Trust boundaries (DFD-as-text)

```
                                 ┌────────────────────────────────────────────┐
                                 │                  CLOUD                     │
                                 │  Webhook receivers, FHIR R4 push targets,  │
                                 │  SBOM/audit collectors                     │
                                 └───────────────────────────────────────────┬┘
                                                                             │
                                                                          TB-5
                                                                             │ TLS 1.3
┌──────────────┐    TB-7    ┌────────────────────────────────────────────────▼──────────┐
│  Clinician   │──UI/input──▶                       NEXUSAI OS                          │
│  Customer IT │            │                                                            │
└──────────────┘            │   ┌──────────────────┐         ┌─────────────────────────┐ │
                            │   │  MicroPython     │  TB-2   │      RUST KERNEL        │ │
                            │   │  plugin runtime  │ ◀──FFI─▶│                         │ │
                            │   │  (AS-4)          │         │  RBAC / crypto / audit  │ │
                            │   └──────────────────┘         │  TLS / HL7 / FHIR / WM  │ │
                            │                                 │  (AS-2 ingress / AS-3   │ │
                            │                                 │   egress)               │ │
                            │                                 └─┬───────────────────────┘ │
                            │                                   │ TB-4                    │
                            │                                   │ encryption              │
                            │                                   ▼                         │
                            │                              Persistent storage             │
                            │                              (AS-5)                         │
                            │   TB-1 hardware/kernel boundary (mrs/msr, MMIO)             │
                            └────────────▲────────────────────▲───────────▲──────────────┘
                                         │ TB-3 net           │ AS-6 disp │ AS-7 radios
                                         ▼                    ▼           ▼
                                 ┌──────────────┐   ┌────────────┐  ┌─────────────┐
                                 │   Network    │   │  HDMI/USB  │  │  WiFi/BLE/  │
                                 │   (AS-2/3)   │   │  (AS-6)    │  │  Cellular   │
                                 └──────────────┘   └────────────┘  └─────────────┘
                                         ▲
                                  TB-6 audit-API
                                         │
                                 ┌──────────────┐
                                 │   Customer   │
                                 │   auditor    │
                                 │   (AS-9,     │
                                 │   planned)   │
                                 └──────────────┘
```

Trust boundaries:

- **TB-1** hardware ↔ kernel (cross via mrs/msr, MMIO, DMA from VirtIO devices).
- **TB-2** kernel ↔ MicroPython runtime (cross via FFI table in `nexusai_mp.c` ↔ `python.rs`).
- **TB-3** kernel ↔ network (cross via TLS/SSH/MLLP).
- **TB-4** kernel ↔ persistent storage (cross via AES-256-GCM block encryption).
- **TB-5** device ↔ cloud (cross via outbound TLS 1.3 with HMAC-signed payloads).
- **TB-6** device ↔ customer auditor (cross via planned compliance API EVD-001/EVD-002).
- **TB-7** device ↔ user/clinician (UI, keyboard, touch, voice when added).

Every cross-boundary call is the locus of a STRIDE walk in §4.

---

## 4. STRIDE analysis per surface

For every surface in §2 we walk through Spoofing, Tampering, Repudiation, Information disclosure, Denial of service, Elevation of privilege. Findings list the threat, affected assets, attacker class, mitigating UCF controls, and the cyber risk (R-XX) and patient-safety hazard (H-XX) ids when applicable.

### 4.1 AS-1 — Boot chain

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Forge bootloader signature with stolen signing key | boot image, signing key | supply-chain | UPD-001 (planned), SDLC-005 (signed artifacts), KEY-002 (key ceremony, planned) | R-010 |
| T | Modify firmware blob between manufacturing and customer delivery | boot image | supply-chain attacker, malicious insider | UPD-001 (planned), SDLC-003 (SBOM), SDLC-005 (in-toto provenance) | R-001, R-003, R-010 |
| R | Roll back to vulnerable older firmware (downgrade) | running firmware | external attacker | UPD-001 — monotonic counter + manifest version gate; LOG-001 audit on update events | R-010 |
| I | Read flash contents to extract embedded keys | wrap keys, PII fragments | physical attacker | DP-001 (FDE, planned), CR-006 (TPM/TBB-backed key seal, planned) | R-007 |
| D | Brick device by writing malformed manifest | availability | external attacker | UPD-001 — A/B partitions + rollback guard | R-010 (cascade to H-08) |
| E | Pre-OS-boot persistence (MITRE T1542) installs on bootloader | full kernel control | supply-chain | UPD-001 secure boot chain (BOOT-001 attestation, planned); SDLC-005 provenance | R-010 |

Patient-safety hazards reached: H-04 (regression introduced by malicious update), H-08 (unpatched CVE because update channel weak).

### 4.2 AS-2 — Network ingress (SSH, gRPC, HTTPS/FHIR, MLLP, DICOM, 11073, DHCP/DNS responses)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Connect as legitimate HL7 / DICOM peer using stolen credential | clinical data ingestion path | network attacker | AC-001 RBAC; AC-002 MFA (planned); NET-001 default-deny (planned) | R-002 |
| T | Inject malformed DICOM file → memory corruption | DICOM parser, kernel | external via PACS | FUZZ-001 cargo-fuzz; safe Rust + bounds checks in `medimg.rs`; CLASS-001 Class C process for medimg/dicom | **R-004** (H-01) |
| T | Inject malformed HL7 / FHIR JSON → DoS or corrupt downstream record | parser surface | external via MLLP / inbound webhook | safe Rust; bounded buffer; FUZZ-001 (planned scope) | R-017 |
| R | Connect, exfiltrate, log nothing because audit-log resource not whitelisted | accountability | external | LOG-001 + Group I 13-resource whitelist (closed); LOG-003 hash-chain (planned) | R-008 |
| I | Plaintext interception of inbound MLLP traffic (HL7 has no native TLS) | PHI | network MITM | NET-001 — MLLP-over-TLS only; HIPAA-mode block; refuse plain MLLP | R-002, H-02 |
| I | TLS downgrade / cipher-suite weakness | TLS keys / payloads | network MITM | TLS 1.3 hardcoded (single cipher suite); RFC 8446 review; RNG-002 SP 800-90B health (planned) | R-009 |
| D | DICOM bomb (100 MB+) or unbounded MLLP frame | memory, CPU | external | image size cap (4096×4096); MAX_DICOM_SIZE = 100 MB; bounded MLLP frame buffers | R-017, H-03 |
| E | Exploit public-facing DICOM service (T1190) → RCE | full kernel | external | safe Rust; FUZZ-001; SAST gate (clippy + semgrep) per SDLC-002; CLASS-001 Class C | **R-004** (H-01, H-05 cascade) |
| S | Unauthenticated peer drives the FHIR (8443), MLLP (2575), DICOM (11112) or 11073 (11073) listener | clinical data ingestion path | network attacker | mandatory mTLS on all four listeners; `make test-medical-e2e` exercises the handshake from host OpenSSL clients | R-002 |
| T | MLLP sender receives `AA` for a message the device discarded (no application consumer behind the ACK) | clinical data integrity | none required (design defect) | none today — ISO 14971 H-09 identified, MED workstream | H-09 |
| D | Listeners starved while a GUI window is focused, Python runs or the LLM decodes; spoofed SYNs hold half-open slots | availability | local workload / network attacker | SVC workstream 2026-09-29: `svc::service_pump` services the listeners inside those loops; half-open slots are capped per source IP and expire (QEMU-verified with `make test-svc-cli`; board verification pending) | R-022, H-12 |

Patient-safety hazards reached: H-01, H-02, H-03, H-05 cascade.

### 4.3 AS-3 — Network egress (webhooks, FHIR push)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Webhook receiver impersonates legitimate endpoint via DNS poisoning | PHI in webhook payload | network attacker | outbound TLS 1.3 with leaf-certificate pinning enforced in `src/kernel/tls_client.rs` via `server_pin::verify_handshake_pin` — effective only for hosts whose pin is provisioned in `/etc/agentic/server-pins.conf`; no CA-chain, name or validity checks. HMAC-SHA256 payload signing; webhook URL CR/LF/NUL injection rejected (Group I, closed). The `webhook.rs` field `tls_verify_cert` is declared and defaulted but read nowhere and is not a control. | R-006 |
| T | Tamper with webhook payload in transit | clinical data integrity | network MITM | TLS 1.3; HMAC-SHA256 (constant-time verify); optional AES-256-GCM payload encryption | R-006 |
| R | Webhook delivery succeeds but no audit entry | accountability | malicious endpoint | LOG-001 audit on webhook delivery (success/failure); LOG-003 hash chain (planned) | R-008 |
| I | SSRF — attacker-supplied webhook URL targeting internal services | internal network | low-priv user | webhook URL validation; non-empty hostname required; TLS 1.3 enforced; NET-001 default-deny egress allowlist (planned) | R-006 |
| I | EncryptionMode::None misconfigured in non-HIPAA mode | PHI cleartext | misconfigured admin | HIPAA-mode block on EncryptionMode::None (Group I, closed); deployment guidance forbids non-HIPAA mode in production | R-021 |
| D | Webhook receiver intentionally slow → connection pool exhaustion | egress availability | malicious endpoint | bounded connection pool; per-endpoint timeout; circuit-breaker (planned NET-001) | R-022 |
| E | Webhook config modified to attacker-controlled host (privilege escalation via config) | webhook destinations | clinician with reduced privilege | ManageWebhooks restricted to Admin (Group F, closed); audit on config change | R-020 |
| S | Spoofed DNS answer redirects any hostname-based egress (remote LLM, pip, FHIR client, NTP) | endpoint authenticity | on-path or LAN attacker | `src/kernel/dns.rs` rebinding defence + NET-001 post-resolve `is_ip_allowed` re-check; server-pin strict mode for pinned hosts. Residual: plain UDP/53 with no DNSSEC/DoT, fallback resolvers are public (networking-14) | R-006 |
| T | Spoofed SNTP reply steps the clock | time integrity | on-path attacker | TIME-001 (2026-09-29): origin-timestamp nonce, agreement of ≥ 2 sources, 1-day unquorate step limit and a persisted floor. Residual: SNTP itself is unauthenticated (no NTS, RFC 8915; platform-boot-time-power-v03) | H-10 |
| I | Raw prompts, RAG chunks and PHI-flagged memories sent to a remote LLM endpoint | PHI | remote processor, MITM | leaf pinning only; `baa_signed` defaults to true; no DLP scan on the LLM path (ai-runtime-17/v01; EGRESS workstream) | R-011, R-030 |

Patient-safety hazards reached: H-02 (PHI exposure via SSRF or downgrade).

### 4.4 AS-4 — MicroPython sandbox

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Plugin claims to be a different signed plugin via metadata spoofing | plugin identity | malicious plugin author | plugin signing (planned, SP-3); manifest signature check | R-005 |
| T | Plugin tampers with kernel state via FFI argument forgery | RBAC store, audit log, crypto vault | plugin author | strict input validation in `python.rs` FFI; safe `from_utf8`; bounded byte-length scans (Group G, closed); resource whitelist (Group I, closed) | **R-005** (H-05) |
| R | Plugin performs PHI-touching action that the audit log does not record | accountability, HIPAA | plugin author / insider | LOG-001 on every FFI that touches a sensitive resource; DP-002 PHI classification (planned) | R-008, R-011 |
| I | Plugin reads PHI from the kernel and ships it out via `_socket` or `_urequests` | PHI | rogue clinician, supply-chain on Python deps | DP-002 classification + DLP on Python FFI (planned); SBX-001 capability sandbox (planned); module whitelist | **R-011**, R-005 (H-02) |
| D | Plugin executes infinite loop → starvation of clinical task | availability | plugin author | bounded plugin runtime: VM-hook wall-clock budget + Ctrl-C/abort (src/kernel/svc.rs, svc_policy.rs); listeners serviced during scripts (docs/architecture/service-loop-bounded-latency.md); hardware watchdog + safe reset (src/kernel/fault.rs, UCF AVL-001) — but while a foreground Python/GUI session runs the watchdog is petted unconditionally (FAULT INTERIM_PYTHON_BUSY_PETS, owner decision #3), so a native hang inside a Python FFI call is NOT auto-recovered (residual) | R-022, H-03 |
| E | Sandbox escape via FFI defect (T1611 escape-to-host) → kernel privilege | full kernel | plugin author or compromised module | safe Rust at FFI boundary; SBX-001 MMU-enforced address-space separation (planned); FUZZ-001 on FFI surface; CLASS-001 Class C process on FFI files | **R-005** (H-05) |
| E | LLM-synthesised Python (console chat, agent GUI sessions, `agent_os.request()`) runs via `exec` with the default script identity and no human approval; prompt injection can steer it | full kernel data plane | prompt-injection author, compromised remote LLM | code scanner and tier gate in `agent_os.py`; run time bounded by the SVC per-exec wall-clock budget (agent-generated default 30 s, 2026-09-29); no sandbox by default (python-runtime-gui-05), no HITL (agent-control-plane-01); AGENT workstream | **R-005**, H-15 |

Patient-safety hazards reached: H-02, H-03, H-05 (and onward cascade to H-01).

### 4.5 AS-5 — Storage / persistent state

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Forge encrypted block to look authentic | data integrity | physical attacker / lost-device / software reading raw blocks | **none for data extents** — EFS2 encrypts data sectors with a length-preserving ChaCha20 XOR keystream and no per-sector tag (`src/kernel/fs.rs:85-95`); only the metadata log and superblock are HMAC-SHA256 tagged. `src/kernel/disk_crypto.rs` (AES-256-GCM) has no caller. DP-001 partial; EFS2 workstream | R-007, H-14 |
| T | Flip bits in an encrypted data block (predictable plaintext change; keystream reuse on in-place rewrite exposes P1 XOR P2) | data integrity / confidentiality | physical attacker, anyone holding an old image of the card | **none today** — see row above (storage-fs-ota-v02) | R-007, H-14 |
| R | Audit log cleared by privileged insider | accountability | rogue admin | LOG-001 append-only struct; LOG-003 hash chain + offsite ship (planned); RBAC restricts audit-clear role (Auditor only-read) | R-008 (H-06) |
| I | Cold-boot or DMA attack reads master key from RAM | master key | physical attacker | SecureVault `Zeroize+Drop` (Group H, closed); CR-006 TPM/TBB-backed key seal (planned); DP-001 FDE (planned) | **R-007** |
| I | Read raw blocks of unencrypted partition (e.g., /boot, /tmp) | configuration metadata, possibly PHI in /tmp | physical attacker | DP-001 FDE (planned); audit log uses `data_hash` not PHI; path-traversal block (Group I, closed) on FFI | R-007, R-027 |
| D | Fill audit ring buffer to evict prior entries | audit retention | high-volume actor | bounded ring; LOG-003 offsite ship (planned); rate-limit audit-event sources | **R-022** (H-06 enabler) |
| E | Path traversal via `..` segments in FS FFI to read /etc | sensitive config | insider plugin | path-traversal check (Group I, closed) | R-018 |

Patient-safety hazards reached: H-02, H-06.

### 4.6 AS-6 — Display + input

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Spoof keyboard via USB HID rubber-ducky | input authenticity | physical attacker | hardware allowlist (deferred customer SOP); USB device classes restricted at kernel | R-002 cascade |
| T | Tamper with HDMI output (display attack) | clinical-display integrity | physical attacker | physical tamper-evident enclosure (customer SOP) | H-01 weakly |
| R | Clinician disclaims action ("I didn't click that") | accountability | clinician | LOG-001 captures user_id from RBAC session on every PHI-touching action | n/a |
| I | Shoulder-surfing of PHI on display | PHI | bystander | screen-blank on idle (planned, AC-005 session timeout); workstation policy (customer SOP) | R-002 weakly |
| D | USB-disconnect storm starves keyboard handler | input availability | physical attacker | bounded driver retries (clinical fallback documented per H-03 SOP) | H-03 |
| E | Local privilege escalation by inserting a known-good but stolen smart-card | PHI access | physical attacker | AC-002 MFA (planned, including hardware-token step-up) | R-002 |

### 4.6a AS-11 — USB recording export (2026-11-16)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Someone other than a clinician starts a share | PHI | unauthorised staff | USB-001: on-device password + TOTP, Admin/Clinician only, sharing default off | R-038 |
| T | Workstation malware writes, deletes or plants files on the device | device integrity | compromised workstation | USB-001: every write-class MTP op refused; flat read-only /export | R-038 |
| R | A transfer that is not accounted for | accountability | clinician | USB-001: USB_EXPORT row per object before its first byte; session start/end rows | R-038 |
| I | Exported file read on a lost workstation | PHI | finder / thief | USB-001: AES-256 AE-2 package, per-session passphrase shown only on the device; plain only by recorded Admin decision | R-038 |
| I | File names or sizes visible before sign-in | PHI metadata | anyone with a cable | USB-001: no storage reported until a session exists | R-038 |
| D | Malformed MTP containers crash the kernel | availability | compromised workstation | USB-001 + FUZZ-001: pure responder, fuzzed (mtp_container) | n/a |
| E | Board back-drives 5 V into the PC | equipment | n/a (design fault) | As built (code-complete, board-unverified until G1–G3): FUSB302 Type-C role machine drives VBUS only in Host (a confirmed Rd peer, never while the line already carries VBUS, on only after 2 consecutive reads, off at once); Try.SNK while sharing so a DRP laptop becomes the source; a VBUS-off-only safety tick from progress checkpoints during long jobs; the DWC3 device mode is behind a build gate (`NEXUSAI_USB_GADGET=1`) until G2 | R-039 |
| I | Code in the console Python env captures the sign-in password or code | credentials | malicious script / planted module | USB-001: the sign-in window runs natively in the kernel (no Python), verifies the credentials in the kernel and clears the fields; `_gui.ui_get` / `ui_node` return nothing for its secret fields | R-038 |

### 4.7 AS-7 — Cellular / WiFi / Bluetooth

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Evil twin WiFi AP with same SSID | network credentials | RF-adjacent | WPA2-Enterprise / EAP-TLS for WiFi (deferred customer SOP); cert pinning on device cloud client | R-002 |
| T | Modify Bluetooth packets in transit | accessory data | RF-adjacent | application-layer integrity (HMAC) on any clinical payload over BT | R-002 |
| R | Connection log not retained because radios bypass audit subsystem | accountability | n/a | radios funnel through kernel network stack → LOG-001 captures all connect/disconnect | R-008 |
| I | Cleartext SSID + key visible in dmesg / debug logs | WiFi credentials | insider with debug access | bounded credential parsing (Group G, closed); Zeroize on drop on credentials | **R-019** (closed) |
| D | RF jamming → loss of network availability | availability | RF-adjacent | wired-fallback design where clinically required (deferred customer SOP); H-03 fallback labeling | H-03 |
| E | Bluetooth pairing without user consent → input device hijack | input | RF-adjacent | discoverable mode off by default; manual pairing; AC-002 step-up auth on device pairing | R-002 |

### 4.8 AS-8 — Update channel (UPD-001, planned)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Forge update by stealing org signing key | full fleet | supply-chain | UPD-001 with cosign / sigstore; KEY-002 key ceremony (planned); SDLC-005 provenance | R-010 |
| T | MITM update fetch | OS image | network attacker | TLS 1.3 + cert pinning on update server | R-010 |
| R | Update applied without audit entry | accountability | rogue admin | LOG-001 + LOG-003 (planned) on update-state transitions | R-008, R-010 |
| I | Update server leaks customer fleet inventory | privacy | external attacker against update infra | back-end threat model (out-of-scope); customer-side attestation in EVD-001 | R-014 (vendor) |
| D | Brick by pushing malformed image | fleet availability | malicious admin / supply-chain | A/B partitions + rollback guard; manifest-version gate; canary rollout | R-010 (H-04) |
| E | Use update path to install attacker root key (boot-chain pivot) | full kernel | supply-chain | UPD-001 root-of-trust separated from per-release signing key; manifest schema validation | R-010 |

Patient-safety hazards reached: H-04, H-08.

### 4.9 AS-9 — Compliance evidence API (EVD-001/002, planned)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Auditor account spoofed via stolen credential | audit API | external via stolen credential | EVD-001 mTLS auditor identity; AC-002 MFA (planned) | R-002 |
| T | Tamper with returned audit entries to look benign | regulatory submission | server-side compromise | LOG-003 hash chain (planned); responses signed with device key | R-008 |
| R | Auditor performs read-bulk and disclaims it | accountability | rogue auditor | every audit-API call is itself audited; rate-limit + per-auditor session token | R-008 |
| I | Audit entries contain PHI fragments | PHI | auditor (legitimate but limited) | LOG-001 uses `data_hash` not PHI; HIPAA minimum-necessary rule | R-027 |
| D | Auditor floods API → starves clinical workload | availability | misconfigured auditor | rate-limit per auditor; bounded queue; clinical-priority QoS | R-022, H-03 |
| E | Audit-read role pivots to write via parameter injection | audit integrity | rogue auditor | EVD-001 schema validation + Auditor role read-only in PERMISSION_MATRIX | R-008 |

### 4.10 AS-10 — AI/ML inference (forward-looking)

| STRIDE | Threat | Asset | Attacker | Mitigating UCF controls | Risk |
|--------|--------|-------|----------|--------------------------|------|
| S | Replace deployed model file with attacker model | clinical advisory output | supply-chain | model signature verification on load (planned); model registry; SOUP-001 inventory | R-016 |
| T | Adversarial perturbation evades segmentation / classification | clinical advisory output | motivated attacker (insurance fraud, harm) | DICOM hash on input; OOD detector (planned); model-card review SOP | **R-016** (H-07) |
| R | Inference performed without audit | accountability | n/a | LOG-001 on every inference call (input hash + output) | R-008 |
| I | Model exfiltration / IP theft (ATLAS AML.T0044) | model weights, IP | rogue clinician, plugin | model isolation (read-only mmap); no FFI call returns weights | R-005-cascade |
| D | Cost / latency attack: pathological input maximises inference time | availability | external | bounded inference time; rate-limit per session; H-03 fallback | H-03 |
| E | Use inference API to escape into kernel via unsafe model runtime | full kernel | supply-chain on ML runtime | runtime sandbox (mirror of SBX-001); CLASS-001 Class B process | R-005 |

Patient-safety hazards reached: H-07.

---

## 5. MITRE ATT&CK for Enterprise — coverage matrix

ATT&CK Enterprise v15 mapped against NexusAI OS-specific exposure. Techniques irrelevant to a single-tenant medical-device kernel (e.g., Active Directory pivots) are omitted.

| Tactic | Technique | NexusAI relevance | Mitigating UCF + risk |
|--------|-----------|-------------------|------------------------|
| **TA0001 Initial Access** | T1190 Exploit Public-Facing App | DICOM C-STORE, MLLP, optional SSH, inbound webhook | FUZZ-001, CLASS-001 (Class C process on parser), SDLC-002 SAST gate; **R-004**, R-017 |
| TA0001 | T1195.001 Compromise SW Supply Chain | Rust crate compromise | SDLC-003 SBOM, SDLC-004 cargo-audit, SDLC-005 in-toto + SLSA L3; **R-003** |
| TA0001 | T1195.002 Compromise SW Build Process | CI compromise | SDLC-005 reproducible builds, signed artifacts, SDLC-007 secret scanning; R-003, R-026 |
| TA0001 | T1078 Valid Accounts | Stolen clinician/admin credential | AC-001 RBAC, AC-002 MFA (planned), AC-005 session timeout (planned); **R-002** |
| **TA0002 Execution** | T1059 Command and Scripting Interpreter | MicroPython plugins | SBX-001 (planned), module whitelist, FUZZ-001 on FFI; **R-005** |
| TA0002 | T1203 Exploitation for Client Execution | Malformed DICOM/HL7 → RCE | safe Rust + FUZZ-001; **R-004** |
| **TA0003 Persistence** | T1542 Pre-OS Boot | Bootloader compromise | UPD-001 secure boot + BOOT-001 attestation (planned); R-010 |
| TA0003 | T1505 Server Software Component | Malicious plugin shipped via update | plugin signing (SP-3, planned); SOUP-001; R-005, R-010 |
| **TA0004 Privilege Escalation** | T1611 Escape to Host | Sandbox escape | SBX-001 capability + MMU sandbox (planned); FFI hardening (Group F/G/I, closed); **R-005** (H-05) |
| TA0004 | T1068 Exploitation for Privilege Escalation | Kernel exploit via FFI defect | CLASS-001 Class C, FUZZ-001, safe Rust; R-005 |
| **TA0005 Defense Evasion** | T1070 Indicator Removal on Host | Audit-log tampering | LOG-001 append-only; LOG-003 hash chain + offsite ship (planned); RBAC Auditor read-only; **R-008** (H-06) |
| TA0005 | T1027 Obfuscated Files / Info | Encoded malicious plugin | static analysis on plugin manifest; signing (planned) | R-005 |
| **TA0006 Credential Access** | T1003 OS Credential Dumping | RAM dump of master key | CR-006 TPM-backed key wrap (planned); SecureVault Zeroize+Drop; DP-001 FDE (planned); **R-007** |
| TA0006 | T1552 Unsecured Credentials | WiFi creds in dmesg, secret in repo | bounded credential parsing (Group G, closed); SDLC-007 gitleaks; **R-019** (closed), R-026 |
| TA0006 | T1110 Brute Force | Credential brute force | PBKDF2 600 000 iter; account lockout via failed_attempts; AC-002 MFA (planned); R-002 |
| **TA0007 Discovery** | T1083 File / Directory Discovery | Path traversal in FFI | path-traversal `..` rejection (Group I, closed); **R-018** (closed) |
| TA0007 | T1518 Software Discovery | Plugin enumerates kernel surface | FFI surface minimised; SBX-001 (planned); R-005 |
| **TA0008 Lateral Movement** | T1199 Trusted Relationship | Vendor compromise cascading in | SP-1 vendor risk program (deferred); BAA tracking; R-014, R-031 (multi-tenant forward-looking) |
| **TA0009 Collection** | T1119 Automated Collection | Bulk PHI exfil | DP-002 PHI classification + DLP on FFI (planned); LOG-001 on FFI; **R-011** |
| TA0009 | T1056 Input Capture | Plugin keylogger | SBX-001 (planned); module whitelist; R-005 |
| **TA0010 Exfiltration** | T1041 Exfil over C2 | Outbound to malicious endpoint | NET-001 egress allowlist (planned); webhook URL validation; **R-011** |
| TA0010 | T1567.002 Exfil to Cloud Storage | Bulk PHI to attacker S3 | NET-001 (planned); DP-002 (planned); **R-011** |
| **TA0011 C&C** | T1071 Application Layer Protocol | Use of webhook channel as C2 | NET-001 egress allowlist; LOG-001 on every webhook delivery; R-011, R-006 |
| TA0011 | T1090 Proxy | SSRF via webhook URL | webhook URL CR/LF/NUL rejection (closed); HIPAA-mode encryption gate (closed); **R-006** |
| **TA0040 Impact** | T1499 Endpoint DoS | Parser DoS, audit-buffer overflow | safe Rust + bounded buffers; rate-limit; FUZZ-001 (planned); **R-017**, R-022 |
| TA0040 | T1565.001 Stored Data Manipulation | Audit-log edit, image alter | LOG-001 + LOG-003 (planned); CR-001 AEAD; **R-008** |
| TA0040 | T1485 Data Destruction | Encrypted ransomware | DP-001 FDE; LOG-003 offsite (planned); AC-001 RBAC; R-007, R-022 |
| TA0040 | T1561 Disk Wipe | Wipe storage | RBAC restricts wipe role; LOG-001 audit; H-03 fallback labeling | R-022, H-03 |
| | T1600 Weaken Encryption | RNG sabotage | RNG-002 SP 800-90B health monitor + DRBG fallback (planned); **R-009** |

---

## 6. MITRE ATLAS — AI/ML threats

Relevant when ML inference is deployed for imaging analysis or LLM runtime is exposed to clinical workflows. Today the ML pipeline is forward-looking; this matrix tracks readiness.

| Tactic | Technique | Relevance to NexusAI | Coverage / planned controls |
|--------|-----------|----------------------|------------------------------|
| **Reconnaissance** | AML.T0001 Search for Public Resources | Adversary profiles model from public docs | intentional design transparency; no model secrets in public docs; SOUP-001 lists model lineage |
| Reconnaissance | AML.T0006 Active Scanning | Probe inference API for behaviour | rate-limit; LOG-001 on every inference; R-016 |
| **Resource Development** | AML.T0008 Acquire Public ML Artifacts | Adversary obtains pretrained weights | n/a (defender-side fact only) |
| **ML Model Access** | AML.T0044 Full ML Model Access | Adversary obtains weights | model deployment isolation; no FFI returns weights; future SBX-001 mirror; R-005 cascade |
| ML Model Access | AML.T0040 ML Model Inference API Access | API enumeration | mTLS on inference API (when deployed); per-session rate-limit |
| **Initial Access** | AML.T0010 ML Supply Chain | Compromised ONNX / pretrained weights / training-data | SOUP-001 inventory; signature verification on model load (planned); SDLC-004 cargo-audit covers Rust runtime, parallel scan needed for ML deps |
| **Execution** | AML.T0011 User Execution | Clinician downloads malicious model | input validation; signed-model policy (planned); plugin signing (planned) |
| Execution | AML.T0050 ML Service Account | Misuse of inference service account | AC-001 RBAC + dedicated inference role; AC-005 session timeout (planned) |
| **Defense Evasion** | AML.T0015 Evade ML Model | Adversarial perturbation of imaging input | DICOM hash + signature on input; out-of-distribution detector (planned); confidence-threshold gating; **R-016** (H-07) |
| Defense Evasion | AML.T0043 Craft Adversarial Data | Targeted adversarial sample | training set curation; adversarial-set evaluation in pre-release validation |
| **Discovery** | AML.T0013 Discover ML Model Family | Probe to learn architecture | LOG-001 on inference; rate-limit; mitigates only timing leakage |
| **Collection** | AML.T0035 ML Artifact Collection | Bulk model exfil | model isolation (read-only mmap); no plugin path returns weights; DP-002 (planned) |
| **ML Attack Staging** | AML.T0042 Verify Attack | Adversary probes confidence | confidence-threshold gating; advisory-only labeling per H-07 |
| **Exfiltration** | AML.T0024 Exfiltration via ML Inference API | Membership / inversion attack | rate-limit; output truncation to top-k advisory categories; differential-privacy noise (forward-looking) |
| **Impact** | AML.T0048 Cost Harvesting / Resource Hijacking | LLM inference cost attack | rate-limit + quota (planned); bounded inference budget per session; H-03 fallback |
| Impact | AML.T0031 Erode ML Model Integrity | Slow-rot via poisoned feedback | model retraining gate behind clinical reviewer; periodic re-validation per H-07 |

ML-pipeline residual risk is captured as **R-016** (cyber) and **H-07** (patient safety). The full IEC 14971 record for H-07 is in `RISK_FILE_14971.md` §5.7.

---

## 7. OWASP IoT / Embedded Top 10 (2018) — coverage

Quick coverage of the OWASP IoT Top 10 against NexusAI OS:

| # | OWASP IoT | NexusAI relevance | Mitigating UCF + risk | Status |
|---|-----------|-------------------|------------------------|--------|
| I1 | Weak / Guessable / Hardcoded Passwords | RBAC accounts | PBKDF2 ≥600 000; complexity policy; AC-002 MFA (planned) | partial — MFA pending |
| I2 | Insecure Network Services | DICOM/HL7/SSH/webhook | NET-001 default-deny; TLS 1.3; FUZZ-001 (planned) | partial |
| I3 | Insecure Ecosystem Interfaces | Webhook URL injection, FFI | webhook URL hardening (Group I, closed); FFI bounded scans (Group G, closed); SBX-001 (planned) | partial |
| I4 | Lack of Secure Update Mechanism | Update channel | UPD-001 (planned) — A/B + rollback + signature | **gap (planned)** |
| I5 | Use of Insecure or Outdated Components | SOUP / Rust crates | SDLC-004 cargo-audit; SOUP-001 register; VDP-001 disclosure SLA | implemented |
| I6 | Insufficient Privacy Protection | PHI | CR-001 AES-GCM; DP-001 FDE (planned); DP-002 classification (planned); HIPAA audit on access | partial |
| I7 | Insecure Data Transfer and Storage | TLS, FDE | TLS 1.3; CR-001; DP-001 FDE (planned) | partial |
| I8 | Lack of Device Management | Update, audit, observability | UPD-001 (planned); EVD-001/EVD-002 evidence API (planned); MON-001 (planned) | gap (planned) |
| I9 | Insecure Default Settings | HIPAA mode default | HIPAA-mode default-on; EncryptionMode::None blocked in HIPAA mode (closed). `baa_signed` defaults to **true** (security_config.rs:60), so remote-LLM egress is permitted out of the box (EGRESS workstream) | partial |
| I10 | Lack of Physical Hardening | Tamper detection | tamper-evident enclosure (customer SOP); BOOT-001 attestation (planned); CR-006 TPM (planned) | partial |

---

## 8. IEC 81001-5-1 Annex C — medical-device threat catalogue coverage

IEC 81001-5-1:2021 Annex C lists the canonical medical-device threats. Each row maps to UCF + risk + status.

| Annex C threat | NexusAI mapping | Mitigating UCF + risk |
|----------------|-----------------|------------------------|
| C.1 Unauthorized access to PHI | RBAC + crypto + audit | AC-001, CR-001, LOG-001, AC-002; **R-002**, R-007 (H-02) |
| C.2 Loss of confidentiality of PHI in transit | TLS 1.3 + HMAC-SHA256 | NET-001 (planned), CR-001; R-002, R-006 (H-02) |
| C.3 Loss of integrity of clinical computation | safe Rust + Class C process + tests | CLASS-001, SDLC-006, FUZZ-001; **R-004** (H-01) |
| C.4 Loss of availability during clinical use | bounded resources + watchdog + fallback | RM-001 (planned), MON-001 (planned); R-022 (H-03) |
| C.5 Unauthorized modification of device config | RBAC restrict ManageWebhooks etc. | AC-001 + Group F closure; LOG-001 audit on config change; R-020 (closed) |
| C.6 Malware on medical device | SBX-001, plugin signing | SBX-001 (planned), SDLC-005, SOUP-001; **R-005** (H-05) |
| C.7 Software supply-chain compromise | SBOM + SAST + provenance | SDLC-003, SDLC-004, SDLC-005; **R-003** |
| C.8 Insecure remote service / maintenance | SSH key-only + brute-force throttle + AC-005 | AC-001/AC-002 (planned); R-002 |
| C.9 Network attack on legacy protocol (HL7 v2 cleartext) | MLLP-over-TLS only | NET-001 (planned), R-002 (H-02) |
| C.10 Stolen / lost device → offline attack | FDE + key seal | DP-001 (planned), CR-006 (planned); **R-007** (H-02) |
| C.11 Insider threat (privileged misuse) | RBAC + DLP + audit | AC-001, DP-002 (planned), LOG-001; **R-011** |
| C.12 Update / patch lag (CVE in fleet) | OTA + SLA on patch | UPD-001 (planned), VDP-001, PMS-001; **R-010** (H-08) |
| C.13 Tampering with audit log | append-only + hash chain + offsite | LOG-001, LOG-003 (planned); **R-008** (H-06) |
| C.14 Cryptographic key compromise | TPM seal + key ceremony + Zeroize | CR-006 (planned), KEY-002 (planned), CR-007; **R-007** |
| C.15 Denial of service via malformed payload | bounded buffers + size caps + fuzz | FUZZ-001 (planned); R-017 (H-03) |
| C.16 Privilege escalation via OS / kernel defect | safe Rust + Class C + sandbox | CLASS-001, SBX-001 (planned); R-005 |
| C.17 Adversarial-input attack on AI/ML component | input validation + OOD + advisory-only | model signature, OOD detector (planned); **R-016** (H-07) |
| C.18 Loss of cryptographic root-of-trust | key ceremony + recovery procedure | KEY-002 (planned), CR-006 (planned); R-015 |
| C.19 Inadequate logging and monitoring | append-only + offsite + alerting | LOG-001, LOG-003 (planned), MON-001 (planned); R-008 |
| C.20 Failure of security risk-management process | this document + cadence | THM-001 (this doc), RM-001 (planned), SLM-002 (`RISK_FILE_14971.md`); n/a |

---

## 9. Patient-safety pathway summary

For threats that map to ISO 14971 hazards, the chain `threat → hazardous situation → harm → control → residual` is summarised below. Authoritative records are in `docs/compliance/RISK_FILE_14971.md`.

| Hazard | Threat surface (this doc) | Hazardous situation | Harm | ISO 14971 evaluation |
|--------|----------------------------|---------------------|------|------------------------|
| H-01 Corrupted imaging output | AS-2 (T DICOM bomb / parser defect), AS-10 (T adversarial input on imaging) | Clinician makes diagnosis from corrupted image | Misdiagnosis → delayed / inappropriate treatment | S=3, P pre=3 → **A** edge; with SDLC-006 + FUZZ-001 + CLASS-001 → P=2 **A** acceptable |
| H-02 Unauthorized PHI access | AS-2 (S/I), AS-3 (S/I/E), AS-5 (I), AS-6 (I), AS-7 (I) | Bad actor obtains PHI | Privacy harm + downstream care-record pollution | S=3, P pre=3 → **A** edge; with CR-001 + NET-001 + AC-001 + AC-002 + LOG-001 → P=1 **A** acceptable |
| H-03 Loss of availability during clinical workflow | AS-2 (D), AS-4 (D), AS-5 (D), AS-7 (D), AS-9 (D), AS-10 (D) | Device unresponsive mid-procedure | Procedure delay; sedation extended | S=3, P pre=2 → **A**; with SDLC-006 + bounded buffers → P=2 **A**; the AVL-001 watchdog / reset path is QEMU-verified only, so no reduction is credited until board verification (see RISK_FILE_14971.md §5.3) |
| H-04 Update introduces clinical regression | AS-8 all of STRIDE | Clinician interprets data from buggy release as correct | Misdiagnosis | S=3, P pre=3 → **A** edge; with SDLC-002 + SDLC-005 + canary rollout + PMS-001 → P=2 **A** acceptable |
| H-05 Sandbox escape → kernel control | AS-4 (T/I/E), AS-2 (E cascade), AS-10 (E cascade) | Plugin executes attacker code with kernel privilege | Cascade into H-01, H-02, H-03 | S=3, P pre=4 → **NA** without controls; with FFI hardening + FUZZ-001 + LOG-001 → P=2 **A**; with SBX-001 (planned) → P=1 |
| H-06 Audit-log tampering hides safety event | AS-5 (R), AS-9 (R) | Post-incident investigation cannot find root cause | Repeated harm; regulatory action | S=3, P pre=2 → **A**; with LOG-001 + LOG-003 (planned) + RBAC → P=1 **A** acceptable |
| H-07 Adversarial ML on imaging | AS-10 (T) | Clinician under time pressure accepts wrong AI suggestion | Misdiagnosis | S=3, P pre=3 → **A** edge; with advisory-only labeling + OOD detector (planned) + confidence threshold + Class B → P=2 **A** acceptable |
| H-08 Unpatched CVE in deployed fleet | AS-1 (T), AS-8 (D/E), supply-chain risks R-003/R-023 | Known CVE remains unpatched; attacker exploits | Cascade into H-02, H-03, H-05 | S=3, P pre=3 → **A** edge; with VDP-001 + SDLC-004 + UPD-001 (planned) + PMS-001 → P=2 **A** acceptable |

---

## 10. Refresh process (THM-001)

This document is **the** threat model. UCF control THM-001 governs the refresh cadence:

1. **Per major release** — walk through STRIDE for any new attack surface or trust-boundary change (e.g., new network protocol, new FFI surface, new persisted asset). The release engineer is responsible for filing a delta in §4 before the release tag is cut.
2. **Per material design change (RFC)** — every RFC that introduces a new trust-boundary crossing must include a threat-model delta in its body; the delta lands here on RFC merge.
3. **Per security advisory or CVE** — the on-call security engineer assesses whether the threat catalogue (§4) or the ATT&CK / ATLAS coverage (§5, §6) needs an update; if yes, that update is part of the same hot-fix release.
4. **Quarterly** — review coverage against current MITRE ATT&CK + ATLAS + OWASP IoT releases. Any newly-promoted technique that maps to a NexusAI surface gets an entry in §5 / §6.
5. **Annually** — full re-walk even if nothing else has triggered. Re-evaluate `risks.yaml` cross-references and `RISK_FILE_14971.md` patient-safety hazards.
6. **Tooling** — `.github/workflows/security-nightly.yml` warns when this file's `Date:` field is more than 180 days old; the warning escalates to a CI failure at 270 days.

Output of every refresh: an updated `Date:` field, a row in §12 (change log), and — if any cyber risk or patient-safety hazard has materially shifted — a corresponding update to `risks.yaml` and `RISK_FILE_14971.md` under change control (UCF SDLC-002).

---

## 11. References

- **MITRE ATT&CK Enterprise** v15 — https://attack.mitre.org/
- **MITRE ATLAS** v4 — https://atlas.mitre.org/
- **OWASP IoT Top 10** (2018, last major) — https://owasp.org/www-project-internet-of-things/
- **IEC 81001-5-1:2021** — Health software and health IT systems safety, effectiveness and security — Part 5-1
- **ISO/IEC 27001:2022** — Information security management systems
- **ISO 14971:2019** — Application of risk management to medical devices
- **IEC 62304:2006+A1:2015** — Medical device software lifecycle
- **FDA 2023 Premarket Cybersecurity Guidance** — Cybersecurity in Medical Devices: Quality System Considerations and Content of Premarket Submissions
- **NIST SP 800-30 Rev. 1** — Guide for Conducting Risk Assessments
- **AAMI TIR57:2016** — Principles for medical device security — Risk management
- **HIPAA Security Rule** — 45 CFR §164.308 / §164.312
- Internal: `docs/compliance/UCF_CONTROLS.yaml` — control catalogue (~44 controls)
- Internal: `docs/compliance/risks.yaml` — cybersecurity risk register (R-001..R-034)
- Internal: `docs/compliance/RISK_FILE_14971.md` — ISO 14971 patient-safety risk file (H-01..H-08)
- Internal: `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md` — software-safety classification (A/B/C)
- Internal: `docs/compliance/SOUP_REGISTER.md` — SOUP / dependency inventory
- Internal: `docs/compliance/POST_MARKET_SURVEILLANCE.md` — PMS process
- Internal: `docs/compliance/VULN_DISCLOSURE.md` — coordinated disclosure
- Internal: `docs/compliance/ANOMALY_LOG.md` — anomaly tracking

---

## 12. Change log

| Date | Version | Author | Change |
|------|---------|--------|--------|
| 2026-04-05 | 1.0 | (security-eng) | Initial threat model — IEC 62304 / NIST SP 800-30 FMEA on T-001..T-007 (file `COMPLIANCE_THREAT_MODEL.md`, since superseded) |
| 2026-03-22 | 2.0-draft | (security-eng) | Partial refresh focused on TLS, OTA, SSH, kernel architecture (file `docs/security/THREAT_MODEL_REFRESH.md`, since superseded) |
| 2026-05-06 | **2.0** | (security-eng) | **Consolidation**: merge v1 + 2.0-draft into canonical `docs/compliance/THREAT_MODEL.md`. Restructured around STRIDE-per-surface; added MITRE ATT&CK Enterprise + ATLAS coverage; added OWASP IoT Top 10 + IEC 81001-5-1 Annex C; cross-referenced `risks.yaml` (R-XX) and `RISK_FILE_14971.md` (H-XX) and `UCF_CONTROLS.yaml`; refresh cadence wired to `security-nightly.yml`. Old files tombstoned with redirect notes. |
| 2026-09-29 | 2.1 | (security-eng) | Truth pass (docs/OS_GAP_REVIEW_2026-09-29.md medical-protocols-compliance-17/v01, documentation-dx-04/v02, agent-control-plane-10): AS-2 lists every live listener and port; DNS, SNTP and remote-LLM egress added to AS-3; LLM-generated Python added to AS-4; AS-5 states the unauthenticated EFS2 data plane; R-006 names server-pin enforcement instead of the unread `tls_verify_cert` flag; SVC/TIME/FAULT mitigations (service pump, SNTP quorum, watchdog) credited as QEMU-verified; nonexistent control ids replaced. |
| 2026-11-16 | 2.2 | (security-eng) | AS-11 USB recording export added (STRIDE §4.6a, R-038 PHI export, R-039 VBUS back-drive, USB-001). |

---

**Acceptance** — this document is reviewed and accepted at every major release per §10. Sign-off block is deferred to organizational bootstrap and tracked in `RISK_FILE_14971.md` §7.
