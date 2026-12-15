# Medical Listeners: Data Integrity, Truthful Capability, Interop Evidence — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** A medical listener acknowledges clinical data only after that data is durably on the device, and it advertises only what it implements. Its wire formats must be proven against independent implementations: pynetdicom/dcmtk, the HL7 FHIR validator, python-hl7 and the Antidote 20601 agent. It must also run in a `medical-device` Orange Pi 5B image with an archived silicon soak. After this workstream, the four listeners (FHIR 8443, MLLP 2575, DICOM 11112, IEEE 11073 port 11073) move from demo grade to "narrow, but truthful and evidenced".

**Architecture:** Each listener is split into a pure, host-mountable protocol core ("sans-IO": bytes in, actions out) and a thin I/O shell that keeps the existing TCP/TLS/mTLS code in `mllpd.rs`, `dicom_scp.rs` and `ieee11073d.rs`. Persistence goes through one new pure journal format (`med_journal.rs`) and its FS glue (`med_store.rs`) on top of EFS2's `C-FSHEALTH`. DICOM instances are stored as real Part 10 files built by a new leaf module, `dicom_part10.rs`, which `medimg.rs` and EGRESS's de-identifier also use. Each capability claim (FHIR CapabilityStatement, DICOM Conformance Statement, HL7 interface spec, 11073 binding) is generated from, or tested against, the same tables the code dispatches on.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md` + `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`

**Entry criteria (by workstream key / contract):**

- **Hard prerequisites.** These must land before the tasks that name them.
  - **TIME** (`C-TIME`, and TIME Task 9, which makes `mllp::build_ack` fallible with `MllpError::ClockUnset`): MED-8 and MED-9 stamp journal records and ACKs.
  - **EFS2** (`C-FSHEALTH`: `fs::phi_store_ready()`, `FsError::{Io, ReadOnly, QuotaExceeded, Busy}`, `seal_path`; EFS2-4's PHI-store gate; EFS2-8's real `flush()` ordering): MED-5, MED-7, MED-8 and MED-9. Journal-before-ACK is only as durable as EFS2-8 makes `append_file_path`.
  - **CI** (`C-AUDITSHIM`, `C-QEMUHARNESS`, `C-EVIDENCE`, `C-FEATUREMATRIX`, and the Linux QEMU job from CI Task 16): MED-11, MED-12 and MED-15.
  - **AUDIT** (`C-AUDITAPI` `enter_actor`/`record`; `C-SCOPES` `src/kernel/scopes.rs`; AUDIT-7's listener attribution; AUDIT-8's query-string routing and HTTPS response streaming): MED-2, MED-8 and MED-10.
  - **KEYS** (KEYS-5, the provisioned TLS identity and the `tools/medical_test_env` migration; `C-KEYROLES` `PinManifestVerify`): MED-12, MED-13 and MED-15. dcmtk/pynetdicom verify the server certificate.
  - **EGRESS** (EG-4: the firewall baseline and `net::register_bound_listener`; EG-17: the `phi_store` index; EG-14: client-certificate validity via `C-TLSVERIFY`): MED-5, MED-8 and MED-10.
  - **TRUTH** (`C-UCFCHECK`; the H-09/H-13 hazard rows in `RISK_FILE_14971.md`): MED-14.
- **Needed for the board soak only (MED-15):**
  - **SVC** (`C-SVC` `service_pump`): listeners serviced during GUI/Python/LLM.
  - **FAULT** (`C-FAULT`): watchdog and a working `reboot` on the 5B.
  - **NET** (`C-NET`): off-link peers.
  - **SOAK**: the self-hosted 5B runner.
- **Can start before Tier 1** (no contract dependency; pure code with host tests): MED-1 (11073 wire format), MED-2a (CapabilityStatement truth), MED-3 (OMOP/medimg), MED-4 (`dicom_part10.rs`), and the documentation half of MED-14 (tutorial and guide corrections).

---

## Findings covered

Every citation below was re-read against the current tree on 2026-09-29. "Confirmed+" means the finding holds and verification uncovered further defects of the same kind, listed as N1–N12 below the table.

| Finding | Sev | Status in current tree (verified evidence) | Planned task |
|---|---|---|---|
| medical-protocols-compliance-03 | high | **confirmed.** `src/kernel/mllpd.rs:556-563`: the `Ok(msh)` arm yields `AckCode::ApplicationAccept` (`:558`). The ACK is queued at `:646`, and the frame body is dropped when `handle_mllp_frame` returns. `mllpd.rs` has no `fs::`, journal or forward call. The ACK policy header (`:37-63`) documents AA-on-parse. `RISK_FILE_14971.md` has no HL7/MLLP hazard; TRUTH adds it as H-09. | MED-7, MED-8, MED-14 |
| medical-protocols-compliance-04 | high | **confirmed+.** `src/kernel/fhir.rs:689-708` advertises `read` and `search-type` for Observation/Patient/Device/DeviceMetric/DeviceDefinition. `register_https_routes` (`fhir.rs:1082-1112`) registers only `/fhir/metadata`, `/fhir/DeviceDefinition` and `/fhir/$graphql` (GET+POST). Additional defects: the type-level `GET /fhir/DeviceDefinition` returns a bare resource, not a searchset Bundle (`fhir.rs:1018-1030`). The `date` is hard-coded to `"2026-05-02"` (`fhir.rs:677`). The DeviceDefinition is a static sample ("NexusAI", "DigiCyst-Edge-01", SNOMED 86184003 ECG monitor, `fhir.rs:729-742`) that disagrees with `branding.yaml` (manufacturer "DigiCyst Inc.", model "DC-100"). `GET /fhir/$graphql?query=…` can never match, because `https.rs:856` compares the full request target, query included (N6). | MED-2 |
| medical-protocols-compliance-05 | medium | **confirmed (scope decision).** `fhir.rs:71` `SCOPE_FHIR_WRITE` is reserved and unrouted. `gql_build_response` (`fhir.rs:951`) knows only DeviceDefinition. `smart_auth::` is called only from `cli.rs` and `python.rs`. There is no token cache or FHIR client. | MED-2, O3, MED-17 |
| medical-protocols-compliance-06 | medium | **confirmed+.** `dicom.rs:692-705` accepts Verification/SC with Implicit VR LE only. `dicom_scp.rs:87-97` documents raw storage only. `store_dataset` (`dicom_scp.rs:1287-1299`) writes bare data sets. `medimg.rs:474` requires `DICM`. Additional defects: **N2**, where any SOP Instance UID longer than 28 characters fails, because EFS2 `MAX_NAME_LEN = 32` (`fs.rs:345`, `:531` → `NameTooLong`), and real modality UIDs are 40–64 characters. **N3**, where every store failure is reported as `0xA900` "data set does not match SOP class" (`dicom_scp.rs:1254`) instead of `A7xx`. **N10**, early rejection followed by an abort (see the N-list). **N11**, a 64 MiB in-RAM reassembly per connection with no global budget (`dicom_scp.rs:147`, `:1181-1197`). | MED-4, MED-5, MED-6, O2 (MED-16 optional) |
| medical-protocols-compliance-07 | medium | **confirmed+.** The value and persistence limits are documented at `ieee11073d.rs:84-92`. Verification found that the **wire format is non-conformant, so no standard 20601 agent can associate at all** (N1). `IEC62304_SOFTWARE_CLASSIFICATION.md:84` credits CRC and sequence-number checks that do not exist; `grep -ci crc src/kernel/ieee11073.rs` = 0. | MED-1, MED-9, MED-14, O4 |
| medical-protocols-compliance-09 | medium | **confirmed.** `Makefile:4892` `LLM_BOARD_FEATURE` and `:5043` `LLM_BOARD_FEATURE_SMP` omit `medical-device`. The `Cargo.toml:219` board bundle is drivers only. `medical-device` appears only in QEMU/HVF sets (`Makefile:290`, `1183`, `1372-1373`, `1919`, `1923`). CI Task 6 adds only a `check` entry (`orangepi-5b-medical-agentic`). | MED-15, O1 |
| medical-protocols-compliance-10 | medium | **confirmed.** `fuzz/Cargo.toml` has four bins, and the `.github/workflows/fuzz-nightly.yml:14` matrix matches them. No target touches `mllp::MllpDecoder::feed`, `ieee11073::parse_aarq`/`parse_prst_event_report` or any listener PDU pump. The `webhook_url` copy (`fuzz/fuzz_targets/webhook_url.rs:4`) is **reassigned to SUPPLY** (testing-ci-release-08). | MED-11 (webhook part → SUPPLY) |
| medical-protocols-compliance-11 | medium | **confirmed.** `docs/medical-protocols-client-tutorial.md:9-14` lists MLLP "plain TCP", DICOM "104 plain TCP" and 11073 "BLE/USB-serial". §3 at `:601` is "TCP port 104"; §4 at `:838` is "BLE / USB-serial". `docs/medical-protocols.md:568-572` calls a 3-argument `build_cfind_rq` and `SOP_CLASS_PATIENT_ROOT_QUERY`, while `dicom.rs:384` takes `(message_id, sop_class_uid)` and the constant is `SOP_PATIENT_ROOT_QR` (`dicom.rs:76`). There is no PS3.2 statement, HL7 profile or external validator run. The e2e harness mirrors the kernel's own layouts (`tools/medical_test_env/clients.py:346-401`), so it cannot detect wire errors. | MED-13, MED-14 |
| medical-protocols-compliance-19 | low | **confirmed+.** `omop.rs:176` subset banner; `loinc_to_concept_id` at `:223`. **N7:** LOINC `4544-3` (Hematocrit, `:246`) and `777-3` (Platelets, `:248`) both map to concept `3024929`. `medimg.rs:5` still says "DICOM I/O is a stub". **N8:** `medimg::to_file_data` writes the CT Image Storage UID as the *Implementation Class UID* (`medimg.rs:786-793`), omits (0002,0003), and hard-codes CT as the SOP class. medimg's inline tests never run on the host. | MED-3, MED-4 |
| medical-protocols-compliance-v04 | low | **confirmed.** `dicom_scp.rs:865` echoes `rq.called_ae`. The module header (`dicom_scp.rs:15-20`) says any called AE is accepted by design. `build_associate_rj` (`dicom.rs:800-811`) hard-codes source = 2 (ACSE), so the PS3.8 service-user reason 7 cannot be expressed. | MED-5, O6 |
| security-crypto-trust-18 | medium | **confirmed.** `smart_auth.rs:1-21` covers Backend Services client assertions only. `fhir.rs:25-35` authorises by certificate scope bits. Neither `fhir.rs` nor `https.rs` handles `Authorization`/Bearer. The `Cargo.toml:245` comment is accurate ("Backend Services … JWT client authentication"), but the feature name `smart-on-fhir` and the `medical status` line imply server-side SMART. | MED-2 (truthful `rest.security`), MED-17, O5 |
| APPX:medical-protocols-compliance-v02 (line 4978) | medium | **confirmed+.** `main.rs:3907/3930/3953` start all three listeners unconditionally. `stop()` at `mllpd.rs:241`, `dicom_scp.rs:312` and `ieee11073d.rs:249` has zero callers. **N4:** `stop()` leaves `server.listen_port` set, so `net.rs` still completes TCP handshakes on a "stopped" listener; compare `sshd.rs:457-463`, which zeroes the port. The `medical` CLI has no start/stop verb. The zero-rule fail-open (`net.rs:685`, `:1150`) is **EGRESS EG-4** (networking-09); the UCF NET-001 status is **TRUTH**. | MED-10 (firewall/UCF parts consumed from EGRESS/TRUTH) |

**Defects discovered during verification** (in MED scope, planned below):

- **N1 — the IEEE 11073-20601 wire format is non-conformant.** Each item is verified against the Antidote reference headers: [`phd_types.h`](https://github.com/signove/antidote/blob/master/src/asn1/phd_types.h) and [`nomenclature.h`](https://github.com/signove/antidote/blob/master/src/dim/nomenclature.h). Specialization headers: [pulse oximeter](https://github.com/signove/antidote/blob/master/src/specializations/pulse_oximeter.h), [BP](https://github.com/signove/antidote/blob/master/src/specializations/blood_pressure_monitor.h), [glucometer](https://github.com/signove/antidote/blob/master/src/specializations/glucometer.h).
  - (a) `ROIV_CMIP_EVENT_REPORT = 0x0101` / `ROIV_CMIP_CONFIRMED_EVENT_REPORT = 0x0102` (`ieee11073.rs:159-162`). The reference values are `0x0100` / `0x0101`. A real agent's confirmed report is therefore handled as unconfirmed, no RORS is sent, and the agent times out.
  - (b) `MDC_NOTI_SCAN_REPORT_FIXED = 0x0D1C` (`:93`) is 3356, which is `MDC_NOTI_CONFIG`. Fixed scan is 3357.
  - (c) `AARE_REJECTED_NO_COMMON_PROTOCOL = 3` (`:175`). Result 3 is `accepted-unknown-config`; no-common-protocol is 4 and unsupported-assoc-version is 8. `ieee11073d.rs:838-842` sends 3 as a *rejection*.
  - (d) `parse_aarq` (`:649-713`) reads the DataProtoList without its 2-byte `length`, and models `PhdAssociationInformation` as a tail after the list instead of the 20601 entry's `data-proto-info`.
  - (e) `build_aare` (`:380-409`) emits `result + 0x8000` with no `selected-data-proto`.
  - (f) The PRST APDU is an OCTET STRING, but `parse_prst_event_report` (`:752`) reads the invoke-id where the octet-string length sits.
  - (g) `ScanReportInfoFixed`'s SEQUENCE OF `length` is treated as a per-entry length (`8 + count*entry_len`), and entries are not parsed as `handle + obs-val-data OCTET STRING`.
  - (h) Nomenclature values are wrong: `MDC_PULS_OXIM_SAT_O2 = 59_904` (reference 19384), `MDC_PULS_OXIM_PULS_RATE = 59_905` (18458), `MDC_TEMP_BODY = 19_864` (19292), `MDC_CONC_GLU_CAPILLARY_WHL = 72_695` (29112), and `MDC_DIM_MILLI_MOLE_PER_L = 2130`, which is `MDC_DIM_MILLI_G_PER_DL`; mmol/L is 4722 (`:63-110`).
  - (i) The `DeviceSpecialization` numbers (`:120-139`) do not match the IEEE 104xx document numbers (pulse oximeter 10404, BP 10407, glucose 10417). **Verify** against the [IEEE PHD WG list](https://sagroups.ieee.org/11073/phd-wg/). The agent-side `build_aarq` writes the specialization into `dev-config-id` and cannot be parsed by `parse_aarq` itself.
  - The host tests and `clients.py` share the same invented layout (`ieee11073.rs:864-880`), which is why everything passes today.
- **N2/N3/N10/N11:** see finding -06 above. **N10:** `handle_cstore_rq` sends the C-STORE-RSP *before* the data set (`dicom_scp.rs:1091-1118`). The SCU's data PDVs then hit "data PDV without pending store" and the association is aborted (`:1161-1170`).
- **N4:** see APPX v02.
- **N5:** the MLLP, DICOM and 11073 listeners accept *any* pinned client certificate. No per-listener scope bit exists; compare FHIR `SCOPE_FHIR_*` (`fhir.rs:67-71`). A FHIR-read-only client can push HL7 messages and store DICOM PHI. `grep identity_has_required_scope` in the three listener files finds nothing.
- **N6:** `GET /fhir/$graphql?query=` is unreachable (`https.rs:856` exact match against the query-bearing target, parser `https.rs:1076`). Routing is fixed by AUDIT-8; MED-2 adds the FHIR tests.
- **N9:** `medical dicom ping` builds a C-ECHO PDU but never sends it (`cli.rs:33733-33764`). `medical dicom status` claims "C-FIND" and "SCU default port: 104" (`cli.rs:33703-33706`). TRUTH Task 12 owns the strings; MED-10 owns the behaviour, which is to remove `ping` or back it by a real TLS SCU.
- **N12:** `ieee11073d::handle_aarq` answers `accepted` for any configuration id without knowing the configuration (`ieee11073d.rs:816-818`).

---

## Design

### D1. MLLP acceptance: journal, then AA; AR when the store is unavailable (finding -03, O7)

HL7 v2.5.1 §2.9.2 original mode: AA says the receiver took responsibility. AR is for "reasons unrelated to its content or format (system down, internal error…)" ([HL7 v2.5.1 ch. 2](https://www.hl7.eu/HL7v2x/v251/std251/ch02.html)). The per-frame order becomes:

1. Parse MSH. On failure, answer AE (unchanged; not journaled).
2. Build the ACK candidate. The ACK builder becomes fallible with TIME Task 9; on `ClockUnset`, close without an ACK and do not journal, so the sender retries.
3. Call `med_store::journal_append(RecordKind::Hl7V2, …)`.
4. If the append returns `Ok`, send AA; if it returns `Err(NotReady | Quota | Io | Busy | TooLarge)`, send AR with the fixed text `"Receiver storage unavailable"`. Emit a `C-AUDITAPI` record either way.

In enhanced mode (MSH-15 or MSH-16 non-null, §2.9.3), the same decision yields CA or CR. MSH-16 application ACKs are declared unsupported in the interface spec, and enhanced-mode senders get commit ACKs only.

**Rejected alternatives:**

- Return AR always until a consumer exists: safe but useless, because senders queue forever.
- Forward to a Python consumer before ACK: there is no consumer, and it would make ACK latency depend on user code.
- AA and "best-effort" journaling: this is the current hazard.

The pure decision lives in `mllp_policy.rs::decide_ack`, so the whole matrix is a host test.

### D2. One pure journal format for inbound clinical messages (`C-MEDJOURNAL`, produced)

The journal is a set of rolling, append-only segment files, not one file per message. EFS2 shares `MAX_FILES = 4096` inodes (`fs.rs:339`) and EFS2 D8 caps `/rec` at 3500, so an ADT feed would exhaust inodes in days. Segment names stay inside today's 32-byte `MAX_NAME_LEN`: `/rec/hl7/hl7-00000042.mjr` and `/rec/phd/phd-00000007.mjr`.

A record carries:
- the record kind;
- a monotonic sequence number;
- the `wallclock::now_unix_secs()` value and its quality;
- the peer certificate fingerprint prefix (8 bytes);
- the sender's control id (≤ 64 bytes, metadata, the same field already logged at `mllpd.rs:585-592`);
- the body length;
- the SHA-256 of the body;
- the body.

A torn tail decodes as "end of journal" at the last complete record. When the segment cap is reached, the store answers `Quota` (AR); it **never overwrites unconsumed records**. A consumer cursor file (`/rec/hl7/cursor`) records what an application has taken. Retention and erasure belong to EGRESS EG-17 (`phi purge`/`phi erase`), which receives one index record per segment.

**Rejected alternatives:**
- A per-message file: the inode budget above rules it out.
- Storing inside the audit chain: that puts PHI in the audit trail, which the audit design forbids (`mllpd.rs:15-16`).

### D3. DICOM storage becomes Part 10, streamed, hashed-named and identity-checked (findings -06, v04, N2/N3/N10/N11)

- **Part 10 on store.** The file is built by `dicom_part10::build_file_meta` (PS3.10 ch. 7: [preamble, `DICM`, group 0002 in Explicit VR LE](https://dicom.nema.org/medical/dicom/current/output/chtml/part10/chapter_7.html)). The meta carries: (0002,0001) = 00\01; (0002,0002)/(0002,0003) from the command; (0002,0010) = the transfer syntax negotiated on the context; (0002,0012) = the NexusAI Implementation Class UID (O8: a `2.25.<uuid>` root per [PS3.5 B.2](https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_B.2.html)); (0002,0013) = `NEXUSAI_<FIRMWARE_VERSION>`; (0002,0016) = the calling AE.
- **Streaming.** The meta is written first into `/rec/dicom/.incoming/c<conn>-m<msgid>.part`. Data PDVs accumulate in a per-connection 1 MiB staging `Vec` and are appended with `fs::append_file_path`. On the last fragment:
  1. Check the data set's identity. `dicom_part10::dataset_identity` walks the first staged chunk only as far as (0008,0018).
  2. Seal the file (`fs::seal_path`, EFS2).
  3. Rename it with `fs::rename_path` to `/rec/dicom/<hex(sha256(sop_instance_uid))[..28]>.dcm`, which is exactly 32 bytes.
  4. Append an EG-17 index record, then an audit record with `instance = SOP Instance UID` (AUDIT-7).

  `init()` purges stale `.incoming` parts with an audit record. This replaces the 64 MiB-per-connection RAM buffer (four connections could pin 256 MiB of shared LLM heap) with one PDU plus 1 MiB.
- **Hashed names (O9).** They fix N2 today, are independent of EFS2 v6's proposed `MAX_NAME_LEN = 80` (EFS2 O9), and keep study/instance UIDs, which PS3.15 Annex E treats as potentially identifying, out of directory listings and SFTP paths. The UID stays inside the file and is shown by `medical dicom list`.
- **Status mapping** ([PS3.4 B.2.3](https://dicom.nema.org/medical/dicom/current/output/chtml/part04/sect_B.2.3.html)):

  | Condition | Status |
  |---|---|
  | Store unavailable | `0xA701` |
  | Quota | `0xA702` |
  | Media I/O failure | `0xA703` |
  | Command SOP class mismatch vs data set (0008,0016) | `0xA900` |
  | Instance UID mismatch | `0xC001` |
  | Data set not walkable | `0xC002` |
  | Missing instance UID | `0x0110` (unchanged) |

  The response is **always sent after the last data fragment**. Rejected stores enter a discard mode that consumes the data set, fixing N10 (C-STORE semantics, [PS3.7 §9.3](https://dicom.nema.org/medical/dicom/current/output/chtml/part07/sect_9.3.html)).
- **Called AE (O6).** The trimmed Called AE is compared with `branding::DICOM_AE_TITLE`, a new `branding.yaml` key `dicom_ae_title` (default `NEXUSAI_SCP`). On mismatch, send A-ASSOCIATE-RJ with result 1 (permanent), source 1 (service-user), reason 7 (called-AE-title-not-recognized) ([PS3.8 §9.3.4](https://dicom.nema.org/medical/dicom/current/output/chtml/part08/sect_9.3.4.html)), and record a `NetDeny` audit entry. `dicom.rs` gains `build_associate_rj_ex(result, source, reason)`; `build_associate_rj(reason)` stays as the ACSE wrapper.
- **Negotiation (O2).** `negotiate_pres_context` becomes table-driven (`SCP_STORAGE_POLICY`):
  - Verification;
  - the seven storage SOP classes `dicom.rs` already names: SC, CT, MR, DX-for-presentation, 12-lead ECG, ambulatory ECG, BP waveform;
  - × {Implicit VR LE, Explicit VR LE}.

  Compressed transfer syntaxes and C-FIND/C-MOVE/MWL stay rejected and are declared as such (MED-16 is optional).

**Rejected alternatives:**
- Keep raw data sets and add a post-processor: it violates "store what your own parser can read" and leaves PACS interchange broken.
- Accept any SOP class opaquely: the conformance statement would have to claim unknown IODs.
- Keep UID filenames and wait for EFS2 v6: every real C-STORE fails until then.

### D4. `dicom_part10.rs` is a leaf module (`C-DICOMPART10`, produced)

`dicom_part10.rs` uses only `core` and `alloc`, and is unconditional like `dicom_geom.rs`, because the unconditional `medimg.rs` uses it (`src/kernel/mod.rs:42-46`). It holds:

- the meta builder and parser;
- a data-set walker for Implicit VR LE and Explicit VR LE, which skips undefined-length SQ items and delimiters, and has a depth cap and a bounds-checked length on every element;
- `dataset_identity`.

It has its own error type, so it does not drag in `dicom.rs`. `medimg::DicomImage::from_file_data` and `to_file_data` are re-based on it, which fixes N8 and gives medimg host coverage without mounting its `spin`/`zeroize`/`security_config` dependencies. EGRESS EG-17's de-identifier walks data sets with the same walker instead of writing a second parser.

**Rejected:** extending `dicom.rs`, which is feature-gated on `dicom` while `medimg` is not, and is already 1464 lines.

### D5. Sans-IO protocol cores (host tests + fuzzing of the real state machines)

- `dicom_assoc.rs`: `AssocMachine::on_bytes(&mut self, &[u8]) -> Actions`, where the actions are `Send(Vec<u8>)`, `StoreBegin{ctx, sop_class, sop_instance, ts}`, `StoreChunk(range)`, `StoreEnd`, `StoreAbort`, `Close{after_flush}` and `Audit(AuditTag)`.
- `phd_session.rs`: the 20601 manager finite-state machine.
- `mllp_policy.rs`: the ACK decision.

`dicom_scp.rs`, `ieee11073d.rs` and `mllpd.rs` keep TCP accept, per-IP caps, TLS, the revocation sweep, session binding and FS calls. They feed decrypted bytes into the core and execute the actions.

**Rejected:** `#[path]`-mounting the real listener files with shims for `net::TcpServer`, `tls::TlsSession` and the `static mut` globals. That shim surface is larger than the logic under test. It would also couple MED to NET's and CI's mounting work on `net.rs` and `tls.rs`.

