# Evidentiary Audit Trail: Ordering, Durability, Integrity, Export and Management API — Outline Plan

> **Status:** Outline. Expand it into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** Turn the audit subsystem into evidence a HIPAA §164.312(b) / §164.312(c)(1) auditor can rely on. Every audit entry is persisted under load, including while the console, GUI, Python or the LLM is busy. The chain links across every boot boundary. Records carry a keyed tag and periodic signed checkpoints. The device checks its own trail at boot. Records leave the device through an authenticated pull and acknowledgement channel before anything is rotated away. The management surface (REST, GraphQL, gRPC, metrics, readiness) serves real data under the right scopes and matches its published spec.

**Architecture:** Two new pure, host-mountable modules carry the logic.

- `src/kernel/audit_chain.rs` owns the v2 record format, the SHA-256 chain, HMAC tags, Ed25519 checkpoints, verification, relinking and the flush and sidecar decisions.
- `src/kernel/audit_store.rs` owns the segment store, the head record, retention and acks. It is generic over a small `LogFs` trait, so host tests can drive it against the *real* EFS2 (`tests/kernel_unit_tests.rs:39889` already mounts `fs.rs` over mock block devices).

`audit.rs` shrinks to the kernel glue: lock, RAM ring, actor context, service task. The RAM ring becomes the persistence queue through a persist cursor, which replaces the 32-slot copy queue. Flushes coalesce into one append plus one head upsert, and run from an ungated scheduler task plus the Tier-1 service pump. The management API is driven from one route and scope table (`mgmt_routes.rs`), and the served OpenAPI spec is checked against that table in host tests.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md` + `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`

**Entry criteria:**

- **Can start now, with no Tier-1 dependency:** AUDIT-1 (boot-order relink and sidecar hotfix) and AUDIT-8 (register the management API, scopes, query routing, response streaming, truthful spec). Both touch only audit/mgmt/https code and are covered by host tests plus QEMU.
- **Phase A (AUDIT-2..6)** needs these contracts landed:
  - **TIME** (`C-TIME`: `wallclock::monotonic_ms`, `now_unix_secs`, `quality`);
  - **SVC** (`C-SVC`: `service_pump(PumpOrigin)`);
  - **FAULT** (`C-FAULT`: `safe_reset`, `last_reset_reason`, `supervisor::report_fault`);
  - **KEYS** (`C-KEYROLES` naming and key inventory);
  - **CI** (`C-AUDITSHIM` and the Linux QEMU job, so `make test-audit-trail` runs in CI).
- **Phase B (AUDIT-7, 9, 10, 11)** also needs **EFS2** (`C-FSHEALTH`: `FsError::{Io, ReadOnly, QuotaExceeded, Busy, NoLogSpace}`, `path_class`, `seal_path`, the `/var/log` reserve) and **KEYS** `C-SIGNEDCONF`.
- **Phase C (AUDIT-12..16)** needs Phase A and B, plus **TRUTH** `C-UCFCHECK` for AUDIT-16.

---

## Findings covered

Every finding below was re-checked against the current tree on 2026-09-29. Line numbers are current. "Confirmed" means the defect is present exactly as cited or as corrected here.

| Finding | Sev | Status in current tree (verified evidence) | Task |
|---|---|---|---|
| audit-logging-observability-03 | high | **confirmed.** `mgmt_api::init()` (`src/kernel/mgmt_api.rs:59-115`) has no caller. The `https::init()` block (`src/main.rs:3862-3900`) registers only FHIR routes. **Worse than stated:** (a) routes match on the exact request-target including the query (`src/kernel/https.rs:855` `route.path == request.path`; the parser keeps `?…` at `https.rs:1076`), so `/api/v1/audit?count=N`, which `tools/compliance/mdm_sample_client.py:73-78` sends, would 404 even once registered; (b) `TlsSession.tx_buf` is 4096 B (`src/kernel/tls.rs:678`) and `send_app_data` silently truncates the record (`tls.rs:1884-1893`), so the 14,399 B `openapi.yaml` and any audit JSON over about 4 KiB would be served corrupt | AUDIT-8 |
| audit-logging-observability-04 | high | **confirmed (latent).** `/graphql` is registered with `SCOPE_DEVICE_STATUS` (`mgmt_api.rs:96-101`). `handle_graphql` dispatches `AuditEntries` and `AttestationQuote` with no identity or scope check (`mgmt_api.rs:163-182`). `HttpRequest` (`https.rs:111-116`) carries no peer identity, so a handler cannot check scope. The critic suggests folding it into -03 | AUDIT-8 |
| audit-logging-observability-05 | high | **confirmed.** `PENDING_CAP = 32` (`src/kernel/audit.rs:501`). Overflow drops and counts (`audit.rs:548-553`). `persist_dropped_count()` (`audit.rs:592`) has no caller. The flush runs every 4th 20 Hz tick with budget 1, gated on 2 s of operator idleness (`main.rs:145-147`, `653-660`), and sits *inside* `task_service_io`, which returns early while Python or a GUI is active (`main.rs:545-550`) | AUDIT-3, AUDIT-13 |
| audit-logging-observability-06 | high | **confirmed.** `logging::drain_remote` (`src/kernel/logging.rs:398`) has no caller, and `RemoteEnvelope` (`logging.rs:53-60`) has no payload. `/nexusai.Logs/StreamEntries` streams the gRPC connection ring (`src/kernel/grpc.rs:1646-1720`). `tools/compliance/log_shipper.py:88` reads stdin/file only | AUDIT-10 |
| audit-logging-observability-07 | high | **confirmed.** `LOG_MAC_KEY` is a compile-time constant (`logging.rs:24`) used with `fnv1a64` (`logging.rs:355`, `666-673`). The chain is unkeyed SHA-256 (`audit.rs:208-215`). The seed is a plain delete+create file (`audit.rs:598-609`). `docs/compliance/LOG_RETENTION_POLICY.md:51` claims "HMAC-SHA256 chained per-record" | AUDIT-2, AUDIT-4, AUDIT-6 |
| audit-logging-observability-08 | high | **confirmed.** The text log rotates at 14 KiB, deleting `.1` (`logging.rs:17`, `443-462`). The chain rotates at 256 KiB, silently deleting `.prev` (`audit.rs:499`, `611-622`). **New:** `rotate_if_needed` allocates a stack probe of `AUDIT_LOG_ROTATE_BYTES` (`logging.rs:449`), so retention cannot be raised without replacing the probe with `fs::stat_path` | AUDIT-9, AUDIT-4 |
| audit-logging-observability-13 | medium | **confirmed.** `metrics_stream_handler` fakes a "Synthetic: sawtooth" (`grpc.rs:1578-1640`, values at `1612-1618`). It also emits a raw 8-byte payload, not the `UtilizationSnapshot` message of `docs/api/proto/nexusai_metrics.proto`. `/health` is a constant registered with `require_mtls=false` (`https.rs:395`, `1264-1268`). GetStatus uptime is `poll_tick / 50` (`grpc.rs:1496`). `metrics::drain_snapshots` (`metrics.rs:267`) is unused, but `record_snapshot` is live (`main.rs:275`) | AUDIT-13 |
| audit-logging-observability-16 | medium | **confirmed.** `run_due_checks` (`src/kernel/compliance/runtime.rs:63`), `register_control` (`runtime.rs:52`, `unsafe` + `static mut`) and `collect_recent` (`collector.rs:51`) have no caller outside `src/kernel/compliance/`. `mod.rs:6` says "planned in SP-7" | AUDIT-14 |
| audit-logging-observability-17 | medium | **confirmed.** `session_begin` (`src/kernel/agent_audit.rs:152`) and `session_end` (`agent_audit.rs:224`) have no caller. `#![allow(dead_code)]` is at `agent_audit.rs:36`, and `MAX_LIVE_SESSIONS = 4` returns `None` silently (`agent_audit.rs:144-190`). Only `handle_agent_audit_command` (`src/kernel/cli.rs:36609`) reads manifests | AUDIT-15 |
| audit-logging-observability-18 | medium | **confirmed.** The private 64-slot gRPC ring (`grpc.rs:128`, `498`, `1379-1388`) is served by `AuditLog/GetEntries` (`grpc.rs:1530-1552`). `HANDBOOK.md:361`, `915-916` and `1480` call `/var/log/audit.log` the hash chain (the chain is `/var/log/audit.chain`, `audit.rs:495`). `README.md:101` documents `/var/logging.log`, which no code writes | AUDIT-12, AUDIT-16 |
| audit-logging-observability-19 | medium | **confirmed.** `ota.rs` has zero `audit::`/`logging::` calls. `firewall.rs` mutators (`firewall.rs:513-533`, `759-790`) emit only `logging::log_security` (`firewall.rs:537`, `563`, `638`, `662`, `744`, `763`, `782`, `806`, `838`). `fhir.rs:49-58` logs `user_id: u32::MAX`. `AuditEntry.resource` is `&'static str` (`audit.rs:167`) | AUDIT-7 (OTA half coordinated with OTA's verdict records) |
| audit-logging-observability-20 | medium | **confirmed.** `SANDBOX_ENABLED` defaults to false (`src/kernel/python.rs:54`), and `sandbox_path_allowed` returns true when disabled (`python.rs:143-146`). `FsError` has no protection error (`fs.rs:425-443`). `fs.rs` has no protected-path concept | AUDIT-11 |
| audit-logging-observability-21 | low | **confirmed.** `LogEvent` has no level and no correlation id (`logging.rs:43-51`). `RECENT_FIELD_LEN=32` (`logging.rs:22`). The panic handler passes tick 0 (`main.rs:4215-4222`), while `append_runtime_log_line` passes cntvct (`main.rs:163-168`). There are 358 wrapper call sites and zero external `LogEvent {` literals, so the struct can grow internally | AUDIT-4 |
| audit-logging-observability-v01 | high | **confirmed, and the review's next step alone is insufficient.** RK3588 PCR extends at `main.rs:2419-2427` audit (`attestation.rs:250-257`) *before* `fs::init()` (`main.rs:2504`), not just before `init_persist()` (`main.rs:2602`). `ops_bundle::load_from_fat` (`main.rs:2587`) also precedes it. `genesis_prev()` returns zeros until `SEED_SET` (`audit.rs:535-543`) | AUDIT-1 |
| audit-logging-observability-v02 | medium | **confirmed.** `flush_pending` calls `write_seed_sidecar()` before checking the queue (`audit.rs:636-637`). `init_persist` never sets `LAST_PERSISTED_HASH` (`audit.rs:570-588`), so the first pass writes 32 zero bytes (`audit.rs:602-608`) | AUDIT-1, AUDIT-2 |
| audit-logging-observability-v04 | medium | **confirmed, and wider.** `nexusai_audit_v1.proto:35-80` `AuditEntry{uint32 timestamp,…}` vs the handler's `{uint64 tick,event,conn_idx,status}` (`grpc.rs:1518-1552`). The proto `Action` enum is **offset by +1** from the kernel `AuditAction` and stops at `DLP_BLOCK`, while the kernel has 29 variants (`audit.rs:48-105`), although the proto says the codes "match". `device_status_handler` (`grpc.rs:1485-1512`) puts `uint64 uptime` in field 2, where `nexusai_device_v1.proto` has `string kernel_version`, a wire-type conflict. `logging::drain_recent` is destructive and already consumed by `agent_control.rs:3042` | AUDIT-12 |
| audit-logging-observability-v05 | medium | **confirmed.** `init_persist` only stats `audit.chain` (`audit.rs:584-586`). `flush_pending` recreates a missing chain file silently (`audit.rs:657-659`). No code reads `audit.chain` back | AUDIT-6 |
| audit-logging-observability-v06 | medium | **confirmed.** `LOCAL_QUEUE_CAP=64` overwrites the oldest entry and counts it (`logging.rs:20`, `489-492`). `snapshot_drop_counters()` (`logging.rs:394-396`) has no caller. The panic handler's `log_security` (`main.rs:4215-4222`) lands in a queue that is never flushed | AUDIT-4, AUDIT-5, AUDIT-13 |
| reliability-resilience-07 | high | **confirmed** (same as -05; the gate is the operator-input idleness `io_recently_active` → `screensaver::recently_active`, `main.rs:426-432`) | AUDIT-3 |
| reliability-resilience-15 | medium | **confirmed.** 256 KiB × 2 on-device; `MAX_AUDIT_ENTRY_BYTES = 112` (`audit.rs:223`); no shipper | AUDIT-9, AUDIT-10 |
| reliability-resilience-v04 | low | **confirmed.** `/var/log/audit.log` holds 14 KiB + one `.1` (`logging.rs:15-17`, `456-460`) | AUDIT-4, AUDIT-9 |
| agent-control-plane-03 | high | **confirmed** (same as -17). The module header (`agent_audit.rs:6-7`) and the CLI doc comment above `cli.rs:36609` claim that writes happen automatically. They do not | AUDIT-15 |
| agent-control-plane-04 | medium | **confirmed.** `append_journal_entry` does a plain-text append with no tag, sequence or cap (`agent_control.rs:2019-2032`). `record_policy_action` audits with `data_hash 0` (`agent_control.rs:2393-2400`). `record_action` (`agent_control.rs:2892-2920`) never journals at all (attribution of that path is AGENT's) | AUDIT-15 |
| medical-protocols-compliance-13 | medium | **confirmed.** `SIEM_ALERT_RULES.md` has 0 matches for `mllpd`, `dicom_scp`, `ieee11073d`, `2575` and `11112` (SAFE-001..005 at `:144-148`). The compliance runtime is dead (see -16) | AUDIT-14, AUDIT-16 |
| documentation-dx-02 | high | **confirmed.** `docs/api/openapi.yaml` has 11 paths (`:207-416`), of which 6 are registered (`mgmt_api.rs:60-102`). The 5 mutations return `NOT_IMPLEMENTED` (`mgmt_api.rs:184-193`). `openapi.json` also carries the unwired paths | AUDIT-8 |
| APPX:documentation-dx-v02 (@4650) | high | **confirmed.** `docs/api/README.md:261-262` says "The equivalent gRPC RPCs work today". `mgmt_api.rs:190-191` redirects clients to gRPC mutations that `grpc.rs:556-605` does not register. `postman_collection.json:225` says the same. `docs/MGMT_CHANNELS.md:101-119` correctly lists them as "Planned" | AUDIT-8 |
| APPX:medical-protocols-compliance-v01 (@4680) | high | **confirmed.** `user_id: 0` at `dicom_scp.rs:1386`, `mllpd.rs:679` and `ieee11073d.rs:918`. The peer identity is available (`mllpd.rs:441-444` copies `tls.client_identity`) but never recorded | AUDIT-7 |
| APPX:platform-boot-time-power-v02 (@4718) | high | **confirmed.** 14 KiB rotation (`logging.rs:17`, `457-460`). The 64-slot remote queue drops the oldest entry (`logging.rs:544-554`) and has no consumer at all | AUDIT-4, AUDIT-9 |
| APPX:audit-logging-observability-v02 (@4869) | medium | **confirmed.** `power::poll` calls `psci::system_off()` / `system_reset()` (`src/kernel/power.rs:148`, `169`, `243`) with no drain. The CLI `reboot`/`shutdown` only schedules (`cli.rs:45934`, `45940`). `main.rs:659` is the sole `audit::flush_pending` caller | AUDIT-5 |
| APPX:audit-logging-observability-v03 (@4878) | medium | **confirmed** (same defect as -v02: delete+create at `audit.rs:607-608` leaves a window with no sidecar; `init_persist` tolerates a missing seed silently, `audit.rs:575-583`) | AUDIT-1, AUDIT-2, AUDIT-6 |
| APPX:audit-logging-observability-v04 (@5194) | low | **confirmed** (same as -v06: `snapshot_drop_counters` has no reader) | AUDIT-4, AUDIT-13 |

**Additional defects found while verifying** (folded into the tasks above; none is fixed in the tree):

- **N1.** Exact-path route matching breaks every query string (`https.rs:855`). → AUDIT-8.
- **N2.** A 4 KiB TLS tx buffer with silent truncation; a single oversized record would also break the RFC 8446 §5.1 2^14 limit (`tls.rs:678`, `1884-1893`; `https.rs:1025-1035` sends a whole response in one record). This also affects FHIR responses (MED). → AUDIT-8.
- **N3.** The 14 KiB stack probe in `logging::rotate_if_needed` (`logging.rs:449`). → AUDIT-4.
- **N4 and N5.** Proto drift in the action codes and in DeviceStatus / UtilizationSnapshot. → AUDIT-12 and AUDIT-13.
- **N6.** `logging::drain_recent` is destructive and shared with `agent_control.rs:3042`. → AUDIT-12.
- **N7.** PCR extends run before `fs::init`. → AUDIT-1.
- **N8.** `MAX_FILES=4096` shared and 32-byte names (`fs.rs:339`, `345`) rule out one file per agent session at scale. → AUDIT-15.
- **N9.** HTTPS audits every request, including `/health` (`https.rs:998-1021`), so a polling collector amplifies audit volume. → AUDIT-10.

---

## Design

### D1. Fix the boot-boundary break by relinking, not only by reordering
The review's next step is to call `init_persist()` right after `fs::init()`. That is necessary but not sufficient: on RK3588 the measured-boot PCR extends (`main.rs:2419-2427` → `attestation::extend` → `audit_log`) run *before* `fs::init()` (`main.rs:2504`). Moving the PCR extends after the mount was rejected: they must consume the handoff block before anything else touches that memory, and future pre-FS emitters would silently reintroduce the bug.

**Chosen design:** before `PERSIST_ENABLED`, nothing has been written, so `init_persist()` relinks the pre-persist RAM segment under the chain lock:

1. entry 0's `prev` becomes the loaded seed;
2. each later link is recomputed;
3. the pending records are re-serialised.

AUDIT-1 does this on the v1 format, and it is pure (`audit_chain::relink`). In v2 (D2), sequence 0 of every boot is a reserved `BootMarker` that `init_persist` finalises: it carries the boot counter, the previous boot's last hash and seq, the reset reason (C-FAULT) and the time quality. `init_persist()` also moves to right after the storage-backend block (`main.rs:2507-2527`), before `logging::init()` (`main.rs:2546`), so the relink window stays small.

### D2. Record format v2: the chained body is canonical; the tag is added at flush time
**Current state:** `AuditEntry` (`audit.rs:161-174`) is built as a literal at 66 sites in 23 files, and `audit_log()` has 136 call sites. **Decision:** keep that caller-facing API byte-for-byte. `AuditLog::log()` builds a fixed-layout v2 body from the entry plus kernel-supplied context, so no call site changes. The v2 body fields are listed below. Exact byte offsets are frozen in the bite-sized expansion and documented in a new `docs/architecture/audit-trail.md`.

| Field | Contents |
|---|---|
| `version` | 2 |
| `kind` | `Entry` / `BootMarker` / `Checkpoint` / `Gap` / `SegmentSeal` |
| `seq` | u64 global, monotonic across boots |
| `boot_seq` | u32 |
| `mono_ms` | C-TIME |
| `wall_unix` + `time_quality` | C-TIME; 0 / `Unset` until time is trusted |
| `action`, `result` | as today |
| `actor_kind` + `user_id` + `actor_ref` | `actor_ref` is an 8-byte cert or key fingerprint prefix, operator id or agent session (D6) |
| `data_hash` | as today |
| `value` | u32; counts or codes |
| `instance` | 8 bytes of SHA-256 of a resource-instance id, never the id itself |
| `corr_id` | u64 correlation id |
| `prev` | 32 bytes |
| resource | `res_len` + ≤ 64 resource bytes |
| kind extension | ≤ 96 B; e.g. the Ed25519 signature for `Checkpoint` |

Framing on disk is `[len u16][body][tag 16]`, at most about 280 B:

- **chain hash** = SHA-256(body);
- **tag** = HMAC-SHA256(k_rec, body) truncated to 16 bytes.

The tag is computed **by the flusher**, not in `log()`. That way no key derivation happens before the root key is final (`key_hierarchy::ensure_root_key` is lazy, `key_hierarchy.rs:147-149`), and the D1 relink never needs a key.

**Rejected:**

- *Changing the `AuditEntry` struct.* It churns 200+ call sites for no evidentiary gain.
- *A tag inside the chained body.* It would couple chain verification to a device secret, and off-device verifiers could not check linkage.
- *Keeping the unkeyed chain only.* Anyone with fs write can regenerate the chain coherently (finding -07).

### D3. The RAM ring is the persistence queue (persist cursor), and flushes coalesce
The 32-slot copy queue (`audit.rs:501-565`) is removed. The ring (`MAX_AUDIT_ENTRIES = 4096`, `audit.rs:31`) stores the encoded v2 bodies, and `PERSISTED_SEQ` is the cursor. A record is lost only if the ring wraps past the cursor, meaning more than 4096 records are unflushed. The flusher detects this exactly and writes a `Gap{first_lost, last_lost, resume_prev}` record. The chain therefore stays verifiable and the loss is authenticated and visible, never silent.

Each flush writes **one** `fs::append_file_path` of up to 16 KiB of records and **one** `fs::upsert_file_path` of the head record. The cost of an EFS2 commit is per operation (`main.rs:4029-4031` history), so batching is the lever that makes eager flushing affordable on the microSD.

Flush policy is the pure `audit_chain::flush_decision`: flush when pending > 0 and any of these holds:

- pending ≥ 64;
- oldest record age ≥ 250 ms;
- console idle ≥ 2 s;
- the origin is `Shutdown`.

Each call has a millisecond time budget.

**Rejected:**

- *A deeper copy queue.* Two copies of every record, and drops are still silent.
- *Synchronous writes in `log()`.* This puts an fs commit on the TLS/SSH/listener paths and lets fs errors recurse into audit, which is the reason for `audit.rs:517-519`.

### D4. Where the flush runs
Today's flush sits inside `task_service_io` (`main.rs:653-660`), after the `interpreter_busy`/GUI early return (`main.rs:545-550`). It moves to:

1. a new **ungated** `task_audit_persist` (10 Hz, CPU0), registered next to `task_supervisor` (`main.rs:3614`);
2. `audit::service(ServiceOrigin::Pump(origin))`, called by SVC's `service_pump`, so persistence continues during foreground Python, GUI and LLM decode. The scheduler does not run at all during a foreground Python exec: `dispatch_due` is called only from the main loop (`main.rs:4103`) and guards against re-entry (`scheduler.rs:128-140`). The pump is therefore the only path in that state.

A flush entered from a VM-hook pump can hit EFS2's re-entrancy guard (EFS2-20). `FsError::Busy` means *defer*, never *drop*.

### D5. The head record replaces the seed sidecar
`/var/log/audit/head` is a single-commit `upsert_file_path` containing:

- `NXAH`, version;
- `boot_seq`, `next_seq`, `last_hash`;
- `active_segment`, `segment_valid_len`;
- `acked_seq`, `acked_hash`;
- a 16-byte HMAC tag.

It is written only after a successful append in the same pass, so it always refers to bytes already in the file. This removes the delete window and the zeroing (findings -v02 and APPX v03).

At boot, `init_persist` checks the head against the active segment (D7). A missing head with a non-empty segment is a detected discontinuity: a `BootMarker` with status `head-missing`, a UART alarm and a `Degraded` persist state. It is never silently a fresh genesis.

The v1 files migrate once. `/var/log/audit.chain` is renamed to `/var/log/audit/legacy-v1.chain`, and the first v2 `BootMarker.prev` is the v1 seed. Continuity therefore spans the format change.

### D6. Attribution through an actor scope, not through call-site edits
`audit::enter_actor(Actor) -> ActorScope` (Drop restores) is set at dispatch points:

- the HTTPS route dispatch (`https.rs:855-950`), using the mTLS fingerprint;
- `mllpd`, `dicom_scp` and `ieee11073d` per-connection handling;
- sshd sessions (key fingerprint);
- the console (CONSOLE supplies the operator id);
- agent sessions (AGENT supplies the session id).

`log()` fills `actor_kind`/`actor_ref`, and fills `user_id` when the caller passed 0. An explicit non-zero `user_id` wins. This follows the existing `https.rs:998-1008` CRC32-of-identity convention.

Actor context is honoured on core 0 only. Secondaries log as `System`, the only safe choice under the SP1 rule that secondaries run only the `llm_workers` mailbox.

Resource instances (a SOP Instance UID, an MSH-10 control id, a firewall rule id, an OTA version) enter only as an 8-byte truncated SHA-256 in `instance`. This keeps PHI out of the chain, the same rule as `data_hash`.

### D7. Self-check and signed checkpoints: what each protects

- **Boot self-check (`audit_store::self_check`).** It parses and verifies the active segment, which is at most 1 MiB (about 17 ms of SD read at the measured 69.7 MB/s), including tags. It compares the result with the head and classifies it as one of: `ok | torn-tail | head-ahead | head-missing | segment-missing | tag-mismatch | key-epoch-changed`.
- **HMAC tags (per record).** They stop an attacker who has fs write but not the kernel key (console `rm` or edit, unsandboxed Python, offline card edits of the EFS2 image) from forging or altering records undetectably.
- **Ed25519 checkpoints.** A `Checkpoint` record is written every 256 records, at segment seal and at shutdown, signed with a device-derived key (label `audit-checkpoint-ed25519-v1`) whose public key is served at `/api/v1/audit/pubkey`. Checkpoints let an off-device verifier with **no secret** prove chain integrity up to the checkpoint.
- **The ack cursor (D8).** It is the real anchor against *deletion and rollback*. Nothing on the device can prove that a trail it no longer has once existed.
- **Rejected: reusing the attestation key** (`key_hierarchy::derive_key_32(b"attestation-key-v1")`, used by `mgmt_api.rs:285`) for checkpoints. It creates a cross-protocol signing risk; a separate derived key costs nothing.

### D8. Export model: authenticated pull with an acknowledgement, not device push
The collector runs off-device (`tools/compliance/audit_collector.py`). It pulls raw v2 records over the existing mTLS HTTPS server with a cursor (`GET /api/v1/audit/records?from_seq=&max_bytes=`), verifies chain and checkpoints, archives the raw bytes, emits JSONL for `log_shipper.py`, and only then acknowledges (`POST /api/v1/audit/ack {seq, hash}`). The device checks that `hash` equals its own record hash at `seq` before persisting `acked_seq` into the head. Retention never deletes an unacked sealed segment in HIPAA mode (D9).

**Why pull first:**

- it reuses the inbound mTLS and scope model that exists (`session::identity_has_required_scope`, `session.rs:215-231`);
- it needs no outbound egress exception (EGRESS moves to default-deny);
- it needs no outbound RFC 5280 path validation (EGRESS, post-TIME);
- the device holds no collector credential.

Device push (RFC 5425 syslog-over-TLS or Loki push) is deferred and left to the owner (O1).

Raw bytes are the evidentiary form; JSONL is derived. The legacy JSON `GET /api/v1/audit?count=` (RAM ring view) stays for MDM compatibility.

### D9. Retention in MiB with ack-gated deletion

- **Segments:** `/var/log/audit/cNNNNNN.seg` (names fit the 32-byte `MAX_NAME_LEN`, `fs.rs:345`), sealed at 1 MiB with a `SegmentSeal` + `Checkpoint` and EFS2 `seal_path`.
- **Default budget:** 256 MiB on DWMMC-SD (the FS region is card size − 4 GiB), 32 MiB on virtio, capped at 10 % of `fs::capacity_summary()` volume bytes. At about 180 B per record, 256 MiB holds roughly 1.4 M records.
- **Override:** only through a **signed** `/etc/nexusai/audit.conf` (C-SIGNEDCONF), so an unsigned file cannot shrink retention.
- **Planner:** the pure `audit_store::retention_plan` deletes sealed segments oldest-first, only when they are acked and over budget. Each deletion writes an `AuditTrail` `DataDelete` "audit_segment_retired" entry with the segment's last hash.
- **Alarms:** unacked data reaching 80 / 95 / 100 % raises alarms (UART, `persist_state`, `/api/v1/ready`, a `supervisor::report_fault` at 95 %).
- **At 100 % in HIPAA mode:** the policy is owner decision O2.

The text log (`logging.rs`) uses the same store with its own directory and a 32 MiB budget.

### D10. The management surface is one table plus a spec check

- **`src/kernel/scopes.rs` (pure):** holds every `SCOPE_*`, moved from `session.rs:50-61` and `fhir.rs:67-71`. Both files re-export, so no caller changes. It adds `SCOPE_AUDIT_ACK = 1 << 9`.
- **`src/kernel/mgmt_routes.rs` (pure):** holds `MGMT_ROUTES: &[(method, path, scope)]` and `GRAPHQL_OPS: &[(op, scope)]`.
- **Host test:** asserts set equality between `MGMT_ROUTES` and the `paths:` keys of `include_str!("../../docs/api/openapi.yaml")`.
- **Planned mutations** (net-policy, sandbox, OTA stage/mark-pending/confirm, attest/quote REST) move to a non-served `docs/api/openapi-planned.yaml`. Their future owners (OTA, EGRESS, AGENT) add a row and a path together.
- **Request identity:** `HttpRequest` gains `peer_scopes: u64` and `peer_fp: Option<[u8; 32]>`, filled at dispatch, so `handle_graphql` checks the per-operation scope.
- **Response streaming:** `https.rs` gets a per-connection pending-plaintext buffer that `https::poll` (`https.rs:559-570`) tops up into `tls.tx_buf` as records of at most 3.5 KiB. This is required for any export and fixes N2 for FHIR too.

### D11. One audit store, and a separate connection diagnostic ring
The gRPC ring is renamed to `conn_events` (`grpc.rs:128`, `498`, `1379`). Security-relevant connection events (TLS handshake failure, cert-verify failure, RPC denied, rate limit) also go to the chain through `audit::record` with the peer actor.

`AuditLog/GetEntries` serves the kernel audit ring, encoded per the proto. `Logs/StreamEntries` serves the kernel text log through a **non-destructive** cursor (`logging::recent_since(cursor)`), because `drain_recent` is consumed by `agent_control.rs:3042`.

The dead `logging::drain_remote`, `RemoteEnvelope` and `enqueue_remote` (`logging.rs:53-72`, `398-413`, `544-554`) are deleted. Durable export is D8.

### D12. The panic line is recorded at the next boot, not in the panic handler
Writing to EFS2 from `#[panic_handler]` (`main.rs:4187-4226`) was rejected, for three reasons:

- the fs, the allocator or the chain lock may be exactly what panicked;
- FAULT's scope requires a non-allocating panic path;
- the current `log_security` call there allocates (`logging.rs:351`, `381`).

FAULT persists `ResetReason` (and, as requested, a fault-site CRC). The next boot's `BootMarker` records `last_reset_reason()`, plus a `SystemLifecycle`/`Failure` entry with `instance = fault-site CRC`. The `log_security` line in the panic handler is removed as part of FAULT's no-alloc rework.

---

## Contracts

**Produced — C-AUDITAPI** (new; owner AUDIT; module `src/kernel/audit.rs`, pure parts in `src/kernel/audit_chain.rs` and `src/kernel/audit_store.rs`):
```rust
// unchanged: pub fn audit_log(user_id, action, resource, result, data_hash); AuditEntry literal shape
pub enum ServiceOrigin { AuditTask, Pump(PumpOrigin /* C-SVC */), Shutdown }
pub struct FlushOutcome { pub records: u32, pub bytes: u32, pub elapsed_ms: u32, pub deferred: bool }
pub fn service(origin: ServiceOrigin, now_ms: u64) -> FlushOutcome;
pub enum ShutdownReason { Operator, Poweroff, OtaRollback, SupervisorEscalation, SeedGate }
pub struct DrainReport { pub flushed: u32, pub left: u32, pub checkpoint_written: bool }
pub fn drain_for_shutdown(reason: ShutdownReason, deadline_ms: u64) -> DrainReport;
pub enum PersistState { Disabled, Healthy, Degraded(DegradeReason), Volatile }
pub fn persist_state() -> PersistState;
pub fn persist_ready() -> bool;                // OTA probation criterion AuditPersistReady
pub struct AuditCounters { pub next_seq: u64, pub persisted_seq: u64, pub pending: u32,
    pub gap_records: u32, pub lost_records: u64, pub flush_errors: u32, pub last_flush_ms: u32,
    pub acked_seq: u64, pub unacked_bytes: u64, pub budget_bytes: u64 }
pub fn counters() -> AuditCounters;
pub struct AuditEvent<'a> { pub action: AuditAction, pub result: AuditResult, pub resource: &'a str,
    pub data_hash: u32, pub value: u32, pub instance: Option<&'a [u8]>, pub user_id: u32 }
pub fn record(ev: AuditEvent<'_>);
pub enum Actor { System, Console { operator: u32 }, Ssh { key_fp: [u8; 32] },
    MtlsPeer { fp: [u8; 32] }, Agent { session: u64 }, Collector { fp: [u8; 32] } }
pub fn enter_actor(a: Actor) -> ActorScope;    // Drop restores the previous actor
pub fn current_corr_id() -> u64;               // logging.rs stamps the same id
pub fn head_hash() -> [u8; 32];                // agent manifest anchor
// AuditAction gains: AuditTrail = 29, SystemLifecycle = 30, StorageLifecycle = 31 (the EFS2-2 variant)
```
Consumers:

- **SVC:** `service` from `service_pump`.
- **FAULT:** `drain_for_shutdown` from `safe_reset` for non-panic reasons.
- **OTA:** `persist_ready`, and `record` for the verdict records.
- **EFS2:** `record(StorageLifecycle)` after `init_persist`.
- **CONSOLE / AGENT:** `enter_actor`.
- **MED:** `enter_actor` at listener dispatch.
- **AGENT:** `head_hash`.

**Produced — C-SCOPES** (new; owner AUDIT):

- `src/kernel/scopes.rs` holds all scope bits, including `SCOPE_AUDIT_ACK = 1 << 9`.
- `src/kernel/mgmt_routes.rs::{MGMT_ROUTES, GRAPHQL_OPS}` is the single source that the served OpenAPI is tested against.
- Whoever adds a management route (OTA mutations, EGRESS/AGENT manifest install) adds the table row and the `openapi.yaml` path in the same commit.

**Consumed:**

- **C-TIME (TIME):** `wallclock::monotonic_ms`, `now_unix_secs`, `quality` for `mono_ms` / `wall_unix` / `time_quality`, for flush ages and for log-line stamping. `audit::current_tick()` (`audit.rs:42`) is TIME's to re-point. AUDIT only stops using it as a timestamp.
- **C-SVC (SVC).** *Adaptation requested:* the pump calls `audit::service(ServiceOrigin::Pump(origin), now)` last, with the remaining budget. From `PythonVmHook` the flush may meet EFS2's fs re-entrancy guard, and AUDIT treats `FsError::Busy` as defer.
- **C-FAULT (FAULT):** `last_reset_reason()`, `supervisor::report_fault`. *Adaptations requested:*
  1. `safe_reset(r)` calls `audit::drain_for_shutdown` for `Operator | OtaRollback | SupervisorEscalation | SeedGate` before resetting, and never for `Panic | FatalTrap | Watchdog`.
  2. FAULT persists a u32 fault-site CRC (panic `file:line` or the trap ELR) next to the reason, for D12.
- **C-KEYROLES (KEYS).** *Adaptation:* the audit keys are **device-derived secrets, not trusted-key-registry slots**. AUDIT derives them with `key_hierarchy::derive_key_32` and versioned labels (`audit-record-mac-v1`, `audit-checkpoint-ed25519-v1`, `log-line-mac-v1`, `agent-journal-mac-v1`), and asks KEYS to list them in its key inventory. If `KeyRole` grows derived-key roles, AUDIT switches to `KeyRole::AuditRecordMac` / `AuditCheckpointSign`.
- **C-SIGNEDCONF (KEYS):** `signed_conf::load_verified("/etc/nexusai/audit.conf", <the role KEYS designates for device policy configs>)` for the budget and the O2 policy. A missing or unsigned file means compile-time defaults.
- **C-FSHEALTH (EFS2-produced):** `health()`, the `FsError` classes (`Io`, `ReadOnly`, `QuotaExceeded`, `Busy`, `NoLogSpace`), `path_class()`, `seal_path()`, `phi_store_ready()` (for `/ready` only), and the `/var/log` reserve ≥ the audit + text budgets. AUDIT adds `FsError::Protected`, numbered after EFS2's 17-22.
- **C-ENTROPY (ENT):** `rng::health_ok()`, read only by `/api/v1/ready`.
- **C-AUDITSHIM (CI):** its stub `kernel::audit` re-exports the real `audit_chain` types (`AuditAction`, `AuditResult`, `AuditEntry`), so shimmed modules and AUDIT's real modules agree on variants.
- **C-UCFCHECK (TRUTH):** used by AUDIT-16.
- **OTA-internal:** `ota_probation::report(Criterion::AuditPersistReady)` from `init_persist` once the self-check is `ok | torn-tail`.

---

## Tasks

**Conventions:**

- Each task lands as 2-5 small conventional commits (for example `refactor(audit): split pure chain module out of audit.rs`, `fix(audit): relink pre-persist entries to the cross-boot seed`), each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Host tests run with `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`.
- Kernel changes are checked with `cargo check --target aarch64-unknown-none --no-default-features` and `--features board-orangepi-5b`.
- `cli.rs` and `main.rs` carry large uncommitted work by others, so each task keeps its edits there to one call-site block. New CLI lives in `src/kernel/audit_cli.rs`, reached through one dispatch arm next to `name == b"ota"` (`cli.rs:45395`).

### AUDIT-1 — Cross-boot link and seed-sidecar hotfix (v1 format; can land before Tier 1)

- **Files:**
  - new `src/kernel/audit_chain.rs`;
  - `src/kernel/audit.rs`;
  - `src/kernel/mod.rs`;
  - `src/main.rs` (move of `init_persist`);
  - `tests/kernel_unit_tests.rs`.
- **Approach:**
  - Move `AuditAction`, `AuditResult`, `AuditEntry`, `serialize_for_chain`, `MAX_*` and the hash into `audit_chain.rs`. The hash uses `sha2` directly, not `crate::kernel::crypto::sha256`, so the module has no `crate::` imports. `audit.rs` re-exports all of it, so the 202 call sites are untouched.
  - Add pure `relink(entries: &mut [AuditEntry], genesis: [u8; 32])` and `decide_sidecar(appended_this_pass: Option<[u8; 32]>) -> SidecarAction`.
  - In `init_persist()` (`audit.rs:570-588`):
    - set `LAST_PERSISTED_HASH` from the seed;
    - under `AUDIT_LOG.with_lock`, relink ring entries `0..head` and rebuild the `PENDING` records. They were never flushed, because `PERSIST_ENABLED` is still false.
    - If the seed is absent while `audit.chain` has size > 0, log `ConfigChange "audit_seed_missing"`.
  - In `flush_pending()` (`audit.rs:627-676`), drop the top-of-pass `write_seed_sidecar()`. After the append loop, if at least one record was appended, write the new last hash with `fs::upsert_file_path`: one commit, no delete window, and it references a record already in the file.
  - In `main.rs`, move `kernel::audit::init_persist()` from `main.rs:2602` to just after the storage-backend/capacity block (after `main.rs:2527-2536`), before `logging::init()` (`main.rs:2546`), and extend its UART line to `nexusai: audit chain persistence online seed=<loaded|absent> relinked=<n>`.
  - Replace the replica `mod audit_hash_chain_tests` (`tests/kernel_unit_tests.rs:6822`) with a `#[path]` mount of `audit_chain.rs` at `kernel::audit_chain`.
- **Tests:**
  - host: `audit_chain_relink_links_first_entry_to_seed`, `audit_chain_relink_then_chain_verifies`, `audit_chain_sidecar_skipped_when_nothing_appended`, `audit_chain_sidecar_written_after_append`, `audit_chain_serialize_layout_unchanged` (v1 byte layout pinned, so existing files stay verifiable);
  - QEMU: add `grep -Eq "audit chain persistence online seed=" serial.log` to `make test-cli` (`Makefile:3713`);
  - board: piggyback check P1 (see Board verification).
- **Size:** M. **Depends on:** — (independent of Tier 1).

### AUDIT-2 — Record format v2, keyed tags, head record, v1 migration

- **Files:**
  - `src/kernel/audit_chain.rs` (v2 `ChainRecord`, `RecordKind`, encode/parse with torn-tail tolerance, `tag()`, `HeadRecord`);
  - `src/kernel/audit.rs` (the ring stores v2 bodies; `log()` fills seq, boot_seq, C-TIME fields and actor defaults; BootMarker reservation at seq 0 of each boot);
  - `src/kernel/audit.rs::audit_keys()` (`key_hierarchy::derive_key_32(b"audit-record-mac-v1")`);
  - new `docs/architecture/audit-trail.md`.
- **Approach:**
  - Implement D2 and D5.
  - The first `log()` of a boot reserves seq 0 as a provisional `BootMarker`. `init_persist` completes it (boot_seq from the head + 1, `prev` = head.last_hash or the v1 seed, `last_reset_reason()`, time quality, key mode from `fs::key_persistence_mode_label()`), then relinks later records per D1.
  - Tags are computed by the flusher.
  - Migration: if `/var/log/audit.chain` exists, rename it to `/var/log/audit/legacy-v1.chain` and use `/var/log/audit.seed` as the genesis `prev`, then delete the old seed.
  - `export_recent`/`get` keep returning an `AuditEntry` view for `mgmt_api.rs:245-276` and Python `_audit`. The view's `resource` becomes a `&'static str` looked up from a static intern of known resource literals; unknown bytes map to `"?"`.
- **Tests:** host `audit_v2_roundtrip_all_kinds`, `audit_v2_tag_detects_bitflip`, `audit_v2_parse_tolerates_torn_tail`, `audit_v2_boot_marker_links_v1_seed`, `audit_head_record_tag_roundtrip`, `audit_v2_fixture_is_stable`. The last one writes `tests/fixtures/audit/sample_v2.bin` with a fixed test key and asserts byte equality, so Rust and the Python collector (AUDIT-10) agree.
- **Size:** L. **Depends on:** AUDIT-1, TIME, KEYS (inventory), CI (C-AUDITSHIM re-exports).

### AUDIT-3 — Persist cursor, coalesced eager flush, ungated service

- **Files:**
  - `src/kernel/audit.rs` (remove `PENDING*`; `PERSISTED_SEQ`; `service()`; `Gap` records; FsError classification);
  - `src/kernel/audit_chain.rs` (`flush_decision`);
  - `src/main.rs` (delete `kernel::audit::flush_pending` from `main.rs:657-659`; register `task_audit_persist` at `freq/10` on CPU0 next to `main.rs:3614`);
  - new `src/kernel/audit_cli.rs` (`audit status`);
  - `src/kernel/cli.rs` (one dispatch arm).
- **Approach:**
  - Implement D3 and D4. `service()` copies up to 16 KiB of encoded records out of the ring under the chain lock, releases the lock, tags them, does one append inside `fs::with_protected_writer` (AUDIT-11 adds the guard; until then it is a plain append) and upserts the head.
  - `FsError::Busy` defers.
  - `ReadOnly | QuotaExceeded | NoLogSpace | Io` set `PersistState::Degraded` and call `supervisor::report_fault` once per state change. The records stay in the ring, so nothing is dropped until the ring wraps.
  - A console `audit status` prints `persist=<state> next_seq= persisted_seq= pending= gaps= lost= flush_errors= last_flush_ms= last_flush_records=`.
- **Tests:**
  - host `audit_flush_decision_table`, `audit_gap_record_when_cursor_overtaken`, `audit_fs_error_classification`;
  - real-EFS2 host test `audit_store_append_and_head_survive_remount`, via the `LogFs` impl over `kernel_fs_real` (see AUDIT-6);
  - QEMU `make test-audit-trail` phase 1 (defined in AUDIT-6): `audit selftest burst 3000` while the fifo streams keystrokes, then `audit status` must show `lost=0 gaps=0`.
- **Size:** M. **Depends on:** AUDIT-2, SVC, EFS2 (error classes; soft: map `Corrupted`/`UnsupportedBackend` until EFS2 lands), FAULT (soft).

### AUDIT-4 — `logging.rs`: keyed line MAC, levels, correlation ids, central time, drop counters, no dead queue

- **Files:**
  - `src/kernel/logging.rs`;
  - new pure `src/kernel/log_line.rs` (line formatting, `LogLevel`, default level mapping, redaction `contains_sensitive` moved from `logging.rs:600-626`, HMAC line MAC);
  - `src/main.rs:163-168`;
  - `tests/kernel_unit_tests.rs`.
- **Approach:**
  - Replace `fnv1a64`/`LOG_MAC_KEY` (`logging.rs:24`, `355`, `666-673`) with HMAC-SHA256 truncated to 16 bytes, keyed by `derive_key_32(b"log-line-mac-v1")`, chained over the previous line MAC.
  - Add `LogLevel {Debug, Info, Notice, Warn, Error, Critical}` with a default from category and outcome, plus a `log_with_level` API.
  - Stamp `mono_ms` and `wall_unix` centrally from C-TIME, and ignore the caller `tick`: the parameter stays for the 358 call sites, documented as unused.
  - Stamp `corr=` from `audit::current_corr_id()`.
  - Delete `RemoteEnvelope`, `drain_remote` and `enqueue_remote` (D11).
  - Coalesce up to 32 queued lines into one append.
  - Replace the stack probe (`logging.rs:449`) with `fs::stat_path`.
  - Keep the text log on its own segment store and budget (AUDIT-9). Rename it to `/var/log/security.log` (O4); on first boot, a legacy `/var/log/audit.log` is renamed `security-legacy.log`.
  - The flush moves into `task_audit_persist` and `audit::service` (ungated).
  - Expose `logging::counters()` (dropped_local, reentrant_drops).
- **Tests:** host `log_line_mac_is_hmac_keyed_and_chained`, `log_line_default_levels`, `log_line_redaction_unchanged`, `log_line_corr_id_rendered`; QEMU `make test-audit-trail` greps `level=` and `corr=` in `cat /var/log/security.log`.
- **Size:** M. **Depends on:** AUDIT-3, TIME.

### AUDIT-5 — Orderly shutdown drain and reset-reason records

- **Files:** `src/kernel/audit.rs` (`drain_for_shutdown`, BootMarker reset fields), `src/kernel/power.rs:148-243`, FAULT's `safe_reset` (call hook), `src/main.rs:4215-4222` (removal coordinated with FAULT).
- **Approach:**
  - `drain_for_shutdown(reason, deadline)` does the following, in order:
    1. logs `SystemLifecycle "shutdown"|"reboot"` with the reason in `value`;
    2. writes a `Checkpoint` (AUDIT-6);
    3. drains the ring and the text queue until the deadline (default 2000 ms), ignoring the flush policy;
    4. upserts the head;
    5. returns a `DrainReport`.
  - `power::poll()` calls it before `psci::system_off()` (`power.rs:169`), and before `blk_dwmmc::prepare_for_reboot()` and `system_reset()`, unless FAULT has already routed `reboot` through `safe_reset`.
  - At the next boot, the BootMarker records `last_reset_reason()` and FAULT's fault-site CRC. For `Panic | FatalTrap`, an extra `SystemLifecycle/Failure` entry gives the post-mortem that the panic handler cannot write (D12).
  - `key_hierarchy::seal_root_key_for_shutdown()` (`key_hierarchy.rs:117`) is listed for ROT/KEYS to call after the drain. It is not AUDIT's to wire.
- **Tests:**
  - host `audit_drain_plan_respects_deadline` (pure part);
  - QEMU `make test-audit-trail` phases 1→2: boot 1 runs `audit selftest burst 300` and then `shutdown` *immediately*, while the console is active (the old gate blocked this). Boot 2's `audit verify` must show that the last boot-1 record is the `SystemLifecycle shutdown` entry and `boot_link=ok`;
  - board B4.
- **Size:** M. **Depends on:** AUDIT-3, FAULT.

### AUDIT-6 — Boot self-check, signed checkpoints, `audit` console command, QEMU harness

- **Files:**
  - new pure `src/kernel/audit_store.rs`: the `LogFs` trait, `self_check`, `verify_segment` and `SegmentReport`, the seq→segment index;
  - `src/kernel/audit_chain.rs`: `Checkpoint` sign/verify with `ed25519_dalek` (already a dependency, `Cargo.toml:282`);
  - `src/kernel/audit.rs`: `KernelLogFs` over `kernel::fs`;
  - `src/kernel/audit_cli.rs`: `audit status | verify [all] | tail [n] | pubkey`, and under the feature `audit selftest burst <n> | budget <MiB>`;
  - `Cargo.toml`: the `audit-selftest = []` feature, commented as never in a board bundle or a release image;
  - `Makefile`: new `test-audit-trail`.
- **Approach:**
  - Implement D7. `init_persist` runs `self_check` and prints `nexusai: audit self-check <outcome> boot_seq=<k> next_seq=<n> segments=<m>`. It sets `persist_state`, and reports `AuditPersistReady` to OTA probation on `ok | torn-tail`.
  - A torn tail is never physically truncated (EFS2 has no truncate). The head records `segment_valid_len`, and the next append rolls to a new segment.
  - `audit verify all` walks every segment plus the legacy v1 file.
  - `make test-audit-trail` follows the `test-ota-delivery` pattern (`Makefile:3803-3856`):
    - build: provisioned-hmac + `display-virtio-gpu` + `audit-selftest`;
    - storage: a 64 MiB virtio-blk scratch image as the EFS2 volume;
    - boot 1: selftest burst while streaming keys, `audit verify`, `shutdown`;
    - boot 2 on the same image: `audit verify` expects `breaks=0 boot_links=1`, then protected-path checks (AUDIT-11), then `audit status` expects `lost=0`.
- **Tests:**
  - host (real EFS2 through `LogFs` over `kernel_fs_real`): `audit_selfcheck_ok_after_remount`, `audit_selfcheck_detects_head_ahead`, `audit_selfcheck_detects_deleted_segment`, `audit_selfcheck_torn_tail_rolls_segment`, `audit_verify_rejects_forged_record_without_key`, `audit_checkpoint_signature_roundtrip`;
  - QEMU `make test-audit-trail`;
  - board B2, B5.
- **Size:** M. **Depends on:** AUDIT-2, AUDIT-3, KEYS, CI (QEMU job). TRUTH's `audit-logging-observability-12` (HANDBOOK names nonexistent verify/export commands) is closed by pointing the HANDBOOK at these commands.

### AUDIT-7 — Attribution: actor scope, peer identity, resource instances, firewall and OTA events

- **Files:**
  - `src/kernel/audit.rs` (`Actor`, `ActorScope`, `record`, `current_corr_id`);
  - `src/kernel/https.rs:855-1021` (enter `MtlsPeer`; per-request corr id; `user_id` from the scope instead of the inline CRC);
  - `src/kernel/mllpd.rs:676-687`, `src/kernel/dicom_scp.rs:1377-1393`, `src/kernel/ieee11073d.rs:915-925` (scope entered at connection dispatch; `instance` = SOP Instance UID or MSH-10 hash);
  - `src/kernel/fhir.rs:49-58` (drop `u32::MAX`);
  - `src/kernel/firewall.rs` (mutators at `513-533` and `759-790` emit `ConfigChange` resource `firewall.rule` with `instance` = rule hash and `value` = rule id; per-packet denies stay in the text log plus a once-per-minute aggregate `NetDeny` with `value` = count);
  - `src/kernel/sshd.rs` (an `Ssh` actor after key auth);
  - `src/kernel/grpc.rs` (security conn events → chain).
  - OTA's verdict/confirm/reject records (OTA plan §"Confirm/Reject", its line 333) use `audit::record` with `resource "ota/…"`. AUDIT provides nothing OTA-specific beyond `record`.
- **Approach:**
  - Implement D6. The listener edits are one line at each existing helper, plus the scope at the connection loop. They are coordinated with MED, which is editing the same files for journal-before-AA.
  - CONSOLE and AGENT enter their own actors. AUDIT only ships the API and a test.
- **Tests:**
  - host `audit_actor_scope_restores_on_drop`, `audit_actor_fills_zero_user_id_only`, `audit_instance_hash_never_contains_input_bytes`;
  - with C-AUDITSHIM: `firewall_rule_change_is_audited` (if CI mounts `firewall.rs`; otherwise QEMU `make test-fw` greps `audit tail 3` for `firewall.rule`);
  - QEMU `make test-medical-e2e` extended: after a C-STORE, `audit tail 5` shows `actor=mtls:<fp8>` with a non-zero `instance`.
- **Size:** L. **Depends on:** AUDIT-2; MED, CONSOLE, AGENT, OTA (coordination); CI.

### AUDIT-8 — Management API: register, per-operation scopes, query routing, response streaming, truthful spec (can start now)

- **Files:**
  - new pure `src/kernel/scopes.rs` and `src/kernel/mgmt_routes.rs` (route table, GraphQL op table, JSON helpers moved from `mgmt_api.rs:337-410`, `route_path()` strips `?query`, and a response chunk planner);
  - `src/kernel/session.rs:50-61` and `src/kernel/fhir.rs:67-71` (re-exports);
  - `src/kernel/mgmt_api.rs` (init from the table; per-op scope in `handle_graphql`; the `NOT_IMPLEMENTED` message at `190-191` says there is no management-API path yet);
  - `src/kernel/https.rs` (`HttpRequest.peer_scopes/peer_fp`; match on `route_path`; a pending-plaintext response queue drained in `poll`, `559-570`);
  - `tests/kernel_unit_tests.rs:1317-1366` (new `HttpRequest` fields);
  - `src/main.rs` after the `https::init()` block (`3862-3900`): `kernel::mgmt_api::init()`, run unconditionally because the route table is static, so a later HTTPS start serves the routes;
  - `docs/api/openapi.yaml`, `openapi.json`, `postman_collection.json` (only registered routes);
  - new `docs/api/openapi-planned.yaml` (not `include_str!`'d);
  - `docs/api/README.md:252-262`;
  - `tools/compliance/mdm_sample_client.py`;
  - new `tools/mgmt_test_env/` or a `--suite mgmt` mode of `tools/medical_test_env/run_e2e.sh` + `provision.py`;
  - `Makefile`: new `test-mgmt-api`.
- **Approach:**
  - Implement D10.
  - Provisioning adds two client certs and `zt_cert_scopes.bin` records: `mdm-reader` = `DEVICE_STATUS|AUDIT_READ|AUDIT_ACK` = `0x206`, and `status-only` = `0x2`, following `provision.py:178-186`.
  - The streaming commit is separate. It is flagged to MED because FHIR responses share the path.
- **Tests:**
  - host `mgmt_routes_match_openapi_paths`, `mgmt_graphql_ops_cover_schema_and_are_scoped` (parses `schema.graphql` operation names), `https_route_match_ignores_query_string`, `https_response_chunks_fit_tls_record_and_tx_buf`, `scopes_reexports_unchanged_values`;
  - QEMU `make test-mgmt-api`:
    - `GET /api/v1/status` → 200 JSON;
    - `GET /api/v1/audit?count=5` → 200 with 5 entries;
    - `GET /api/v1/openapi.yaml` → body sha256 equals the repo file (proves streaming);
    - `status-only`: `POST /graphql {"operationName":"AuditEntries"}` → error `FORBIDDEN_SCOPE`, and `GET /api/v1/audit` → 403.
- **Size:** L. **Depends on:** — (C-SVC only for serving while a GUI is up; CI for running the QEMU job in CI).

### AUDIT-9 — Segment store, MiB budget, audited rotation, ack-gated deletion

- **Files:**
  - `src/kernel/audit_store.rs` (segment naming, seal, `retention_plan`, capacity alarms);
  - `src/kernel/audit.rs` (replace `rotate_chain_if_needed`, `audit.rs:611-622`; `SegmentSeal` + `Checkpoint` + `fs::seal_path`; `AuditTrail` retire entries);
  - `src/kernel/logging.rs` (text log on the store, `/var/log/sec/`, 32 MiB);
  - budget defaults by `fs::storage_backend()` kind, clamped to 10 % of `fs::capacity_summary().3`;
  - signed `/etc/nexusai/audit.conf` override via C-SIGNEDCONF;
  - `src/kernel/audit_cli.rs` (`audit status` prints `segments= budget_mib= unacked_mib= alarm=`).
- **Approach:**
  - Implement D9. The O2 policy is applied at 100 %.
  - Every seal and every retire is itself an audit entry.
  - Deletion runs under `fs::with_protected_writer` (AUDIT-11).
  - The EFS2 reserve must cover both budgets. EFS2-10 guarantees `/var/log` appends succeed when `/rec` is full.
- **Tests:**
  - host `retention_never_deletes_unacked_in_hipaa`, `retention_deletes_oldest_acked_first`, `retention_alarm_thresholds`, `retention_non_hipaa_retires_with_gap_marker`, and a real-EFS2 `audit_store_rotation_and_retire_over_remount`;
  - QEMU `make test-audit-trail` phase 3: `audit selftest budget 2` + burst 40000 → segments seal; without an ack, the alarm fires and nothing is deleted.
- **Size:** L. **Depends on:** AUDIT-6, AUDIT-10 (ack), EFS2, KEYS (C-SIGNEDCONF).

### AUDIT-10 — Evidentiary export: pull cursor, acknowledgement, host collector

- **Files:**
  - `src/kernel/mgmt_routes.rs` + `mgmt_api.rs`:
    - `GET /api/v1/audit/head` (JSON);
    - `GET /api/v1/audit/records?from_seq=&max_bytes=` (raw v2, `application/vnd.nexusai.audit-v2`; headers `X-NexusAI-Next-Seq`, `X-NexusAI-Head-Seq`; ≤ 32 KiB per response), `SCOPE_AUDIT_READ`;
    - `POST /api/v1/audit/ack` (`SCOPE_AUDIT_ACK`);
    - `GET /api/v1/audit/pubkey`;
  - `src/kernel/audit.rs` (`read_records` via `fs::read_file_chunk_path`; `ack()` verifies the hash and persists it in the head; one `AuditTrail DataRead` per pull *session*, with `value` = records served and `instance` = cursor range, rather than one per HTTPS request, N9);
  - `src/kernel/audit_chain.rs` (`to_jsonl` export schema);
  - new `tools/compliance/audit_collector.py`;
  - `tools/compliance/log_shipper.py` (timestamp from `wall_unix`, falling back to receipt time with `time_quality` as a label);
  - `tools/compliance/mdm_sample_client.py` (`head`, `records`, `ack` actions).
- **Approach:**
  - Implement D8. The collector's steps are:
    1. pin the device checkpoint pubkey at enrolment;
    2. pull;
    3. verify linkage from the last acked hash, plus every checkpoint;
    4. write raw bytes to an archive directory and fsync;
    5. emit JSONL on stdout, which pipes to `log_shipper.py`;
    6. ack the last verified seq and hash.
  - A verification failure never acks. It exits non-zero with the break position.
- **Tests:**
  - host `audit_ack_rejects_hash_mismatch`, `audit_ack_is_monotonic`, `audit_jsonl_schema_golden`;
  - python `tests/python/test_audit_collector.py` against `tests/fixtures/audit/sample_v2.bin` (verifies it, rejects a flipped byte, JSONL golden), run by `make test-python`;
  - QEMU `make test-mgmt-api` extended: the collector `--once` pulls and acks, and the device `audit status` shows `acked_seq` = `next_seq - 1`.
- **Size:** L. **Depends on:** AUDIT-8, AUDIT-6, SVC.

### AUDIT-11 — On-device protection of `/var/log/audit` (and the agent journal)

- **Files:**
  - `src/kernel/fs.rs`:
    - the protected-dir inode (`/var/log/audit`, `/var/log/agent`) is resolved at mount and on `create_dir_path`;
    - `op_delete_node`, `op_rename_node`, `op_move_rename_node`, `op_write_file_chunk`, `op_write_file_fresh` and `op_append_file` refuse children of a protected dir unless the fs-internal writer flag is set;
    - `pub fn with_protected_writer<R>(f: impl FnOnce() -> R) -> R`;
    - new `FsError::Protected`, plus a refusal counter and `take_protected_denials()`;
  - `src/kernel/audit.rs` (all segment, head and retire writes go through `with_protected_writer`; `service()` turns `take_protected_denials()` into rate-limited `AuditTrail/Denied` entries, because `fs.rs` itself never calls `audit`, as the EFS2 plan also requires);
  - `src/kernel/cli.rs` `rm` message.
- **Approach:**
  - Enforce at inode-op level, so path-based and inode-based APIs, the CLI, and Python whether sandboxed or not are all covered.
  - Reads stay allowed: records hold no PHI.
  - `format fs CONFIRM` is intentionally not blocked (an operator erase). It is audited by EFS2-2, and off-device it shows as an ack-cursor discontinuity.
  - An in-kernel attacker is out of scope and recorded as such in `docs/architecture/audit-trail.md`.
- **Tests:**
  - host (real EFS2): `fs_protected_dir_refuses_delete_rename_write`, `fs_protected_dir_allows_scoped_writer`, `fs_protected_denials_are_counted`;
  - QEMU `make test-audit-trail` boot 2:
    - `rm /var/log/audit/head` → `protected`;
    - a Python `open('/var/log/audit/head','w')` → `OSError`;
    - `audit tail 2` shows the denial.
- **Size:** M. **Depends on:** EFS2 (`path_class`, error numbering), AUDIT-9.

### AUDIT-12 — gRPC unified with the published protos

- **Files:**
  - new pure `src/kernel/mgmt_wire.rs` (encoders for `nexusai.audit.v1.AuditEntry`, `nexusai.logs.LogEntry`, `nexusai.device.v1.DeviceStatus` and `nexusai.metrics.UtilizationSnapshot`, over `crate::kernel::protobuf`, which the test crate already mounts);
  - `src/kernel/grpc.rs`:
    - `audit_log_handler` (`1530`) serves the kernel ring per `GetEntriesRequest.count`, bounded to the connection's TLS space (`grpc.rs:1750` pattern);
    - `log_stream_handler` (`1646`) uses the new non-destructive `logging::recent_since` with `min_severity`;
    - the ring is renamed `conn_events`;
    - `device_status_handler` (`1485`) conforms to `nexusai_device_v1.proto` and adds fields 7+ (AUDIT-13);
  - `src/kernel/logging.rs` (`recent_since`);
  - `docs/api/proto/nexusai_audit_v1.proto` (complete `Action` enum; comment "code = kernel AuditAction + 1"; additive fields 7+: `seq`, `boot_seq`, `wall_unix`, `time_quality`, `actor`, `prev_hash`, `record_hash`);
  - `docs/api/proto/nexusai_device_v1.proto` (additive fields).
- **Approach:** Implement D11. All proto changes are additive and proto3-safe.
- **Tests:**
  - host `grpc_wire_matches_proto_audit_entry`, `…_log_entry`, `…_device_status`, `…_utilization_snapshot`. Each parses the `.proto` with `include_str!` and asserts that every emitted field number and wire type is declared with a matching type;
  - host `grpc_wire_action_codes_cover_every_kernel_action`;
  - QEMU: an optional `grpcurl` step in `test-mgmt-api` (printed as skipped when `grpcurl` is absent).
- **Size:** M. **Depends on:** AUDIT-2, AUDIT-4, AUDIT-8.

### AUDIT-13 — Observability: real metrics, readiness, surfaced counters

- **Files:**
  - `src/kernel/grpc.rs:1578-1640` (protobuf `UtilizationSnapshot` from `metrics::recent_snapshots` (`metrics.rs:303`) and `allocator::heap_stats()`; `interval_ms` honoured as a bounded batch);
  - `src/kernel/https.rs:1264-1268` (`/health` stays unauthenticated minimal liveness `{"status":"ok"}`);
  - new route `/api/v1/ready` (`SCOPE_DEVICE_STATUS`; 200 or 503 plus reasons), computed by a pure `mgmt_routes::readiness(inputs) -> Readiness` from:
    - `audit::persist_state`/`counters`;
    - `logging::counters`;
    - `fs::health` (C-FSHEALTH);
    - `supervisor::state` per service (C-FAULT);
    - `wallclock::quality` (C-TIME);
    - `rng::health_ok` (C-ENTROPY);
    - `fs::key_persistence_mode_label`;
    - `allocator::heap_pressure_percent`;
  - `src/kernel/mgmt_api.rs:216-233` (adds `audit` and `log` counter objects; TRUTH owns the placeholder fields, finding -14);
  - `src/kernel/cli.rs` `status` (one appended block: `audit: …` and `log: dropped_local=…`);
  - `src/kernel/audit.rs` (a one-shot `AuditTrail` entry when the loss or drop counters first become non-zero).
- **Tests:**
  - host `readiness_evaluator_table`, `grpc_wire_utilization_snapshot_real_values`;
  - QEMU `make test-mgmt-api`: `GET /api/v1/ready` → 200 with `audit.persist=healthy`;
  - QEMU `make test-cli` greps `audit: persisted_seq=`.
- **Size:** M. **Depends on:** AUDIT-3, AUDIT-4, AUDIT-8, FAULT, EFS2, TIME, ENT.

### AUDIT-14 — Continuous-control evidence runtime (EVD-001) wired and exposed

- **Files:**
  - `src/kernel/compliance/runtime.rs` (replace `unsafe fn register_control` + `static mut` (`runtime.rs:39-60`) with a boot-only registration sealed by an atomic flag; add a result-transition callback);
  - new `src/kernel/compliance/checks.rs`:
    - LOG-001: persist healthy and `lost==0`;
    - LOG-003: last self-check `ok|torn-tail`, last checkpoint verified;
    - LOG-005: unacked < 80 % of budget;
    - MON-001: collector ack lag < configurable hours;
  - `src/main.rs` (register after `init_persist`; tick `run_due_checks(monotonic_s)` from `task_audit_persist`);
  - `mgmt_routes.rs`/`mgmt_api.rs` (`GET /api/v1/compliance/evidence`, `SCOPE_AUDIT_READ`, returns `collect_recent` JSON);
  - `docs/compliance/EVIDENCE_FORMAT.md`.
- **Approach:**
  - Pass→Fail and Fail→Pass transitions write `AuditTrail` entries, so evidence is chained.
  - The runtime and collector are already pure, but their inline tests have never run.
- **Tests:**
  - host: mount `compliance/runtime.rs` + `collector.rs`, then `compliance_due_scheduling`, `compliance_pack_json_golden`, `compliance_transition_callback_fires_once`;
  - QEMU `make test-mgmt-api`: `GET /api/v1/compliance/evidence` lists LOG-001/003/005 as `pass`.
- **Size:** M. **Depends on:** AUDIT-8, AUDIT-13.

### AUDIT-15 — Agent session manifests and a tamper-evident action journal

- **Files:**
  - `src/kernel/agent_audit.rs`:
    - manifests are appended as AEAD records to `/var/log/agent/sNNNNNN.seg` through `audit_store`, instead of one file per session (N8); `list_sessions`/`read_manifest_raw` scan the index;
    - slot exhaustion (`agent_audit.rs:144`, `152-190`) writes an `AuditTrail/Denied` entry and an overflow stub manifest instead of a silent `None`;
    - `session_set_anchor` uses `audit::head_hash()`;
    - the false header claim (`agent_audit.rs:6-7`) is corrected and `#![allow(dead_code)]` (`agent_audit.rs:36`) removed;
  - `src/kernel/cli.rs` call sites `handle_console_chat` (`18188`), `console_try_execute_plan_dag` (`21221`) and `run_agent_gui_session` (`23783`): `session_begin` / `record_*` / `session_end` with hashes only (agent-v2 Invariant 8, `docs/architecture/agent-v2-plan-dag.md:150`);
  - `src/kernel/agent_control.rs`:
    - `append_journal_entry` (`2019-2032`) lines carry `seq=`, `prev=` and a `tag=` HMAC (`agent-journal-mac-v1`), on the segment store with a budget;
    - `record_policy_action` (`2380-2410`) passes the journal line's CRC as `data_hash`;
  - `docs/compliance/LOG_RETENTION_POLICY.md` (agent journal and manifest rows).
- **Approach:** AGENT owns *which* actions are journaled and attributed (including `record_action`, `agent_control.rs:2892`) and the actor scope for agent turns. AUDIT owns the storage, integrity and wiring of the manifest lifecycle.
- **Tests:**
  - host (`agent_audit_format.rs` is already mounted, `tests/kernel_unit_tests.rs:153`): `agent_manifest_segment_roundtrip`, `agent_journal_chain_verifies`, `agent_journal_tamper_detected`, `agent_manifest_overflow_is_audited`;
  - QEMU `make test-console-chat` / `test-agent-workflows` extended: after one turn, `agent audit list` shows 1 session and `agent audit show <id>` decrypts.
- **Size:** L. **Depends on:** AUDIT-9, AUDIT-2, AGENT, CI.

### AUDIT-16 — Truthful documentation, UCF controls, risk file and SIEM rules

- **Files:**
  - `HANDBOOK.md:75`, `361-364`, `912-918` and `1480` (audit paths, commands and properties; coordinated with TRUTH, which owns the rest of the HANDBOOK corrections);
  - `README.md:101`;
  - `docs/compliance/LOG_RETENTION_POLICY.md`:
    - §4 describes what exists (per-record HMAC tag + SHA-256 chain + signed checkpoints);
    - a new device-tier section gives the MiB math and ack-before-delete;
  - `docs/compliance/SIEM_ALERT_RULES.md`:
    - §2.1 schema = the AUDIT-10 JSONL (closes TRUTH's -15 schema drift);
    - AUDIT-INTEGRITY rules for Gap records, self-check non-ok, loss counter > 0 and ack lag;
    - listener rules for `mllpd`, `dicom_scp`, `ieee11073d` and `fhir` resources (mTLS reject bursts, C-STORE failures, MLLP AE/AR rate, 11073 decode failures);
  - `docs/compliance/UCF_CONTROLS.yaml` LOG-001 (`:840`), LOG-003 (`:876`), LOG-005 (`:912`), MON-001 (`:949`), EVD-001 (`:1556`): `current_state` reflects exactly what landed, with evidence paths that exist. Then run `python3 tools/compliance/ucf_export.py --emit` and `--check`. The generated `COMPLIANCE_*_CONTROLS.md` are never hand-edited;
  - `docs/compliance/risks.yaml` R-022 (`:491`: controls = ring cursor + Gap records + eager flush; re-score);
  - `SECURITY.md` known-limitations row: an in-kernel attacker can forge until the next off-device ack;
  - `docs/architecture/audit-trail.md`.
- **Tests:** `ucf_export.py --check` passes (C-UCFCHECK); the host spec test from AUDIT-8 passes.
- **Size:** M. **Depends on:** AUDIT-1..15 as they land (each task updates its own control text; this task does the final pass), TRUTH.

**Phasing:**

- **Phase 0:** AUDIT-1 and AUDIT-8, now.
- **Phase A:** AUDIT-2 → 3 → 4, 5, 6.
- **Phase B:** AUDIT-9, 10, 11, 7.
- **Phase C:** AUDIT-12, 13, 14, 15, 16.

---

## Board verification needs

Everything except the items below is covered by host tests (real EFS2 through `LogFs`) or by `make test-audit-trail` and `make test-mgmt-api` in QEMU. The board steps are batched into **one flash** after Phase B, plus a two-command piggyback on the owner's next unrelated flash for AUDIT-1.

**P1 — piggyback (AUDIT-1; any image flashed for another reason).**

- **Steps:**
  1. Boot and read the UART.
  2. Expect `nexusai: audit chain persistence online seed=<loaded|absent> relinked=<n>`, with **`n ≥ 3`** on RK3588: the PCR1-3 extends at `main.rs:2419-2427` are relinked.
  3. Power-cycle once and expect `seed=loaded`.
- **Failure meaning:**
  - `relinked=0` on RK3588 means the measured-boot handoff was absent (legacy first stage). This is not a failure; note it.
  - `seed=absent` after a clean power cycle means the upsert did not persist. Check `fs key persistence` in the boot transcript; ephemeral mode is expected to lose it.

**Main flash (after AUDIT-1..11).**

- **Image recipe:**
  ```
  make image-orangepi-5b-llm LLM_BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace,audit-selftest
  make flash-orangepi-5b-llm LLM_BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace,audit-selftest
  ```
  Pass the same variable to both commands, because `flash` re-invokes the image build as a sub-make (see the note above `LLM_BOARD_FEATURE`, `Makefile:4892`).
- **Host preparation:** `.venv/bin/python3 tools/medical_test_env/provision.py`, extended in AUDIT-8 to emit the `mdm-reader` client. On the board console: `zt add <mdm-reader-fp>` and `zt scope-set <mdm-reader-fp> 0x206`.

| # | Console / host command | Expected | Failure means |
|---|---|---|---|
| B1 | (first boot) | `nexusai: audit self-check fresh boot_seq=1`, and later `relinked=3` | `head-missing` on a fresh card means the migration logic misfired |
| B2 | `audit status`; `audit verify` | `persist=healthy lost=0 gaps=0`; `verify: ok breaks=0 tags=ok checkpoints=<k>` | `tags=bad` on the board only (QEMU passes) points to key-derivation drift under the board's provisioned seed |
| B3 | `audit selftest burst 3000` while typing continuously for 10 s, then again with a GUI window focused (`gui demo` or the agent GUI); then `audit status` | `lost=0 gaps=0`. Record `last_flush_ms`; the budget is ≤ 20 ms per 16 KiB batch at SDR104 | `lost>0` means the pump integration (C-SVC) is not reaching the flush in that mode. `last_flush_ms > 50` means the batch size must drop; the owner decides the latency budget |
| B4 | `reboot` (or `shutdown` + power-cycle if FAULT's reset fix has not landed) | Boot 2: `audit self-check ok boot_link=ok`. `audit tail 3` on boot 2 shows the boot-1 `SystemLifecycle shutdown` record before the new `BootMarker` | A missing shutdown record means the drain hook was not called on that path (power.rs vs safe_reset) |
| B5 | `audit selftest burst 20000`, then pull power about 2 s in; boot | `self-check torn-tail` or `ok`, **never** `head-ahead` or `tag-mismatch`; `audit verify` shows `breaks=0` | `head-ahead` means the head was written before the append was durable: a DWMMC write-ordering or `flush` bug (EFS2-8 / C-BLK) |
| B6 | `rm /var/log/audit/head`; `audit tail 1` | `rm: protected audit path`; an `AuditTrail DENIED` entry | Refusal missing means the fs guard does not cover the `rm` path |
| B7 | host: `.venv/bin/python3 tools/compliance/audit_collector.py --device <5B-ip>:8443 --cert … --once`; then console `audit status` | Collector: `verified <n> records, checkpoints ok, acked seq=<s>`. Device: `acked_seq=<s>` | A TLS failure is KEYS/NET territory; a verification failure is an AUDIT format bug. Capture the record bytes the collector prints |
| B8 | host: `curl --cert … https://<ip>:8443/api/v1/ready`; `GET /api/v1/openapi.yaml`, then `sha256sum` | `200` with `audit.persist=healthy`; the sha256 equals the repo file | A truncated spec means response streaming failed over GMAC (TCP window), not only in slirp |
| B9 | `audit selftest budget 4`, then `audit selftest burst 40000`, with no collector running | Segments seal. At 80 % and 95 % the `audit capacity alarm` lines appear, and **no** segment is deleted. After a B7 ack: `audit segment retired` entries | Deletion before the ack is a retention-planner bug; stop the rollout |

**Evidence to archive:** save the full UART transcript and the collector output under `docs/evidence/board/<date>-audit/` (SOAK's archive convention, if that has landed).

---

## Open decisions for the owner

- **O1. Export model.** Choose between pull + ack (D8) and device push (RFC 5425 syslog-over-TLS, or Loki HTTPS push).
  - *Recommendation:* pull + ack now. Add push later as an EGRESS-governed option, once RFC 5280 validation and default-deny egress exist.
- **O2. What happens when unacked audit data fills the budget in HIPAA mode.** Options:
  - (a) Medical listeners refuse new PHI (MLLP `AE`/`AR`, DICOM C-STORE failure status, 11073 association reject), while the console, SSH and the collector path stay up.
  - (b) Overwrite the oldest unacked data, leaving an authenticated `Gap`/retire record.
  - (c) Halt.
  - *Recommendation:* (a). No PHI is processed without an audit trail; this is the HIPAA/NIST AU-5 fail-secure choice. Alarms at 80 % and 95 % give operators days of warning at the default budget. Non-HIPAA builds use (b).
- **O3. Default on-device budget.**
  - *Recommendation:* 256 MiB of chain + 32 MiB of text on SD (about 1.4 M records; months at clinical rates). 32 MiB + 8 MiB on virtio. Overridable only by a signed `audit.conf`.
- **O4. Rename the text log from `/var/log/audit.log` to `/var/log/security.log`.**
  - *Recommendation:* yes. The name collision is the root of the HANDBOOK/README confusion (finding -18). No code or test outside `logging.rs` references the path (`grep` over the Makefile, `tests/`, `tools/` and `micropython_port/` found none).
- **O5. Delete the dead remote queue** (`RemoteEnvelope`/`drain_remote`).
  - *Recommendation:* delete it. The durable segment store plus pull replaces it.
- **O6. v1 migration.** Choose between keeping the v1 file as a sealed legacy segment linked by the first v2 BootMarker, and starting fresh.
  - *Recommendation:* seal and link it. Dev boards keep their history, and the chain stays continuous.
- **O7. Checkpoint signing key.** Choose between a dedicated device-derived Ed25519 key and reusing the attestation key.
  - *Recommendation:* the dedicated key (D7).
- **O8. Tag length.**
  - *Recommendation:* HMAC-SHA256 truncated to 128 bits. That is enough for forgery resistance and saves 16 B per record.
- **O9. Agent manifest storage.** Choose between a segment file and one file per session with a cap.
  - *Recommendation:* the segment file. `MAX_FILES = 4096` is shared by the whole volume, and names are limited to 32 bytes.
- **O10. `/health`.**
  - *Recommendation:* keep it unauthenticated but reduce it to liveness only. Put the computed readiness behind mTLS at `/api/v1/ready`.
- **O11. Unimplemented mutation routes.**
  - *Recommendation:* remove them from the served spec (move them to `openapi-planned.yaml`) until OTA, EGRESS and AGENT implement them. AUDIT does not implement them.
- **O12. The `audit-selftest` feature.**
  - *Recommendation:* allowed in QEMU test builds and in the board-verification image only. Never in a board bundle or a release image. `release.yml` should refuse it, which is CI's task to add.

---

## Risks

- **Merge contention.** `src/main.rs`, `src/kernel/cli.rs` and `src/kernel/agent_control.rs` carry large uncommitted work (`git status`), and FAULT, SVC, OTA and EFS2 also edit `main.rs` boot sequencing.
  - *Mitigation:* one call-site block per task, new logic in new modules, and rebasing after FAULT and SVC.
- **SD latency and wear from eager flushing.** Coalescing makes the cost per commit, but a burst under a slow card could still stall a pump caller.
  - *Mitigation:* per-call time budget, measured `last_flush_ms` (B3), and batch-size tuning. The head upsert is one inline record, which also removes today's two records per pass (EFS2 D11).
- **`.bss` growth.** A 4096-entry ring of v2 bodies (about 260 B each) is roughly 1 MiB, against today's `Option<AuditEntry>` ring of about 300 KiB.
  - *Mitigation:* the capacity is a const. If memory is tight, drop to 2048 entries and rely on the persist cursor; the proto's "≤ 4096" bound is unaffected.
- **Key-epoch changes.** In ephemeral key mode (non-HIPAA builds only; HIPAA halts at the seed gate, `main.rs:2446-2477`), the root key changes each boot, so earlier tags cannot be verified on the device.
  - *Mitigation:* self-check reports `key-epoch-changed` rather than tamper.
- **The kernel key sits in kernel memory.** A read primitive (see core-kernel-v05 heap residue) lets an attacker forge tags.
  - *Mitigation:* signed checkpoints plus the off-device ack are the real anchors. This is documented in `audit-trail.md` and `SECURITY.md`, not claimed away.
- **Audit-of-audit amplification.** A polling collector or MDM creates audit entries.
  - *Mitigation:* one `AuditTrail` entry per pull session (N9). The per-request `https_request` entry (`https.rs:1011-1019`) is kept, but `/health` is excluded.
- **Tier-1 contracts may land with different signatures.**
  - *Mitigation:* this is an outline. The expansion adapts to the signatures that actually land, keeping the contract names above.
- **Board-only behaviour** (DWMMC write ordering on power cut, B5; GMAC TCP window for streamed responses, B8) cannot be proven in QEMU.
  - *Mitigation:* both are explicit single-flash checks with failure meanings.
- **Reboot on RK3588 currently faults** (FAULT scope, `psci.rs:38`). B4 falls back to `shutdown` plus a power cycle until FAULT lands.
- **Relink correctness.** If any code observed a pre-persist hash (for example an agent manifest anchor) before `init_persist`, relinking would invalidate it.
  - *Mitigation:* `head_hash()` returns `[0; 32]` until persistence is online. AUDIT-1 asserts in a host test that no pre-persist hash escapes.
- **Timestamps without trusted time.** Until TIME lands, records carry `time_quality=Unset` and `wall_unix=0`.
  - *Mitigation:* the SIEM and the collector must treat those rows as ordered by `seq` and `mono_ms` only. The exporter never fabricates a wall time; this rule is stated in the JSONL schema.
