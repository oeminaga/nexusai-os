# NexusAI OS — Gap Review Follow-up (2026-10-10)

Follow-on to `OS_GAP_REVIEW_2026-09-29.md`. Scope: what changed since that
review, which of its Tier-2/Tier-3 items are still open, and components a
production clinical edge OS needs that the earlier review did not cover.
Every verdict below was read from the code at `89e5bc1` (clean tree), not
from docs. Line numbers are current as of this date.

## 1. Summary

- **Tier 1 landed** (commits 2026-09-29 → 2026-10-03): time service (RTC
  seed + SNTP quorum + wall-clock audit), entropy (RK3588 TRNG, jitter,
  HIPAA halt), fault response (DW-WDT driver, persisted reset reason,
  boot-loop safe hold), service-loop decoupling (VM hook, listener liveness
  e2e), DHCP routing, key-role slots + signed `server-pins.conf`, CI feature
  matrix + pinned toolchain + real-module host tests, documentation/UCF
  truth gates.
- **None of the seven Tier-2 plans has been started.** Not one of the
  modules they propose exists (`block_dev.rs`, `ota_health.rs`,
  `efs2_crypto.rs`, `audit_store.rs`, `phi_egress.rs`, `agent_approval.rs`,
  `med_journal.rs`, `tsadc_rk3588.rs`, …).
- **Three Tier-1 deliverables are not in any Orange Pi 5B image**:
  `hw-watchdog` (default off since the 2026-10-02 reboot loop),
  `verified-boot` (skeleton feature exists, every image target builds
  `boot-kernel` only) and `medical-device` (QEMU/HVF builds only).
- **CI is not executing.** Every job on the latest `ci.yml` runs
  (38098175283 and earlier) fails in 3–10 s before the runner starts;
  the annotation cites failed account payments. Every gate added in the
  CI-truth plan is therefore unexercised. `docs/evidence/board/manifest.json`
  has zero entries, so all five platform-safety checks are blockers and
  the readiness job runs with `--allow-blockers`.
- **New defects found while verifying**: see §2.

## 2. New defects (not in the 2026-09-29 review)

Status 2026-10-10 (same day): **N1, N2, N5, N6 fixed** in commit ce5d9a1;
**N3, N7 (Mali half), N8, N9 fixed** and **N4 surfaced** in the follow-up
commit — see §2.1. Still open: N4 (mounting the real manifest module is
EGRESS work; the checker now reports it), N7 for the DDR/BL31/NPU blobs.

| # | Defect | Evidence | Impact |
|---|---|---|---|
| N1 | OTA slot/BCB window overlaps the EFS2 volume on virtio | `src/kernel/fs.rs:2807` `configure_region(0, capacity)`; `boot/rk3588-skeleton/src/bootctl.rs:53-55` BCB=16383, slot B=81920; `Makefile:3879-3882` claims the FS is RAM-backed | `ota fetch`/`bcb_stage` on a QEMU disk writes inside the FS metadata log/data area. No window-conflict check exists. |
| N2 | Audit boot order still wrong on RK3588 | `src/main.rs:2674-2682` PCR extends (which `audit_log`) run before `audit::init_persist` at `:2807` | First record of every board boot links to a zero genesis; `verify_chain` would report `BrokenAt(0)`. Tier-1 fixed this only for the time-service record. |
| N3 | `firewall` host test replica contradicts the real default | `tests/kernel_unit_tests.rs:4930-4953` falls through to Allow; `src/kernel/firewall.rs:223` default is Drop | The replica tests the wrong policy. |
| N4 | `net_policy::manifest` compiled out under test | `src/kernel/net_policy/mod.rs:32-33` `#[cfg(not(test))] pub mod manifest;` | Signed-manifest installer and its 6 tests never compile; `check_dead_inline_tests.py` misses `cfg`-gated `mod`s. |
| N5 | `server-pin strict off` reachable at runtime without HIPAA/production check | `src/kernel/cli.rs:45820-45840`, `src/kernel/python.rs:11189-11207` | Pin enforcement can be disabled from the console or a ManageUsers script. |
| N6 | `SKELETON_WDT=1` without kernel `hw-watchdog` = guaranteed reset | `src/kernel/fault.rs:827` `pet_tick` bails when not armed; `LLM_BOARD_FEATURE` (`Makefile:5031`) lacks the feature | Enabling the first-stage watchdog alone reboot-loops the board. |
| N7 | Mali blob hash checked at fetch only | `Makefile:2880` skips when file exists; `build.rs:1245-1257` embeds without re-hash | A swapped `assets/mali/` blob ships unnoticed. DDR/BL31/NPU blobs have no hash at all. |
| N8 | `miot` fleet client documented as live, never called | `src/kernel/miot.rs:230` `poll_once` has no callers; `docs/MGMT_CHANNELS.md:324` says "live" | Device cert never rotates; no heartbeat. Doc-truth gate did not catch it. |
| N9 | `cpufeatures.rs:131-132` BTI probe has an unfinished comment ("let me fix") | — | Hygiene; BTI is probed, never used. |

