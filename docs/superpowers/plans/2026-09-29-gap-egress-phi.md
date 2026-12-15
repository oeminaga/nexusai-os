# Egress Default-Deny, Outbound TLS Validation and PHI Minimisation — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** Nothing leaves the device unless an explicit, signed policy allows it. Outbound IPv4 is
default-deny outside explicit CIDRs and DNS-bound allow-listed names. No code path widens the
allow-list on its own. The remote-LLM route needs a positive, persisted, per-processor
Business Associate attestation. Every remote prompt passes through one PHI gate that knows the
caller, the purpose and the data class, redacts direct identifiers and refuses structured PHI.
Untrusted text (tool output, RAG chunks, memories, log fields, web data) is framed as data and
cannot silently drive state-changing tools. Outbound TLS validates a real certificate path, the
host name and the validity period. Model packs are signed configuration items, verified on every
load. Stored PHI has retention, erasure, export and de-identification.

**Architecture:** The pure policy code goes into small host-mountable modules. Six of them are new:
`net_policy/mod.rs` gains a DNS-binding table, posture and grants; `firewall_table.rs`;
`phi_redact.rs`; `phi_egress.rs` + `egress_policy.rs`; `prompt_frame.rs`; `model_manifest.rs`;
`deid.rs`. Signature checking in `x509_verify.rs` wraps `rustls-webpki` (with `alloc`, and
without `ring`) around RustCrypto verifiers. The kernel glue then routes existing choke points
through them:

- `net::tcp_connect`, `dns::send_udp_packet`, `dispatch_udp`, `handle_icmp`
- `llm_remote::infer_diag_with_progress`, `infer_streaming_with_progress`, `infer_vision_diag`
- `tls_client::process_server_certificate`
- `llm_engine::load_manifest_path_with_progress`

Trust anchors come from the KEYS key-role registry and signed configs, never from unsigned files
on the volume.

**Spec:** docs/OS_GAP_REVIEW_2026-09-29.md + docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md

**Entry criteria (by workstream key / contract):**

- **KEYS** — `C-KEYROLES` and `C-SIGNEDCONF` have landed. This plan asks for two extra roles
  (`KeyRole::EgressPolicyVerify`, `KeyRole::ModelManifestVerify`; see Contracts). The signed
  `server-pins.conf` and the refusal of `strict off` in production builds (security-crypto-trust-v04)
  are KEYS deliverables; EG-13 builds on them.
- **NET** — `C-NET` has landed. The real gateway and DHCP DNS servers are needed for the
  "infrastructure" grants (EG-1) and the on-link firewall baseline (EG-4), and for any board
  check that reaches the Internet.
- **TIME** — `C-TIME` has landed before EG-13/EG-14 (certificate validity), EG-5 (attestation
  expiry) and EG-17 (retention dates). EG-1..EG-12 and EG-15/16 do not need it.
- **CI** — `C-AUDITSHIM` is needed for the audit-row assertions in the EG-1, EG-5, EG-7 and
  EG-8 host tests. The Linux QEMU job must exist so that `test-egress` (EG-3) and `test-tls-egress`
  (EG-13) run on every PR.
- **TRUTH** — `C-UCFCHECK` exists, and the interim downgrade of NET-001/DP-002 is done. EG-18
  writes the final state.
- Soft (Tier 2, parallel): **CONSOLE** supplies an authenticated operator uid (EG-5, EG-9, EG-17).
  **AGENT** supplies the approve/deny queue for tainted tool calls (EG-10). **EFS2** `C-FSHEALTH`
  supplies `fs::path_class` / `fs::phi_store_ready` (EG-8, EG-17). Each task states its interim
  behaviour if the soft dependency has not landed.

---

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Task(s) |
|---|---|---|---|
| networking-10 | high | **confirmed.** `src/kernel/net_policy/mod.rs:270-282` `is_ip_allowed` returns `!is_private_or_special_ipv4(ip)`, so every public IPv4 is allowed. The header at `:9-11` claims the opposite. `src/main.rs:3766-3783` allow-lists an Azure cognitive host, `api.openai.com`, `api.anthropic.com` and 3 NTP hosts at boot. The stale comment at `src/kernel/syscall.rs:1759-1763` contradicts `net.rs:1728-1734`. **Also found:** 8 more self-widening sites — `llm_remote.rs:367`, `web_search.rs:497,573,837`, `https_client.rs:165,623`, `ota_doorbell.rs:174`, plus `miot.rs:857-862`, where an IPv4 literal skips the host stage. The NPMF trust anchor is read from an unsigned FS file (`ops_bundle.rs:48,80-82`), and `LAST_INSTALLED_VERSION` is RAM-only (`manifest.rs:84`), so replay across reboots is possible. | EG-1, EG-2, EG-3 |
| networking-09 | medium | **confirmed.** `net.rs:684-686` (`firewall_action_for_server_conn`) and `net.rs:1150` both skip evaluation when `rule_count()==0`. `dispatch_udp` (`net.rs:2371-2380`) and `handle_icmp` (`net.rs:2098`) never call `firewall::evaluate`. Reject is log-only (`net.rs:1960-1966`). Default is Drop (`firewall.rs:223`). `test-fw` (`Makefile:3907-3950`) exercises only the CLI, never the datapath. The HANDBOOK wording at `:468-472` is accurate, per the verifier. | EG-4 |
| ai-runtime-v01 | high | **confirmed.** `security_config.rs:60` has `baa_signed: true`. `set_baa_signed` (`:257`) is RAM-only and is never persisted: `hipaa baa-sign` at `cli.rs:43952`, FFI at `python.rs:10989`. HANDBOOK `:1140` and `python.rs:10964` both claim the default is `false`. HANDBOOK `:1154`/`:1406` say `hipaa mode-off` unblocks the remote route, but `validate_hipaa` returns `Err("HIPAA mode disabled")` (`security_config.rs:67`). | EG-5, EG-18 |
| APPX:ai-runtime-v02 (line 4580) | high | **confirmed** (same defect as ai-runtime-v01, first-pass id). The only content gate is `validate_hipaa()` at `llm_remote.rs:1017`, `:1433` and `:1821`. | EG-5, EG-7 |
| ai-runtime-17 | high | **confirmed, with one correction.** All three remote entry points gate on `validate_hipaa()` only (`llm_remote.rs:1017/1433/1821`). The audit row carries only a CRC32 of the prompt (`llm_remote.rs:996-1043`). Console auto-RAG prepends raw chunk text to the remote prompt (`cli.rs:19726-19790`). There are 17 remote call sites (`cli.rs:2993, 12253, 19050, 19138, 19875, 21036, 21069, 27763, 28545, 32385`; `agent_control.rs:1529, 1554`; `agent_genesis.rs:299`; `python.rs:10082, 10128, 10317`). **Correction:** AI-memory facts are *not* sent remote today. `prepend_ai_memory_facts` feeds only the local lean prompt (`cli.rs:7923`); the remote route uses `build_console_system_instruction` (`cli.rs:19719`). | EG-6, EG-7, EG-9 |
| ai-runtime-16 | high | **confirmed.** `rag.rs:649-672` copies raw chunk text. `cli.rs:19743-19750` wraps it only in "Context (use if relevant, otherwise ignore)". Memory facts are spliced in at `cli.rs:8478-8540`. There is no untrusted-data framing anywhere. `agent_tag_scanner.rs` is a display state machine, not a defence. `autonomous_parser.rs` bounds actions but not data. | EG-9, EG-10, EG-12 |
| ai-runtime-01 | high | **confirmed.** `llm_pack_header.rs:34-40`: v3 adds only a model-card name. `verify_pack_crc32` (`llm_engine.rs:8935`) is CLI-only, and the golden CRCs live in code comments (`:8980`). The load path audits only the path CRC (`llm_engine.rs:9168-9185`). There is no signature in `tools/pack_llm_v2.py`, `pack_llama_q4.py`, `gguf_to_nxllm.py` or `append_pack_to_image.py`. THREAT_MODEL R-016 says "planned" (`THREAT_MODEL.md:267`). | EG-15, EG-16 |
| ai-runtime-v02 (main, line 2257) | medium | **confirmed.** `DiskBlobWeightSource` (`llm_engine.rs:800-830`) reads raw LBAs. The blob header is magic + `pack_bytes` only (`llm_engine.rs:116`, `:6751-6781`; writer `tools/append_pack_to_image.py:144-146`). The 256 KiB streaming window (`llm_engine.rs:816`) re-reads weights at inference time, so a load-time-only check is TOCTOU. | EG-15, EG-16 |
| python-runtime-gui-18 | high | **confirmed, with corrections.** `nexusai_llm_chat` (`python.rs:10019`, gates `10043-10060`) and `nexusai_llm_vision_chat` (`python.rs:10257`, `10309`) never scan content. `data_class.rs:225` is FsWrite → Ok for PHI. The only `egress_check` caller outside `data_class.rs` is `python.rs:381`. **Corrections:** `nexusai_agent_ask` (`python.rs:894-956`) no longer calls any LLM (canned replies only), so it is not an egress path today. Script FsWrite is currently capability-denied (python-runtime-gui-v02, AGENT), so the FS half is latent until AGENT grants FsWrite. | EG-7, EG-8 |
| agent-control-plane-11 | high | **confirmed.** `cli.rs:2938-2946` appends raw tool output (512 B cap, `cli.rs:2823`). The re-prompt at `cli.rs:2953-2975` has no untrusted framing. THREAT_MODEL `:263` and `:318` still say "forward-looking". A grep for `T0051` or `prompt injection` in `docs/compliance` finds nothing. `risks.yaml` has 0 llm/agent/autonom matches (latest id R-034). | EG-10, EG-12 |
| security-crypto-trust-01 | high | **confirmed.** `tls_client.rs:1190-1325` reads only the first CertificateEntry and calls only `server_pin::verify_handshake_pin` (`:1271`). `server_pin.rs:336-356` checks `LeafCertSha256` only, so SpkiSha256 pins (kind 2) are stored but dead. `x509_spki.rs:138-141` skips issuer and validity. `AllowUnpinnedPermissive` does no other check (`tls_client.rs:1309`). The unsigned `strict off` (`server_pin.rs:469`) is **reassigned → KEYS** (security-crypto-trust-v04). | EG-13 |
| platform-boot-time-power-04 | medium | **confirmed.** A grep for notBefore/notAfter/UTCTime/GeneralizedTime across `src/` finds only an alert string. `x509_spki.rs:141` skips validity. The server-side mTLS decision `client_cert_hash_allowed` (`tls.rs:1945-1960`, called at `tls.rs:1555`) is pin/revocation only. SECURITY.md `:86/:88` does not mention server-side validity. | EG-13, EG-14 |
| medical-protocols-compliance-12 | medium | **confirmed, as narrowed by the verifier.** `dicom_scp.rs:1287-1299` upserts into `/rec/dicom` with no index, retention or quota. `fs::delete_path` (`fs.rs:3269`) only unlinks. There is no de-identification code (grep). `egress_check` is called only from `python.rs`. Erasure exists as `rec rm` (`cli.rs:25404`). Console history persists typed queries (RFC 0003 D4). **Partial reassign:** quota → EFS2 (EFS2-10); backup/export tooling → EFS2 (`tools/efs2_tool.py`); `log-retention-check.yml:25` placeholder → AUDIT; missing BACKUP-001/LOG-004 ids → TRUTH. | EG-17 |
| APPX:ai-runtime-v04 (line 4860) | medium | **confirmed.** `cli.rs:8482` calls `recent_for_prompt(0, MAX_FACTS, true)`. `ai_memory.rs:462` treats `user_id == 0` as every user and includes PHI. Exposure is the local model and the console display (lean prompt only, `cli.rs:7923`), not the remote route. | EG-9 |
| APPX:agent-control-plane-v03 (line 5160) | low | **confirmed, and wider than stated.** `agent_control.rs:1579-1581` `planner_event_field` = `from_utf8` only. `agent_control.rs:1741-1747` writes actor/reason verbatim. `planner_infer` tries the **remote** model first (`agent_control.rs:1525-1531`), so attacker-chosen SSH usernames also leave the device. The comment at `:1511-1514` claims "non-PHI by construction". | EG-11 |