### D6. The FHIR surface is one table (finding -04, -05, security-18)

`const FHIR_REST_SURFACE: &[FhirRoute]` (method, path, resource type, FHIR interaction code, scope, handler) drives both `register_https_routes` and `build_capability_statement`. A host test asserts set-equality through the existing https shim in `tests/kernel_unit_tests.rs`.

- **DeviceDefinition** gets `read` at `/fhir/DeviceDefinition/<id>` and `search-type` at `/fhir/DeviceDefinition`. The search-type route returns a `Bundle` of type `searchset` with total 1 ([FHIR R4 http](https://hl7.org/fhir/R4/http.html#search)). The `id`, manufacturer, model and version come from `crate::kernel::branding::{MODEL, MANUFACTURER, FIRMWARE_VERSION, DISPLAY_NAME}`. The SNOMED type and `safety` codings are emitted only when new `branding.yaml` keys provide them, because they are regulatory claims about intended use.
- **`rest.security.service`** is `Certificates` ([restful-security-service](https://hl7.org/fhir/R4/valueset-restful-security-service.html)), never `SMART-on-FHIR`.
- **`software.version`** is `FIRMWARE_VERSION`. **`date`** comes from a new `build.rs` constant `BUILD_DATE_UTC`, derived from the commit timestamp so builds stay reproducible.
- **Search parameters** (`_id`, `_format`) are advertised only after AUDIT-8 splits the path from the query.

**Rejected:** implementing Patient/Observation read/search to make the old statement true. That is a product decision (O3): the device holds no Patient store, and clinical data is better pushed as a FHIR client.

### D7. IEEE 11073: standards-correct wire first, decoding second (finding -07, N1, O4)

MED-1 makes the APDU layer match 20601 and adds golden fixtures. These are hand-assembled from the 20601/10415 Annex example exchange (for example the weighing-scale AARQ `E2 00 00 32 80 00 00 00 00 01 00 2A 50 79 00 26 …`, **verify byte-for-byte against the standard before committing**) and cross-checked against a capture from Antidote's TCP agent plugin ([`plugin_tcp_agent.c`](https://github.com/signove/antidote/tree/master/src/communication/plugin)).

With MED-1 alone, the manager is receive-and-audit only, but truthful:
- a dev-config-id in `KNOWN_STD_CONFIGS` gets `accepted`;
- any other dev-config-id gets `accepted-unknown-config`, and the agent's `MDC_NOTI_CONFIG` report is answered with ConfigReportRsp `unsupported-config`.

MED-9 (owner-gated) then adds `phd_std_configs.rs`. It covers the four standard configurations Antidote can exercise: pulse oximeter `0x0190` (confirmed by Antidote's `pulse_oximeter_create_std_config_ID0190`), BP, weighing scale and glucose. The last three are **verify** items against 10407/10415/10417. It also adds MDER SFLOAT/FLOAT decoding with the special values NaN/NRes/±INF, and journals the raw event report plus decoded observations before sending the RORS. If the store fails, the manager sends ABRT instead of RORS, so the agent never believes the data was taken.

**Rejected alternatives:**
- A BT HDP/USB PHDC transport: HDP is deprecated upstream, and there is no BT HDP or PHDC driver.
- Removing the listener: no assured gateway path would remain.

### D8. Listener lifecycle, exposure and least privilege (APPX v02, N4, N5)

- **Stop that actually stops.** `stop()` sets `server.listen_port = 0`, following the sshd precedent (`sshd.rs:457-463`), so `net.rs` stops completing handshakes. `init()` restores the port.
- **Boot policy.** It is build-time (`branding.yaml` `medical_listeners_autostart`, default all compiled-in listeners), plus EFS2-4's PHI-store gate.
- **Runtime verbs.** `medical listen <mllp|dicom|ieee11073|all> start|stop|status` is not persisted, is audited as `ConfigChange`, and is registered in CONSOLE's privileged verb set and AGENT's never-delegable set, because it takes clinical data paths offline.
- **Peer scoping (O10).** `medical peers <proto> list|add <cidr>|del <id>` writes firewall rules through `firewall::add_rule_live` (dst port = listener port, comment `medical:<proto>`), on top of EGRESS EG-4's baseline.
- **Per-listener scopes.** `SCOPE_HL7_INBOUND`, `SCOPE_DICOM_STORE` and `SCOPE_PHD_INBOUND` are allocated in AUDIT's `scopes.rs` (`C-SCOPES`) and enforced by `session::identity_has_required_scope` (`session.rs:215`) right after the mTLS gate.

**Rejected alternatives:**
- A signed persisted listener policy file: availability-only, and it would add a `C-SIGNEDCONF` role for little gain.
- `medical … bind <ip>`: `TcpServer` binds a port on the single interface, so there is nothing to bind to.

### D9. Evidence comes from independent implementations, not mirrors (finding -11)

- **Interop tools.** `tools/medical_interop/` drives, over mTLS:
  - [pynetdicom](https://pydicom.github.io/pynetdicom/stable/) and [dcmtk `storescu`/`echoscu`](https://support.dcmtk.org/docs/storescu.html) with `+tls`;
  - [pydicom](https://pydicom.github.io/pydicom/stable/) and [dicom3tools `dciodvfy`](https://www.dclunie.com/dicom3tools/dciodvfy.html) on the retrieved files;
  - python-hl7 against the MLLP listener;
  - the [HL7 FHIR validator CLI](https://confluence.hl7.org/display/FHIR/Using+the+FHIR+Validator) on the served JSON;
  - Antidote's TCP sample agent through a host-side plaintext↔mTLS relay.
- **Evidence.** Results are recorded as `C-EVIDENCE` parts. They feed the new DICOM Conformance Statement ([PS3.2](https://dicom.nema.org/medical/dicom/current/output/chtml/part02/PS3.2.html)), the HL7 interface spec, the FHIR capability doc and the 11073 binding statement.
- **Licensing.** Host-side test tools link nothing into the kernel. `deny.toml`'s OpenSSL ban covers Rust crates; dcmtk/OpenSSL on the host is the same class of tool as the existing OpenSSL-backed `clients.py`.

---

## Contracts

**Consumed (by name, not redefined):**

- **`C-TIME`** (TIME): `wallclock::now_unix_secs()` and `quality()` for journal records; the fallible HL7 ACK timestamp from TIME Task 9.
- **`C-FSHEALTH`** (EFS2): `fs::phi_store_ready()`, `FsError::{Io, ReadOnly, QuotaExceeded, Busy}`, `seal_path`, `path_class`.
- **`C-BLK`** (OTA): consumed only indirectly, through EFS2-8 flush ordering. No direct calls.
- **`C-AUDITAPI`** (AUDIT): `audit::enter_actor(Actor::MtlsPeer{fp})`, `audit::record(AuditEvent{…instance…})`.
- **`C-SCOPES`** (AUDIT): scope bit allocation in `src/kernel/scopes.rs`.
- **`C-AUDITSHIM`, `C-QEMUHARNESS`, `C-EVIDENCE`, `C-FEATUREMATRIX`** (CI).
- **`C-SVC`** (SVC): listener servicing during GUI/Python/LLM. Needed for MED-15 latency budgets. MED calls nothing new.
- **`C-FAULT`** (FAULT): `supervisor::heartbeat(ServiceId)`. MED-10 adds a `MedicalListeners` id, or asks FAULT to add it. The proven `safe_reset` path is used for the reboot-persistence board check.
- **`C-NET`** (NET): `ipv4_config()` for the on-link default peer scope and off-link soak peers.
- **`C-UCFCHECK`** (TRUTH).
- **`C-KEYROLES`** (KEYS): `PinManifestVerify`, touched only through the existing `tls_pinfile` path.
- **`C-TLSVERIFY`** (EGRESS EG-14): client-certificate validity on the mTLS listeners.

Not contracts, but MED also depends on these workstream tasks: EGRESS EG-4 `net::register_bound_listener(proto, port)`, EGRESS EG-17 `phi_store` index append, AUDIT-8 query routing and response streaming, and TRUTH Task 12 for the `medical` CLI strings.

**Produced (MED-owned; proposed for the roadmap contract list):**

`C-MEDJOURNAL`. Pure part: `src/kernel/med_journal.rs`, leaf, `core`+`alloc`. Glue: `src/kernel/med_store.rs`.
```rust
pub enum RecordKind { Hl7V2 = 1, PhdEventReport = 2 }
pub struct RecordHeader { pub kind: RecordKind, pub seq: u64, pub wall_unix: u64 /* 0 = clock unset */,
    pub time_quality: u8, pub peer_fp8: [u8; 8], pub ctrl_id: ([u8; 64], u8), pub body_len: u32,
    pub body_sha256: [u8; 32] }
pub enum JournalError { Truncated, BadMagic, BadLength, DigestMismatch, TooLarge }
pub fn encode_record(h: &RecordHeader, body: &[u8], out: &mut alloc::vec::Vec<u8>) -> Result<(), JournalError>;
pub fn decode_next(buf: &[u8]) -> Result<Option<(RecordHeader, &[u8], usize)>, JournalError>; // torn tail -> Ok(None)
pub struct SegmentPolicy { pub max_segment_bytes: u32, pub max_segments: u16 }
pub fn segment_name(kind: RecordKind, seg: u32) -> [u8; 18];            // "hl7-00000042.mjr"
pub fn should_rotate(cur_len: u64, next_len: usize, p: &SegmentPolicy) -> bool;
// med_store.rs (kernel glue; not host-mountable)
pub enum StoreError { NotReady, Quota, Io, Busy, TooLarge }
pub struct JournalPos { pub seg: u32, pub offset: u64 }
pub fn journal_append(kind: RecordKind, ctrl_id: &[u8], peer_fp: &[u8; 32], body: &[u8]) -> Result<(u64, JournalPos), StoreError>;
pub fn journal_read(kind: RecordKind, from: JournalPos, out: &mut alloc::vec::Vec<u8>) -> Result<Option<(RecordHeader, JournalPos)>, StoreError>;
pub fn journal_stat(kind: RecordKind) -> (u64 /*records*/, u64 /*bytes*/, JournalPos /*consumer cursor*/);
```
Consumers: EGRESS EG-17 (index, purge/erase/export, HL7 PID masking over `journal_read`), PYGUI and application Python (the `hl7.journal_read` shim), and AI/RAG if they ever ingest HL7.

`C-DICOMPART10` (`src/kernel/dicom_part10.rs`, leaf, unconditional):
```rust
pub enum VrEncoding { ImplicitLe, ExplicitLe }
pub enum Part10Error { Truncated, BadPreamble, BadMeta, BadLength, DepthExceeded, UidInvalid }
pub struct Element<'a> { pub tag: (u16, u16), pub vr: Option<[u8; 2]>, pub value: &'a [u8], pub depth: u8 }
pub enum WalkControl { Continue, Stop }
pub fn walk_dataset(data: &[u8], enc: VrEncoding, f: &mut dyn FnMut(&Element<'_>) -> WalkControl) -> Result<usize, Part10Error>;
pub struct DatasetIdentity { pub sop_class_uid: alloc::string::String, pub sop_instance_uid: alloc::string::String }
pub fn dataset_identity(data: &[u8], enc: VrEncoding) -> Result<DatasetIdentity, Part10Error>;
pub struct FileMeta<'a> { pub sop_class_uid: &'a str, pub sop_instance_uid: &'a str, pub transfer_syntax_uid: &'a str,
    pub implementation_class_uid: &'a str, pub implementation_version_name: &'a str, pub source_ae: Option<&'a str> }
pub fn build_file_meta(m: &FileMeta<'_>, out: &mut alloc::vec::Vec<u8>);          // preamble + "DICM" + group 0002
pub struct ParsedMeta { pub sop_class_uid: alloc::string::String, pub sop_instance_uid: alloc::string::String,
    pub transfer_syntax_uid: alloc::string::String, pub dataset_offset: usize }
pub fn parse_file_meta(data: &[u8]) -> Result<ParsedMeta, Part10Error>;
pub const NEXUSAI_IMPLEMENTATION_CLASS_UID: &str; // 2.25.<uuid> (O8)
```
Consumers: `dicom_scp.rs`, `medimg.rs`, EGRESS `deid.rs` (EG-17), and the fuzz target `dicom_part10`.

---

## Tasks

Host test command for all host tests below: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`. Every commit uses a conventional-commit subject and ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Several touched files carry other people's uncommitted work: `src/kernel/cli.rs`, `Makefile`, `micropython_port/nexusai_mp.c` and `tests/kernel_unit_tests.rs` are all `M` in `git status`. Stage hunks explicitly; never stage whole files.

### MED-1 — IEEE 11073-20601 wire-format conformance (can start now)
- **Files:**
  - `src/kernel/ieee11073.rs`: constants `:54-114`, `DeviceSpecialization` `:120-146`, choice/result codes `:150-185`, `build_aarq` `:335-374`, `build_aare`/`build_aare_rejected` `:380-409`, `build_prst_measurements` `:448-523`, `parse_aarq` `:649-713`, `parse_prst_event_report` `:752+`, inline tests `:816-1060`;
  - `src/kernel/ieee11073d.rs`: `handle_aarq` `:813-860`, PRST dispatch `:672-700`, the ASSOCIATION POLICY header `:50-80`;
  - `tests/kernel_unit_tests.rs`: `ieee11073_gap_tests` `:921-1108`;
  - new `tests/fixtures/ieee11073/{aarq_weighing_scale_ext.bin, aare_accept_unknown_config.bin, prst_scan_fixed_weight.bin, prst_config_report.bin}`;
  - `tools/medical_test_env/clients.py`: constants `:66-84`, `build_aarq` `:346`, `build_confirmed_scan_prst` `:371`, and the suite's AARE/RORS checks;
  - `micropython_port/ieee11073.py` and `docs/python_api/ieee11073.md`, if they expose the agent builders.
- **Approach:**
  1. Replace the choice, notification, AssociateResult (0–8), ConfigResult and nomenclature constants with the reference values listed in N1, each with a one-line `// src: <URL>` comment.
  2. Rewrite `parse_aarq` to read `DataProtoList{count, length}` and decode `PhdAssociationInformation` from the 20601 entry's `data-proto-info`: protocol-version u32, encoding-rules u16 (MDER bit required), nomenclature u32, functional-units u32, system-type u32, system-id OCTET STRING, dev-config-id u16, data-req-mode-capab (u16 + u8 + u8), option-list (count + length). `AarqInfo` gains `system_id` and `encoding_rules`.
  3. Map errors to the correct results: unsupported assoc version → 8; no 20601 entry or no MDER → 4 or 5.
  4. `build_aare(result, manager_system_id: &[u8; 8])` emits `selected-data-proto` with a manager `PhdAssociationInformation` (system-type manager, dev-config-id 0). The manager system-id is an EUI-64 derived from the NIC MAC (EUI-48 with `FF FE` inserted).
  5. The PRST decode strips and checks the OCTET STRING length. `ScanReportInfoFixed` uses SEQUENCE OF total length and parses `handle + obs-val-data`.
  6. Rewrite the agent-side builders (used by tests and Python only) to the same standard layout with MDER SFLOAT values.
  7. The manager's association answer follows D7 (`KNOWN_STD_CONFIGS` → accepted; otherwise accepted-unknown-config, then `unsupported-config` to the config report). Rewrite the policy header truthfully.
- **Tests:**
  - Host: `ieee11073_annex_aarq_weighing_scale_parses`, `ieee11073_aare_layout_matches_annex`, `ieee11073_confirmed_event_report_choice_is_0x0101`, `ieee11073_noti_config_is_3356_scan_fixed_is_3357`, `ieee11073_unsupported_assoc_version_rejects_with_8`, `ieee11073_prst_octet_string_length_checked`, `ieee11073_scan_fixed_sequence_of_total_length`, `ieee11073_nomenclature_matches_reference_table`, `mder_sfloat_roundtrip_and_specials`.
  - QEMU: `make test-medical-e2e` with the rewritten `clients.py` (AARE payload is 44 bytes with result 0 or 3; a confirmed report with choice `0x0101` gets a RORS).
  - Interop: MED-13, with Antidote.
- **Size:** M. **Depends on:** none. Coordinate with AUDIT-7, which edits `ieee11073d.rs:915-925`.
- **Commits:** `fix(ieee11073): align APDU codes and nomenclature with 11073-20601`; `fix(ieee11073d): standards-shaped AARE and truthful association results`; `test(medical-e2e): drive 11073 with Annex-shaped APDUs`.

### MED-2 — FHIR surface truth: one route table, truthful CapabilityStatement and DeviceDefinition
- **MED-2a (can start now):**
  - `src/kernel/fhir.rs`: scope table doc `:29-35`, `build_capability_statement` `:672-727`, `sample_device_definition` `:729-742`, `DD_FIELD_TABLE` ~`:755-763`, route handlers `:1003-1031`, `register_https_routes` `:1082-1112`;
  - `build.rs` and `branding.yaml`: `BUILD_DATE_UTC` plus optional `fhir_device_type_{system,code,display}` and `fhir_device_safety_code`;
  - `src/main.rs:3873-3890`: the route log string comes from the table;
  - `tests/kernel_unit_tests.rs`: `fhir_gap_tests` from `:1109`, including `metadata_route_serves_capability_statement` at `:1364`;
  - `tools/medical_test_env/clients.py` `suite_fhir`.
- **MED-2b (after AUDIT-8):** add `_id`/`_format` search parameters and the `GET $graphql?query=` tests.
- **Approach:**
  1. Introduce `FHIR_REST_SURFACE` (D6).
  2. `register_https_routes` iterates it. The read path `/fhir/DeviceDefinition/<id>` is built once at registration and leaked to `&'static [u8]`, because `register_route_scoped` takes `&'static` paths (`https.rs:423-428`).
  3. `build_capability_statement` emits exactly the table's resources and interactions, plus `rest.security` (`Certificates`, a description of mTLS plus scope bits), `software`, `implementation` and `date`.
  4. Add `build_searchset_bundle(entries: &[&[u8]])`. The existing `build_bundle` (`fhir.rs:381`) only embeds Observations.
  5. Build the DeviceDefinition and `DD_FIELD_TABLE` from branding constants.
  6. Remove `SCOPE_FHIR_WRITE` from the public doc table's "Grants" column wording ("reserved; no route").
  7. Scope constants move under `C-SCOPES` when AUDIT lands it (re-exported from `fhir.rs`).
- **Tests:**
  - Host: `fhir_capability_matches_route_table` (set equality through the https shim), `fhir_capability_has_no_unrouted_resources`, `fhir_capability_security_is_certificates_not_smart`, `fhir_devicedefinition_from_branding`, `fhir_type_search_returns_searchset_bundle`, `fhir_read_by_id_route_registered`, and after AUDIT-8 `fhir_graphql_get_query_reaches_handler`.
  - QEMU: `suite_fhir` asserts that `/fhir/metadata` lists only DeviceDefinition, that `GET /fhir/Patient` returns 404, that read-by-id returns 200, and that search returns a Bundle.
  - Interop: MED-13, the FHIR validator.
- **Size:** M. **Depends on:** AUDIT-8 (for MED-2b); `C-SCOPES` (optional re-export).
- **Commits:** `fix(fhir): derive CapabilityStatement from the registered route table`; `fix(fhir): DeviceDefinition from branding, searchset Bundle for type search`.

### MED-3 — OMOP vocabulary check and medimg scope truth (can start now)
- **Files:**
  - `src/kernel/omop.rs`: `loinc_to_concept_id` `:223-252`; the RxNorm/ICD-10-CM/SNOMED/CPT tables at `:1054`, `:1283`, `:1342` and `cpt_to_concept_id`;
  - `tests/kernel_unit_tests.rs`: the mount at `:22193`, plus a new `omop_vocab_tests`;
  - new `tools/omop/extract_concept_subset.py`;
  - new `tests/fixtures/omop/concept_subset_loinc_rxnorm.csv` with a provenance header (Athena release, `VOCABULARY.csv` versions);
  - `src/kernel/medimg.rs:1-5` header;
  - new `docs/compliance/validation/MEDIMG_OMOP_VERIFICATION.md`, a verification protocol for the Class C imaging path and the vocabulary subsets;
  - `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md:96-100`, which links that protocol.
- **Approach:**
  1. Add a uniqueness test over each table; unit-alias tables such as `/min` and `{breaths}/min` → 8541 are exempted explicitly.
  2. Fix `4544-3` to the Athena standard concept for Hematocrit. Look it up in Athena; `3023314` is expected, **verify**.
  3. The extractor reads an operator-downloaded Athena `CONCEPT.csv` and emits only the rows the tables use.
  4. The host test compares every table arm with the fixture (concept id, `standard_concept = 'S'`, `invalid_reason` empty).
  5. The LOINC/RxNorm fixture is committed. SNOMED/ICD-10-CM/CPT rows are checked only when `NEXUSAI_OMOP_ATHENA_DIR` is set (O11, licensing).
  6. Correct the medimg header to "Part 10 reader/writer via `dicom_part10`; 8/16-bit uncompressed only" (after MED-4).
- **Tests:** host `omop_concept_ids_unique_per_table`, `omop_loinc_rxnorm_match_athena_fixture`, `omop_licensed_vocabs_match_local_athena` (skipped when the env var is unset, and printed as skipped).
- **Size:** S. **Depends on:** none (the header wording follows MED-4).
- **Commit:** `fix(omop): unique LOINC concept ids, Athena-fixture check for bundled subsets`.

### MED-4 — `dicom_part10.rs`: Part 10 meta, data-set walker, identity (can start now)
- **Files:**
  - new `src/kernel/dicom_part10.rs`;
  - `src/kernel/mod.rs:42-48`: unconditional `pub mod dicom_part10;`, with the same comment rationale as `dicom_geom`;
  - `src/kernel/medimg.rs`: `from_file_data` `:467-~700`, `to_file_data` `:756-~850`, the writer helpers `:384-447` move or are re-used;
  - `tests/kernel_unit_tests.rs`: a new `#[path]` mount plus `dicom_part10_tests`;
  - new `fuzz/fuzz_targets/dicom_part10.rs` (registered in MED-11).
- **Approach:**
  1. Implement `C-DICOMPART10`. The walker bounds-checks every length with `checked_add` and caps SQ nesting at 8.
  2. `(FFFE,E000)`/`(FFFE,E00D)`/`(FFFE,E0DD)` items and delimiters are handled for undefined lengths.
  3. Explicit VR uses the long-length VR set (OB, OD, OF, OL, OW, SQ, UC, UR, UT, UN).
  4. `dataset_identity` stops at the first tag greater than (0008,0018).
  5. `medimg::to_file_data` uses `build_file_meta` with (0002,0003) present and the NexusAI implementation UID, fixing N8. `from_file_data` uses `parse_file_meta` and the walker. `dicom_geom::validate_pixel_geometry` stays the pixel-bounds gate.
- **Tests:**
  - Host: `part10_meta_roundtrip_required_elements`, `part10_meta_group_length_correct`, `part10_rejects_missing_dicm`, `walker_implicit_le_undefined_length_sq`, `walker_explicit_le_long_vr_lengths`, `walker_depth_cap`, `walker_length_overflow_rejected`, `identity_found_before_pixel_data`, `medimg_to_file_data_has_instance_uid_and_impl_uid`.
  - A pydicom-generated golden file `tests/fixtures/dicom/sc_explicit_le.dcm` (synthetic, no PHI; generator script `tests/fixtures/dicom/make_fixtures.py`) must parse.
- **Size:** M. **Depends on:** O8 (UID root; a placeholder constant is acceptable until decided).
- **Commits:** `feat(dicom): pure Part 10 meta builder/parser and data-set walker`; `fix(medimg): Part 10 output with instance and implementation UIDs`.

### MED-5 — DICOM SCP: Part 10 streaming store, status mapping, discard mode, Called-AE, negotiation table
- **Files:**
  - `src/kernel/dicom_scp.rs`: module header `:1-97`, constants `:107-157`, `DicomScpConn` `:160-228` (new fields `staging: Vec<u8>`, `part_path`, `store_reject: Option<u16>`, per-context `(id, abstract_syntax_idx, ts_idx)`), `stop` `:312-324`, `handle_associate_rq` `:790-907`, `handle_cstore_rq` `:1080-1152`, `handle_data_pdv` `:1154-1276`, `store_dataset` `:1287-1299` (removed);
  - `src/kernel/dicom.rs`: `negotiate_pres_context` `:692-705` → the `SCP_STORAGE_POLICY` table; RJ constants `:786-811` plus `build_associate_rj_ex` and service-user reasons 1/2/3/7; new status constants `A701/A702/A703/C001/C002`;
  - `build.rs` and `branding.yaml` (`dicom_ae_title`);
  - `src/kernel/cli.rs` `medical dicom` (`:33700-33769`): `list [n]`, `show <n>` (meta only: SOP class name, instance UID, TS, size, sealed status), `purge-incoming`;
  - `tools/medical_test_env/clients.py`: the called AE in `DICOM_ASSOCIATE_RQ` becomes `NEXUSAI_SCP`, and the seed moves to `tests/fixtures/dicom/`. `fuzz/corpus/dicom_parser/seed_associate_rq.bin` calls `PACS`, and that seed stays as a fuzz seed.
- **Approach:** implement D3 in the MED-6 sans-IO core, then map the actions in the shell:
  - `StoreBegin` → `fs::create_file_path(part, meta)`;
  - `StoreChunk` → staging plus `fs::append_file_path` at 1 MiB;
  - `StoreEnd` → identity check, `seal_path`, `rename_path`, EG-17 index, audit;
  - `StoreAbort` → `delete_path`.

  `FsError` classes map to `A701/A702/A703`. `phi_store_ready()` is checked at `StoreBegin`, so the status is `A701` before any byte is written. A global in-flight budget (`MAX_INFLIGHT_STAGING = 4 MiB`) covers all connections, and a connection that would exceed it gets `A700` for that store. The Called-AE check runs before negotiation. `init()` purges `.incoming`.
- **Tests:**
  - Host, on the MED-6 core: `cstore_rsp_after_last_fragment_on_reject`, `cstore_sop_class_mismatch_a900`, `cstore_instance_mismatch_c001`, `cstore_store_error_maps_to_a7xx`, `called_ae_mismatch_rj_1_1_7`, `explicit_vr_le_ct_accepted`, `jpeg_ts_rejected_with_result_4`, `hashed_filename_is_32_bytes`, `inflight_budget_enforced`.
  - QEMU: MED-12 cases.
  - Interop: MED-13, pynetdicom/dcmtk.
- **Size:** L. **Depends on:** MED-4, MED-6, EFS2 (`C-FSHEALTH`, EFS2-4), EGRESS EG-17 (the index; stub until it lands), AUDIT-7 (instance attribution), O2, O6, O9.
- **Commits:** `fix(dicom_scp): answer C-STORE after the data set, never abort on rejected stores`; `feat(dicom_scp): stream Part 10 files with hashed names and PS3.4 status classes`; `feat(dicom_scp): validate Called AE title (A-ASSOCIATE-RJ reason 7)`; `feat(dicom): table-driven storage negotiation incl. Explicit VR LE`.

### MED-6 — Sans-IO DICOM association core (`dicom_assoc.rs`) with malformed-PDU coverage
- **Files:** new `src/kernel/dicom_assoc.rs`, gated `#[cfg(feature = "dicom")]` and mounted like `dicom.rs` in `tests/kernel_unit_tests.rs:553`; `src/kernel/dicom_scp.rs`, whose `service_conn` `:442-705`, `handle_pdu` `:707-788`, `handle_pdata` `:909-960` and `handle_command_pdv` `:962-1078` move into the core; `tests/kernel_unit_tests.rs` gets `dicom_assoc_tests`.
- **Approach:**
  1. Move the PDU reassembly (`RX_BUF_CAP`), PDV walk, command reassembly (`CMD_BUF_CAP`), association state, context table and DIMSE dispatch into `AssocMachine`.
  2. The shell keeps TCP/TLS/mTLS/session/revocation, the per-IP caps and FS.
  3. This first commit makes no behaviour change: the existing QEMU C-ECHO suite must pass unchanged. MED-5 then changes behaviour inside the core.
- **Tests:** host `assoc_echo_happy_path`, `pdu_length_over_cap_aborts_reason_6`, `pdata_before_associate_aborts`, `duplicate_associate_rq_aborts`, `pdv_on_unaccepted_context_aborts`, `data_pdv_before_command_aborts`, `command_over_cmd_cap_aborts`, `split_pdu_across_reads_reassembles`, `release_rq_gets_rp_and_close_after_flush`; property test: any byte sequence yields no panic and bounded memory (the same corpus as MED-11).
- **Size:** L. **Depends on:** none for the refactor; C-AUDITSHIM if the audit actions are asserted through the real `audit.rs`.
- **Commit:** `refactor(dicom_scp): extract a sans-IO association core for host tests and fuzzing`.

### MED-7 — `med_journal.rs` and `med_store.rs` (`C-MEDJOURNAL`)
- **Files:** new `src/kernel/med_journal.rs` (unconditional leaf), new `src/kernel/med_store.rs` (`#[cfg(any(feature = "mllp", feature = "ieee-11073"))]`), `src/kernel/mod.rs`, `tests/kernel_unit_tests.rs` (`med_journal_tests`), `branding.yaml`/`build.rs` (`med_journal_segment_mib` default 4, `med_journal_max_segments` default 64).
- **Approach:**
  1. Implement D2.
  2. `journal_append`:
     - checks `fs::phi_store_ready()`;
     - encodes the record;
     - rotates by `should_rotate`, creating the next segment with `create_file_path`;
     - appends with `append_file_path`;
     - returns only after EFS2 reports success. Under EFS2-8 that is after `flush`.
  3. When the segment count reaches the cap, `journal_append` returns `Quota` and never deletes. The sequence number persists by scanning the last segment tail at `init`.
  4. The consumer cursor is a small file rewritten with `upsert_file_path`.
  5. EG-17 gets one index record per closed segment.
- **Tests:** host `journal_roundtrip`, `journal_torn_tail_is_end`, `journal_digest_mismatch_detected`, `journal_rotation_policy`, `journal_cap_returns_quota_not_overwrite`, `segment_name_fits_32`. With `C-AUDITSHIM`'s `fs_mem`: `store_append_fails_closed_on_read_only`, `store_seq_recovered_after_restart`.
- **Size:** M. **Depends on:** EFS2 (`C-FSHEALTH`, EFS2-8 for the durability claim), `C-TIME`, `C-AUDITSHIM`.
- **Commit:** `feat(med_store): append-only clinical message journal with torn-tail recovery`.

### MED-8 — MLLP: journal-before-AA, AR on store failure, ACK conformance, consumer API, scope gate
- **Files:**
  - `src/kernel/mllpd.rs`: ACK POLICY header `:37-63`, `init` `:178-236` (journal init), `stop` `:241-253`, the mTLS gate region `:430-470` (scope check), `handle_mllp_frame` `:537-660`;
  - new pure `src/kernel/mllp_policy.rs`;
  - `src/kernel/hl7.rs`: `ParsedMsh` `:458-471` adds MSH-15/MSH-16 and the MSH-9 trigger; `parse_msh` `LAST_NEEDED` 11 → 15;
  - `src/kernel/mllp.rs`: `AckCode` `:161-178` adds CA/CE/CR; `AckParams` `:181-205` adds `version`, `processing_id` and `trigger`; `build_ack` `:216-260` emits MSH-9 `ACK^<trigger>^ACK` and echoes MSH-11/MSH-12;
  - `src/kernel/cli.rs`: `medical hl7 journal stat|list [n]|verify|ack <seq>`;
  - `src/kernel/python.rs`: FFI `nexusai_hl7_journal_read(cursor_seg, cursor_off, buf, len)` and `nexusai_hl7_journal_ack(seq)` next to `nexusai_mllp_build_ack` `:9375-9460`;
  - `micropython_port/nexusai_mp.c` and `micropython_port/hl7.py` (`journal_read()`, `journal_ack()`);
  - `docs/python_api/hl7.md`;
  - `tests/kernel_unit_tests.rs`: `mllp_gap_tests` from `:568`, `hl7_gap_tests` `:686`, and a new `mllp_policy_tests`.
- **Approach:**
  1. Implement D1.
  2. Duplicate handling keeps a ring of the last 64 `(sending_app, sending_facility, control_id, sha256[..8])`. An identical body is answered AA without re-journaling. The same control id with a different body is journaled and logged `ctrl-reused`.
  3. The scope gate `SCOPE_HL7_INBOUND` sits right after the mTLS gate, as in MED-10.
  4. ACK text stays fixed and audit-approved (the PHI warning at `mllp.rs:196-205`). AR text is the constant `ACK_TEXT_STORE_UNAVAILABLE`.
  5. The Python consumer reads by cursor and acknowledges consumption. Acknowledged segments become purge-eligible for EG-17.
- **Tests:**
  - Host: `ack_aa_only_after_journal_ok`, `ack_ar_on_store_not_ready_quota_io_busy`, `ack_ae_on_parse_error_not_journaled`, `ack_closed_without_journal_when_clock_unset`, `enhanced_mode_ca_cr`, `ack_echoes_version_and_processing_id`, `ack_msh9_has_trigger`, `duplicate_same_body_not_rejournaled`, `ctrl_reuse_different_body_journaled`, `ack_text_never_payload_derived` (property: random bodies never appear in the ACK).
  - QEMU: MED-12 MLLP cases.
  - Interop: MED-13 python-hl7.
- **Size:** L. **Depends on:** MED-7, TIME Task 9, `C-AUDITAPI`, `C-SCOPES`, MED-10 (scope bits), O7.
- **Commits:** `feat(mllpd): journal inbound HL7 before AA; AR when the store is unavailable`; `feat(mllp): enhanced-mode commit ACKs and MSH-9/11/12 echo`; `feat(hl7): journal consumer API for Python`.

### MED-9 — 11073 manager: config exchange, value decoding, journal-before-RORS (owner-gated, O4)
- **Files:**
  - new pure `src/kernel/phd_session.rs` (the manager FSM: Unassociated → Associating → CheckingConfig → Operating → Disassociating);
  - new pure `src/kernel/phd_std_configs.rs` (standard configurations, the attribute-value-map decoders, MDER SFLOAT/FLOAT/AbsoluteTime);
  - `src/kernel/ieee11073d.rs`: its glue shrinks to TLS/TCP/journal;
  - `src/kernel/med_store.rs` (`RecordKind::PhdEventReport`);
  - `src/kernel/cli.rs`: `medical ieee11073 journal stat|list`;
  - `micropython_port/ieee11073.py` plus FFI for journal reads;
  - `tests/kernel_unit_tests.rs`: `phd_session_tests`.
- **Approach:**
  1. Known standard configurations are accepted directly.
  2. For an unknown configuration, the manager sends `accepted-unknown-config`, then decodes the extended config report (MDS object list; only Numeric metrics with fixed attribute-value-maps are supported). It replies ConfigReportRsp `accepted-config` or `unsupported-config`.
  3. In the Operating state, ScanReportInfoFixed and Var reports are decoded into `PhdObservation { handle, mdc_type, unit, value, time }`.
  4. The raw event report and the decoded summary are journaled, and **then** the RORS is sent. If the store fails, the manager sends ABRT.
  5. Unconfirmed reports are journaled best-effort. The binding statement recommends confirmed mode.
  6. Values never enter logs or audit (the policy at `ieee11073d.rs:21-23`).
- **Tests:** host `phd_std_config_0190_spo2_decode`, `phd_unknown_config_roundtrip_accepted`, `phd_unsupported_object_rejected_config`, `phd_rors_only_after_journal_ok`, `phd_store_failure_aborts`, `sfloat_nres_nan_inf_decode`. The Antidote captures from MED-13 are committed as fixtures.
- **Size:** L. **Depends on:** MED-1, MED-7, O4.
- **Commit:** `feat(ieee11073d): standard and extended configuration handling with journaled observations`.

### MED-10 — Listener lifecycle, exposure and per-listener scopes (APPX v02, N4, N5, N9)
- **Files:**
  - `src/kernel/mllpd.rs:241-253`, `src/kernel/dicom_scp.rs:312-324` and `src/kernel/ieee11073d.rs:249-260` (`stop` zeroes `listen_port`; `init` restores it and calls EG-4's `net::register_bound_listener`);
  - `src/main.rs:3900-3960` (the autostart list and EFS2-4's gate);
  - `build.rs` and `branding.yaml` (`medical_listeners_autostart`);
  - `src/kernel/cli.rs` `handle_medical_command` from `:33339`: `medical listen …`, `medical peers …`, and removal (or a real TLS SCU) of `medical dicom ping` `:33733-33764`;
  - `src/kernel/scopes.rs` (C-SCOPES; until it lands, `session.rs:50-61` bits 10–12);
  - the mTLS gates at `mllpd.rs:430-470`, `dicom_scp.rs` (the same region inside `service_conn`) and `ieee11073d.rs` (the same);
  - `tools/medical_test_env/provision.py` (grants the new scope bits);
  - `HANDBOOK.md` (listener table) and `docs/ondevice_handbook/medical.md`, coordinated with TRUTH Task 12.
- **Approach:**
  1. Implement D8.
  2. Every verb emits a `C-AUDITAPI` `ConfigChange` record with the console actor.
  3. `medical peers add` creates an allow rule scoped to `dst_port` plus the source CIDR. After EG-4, the baseline for medical ports is whatever O10 decides, and peers narrow it.
  4. The scope check runs once per session after the handshake. A missing scope closes the connection with `AuthFailure` and the audit resource `mllp_scope`, `dicom_scope` or `phd_scope`.
  5. `supervisor::heartbeat(ServiceId::MedicalListeners)` runs from each `poll()` when running (`C-FAULT`).
- **Tests:**
  - Host: `stop_zeroes_listen_port` (a pure helper), `peer_rule_built_for_port_and_cidr`, `scope_bits_distinct_and_documented`.
  - QEMU: MED-12, in which `medical listen dicom stop` → the host connect gets RST or times out, then `start` → C-ECHO passes, and a FHIR-only client certificate against MLLP → closed and audited.
- **Size:** M. **Depends on:** EGRESS EG-4, `C-SCOPES`, `C-AUDITAPI`, EFS2-4, CONSOLE/AGENT (verb registration), O10.
- **Commits:** `fix(medical): stop() stops accepting TCP; operator start/stop verbs`; `feat(medical): per-listener mTLS scope bits`; `feat(medical): peer CIDR scoping for medical ports`.

### MED-11 — Fuzz the real decoders and protocol cores (finding -10)
- **Files:**
  - `fuzz/Cargo.toml`: new bins `mllp_decoder`, `mllp_policy`, `ieee11073_apdu`, `phd_session`, `dicom_part10`, `dicom_assoc`, `med_journal`;
  - `fuzz/fuzz_targets/*.rs`: each `#[path]`-mounts the real module with the minimal `mod kernel` shim pattern from `fuzz_targets/hl7_parser.rs:1-20`;
  - `fuzz/corpus/<target>/`: seeds from the MED-1/4/6 golden fixtures and the existing `fuzz/corpus/dicom_parser` seeds;
  - `.github/workflows/fuzz-nightly.yml:14` (matrix);
  - `docs/compliance/UCF_CONTROLS.yaml` FUZZ-001 (`:1027-1062`: description, implementation, references, and notes, which are stale and claim the harnesses re-implement parsers), followed by `ucf_export.py --emit`.
- **Approach:**
  1. Each target asserts no panic, bounded allocation (via `-rss_limit_mb`), and structural invariants. Examples: `decode_next` never returns a slice past the input; `AssocMachine` memory stays ≤ `RX_BUF_CAP + CMD_BUF_CAP + staging`.
  2. The `mllp_decoder` target feeds split chunks to `MllpDecoder::feed` and drains `take_message`.
  3. The webhook copy is SUPPLY's (testing-ci-release-08).
  4. The `webhook_url` matrix entry stays untouched here.
- **Tests:** CI Task 7 builds the fuzz crate. Locally: `cd fuzz && cargo +nightly fuzz run <t> -- -runs=200000` for each new target before merging. A crash becomes a host regression test plus an ANOMALY_LOG entry (COMPLY process).
- **Size:** M. **Depends on:** MED-1, MED-4, MED-6, MED-7, MED-8 (targets land with their modules); CI Task 7.
- **Commit:** `test(fuzz): fuzz MLLP, 11073, Part 10, journal and the DICOM association core`.

### MED-12 — QEMU end-to-end: C-STORE, negative paths, journal, lifecycle; wired into CI
- **Files:**
  - `tools/medical_test_env/run_e2e.sh` (boot through `C-QEMUHARNESS` so console commands can be issued);
  - new `tools/qemu_harness/scenarios/medical.py`;
  - `tools/medical_test_env/clients.py`: new suites `suite_dicom_store`, `suite_dicom_negative`, `suite_mllp_journal`, `suite_lifecycle`, and extended `suite_ieee11073`/`suite_fhir`;
  - `tools/medical_test_env/provision.py`: a second, FHIR-only client certificate for the scope-negative case;
  - `Makefile` `test-medical-e2e` (`:3752-3759`);
  - the CI Linux QEMU job from CI Task 16, adding the `qemu:test-medical-e2e` evidence part;
  - `Cargo.toml` (new `medical-test-hooks` feature: a `medical test store-fail on|off` hook; must never appear in any bundle, with a C-FEATUREMATRIX policy entry that forbids it in `board-*`/`medical-device`);
  - `tools/medical_test_env/README.md`.
- **Approach and cases:**
  - **DICOM store:** SC with a 64-character UID; Explicit VR LE CT of 8 MiB. Stored bytes are verified through `medical dicom show <n>`, which prints meta plus the SHA-256 of the data-set part; the host compares that with the SHA-256 of what it sent.
  - **DICOM negative:**
    - wrong Called AE → RJ `01 01 07`;
    - SOP class mismatch → RSP `A900` after the data, with the association still alive;
    - missing instance UID → `0110`;
    - PDU length header over the cap → A-ABORT reason 6;
    - a PDV on an unaccepted context → A-ABORT;
    - data before the command → A-ABORT;
    - `store-fail on` → `A701`.
  - **MLLP:** AA with `medical hl7 journal stat` +1; `store-fail on` → AR with no journal growth; MSH-15 = AL → CA; the same message twice → one journal record.
  - **11073:** Annex-shaped weighing-scale AARQ → AARE; the config report → `unsupported-config` (MED-1) or `accepted-config` (MED-9); a confirmed scan → RORS.
  - **Lifecycle:** stop/start; the FHIR-only certificate against MLLP → closed.
  - **FHIR:** the MED-2 assertions.
- **Tests:** these cases are the tests. `make test-medical-e2e` → `run_e2e: PASS`. The CI evidence part must record `pass`.
- **Size:** M. **Depends on:** C-QEMUHARNESS, C-EVIDENCE, CI Task 16, KEYS-5 (harness identity), MED-1/2/5/8/10.
- **Commits:** `test(medical-e2e): C-STORE and malformed-PDU cases`; `test(medical-e2e): MLLP journal, lifecycle and scope cases`; `ci: run the medical e2e scenario in the Linux QEMU job`.

### MED-13 — Interoperability harness against independent implementations
- **Files:** new `tools/medical_interop/`, containing:
  - `README.md`;
  - `requirements.txt` (pinned `pynetdicom`, `pydicom`, `hl7`);
  - `run_interop.sh`;
  - `dicom_interop.py`: pynetdicom echo/store over `ssl.SSLContext`; a dcmtk `storescu +tls` invocation when `storescu` is on PATH; retrieval of stored files over SFTP; `pydicom.dcmread` plus `dciodvfy` when available;
  - `hl7_interop.py`: python-hl7 builds ORU^R01/ADT^A01 with synthetic data and sends them over TLS MLLP, then parses the ACK with `hl7.parse` and checks MSA/MSH-9/MSH-12;
  - `fhir_validate.sh`: downloads a pinned `validator_cli.jar` release with a pinned SHA-256 and validates `/fhir/metadata`, a read and a search result with `-version 4.0.1`;
  - `phd_antidote_relay.py`: a plaintext localhost ↔ mTLS relay for Antidote's TCP sample agent, built from a pinned commit into `.cache/`, never vendored.

  Also: `Makefile` `test-medical-interop`; an optional `.github/workflows/medical-interop-nightly.yml`; and evidence through C-EVIDENCE into `dist/evidence/interop/<commit>/` plus a committed summary `docs/compliance/evidence/interop/README.md` that records the tool versions and the last-run commit.
- **Approach:**
  1. Each tool runs against the QEMU instance started by MED-12's harness, and against the board in MED-15 via `--host`.
  2. A tool that is missing is reported as `skipped (tool absent)`, never `pass`.
  3. Antidote captures (AARQ, config report, scan reports) are saved as MED-1/MED-9 fixtures.
- **Tests:** the harness is the test. Acceptance:
  - pynetdicom store Success, and `dcmread` on the retrieved file shows a correct meta;
  - `dciodvfy` reports no meta-header errors (IOD warnings are allowed for synthetic SC, and are listed);
  - the validator reports 0 errors;
  - python-hl7 parses every ACK;
  - Antidote reaches Operating and reports its measurements delivered (MED-9), or gets `unsupported-config` (MED-1).
- **Size:** L. **Depends on:** MED-1, MED-2, MED-5, MED-8, MED-12; KEYS-5 (server certificate for dcmtk/pynetdicom verification).
- **Commits:** `test(interop): pynetdicom/dcmtk, python-hl7, FHIR validator and Antidote harness`; `docs(compliance): record interop evidence summary`.

### MED-14 — Conformance documents and compliance-record updates
- **Files:**
  - new `docs/medical/DICOM_CONFORMANCE_STATEMENT.md` (PS3.2 structure: implementation model, AE specifications, association policies incl. the Called AE and max PDU, the SOP class × TS table, C-STORE status table, security: TLS 1.3 mTLS, port 11112 and its IANA name as corrected by TRUTH/v05);
  - new `docs/medical/HL7_V2_INTERFACE_SPEC.md` (ACK policy matrix, journal semantics, enhanced mode, message-size and connection limits);
  - new `docs/medical/FHIR_CAPABILITY.md` with a golden `docs/medical/fhir-capabilitystatement.json`, compared by the host test `fhir_capability_golden_is_current`;
  - new `docs/medical/IEEE11073_BINDING.md` (the 20601-over-TLS/TCP binding, supported configurations, confirmed-mode recommendation);
  - `docs/medical-protocols-client-tutorial.md` (rewrite `:9-14`, §2 `:365+` MLLP over TLS, §3 `:601+` DICOM 11112 TLS with Called AE, §4 `:838+` the 11073 TLS gateway binding, §6 `:1099+` pin-manifest/`zt add`/`zt scope-set` provisioning);
  - `docs/medical-protocols.md:560-575` (the `build_cfind_rq(message_id, sop_class_uid)` signature, `SOP_PATIENT_ROOT_QR`, and a note that the builders are SCU-side and not wired to a network client);
  - `docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md:84` (remove the CRC/sequence claim; integrity is the TLS AEAD plus 20601 invoke-id matching; `bluetooth_hci.rs` is not an 11073 transport);
  - `docs/PRODUCTION_READINESS.md` §"Medical Protocol Runtime Surface" (`:34-70`), keeping the literal `Status:** Blocked`;
  - `docs/compliance/UCF_CONTROLS.yaml` (new controls such as `MED-001` "Clinical data is acknowledged only after durable persistence" and `INT-001` "Interoperability conformance statements with external validation evidence"; IDs follow TRUTH's schema; FUZZ-001 per MED-11), followed by `python3 tools/compliance/ucf_export.py --emit` and `--check`;
  - `docs/compliance/RISK_FILE_14971.md` (the risk-control cells of H-09 and H-13, whose rows TRUTH creates);
  - `docs/python_api/{hl7,ieee11073,dicom,fhir}.md`.
- **Approach:**
  1. Each document states only what a MED task implemented and cites the test or evidence that proves it.
  2. UCF statuses move to `partial`/`implemented` only when `C-UCFCHECK` evidence paths exist.
  3. The `COMPLIANCE_*_CONTROLS.md` files are regenerated, never hand-edited.
- **Tests:** `ucf_export.py --check` passes. The host test pins the FHIR golden. TRUTH's stale-claim regression list gains "port 104", "BLE / USB-serial" and "SOP_CLASS_PATIENT_ROOT_QUERY".
- **Size:** M. **Depends on:** the tasks whose behaviour each document describes; TRUTH (`C-UCFCHECK`, the H-09/H-13 rows).
- **Commits:** `docs(medical): DICOM conformance statement, HL7 interface spec, FHIR capability, 11073 binding`; `docs: correct the medical client tutorial and protocol guide`; `docs(compliance): medical controls and risk-control updates`.

### MED-15 — `medical-device` 5B image and silicon soak (finding -09)
- **Files:**
  - `Makefile`: next to `LLM_BOARD_FEATURE` `:4892`, a new exported `BOARD_EXTRA_FEATURES ?=`. It is appended in the `image-orangepi-5b-llm` kernel-bin line (`:4933-4936`) and the SMP variant, and exported for the same sub-make reason documented at `:4904-4915`. There is also a new phony `image-orangepi-5b-medical`;
  - `tools/ci/feature_matrix.json` (C-FEATUREMATRIX: a `build`-mode entry for the exact shipping set);
  - `tools/medical_test_env/provision.py` (`--target board`, which prints the `zt add`/`zt scope-set` console lines and writes client material);
  - new `tools/medical_test_env/soak.py`, which runs:
    - an MLLP burst of N messages, recording ACK latency p50/p95/p99;
    - C-STORE of 1/8/64 MiB synthetic Explicit VR LE instances, recording throughput;
    - repeated 11073 sessions;
    - everything concurrently with a console `python` workload and `llm infer`;
    - and writes a `board:medical-soak` C-EVIDENCE part;
  - `docs/ORANGEPI_5B_BOARD.md` (a medical image section).
- **Approach:**
  1. Build the image, provision it on the console, run `clients.py --host <board-ip>`, `run_interop.sh --host <board-ip>` and `soak.py --host <board-ip> --hours 24`.
  2. Check the latency budgets from O12.
  3. Archive the transcripts through SOAK's runner.
- **Tests:** the board checks B1–B10 below.
- **Size:** L. **Depends on:** MED-5, MED-8, MED-10, MED-12, MED-13; SVC; FAULT; EFS2-4 and EFS2-8; KEYS-5; NET (off-link peers); SOAK; O1, O12.
- **Commits:** `build: BOARD_EXTRA_FEATURES and image-orangepi-5b-medical`; `test(medical): board soak driver with latency percentiles`.

### MED-16 — (optional, O2) C-FIND Study Root SCP
- **Files:** `src/kernel/dicom_assoc.rs` (C-FIND-RQ dispatch, pending responses); a new pure `src/kernel/dicom_index.rs` (a study/series/instance index built from `dataset_identity` plus selected Patient/Study attributes at store time; the index is PHI, so it lives under `/rec/dicom/.index` and is covered by EG-17); `dicom.rs` (`SOP_STUDY_ROOT_FIND` negotiation, C-FIND-RSP builders); send-path chunking in `dicom_scp.rs`, because `tls.send_app_data` truncates above the 4 KiB `tx_buf` (AUDIT N2) and multiple pending responses can exceed it.
- **Size:** L. **Depends on:** MED-5, MED-6, EG-17, O2.

### MED-17 — SMART naming truth (security-crypto-trust-18, O5)
- **Files:**
  - `Cargo.toml:244-247`: add `smart-backend-client = ["fhir-r4"]`; `smart-on-fhir = ["smart-backend-client"]` stays as a deprecated alias for one release; `medical-device` switches to the new name;
  - `src/kernel/mod.rs:191`, `src/kernel/cli.rs:11537`, `:33413-33417`, and the `python.rs:9746-9905` cfgs;
  - `docs/python_api/*`, `HANDBOOK.md` and the FHIR capability doc.
- **Approach:** a rename with an alias. The `medical status` line becomes "smart-backend-client: RFC 7523 client assertion (outbound only; the FHIR server authorises by mTLS scopes)". Server-side bearer validation (JWKS, `exp`/`aud`/scope) stays out of scope unless O5 says otherwise. If it is ever added, it needs `C-TIME`, EGRESS `C-TLSVERIFY` for the JWKS fetch, and AUDIT-8's `peer_scopes` on `HttpRequest`.
- **Tests:** CI C-FEATUREMATRIX builds both names; host `medical_status_no_server_smart_claim` (a string check, alongside TRUTH Task 12).
- **Size:** S. **Depends on:** O5.

---

## Board verification needs

**One flash covers B1–B10.** Image: `make image-orangepi-5b-medical`, which is `image-orangepi-5b-llm` with `BOARD_EXTRA_FEATURES=medical-device`, the release profile and the provisioned FS key. Prerequisites in the image: SVC, FAULT, EFS2-4/8 and KEYS-5 must have landed. The host laptop is on the 5B's wired LAN. The serial console follows the `orangepi-5b-serial-access` notes.

| # | Step (exact) | Expected | Failure means |
|---|---|---|---|
| B1 | Boot; read serial | `mllpd service-listening 0.0.0.0:2575`, the same for `dicomscp`/`ieee11073d`, and the FHIR routes line; `medical listen all status` → three `running` | Not listening means EFS2-4's PHI gate refused (run `fs health`, EFS2) or the build lacks the feature (check `BOARD_EXTRA_FEATURES` reached the sub-make) |
| B2 | Host: `provision.py --target board`; console: the printed `zt add <fp>` and `zt scope-set <fp> <mask>` lines | `zt add: ok`, `zt scope-set: ok` | A persist failure is an EFS2 or KEYS pin-manifest issue |
| B3 | Host: `clients.py --host <board-ip> --state-dir .state/medical_board` | All suites PASS, including C-STORE with a 64-character UID | A handshake fails → KEYS or TLS on silicon. A0-class failures → MED-5 or EFS2 on SD |
| B4 | Host: `run_interop.sh --host <board-ip>` | pynetdicom/dcmtk store success; retrieved files pass the `dcmread` meta checks; validator shows 0 errors; python-hl7 parses ACKs | An interop defect that QEMU did not reveal points at the timing or MTU path: capture pcap on the host |
| B5 | Host: `soak.py --mllp 1000`; console: `medical hl7 journal stat` | Records = the number of AAs received; no AR | A mismatch means journal-before-AA is broken (MED-8). AR means a store health issue (`fs health`) |
| B6 | Console: `reboot` (FAULT's proven path); then `medical hl7 journal verify` and `medical dicom list` | Journal verify OK with the same record count; DICOM instances listed; `.incoming` empty | Missing records → an EFS2 durability or flush defect (EFS2-8). A partial `.part` survives → the MED-5 purge |
| B7 | Console: start a `python` loop and focus a GUI window; start `llm infer "…"`; host runs `soak.py --mllp 200 --cstore 8M` concurrently | MLLP ACK p99 ≤ the O12 budget; C-STORE succeeds | Timeouts mean SVC is not servicing listeners during foreground work |
| B8 | Pull the Ethernet cable during a 64 MiB C-STORE; reconnect; host retries | The first store has no success RSP; the retry succeeds; `medical dicom list` shows one instance | A duplicate or partial instance means the MED-5 abort/purge is broken |
| B9 | Console: `medical listen dicom stop`; host C-ECHO; `medical listen dicom start`; host C-ECHO | The first echo is refused or reset; the second passes; `audit tail 3` shows two `ConfigChange` records | A handshake still completes while stopped → N4 is not fixed |
| B10 | Host: `soak.py --hours 24` (SOAK runner, archived transcript) | No listener stall above the budget, no heap growth trend (`mem` sampled hourly), no watchdog reset | Heap growth → staging and journal buffers. A watchdog reset → a FAULT/SVC interaction; attach the reset reason |

B1–B9 take about 1.5 hours of board time. B10 runs unattended on the SOAK runner.

---

## Open decisions for the owner

- **O1 — `medical-device` in the default 5B image, or a variant.** *Recommendation:* ship `BOARD_EXTRA_FEATURES` now and use the variant for MED-15. Make it default-on once MED-10 (stop switch, peers) and EFS2-4 (PHI gate) have landed, so every later flash re-verifies the listeners at no extra board time.
- **O2 — DICOM scope.** *Recommendation:* the seven storage SOP classes already named in `dicom.rs`, with Implicit and Explicit VR LE, stored in full (PS3.4 storage conformance level 2). Keep compressed transfer syntaxes, C-FIND/C-MOVE and MWL out of scope and declare them so. MED-16 is only for a named PACS integration.
- **O3 — FHIR role.** *Recommendation:* the FHIR server stays read-only device metadata (CapabilityStatement, DeviceDefinition, optionally Device). Clinical data leaves the device as a FHIR client (Observation create with SMART Backend Services) once EGRESS `C-TLSVERIFY` and TIME exist. `SCOPE_FHIR_WRITE` stays reserved.
- **O4 — 11073 value decoding.** *Recommendation:* land MED-1 unconditionally, because the wire is broken today. Then do MED-9 for the four configurations Antidote can prove (pulse oximeter, BP, weighing scale, glucose). Keep the 20601-over-TLS/TCP gateway binding documented as NexusAI-specific. No BT HDP or USB PHDC.
- **O5 — SMART.** *Recommendation:* rename to `smart-backend-client` with an alias (MED-17). No server-side token validation; mTLS plus scope bits is the authorisation model, and the CapabilityStatement says `Certificates`.
- **O6 — Called AE.** *Recommendation:* strict matching against `branding.yaml` `dicom_ae_title` (default `NEXUSAI_SCP`), rejecting with reason 7. No accept-any flag in release bundles.
- **O7 — MLLP acceptance policy.** *Recommendation:* journal-then-AA, AR on any store failure, and AR at the segment cap (never overwrite unconsumed data). Deduplicate on a 64-entry ring. Defaults are 64 × 4 MiB segments, configurable in `branding.yaml`.
- **O8 — Implementation Class UID root.** *Recommendation:* a fixed `2.25.<uuid>` constant now (PS3.5 B.2). Switch to a registered organisational root when the company has one; the change is a single constant.
- **O9 — DICOM filenames.** *Recommendation:* hashed 28-hex-character names regardless of EFS2 v6, because they are PHI-safer in listings. UIDs stay visible through `medical dicom list`.
- **O10 — Medical port exposure at the firewall** (coordinated with EGRESS O3). *Recommendation:* release images admit medical ports only from `medical peers` CIDRs, default empty. This matches the existing per-peer mTLS pinning, which already requires provisioning. QEMU/dev allows `10.0.2.2/32`.
- **O11 — OMOP fixture licensing.** *Recommendation:* commit the LOINC and RxNorm subsets with attribution. SNOMED CT, ICD-10-CM and CPT checks run only against a locally licensed Athena download.
- **O12 — Latency budgets** (COMPLY owns the SLO document; these are MED-15 acceptance numbers). *Recommendation:* MLLP ACK p99 ≤ 2 s and p50 ≤ 250 ms under load. C-STORE ≥ 4 MiB/s sustained over GMAC to SD. An 11073 RORS ≤ 1 s. Revisit after B7 measurements.

---

## Risks

- **Journaling adds latency and SD dependence to every ACK.** A slow or failing SD card turns into AR storms, and senders queue. *Mitigation:* the EFS2-8 retry/verify, the O12 budgets measured at B7, and an AR fixed text that operators can alarm on (AUDIT SIEM rules).
- **The 11073 wire change is incompatible** with anything speaking today's private layout. Only the in-repo `clients.py` and Python agent builders are known to do so; both are updated in MED-1. Any field gateway built against the old layout would break. Call this out in the release notes.
- **Strict Called-AE matching can reject a PACS that works today** but is misconfigured. *Mitigation:* the RJ reason 7 is audited with the offending AE (not PHI) and printed by `medical dicom status`.
- **Hashed filenames break the documented `rec cat dicom/<uid>.dcm` workflow** (`cli.rs:25496-25503`, HANDBOOK). *Mitigation:* `medical dicom show`, and documentation updates in MED-14.
- **File conflicts.** AUDIT-7 edits the same listener files (`mllpd.rs:676-687`, `dicom_scp.rs:1377-1393`, `ieee11073d.rs:915-925`). TRUTH Task 12 edits the same `cli.rs` strings. EGRESS EG-17 appends to the same store path. *Mitigation:* land the MED-6 refactor first, keep audit calls as single-line helpers, and sequence merges MED-6 → AUDIT-7 → MED-5/8.
- **Heap.** Even with streaming, four concurrent associations plus 1 MiB staging each share the LLM's heap. The global in-flight budget (MED-5) and the B10 heap-trend check guard this.
- **TLS `tx_buf` truncation** (4 KiB, AUDIT N2) affects any future large DICOM or FHIR response. AUDIT-8 fixes HTTPS only; MED-16 must add chunking on the DICOM send path.
- **Interop tooling needs host installs** (Java for the FHIR validator; dcmtk, dicom3tools and an Antidote build). CI may only run a subset nightly. Missing tools must report `skipped`, never `pass`, or the evidence becomes a new false claim.
- **Standards facts marked "verify".** The Annex example bytes, standard configuration ids other than `0x0190`, the Hematocrit concept id and the specialization numbers must be checked against the primary documents before their fixtures are committed. A wrong golden fixture would re-create N1.
- **Board time.** MED-15 needs one flash plus a same-LAN host. It is batched with EFS2 B7 (`docs/superpowers/plans/2026-09-29-gap-efs2-integrity.md` board step B7 uses the same medical build) to avoid a second flash.
- **The working tree carries other people's uncommitted changes** in `cli.rs`, `Makefile`, `nexusai_mp.c` and `tests/kernel_unit_tests.rs`. Every MED commit stages explicit hunks only.