### 2.1 Fixes landed with this review

- **N1** — `ota_doorbell_plan.rs` gained the OTA window constants
  (`OTA_WINDOW_LO_LBA` 16383 … `OTA_WINDOW_HI_LBA` 147456),
  `region_overlaps_ota_window` and `efs2_base_for_shared_disk`. On
  virtio, `fs.rs` now mounts the region past the window when the disk
  fits both (legacy base-0 volumes still mount; a fresh format goes past
  the window), exposes `fs::virtio_region()`, and the doorbell refuses
  `deliver`/BCB writes with `DeliverError::OverlapsFilesystem` when the
  mounted region intersects the window. The OTA scenario disk is 128 MiB;
  the Makefile comment claiming a RAM-backed FS is corrected. Host tests:
  `window_matches_bootctl`, `region_overlap_is_exact_at_the_window_edges`,
  `shared_disk_base_moves_past_the_window_only_when_it_fits`,
  `fs_virtio_region_sits_past_the_ota_window`; `make test-ota-delivery`
  passes (BCB pending=1 tries=3 version 7).
- **N2** — `main.rs` decodes the measured-boot handoff early (the
  BL31-resident flag is still consumed before the fault paths) but
  defers the PCR1–3 extends until after `audit::init_persist`, so the
  extend records link to the previous boot's tail.
- **N5** — `ServerPinRegistry::try_set_strict_mode` refuses `off` while
  HIPAA mode is on; the console verb, the Python FFI (returns -3) and the
  pin-file path all use it and audit `Denied` on refusal.
- **N6** — `SKELETON_WDT=1` now appends `hw-watchdog` to the kernel
  `FAULT_FEATURE` (`FAULT_FEATURE_ARGS`/`ALL_FEATURE_ARGS` made
  recursive); dry runs confirm the kernel-bin build carries the feature
  only when the skeleton arms the timer. The skeleton `Cargo.toml` comment
  is corrected.

- **N3** — the firewall replica is deleted; the real `firewall.rs` is
  mounted in the host suite (fs/logging shims extended) and six tests pin
  default-drop, rule matching, priority order, disabled-table allow and
  the policy switch.
- **N4** — `check_dead_inline_tests.py` treats a `#[cfg(not(test))] mod x;`
  as unreachable; it now reports `net_policy/manifest.rs`, which is on the
  allowlist with an EGRESS owner until the real module is mounted.
- **N7 (Mali)** — `build.rs` re-hashes the embedded `mali_csffw.bin`
  against the exported `MALI_CSFFW_SHA256`: unpinned warns, a mismatch
  fails the build; `stage-mali-csffw-auto` re-checks an existing blob and
  re-fetches on mismatch. DDR/BL31/NPU blob pins remain open.
- **N8** — `docs/MGMT_CHANNELS.md` now states the miot client is partial
  (cert load only; poller and heartbeat never invoked).
- **N9** — `cpufeatures.rs` BTI probe comment corrected.

Not changed (board-risk decisions left to the operator): the watchdog and
`verified-boot` defaults in the 5B image targets, and adding
`medical-device` to a board bundle.

## 3. Tier-2 status (all open)