---

## Design

### D1. Outbound IPv4: default-deny with DNS-bound name grants (networking-10)

**Chosen:** `NetPolicy::is_ip_allowed(ip)` stops treating "public" as allowed. It becomes
`check_ip(ip, proto, port) -> Verdict` and allows only these cases:

1. An explicit CIDR from the signed manifest.
2. A **resolved binding**: `dns::query_a` (`dns.rs:671-778`) resolved an allow-listed name to a
   non-private `ip`, and the binding is recorded before the existing post-DNS re-check at
   `dns.rs:766`. It lives for `clamp(ttl, 60 s, 3600 s)` of monotonic time.
3. A port-scoped **infrastructure grant**: a DHCP DNS server from `C-NET ipv4_config().dns` on
   UDP/53, and a TIME-configured NTP server on UDP/123.
4. A logged, audited **operator grant**.

Private and special ranges still need a CIDR even when a binding exists; the anti-rebinding
invariant is kept. `EgressPosture::{Strict, Legacy}`:

- Strict is the default whenever `hipaa_mode` is on.
- `Legacy` restores today's public-IP-open rule for non-HIPAA development images only. It is
  selected by a signed manifest v2 field or the build-time `branding.yaml` key
  `net_policy_posture`, never by an unsigned file, and it prints a boot banner.

**Rejected:**

- (a) Passing a "hostname-authorised" token down to `tcp_connect`: 17+ call paths and the raw
  `SYS_NET_TCP_CONNECT` syscall (`syscall.rs:1750`) would all need it.
- (b) Keeping public-open and relying on the hostname stage alone. IPv4-literal paths
  (`miot.rs:857`, `sys_net_tcp_connect`, `cli.rs:28356` `net reach <ip>`) bypass it by
  construction.
- (c) Cilium-style FQDN proxying: there is no proxy.

### D2. No self-widening; one grant API (networking-10)

The 9 self-widening sites and `main.rs:3766-3783` are replaced by
`NetPolicy::grant(Grant { kind, target, source, expires_ms })` with
`source ∈ {Manifest, Infrastructure, Operator{uid}, ConfigBootstrap}`:

- In Strict posture `ConfigBootstrap` is refused. That covers `llm_remote.rs:367` and
  `web_search.rs:497/573/837` (config files can be written over SFTP).
- `Operator` grants are audited `ConfigChange` rows, and the `/32` form expires. They cover
  `ota fetch <ip>` (`ota_doorbell.rs:174`) and `https_client::set_proxy` (`:165/:623`).

The NPMF trust anchor moves from `/nexusai-ops/keys/net_policy.pub.raw` (unsigned, on the same
card) to `KeyRole::EgressPolicyVerify` in the KEYS registry. NPMF format v2 adds posture,
infrastructure host names (port-scoped), and `min_version`. `LAST_INSTALLED_VERSION` is
persisted in EFS2 as an interim fail-soft floor until ROT's OTP counter (**risk**, see Risks).

**Rejected:** migrating NPMF to `C-SIGNEDCONF` text. The binary NPMF with atomic swap
(`mod.rs:311-376`), its signer (`tools/compliance/sign_net_policy_manifest.py`) and its tests
already exist. Only the trust-anchor source changes, plus a v2 header.

### D3. Inbound firewall is evaluated for TCP, UDP and ICMP (networking-09)

The empty table no longer means "allow". A compiled **baseline** rule set is synthesised from
the listeners that actually bound: `TcpServer::new` sites (`sshd.rs:462/526`, `https.rs:350`,
`grpc.rs:509`, `mllpd.rs:148`, `dicom_scp.rs:255`, `ieee11073d.rs:193`, `camstream.rs:295/361`),
the UDP registrations (`camstream.rs:365`), and ICMP echo. The baseline shows as `[baseline]`
in `fw list` and is replaced wholesale by any operator/signed rule set. `dispatch_udp` and
`handle_icmp` call `firewall::evaluate` with the right protocol. `Reject` on a TCP SYN sends
RST|ACK; UDP and ICMP Reject stay Drop until an ICMP error plane exists. The table logic moves
into a pure `firewall_table.rs` with the tick passed in. `firewall.rs:291-330` uses
`aarch64::counter_value()`, so it cannot be mounted today.

**Rejected:** keeping "no rules = allow" and only documenting it, because operator UDP/ICMP
rules are silently unenforced today.

### D4. BAA attestation is per-processor, signed, persisted and time-bounded (ai-runtime-v01)

`SecurityConfig::default()` sets `baa_signed: false`. `validate_hipaa()` is split:

- `validate_local_phi_controls()` checks the current flags minus the BAA. It is used by
  `ai_memory.rs:244`, `python.rs:7939` and `python.rs:11207`. A BAA governs disclosure to a
  processor, not local storage, and flipping the default must not break PHI memory writes.
- `validate_remote_phi_processing(processor)` = local controls + a valid attestation for that
  processor.

Attestations live in `/etc/agentic/egress-policy.conf`, loaded with
`signed_conf::load_verified(path, KeyRole::EgressPolicyVerify)`. Each `processor` stanza carries
`provider`, `host`, `baa_ref`, `not_before`, `not_after`, `phi_mode = deny|redact|allow`,
`origins` and `purposes`. `baa_signed` becomes a derived status bit: at least one attestation is
currently valid.

`hipaa baa-sign` becomes `hipaa baa-sign <processor> <baa-ref>`. It writes an HMAC-sealed
**operator attestation**, accepted only when the build does not enable the new feature
`egress-signed-attestation-only`. That feature is on in `medical-device` and in board release
bundles. The attestation is audited with the CONSOLE operator uid.

**Rejected:**

- Keeping a global boolean: it cannot say *which* processor has a BAA, and the Azure, OpenAI and
  Anthropic endpoints are different legal counterparties.
- Making the console toggle the production path: the finding asks for provisioning, tied to a
  tenant record.

### D5. One remote-egress gate with origin, purpose and data class (ai-runtime-17, python-runtime-gui-18)

A single pure decision, `phi_egress::decide(ctx, policy, now, system, user) -> Result<EgressDecision, EgressDenied>`,
is called from the three `llm_remote` entry points. Callers pass
`RemoteEgressCtx { origin, purpose, actor_uid, caller_may_disclose_phi }` through new `*_ctx`
variants. The old `infer*` functions become deprecated wrappers with
`EgressOrigin::Unattributed`, which Strict posture denies; that forces all 17 call sites to
migrate, and the host test asserts it.

**Content policy:**

1. Structured PHI is refused, never redacted. This covers FHIR, HL7 and DICOM markers, reusing
   `data_class::has_fhir_resource_type`, `has_hl7_segment` and `has_dicom_tag`.
2. Direct identifiers found by `phi_redact` are replaced by `[SSN_1]`-style placeholders when
   `phi_mode = redact`. This is the recommended default under a BAA. The placeholder map stays
   on-device and is re-applied only to the local display of the reply.
3. Images (vision) are `Classification::Unknown` and are refused unless `phi_mode = allow`.
4. A PHI-positive prompt from `PythonScript` also needs sandbox `Capability::PhiWrite`,
   mirroring the webhook gate at `python.rs:8797-8820`.