### 3.1 OTA on real media — `gap-ota-real-media.md`
- Doorbell/BCB I/O is `blk_virtio` only (`ota_doorbell.rs:48, 389-433`); SD path absent.
- Boot still `init_boot(Slot::A)` hardcoded (`main.rs:3777`); BCB/handoff never reconciled.
- Confirm runs at `main.rs:3859` before `net::init`/`sshd::init`/`https::init`; no health criteria, no probation.
- `trigger_rollback` and `decrement_tries_remaining` dead (`ota.rs:915, 933`).
- Only a single-boot happy-path QEMU test (`test-ota-delivery`); `ota.rs` not host-mounted.

### 3.2 EFS2 integrity — `gap-efs2-integrity.md`
- Fixed-nonce ChaCha20 keystream, in-place RMW, log slot reuse after wrap (`fs.rs:126-127, 284-307, 1018, 1167, 1409-1454`). `disk_crypto.rs` has zero callers.
- Any `read_superblock`/`replay_log` Err → silent `format()` (`fs.rs:2775-2783`); I/O errors map to `UnsupportedBackend` (`:799-807`); `format()` and `format fs CONFIRM` unaudited.
- No `FsError::Io`, superblock mirror, fsck/dump tool, quota or reserved audit space.

### 3.3 Audit durability — `gap-audit-durability.md`
- Flush gated to every 4th 20 Hz tick while console idle, 1 entry/flush, `PENDING_CAP=32` (`main.rs:191-193, 726-733`; `audit.rs:536`). No flush before reset.
- Plain SHA-256 chain, FNV log "mac" with constant key (`logging.rs:24`). `verify_chain`, `persist_dropped_count`, `drain_remote` have no runtime callers. `mgmt_api::init()` never called.
- No seed-tail self-check; rotation destroys `.prev` unconditionally (`audit.rs:666-677`).

### 3.4 Egress & PHI — `gap-egress-phi.md`
- `is_ip_allowed` still default-allow public IPv4 (`net_policy/mod.rs:270-282`); boot pre-allow of OpenAI/Anthropic/Azure/NTP hosts still present (`main.rs:4050-4072`); six self-widening `add_allow_host` sites.
- `baa_signed: true` default (`security_config.rs:60`), RAM-only; `validate_hipaa()` passes at first boot.
- No DLP on `llm_remote` prompts (`:1017, :1433, :1821`), RAG chunks (`cli.rs:20237, 33208`), `_llm.chat` (`python.rs:10114`), or genesis `env_spawn` (`agent_genesis.rs:299`).
- Outbound TLS: leaf-pin only; SPKI pins stored but never checked; no chain, SAN or validity check (`tls_client.rs:1161-1320`).
- Done: signed pin file via `signed_conf` (NXSC format, RAM-only rollback floor).

### 3.5 Agent governance — `gap-agent-governance.md`
- Staged tier only journals `queued` (`agent_control.rs:2391-2403`); no approve/deny/pending verbs.
- `_os.run` → `agent autonomy full` reachable from a Staged script (`python.rs:8226`, `cli.rs:16847-16871`); no OperatorOnly tier; `hipaa`/`server-pin`/`format` fall to Full.
- `FORCE_BOOT_ACTIVE` still re-enables and saves config at boot on the 5B LLM bundle (`agent_control.rs:27-30, 2905-2913`).
- `record_action` audits uid 0 / hash 0 and discards the text (`:2917-2946`). `agent.conf` unsigned.
- Sandbox default off (`python.rs:54`); FsWrite DLP table admits PHI (`data_class.rs:229`); no rule rollback on disable.
- Done: 30 s wall-clock budget for generated scripts (`svc_policy.rs:349`), not for GUI/stdin scripts; no step budget.