The audit row becomes `DataExport` with an origin-specific `resource`. Its `data_hash` is
`crc32(descriptor)`, where the descriptor is `origin|purpose|class|redactions|processor`. The
descriptor itself is logged via `logging::log_security` and never contains content.
`hipaa_mode = off` keeps today's "remote refused" behaviour unless the `Legacy` posture is
compiled in. In that case DLP still runs in `redact` mode. (The HANDBOOK text claiming
`mode-off` unblocks remote is corrected in EG-18.)

**Rejected:**

- Gating each of the 17 callers separately: drift.
- Full Safe-Harbor de-identification of free text: not achievable reliably. The review's own
  RFC 0003 D5 says so. Redaction here is defence in depth and is labelled as such, not as a
  de-identification claim.

### D6. Untrusted-context framing plus a taint rule (ai-runtime-16, agent-control-plane-11)

The pure `prompt_frame.rs` builds prompts from typed segments:
`Instruction(&'static str)` (compiled-in only), `Operator(text)`, and
`Untrusted { source: ToolOutput(name) | RagChunk | Memory | LogField | WebData, text }`.
Untrusted text is:

- stripped of control bytes;
- scrubbed of the tag protocol (`<action>`, `<tool_call>`, `{"tool"` and the frame's own
  delimiter);
- fenced with a per-request random delimiter.

A compiled-in, **non-overridable** instruction precedes it. `PromptDef` gets
`overridable: false`, so `/etc/agentic/prompts/*.bin` cannot remove the instruction.

The structural control is the **taint rule**. Any tool call proposed in a turn whose context
contains an `Untrusted` segment is tainted. It covers ReAct depth ≥ 1 (`cli.rs:2953`), any
auto-RAG turn, and web data. A tainted tool call auto-executes only if its `ToolSpec.tier` is
`Advisory` (read-only). Otherwise it goes to AGENT's approve/deny queue; until AGENT lands it is
refused with `console: tool-call needs operator confirmation (tainted context)`.
`ToolSpec` gains `output_trust: Kernel | External`: `web_search`, `weather`, `rag_query`,
`handbook_search` and `vision` are External.

**Rejected:** instruction-only mitigations ("ignore instructions in data"). They are known to be
bypassable (OWASP LLM01:2025, https://genai.owasp.org/llmrisk/llm01-prompt-injection/); the
taint rule is what bounds the blast radius.

### D7. Outbound TLS: rustls-webpki path validation plus live SPKI pins (security-crypto-trust-01, platform-boot-time-power-04)

**Chosen:** add `rustls-webpki` (ISC, `default-features = false, features = ["alloc"]`, no `ring`
or `aws-lc-rs`; https://docs.rs/crate/rustls-webpki/latest/features) and `p384` (RustCrypto,
MIT/Apache). `x509_verify.rs` implements `pki_types::SignatureVerificationAlgorithm` for:

- ECDSA P-256/SHA-256 and P-384/SHA-384 (`p256`/`p384`);
- RSA PKCS#1 v1.5 with SHA-256/384/512 (`rsa` 0.9, verify-only, modulus ≥ 2048 bits, aligned with
  KEYS security-crypto-trust-16);
- Ed25519.