### 3.6 Medical listeners — `gap-medical-listeners.md`
- MLLP: AA-then-drop (`mllpd.rs:556-565, 667`); no journal, never AR.
- FHIR: CapabilityStatement advertises 5 resource types with read+search (`fhir.rs:689-708`) vs three GET routes registered (`:1082-1111`); `$graphql?query=` unroutable (`https.rs:858`); hard-coded date.
- DICOM: raw dataset, no Part 10, any Called-AE accepted (`dicom_scp.rs:865, 1287-1300`); UIDs >28 chars fail on `MAX_NAME_LEN=32`.
- 11073: values not decoded/persisted; wire constants still wrong (`ieee11073.rs:63, 73, 79, 93, 110, 159, 162, 175`).
- No PHI retention/erasure/backup/de-identification. `/rec/dicom/` unbounded.
- No fuzz target for `MllpDecoder::feed` or 11073 APDUs; nightly matrix omits `tls_hello_ext`.
- `medical-device` not in `board-orangepi-5b`, `LLM_BOARD_FEATURE`, or any image target.

### 3.7 Thermal & soak — `gap-thermal-soak.md`
- No TSADC driver, governor, `thermal` CLI; `cpu_boost.rs:18-20` latches up with no down-scaling; 5B main loop spins instead of WFI (`main.rs:4464-4468`).
- Soak: `tests/uart_long_run_regression.py` (QEMU TCG, help/status/ls only) invoked by nothing; no `make test-soak-qemu`; no self-hosted 5B runner.
- Watchdog driver present but opt-in and petted only when armed.

## 4. Tier-3 kernel state (unchanged)

| Item | State | Evidence |
|---|---|---|
| Scheduler | Cooperative run-to-completion table; `request_preempt` is a polled flag | `scheduler.rs:89-240`, `main.rs:1969, 4356, 4388` |
| IRQs | Only timer PPI 27 and NPU 29 enabled; UART/GMAC/xHCI/SD polled | `interrupts.rs:81-92, 124-149`; `net_gmac_rk3588.rs:1113-1116` |
| SCTLR hardening | No WXN/PAN/UAO/BTI/PAC; RK3588 map all RW+X; kernel in TTBR0, EPD1 unset | `boot.S:149-152`, `aarch64.rs:286-298`, `vm.rs:220-226, 338-345` |
| Stacks | No guard on RK3588 (`verify_stack_guard` Err), no separate IRQ stack | `vm.rs:223-224, 1508-1517`; `boot.S:733-767` |
| Locking | 280 `static mut` in 56 files, crate-wide `allow(static_mut_refs)`, no IrqSpinlock/per-CPU | `main.rs:1` |
| OOM | Default `handle_alloc_error` → panic → reset; no realloc specialisation; `llm unload` reclaim exists but has no regression test | `allocator.rs:310, 615-640`; `llm_engine.rs:12019` |
| EL0 | Nothing runs at EL0; `schedule_next/switch_address_space` scaffolding still in main loop | `main.rs:4407-4421` |

## 5. Testing truth (remaining)

Host-mounted real modules: fs, allocator, frame_allocator, crypto, tls,
tls_client, keystore, audit (real_modules only), net_policy/mod,
net_route, net_conf, tcp_window, tcp_timers, dhcp_wire, time_policy,
wallclock, sshd_throttle, ssh_auth_format, ota_artifact, ota_doorbell_plan.

Still untested or replica-only: **net.rs** (TCP state machine), **dhcp.rs**,
**dns.rs** (replica), **ntp.rs** I/O, **firewall.rs** (replica, wrong
default), **rbac.rs** (replica), **uaccess.rs** (replica), **sshd.rs**
core, **ota.rs**, **ota_doorbell.rs**, **scheduler.rs**, **vm.rs**,
**agent_control.rs**, **llm_remote.rs**, **net_policy/manifest.rs**.
Instrumented share: 139/315 src files ≈ 25 % of lines; floor 68 % on that
share ≈ 17 % effective. `release.yml` still signs only the QEMU ELF.

## 6. Components absent from both reviews

Ranked by relevance to a HIPAA clinical appliance. Grep terms with zero
real hits in `src/`: `snmp`, `ptp`, `ldap|oidc|saml|radius`,
`fido|webauthn|pcsc|nfc`, `timezone|utc_offset`, `break.glass`,
`usb_policy`, `memtest`, `kiosk|autostart`, `support.bundle`,
`acme|renew`, `Proxy-Authorization`, `battery|ups|power_fail`, `mds2`,
`cbom`.