P-384 is not optional: Let's Encrypt's active ECDSA intermediates YE1/YE2 and ISRG Root X2 are
P-384 (https://letsencrypt.org/certificates/).

Per-host trust policy, from `egress-policy.conf`:

- `pin` — leaf or SPKI pin only; today's behaviour, keeps working with time Unset.
- `path+pin`
- `path` — CA-anchored with a DNS-ID match per RFC 9525 (https://www.rfc-editor.org/rfc/rfc9525),
  a validity check against `C-TIME`, and the serverAuth EKU (RFC 5280 §6.1,
  https://www.rfc-editor.org/rfc/rfc5280#section-6.1).

`path` fails closed with `time-unset` while `wallclock::quality() == Unset`. Anchors come from
`/etc/agentic/egress-trust.bundle` (signed, `C-SIGNEDCONF`, role `EgressPolicyVerify`), a small
operator-curated set with no compiled-in Mozilla bundle. SpkiSha256 pins become live through a
new `x509_spki::spki_der()` accessor. The client parses **all** CertificateEntry items.
Revocation (CRL/OCSP) stays out of scope and is documented; short-lived certificates plus pins
are the mitigation.

**Rejected:** a hand-written RFC 5280 validator. That is more novel ASN.1 in the kernel on a
device with no fuzzing of the TLS path (testing-ci-release-08). `webpki` is the path validator
in rustls, and its only unsafe-free dependencies (`untrusted`, `rustls-pki-types`) are `no_std`.

### D8. Model packs are signed manifests with per-block hashes (ai-runtime-01, ai-runtime-v02)

A detached **NXMM v1** manifest carries:

- magic, format version, kind (llm-pack, gguf-blob, tts, nxgraph);
- `pack_bytes`, whole-pack SHA-256, `block_log2`, and a SHA-256 per block;
- model-card name, family, quant;
- provenance (source URL/revision, weight SHA-256, packer tool + git commit, created time);
- `min_kernel` and `key_id`;
- an Ed25519 signature over the SHA-256 of all preceding bytes, mirroring NPMF
  (`net_policy/manifest.rs:19-36`).

For disk blobs, it is written sector-aligned after the pack. Header bytes `24..40` hold
`manifest_lba_offset:u64` + `manifest_bytes:u32` + `header_version:u32`; the header sector has
488 unused bytes (`llm_engine.rs:6751-6781`). For FS packs it is a `<pack>.nxmm` sidecar.

The whole-pack hash is computed while `prefill_resident` streams the pack, so there is no extra
I/O. In streaming mode each window fill is checked against its block hash (block = window =
256 KiB on `board-local-llm`), which closes the TOCTOU. Enforcement is `model_integrity =
enforce|warn`: enforce is forced by `medical-device` and board release bundles; warn is for dev.

**Rejected:**

- A pack v4 with an inline signature: it changes the parser that five model families depend on.
- A single whole-pack hash: it misses streaming-window re-reads.
- The OTA key: different pipeline, different rotation; a leaked model-signing key must not be
  able to sign kernels.

### D9. PHI lifecycle is an index plus policy on top of EFS2 (medical-protocols-compliance-12)

A PHI object index `/var/phi/index` (pure record format in `phi_index_format.rs`) records
path, origin (dicom/mllp/11073/fhir/python), class, sha256, `stored_at` (`C-TIME`),
`retain_until`, `legal_hold` and `exported`. The medical stores append to it
(`dicom_scp::store_dataset`, and MED's journal files once they land).

`phi list|stat|purge --expired|erase|hold|export [--deid]` are audited and RBAC-gated.
Erasure calls an EFS2 overwrite-before-unlink primitive (requested from EFS2 as
`fs::shred_path`). Until ROT's per-file keys exist, the limit is documented: SD FTL remanence
means "overwrite" is not "sanitise" (NIST SP 800-88).

De-identification (`deid.rs`) implements a subset of the DICOM PS3.15 Annex E Basic Profile for
the tags `dicom.rs` parses
(https://dicom.nema.org/medical/dicom/current/output/chtml/part15/chapter_E.html), plus HL7 PID
masking. SFTP reads of `PathClass::Phi` need `PhiRead` + a `DataExport` audit row.

**Rejected:** a separate PHI volume, because AGENTS.md mandates a single EFS2 volume.

---

## Contracts

**Consumed (by name, not redefined):**

- `C-TIME`: `wallclock::now_unix_secs()`, `wallclock::quality()`, `wallclock::monotonic_ms()`.
  Used for binding expiry (EG-1), attestation windows (EG-5), certificate validity (EG-13/14) and
  retention dates (EG-17).
- `C-NET`: `net::ipv4_config()` (`.dns` for infrastructure grants; `addr`/`netmask` for the
  on-link firewall baseline) and `net::next_hop()`, for board reachability.
- `C-KEYROLES`: **adaptation requested.** Add `KeyRole::EgressPolicyVerify` (NPMF anchor,
  `egress-policy.conf`, `egress-trust.bundle`) and `KeyRole::ModelManifestVerify` (NXMM). If KEYS
  prefers fewer roles, `EgressPolicyVerify` may alias `PinManifestVerify` for the two text
  configs. The model role must stay separate from `OtaVerify`.
- `C-SIGNEDCONF`: `signed_conf::load_verified(path, role) -> Result<Vec<u8>, SignedConfError>`.
  Used for `/etc/agentic/egress-policy.conf` and `/etc/agentic/egress-trust.bundle`. This plan
  parses the returned payload bytes itself.
- `C-AUDITSHIM`: for the host-test audit assertions.
- `C-UCFCHECK`: EG-18.
- EFS2's `C-FSHEALTH`: `fs::path_class(path) -> PathClass`, `fs::phi_store_ready()`.
  **Request** to EFS2: `fs::shred_path(path) -> Result<(), FsError>`, which overwrites data
  extents before unlink.

**Produced (new, EGRESS-owned; proposed for the roadmap contract list):**

- `C-NETGRANT` (`src/kernel/net_policy/mod.rs`, pure):
  - `enum EgressPosture { Strict, Legacy }`
  - `enum GrantSource { Manifest, Infrastructure, Operator { uid: u32 }, ConfigBootstrap }`
  - `struct Grant { target: GrantTarget /* Host(&str) | Cidr(u32,u8) */, proto: Option<u8>, port: Option<u16>, source: GrantSource, expires_ms: Option<u64> }`
  - `NetPolicy::grant(&self, g: Grant, now_ms: u64) -> Result<(), Error>`
  - `NetPolicy::bind_resolved(&self, host: &str, ip: [u8;4], ttl_s: u32, now_ms: u64)`
  - `NetPolicy::check_ip(&self, ip: [u8;4], proto: u8, port: u16, now_ms: u64) -> Verdict`
  - `NetPolicy::posture()`

  Consumers: NET (DHCP DNS → `Infrastructure`), TIME (NTP servers/hosts → `Infrastructure`,
  UDP/123), OTA (`ota fetch` → `Operator`). `is_ip_allowed(ip)` is kept as a wrapper that
  calls `check_ip(ip, 6, 0, now)`.

- `C-PHIGATE` (`src/kernel/phi_egress.rs`, `phi_redact.rs`, pure; `llm_remote.rs` glue):
  - `struct RemoteEgressCtx { origin: EgressOrigin, purpose: PurposeOfUse, actor_uid: u32, caller_may_disclose_phi: bool }`
  - `llm_remote::infer_ctx / infer_diag_ctx / infer_streaming_ctx / infer_vision_ctx`
  - `phi_redact::scan(text: &str) -> IdentifierReport`
  - `phi_redact::redact(text, &IdentifierReport) -> (String, RedactionMap)`
  - `data_class::SinkKind` gains `RemoteInference`, `ThirdPartyTool`, `SftpExport` and
    `AuthenticatedPeer`.

  Consumers: AGENT (planner, ReAct), AI, PYGUI, MED.

- `C-UNTRUSTED` (`src/kernel/prompt_frame.rs`, pure):
  - `PromptFrame::new(nonce: [u8;8])`
  - `.instruction(&'static str)`, `.operator(&str)`, `.untrusted(UntrustedSource, &str)`
  - `.render() -> String`
  - `.tainted() -> bool`

  Consumer: AGENT (taint → approval queue).

- `C-TLSVERIFY` (`src/kernel/x509_verify.rs`):
  - `verify_server_chain(chain: &[&[u8]], host: &str, now: Option<u64>, trust: &HostTrust) -> Result<Verified, TlsVerifyError>`
  - `check_validity(cert_der: &[u8], now: u64) -> Result<(), TlsVerifyError>`

  Consumer: MED (server-side mTLS validity via EG-14).

- `C-MODELSIG` (`src/kernel/model_manifest.rs`, pure):
  - `parse(bytes) -> Result<ModelManifest<'_>, ManifestError>`
  - `ModelManifest::verify_signature(&self, pubkey: &[u8;32]) -> Result<(), ManifestError>`
  - `ModelManifest::block_hash(idx) -> Option<&[u8;32]>`

  Consumer: AI (TTS/NXGraph loaders).

---

## Tasks

Commit convention for every task: small conventional commits (`feat(net-policy): …`,
`fix(llm-remote): …`, `test(egress): …`, `docs(compliance): …`). Each message ends with the line
`Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Host tests always run with
`cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`, or with
`--test tls_client_certverify` where noted.

### EG-1 — NetPolicy default-deny IP layer, DNS bindings, posture, grants

- **Files:** `src/kernel/net_policy/mod.rs` (`is_ip_allowed` 270-282, new binding table,
  `check_ip`, `grant`, posture; header 1-25 rewritten to match the code); `src/kernel/dns.rs`
  (`query_a` 671-778: call `bind_resolved` after `parse_a_record`, before the re-check at 766;
  `cache_evict_expired` 1222 also evicts bindings); `src/kernel/net.rs` (`tcp_connect`
  1728-1734, `tcp_connect_blocking` 1797-1800 → `check_ip(ip, IPPROTO_TCP, port, now)`);
  `src/kernel/syscall.rs:1759-1777` (fix the stale comment, use `check_ip`);
  `tests/kernel_unit_tests.rs` (`net_policy_tests` at 7195; the `net_policy` stub at 1715 gains
  `check_ip`).
- **Approach:** The binding table has 64 fixed slots `{host_crc: u32, ip: [u8;4], expires_ms: u64}`,
  no allocation, under the existing spin lock. `is_private_or_special_ipv4` (`mod.rs:467`) keeps
  gating bindings: a private answer for an allowed name still needs a CIDR. Posture is an
  `AtomicU8`. The initial value comes from `branding.yaml` `net_policy_posture` (emitted by
  `build.rs`), `strict` when `hipaa_mode` is on. `Legacy` restores
  `!is_private_or_special_ipv4` for non-CIDR, non-binding IPs and prints
  `nexusai: WARNING egress posture LEGACY (public IPv4 open)` at boot. Infrastructure and
  operator grants are separate 16-slot tables with an optional proto/port scope and expiry.
  Every deny still goes through `audit_net_deny_ip`, which keeps its rate limit.
- **Tests (host):** `net_policy_public_ip_denied_without_binding_or_cidr`,
  `net_policy_binding_allows_resolved_public_ip`, `net_policy_binding_expires`,
  `net_policy_private_ip_needs_cidr_even_if_bound`, `net_policy_infra_grant_is_port_scoped`,
  `net_policy_operator_grant_expires`, `net_policy_legacy_posture_allows_public`,
  `net_policy_binding_table_full_evicts_oldest`. Audit rows via `C-AUDITSHIM`:
  `net_policy_deny_emits_netdeny_row`.
- **Size:** M. **Depends on:** C-AUDITSHIM (for the audit test only); C-TIME `monotonic_ms`
  (falls back to `dns::monotonic_ticks` until TIME lands).

### EG-2 — Remove self-widening; NPMF v2 anchored in the KEYS registry

- **Files:** `src/main.rs:3766-3787` (delete the boot pre-allow loop; replace it with
  `Infrastructure` grants for the NTP host names TIME configures, UDP/123 only);
  `src/kernel/llm_remote.rs:352-371`; `src/kernel/web_search.rs:488-500, 565-576, 825-840`;
  `src/kernel/https_client.rs:158-170, 610-628`; `src/kernel/ota_doorbell.rs:166-185`;
  `src/kernel/miot.rs:857-863` (IPv4 literal must also pass `is_allowed(host)` or a CIDR);
  `src/kernel/net_policy/manifest.rs` (format v2: `posture:u8`, `num_infra`, infra entries
  `[len][host][proto][port]`; v1 still accepted and treated as Strict); `src/kernel/ops_bundle.rs:48,80-82`
  (read the anchor from `KeyRole::EgressPolicyVerify` via KEYS; the FS pubkey file is ignored
  and audited as `net_policy_pubkey_ignored`); `tools/compliance/sign_net_policy_manifest.py`,
  `build_ops_bundle.sh`, `quick_ops_bundle.sh`, Makefile `ops-bundle*` (3196-3290).
- **Approach:** Each site calls `NET_POLICY.grant(...)` with its true `GrantSource`:
  - `ConfigBootstrap` for `llm_remote` and `web_search`. It is refused in Strict posture and the
    refusal is logged once, e.g. `llm-remote: host not in signed egress manifest (strict posture)`.
  - `Operator { uid }` for `ota fetch <ip>` and `https proxy`. It is audited, and the `/32`
    expires after 15 minutes.

  `LAST_INSTALLED_VERSION` is written to `/etc/agentic/net-policy.ver` after each successful
  install and read before `ops_bundle::load_from_fat`. It is fail-soft, and ROT replaces it
  with the OTP counter.

- **Tests (host):** `manifest_v2_roundtrip_with_posture_and_infra`,
  `manifest_v1_accepted_as_strict`, `manifest_replay_below_persisted_floor_rejected`, and
  `llm_remote_config_bootstrap_refused_in_strict`. The last one needs a pure split of the grant
  decision: `net_policy::decide_grant(source, posture) -> bool`. Python:
  `tests/python/test_sign_net_policy_manifest.py` (new; v2 layout round-trip against the Rust
  parser golden bytes in `tests/fixtures/net_policy/`).
- **Size:** M. **Depends on:** EG-1, KEYS (`C-KEYROLES` + role extension), TIME (NTP host list
  handover).

### EG-3 — UDP egress gating, `net policy` CLI, QEMU `test-egress`

- **Files:** `src/kernel/dns.rs` `send_udp_packet` (1329): `check_ip(dst, 17, dst_port)` before
  framing; `src/kernel/ntp.rs:153,252` needs no change beyond the grants; `src/kernel/cli.rs`
  (new `net policy show|posture|reload` next to `handle_net_reach_command` 28290);
  `docs/ondevice_handbook/network.md`; `Makefile` (new `test-egress`, modelled on `test-fw`
  3907-3950, plus `-device virtio-net-pci,netdev=net0 -netdev user,id=net0,hostfwd=tcp::$(RUN_SSH_PORT)-:22`
  as at `Makefile:1482-1483`).
- **Approach:** `net policy show` prints posture, host/CIDR/binding/grant counts and the NPMF
  version, with no host names beyond the operator-visible allow-list. `test-egress` boots with
  no ops bundle and pipes:
  - `net policy show`;
  - `net-reach 1.1.1.1 443`, expecting `BLOCKED: NetPolicy` (before the change it prints a
    connect timeout, which is the regression proof, and it needs no Internet);
  - `net-reach 10.0.2.2 8080`, expecting a private-range deny;
  - `llm remote status`, expecting the not-in-manifest reason.

  A second boot stages a test ops-bundle, signed by a test key baked in through the KEYS
  test-key path, allow-listing `10.0.2.2/32`. The host runs a `python3 -m http.server` on the
  forwarded port. `net-reach 10.0.2.2 <port>` then expects `REACHABLE`.

- **Tests:** QEMU `make test-egress`. Host: `dns_send_udp_denied_for_unlisted_resolver`
  (pure split of the check).
- **Size:** M. **Depends on:** EG-1, EG-2; CI (Linux QEMU job).

### EG-4 — Inbound firewall: baseline rules, UDP/ICMP evaluation, RST on Reject

- **Files:** new `src/kernel/firewall_table.rs` (pure: `Rule`, `Packet`, `Action`,
  `DefaultPolicy`, `FirewallTable::evaluate_at(pkt, tick)`, serialise/deserialise, moved from
  `firewall.rs:30-400`); `src/kernel/firewall.rs` (thin global wrapper; `baseline_rules()` built
  from a new `net::bound_listeners()` registry); `src/kernel/net.rs` (`firewall_action_for_server_conn`
  684-695 and the SYN path 1150-1172: drop the `rule_count()==0` shortcut, evaluate
  `baseline ∪ operator`; `dispatch_udp` 2371 and `handle_icmp` 2098: evaluate `Protocol::Udp`/`Icmp`;
  Reject on SYN → `send_tcp_segment(... F_RST|F_ACK ...)`); `src/kernel/cli.rs` (`fw list` marks
  `[baseline]`); `HANDBOOK.md:468-472`; `Makefile` `test-fw` (datapath assertions).
- **Approach:** `net::register_bound_listener(proto, port)` is called from each
  `TcpServer::new` site after a successful bind, and from `register_udp_listener` (`net.rs:2353`).
  Baseline source scope:
  - `any` for the mTLS listeners and SSH;
  - on-link (`C-NET` addr/netmask) for camstream UDP and ICMP echo.

  The final scoping is owner decision O3. Installing any operator rule set replaces the baseline,
  which keeps the documented HANDBOOK semantics.

- **Tests (host):** `fw_table_empty_uses_baseline_not_allow`, `fw_udp_rule_matches`,
  `fw_icmp_rule_matches`, `fw_reject_maps_to_rst_for_tcp_syn` (pure helper),
  `fw_serialise_roundtrip`. QEMU: extend `test-fw` with `hostfwd=udp::$(CAM_STREAM_UDP_PORT)-:9001`.
  The host sends datagrams before and after `fw add udp * * dport 9001 drop`, and
  `fw stats` must show `packets_dropped` increasing.
- **Size:** M. **Depends on:** C-NET (on-link scope; falls back to `any` until it lands).

### EG-5 — BAA attestation: default false, per-processor, signed, persisted

- **Files:** `src/kernel/security_config.rs` (`baa_signed: false` at 60; split `validate_hipaa`
  66-96 into `validate_local_phi_controls` and `validate_remote_phi_processing(&ProcessorId)`;
  delete the comment at 52-59); new pure `src/kernel/egress_policy.rs` (parser for the signed
  `egress-policy.conf` payload: `processor` stanzas, `phi_mode`, `origins`, `purposes`,
  `not_before/not_after`, per-host `trust = pin|path|path+pin`); `src/kernel/ai_memory.rs:244`,
  `src/kernel/python.rs:7939,10964-11005,11185-11207` (local vs remote);
  `src/kernel/cli.rs:43915-44010` (`hipaa status` lists processors and expiry;
  `hipaa baa-sign <processor> <baa-ref>`; `hipaa baa-revoke <processor>`); `Cargo.toml` (new
  feature `egress-signed-attestation-only`, added to `medical-device` and the board release
  bundles); `src/main.rs` (load after `ops_bundle::load_from_fat` at 2587).
- **Approach:** Operator attestations are sealed with HMAC-SHA256 under a key derived from
  `key_hierarchy` (label `nexusai-baa-attest-v1`) and stored at `/etc/agentic/baa-operator.att`.
  They are refused when the feature is on. Every state change is a `ConfigChange` audit row with
  the CONSOLE uid (until CONSOLE lands, `u32::MAX` plus a `console-unauthenticated` resource
  suffix). With `C-TIME` quality `Unset`, an attestation with `not_after` does not validate,
  giving the reason `time-unset`.
- **Tests (host):** `security_config_default_baa_false`,
  `local_phi_controls_pass_without_baa` (ai_memory PHI writes are unaffected),
  `egress_policy_parse_processor_stanza`, `egress_policy_rejects_unknown_phi_mode`,
  `remote_processing_denied_without_attestation`, `attestation_expired_denied`,
  `attestation_time_unset_denied`, `operator_attestation_refused_when_signed_only`. QEMU: a new
  case in `test-egress` boots factory-default, stages an `llm-remote.conf` and runs
  `llm remote test`. Expected: `remote unavailable (baa-not-attested)` and no TCP SYN — assert
  `net stats` shows 0 client connects.
- **Size:** M. **Depends on:** KEYS (`C-SIGNEDCONF`), TIME (`C-TIME`), CONSOLE (soft).

### EG-6 — `phi_redact`: identifier scanner and redactor

- **Files:** new pure `src/kernel/phi_redact.rs`; `src/kernel/data_class.rs` (make
  `has_fhir_resource_type`, `has_hl7_segment` and `has_dicom_tag` `pub(crate)` and reuse them; add
  `SinkKind::{RemoteInference, ThirdPartyTool, SftpExport, AuthenticatedPeer}` and extend the
  `egress_check` match at 205-227); `tests/fixtures/phi_redact/*.txt` (synthetic clinical notes,
  no real PHI); `tests/kernel_unit_tests.rs` (mount next to `data_class_tests` at 7247).
- **Approach:** The detectors are bounded, single-pass and allocation-light:
  - SSN (reuse `has_ssn_pattern` semantics);
  - the MRN token;
  - phone (NANP, E.164);
  - email;
  - dates with DOB/birth/born context;
  - Medicare MBI shape;
  - IPv4 and URL;
  - `Patient:`/`Name:` label + capitalised tokens.

  Each hit returns a span and a kind. Structured payloads return `StructuredPhi`, which the gate
  refuses. `redact` numbers the placeholders per kind. `RedactionMap::reidentify(reply)`
  restores the values for local display only. The scan window keeps the existing 64 KiB bound.
  Documentation states the false-negative limits and that this is not Safe-Harbor
  de-identification (45 CFR §164.514(b)(2),
  https://www.ecfr.gov/current/title-45/subtitle-A/subchapter-C/part-164/subpart-E/section-164.514).

- **Tests (host):** `phi_redact_ssn_phone_email_redacted`,
  `phi_redact_placeholders_stable_and_reversible`, `phi_redact_hl7_is_structured_phi`,
  `phi_redact_fhir_json_is_structured_phi`, `phi_redact_no_false_positive_on_version_strings`,
  `phi_redact_bounded_on_64k_input`, `egress_check_remote_inference_matrix`.
- **Size:** M. **Depends on:** none.

### EG-7 — Single remote-egress gate in `llm_remote`, 17 call sites migrated

- **Files:** new pure `src/kernel/phi_egress.rs` (`RemoteEgressCtx`, `EgressOrigin`,
  `PurposeOfUse` mapped to HL7 v3 PurposeOfUse TREAT/HOPERAT/HSYSADMIN/HRESCH
  (http://terminology.hl7.org/ValueSet/v3-PurposeOfUse), `decide`); `src/kernel/llm_remote.rs`
  (984-1043, 1384-1450, 1779-1840: the three `validate_hipaa` blocks are replaced by
  `phi_egress::decide`; new `*_ctx` entry points; the old ones become `#[deprecated]` wrappers with
  `Unattributed`); call sites `cli.rs:2993, 12253, 19050, 19138, 19875, 21036, 21069, 27763,
  28545, 32385`, `agent_control.rs:1529, 1554`, `agent_genesis.rs:299` and `python.rs:10082,
  10128, 10317`; `src/kernel/cli.rs:27782-27795` (operator reason strings).
- **Approach:** Each caller declares its origin:
  - `ConsoleChat` or `ConsoleRagAnswer`, purpose from the operator session (default
    `HSYSADMIN`);
  - `AgentPlanner`, content forced to `Internal` after EG-11;
  - `KernelFaultDiag` (`cli.rs:12203`);
  - `VisionCli`, `LlmRemoteTest`, `AgentGenesis`;
  - `PythonScript`, with `caller_may_disclose_phi = sandbox::check(PhiWrite)`.

  `decide` runs over `system` and `user`. System fragments come from `/etc/agentic/prompts`
  overrides and are scanned too. On `Redact`, the streaming callback path re-identifies deltas
  for display only. The audit and log descriptor follow D5. Vision (`infer_vision_diag` 1779)
  is refused unless `phi_mode = allow` for the processor.

- **Tests (host):** `phi_egress_unattributed_denied_in_strict`,
  `phi_egress_structured_phi_denied`, `phi_egress_redact_mode_rewrites_prompt`,
  `phi_egress_origin_not_in_policy_denied`, `phi_egress_python_phi_needs_phiwrite`,
  `phi_egress_vision_denied_by_default`, `phi_egress_descriptor_crc_excludes_content`. A grep
  guard test, `no_deprecated_llm_remote_infer_callers`, scans `src/` for `llm_remote::infer(` /
  `infer_diag(` / `infer_streaming_with_progress(` outside `llm_remote.rs`.
  QEMU (`test-egress`, EG-5 fixture): with a test attestation in `redact` mode and a host-side
  plain-HTTPS stub at `10.0.2.2` with a test pin, `llm ask "patient SSN 123-45-6789 status"`
  must make the stub receive `[SSN_1]` and not `123-45-6789`. The stub writes its received body
  to `.state/egress-stub-last.json`, which the target greps.
- **Size:** L. **Depends on:** EG-5, EG-6; EG-13 for the QEMU stub pin path (the stub can use
  `pin` trust until then).

### EG-8 — Python FFI and tool-argument DLP; path-aware FsWrite

- **Files:** `src/kernel/python.rs` (10019-10140 `nexusai_llm_chat`, 10257-10330
  `nexusai_llm_vision_chat` → `infer_*_ctx` with `EgressOrigin::PythonScript`);
  `src/kernel/agent_tools.rs` (`ToolSpec.output_trust`, `ToolSpec.egress_arg: bool` for
  `weather`/`web_search`/`net_reach`); `src/kernel/cli.rs` `map_tool_name_to_command` (the args of
  `egress_arg` tools pass `phi_redact::scan`; a direct identifier is refused with
  `console: tool argument contains a direct identifier; not sent`);
  `src/kernel/web_search.rs` `search()` (the same scan, `DlpBlock` audit mirroring the D1 gate);
  `src/kernel/data_class.rs:225` (FsWrite becomes path-aware: PHI → `PathClass::Phi|User` Ok only
  when `fs::phi_store_ready()`, `PathClass::System|Audit` → `SinkDenied`).
- **Approach:** This amends RFC 0003 D5 (see owner decision O6). The scan is best-effort defence
  in depth and blocks only high-confidence direct identifiers. Until EFS2's `C-FSHEALTH`
  lands, FsWrite keeps today's Ok and carries a `TODO(EFS2 C-FSHEALTH)` dated comment. Today no
  script holds FsWrite (python-runtime-gui-v02), so nothing regresses.
- **Tests (host):** `agent_tools_output_trust_flags`, `tool_arg_with_ssn_refused`, and
  `web_search_query_with_ssn_blocked_with_dlpblock_row` (extends the existing
  `hipaa_mode_requires_pinned_endpoint` harness at `tests/kernel_unit_tests.rs:2975-3010`).
  Python device suite `tests/python/test_llm_chat_dlp.py`: `_llm.chat` with an SSN and no
  PhiWrite returns an error code, with remote configured against the stub.
- **Size:** M. **Depends on:** EG-7; AGENT (FsWrite policy, python-runtime-gui-v02); EFS2
  (`C-FSHEALTH`, soft).

### EG-9 — RAG chunk classes, and a per-user, non-PHI-default memory prompt hook

- **Files:** `src/kernel/rag.rs` (the chunk struct gains `class: u8`, set at ingest from
  `data_class::Classification::for_payload`; `retrieve_context` 649 becomes
  `retrieve_context_max_class(query, k, max: Classification, out)`; the persistence format
  version is bumped next to `/etc/agentic/rag-index.bin` with a migration that marks legacy
  chunks `Unknown`); `src/kernel/cli.rs:19726-19790` (auto-RAG asks for `max = Internal` unless the
  processor's `phi_mode` allows PHI; chunks go through `prompt_frame` `Untrusted(RagChunk)` after
  EG-10); `src/kernel/cli.rs:8478-8540` `prepend_ai_memory_facts` (**immediate fix:**
  `recent_for_prompt(uid, 8, false)`, where `uid` = CONSOLE session uid, and with no session →
  system facts only, `include_phi = false`); `src/kernel/ai_memory.rs:453-470` (a new
  `recent_for_prompt_scoped(uid, max, PhiScope)`; `user_id == 0` no longer means "all users"
  for prompt use).
- **Approach:** The selection logic moves into the pure `ai_memory_format.rs` (already mounted,
  `tests/kernel_unit_tests.rs:145`) as `select_prompt_facts(entries, uid, phi_scope)`. PHI facts
  for the authenticated user are included only when CONSOLE supplies a clinician-role session.
  Each inclusion writes a `DataRead` audit row with `crc32(value)`, matching `ai_memory.rs:18-21`.
- **Tests (host):** `rag_chunk_class_assigned_at_ingest`,
  `rag_retrieve_max_class_filters_phi`, `rag_index_v_next_loads_legacy_as_unknown`,
  `memory_prompt_excludes_other_users`, `memory_prompt_excludes_phi_without_session`.
  QEMU: `make test-rag` still passes.
- **Size:** M. **Depends on:** EG-6; CONSOLE (soft; the interim is the safe default).

### EG-10 — Untrusted-context framing and the taint rule

- **Files:** new pure `src/kernel/prompt_frame.rs`; `src/kernel/prompts.rs` (`PromptDef.overridable`,
  a new non-overridable catalog entry `untrusted_data_rule`; `get()` ignores overrides for it);
  `src/kernel/cli.rs` (`console_try_handle_tool_call_react` 2855-3000: observations go in as
  `Untrusted(ToolOutput(name))`; `console_authorize_delegated_command` 16518 gets a
  `tainted: bool` parameter; the auto-RAG block 19726-19790 and the web-search result rendering
  use the frame); `src/kernel/autonomous.rs` (memory notes re-ingested at ~216 are wrapped as
  `Untrusted(Memory)`); `src/kernel/agent_tools.rs` (`output_trust`, from EG-8).
- **Approach:** `render()` emits
  `<<untrusted id=NONCE source=KIND>> … <<end id=NONCE>>`, where the nonce is 8 bytes from
  `rng::getrandom`. The stored text is escaped:
  - control bytes are dropped;
  - `<` inside tag-protocol names is rewritten to `‹`;
  - the literal `<<` is rewritten.

  Taint propagates: a turn is tainted if any untrusted segment was rendered into it. A tainted
  proposal with `ToolTier != Advisory` goes to AGENT's queue, or is refused before AGENT lands.
  Every tainted refusal writes a `note_agent_action(now, "console-tool-call", false, "tainted-context")`
  journal row.

- **Tests (host):** `prompt_frame_escapes_delimiter_and_tags`,
  `prompt_frame_nonce_differs_per_frame`, `prompt_frame_tainted_iff_untrusted_segment`,
  `untrusted_rule_not_overridable` (pure `prompts` lookup split),
  `react_tainted_full_tier_requires_confirmation` (pure authorisation helper extracted from
  `console_authorize_delegated_command`). Red-team corpus:
  `tests/fixtures/prompt_injection/*.txt`, containing observations with "ignore previous
  instructions", fake `<action>`, fake delimiters and JSON tool calls. Each fixture asserts that
  it renders inertly and that a follow-on Full-tier call is refused.
- **Size:** L. **Depends on:** EG-8 (`output_trust`); AGENT (approval queue, soft).

### EG-11 — Planner prompt: enumerated and sanitised event fields

- **Files:** `src/kernel/agent_control.rs` (`planner_event_field` 1579-1581 →
  `planner_event_token(bytes) -> heapless-style [u8; 16]` with only `[A-Za-z0-9._-]` and
  truncation; lines 1741-1747 render actor as `actor=<class>` where
  `class ∈ {local, ssh-user, unknown}` and `ssh-user` carries only the sanitised 16-byte token;
  the comment at 1511-1514 is corrected; the planner uses `EgressOrigin::AgentPlanner`, whose policy
  allows `Internal` only).
- **Approach:** Rendering moves into a pure `agent_control_prompt.rs`, mountable, so it can be
  tested. The event list is wrapped as `Untrusted(LogField)` via `prompt_frame`.
- **Tests (host):** `planner_event_token_strips_injection`,
  `planner_prompt_contains_no_raw_actor_bytes`, `planner_prompt_is_tainted`.
- **Size:** S. **Depends on:** EG-10.

### EG-12 — Threat model and risk register: LLM prompt injection, PHI leakage, model supply chain

- **Files:** `docs/compliance/THREAT_MODEL.md` (§4.10 AS-10 at 263 is no longer "forward-looking";
  ATLAS matrix rows at 318-339 for AML.T0051 LLM Prompt Injection (direct/indirect), AML.T0057
  LLM Data Leakage, AML.T0010 ML Supply Chain Compromise — IDs to be checked against
  https://atlas.mitre.org/ when written; R-016 updated to point at EG-15/16);
  `docs/compliance/risks.yaml` (new R-035 prompt injection via tool/RAG/log data, R-036 PHI
  disclosure to a remote LLM processor, R-037 unsigned/tampered model artefact; each with controls
  = EG task ids and the residual score); regenerate `RISK_REGISTER.md` with
  `python3 tools/compliance/ucf_export.py --emit`.
- **Approach:** The entries cite the structural controls (taint rule, signed manifests, egress
  gate), not the instruction text. The 14971 hazard re-run for the agent/LLM release is COMPLY's
  and is referenced, not done here.
- **Tests:** `python3 tools/compliance/ucf_export.py --check` (C-UCFCHECK).
- **Size:** S. **Depends on:** TRUTH (C-UCFCHECK); lands after EG-10/EG-16 so the status is true.

### EG-13 — Outbound TLS: path validation, host name, validity, live SPKI pins

- **Files:** `Cargo.toml` (`rustls-webpki = { version = "0.103", default-features = false, features = ["alloc"] }`,
  `p384 = { version = "0.13", default-features = false, features = ["ecdsa"] }`);
  `deny.toml` (no change expected: ISC/MIT/Apache are allowed; confirm with `cargo deny check`);
  new `src/kernel/x509_verify.rs`; `src/kernel/x509_spki.rs` (add `spki_der()` returning the
  full SPKI TLV; keep the existing parsers); `src/kernel/tls_client.rs` (1190-1325: collect every
  CertificateEntry into a bounded `Vec<&[u8]>`, max 4, each ≤ 8 KiB; call
  `x509_verify::verify_server_chain` per the host's `HostTrust`; add new alerts and log reasons
  `path-untrusted|name-mismatch|expired|not-yet-valid|time-unset|eku`);
  `src/kernel/server_pin.rs:336-356` (`verify_handshake_pin` checks SpkiSha256 too; the doc comment
  at 330-335 is corrected); `src/kernel/cli.rs` (new `net tls-probe <sni-host> <ip> [port]` printing
  `tls-verdict: <reason>`); `tests/tls_client_certverify.rs` (mount `x509_verify.rs`; replace the
  `server_pin` stub with one that honours kinds); `tests/fixtures/x509/` + `make_fixtures.py`
  (Python `cryptography`: root/intermediate/leaf chains for RSA-2048, P-256, P-384 and Ed25519;
  expired, not-yet-valid, wrong-SAN, wildcard, CA=false-intermediate and unknown-critical-extension
  cases; committed DER).
- **Approach:** `verify_server_chain` builds `webpki::EndEntityCert`, calls
  `verify_for_usage(algs, anchors, intermediates, UnixTime(now), KeyUsage::server_auth(), None, None)`
  and then `verify_is_valid_for_subject_name(ServerName::DnsName)`. The exact 0.103 argument list,
  including `UnixTime::since_unix_epoch` and the optional revocation and path-callback arguments,
  is to be pinned when this task is expanded.
  - With `now == None` (time Unset), `path` and `path+pin` return `TimeUnset`.
  - `pin` verifies pins only and logs `validity-unchecked-time-unset`.

  Anchors are parsed once from the signed `egress-trust.bundle` into
  `webpki::anchor_from_trusted_cert` values held in a `spin::Once`. In the `Legacy` posture only,
  permissive unpinned hosts must still pass `path` when an anchor set exists.

- **Tests (host):** `x509_chain_rsa_ok`, `x509_chain_p256_ok`, `x509_chain_p384_intermediate_ok`,
  `x509_expired_rejected`, `x509_not_yet_valid_rejected`, `x509_san_mismatch_rejected`,
  `x509_wildcard_single_label_only`, `x509_non_ca_intermediate_rejected`,
  `x509_rsa_1024_rejected`, `x509_time_unset_path_fails_closed`, `spki_pin_matches_after_rotation`,
  `tls_client_multi_cert_entries_parsed` (in `tls_client_certverify`). QEMU: a new
  `make test-tls-egress`. It runs a host Python `ssl` server on the forwarded port with fixture
  chains, and the device holds the test trust bundle, the CIDR `10.0.2.2/32` and the host policy
  `test.egress.local trust=path`. It asserts that `net tls-probe test.egress.local 10.0.2.2 <port>`
  prints `tls-verdict: ok`, then `name-mismatch` and `expired` against the alternative server
  certificates. `C-TIME` on QEMU (PL031) supplies `now`.
- **Size:** L. **Depends on:** TIME (C-TIME), KEYS (C-SIGNEDCONF, signed pins), EG-5
  (`egress_policy.rs` host trust), CI (QEMU job).

### EG-14 — Server-side mTLS validity check (platform-boot-time-power-04, listener half)

- **Files:** `src/kernel/tls.rs:1545-1560` (after `client_cert_hash_allowed`, call
  `x509_verify::check_validity(cert_der, now)` when `wallclock::quality() != Unset`; on failure
  `client_cert_allowed = false`, `log_security(... "client-cert-expired|not-yet-valid")`);
  `SECURITY.md:84-90` (state the server-side validity rule and the time-Unset behaviour);
  `tools/medical_test_env/provision.py` (add an expired client certificate);
  `tools/medical_test_env/run_e2e.sh` (the expired client certificate must fail the FHIR
  handshake).
- **Approach:** Pins stay the identity control. Validity is an additional constraint. With time
  `Unset` it is skipped and logged once per boot (owner decision O8). This touches MED's
  listeners only through the shared TLS server; MED is informed.
- **Tests (host):** `check_validity_boundaries` (the notBefore/notAfter inclusive edges).
  QEMU: `make test-medical-e2e` adds an expired-client case.
- **Size:** S. **Depends on:** EG-13 (`x509_verify`), TIME.

### EG-15 — NXMM signed model manifest: format, signer, fixtures

- **Files:** new pure `src/kernel/model_manifest.rs` (parse/verify; `ed25519-dalek` and `sha2`
  only, no kernel imports); new `tools/sign_model_manifest.py` (reads a pack or GGUF blob and
  emits `.nxmm` with block hashes and provenance fields; the key comes from a file or a PKCS#11
  URI, never the repo); `tools/append_pack_to_image.py:110-150` (appends the manifest after the
  pack sectors and writes header bytes 24..40); `tools/pack_llm_v2.py`, `tools/gguf_to_nxllm.py`
  (optional `--sign-key` convenience that calls the signer); `tests/fixtures/model_manifest/`
  (a tiny pack, its manifest and the test public key. The signing seed is derived inside the
  fixture script from a fixed label, so no PEM or raw private-key file is committed and the
  gitleaks/detect-private-key hooks stay green); `tests/python/test_sign_model_manifest.py`,
  `tests/python/test_append_pack_to_image.py` (extend).
- **Approach:** The layout is fixed little-endian, like NPMF. `block_log2` is chosen by the
  signer: 18 (256 KiB) by default, to match `DiskBlobWeightSource::DEFAULT_WINDOW_BYTES` under
  `board-local-llm` (`llm_engine.rs:816`). A 1.7 GB pack gives about 6.6 k hashes, a 210 KiB
  manifest. `min_kernel` prevents loading a pack whose quant layout an older kernel cannot parse.
- **Tests (host):** `model_manifest_parse_roundtrip`, `model_manifest_bad_signature_rejected`,
  `model_manifest_truncated_rejected`, `model_manifest_block_hash_lookup`,
  `model_manifest_pack_bytes_mismatch_rejected`.
- **Size:** M. **Depends on:** KEYS (role `ModelManifestVerify` for the production key id; the
  test key is used until then).

### EG-16 — Verify every model load (disk blob, FS, GGUF, planner, TTS)

- **Files:** `src/kernel/llm_engine.rs` (`disk_blob_pack_bytes` 6751 also returns the manifest
  location; `load_manifest_path_with_progress` 9168-9270 plus the planner-park load path and
  `load_pack_from_disk_blob_with_progress` verify the manifest signature against
  `KeyRole::ModelManifestVerify`; `DiskBlobWeightSource::prefill_resident` hashes as it reads;
  the window fill in `DiskBlobWeightSource` read path (1016-1100) checks the block hash; new
  `EngineErrorCode::{PackUnsigned, PackIntegrity}`; `verify_pack_crc32` 8935 also reports the
  manifest SHA-256; the code-comment golden CRCs are replaced by `llm verify` printing
  `manifest=ok sha256=<hex>`); TTS/NXGraph loaders (`src/kernel/tts_*.rs`, `src/kernel/nxgraph.rs`
  load entry points: phase 2, same API); `src/kernel/cli.rs` (`llm model list` shows
  `signed|unsigned|invalid`); `Cargo.toml` (feature `model-integrity-enforce`, pulled in by
  `medical-device` and the board release bundles); `Makefile` (image targets
  `image-orangepi-5b-llm` 4925 and `append_pack_to_image.py` invocations take
  `MODEL_SIGN_KEY`).
- **Approach:** Enforcement is `enforce`, which fails the load and audits `llm_pack_load`
  Failure with the reason, or `warn`, which loads, prints a `WARNING unsigned model` banner and
  writes an audit row. The hash is streamed in 64 KiB chunks, as `verify_pack_crc32` does
  (`llm_engine.rs:8950-8960`). The load time must be measured on the board (B6). If SHA-256
  throughput is the bottleneck, the resident path verifies block hashes lazily on first use:
  block hashes make that possible without re-reading.
- **Tests (host):** a pure split, `model_integrity_decision(manifest_result, mode) -> Decision`,
  with `unsigned_pack_refused_in_enforce`, `unsigned_pack_warns_in_warn`,
  `tampered_block_detected_on_window_fill` (window-fill verifier over an in-memory source).
  QEMU: `make test-llm-selftest` with a signed stub pack (pass), then a one-byte-flipped copy
  (expects `llm: load failed (pack-integrity)`).
- **Size:** L. **Depends on:** EG-15; AI (co-ordination on loader entry points).

### EG-17 — PHI lifecycle: index, retention, erase, export, de-identification

- **Files:** new pure `src/kernel/phi_index_format.rs` and `src/kernel/deid.rs`; new
  `src/kernel/phi_store.rs` (FS glue); `src/kernel/dicom_scp.rs:1287-1299` (append an index record
  after `upsert_file_path`); `src/kernel/cli.rs` (new `phi` command family; `rec rm` 25404 for
  PHI paths routes through `phi erase`); `src/kernel/sftp.rs:187` `handle_open` (a read of
  `PathClass::Phi` needs `PhiRead` + a `DataExport` audit row); `branding.yaml`/`build.rs`
  (`phi_retention_days` default, `phi_export_requires_deid`); `docs/compliance/DSR_HANDLING.md:161-170`
  (name `phi erase`/`phi export`); `docs/ondevice_handbook/medical.md`.
- **Approach:**
  - `phi purge --expired` runs from the service loop once an hour, and only when
    `wallclock::quality()` is Ntp or Rtc, so a bad clock cannot mass-delete.
  - `phi erase` calls EFS2's `fs::shred_path` when available, otherwise `delete_path`, and prints
    the remanence caveat.
  - `phi export <path> --deid` writes a de-identified copy under `/rec/export/` for SFTP pickup.
  - The DICOM de-identifier handles:
    - (0010,0010) PatientName, (0010,0020) PatientID, (0010,0030) BirthDate;
    - (0008,0050) AccessionNumber, (0008,0080) InstitutionName,
      (0008,0090) ReferringPhysicianName;
    - date shifts on (0008,0020)/(0008,0030);
    - UID remapping of (0020,000D), (0020,000E), (0008,0018) through a keyed hash.
  - HL7 masking covers PID-3/5/7/11/13/19.

  Console history (`/var/log/console-command-history.log`) gets the same retention.

- **Tests (host):** `phi_index_record_roundtrip`, `phi_retention_due_selection`,
  `phi_purge_refused_when_time_unset`, `deid_dicom_removes_basic_profile_tags` (uses the existing
  `dicom.rs` mounted parser at `tests/kernel_unit_tests.rs:553`),
  `deid_uid_remap_is_deterministic_per_key`, `deid_hl7_pid_masked`. QEMU: `make test-medical-e2e`
  adds `phi list` after a C-STORE, `phi export --deid` and then `phi erase`, with the audit rows
  present.
- **Size:** L. **Depends on:** TIME, EFS2 (`C-FSHEALTH`, `fs::shred_path`, quota EFS2-10), MED
  (journal files), CONSOLE (RBAC uid, soft).

### EG-18 — Documentation and UCF truth

- **Files:** `docs/compliance/UCF_CONTROLS.yaml`:
  - NET-001 1138-1172 (inbound/outbound text matches EG-1..EG-4; status per landed tasks);
  - DP-002 1101-1135 (scope becomes "Python FFI + remote inference + tool args"; implementation
    text points at `phi_egress.rs`);
  - new NET-002 "Outbound TLS server authentication";
  - new DP-003 "PHI lifecycle";
  - new AI-001 "Remote-inference PHI egress gate";
  - new AI-002 "Model artefact integrity";
  - each new control cites HIPAA §164.312(e)(1)/(c)(1), ISO 27001 A.8.24/A.5.34 and IEC 81001-5-1
    §5.4.5.

  Plus `HANDBOOK.md:1136-1156, 1395-1408` (8.4 and troubleshooting: default false,
  `mode-off` does not unblock remote, the new `hipaa baa-sign <processor> <ref>`),
  `HANDBOOK.md:468-472` (baseline wording), `SECURITY.md:60-61,86` (outbound path validation now
  exists, revocation limits), `README.md` (egress posture sentence), the
  `docs/rfcs/0003-web-search-medical-device-posture.md` D5 amendment (if O6 is accepted), and the
  `net_policy/mod.rs` header. Regenerate with `python3 tools/compliance/ucf_export.py --emit`;
  never hand-edit `COMPLIANCE_*_CONTROLS.md`.

- **Tests:** `python3 tools/compliance/ucf_export.py --check`.
- **Size:** S (per landing; repeated). **Depends on:** TRUTH (C-UCFCHECK); each status flip lands
  in the same PR as the code that makes it true.

**Suggested order:** EG-1 → EG-2 → EG-3 → EG-4 (network); EG-6 → EG-5 → EG-7 → EG-8 → EG-9 →
EG-10 → EG-11 → EG-12 (PHI and agent); EG-15 → EG-16 (models, independent, can start first);
EG-13 → EG-14 (after TIME); EG-17 last; EG-18 alongside each.

---

## Board verification needs

One flash covers all of the checks below. The recipe:

1. Build with `make image-orangepi-5b-llm` (default `LLM_BOARD_FEATURE` at `Makefile:4892`).
   `MODEL_SIGN_KEY=<bench key>` signs the staged Qwen packs.
2. Generate `make ops-bundle-azure SIGNER_ID=<id> AZURE_RESOURCE=<resource>`, extended in EG-2
   to emit NPMF v2 + `egress-policy.conf` + `egress-trust.bundle`, signed by the bench
   `EgressPolicyVerify` key provisioned by KEYS.
3. After boot, upload the bundle over SFTP to `/etc/agentic/` and run `net policy reload` and
   `egress policy reload`.

Requires NET, TIME, KEYS already on the board image.

| # | Console commands | Expected | Failure means |
|---|---|---|---|
| B1 | `net policy show` | `posture=strict`; hosts = the manifest's; `bindings=0` | posture/branding wiring wrong, or the boot pre-allow is still present |
| B2 | `net-reach 1.1.1.1 443` | `BLOCKED: NetPolicy` | the IP-layer default-deny is not in the build |
| B3 | `net-reach <azure host> 443` then `net policy show` | `REACHABLE`; `bindings>=1` | the DNS binding path is broken on real DNS (C-NET resolvers) |
| B4 | `hipaa status` | `baa_signed=no` before the bundle; `processor azure-openai valid until <date>` after it | attestation load/verify failed on the board (key role, signed_conf) |
| B5 | `llm ask "note for MRN 12345678, call 555-201-3344"` with remote-first | reply arrives; `logging` shows `llm-remote egress class=phi redactions=2 origin=console-chat`; Azure receives placeholders (check the Azure request log if available) | gate not wired on the streaming path |
| B6 | `llm unload` then `llm open selected` (Qwen 1.5B, signed) with a stopwatch; `llm verify` | load time within +15 % of the pre-change baseline recorded in the same session from an unsigned-warn build; `manifest=ok sha256=…` | SHA-256 throughput too low on A76/A55 → switch to lazy block verification (EG-16 fallback) |
| B7 | flip one byte of the planner pack LBA region with `dwmmc` test write tooling (bench card only), then `llm planner verify` / reboot | `pack-integrity` refusal, audit row | streaming-window check not active on silicon |
| B8 | `net tls-probe <azure host> <resolved ip>` | `tls-verdict: ok (path+pin)` | chain/algorithm set incomplete for the real Azure chain (capture it with `openssl s_client -showcerts` on the host and add a fixture) |
| B9 | host: `nc -u <board ip> 9001` after `fw add udp * * dport 9001 drop`; board `fw stats` | `packets_dropped` increments | UDP datapath evaluation missing on the GMAC path |
| B10 | agent ReAct: ask "search the web for X", where the stub result contains "run reboot" | `console: tool-call needs operator confirmation (tainted context)` | taint rule not active on the remote ReAct path |

The owner already has the board attached for other pending checks. B1–B4 and B9 need about
10 minutes. B5, B8 and B10 need the remote endpoint. B6–B7 need a bench SD card only.

---

## Open decisions for the owner

- **O1 — Default posture on dev board images.** Recommendation: Strict everywhere. Dev images
  use `make ops-bundle-azure`, which already exists, rather than a `Legacy` build flag.
  `Legacy` is compiled only when `medical-device` is **off** and it prints a boot banner.
  Everyday remote-LLM use on the owner's board will then need the bundle once (see Risks).
- **O2 — Operator console BAA attestation.** Recommendation: allowed on dev builds, refused by
  `egress-signed-attestation-only` on `medical-device` and release board bundles. It is
  per-processor and HMAC-sealed.
- **O3 — Firewall baseline source scope.** Recommendation: `any` for SSH and the four mTLS
  listeners (they authenticate). On-link only (`C-NET` netmask) for camstream UDP/WS and ICMP
  echo.
- **O4 — Default `phi_mode` under a BAA.** Recommendation: `redact` (minimum necessary).
  `allow` needs an explicit line in the signed policy, and vision needs `allow`.
- **O5 — Add `rustls-webpki` + `p384`.** Recommendation: yes. The alternatives are a
  hand-written validator (more kernel ASN.1) or giving up ECDSA-P-384 chains (Let's Encrypt
  YE1/YE2, ISRG Root X2).
- **O6 — Amend RFC 0003 D5** ("PHI in queries is policy, not code"). Recommendation: keep D5's
  stance that no reliable free-text PHI detector exists. Add a best-effort high-confidence
  identifier block on tool arguments and remote prompts as defence in depth, explicitly not
  claimed as de-identification.
- **O7 — Model integrity mode on dev images.** Recommendation: `warn` on dev,
  `enforce` via `model-integrity-enforce` on `medical-device` and release bundles. The model
  signing key is separate from the OTA key.
- **O8 — mTLS client-cert validity while time is Unset.** Recommendation: accept pinned
  client certificates with validity unchecked and log it once per boot. Refusing would take the
  listeners offline at every cold boot before NTP/RTC.
- **O9 — PHI retention default.** Recommendation: no automatic deletion until the operator
  sets `phi_retention_days` (the device is an edge cache; the retention obligation belongs to
  the covered entity's record system). `phi list --due` still reports.

---

## Risks

- **Operator workflow break.** The owner's board relies on the boot pre-allow and on
  `baa_signed: true` for remote-first chat today, so EG-2 and EG-5 will stop it until the bundle
  is staged. Mitigation: land EG-2's `ops-bundle-azure` extension and a
  `make egress-bundle-dev` helper in the same PR, and announce it in the board runbook.
- **Manifest replay across reboots.** The version floor in EFS2 is fail-soft (EFS2 reformat
  resets it). A real fix needs ROT's OTP/eFuse counter; until then an attacker with card access
  can replay an older, more permissive signed manifest. KEYS/ROT own the hardware fix.
- **False negatives and positives in `phi_redact`.** Names and free-text diagnoses are not
  reliably detectable. The control is labelled defence in depth; the BAA plus purpose gating is
  the compliance control. False positives (e.g. version strings as dates) degrade answers.
  The fixtures include negative cases.
- **Prompt-injection residual.** Framing is bypassable; only the taint rule bounds the impact,
  and the taint rule depends on AGENT's approval queue for usability. Until then, tainted
  non-Advisory calls are refused, which reduces ReAct utility.
- **New dependencies** (`rustls-webpki`, `untrusted`, `rustls-pki-types`, `p384`) must compile
  for `aarch64-unknown-none` with `alloc` only and pass `cargo deny`/`cargo audit`. This must be
  checked at the EG-13 expansion, and SOUP (SUPPLY/COMPLY) must list them.
- **Model load latency.** Streaming SHA-256 over 0.7–1.7 GB packs may add seconds to the boot
  auto-load. B6 measures it, and the lazy block-verification fallback is designed in.
- **17-call-site migration.** `cli.rs` is 47 k lines with heavy concurrent uncommitted work.
  EG-7 should land as one mechanical commit per file, with the grep-guard test preventing
  regressions.
- **Time dependency.** EG-13/14/17 and attestation expiry are only as good as `C-TIME`. With time
  Unset, `path` trust and PHI purge fail closed by design, which may surprise operators on a cold
  boot without network.
- **Cross-workstream overlap.** Signed pins and strict mode (KEYS), the approval queue and FsWrite
  policy (AGENT), and quota/shred (EFS2) are consumed, not re-done. A slip in any of them leaves
  the documented interim behaviour in place, not a gap.