| Component | State | Why it matters |
|---|---|---|
| Break-glass / emergency access procedure | Policy text only (`LOG_RETENTION_POLICY.md:63`) | HIPAA §164.312(a)(2)(ii) required specification; no mechanism, no `AuditAction`. |
| Kiosk mode / boot-into-app lock | Absent | Clinical appliance must boot into one locked app with no shell/desktop route. |
| USB device policy (allowlist / BadUSB) | Absent; any HID keyboard feeds the console (`main.rs:2104`) | Console is "Trusted"; a plugged keyboard is an unauthenticated console. |
| Device cert expiry monitoring & renewal | Absent; `miot.rs` renewal path never called | Served mTLS identity silently expires; every client then fails. |
| Enterprise identity (LDAP/OIDC/SAML/RADIUS), badge/FIDO login | Absent; TOTP-only MFA, RAM-only users | Unique-user-ID rule; hospitals provision centrally. |
| Timezone / DST | Absent; GUI and HL7 are UTC-only (`time_civil.rs:117-131`) | Clinicians read local time; HL7/DICOM offset fields. |
| Alarm / event-alert bus (priority, latch, ack, sink) | Scattered toasts only | Disk-low, cert-expiry, time-unsynced, fault events reach no operator or remote sink. IEC 60601-1-8 if clinical. |
| UPS / mains-loss signal + graceful shutdown | Absent | Unflushed audit queue and FS writes lost on outage (compounds §3.3). |
| PHI export / right of access | Permission exists (`rbac.rs:50`), no feature | HIPAA §164.524, Cures Act. |
| Multi-component OTA (skeleton, BL31/DDR, models, Python apps) | Kernel payload only (`ota_artifact.rs`) | 2026-10-09 corrupted-BL31 class incidents need SD reflash. |
| Support / diagnostic bundle | Absent | Post-market complaint handling. |
| Persistent crash dump + boot console log | `.noinit` RAM ring only (`memory_agent.rs:45-92`) | Power-cycle failures leave no backtrace. |
| Remote attestation verifier + reference PCR values | Self-verify only (`attestation.rs:320`); gRPC handler TODO | "Attested boot" unusable by a fleet. |
| Authenticated HTTP proxy for all egress | Web-search CONNECT only, no `Proxy-Authorization` | Hospital networks force proxies; OTA/NTP/DNS go direct. |
| Per-unit asset identity from SoC OTP | Build-time constants (`branding.yaml:98-101`) | Every unit reports the same serial; UDI/inventory. |
| RAM/code-integrity self-test | Crypto KAT only (`crypto_kat.rs`) | Class B/C expectation. |
| Labeling/IFU, model card, MDS2, CBOM, hardening guide | Absent; risk file credits labeling and a model card | 14971 controls cite documents that do not exist; procurement asks for MDS2. |
| On-screen keyboard | Absent | Touch-only kiosk cannot enter credentials. |
| SNMP, PTP/1588, DHCP hostname/FQDN, leap seconds, EFS2 defrag | Absent | Lower priority; NOC monitoring, sub-ms time, IPAM. |

## 7. Recommended order

1. **Unblock CI** (billing), then re-run the full matrix once; nothing since
   2026-09-29 has executed on a runner.
2. **Fix N1** before any further OTA work on QEMU: reserve the BCB/slot
   window out of the EFS2 region (or move OTA to a second disk) and add a
   window-conflict assertion. Fix N2 (move `init_persist` before the PCR
   extends) and N5/N6.
3. **Ship Tier-1 to the board**: `hw-watchdog` + `SKELETON_WDT=1` together,
   `verified-boot` with a real pubkey, `medical-device` in a 5B image;
   populate `docs/evidence/board/manifest.json`.
4. Tier-2 in the plan order: OTA real media → EFS2 integrity → audit
   durability → egress/PHI + agent governance → medical listeners →
   thermal/soak.
5. From §6, the cheapest high-value items: break-glass action + CLI, USB
   allowlist, kiosk/autostart, cert-expiry alert, timezone, alert bus.
   Document-only items (IFU, MDS2, CBOM, model card) can run in parallel.
