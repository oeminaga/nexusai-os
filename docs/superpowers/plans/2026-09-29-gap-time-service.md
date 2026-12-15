# Trusted Wall-Clock Time Service Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the kernel one trusted wall clock with an explicit quality flag. The clock is seeded from the board RTC, disciplined by SNTP and never made up. Every time consumer (audit records, security log, HL7/MLLP, step-up/TOTP/lockout/session timers, cloud request signing, UI clocks, MicroPython `time`) then reads it, or refuses to act while it is unset.

**Architecture:** Three host-mountable modules. `time_civil.rs` holds the calendar math and formatters. `time_policy.rs` holds the SNTP wire format, era handling, floor, step and quorum rules, and the persisted-floor record. `wallclock.rs` is contract C-TIME: a seqlocked anchor plus the monotonic clock. `time_service.rs` is the only writer. It seeds from the RTC at boot (HYM8563 on I2C6 on the Orange Pi 5B, PL031 on QEMU virt), runs SNTP through a rewritten `ntp.rs` that sends a nonce, checks the origin and handles eras, writes NTP time back to the RTC, persists a monotonic floor, and audits every step. Consumers split cleanly. Elapsed-time controls use `monotonic_*`. Calendar time comes from `now_unix_*`, which returns `None` while the clock is unset.

**Tech Stack:** Rust `no_std` (core + alloc), AArch64 generic timer (CNTVCT), RK3588 I2C6 via the existing `i2c_rk3588`/`cru_rk3588` helpers, ARM PL031, SNTP (RFC 4330 / RFC 5905 era rules), MicroPython FFI, host tests in `tests/kernel_unit_tests.rs`, and a QEMU expect-style shell test with a Python SNTP responder.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md`. Findings: platform-boot-time-power-01, -02, -03, -21, -v02, -v03, -v04, -v06; audit-logging-observability-02; security-crypto-trust-v03; medical-protocols-compliance-01, -02; reliability-resilience-08; drivers-hardware-v03; board-support-14; networking-15. Synthesis: T1 (review lines 20, 50), sequencing step 2 (line 150), contradiction 3 (line 183). Program roadmap: `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

---

## Global Constraints

- The kernel is `no_std` (core + alloc only). New pure modules (`time_civil.rs`, `time_policy.rs`, `wallclock.rs`, `audit_record.rs`, `rtc_hym8563_regs.rs`, `rtc_pl031.rs`) must not import kernel globals beyond what the test crate already stubs (`crate::arch::aarch64::*`), so that `tests/kernel_unit_tests.rs` can `#[path]`-mount them.
- Feature gates:
  - HYM8563 is behind the new feature `rtc-hym8563 = ["soc-rk3588"]`, which is added only to `board-orangepi-5b`.
  - PL031 compiles only when none of `soc-rk3588`, `board-raspberry-pi`, `board-ti-am62x` or `board-arduino-ventuno-q` is set (the QEMU virt builds).
  - HL7/MLLP call sites keep their `hl7-v2`/`mllp` gates.
- Never enable the danger flags (`npu-high-dram-model-heap`, `smp-secondary-tasks`, `*-stub-blobs`).
- Every RK3588 fact must be traceable. The HYM8563 sits at I2C6 (`0xFEC8_0000`), 7-bit address `0x51`, per `.state/tmp/rk3588s-orangepi-5b.dts:3597-3700` (a decompiled mainline 5B DTB; mainline source: `arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5.dtsi`, node `hym8563: rtc@51` under `&i2c6`). The register map follows Linux `drivers/rtc/rtc-hym8563.c` (https://github.com/torvalds/linux/blob/master/drivers/rtc/rtc-hym8563.c). I2C6 mux and clock gates reuse `cru_rk3588::enable_i2c(6)` and `enable_i2c6m3_pins()`, which the ES8388 codec already proved on silicon (2026-07-12). Everything HYM8563-related is **board-verify**.
- QEMU facts: PL031 is at `0x0901_0000` (vendored `qemu/hw/arm/virt.c:190`, `memmap[VIRT_RTC]`). The register and ID layout come from `qemu/hw/rtc/pl031.c:29-41` and the ARM PrimeCell PL031 TRM (DDI 0224).
- The wall clock is **never fabricated**. No code may invent a base epoch. Consumers that need calendar time must treat `None` as "refuse and say so".
- Elapsed-time controls (session idle/absolute, MFA lockout, step-up TTL, rate buckets) must use `wallclock::monotonic_*`. A wall-clock step must never lengthen or shorten a security timer.
- `COMPLIANCE_*_CONTROLS.md` and `docs/compliance/ISO27001_SOA.md` are generated. Edit only `docs/compliance/UCF_CONTROLS.yaml`, then run `python3 tools/compliance/ucf_export.py --emit` and `--check`.
- Comments follow the house style: dated, explain *why*, cite the finding ID and UCF control (TIME-001, LOG-003). Keep existing memory-note comments.
- Host tests: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`. Bare-metal checks: `cargo check --target aarch64-unknown-none --no-default-features`, `cargo check --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --features board-orangepi-5b`. Clippy gate: see AGENTS.md (`-D clippy::correctness`).
- **Shared working tree.** `src/main.rs`, `src/kernel/cli.rs`, `src/kernel/python.rs`, `src/kernel/agent_control.rs`, `src/drivers/mod.rs`, `src/drivers/vga.rs`, `Cargo.toml`, `Makefile`, `HANDBOOK.md`, `README.md`, `micropython_port/nexusai_mp.c` and `tests/kernel_unit_tests.rs` carried other people's uncommitted changes on 2026-09-29. Before starting a task, run `git status --porcelain -- <every file in the task's Files list>`. If any file shows changes you did not make, stop and ask the owner to land or park them. Never commit hunks you did not write. Never `git add -A`, `git stash` or `git checkout --`.
- Board time is scarce. Everything is proven on the host or in QEMU first. The 5B checks are batched in one flash (see "Board verification batch").
- Commits are small conventional commits, each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

These are the failure modes the findings imply but no single task would otherwise exercise. Each has a named test in the owning task.

1. **Post-2036 NTP era and u32 truncation.** After 2036-02-07 the NTP seconds field wraps to small values. It must resolve to era 1, not be rejected or truncated. Tests: Task 2 `era_resolution_across_2036`, Task 1 `epoch_and_known_instants_format_iso8601` (2038 and 2100).
2. **Spoofed or malformed SNTP replies.** Origin mismatch, kiss-o'-death (stratum 0), broadcast or client mode, LI=3, VN≠3/4, zero transmit, short packet, and a single liar outvoting honest servers. Tests: Task 2 `hostile_replies_rejected` and `agreement_picks_largest_cluster_median`; Task 7 QEMU case `bad_origin`.
3. **Garbage RTC reads.** The VL (integrity-lost) bit, all-`0xFF` from a floating bus, invalid BCD, impossible dates (Feb 29 in a non-leap year, minute 60, day 0), years outside 2000-2099, and an RTC time below the build floor. Tests: Task 4 `hym8563_rejects_integrity_loss_and_garbage` and `hym8563_range_is_2000_to_2099`; Task 7 QEMU case `below_floor`.
4. **Wall-clock steps and concurrent readers.** A backward step must not move monotonic time, readers must never see a torn anchor, and security timers must not be clocked by the audit event counter. Tests: Task 3 `monotonic_does_not_step_with_wall_clock` and `readers_never_observe_torn_anchor`; Task 10 `no_event_counter_used_as_seconds`.
5. **Consumers while the clock is unset.** HL7/MLLP builders, cloud signing and TOTP must fail closed, and UI clocks must say "not set" rather than show 2026-01-01. Tests: Task 9 `builders_refuse_when_clock_unset` and `ack_refused_when_clock_unset`; Task 5 `no_fabricated_wall_epoch`; Task 10 guard.

---

## Findings covered

All sixteen assigned findings were verified against the tree on 2026-09-29. No appendix findings were assigned to TIME.

| Finding | Sev | Status in current tree (verified evidence) | Closed by |
|---|---|---|---|
| platform-boot-time-power-01 | blocker | **confirmed**. `src/kernel/ntp.rs:347-358` returns 0 until `LAST_SYNC_SECONDS` is set. `agent_control.rs:1322-1326` deliberately never auto-schedules TimeSync. No RTC driver exists (`ls src/drivers` has no rtc/hym/pl031). `fs.rs:604-606` says "the device has no RTC". | Tasks 3, 4, 6, 7 |
| platform-boot-time-power-02 | high | **confirmed**. `audit.rs:36-44` `TICK_COUNTER.fetch_add(1)`; `audit.rs:164` `timestamp: u32 // monotonic tick`; `logging.rs:352-354` `tick=` payload has no epoch. Retention sizing (`logging.rs:17`) is AUDIT's (audit-08). | Task 8 |
| platform-boot-time-power-03 | high | **confirmed**. `hl7.rs:110-141` divides `audit::current_tick()` by 62.5 MHz. Used for MSH-7 (204, 297), OBR-7 (229), OBX-14 (250), EVN-2 (314) and PV1-44 (344). | Task 9 |
| platform-boot-time-power-21 | medium | **confirmed**. `UCF_CONTROLS.yaml` has no time control. The generated `ISO27001_SOA.md` has no A.8.17 row. | Task 12 |
| platform-boot-time-power-v02 | medium | **confirmed, and worse than reported**. `https_client.rs:1680-1700` uses a fake `1_767_225_600` base. After a sync, `utc_datetime()` returns `sync_time + total uptime`, which double-counts uptime. `screensaver.rs:382-395` renders `time[0..6]` of `"YYYYMMDDTHHmmssZ"`, so the clock shows year/month digits as HH:MM:SS. `cloud_storage.rs:442,457,573,588,767,782` sign unconditionally. `vga.rs:3209` prints the fake year. | Task 5 |
| platform-boot-time-power-v03 | medium | **confirmed, and worse than reported**. `ntp.rs:14` claims checks that don't exist; `ntp.rs:316-330` only checks 2020..2050. On top of that, `dns.rs:1470-1476` (`poll_udp_response`) drops any reply whose source port is not 53 outside the SLiRP 10.0.2.2/.3 exception, so real NTP replies (source port 123) are discarded on a LAN. The `SECURITY.md:90` "No DNS support" row is reassigned to TRUTH. | Tasks 2, 6, 12 (+TRUTH) |
| platform-boot-time-power-v04 | low | **confirmed**. `ntp.rs:43-49` returns `None` below `NTP_UNIX_OFFSET` (no era handling). `ntp.rs:76-77` stores u32. | Tasks 2, 6 |
| platform-boot-time-power-v06 | low | **confirmed**. `grep -n -i 'time sync\|ntp\|wall.clock\|rtc\b' HANDBOOK.md README.md` returns nothing. `docs/python_api/time.md:10` is the only mention. | Task 12 |
| audit-logging-observability-02 | blocker | **confirmed**. `audit.rs:36-44`, `164`, `303-305`. `docs/api/proto/nexusai_audit_v1.proto:36` says "Monotonic tick"; `SIEM_ALERT_RULES.md:28-29` claims u64 unix seconds. The chain record gets a wall stamp here. Export and schema docs are AUDIT's (handoff). | Task 8 (+AUDIT) |
| security-crypto-trust-v03 | high | **confirmed**. `python.rs:7981` (`Session::new`), `python.rs:8055` (`has_permission_with_step_up`), `auth/session.rs:875` (`rotate_token`) and `auth/peer_pin.rs:306` all use `audit::current_tick() as u64` as seconds. The TOTP part is latent: `step_up::verify_step_up` has no production caller (grep shows only its inline tests), but its contract (`step_up.rs:421`) is wrong for the lockout. | Task 10 |
| medical-protocols-compliance-01 | high | **confirmed**. `hl7.rs:110-113`, `mllp.rs:377-398` (`write_ack_timestamp`), and `python.rs:9270` exposes `build_oru_r01` to scripts. | Task 9 |
| medical-protocols-compliance-02 | high | **confirmed**. `audit.rs:303-304` and `465`. The persisted chain record (`audit.rs:548-566`) serialises only the counter. | Task 8 |
| reliability-resilience-08 | high | **confirmed**. Audit counter, no RTC, u32 NTP time. The EFS2 mtime part (`fs.rs:604-622`, `2081-2088`) goes to **EFS2** and X.509 validity (`x509_spki.rs:6`) goes to **EGRESS** (handoffs). | Tasks 4, 6, 8 |
| drivers-hardware-v03 | high | **confirmed**. No RTC driver. The fitted part is HYM8563 @0x51 on I2C6 (`.state/tmp/rk3588s-orangepi-5b.dts:3691-3700`). The RK806 has no RTC block (the 5B DT puts the RTC on the discrete HYM8563). | Tasks 4, 8 |
| board-support-14 | high | **confirmed**. Same evidence as above; there is no persisted last-known-good time (`grep -n persist src/kernel/ntp.rs` is empty). | Tasks 4, 6 |
| networking-15 | medium | **confirmed**. Header/behaviour mismatch (`ntp.rs:14` vs `316-330`, `ntp.rs:62-71` "one entry" but three listed). Step-only, no reschedule. Result feeds `https_client::set_wall_epoch` (`ntp.rs:199`). | Tasks 2, 6, 7 |

---

## Contracts

### Produced: C-TIME (owner TIME)

Module `crate::kernel::wallclock` (`src/kernel/wallclock.rs`) is host-mountable. It depends only on core atomics, `crate::arch::aarch64::{counter_value, counter_frequency_hz, save_and_disable_interrupts, restore_daif}`, `crate::kernel::time_civil` and `crate::kernel::time_policy`.

```rust
pub use crate::kernel::time_policy::TimeQuality;
// #[repr(u8)] pub enum TimeQuality { Unset = 0, Rtc = 1, Ntp = 2, Manual = 3 }
//   const fn as_str(self) -> &'static str; const fn from_u8(u8) -> Self; const fn is_set(self) -> bool
pub const BUILD_FLOOR_UNIX: u64;                       // commit time of the build (build.rs)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor { pub unix_ms: u64, pub mono_ms: u64, pub quality: TimeQuality }
impl Anchor { pub fn unix_ms_at(&self, mono_ms: u64) -> u64; }
pub fn monotonic_ms() -> u64;                          // never steps
pub fn monotonic_secs() -> u64;
pub fn now_unix_ms() -> Option<u64>;                   // None while Unset
pub fn now_unix_secs() -> Option<u64>;
pub fn quality() -> TimeQuality;
pub fn anchor() -> Option<Anchor>;
pub fn audit_stamp() -> u64;                           // time_policy::pack_stamp(now, quality)
pub fn floor_unix() -> u64;
pub fn raise_floor(unix_secs: u64);
pub fn install(unix_ms: u64, quality: TimeQuality) -> Option<Anchor>;                 // time_service only
pub fn install_at(unix_ms: u64, mono_ms: u64, quality: TimeQuality) -> Option<Anchor>; // time_service only
pub fn iso8601_now() -> Option<[u8; 20]>;              // "YYYY-MM-DDTHH:MM:SSZ"
pub fn hl7_dtm_now() -> Option<[u8; 19]>;              // "YYYYMMDDHHMMSS+0000"
pub use crate::kernel::time_civil::{hl7_dtm_utc, iso8601_utc};
```

The pure civil-date math lives in `src/kernel/time_civil.rs`. `ntp::current_time_secs() -> u32` stays as a shim over `now_unix_secs()`, returning 0 while unset, for the MicroPython C ABI (`nexusai_ntp_current_secs`).

**Adaptations to the sketched contract (stated explicitly):**

- `TimeQuality` is *defined* in the pure `time_policy.rs`, so that the SNTP and step policy can use it, and re-exported from `wallclock`. `wallclock::TimeQuality` works as the contract names it.
- The HL7 helper is `hl7_dtm_utc` and carries an explicit `+0000` offset. The sketch asked for plain HL7 DTM; the offset stops receivers from reading UTC as local time.
- Added beyond the sketch: `monotonic_secs`, `anchor`, `audit_stamp`, `floor_unix`/`raise_floor`, `install`/`install_at`, and `BUILD_FLOOR_UNIX`.
- `monotonic_ms()` is CNTVCT-derived. It is monotonic within a boot, not across reboots.

Companion API (not part of C-TIME, but other workstreams use it):

- `time_service::{sync_now, status, rtc_kind, rtc_read_now, set_manual, set_auto_sync, auto_sync}`.
- `ntp::set_dhcp_servers(&[[u8; 4]])`, for NET to feed DHCP option 42.
- `audit::AUDIT_LOG.export_recent_stamped(&mut [(AuditEntry, u64)]) -> usize`, for AUDIT's exports.

**Guidance for consumers** (goes into `docs/architecture/time-service.md`):

- EGRESS X.509 validity: require `now_unix_secs().is_some()`, fail closed otherwise, and record `quality()`.
- CONSOLE idle lock: `monotonic_secs()`.
- FAULT reset-reason records: stamp with `audit_stamp()`.
- EFS2 mtimes: `now_unix_secs()`, falling back to the existing boot-relative clock only when `None`.

### Consumed

- **C-UCFCHECK** (TRUTH). Task 12 edits `UCF_CONTROLS.yaml` and relies on `ucf_export.py --check` failing on missing evidence paths. Every evidence path we cite exists by the end of Task 12.
- **C-NET** (NET), a runtime dependency only; no signature is used. `ntp.rs` sends through `dns::send_udp_packet`, which today needs `gateway_mac()` (10.0.2.2 only). On the 5B, NTP works only after NET's `next_hop`/`resolve_mac` lands in that path. Until then, board NTP checks TIME-B6/B7 are expected to fail with `network is down` or `DNS resolution failed`. Everything else (RTC, manual set, stamps) is independent of NET.

---

## File Structure

| Path | Action | Single responsibility |
|---|---|---|
| `src/kernel/time_civil.rs` | Create | Pure proleptic-Gregorian UTC math, ISO-8601 / HL7 DTM / SigV4 formatters, strict ISO parser |
| `src/kernel/time_policy.rs` | Create | Pure trust policy: `TimeQuality`, stamp packing, SNTP wire format + validation, NTP era resolution, plausibility/step/quorum decision, agreement, backoff, floor record + CRC |
| `src/kernel/wallclock.rs` | Create | C-TIME: seqlocked anchor, monotonic clock, floor, formatters |
| `src/kernel/time_service.rs` | Create | Sole writer of the wall clock: boot RTC seed, SNTP sync, manual set, RTC write-back, floor persistence, periodic poll, status, audit, MicroPython FFI |
| `src/kernel/audit_record.rs` | Create | Pure v2 audit chain record encoder (adds the 8-byte wall stamp) |
| `src/drivers/rtc_pl031.rs` | Create | QEMU virt PL031 probe/read/write (host-mountable ID check) |
| `src/drivers/rtc_hym8563_regs.rs` | Create | Pure HYM8563 register codec (BCD, VL, 2000-2099 range) |
| `src/drivers/rtc_hym8563.rs` | Create | HYM8563 I2C6 transport for the Orange Pi 5B (`rtc-hym8563`) |
| `src/kernel/ntp.rs` | Rewrite | SNTP transport only: nonce, exact-source wait, RTT, era via pivot, server selection (operator > DHCP > default) |
| `src/kernel/dns.rs` | Modify (1402-1500) | Add `poll_udp_response_from` with an exact remote port; the DNS wrapper keeps its SLiRP relaxations |
| `src/kernel/https_client.rs` | Modify (1675-1760) | `utc_datetime() -> Option<..>` from wallclock; drop the fake epoch |
| `src/kernel/cloud_storage.rs` | Modify (52-63, 442, 457, 573, 588, 767, 782) | `CloudError::ClockUnset`; refuse to sign while unset |
| `src/kernel/screensaver.rs` | Modify (376-450) | Correct HH:MM:SS slicing; show "TIME NOT SET" |
| `src/drivers/vga.rs` | Modify (3209) | Banner year from wallclock, else build year |
| `src/kernel/audit.rs` | Modify (1-45, 160-225, 235-330, 340-420, 455-470, 495-590, tests) | Parallel wall-stamp array, v2 chain encoding, format-boundary rotation, `TimeSet` action, stamped export |
| `src/kernel/logging.rs` | Modify (340-360) | `utc=`/`tq=` fields on every persisted line |
| `src/kernel/hl7.rs` | Modify (100-180, 193-375) | `_at` pure builders + fallible clock-reading builders; drop the private calendar |
| `src/kernel/mllp.rs` | Modify (55-80, 210-235, 377-420) | `build_ack_at` + fallible `build_ack`; `MllpError::ClockUnset` |
| `src/kernel/mllpd.rs` | Modify (612-625) | Close without ACK when the clock is unset |
| `src/kernel/auth/step_up.rs` | Modify (84-99, 415-560, tests) | `verify_step_up_at(.., totp_unix_s, mono_s)` + `ClockUnset` wrapper |
| `src/kernel/auth/session.rs` | Modify (866-877) | `rotate_token` uses monotonic seconds |
| `src/kernel/auth/peer_pin.rs` | Modify (306) | Monotonic seconds |
| `src/kernel/net_policy/mod.rs` | Modify (376-400) | Deny-audit bucket clocked by `monotonic_ms` |
| `src/kernel/webhook.rs` | Modify (596) | `WebhookResult.timestamp` from wallclock (0 = unset) |
| `src/kernel/python.rs` | Modify (7735-7790, 7981, 8055, 9270, 9435) | Monotonic seconds for auth; HL7/MLLP FFI rc -2 on ClockUnset; `TimeSet` export code |
| `src/kernel/cli.rs` | Modify (9904, 9968, 11486, 33681, 40264-40330) | `time status|now|sync|rtc|set|server|auto|diag`; HL7 sample handles ClockUnset |
| `src/kernel/agent_control.rs` | Modify (1322-1326) | Comment now points at `time_service::poll` |
| `src/main.rs` | Modify (after 2544, after 554) | `time_service::init_boot()` before `logging::init()`; `time_service::poll()` in `task_service_io` |
| `src/kernel/mod.rs`, `src/drivers/mod.rs` | Modify | Module declarations and gates |
| `Cargo.toml` | Modify (75, 219) | `rtc-hym8563` feature, added to `board-orangepi-5b` |
| `build.rs` | Modify (after 1262) | `NEXUSAI_BUILD_EPOCH` (SOURCE_DATE_EPOCH, else HEAD commit time) |
| `tests/kernel_unit_tests.rs` | Modify | Mount new pure modules + re-export shims; replace replica calendar tests (5378-5440) and tick-based HL7/MLLP tests (676-683, 812-820); guard tests |
| `tools/time_test/sntp_server.py` | Create | Deterministic SNTP responder for QEMU tests |
| `tools/time_test/run_time_qemu.sh` | Create | QEMU scenarios (RTC seed, below floor, SNTP sync, bad origin, audit stamps, Python) |
| `Makefile` | Modify (after `test-medical-e2e`, ~3760) | `test-time` target |
| `micropython_port/nexusai_mp.c`, `micropython_port/time.py`, `micropython_port/utime.py`, `micropython_port/qstrdefsport.h` | Modify | `_time.ticks_ms`/`_time.quality`, a real monotonic `ticks_ms`, `time_quality()` |
| `tests/python/test_time_shim.py`, `tests/python/run_python_tests.sh` | Create / Modify | CPython test of `time.py` against a fake `_time` |
| `docs/compliance/UCF_CONTROLS.yaml` (+ regenerated views) | Modify | TIME-001; LOG-001 notes |
| `docs/architecture/time-service.md` | Create | Design, trust model, residual risk, consumer rules |
| `HANDBOOK.md`, `README.md`, `docs/python_api/{time,utime,hl7,mllp}.md` | Modify | Operator and API documentation |

---

### Task 1: Pure UTC calendar and wire formatters (`time_civil.rs`)

**Files:**
- Create: `src/kernel/time_civil.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod time_civil;` alphabetically, before `pub mod tls` or at the matching sorted position)
- Modify: `tests/kernel_unit_tests.rs`. Add a mount at end of file, add a re-export inside `mod kernel { .. }` right after the `llm_model_arch` re-export (currently ~1441), and delete the replica block "// ── Wall-clock time (utc_datetime logic)" through `unix_progression_matches_uptime` (currently 5378-5440).

**Interfaces:** Consumes nothing. Produces `Civil`, `is_leap`, `days_in_month`, `civil_from_days`, `days_from_civil`, `civil_from_unix`, `unix_from_civil`, `weekday`, `iso8601_utc`, `hl7_dtm_utc`, `sigv4_datetime`, `parse_iso8601_utc` and `SECS_PER_DAY`.

- [ ] **Step 1: Write the failing tests.** Append this to the end of `tests/kernel_unit_tests.rs`:

```rust
// ── Kernel time service (UCF TIME-001) — REAL pure modules, #[path]-mounted ──
// Replaces the former replica of https_client's Hinnant code (deleted): the
// calendar now lives in exactly one tested file (gap review 2026-09-29,
// platform-boot-time-power-03 / -v02).
#[allow(dead_code)]
#[path = "../src/kernel/time_civil.rs"]
mod kernel_time_civil;

mod time_civil_tests {
    use super::kernel_time_civil::*;

    #[test]
    fn epoch_and_known_instants_format_iso8601() {
        assert_eq!(&iso8601_utc(0), b"1970-01-01T00:00:00Z");
        assert_eq!(&iso8601_utc(951_782_400), b"2000-02-29T00:00:00Z");
        assert_eq!(&iso8601_utc(1_936_779_630), b"2031-05-17T10:20:30Z");
        assert_eq!(&iso8601_utc(2_085_978_496), b"2036-02-07T06:28:16Z");
        assert_eq!(&iso8601_utc(2_147_483_648), b"2038-01-19T03:14:08Z");
        assert_eq!(&iso8601_utc(4_107_542_399), b"2100-02-28T23:59:59Z");
        assert_eq!(&iso8601_utc(4_107_542_400), b"2100-03-01T00:00:00Z");
    }

    #[test]
    fn hl7_dtm_is_utc_with_explicit_offset() {
        assert_eq!(&hl7_dtm_utc(1_936_779_630), b"20310517102030+0000");
        assert_eq!(&hl7_dtm_utc(1_798_761_599), b"20261231235959+0000");
    }

    #[test]
    fn sigv4_pair_matches_calendar() {
        let (d, dt) = sigv4_datetime(1_936_779_630);
        assert_eq!(&d, b"20310517");
        assert_eq!(&dt, b"20310517T102030Z");
    }

    #[test]
    fn days_round_trip_1970_to_2399() {
        let mut d = 0u64;
        while d < 157_000 {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), Some(d), "day {d}");
            d += 1;
        }
    }

    #[test]
    fn invalid_civil_dates_are_rejected() {
        assert_eq!(days_from_civil(2026, 2, 29), None);
        assert_eq!(days_from_civil(2100, 2, 29), None);
        assert_eq!(days_from_civil(2000, 2, 29), Some(11_016));
        assert_eq!(days_from_civil(2026, 13, 1), None);
        assert_eq!(days_from_civil(2026, 4, 31), None);
        assert_eq!(days_from_civil(2026, 1, 0), None);
        assert_eq!(days_from_civil(1969, 12, 31), None);
    }

    #[test]
    fn parse_iso8601_accepts_only_canonical_utc() {
        assert_eq!(parse_iso8601_utc(b"2031-05-17T10:20:30Z"), Some(1_936_779_630));
        assert_eq!(parse_iso8601_utc(b"2026-02-29T00:00:00Z"), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01T24:00:00Z"), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01T00:60:00Z"), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01 00:00:00Z"), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01T00:00:00"), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01T00:00:00Z "), None);
        assert_eq!(parse_iso8601_utc(b"2026-01-01T00:00:00+01:00"), None);
        assert_eq!(parse_iso8601_utc(b"20x6-01-01T00:00:00Z"), None);
    }

    #[test]
    fn weekday_sunday_is_zero() {
        assert_eq!(weekday(0), 4); // 1970-01-01 was a Thursday
        assert_eq!(weekday(1_936_779_630), 6); // 2031-05-17 is a Saturday
    }
}
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_civil`. Expected failure: `error[E0583]: file not found for module `kernel_time_civil``.

- [ ] **Step 3: Implement `src/kernel/time_civil.rs`.**

```rust
//! Pure proleptic-Gregorian UTC calendar math and wire formatters for the
//! kernel time service (UCF TIME-001).
//!
//! Why one module (gap review 2026-09-29, platform-boot-time-power-03/-v02):
//! four private calendars had drifted apart — ntp.rs walked years from 1970
//! with a dead "leap seconds" line, hl7.rs and mllp.rs walked from a fake
//! 2026-01-01 boot epoch, https_client.rs used Hinnant's algorithm.  This
//! file is the single tested implementation (Howard Hinnant,
//! "chrono-Compatible Low-Level Date Algorithms", days_from_civil /
//! civil_from_days).  No kernel imports: tests/kernel_unit_tests.rs mounts it.

/// Seconds in a civil day (UTC, no leap seconds — POSIX time).
pub const SECS_PER_DAY: u64 = 86_400;
/// Largest year the fixed-width formatters can render (4 digits).
pub const MAX_YEAR: u32 = 9999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: u32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

pub const fn is_leap(year: u32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub const fn days_in_month(year: u32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 → (year, month 1..=12, day 1..=31).
pub fn civil_from_days(days: u64) -> (u32, u8, u8) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let y = (era * 400 + yoe + if m <= 2 { 1 } else { 0 }) as u32;
    (y, m, d)
}

/// (year ≥ 1970, month, day) → days since 1970-01-01; `None` for any
/// impossible date (Feb 29 in a common year, month 13, day 0, …).
pub fn days_from_civil(year: u32, month: u8, day: u8) -> Option<u64> {
    if year < 1970 || month == 0 || month > 12 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = year as u64 - if month <= 2 { 1 } else { 0 };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month as u64 - 3 } else { month as u64 + 9 };
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub fn civil_from_unix(secs: u64) -> Civil {
    let (year, month, day) = civil_from_days(secs / SECS_PER_DAY);
    let sod = secs % SECS_PER_DAY;
    Civil {
        year,
        month,
        day,
        hour: (sod / 3_600) as u8,
        minute: ((sod % 3_600) / 60) as u8,
        second: (sod % 60) as u8,
    }
}

pub fn unix_from_civil(c: &Civil) -> Option<u64> {
    if c.hour > 23 || c.minute > 59 || c.second > 59 {
        return None;
    }
    let days = days_from_civil(c.year, c.month, c.day)?;
    Some(days * SECS_PER_DAY + c.hour as u64 * 3_600 + c.minute as u64 * 60 + c.second as u64)
}

/// Day of week, 0 = Sunday (Linux `tm_wday`; the HYM8563 WEEKDAY register).
pub fn weekday(secs: u64) -> u8 {
    ((secs / SECS_PER_DAY + 4) % 7) as u8
}

fn put_digits(out: &mut [u8], mut v: u32) {
    let mut i = out.len();
    while i > 0 {
        i -= 1;
        out[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` (RFC 3339 / ISO 8601, UTC).
pub fn iso8601_utc(secs: u64) -> [u8; 20] {
    let c = civil_from_unix(secs);
    let mut o = *b"0000-00-00T00:00:00Z";
    put_digits(&mut o[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut o[5..7], c.month as u32);
    put_digits(&mut o[8..10], c.day as u32);
    put_digits(&mut o[11..13], c.hour as u32);
    put_digits(&mut o[14..16], c.minute as u32);
    put_digits(&mut o[17..19], c.second as u32);
    o
}

/// HL7 v2.5.1 DTM `YYYYMMDDHHMMSS+0000`.  The explicit UTC offset stops a
/// receiver from interpreting the value as local time.
pub fn hl7_dtm_utc(secs: u64) -> [u8; 19] {
    let c = civil_from_unix(secs);
    let mut o = *b"00000000000000+0000";
    put_digits(&mut o[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut o[4..6], c.month as u32);
    put_digits(&mut o[6..8], c.day as u32);
    put_digits(&mut o[8..10], c.hour as u32);
    put_digits(&mut o[10..12], c.minute as u32);
    put_digits(&mut o[12..14], c.second as u32);
    o
}

/// AWS SigV4 / GCS pair: (`YYYYMMDD`, `YYYYMMDDTHHMMSSZ`).
pub fn sigv4_datetime(secs: u64) -> ([u8; 8], [u8; 16]) {
    let c = civil_from_unix(secs);
    let mut d = *b"00000000";
    put_digits(&mut d[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut d[4..6], c.month as u32);
    put_digits(&mut d[6..8], c.day as u32);
    let mut dt = *b"00000000T000000Z";
    dt[..8].copy_from_slice(&d);
    put_digits(&mut dt[9..11], c.hour as u32);
    put_digits(&mut dt[11..13], c.minute as u32);
    put_digits(&mut dt[13..15], c.second as u32);
    (d, dt)
}

fn digits(s: &[u8]) -> Option<u32> {
    let mut v = 0u32;
    for &c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as u32;
    }
    Some(v)
}

/// Parse exactly `YYYY-MM-DDTHH:MM:SSZ` (the operator `time set` format).
/// Anything else — offsets, missing `Z`, trailing bytes, impossible dates —
/// is refused rather than guessed.
pub fn parse_iso8601_utc(s: &[u8]) -> Option<u64> {
    if s.len() != 20
        || s[4] != b'-'
        || s[7] != b'-'
        || s[10] != b'T'
        || s[13] != b':'
        || s[16] != b':'
        || s[19] != b'Z'
    {
        return None;
    }
    let c = Civil {
        year: digits(&s[0..4])?,
        month: digits(&s[5..7])? as u8,
        day: digits(&s[8..10])? as u8,
        hour: digits(&s[11..13])? as u8,
        minute: digits(&s[14..16])? as u8,
        second: digits(&s[17..19])? as u8,
    };
    unix_from_civil(&c)
}
```

  Then add the re-export inside `mod kernel { .. }` in `tests/kernel_unit_tests.rs`, directly after the `pub mod llm_model_arch { .. }` block:

```rust
    // UCF TIME-001: kernel modules resolve `crate::kernel::time_civil` to the
    // real mounted file (hl7.rs, mllp.rs, wallclock.rs, rtc_hym8563_regs.rs).
    pub mod time_civil {
        pub use super::super::kernel_time_civil::*;
    }
```

  Delete the replica block from `// ── Wall-clock time (utc_datetime logic)` down to the closing brace of `fn unix_progression_matches_uptime` (currently lines 5378-5440). The real tests above cover every one of those cases.

- [ ] **Step 4: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_civil`. Expected: `test result: ok. 7 passed`.
- [ ] **Step 5: Bare-metal check.** Run `cargo check --target aarch64-unknown-none --no-default-features`. Expected: `Finished` (dead-code warnings for the not-yet-used module are acceptable).
- [ ] **Step 6: Commit.**

```bash
git add src/kernel/time_civil.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(time): add pure UTC calendar and HL7/ISO/SigV4 formatters (TIME-001)

One tested calendar replaces four drifted copies (gap review
platform-boot-time-power-03/-v02); replica host tests now exercise the real file.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: Pure time-trust policy (`time_policy.rs`)

**Files:**
- Create: `src/kernel/time_policy.rs`
- Modify: `src/kernel/mod.rs` (`pub mod time_policy;`)
- Modify: `tests/kernel_unit_tests.rs` (mount + `mod kernel` re-export + tests)

**Interfaces:** Consumes nothing (it has its own `SECS_PER_DAY` const, so it depends on no other kernel module). Produces:

- `TimeQuality`, `pack_stamp` and `unpack_stamp`.
- SNTP: `sntp_request`, `sntp_parse_reply`, `SntpReply`, `SntpReject`, `sample_unix_ms` and `ntp_seconds_to_unix`.
- Policy: `Candidate`, `Decision` (with `as_str`) and `evaluate`.
- Scheduling and floor: `agree`, `next_sync_delay_ms`, `encode_floor`/`decode_floor`/`floor_should_persist` and `crc32_ieee`.
- Constants: `SNTP_PORT`, `SNTP_PACKET_LEN`, `NTP_UNIX_OFFSET`, `MAX_RTT_MS`, `MAX_AHEAD_OF_FLOOR_S`, `MAX_UNQUORATE_STEP_S`, `AGREEMENT_WINDOW_MS`, `FLOOR_SLACK_S`, `FLOOR_PERSIST_STEP_S`, `FLOOR_RECORD_LEN`, `RESYNC_INTERVAL_MS`, `FIRST_RETRY_MS` and `FIRST_SYNC_DELAY_MS`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/time_policy.rs"]
mod kernel_time_policy;

mod time_policy_tests {
    use super::kernel_time_policy::*;

    const FLOOR: u64 = 1_790_640_000; // 2026-09-29T00:00:00Z
    const NONCE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn reply(li_vn_mode: u8, stratum: u8, origin: [u8; 8], secs: u32, frac: u32) -> [u8; 48] {
        let mut p = [0u8; 48];
        p[0] = li_vn_mode;
        p[1] = stratum;
        p[24..32].copy_from_slice(&origin);
        p[40..44].copy_from_slice(&secs.to_be_bytes());
        p[44..48].copy_from_slice(&frac.to_be_bytes());
        p
    }

    #[test]
    fn request_is_v4_client_with_nonce_in_transmit() {
        let r = sntp_request(NONCE);
        assert_eq!(r[0], 0x23); // LI=0 VN=4 Mode=3
        assert_eq!(&r[40..48], &NONCE);
        assert!(r[1..40].iter().all(|&b| b == 0));
    }

    #[test]
    fn good_reply_parses() {
        let r = reply(0x24, 2, NONCE, 4_145_768_430, 0x8000_0000);
        assert_eq!(
            sntp_parse_reply(&r, &NONCE),
            Ok(SntpReply { stratum: 2, transmit_secs: 4_145_768_430, transmit_frac: 0x8000_0000 })
        );
    }

    #[test]
    fn hostile_replies_rejected() {
        assert_eq!(sntp_parse_reply(&[0u8; 47], &NONCE), Err(SntpReject::Short));
        assert_eq!(sntp_parse_reply(&reply(0x24, 2, [9; 8], 1, 0), &NONCE), Err(SntpReject::OriginMismatch));
        assert_eq!(sntp_parse_reply(&reply(0x25, 2, NONCE, 1, 0), &NONCE), Err(SntpReject::NotServerMode));
        assert_eq!(sntp_parse_reply(&reply(0x23, 2, NONCE, 1, 0), &NONCE), Err(SntpReject::NotServerMode));
        assert_eq!(sntp_parse_reply(&reply(0xE4, 0, NONCE, 1, 0), &NONCE), Err(SntpReject::KissOfDeath));
        assert_eq!(sntp_parse_reply(&reply(0xE4, 2, NONCE, 1, 0), &NONCE), Err(SntpReject::Unsynchronized));
        assert_eq!(sntp_parse_reply(&reply(0x24, 16, NONCE, 1, 0), &NONCE), Err(SntpReject::BadStratum));
        assert_eq!(sntp_parse_reply(&reply(0x14, 2, NONCE, 1, 0), &NONCE), Err(SntpReject::BadVersion));
        assert_eq!(sntp_parse_reply(&reply(0x24, 2, NONCE, 0, 0), &NONCE), Err(SntpReject::ZeroTransmit));
    }

    #[test]
    fn era_resolution_across_2036() {
        assert_eq!(ntp_seconds_to_unix(4_145_768_430, FLOOR), Some(1_936_779_630));
        // 2037-01-01T00:00:00Z: NTP seconds wrapped to 28_402_304 (era 1).
        assert_eq!(ntp_seconds_to_unix(28_402_304, FLOOR), Some(2_114_380_800));
        // The rollover instant itself.
        assert_eq!(ntp_seconds_to_unix(0, FLOOR), Some(2_085_978_496));
        // Pre-floor values inside the half-era stay in era 0 (policy rejects them).
        assert_eq!(ntp_seconds_to_unix(3_124_137_600, FLOOR), Some(915_148_800));
    }

    #[test]
    fn sample_adds_half_rtt_and_fraction() {
        let r = SntpReply { stratum: 2, transmit_secs: 4_145_768_430, transmit_frac: 0x8000_0000 };
        assert_eq!(sample_unix_ms(&r, FLOOR, 40), Some(1_936_779_630_000 + 500 + 20));
    }

    #[test]
    fn policy_bounds_and_quorum() {
        let t = 1_936_779_630u64;
        let ntp1 = |secs: u64| Candidate { unix_secs: secs, source: TimeQuality::Ntp, agreeing: 1, required_quorum: 2 };
        assert_eq!(evaluate(&ntp1(FLOOR - 1), None, FLOOR), Decision::BelowFloor);
        assert_eq!(evaluate(&ntp1(FLOOR + MAX_AHEAD_OF_FLOOR_S + 1), None, FLOOR), Decision::TooFarAhead);
        assert_eq!(evaluate(&ntp1(t), None, FLOOR), Decision::NeedsQuorum);
        assert_eq!(evaluate(&Candidate { agreeing: 2, ..ntp1(t) }, None, FLOOR), Decision::Accept);
        assert_eq!(evaluate(&ntp1(t), Some((t - 600, TimeQuality::Rtc)), FLOOR), Decision::Accept);
        assert_eq!(evaluate(&ntp1(t), Some((t - 2 * 86_400, TimeQuality::Ntp)), FLOOR), Decision::NeedsQuorum);
        assert_eq!(evaluate(&Candidate { required_quorum: 1, ..ntp1(t) }, None, FLOOR), Decision::Accept);
        let rtc = Candidate { unix_secs: t, source: TimeQuality::Rtc, agreeing: 1, required_quorum: 1 };
        assert_eq!(evaluate(&rtc, None, FLOOR), Decision::Accept);
        assert_eq!(evaluate(&rtc, Some((t, TimeQuality::Ntp)), FLOOR), Decision::RtcNotAuthoritative);
        let man = Candidate { unix_secs: FLOOR - 10, source: TimeQuality::Manual, agreeing: 1, required_quorum: 1 };
        assert_eq!(evaluate(&man, None, FLOOR), Decision::BelowFloor);
        assert_eq!(
            evaluate(&Candidate { unix_secs: t, ..man }, Some((t - 5 * 86_400, TimeQuality::Ntp)), FLOOR),
            Decision::Accept
        );
        assert_eq!(evaluate(&Candidate { source: TimeQuality::Unset, ..man }, None, FLOOR), Decision::InvalidSource);
        assert_eq!(Decision::BelowFloor.as_str(), "below-floor");
    }

    #[test]
    fn agreement_picks_largest_cluster_median() {
        assert_eq!(agree(&[]), None);
        assert_eq!(agree(&[5_000]), Some((5_000, 1)));
        assert_eq!(agree(&[10_000, 10_900, 11_500, 900_000]), Some((10_900, 3)));
        // One liar cannot outvote two honest servers.
        assert_eq!(agree(&[10_000, 10_400, 99_999_999]).map(|(_, n)| n), Some(2));
    }

    #[test]
    fn backoff_sequence() {
        assert_eq!(next_sync_delay_ms(0), 3_600_000);
        assert_eq!(next_sync_delay_ms(1), 60_000);
        assert_eq!(next_sync_delay_ms(2), 120_000);
        assert_eq!(next_sync_delay_ms(6), 1_920_000);
        assert_eq!(next_sync_delay_ms(7), 3_600_000);
        assert_eq!(next_sync_delay_ms(u32::MAX), 3_600_000);
    }

    #[test]
    fn stamp_packs_quality_and_seconds() {
        assert_eq!(pack_stamp(None, TimeQuality::Ntp), 0);
        assert_eq!(pack_stamp(Some(5), TimeQuality::Unset), 0);
        let s = pack_stamp(Some(1_936_779_630), TimeQuality::Rtc);
        assert_eq!(s >> 56, 1);
        assert_eq!(unpack_stamp(s), (Some(1_936_779_630), TimeQuality::Rtc));
        assert_eq!(unpack_stamp(0), (None, TimeQuality::Unset));
        assert_eq!(unpack_stamp(0xFF00_0000_0000_0001), (None, TimeQuality::Unset));
    }

    #[test]
    fn floor_record_round_trip_and_corruption() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        let rec = encode_floor(1_936_779_630);
        assert_eq!(decode_floor(&rec), Some(1_936_779_630));
        let mut bad = rec;
        bad[6] ^= 1;
        assert_eq!(decode_floor(&bad), None);
        assert_eq!(decode_floor(&rec[..15]), None);
        let mut magic = rec;
        magic[0] = b'X';
        assert_eq!(decode_floor(&magic), None);
        assert!(floor_should_persist(1_000_000, 1_003_600));
        assert!(!floor_should_persist(1_000_000, 1_003_599));
    }
}
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_policy`. Expected: `error[E0583]: file not found for module `kernel_time_policy``.

- [ ] **Step 3: Implement `src/kernel/time_policy.rs`.**

```rust
//! Pure time-trust policy for the kernel wall clock (UCF TIME-001).
//!
//! Everything that decides *whether* a time value may be believed lives here
//! so it can be exhaustively host-tested (tests/kernel_unit_tests.rs
//! `time_policy_tests`): the quality flag, the SNTP wire format and its
//! validation, NTP era disambiguation, the floor/step/quorum decision,
//! multi-source agreement, resync backoff and the persisted-floor record.
//! No kernel imports.
//!
//! Gap review 2026-09-29 (networking-15, platform-boot-time-power-v03/-v04):
//! the old ntp.rs accepted the first reply from anyone whose seconds fell in
//! 2020..2050, could not check the origin timestamp, rejected every post-2036
//! value and claimed "rejects jumps > 1 day" without implementing it.

const SECS_PER_DAY: u64 = 86_400;

/// How the current wall-clock value was obtained.  Recorded with every audit
/// entry and security-log line so an auditor can tell trusted time from a
/// battery-backed guess or an operator entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TimeQuality {
    Unset = 0,
    Rtc = 1,
    Ntp = 2,
    Manual = 3,
}

impl TimeQuality {
    pub const fn as_str(self) -> &'static str {
        match self {
            TimeQuality::Unset => "unset",
            TimeQuality::Rtc => "rtc",
            TimeQuality::Ntp => "ntp",
            TimeQuality::Manual => "manual",
        }
    }
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => TimeQuality::Rtc,
            2 => TimeQuality::Ntp,
            3 => TimeQuality::Manual,
            _ => TimeQuality::Unset,
        }
    }
    pub const fn is_set(self) -> bool {
        !matches!(self, TimeQuality::Unset)
    }
}

// ── Packed wall stamp (audit chain v2) ──────────────────────────────────────
/// Bits 0..56 = Unix seconds, bits 56..64 = `TimeQuality`.  0 = unset.
pub const STAMP_SECS_MASK: u64 = (1u64 << 56) - 1;

pub const fn pack_stamp(unix_secs: Option<u64>, q: TimeQuality) -> u64 {
    match unix_secs {
        Some(s) if q.is_set() => ((q as u64) << 56) | (s & STAMP_SECS_MASK),
        _ => 0,
    }
}

pub const fn unpack_stamp(stamp: u64) -> (Option<u64>, TimeQuality) {
    let q = TimeQuality::from_u8((stamp >> 56) as u8);
    if q.is_set() {
        (Some(stamp & STAMP_SECS_MASK), q)
    } else {
        (None, TimeQuality::Unset)
    }
}

// ── SNTP wire format (RFC 4330 §4-§5) ───────────────────────────────────────
pub const SNTP_PORT: u16 = 123;
pub const SNTP_PACKET_LEN: usize = 48;
/// Seconds from 1900-01-01 (NTP era 0) to 1970-01-01.
pub const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
/// Replies slower than this are discarded: half the RTT is the worst-case
/// asymmetric-path error SNTP cannot detect.
pub const MAX_RTT_MS: u64 = 2_000;

/// Client request (LI=0, VN=4, Mode=3).  The transmit timestamp carries a
/// random nonce; the server echoes it as the originate timestamp, which is
/// the only anti-spoofing check plain SNTP offers (RFC 4330 §5).
pub fn sntp_request(nonce: [u8; 8]) -> [u8; SNTP_PACKET_LEN] {
    let mut p = [0u8; SNTP_PACKET_LEN];
    p[0] = (4 << 3) | 3;
    p[40..48].copy_from_slice(&nonce);
    p
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SntpReject {
    Short,
    NotServerMode,
    BadVersion,
    KissOfDeath,
    BadStratum,
    Unsynchronized,
    OriginMismatch,
    ZeroTransmit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SntpReply {
    pub stratum: u8,
    pub transmit_secs: u32,
    pub transmit_frac: u32,
}

pub fn sntp_parse_reply(resp: &[u8], nonce: &[u8; 8]) -> Result<SntpReply, SntpReject> {
    if resp.len() < SNTP_PACKET_LEN {
        return Err(SntpReject::Short);
    }
    let li = resp[0] >> 6;
    let vn = (resp[0] >> 3) & 0x7;
    let mode = resp[0] & 0x7;
    let stratum = resp[1];
    if mode != 4 {
        return Err(SntpReject::NotServerMode);
    }
    if !(3..=4).contains(&vn) {
        return Err(SntpReject::BadVersion);
    }
    if stratum == 0 {
        return Err(SntpReject::KissOfDeath); // RFC 4330 §8
    }
    if stratum > 15 {
        return Err(SntpReject::BadStratum);
    }
    if li == 3 {
        return Err(SntpReject::Unsynchronized);
    }
    if resp[24..32] != nonce[..] {
        return Err(SntpReject::OriginMismatch);
    }
    let transmit_secs = u32::from_be_bytes([resp[40], resp[41], resp[42], resp[43]]);
    let transmit_frac = u32::from_be_bytes([resp[44], resp[45], resp[46], resp[47]]);
    if transmit_secs == 0 && transmit_frac == 0 {
        return Err(SntpReject::ZeroTransmit);
    }
    Ok(SntpReply { stratum, transmit_secs, transmit_frac })
}

/// RFC 4330 §3 / RFC 5905 §6: the 32-bit NTP seconds field repeats every
/// 2^32 s (era 0 ends 2036-02-07T06:28:16Z).  Pick the era that places the
/// value within ±2^31 s (~68 y) of `pivot_unix` (the trusted floor).
pub fn ntp_seconds_to_unix(ntp_secs: u32, pivot_unix: u64) -> Option<u64> {
    const ERA: u64 = 1 << 32;
    const HALF: u64 = 1 << 31;
    let pivot_ntp = pivot_unix.checked_add(NTP_UNIX_OFFSET)?;
    let mut cand = ((pivot_ntp >> 32) << 32) | ntp_secs as u64;
    if cand + HALF < pivot_ntp {
        cand += ERA;
    } else if cand > pivot_ntp + HALF && cand >= ERA {
        cand -= ERA;
    }
    cand.checked_sub(NTP_UNIX_OFFSET)
}

/// Unix ms the server transmit timestamp corresponds to on reply arrival:
/// T3 + RTT/2 (symmetric-path assumption, RFC 4330 §5).
pub fn sample_unix_ms(reply: &SntpReply, pivot_unix: u64, rtt_ms: u64) -> Option<u64> {
    let secs = ntp_seconds_to_unix(reply.transmit_secs, pivot_unix)?;
    let frac_ms = ((reply.transmit_frac as u64) * 1_000) >> 32;
    Some(secs.checked_mul(1_000)? + frac_ms + rtt_ms / 2)
}

// ── Plausibility / step / quorum ────────────────────────────────────────────
/// Nothing further than 20 years ahead of the floor is believable.
pub const MAX_AHEAD_OF_FLOOR_S: u64 = 631_152_000;
/// A single (unquorate) NTP source may slew an already-set clock by at most
/// one day; larger steps need agreement.
pub const MAX_UNQUORATE_STEP_S: u64 = SECS_PER_DAY;
/// Two samples agree when they are within this window.
pub const AGREEMENT_WINDOW_MS: u64 = 2_000;
/// The in-memory floor trails the last accepted NTP time by this slack so
/// ordinary jitter never trips `BelowFloor`.
pub const FLOOR_SLACK_S: u64 = SECS_PER_DAY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub unix_secs: u64,
    pub source: TimeQuality,
    /// Number of sources that agreed on this value (1 for RTC/manual).
    pub agreeing: u8,
    /// `min(2, configured servers)` for NTP; 1 for RTC/manual.
    pub required_quorum: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Decision {
    Accept = 0,
    BelowFloor = 1,
    TooFarAhead = 2,
    NeedsQuorum = 3,
    RtcNotAuthoritative = 4,
    InvalidSource = 5,
}

impl Decision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::BelowFloor => "below-floor",
            Decision::TooFarAhead => "too-far-ahead",
            Decision::NeedsQuorum => "needs-quorum",
            Decision::RtcNotAuthoritative => "rtc-not-authoritative",
            Decision::InvalidSource => "invalid-source",
        }
    }
}

/// Decide whether `c` may become the wall clock, given the current clock
/// (`Some((unix_secs, quality))`, or `None` when unset) and the floor.
pub fn evaluate(c: &Candidate, current: Option<(u64, TimeQuality)>, floor_unix: u64) -> Decision {
    if !c.source.is_set() {
        return Decision::InvalidSource;
    }
    if c.unix_secs < floor_unix {
        return Decision::BelowFloor;
    }
    if c.unix_secs > floor_unix.saturating_add(MAX_AHEAD_OF_FLOOR_S) {
        return Decision::TooFarAhead;
    }
    match c.source {
        // The RTC only seeds an unset clock at boot; it never overrides NTP.
        TimeQuality::Rtc => {
            if current.is_some() {
                Decision::RtcNotAuthoritative
            } else {
                Decision::Accept
            }
        }
        TimeQuality::Ntp => {
            if c.agreeing >= c.required_quorum.max(1) {
                return Decision::Accept;
            }
            match current {
                Some((now, _)) if now.abs_diff(c.unix_secs) <= MAX_UNQUORATE_STEP_S => Decision::Accept,
                _ => Decision::NeedsQuorum,
            }
        }
        // Operator-attested (audited); floor and 20-year bounds still apply.
        TimeQuality::Manual => Decision::Accept,
        TimeQuality::Unset => Decision::InvalidSource,
    }
}

const MAX_SAMPLES: usize = 8;

/// Largest set of samples within `AGREEMENT_WINDOW_MS` of one member;
/// returns (median of that set, its size).  Ties keep the first cluster.
pub fn agree(samples_ms: &[u64]) -> Option<(u64, u8)> {
    let mut best: Option<(u64, u8)> = None;
    for &center in samples_ms.iter().take(MAX_SAMPLES) {
        let mut members = [0u64; MAX_SAMPLES];
        let mut n = 0usize;
        for &s in samples_ms.iter().take(MAX_SAMPLES) {
            if s.abs_diff(center) <= AGREEMENT_WINDOW_MS {
                members[n] = s;
                n += 1;
            }
        }
        members[..n].sort_unstable();
        let cand = (members[n / 2], n as u8);
        if best.map_or(true, |(_, c)| cand.1 > c) {
            best = Some(cand);
        }
    }
    best
}

// ── Resync scheduling ───────────────────────────────────────────────────────
pub const RESYNC_INTERVAL_MS: u64 = 3_600_000;
pub const FIRST_RETRY_MS: u64 = 60_000;
/// First automatic sync is deferred this long after boot so DHCP/DNS settle
/// and an operator (or test harness) can issue `time auto off` first.
pub const FIRST_SYNC_DELAY_MS: u64 = 60_000;

pub fn next_sync_delay_ms(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return RESYNC_INTERVAL_MS;
    }
    let shift = (consecutive_failures - 1).min(6);
    (FIRST_RETRY_MS << shift).min(RESYNC_INTERVAL_MS)
}

// ── Persisted floor record ──────────────────────────────────────────────────
// Layout: "NXTF" | unix_secs u64 LE | CRC-32/IEEE of the first 12 bytes.
// The CRC detects corruption only; EFS2 data integrity (and therefore
// tamper-resistance of this file) is the EFS2 workstream's (storage-fs-ota-v02).
pub const FLOOR_RECORD_LEN: usize = 16;
/// Rewrite the floor file only when it would advance by ≥ 1 h (flash wear).
pub const FLOOR_PERSIST_STEP_S: u64 = 3_600;
const FLOOR_MAGIC: [u8; 4] = *b"NXTF";

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn encode_floor(unix_secs: u64) -> [u8; FLOOR_RECORD_LEN] {
    let mut r = [0u8; FLOOR_RECORD_LEN];
    r[..4].copy_from_slice(&FLOOR_MAGIC);
    r[4..12].copy_from_slice(&unix_secs.to_le_bytes());
    let c = crc32_ieee(&r[..12]);
    r[12..16].copy_from_slice(&c.to_le_bytes());
    r
}

pub fn decode_floor(rec: &[u8]) -> Option<u64> {
    if rec.len() != FLOOR_RECORD_LEN || rec[..4] != FLOOR_MAGIC[..] {
        return None;
    }
    let c = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);
    if crc32_ieee(&rec[..12]) != c {
        return None;
    }
    let mut v = [0u8; 8];
    v.copy_from_slice(&rec[4..12]);
    Some(u64::from_le_bytes(v))
}

pub fn floor_should_persist(persisted: u64, new_floor: u64) -> bool {
    new_floor >= persisted.saturating_add(FLOOR_PERSIST_STEP_S)
}
```

  Add the shim inside `mod kernel { .. }` next to the `time_civil` one:

```rust
    pub mod time_policy {
        pub use super::super::kernel_time_policy::*;
    }
```

- [ ] **Step 4: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_policy`. Expected: `test result: ok. 10 passed`.
- [ ] **Step 5: Bare-metal check.** Run `cargo check --target aarch64-unknown-none --no-default-features`. Expected: `Finished`.
- [ ] **Step 6: Commit.**

```bash
git add src/kernel/time_policy.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(time): pure SNTP validation, era, floor and quorum policy (TIME-001)

Origin-nonce check, KoD/LI/mode/version validation, RFC 5905 era pivot
(post-2036), floor + 20y window, 1-day unquorate step limit, >=2-source
agreement, backoff and a CRC-checked floor record (networking-15,
platform-boot-time-power-v03/-v04).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: Wall clock, contract C-TIME (`wallclock.rs`) and the build-epoch floor

**Files:**
- Create: `src/kernel/wallclock.rs`
- Modify: `build.rs` (insert after the `NEXUSAI_BUILD_GIT` emission, currently line 1262)
- Modify: `src/kernel/mod.rs` (`pub mod wallclock;`)
- Modify: `tests/kernel_unit_tests.rs` (mount + shim + tests)

**Interfaces:** Consumes `time_civil::{iso8601_utc, hl7_dtm_utc}`, `time_policy::{TimeQuality, pack_stamp}` and `crate::arch::aarch64::{counter_value, counter_frequency_hz, save_and_disable_interrupts, restore_daif}`. Produces the C-TIME surface exactly as listed in "Contracts".

- [ ] **Step 1: Write the failing tests.** Append:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/wallclock.rs"]
mod kernel_wallclock;

mod wallclock_tests {
    use super::kernel_time_policy::unpack_stamp;
    use super::kernel_wallclock::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        super::PROCESS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn anchor_extrapolates_and_saturates() {
        let a = Anchor { unix_ms: 1_000, mono_ms: 500, quality: TimeQuality::Ntp };
        assert_eq!(a.unix_ms_at(1_500), 2_000);
        assert_eq!(a.unix_ms_at(400), 1_000); // never before the anchor
    }

    #[test]
    fn unset_until_installed_then_tracks_quality() {
        let _g = lock();
        reset_for_tests();
        assert_eq!(now_unix_secs(), None);
        assert_eq!(quality(), TimeQuality::Unset);
        assert_eq!(audit_stamp(), 0);
        assert_eq!(iso8601_now(), None);
        assert_eq!(install(1_936_779_630_000, TimeQuality::Ntp), None);
        assert!(now_unix_secs().unwrap() >= 1_936_779_630);
        assert_eq!(quality(), TimeQuality::Ntp);
        let (secs, q) = unpack_stamp(audit_stamp());
        assert_eq!(q, TimeQuality::Ntp);
        assert!(secs.unwrap() >= 1_936_779_630);
        let prev = install(1_936_779_700_000, TimeQuality::Manual).unwrap();
        assert_eq!(prev.quality, TimeQuality::Ntp);
        reset_for_tests();
    }

    #[test]
    fn monotonic_does_not_step_with_wall_clock() {
        let _g = lock();
        reset_for_tests();
        let m1 = monotonic_ms();
        install(4_000_000_000_000, TimeQuality::Manual);
        install(1_800_000_000_000, TimeQuality::Ntp); // backward step
        let m2 = monotonic_ms();
        assert!(m2 >= m1);
        let now = now_unix_ms().unwrap();
        assert!(now >= 1_800_000_000_000 && now < 4_000_000_000_000);
        reset_for_tests();
    }

    #[test]
    fn readers_never_observe_torn_anchor() {
        let _g = lock();
        reset_for_tests();
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    // even unix_ms ⇔ Ntp, odd unix_ms ⇔ Manual
                    if n % 2 == 0 {
                        install_at(2_000_000_000_000 + n * 2, 0, TimeQuality::Ntp);
                    } else {
                        install_at(2_000_000_000_000 + n * 2 + 1, 0, TimeQuality::Manual);
                    }
                    n += 1;
                }
            })
        };
        for _ in 0..200_000 {
            if let Some(a) = anchor() {
                assert_eq!(a.unix_ms % 2 == 1, a.quality == TimeQuality::Manual, "torn anchor {a:?}");
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        reset_for_tests();
    }

    #[test]
    fn floor_starts_at_build_epoch_and_only_rises() {
        let _g = lock();
        reset_for_tests();
        assert!(BUILD_FLOOR_UNIX >= 1_767_225_600 && BUILD_FLOOR_UNIX < 2_421_792_000);
        assert_eq!(floor_unix(), BUILD_FLOOR_UNIX);
        raise_floor(BUILD_FLOOR_UNIX + 100);
        raise_floor(BUILD_FLOOR_UNIX);
        assert_eq!(floor_unix(), BUILD_FLOOR_UNIX + 100);
        reset_for_tests();
        assert_eq!(floor_unix(), BUILD_FLOOR_UNIX);
    }
}
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin wallclock`. Expected: `error[E0583]: file not found for module `kernel_wallclock``.

- [ ] **Step 3: Emit the build epoch.** In `build.rs`, directly after `println!("cargo:rustc-env=NEXUSAI_BUILD_GIT={build_id}");`, add:

```rust
    // ── Wall-clock floor (UCF TIME-001) ─────────────────────────────────────
    // The commit time of HEAD is the earliest instant this image can
    // legitimately observe; kernel::wallclock::BUILD_FLOOR_UNIX rejects any
    // RTC/NTP/manual value before it (gap review platform-boot-time-power-v03:
    // the old 2020..2050 window let a spoofed first sync pick any date).
    // SOURCE_DATE_EPOCH wins for reproducible builds.
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build_epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.parse::<u64>().is_ok())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["log", "-1", "--format=%ct"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| s.parse::<u64>().is_ok())
        })
        .unwrap_or_else(|| "1790640000".to_string());
    println!("cargo:rustc-env=NEXUSAI_BUILD_EPOCH={build_epoch}");
```

- [ ] **Step 4: Implement `src/kernel/wallclock.rs`.**

```rust
//! Kernel wall clock — contract C-TIME (UCF TIME-001).
//!
//! One anchor ("Unix ms X was true at monotonic ms Y, obtained via quality
//! Q") extrapolated with the AArch64 generic timer.  Readers are lock-free
//! (seqlock); the only writer is kernel::time_service.  While the quality is
//! `Unset` every calendar accessor returns `None` — the kernel never invents a
//! date (gap review 2026-09-29: HL7 MSH-7, audit, TOTP and cloud signing all
//! consumed an event counter or a hard-coded 2026-01-01 as time).
//!
//! Elapsed-time controls (session idle/absolute, MFA lockout, step-up TTL,
//! rate buckets) must use `monotonic_ms`/`monotonic_secs`, which never step
//! when the wall clock is corrected.  Host-mounted by tests/kernel_unit_tests.rs.

use core::sync::atomic::{fence, AtomicU32, AtomicU64, AtomicU8, Ordering};

pub use crate::kernel::time_civil::{hl7_dtm_utc, iso8601_utc};
pub use crate::kernel::time_policy::TimeQuality;

const FALLBACK_BUILD_FLOOR_UNIX: u64 = 1_790_640_000; // 2026-09-29T00:00:00Z

const fn parse_decimal(s: Option<&str>, fallback: u64) -> u64 {
    let Some(s) = s else { return fallback };
    let b = s.as_bytes();
    if b.is_empty() {
        return fallback;
    }
    let mut i = 0;
    let mut v: u64 = 0;
    while i < b.len() {
        let c = b[i];
        if c < b'0' || c > b'9' {
            return fallback;
        }
        v = match v.checked_mul(10) {
            Some(x) => match x.checked_add((c - b'0') as u64) {
                Some(y) => y,
                None => return fallback,
            },
            None => return fallback,
        };
        i += 1;
    }
    v
}

/// Commit time of the build (build.rs `NEXUSAI_BUILD_EPOCH`): no RTC, NTP or
/// operator value earlier than this is ever accepted.
pub const BUILD_FLOOR_UNIX: u64 =
    parse_decimal(option_env!("NEXUSAI_BUILD_EPOCH"), FALLBACK_BUILD_FLOOR_UNIX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub unix_ms: u64,
    pub mono_ms: u64,
    pub quality: TimeQuality,
}

impl Anchor {
    /// Wall time at monotonic instant `mono_ms` (never earlier than the anchor).
    pub fn unix_ms_at(&self, mono_ms: u64) -> u64 {
        self.unix_ms.saturating_add(mono_ms.saturating_sub(self.mono_ms))
    }
}

static SEQ: AtomicU32 = AtomicU32::new(0);
static ANCHOR_UNIX_MS: AtomicU64 = AtomicU64::new(0);
static ANCHOR_MONO_MS: AtomicU64 = AtomicU64::new(0);
static ANCHOR_QUALITY: AtomicU8 = AtomicU8::new(TimeQuality::Unset as u8);
static FLOOR_UNIX: AtomicU64 = AtomicU64::new(BUILD_FLOOR_UNIX);
/// Bounded so an IRQ-context reader that interrupted a writer on the same
/// core cannot spin forever; it reports "unset" instead (conservative).
const READ_RETRIES: u32 = 64;

/// Milliseconds on the generic timer (CNTVCT).  Monotonic within a boot.
pub fn monotonic_ms() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return 0;
    }
    let c = crate::arch::aarch64::counter_value();
    ((c as u128 * 1_000) / f as u128) as u64
}

pub fn monotonic_secs() -> u64 {
    monotonic_ms() / 1_000
}

pub fn anchor() -> Option<Anchor> {
    for _ in 0..READ_RETRIES {
        let s1 = SEQ.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let unix_ms = ANCHOR_UNIX_MS.load(Ordering::Relaxed);
        let mono_ms = ANCHOR_MONO_MS.load(Ordering::Relaxed);
        let quality = TimeQuality::from_u8(ANCHOR_QUALITY.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        if SEQ.load(Ordering::Relaxed) == s1 {
            return if quality.is_set() {
                Some(Anchor { unix_ms, mono_ms, quality })
            } else {
                None
            };
        }
    }
    None
}

pub fn now_unix_ms() -> Option<u64> {
    anchor().map(|a| a.unix_ms_at(monotonic_ms()))
}

pub fn now_unix_secs() -> Option<u64> {
    now_unix_ms().map(|ms| ms / 1_000)
}

pub fn quality() -> TimeQuality {
    anchor().map_or(TimeQuality::Unset, |a| a.quality)
}

/// Packed (quality, Unix seconds) for the audit chain; 0 while unset.
pub fn audit_stamp() -> u64 {
    match anchor() {
        Some(a) => crate::kernel::time_policy::pack_stamp(
            Some(a.unix_ms_at(monotonic_ms()) / 1_000),
            a.quality,
        ),
        None => 0,
    }
}

pub fn floor_unix() -> u64 {
    FLOOR_UNIX.load(Ordering::Acquire)
}

/// Raise (never lower) the earliest acceptable wall time.
pub fn raise_floor(unix_secs: u64) {
    FLOOR_UNIX.fetch_max(unix_secs, Ordering::AcqRel);
}

/// Install a new anchor: `unix_ms` is true now.  Only kernel::time_service
/// calls this, after time_policy::evaluate accepted the value.
pub fn install(unix_ms: u64, quality: TimeQuality) -> Option<Anchor> {
    install_at(unix_ms, monotonic_ms(), quality)
}

/// Install an anchor measured at monotonic instant `mono_ms`.  IRQs are
/// masked across the write so an interrupt handler on this core can never
/// observe (and spin on) a half-written anchor.
pub fn install_at(unix_ms: u64, mono_ms: u64, quality: TimeQuality) -> Option<Anchor> {
    let prev = anchor();
    let daif = crate::arch::aarch64::save_and_disable_interrupts();
    let s = SEQ.load(Ordering::Relaxed);
    SEQ.store(s.wrapping_add(1), Ordering::Relaxed);
    fence(Ordering::Release);
    ANCHOR_UNIX_MS.store(unix_ms, Ordering::Relaxed);
    ANCHOR_MONO_MS.store(mono_ms, Ordering::Relaxed);
    ANCHOR_QUALITY.store(quality as u8, Ordering::Relaxed);
    SEQ.store(s.wrapping_add(2), Ordering::Release);
    crate::arch::aarch64::restore_daif(daif);
    prev
}

pub fn iso8601_now() -> Option<[u8; 20]> {
    now_unix_secs().map(iso8601_utc)
}

pub fn hl7_dtm_now() -> Option<[u8; 19]> {
    now_unix_secs().map(hl7_dtm_utc)
}

#[cfg(test)]
pub fn reset_for_tests() {
    install_at(0, 0, TimeQuality::Unset);
    FLOOR_UNIX.store(BUILD_FLOOR_UNIX, Ordering::Release);
}
```

  Add the shim inside `mod kernel { .. }`:

```rust
    pub mod wallclock {
        pub use super::super::kernel_wallclock::*;
    }
```

- [ ] **Step 5: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin wallclock`. Expected: `test result: ok. 5 passed`.
- [ ] **Step 6: Bare-metal checks.** Run `cargo check --target aarch64-unknown-none --no-default-features` and `cargo check --target aarch64-unknown-none`. Expected: both `Finished`.
- [ ] **Step 7: Commit.**

```bash
git add src/kernel/wallclock.rs src/kernel/mod.rs build.rs tests/kernel_unit_tests.rs
git commit -m "feat(time): seqlocked kernel wall clock with quality flag and build floor (C-TIME)

wallclock::now_unix_secs() is None while unset; monotonic_ms() never steps;
BUILD_FLOOR_UNIX from the HEAD commit time (platform-boot-time-power-01).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: RTC drivers: PL031 (QEMU) and HYM8563 (Orange Pi 5B)

**Files:**
- Create: `src/drivers/rtc_pl031.rs`, `src/drivers/rtc_hym8563_regs.rs`, `src/drivers/rtc_hym8563.rs`
- Modify: `src/drivers/mod.rs`. Extend the `i2c_rk3588` gate (currently lines 79-84) and add three module declarations.
- Modify: `Cargo.toml`. Add a feature after `soc-rk3588 = []` (line 75) and add `"rtc-hym8563"` to `board-orangepi-5b` (line 219).
- Modify: `tests/kernel_unit_tests.rs` (mounts + tests)

**Interfaces:** Consumes `time_civil::{Civil, civil_from_unix, unix_from_civil, weekday}` and the existing `cru_rk3588::{enable_i2c, enable_i2c6m3_pins}` and `i2c_rk3588::I2cBus::{new, init, read_reg, write_reg, recover}`. Produces:

- `rtc_pl031::{PL031_BASE, id_matches, probe, read_unix, write_unix}`
- `rtc_hym8563_regs::{I2C_BUS, I2C_ADDR, REG_CTL1, CTL1_STOP, REG_SEC, SEC_VL, Hym8563Error, decode, encode}`
- `rtc_hym8563::{read_unix, write_unix}`

- [ ] **Step 1: Write the failing tests.** Append:

```rust
#[allow(dead_code)]
#[path = "../src/drivers/rtc_hym8563_regs.rs"]
mod drivers_rtc_hym8563_regs;
#[allow(dead_code)]
#[path = "../src/drivers/rtc_pl031.rs"]
mod drivers_rtc_pl031;

mod rtc_driver_tests {
    use super::drivers_rtc_hym8563_regs::*;

    #[test]
    fn hym8563_encode_matches_linux_layout() {
        // 2031-05-17T10:20:30Z (Saturday): SEC MIN HOUR DAY WDAY MONTH YEAR, BCD
        assert_eq!(encode(1_936_779_630), Ok([0x30, 0x20, 0x10, 0x17, 0x06, 0x05, 0x31]));
    }

    #[test]
    fn hym8563_decode_round_trip() {
        for t in [946_684_800u64, 951_782_400, 1_936_779_630, 4_102_444_799] {
            assert_eq!(decode(&encode(t).unwrap()), Ok(t), "t={t}");
        }
    }

    #[test]
    fn hym8563_rejects_integrity_loss_and_garbage() {
        let mut r = encode(1_936_779_630).unwrap();
        r[0] |= SEC_VL;
        assert_eq!(decode(&r), Err(Hym8563Error::IntegrityLost));
        assert_eq!(decode(&[0xFF; 7]), Err(Hym8563Error::IntegrityLost)); // floating bus
        assert_eq!(decode(&[0x7F, 0, 0, 1, 0, 1, 0]), Err(Hym8563Error::BadBcd));
        assert_eq!(decode(&[0x00, 0x00, 0x00, 0x29, 0x00, 0x02, 0x26]), Err(Hym8563Error::BadDate)); // 2026-02-29
        assert_eq!(decode(&[0x00, 0x60, 0x00, 0x01, 0x00, 0x01, 0x26]), Err(Hym8563Error::BadDate)); // minute 60
        assert_eq!(decode(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x26]), Err(Hym8563Error::BadDate)); // day 0
    }

    #[test]
    fn hym8563_range_is_2000_to_2099() {
        assert_eq!(encode(946_684_799), Err(Hym8563Error::OutOfRange)); // 1999-12-31T23:59:59Z
        assert_eq!(encode(4_102_444_800), Err(Hym8563Error::OutOfRange)); // 2100-01-01T00:00:00Z
    }

    #[test]
    fn pl031_primecell_id() {
        use super::drivers_rtc_pl031::id_matches;
        assert!(id_matches(&[0x31, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1])); // QEMU (rev 1)
        assert!(id_matches(&[0x31, 0x10, 0x04, 0x00, 0x0d, 0xf0, 0x05, 0xb1])); // ARM rev 0
        assert!(!id_matches(&[0x05, 0x18, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1])); // SP805
        assert!(!id_matches(&[0; 8]));
    }
}
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rtc_driver`. Expected: `error[E0583]: file not found for module `drivers_rtc_hym8563_regs``.

- [ ] **Step 3: Implement `src/drivers/rtc_hym8563_regs.rs`.**

```rust
//! HYM8563 real-time-clock register codec (pure; UCF TIME-001).
//!
//! Part: Haoyu HYM8563 (PCF8563-compatible) at 7-bit address 0x51 on I2C6 of
//! the Orange Pi 5B — `.state/tmp/rk3588s-orangepi-5b.dts:3691-3700`
//! (`rtc@51 { compatible = "haoyu,hym8563"; reg = <0x51>; }` under
//! i2c@fec80000); mainline source arch/arm64/boot/dts/rockchip/
//! rk3588s-orangepi-5.dtsi.  Register map and semantics from Linux
//! drivers/rtc/rtc-hym8563.c: 7 bytes from SEC (0x02) with auto-increment;
//! SEC bit 7 = VL (clock integrity not guaranteed, e.g. after battery loss);
//! year register holds 00-99 = 2000-2099 (Linux ignores the century bit).
//! board-verify: first silicon read is TIME-B1 in the gap-time-service plan.

use crate::kernel::time_civil::{civil_from_unix, unix_from_civil, weekday, Civil};

pub const I2C_BUS: u8 = 6;
pub const I2C_ADDR: u8 = 0x51;
pub const REG_CTL1: u8 = 0x00;
pub const CTL1_STOP: u8 = 1 << 5;
pub const REG_SEC: u8 = 0x02;
pub const SEC_VL: u8 = 1 << 7;
const SEC_MASK: u8 = 0x7F;
const MIN_MASK: u8 = 0x7F;
const HOUR_MASK: u8 = 0x3F;
const DAY_MASK: u8 = 0x3F;
const MONTH_MASK: u8 = 0x1F;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hym8563Error {
    /// I2C NAK/timeout talking to 0x51.
    Bus,
    /// VL bit set: the oscillator stopped (battery absent/flat) — the value
    /// is not a time.
    IntegrityLost,
    BadBcd,
    BadDate,
    /// Outside 2000-01-01 .. 2099-12-31 (register range).
    OutOfRange,
}

fn bcd(v: u8) -> Result<u8, Hym8563Error> {
    let (hi, lo) = (v >> 4, v & 0x0F);
    if hi > 9 || lo > 9 {
        Err(Hym8563Error::BadBcd)
    } else {
        Ok(hi * 10 + lo)
    }
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

/// Decode SEC..YEAR (7 registers) into Unix seconds.
pub fn decode(r: &[u8; 7]) -> Result<u64, Hym8563Error> {
    if r[0] & SEC_VL != 0 {
        return Err(Hym8563Error::IntegrityLost);
    }
    let c = Civil {
        second: bcd(r[0] & SEC_MASK)?,
        minute: bcd(r[1] & MIN_MASK)?,
        hour: bcd(r[2] & HOUR_MASK)?,
        day: bcd(r[3] & DAY_MASK)?,
        month: bcd(r[5] & MONTH_MASK)?,
        year: 2000 + bcd(r[6])? as u32,
    };
    unix_from_civil(&c).ok_or(Hym8563Error::BadDate)
}

/// Encode Unix seconds into SEC..YEAR.  SEC is written with VL = 0, which
/// clears the integrity-lost flag (same as Linux set_time).
pub fn encode(unix: u64) -> Result<[u8; 7], Hym8563Error> {
    let c = civil_from_unix(unix);
    if c.year < 2000 || c.year > 2099 {
        return Err(Hym8563Error::OutOfRange);
    }
    Ok([
        to_bcd(c.second),
        to_bcd(c.minute),
        to_bcd(c.hour),
        to_bcd(c.day),
        weekday(unix),
        to_bcd(c.month),
        to_bcd((c.year - 2000) as u8),
    ])
}
```

- [ ] **Step 4: Implement `src/drivers/rtc_hym8563.rs`.**

```rust
//! HYM8563 RTC transport on the Orange Pi 5B (feature `rtc-hym8563`,
//! UCF TIME-001).  Shares I2C6 with the ES8388 codec (0x10); bring-up reuses
//! the silicon-proven i2c6m3 mux + CRU gate path (audio_es8388.rs
//! `bus_bringup`, 2026-07-12).  board-verify: TIME-B1..B5.

use crate::drivers::rtc_hym8563_regs::{self as regs, Hym8563Error};
use crate::drivers::{cru_rk3588, i2c_rk3588::I2cBus};

fn bus() -> Result<I2cBus, Hym8563Error> {
    cru_rk3588::enable_i2c(regs::I2C_BUS); // pclk+clk gates (idempotent)
    cru_rk3588::enable_i2c6m3_pins(); // GPIO4_B0/B1 → i2c6 func 9 (idempotent)
    let i2c = I2cBus::new(regs::I2C_BUS).map_err(|_| Hym8563Error::Bus)?;
    i2c.init();
    Ok(i2c)
}

pub fn read_unix() -> Result<u64, Hym8563Error> {
    let i2c = bus()?;
    let mut r = [0u8; 7];
    if i2c.read_reg(regs::I2C_ADDR, regs::REG_SEC, &mut r).is_err() {
        i2c.recover();
        return Err(Hym8563Error::Bus);
    }
    regs::decode(&r)
}

pub fn write_unix(unix: u64) -> Result<(), Hym8563Error> {
    let r = regs::encode(unix)?;
    let i2c = bus()?;
    // rtc-hym8563.c set_time: hold the divider chain (CTL1.STOP) while the
    // seven time registers are written so no carry lands mid-write.
    let res = i2c
        .write_reg(regs::I2C_ADDR, regs::REG_CTL1, &[regs::CTL1_STOP])
        .and_then(|_| i2c.write_reg(regs::I2C_ADDR, regs::REG_SEC, &r))
        .and_then(|_| i2c.write_reg(regs::I2C_ADDR, regs::REG_CTL1, &[0]));
    if res.is_err() {
        let _ = i2c.write_reg(regs::I2C_ADDR, regs::REG_CTL1, &[0]);
        i2c.recover();
        return Err(Hym8563Error::Bus);
    }
    Ok(())
}
```

- [ ] **Step 5: Implement `src/drivers/rtc_pl031.rs`.**

```rust
//! ARM PL031 RTC on the QEMU `virt` machine (UCF TIME-001).
//!
//! Base = QEMU hw/arm/virt.c memmap[VIRT_RTC] = 0x0901_0000 (vendored
//! qemu/hw/arm/virt.c:190); registers and PrimeCell IDs from
//! qemu/hw/rtc/pl031.c:29-41 and ARM DDI 0224.  RTCDR is a free-running u32
//! Unix-seconds counter (QEMU seeds it from `-rtc base=`).
//!
//! NOTE for FAULT (2026-09-29): power.rs's SP805_BASE (0x0901_0000) is this
//! PL031 — QEMU virt has no SP805.  Arming "SP805" there writes RTCLR
//! (offset 0x08 = SP805 CONTROL) and re-loads the RTC.

pub const PL031_BASE: usize = 0x0901_0000;
const RTCDR: usize = 0x000;
const RTCLR: usize = 0x008;
const RTCCR: usize = 0x00C;
const ID_BASE: usize = 0xFE0;

/// PeriphID0..3 + PCellID0..3.  PeriphID2's high nibble is the revision
/// (QEMU reports 1, ARM silicon 0), so only its low (designer) nibble is
/// compared.
pub fn id_matches(id: &[u8; 8]) -> bool {
    id[0] == 0x31
        && id[1] == 0x10
        && (id[2] & 0x0F) == 0x04
        && id[3] == 0x00
        && id[4..8] == [0x0d, 0xf0, 0x05, 0xb1]
}

fn read32(off: usize) -> u32 {
    // SAFETY: PL031_BASE lies in the identity-mapped QEMU GiB-0 device region
    // (vm.rs L2_LOW_DEVICE); this module is compiled only for QEMU virt.
    unsafe { ((PL031_BASE + off) as *const u32).read_volatile() }
}

fn write32(off: usize, v: u32) {
    // SAFETY: as read32.
    unsafe { ((PL031_BASE + off) as *mut u32).write_volatile(v) }
}

pub fn probe() -> bool {
    let mut id = [0u8; 8];
    for (i, b) in id.iter_mut().enumerate() {
        *b = (read32(ID_BASE + i * 4) & 0xFF) as u8;
    }
    id_matches(&id)
}

/// Current RTC seconds, or `None` when the counter is not running.
pub fn read_unix() -> Option<u64> {
    if read32(RTCCR) & 1 == 0 {
        return None;
    }
    Some(read32(RTCDR) as u64)
}

/// Load a new value; `false` when it does not fit the 32-bit counter.
pub fn write_unix(unix: u64) -> bool {
    if unix > u32::MAX as u64 {
        return false;
    }
    write32(RTCLR, unix as u32);
    true
}
```

- [ ] **Step 6: Declare the modules and gates.**

  In `src/drivers/mod.rs`, change the `i2c_rk3588` gate to:

```rust
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station",
    feature = "rtc-hym8563"
))]
pub mod i2c_rk3588;
```

  Then add, next to `pub mod rk806;`:

```rust
/// QEMU virt PL031 RTC (UCF TIME-001) — every non-board build.
#[cfg(not(any(
    feature = "soc-rk3588",
    feature = "board-raspberry-pi",
    feature = "board-ti-am62x",
    feature = "board-arduino-ventuno-q"
)))]
pub mod rtc_pl031;
/// Orange Pi 5B HYM8563 RTC on I2C6 (UCF TIME-001).
#[cfg(feature = "rtc-hym8563")]
pub mod rtc_hym8563;
#[cfg(feature = "rtc-hym8563")]
pub mod rtc_hym8563_regs;
```

  In `Cargo.toml`, after `soc-rk3588 = []`:

```toml
# HYM8563 RTC on I2C6 @0x51 (Orange Pi 5B DT rtc@51; UCF TIME-001 trusted
# time source — ISO 27001 A.8.17, HIPAA 164.312(b)).  Seeds the wall clock at
# boot and receives NTP write-back.
rtc-hym8563 = ["soc-rk3588"]
```

  Append `"rtc-hym8563"` to the `board-orangepi-5b = [...]` list.

- [ ] **Step 7: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rtc_driver`. Expected: `test result: ok. 5 passed`.
- [ ] **Step 8: Bare-metal checks.** Run all three: `cargo check --target aarch64-unknown-none --no-default-features`, `cargo check --target aarch64-unknown-none`, `cargo check --target aarch64-unknown-none --features board-orangepi-5b`. Expected: all `Finished`. If `enable_i2c6m3_pins` turns out to be cfg-gated inside `cru_rk3588.rs`, extend its gate with `feature = "rtc-hym8563"` in the same way.
- [ ] **Step 9: Commit.**

```bash
git add src/drivers/rtc_pl031.rs src/drivers/rtc_hym8563_regs.rs src/drivers/rtc_hym8563.rs src/drivers/mod.rs Cargo.toml tests/kernel_unit_tests.rs
git commit -m "feat(rtc): PL031 (QEMU virt) and HYM8563 (Orange Pi 5B I2C6@0x51) drivers

Pure HYM8563 codec rejects VL/garbage/out-of-range; transport reuses the
silicon-proven i2c6m3 bring-up; new feature rtc-hym8563 in board-orangepi-5b
(drivers-hardware-v03, board-support-14). HYM8563 path is board-verify.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 5: Re-point cloud signing and the UI clocks; delete the fabricated epoch

**Files:**
- Modify: `src/kernel/https_client.rs`. Replace the "Wall-clock time" block, currently 1675-1760: `WALL_EPOCH`, `set_wall_epoch`, `utc_datetime`, `unix_to_datetime`.
- Modify: `src/kernel/cloud_storage.rs` (enum 52-63; call sites 442, 457, 573, 588, 767, 782)
- Modify: `src/kernel/screensaver.rs` (`draw_clock`, 376-450)
- Modify: `src/drivers/vga.rs` (3209-3217)
- Modify: `tests/kernel_unit_tests.rs` (guard test module)

**Interfaces:** Consumes `wallclock::{now_unix_secs, install, iso8601_now, BUILD_FLOOR_UNIX, TimeQuality}` and `time_civil::{sigv4_datetime, iso8601_utc}`. Produces `https_client::utc_datetime() -> Option<([u8; 8], [u8; 16])>` and `CloudError::ClockUnset`. `https_client::set_wall_epoch(u64)` becomes an interim shim; Task 6 deletes it.

- [ ] **Step 1: Write the failing guard test.** Append:

```rust
// Source-scan guards (UCF TIME-001): time consumers must read the kernel wall
// clock, never an event counter or a fabricated epoch.  Same technique as the
// vm.rs/memory.rs scans above.
mod time_consumer_guard_tests {
    const HTTPS_CLIENT_RS: &str = include_str!("../src/kernel/https_client.rs");
    const SCREENSAVER_RS: &str = include_str!("../src/kernel/screensaver.rs");
    const CLOUD_RS: &str = include_str!("../src/kernel/cloud_storage.rs");

    #[test]
    fn no_fabricated_wall_epoch() {
        assert!(!HTTPS_CLIENT_RS.contains("1_767_225_600"), "fake 2026-01-01 epoch is back");
        assert!(HTTPS_CLIENT_RS.contains("wallclock::now_unix_secs"));
        assert!(CLOUD_RS.contains("CloudError::ClockUnset"));
        // screensaver must slice HH:MM:SS from the ISO string, not the date digits
        assert!(!SCREENSAVER_RS.contains("buf[0] = time[0]"));
        assert!(SCREENSAVER_RS.contains("TIME NOT SET"));
    }
}
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `FAILED ... fake 2026-01-01 epoch is back`.

- [ ] **Step 3: Replace the https_client block.** Remove everything from `// ── Wall-clock time ──` through the end of `fn unix_to_datetime` and insert:

```rust
// ── Wall-clock time ───────────────────────────────────────────────────────────
// Calendar time comes from the kernel wall clock (kernel::wallclock, UCF
// TIME-001).  The former hard-coded 2026-01-01 base epoch is gone (gap review
// 2026-09-29, platform-boot-time-power-v02): it signed S3/GCS requests with a
// date wrong by days-to-years, and after an NTP sync it double-counted uptime
// (base = sync time, plus *total* uptime).  Signing with a fabricated date is
// worse than refusing to sign.

/// Interim shim kept only until ntp.rs is rewritten onto time_service
/// (same plan, Task 6 deletes it).  Records `unix_secs` as true *now*.
pub fn set_wall_epoch(unix_secs: u64) {
    crate::kernel::wallclock::install(
        unix_secs.saturating_mul(1_000),
        crate::kernel::wallclock::TimeQuality::Ntp,
    );
}

/// (date "YYYYMMDD", datetime "YYYYMMDDTHHmmssZ") for SigV4/GCS signing, or
/// `None` while the wall clock is unset.
pub fn utc_datetime() -> Option<([u8; 8], [u8; 16])> {
    crate::kernel::wallclock::now_unix_secs().map(crate::kernel::time_civil::sigv4_datetime)
}
```

- [ ] **Step 4: Update cloud_storage.** Add this variant to `pub enum CloudError`:

```rust
    /// The kernel wall clock is unset (UCF TIME-001).  SigV4/GCS signatures
    /// embed the request time and providers reject skew (S3
    /// RequestTimeTooSkewed, 15 min), so the request is refused locally
    /// instead of being signed with a fabricated date.
    ClockUnset,
```

  At each of the six call sites, append `.ok_or(CloudError::ClockUnset)?`. For example, `let (_, dt_arr) = https_client::utc_datetime();` becomes `let (_, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;`, and `let (date_arr, dt_arr) = https_client::utc_datetime();` becomes `let (date_arr, dt_arr) = https_client::utc_datetime().ok_or(CloudError::ClockUnset)?;`.

- [ ] **Step 5: Fix the screensaver clock.** In `draw_clock`, replace `let (date, time) = super::https_client::utc_datetime();` and the `buf` construction with:

```rust
    // Wall clock (UCF TIME-001).  The previous code sliced HH:MM:SS out of
    // "YYYYMMDDTHHmmssZ" at [0..6] — i.e. rendered year/month digits as the
    // time — and showed a fabricated 2026-01-01 when unsynced
    // (platform-boot-time-power-v02).  Unset now says so.
    let iso = crate::kernel::wallclock::iso8601_now();
    let mut buf = *b"--:--:--";
    if let Some(ref i) = iso {
        buf.copy_from_slice(&i[11..19]);
    }
    let time_str = core::str::from_utf8(&buf).unwrap_or("--:--:--");
```

  Then replace the whole `// Date line beneath` `date_buf` block, down to and including `let date_str = ...unwrap_or("2026-01-01");`, with:

```rust
    // Date line beneath
    let date_str: &str = match iso {
        Some(ref i) => core::str::from_utf8(&i[0..10]).unwrap_or("TIME NOT SET"),
        None => "TIME NOT SET",
    };
```

- [ ] **Step 6: Fix the VGA banner year.** In `src/drivers/vga.rs`, replace `let (date, _) = crate::kernel::https_client::utc_datetime();` with:

```rust
    // Copyright year: wall clock when set, else the build year — never the
    // old fabricated 2026-01-01 (UCF TIME-001).
    let date = crate::kernel::time_civil::iso8601_utc(
        crate::kernel::wallclock::now_unix_secs()
            .unwrap_or(crate::kernel::wallclock::BUILD_FLOOR_UNIX),
    );
```

  The following `label[pos] = date[0..3]` lines stay as they are: the first four ISO bytes are the year.

- [ ] **Step 7: Run the guard and the bare-metal checks.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `ok. 1 passed`. Then run `cargo check --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --features board-orangepi-5b`. Expected: `Finished`.
- [ ] **Step 8: Commit.**

```bash
git add src/kernel/https_client.rs src/kernel/cloud_storage.rs src/kernel/screensaver.rs src/drivers/vga.rs tests/kernel_unit_tests.rs
git commit -m "fix(time): refuse cloud signing and show 'not set' instead of a fake 2026 epoch

Drops WALL_EPOCH; utc_datetime() is Option from the wall clock; fixes the
screensaver slicing year digits as HH:MM:SS and the post-sync uptime double
count (platform-boot-time-power-v02).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: SNTP transport rewrite and the time service (boot seed, sync, floor, manual set, poll)

**Files:**
- Rewrite: `src/kernel/ntp.rs` (all 451 lines)
- Create: `src/kernel/time_service.rs`
- Modify: `src/kernel/dns.rs` (`poll_udp_response`, 1402-1500)
- Modify: `src/kernel/https_client.rs` (delete the interim `set_wall_epoch`)
- Modify: `src/kernel/audit.rs` (add `AuditAction::TimeSet = 29` + `as_str`)
- Modify: `src/kernel/python.rs` (the 7757-7786 action match gains `TimeSet => 29`)
- Modify: `src/kernel/mod.rs` (`pub mod time_service;`)
- Modify: `src/main.rs`. Add the boot seed just before `kernel::logging::init();` (currently 2546) and add `time_service::poll()` after `kernel::dhcp::poll();` in `task_service_io` (currently 554).
- Modify: `src/kernel/agent_control.rs` (comment at 1322-1326)
- Modify: `tests/kernel_unit_tests.rs` (guard extension)

**Interfaces:**

- Consumes C-TIME (Task 3), `time_policy::*` (Task 2), `rtc_*` (Task 4), and the existing `dns::{resolve, send_udp_packet}`, `rng::getrandom`, `fs::{read_file_path, create_dir_path, delete_path, create_file_path}`, `crypto::crc32`, `audit::audit_log`, `logging::log_security` and `net::is_up`.
- Produces from `ntp.rs`: `MAX_SERVERS`, `NtpSample`, `QueryOutcome`, `ServerRef`, `ServerSource`, `ServerSet`, `query_server`, `query_configured`, `configured_servers`, `describe_servers`, `set_server_override`, `clear_server_override`, `set_dhcp_servers`, and `SyncFailureReason` (+`NoQuorum`, `Implausible`, `Busy`, `code`, `from_code`). The compatibility shims `sync_time`, `sync_time_detailed`, `current_time_secs`, `current_time_string`, `nexusai_ntp_current_secs` and `diagnose_ntp_readiness` are kept.
- Produces from `time_service.rs`: `RtcKind`, `RtcError`, `BootTimeReport`, `SyncReport`, `TimeStatus`, `init_boot`, `boot_report_line`, `sync_now`, `set_manual`, `poll`, `status`, `rtc_kind`, `rtc_read_now`, `set_auto_sync`, `auto_sync` and `iso`.
- Produces from `dns.rs`: `poll_udp_response_from`.

- [ ] **Step 1: Write the failing guard test.** Extend `time_consumer_guard_tests`:

```rust
    const NTP_RS: &str = include_str!("../src/kernel/ntp.rs");
    const DNS_RS: &str = include_str!("../src/kernel/dns.rs");

    #[test]
    fn sntp_transport_uses_policy_and_exact_source() {
        assert!(!NTP_RS.contains("LAST_SYNC_SECONDS"), "ntp.rs must not keep its own clock");
        assert!(!NTP_RS.contains("2_524_608_000"), "2020..2050 window replaced by the floor policy");
        assert!(NTP_RS.contains("time_policy::sntp_parse_reply"));
        assert!(NTP_RS.contains("dns::poll_udp_response_from"));
        assert!(DNS_RS.contains("pub fn poll_udp_response_from"));
        assert!(!HTTPS_CLIENT_RS.contains("pub fn set_wall_epoch"), "interim shim must be gone");
    }
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `FAILED ... ntp.rs must not keep its own clock`.

- [ ] **Step 3: Add exact-source UDP waiting in `dns.rs`.** Rename the body of `pub fn poll_udp_response(...)` to `fn poll_udp_response_inner(src_port: u16, expected_ip: [u8; 4], expected_remote_port: u16, slirp_relaxed: bool, buf: &mut [u8], timeout_loops: u32) -> Option<usize>`. Inside it:
  - Replace the `if src_ip != expected_ns_ip && !(guest_on_slirp && slirp_src)` test with `let slirp_ok = slirp_relaxed && guest_on_slirp && slirp_src;` followed by `if src_ip != expected_ip && !slirp_ok {`.
  - Replace `if src_udp_port != DNS_PORT && !(guest_on_slirp && slirp_src && src_udp_port != 0)` with `if src_udp_port != expected_remote_port && !(slirp_ok && src_udp_port != 0) {`.
  - Add the two public wrappers:

```rust
/// DNS reply wait (source port 53, SLiRP 10.0.2.2/.3 proxy relaxations).
pub fn poll_udp_response(
    src_port: u16,
    expected_ns_ip: [u8; 4],
    buf: &mut [u8],
    timeout_loops: u32,
) -> Option<usize> {
    poll_udp_response_inner(src_port, expected_ns_ip, DNS_PORT, true, buf, timeout_loops)
}

/// Wait for a UDP datagram to `src_port` from exactly `remote_ip:remote_port`.
/// No SLiRP relaxation.  Added for SNTP (UCF TIME-001): the DNS-only variant
/// dropped every reply whose source port was not 53, so real NTP replies
/// (source port 123) never arrived outside QEMU (gap review 2026-09-29).
/// The spin wait itself is SVC's to make deadline-based (networking-17).
pub fn poll_udp_response_from(
    src_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    buf: &mut [u8],
    timeout_loops: u32,
) -> Option<usize> {
    poll_udp_response_inner(src_port, remote_ip, remote_port, false, buf, timeout_loops)
}
```

- [ ] **Step 4: Add the audit action.** In `src/kernel/audit.rs`, add after `MfaLockout = 28,`:

```rust
    /// Wall-clock set, stepped or rejected (UCF TIME-001, ISO 27001 A.8.17).
    /// `data_hash` = CRC32 of the new Unix seconds (accepted) or the
    /// `time_policy::Decision` code (rejected).
    TimeSet = 29,
```

  Add `Self::TimeSet => "TIME_SET",` to `as_str`. In `src/kernel/python.rs`, add `crate::kernel::audit::AuditAction::TimeSet => 29,` to the export match (after `MfaLockout => 28,`).

- [ ] **Step 5: Rewrite `src/kernel/ntp.rs`.**

```rust
//! SNTP client transport (RFC 4330) for the kernel time service (UCF TIME-001).
//!
//! This module only moves packets.  It sends a request whose transmit
//! timestamp is a random 64-bit nonce, waits for the reply from the exact
//! server address and port, measures the round trip on the monotonic clock
//! and hands a validated sample to kernel::time_service, which owns the
//! trust decision (floor, era, >=2-source agreement, step limit —
//! time_policy.rs) and the only write to the wall clock.
//!
//! History (gap review 2026-09-29, networking-15, platform-boot-time-power-
//! v03/-v04): the previous revision accepted the first reply from any source
//! whose seconds fell in 2020..2050, echoed uptime as its transmit timestamp
//! (so the RFC 4330 §5 origin check was impossible), returned None for every
//! post-2036 era-1 value, kept its own u32 clock, and its replies went
//! through dns::poll_udp_response, which drops any source port other than 53
//! — real NTP replies never arrived outside QEMU SLiRP.  Its header claimed
//! "rejects jumps > 1 day, monotonic checks" that did not exist.
//!
//! Residual risk: SNTP is unauthenticated (no NTS, RFC 8915).  Compensating
//! controls and the decision record: docs/architecture/time-service.md.

use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::kernel::{dns, logging, net, time_policy, wallclock};

pub const MAX_SERVERS: usize = 3;
/// Default public servers, resolved through dns.rs.  Keep in sync with the
/// NetPolicy pre-allow list in main.rs (EGRESS owns that list).
const DEFAULT_SERVERS: [&str; MAX_SERVERS] = ["pool.ntp.org", "time.google.com", "time.cloudflare.com"];
const NTP_TIMEOUT_LOOPS: u32 = 1_000_000;
const NTP_ATTEMPTS_PER_SERVER: usize = 2;

const VALID: u64 = 1 << 63;
/// Operator override (`time server ...`), RAM-only until C-SIGNEDCONF exists.
static OVERRIDE: [AtomicU64; MAX_SERVERS] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
/// DHCP option 42 servers, fed by the NET workstream via `set_dhcp_servers`.
static DHCP: [AtomicU64; MAX_SERVERS] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SyncFailureReason {
    NetworkDown = 1,
    DnsResolveFailed = 2,
    UdpSendFailed = 3,
    Timeout = 4,
    InvalidServerResponse = 5,
    NoQuorum = 6,
    Implausible = 7,
    Busy = 8,
}

impl SyncFailureReason {
    fn severity(self) -> u8 {
        match self {
            SyncFailureReason::NetworkDown => 5,
            SyncFailureReason::Timeout => 4,
            SyncFailureReason::UdpSendFailed => 3,
            SyncFailureReason::DnsResolveFailed => 2,
            SyncFailureReason::InvalidServerResponse
            | SyncFailureReason::NoQuorum
            | SyncFailureReason::Implausible => 1,
            SyncFailureReason::Busy => 0,
        }
    }

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            1 => SyncFailureReason::NetworkDown,
            2 => SyncFailureReason::DnsResolveFailed,
            3 => SyncFailureReason::UdpSendFailed,
            4 => SyncFailureReason::Timeout,
            5 => SyncFailureReason::InvalidServerResponse,
            6 => SyncFailureReason::NoQuorum,
            7 => SyncFailureReason::Implausible,
            8 => SyncFailureReason::Busy,
            _ => return None,
        })
    }

    pub fn as_message(self) -> &'static str {
        match self {
            SyncFailureReason::NetworkDown => "network is down",
            SyncFailureReason::DnsResolveFailed => "DNS resolution failed for NTP servers",
            SyncFailureReason::UdpSendFailed => "failed to send UDP NTP request",
            SyncFailureReason::Timeout => "NTP request timed out",
            SyncFailureReason::InvalidServerResponse => {
                "NTP server responded with invalid/unsynchronized data"
            }
            SyncFailureReason::NoQuorum => "NTP servers did not agree (need 2 matching sources)",
            SyncFailureReason::Implausible => {
                "NTP time outside the trusted window (below floor or too far ahead)"
            }
            SyncFailureReason::Busy => "time sync already in progress",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NtpSample {
    /// Server time (T3 + RTT/2) in Unix ms at monotonic instant `mono_ms`.
    pub unix_ms: u64,
    pub mono_ms: u64,
    pub rtt_ms: u64,
    pub stratum: u8,
    pub server_ip: [u8; 4],
    pub port: u16,
}

impl NtpSample {
    pub const EMPTY: Self = Self { unix_ms: 0, mono_ms: 0, rtt_ms: 0, stratum: 0, server_ip: [0; 4], port: 0 };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueryOutcome {
    pub configured: usize,
    pub answered: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerRef {
    Addr([u8; 4], u16),
    Host(&'static str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerSource {
    Operator,
    Dhcp,
    Default,
}

#[derive(Clone, Copy, Debug)]
pub struct ServerSet {
    pub source: ServerSource,
    pub count: usize,
    pub refs: [ServerRef; MAX_SERVERS],
}

fn store_list(slots: &[AtomicU64; MAX_SERVERS], list: &[([u8; 4], u16)]) {
    for (i, slot) in slots.iter().enumerate() {
        let v = list.get(i).map_or(0, |&(ip, port)| {
            VALID | ((port as u64) << 32) | u32::from_be_bytes(ip) as u64
        });
        slot.store(v, Ordering::Release);
    }
}

fn load_list(slots: &[AtomicU64; MAX_SERVERS], out: &mut [ServerRef; MAX_SERVERS]) -> usize {
    let mut n = 0;
    for slot in slots {
        let v = slot.load(Ordering::Acquire);
        if v & VALID != 0 {
            out[n] = ServerRef::Addr(((v & 0xFFFF_FFFF) as u32).to_be_bytes(), ((v >> 32) & 0xFFFF) as u16);
            n += 1;
        }
    }
    n
}

/// Operator-selected servers (RAM-only).  Refuses empty, >3, 0.0.0.0 or port 0.
pub fn set_server_override(servers: &[([u8; 4], u16)]) -> bool {
    if servers.is_empty()
        || servers.len() > MAX_SERVERS
        || servers.iter().any(|&(ip, port)| ip == [0; 4] || port == 0)
    {
        return false;
    }
    store_list(&OVERRIDE, servers);
    true
}

pub fn clear_server_override() {
    store_list(&OVERRIDE, &[]);
}

/// DHCP option 42 (RFC 2132 §8.3) servers, port 123.  Called by NET.
pub fn set_dhcp_servers(ips: &[[u8; 4]]) {
    let mut list = [([0u8; 4], 0u16); MAX_SERVERS];
    let mut n = 0;
    for ip in ips.iter().filter(|ip| **ip != [0; 4]).take(MAX_SERVERS) {
        list[n] = (*ip, time_policy::SNTP_PORT);
        n += 1;
    }
    store_list(&DHCP, &list[..n]);
}

/// Precedence: operator override > DHCP option 42 > public defaults.
pub fn configured_servers() -> ServerSet {
    let mut refs = [ServerRef::Host(DEFAULT_SERVERS[0]); MAX_SERVERS];
    let n = load_list(&OVERRIDE, &mut refs);
    if n > 0 {
        return ServerSet { source: ServerSource::Operator, count: n, refs };
    }
    let n = load_list(&DHCP, &mut refs);
    if n > 0 {
        return ServerSet { source: ServerSource::Dhcp, count: n, refs };
    }
    for (dst, h) in refs.iter_mut().zip(DEFAULT_SERVERS.iter()) {
        *dst = ServerRef::Host(*h);
    }
    ServerSet { source: ServerSource::Default, count: MAX_SERVERS, refs }
}

pub fn describe_servers() -> String {
    let set = configured_servers();
    let mut s = String::new();
    for (i, r) in set.refs[..set.count].iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        match *r {
            ServerRef::Host(h) => s.push_str(h),
            ServerRef::Addr(ip, port) => {
                let _ = write!(s, "{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port);
            }
        }
    }
    s
}

/// Query one server.  `pivot_unix` (the trusted floor or current time)
/// resolves the NTP era.
pub fn query_server(ip: [u8; 4], port: u16, pivot_unix: u64) -> Result<NtpSample, SyncFailureReason> {
    let mut last = SyncFailureReason::Timeout;
    for attempt in 0..NTP_ATTEMPTS_PER_SERVER {
        let mut nonce = [0u8; 8];
        crate::kernel::rng::getrandom(&mut nonce);
        let req = time_policy::sntp_request(nonce);
        let src_port = 49152u16.wrapping_add(
            ((crate::arch::aarch64::counter_value() as u16) ^ (attempt as u16 * 37)) & 0x3fff,
        );
        let t1 = wallclock::monotonic_ms();
        if !dns::send_udp_packet(src_port, ip, port, &req) {
            last = SyncFailureReason::UdpSendFailed;
            continue;
        }
        let mut resp = [0u8; time_policy::SNTP_PACKET_LEN];
        let Some(len) = dns::poll_udp_response_from(src_port, ip, port, &mut resp, NTP_TIMEOUT_LOOPS) else {
            last = SyncFailureReason::Timeout;
            continue;
        };
        let t4 = wallclock::monotonic_ms();
        let rtt_ms = t4.saturating_sub(t1);
        if rtt_ms > time_policy::MAX_RTT_MS {
            last = SyncFailureReason::Timeout;
            continue;
        }
        let reply = match time_policy::sntp_parse_reply(&resp[..len], &nonce) {
            Ok(r) => r,
            Err(_) => {
                last = SyncFailureReason::InvalidServerResponse;
                continue;
            }
        };
        let Some(unix_ms) = time_policy::sample_unix_ms(&reply, pivot_unix, rtt_ms) else {
            last = SyncFailureReason::InvalidServerResponse;
            continue;
        };
        logging::log_network(
            0,
            "ntp-client",
            "receive",
            "sntp",
            logging::LogOutcome::Success,
            &alloc::format!("stratum={} rtt_ms={}", reply.stratum, rtt_ms),
        );
        return Ok(NtpSample { unix_ms, mono_ms: t4, rtt_ms, stratum: reply.stratum, server_ip: ip, port });
    }
    Err(last)
}

/// Query every configured server; fills `out[..answered]`.
pub fn query_configured(
    pivot_unix: u64,
    out: &mut [NtpSample; MAX_SERVERS],
) -> Result<QueryOutcome, SyncFailureReason> {
    if !net::is_up() {
        return Err(SyncFailureReason::NetworkDown);
    }
    let set = configured_servers();
    let mut answered = 0;
    let mut worst: Option<SyncFailureReason> = None;
    for r in &set.refs[..set.count] {
        let res = match *r {
            ServerRef::Addr(ip, port) => query_server(ip, port, pivot_unix),
            ServerRef::Host(h) => match dns::resolve(h) {
                Some(ip) => query_server(ip, time_policy::SNTP_PORT, pivot_unix),
                None => Err(SyncFailureReason::DnsResolveFailed),
            },
        };
        match res {
            Ok(s) => {
                out[answered] = s;
                answered += 1;
            }
            Err(e) => {
                if worst.map_or(true, |w| e.severity() > w.severity()) {
                    worst = Some(e);
                }
            }
        }
    }
    if answered == 0 {
        return Err(worst.unwrap_or(SyncFailureReason::Timeout));
    }
    Ok(QueryOutcome { configured: set.count, answered })
}

// ── Compatibility surface (CLI, Python, agent job) ──────────────────────────

pub fn sync_time() -> bool {
    sync_time_detailed().is_ok()
}

pub fn sync_time_detailed() -> Result<(), SyncFailureReason> {
    crate::kernel::time_service::sync_now().map(|_| ())
}

/// Unix seconds, or 0 while the wall clock is unset (C ABI below; u32 is
/// fine until 2106).  New code should use kernel::wallclock directly.
pub fn current_time_secs() -> u32 {
    wallclock::now_unix_secs().map_or(0, |s| s.min(u32::MAX as u64) as u32)
}

#[no_mangle]
pub extern "C" fn nexusai_ntp_current_secs() -> u32 {
    current_time_secs()
}

pub fn current_time_string() -> String {
    match wallclock::iso8601_now() {
        Some(b) => String::from(core::str::from_utf8(&b).unwrap_or("unsynchronized")),
        None => String::from("unsynchronized"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NtpDiagnostic {
    pub network_up: bool,
    pub link_configured: bool,
    pub dns_resolvable: bool,
    pub udp_sendable: bool,
}

impl NtpDiagnostic {
    pub fn is_ready(&self) -> bool {
        self.network_up && self.link_configured && self.dns_resolvable && self.udp_sendable
    }
}

/// Preflight for `time diag` (unchanged semantics; first default server).
pub fn diagnose_ntp_readiness() -> NtpDiagnostic {
    let network_up = net::is_up();
    let link_configured = network_up && net::our_ip() != [0, 0, 0, 0] && net::our_mac() != [0, 0, 0, 0, 0, 0];
    let resolved = if link_configured { dns::resolve(DEFAULT_SERVERS[0]) } else { None };
    let udp_sendable = match resolved {
        Some(ip) => {
            let src_port = 49152u16.wrapping_add((crate::arch::aarch64::counter_value() as u16) & 0x3fff);
            dns::send_udp_packet(src_port, ip, time_policy::SNTP_PORT, &[0u8; 48])
        }
        None => false,
    };
    NtpDiagnostic { network_up, link_configured, dns_resolvable: resolved.is_some(), udp_sendable }
}
```

- [ ] **Step 6: Create `src/kernel/time_service.rs`.**

```rust
//! Kernel time service — the only writer of kernel::wallclock (UCF TIME-001).
//!
//!   boot   → adopt the persisted floor, seed from the board RTC (HYM8563 on
//!            the Orange Pi 5B, PL031 on QEMU virt), audited;
//!   sync   → query the configured SNTP servers (ntp.rs), require agreement,
//!            apply time_policy::evaluate, install, write the RTC back and
//!            raise the persisted floor;
//!   manual → `time set <UTC> CONFIRM` (operator-attested, audited, never
//!            raises the floor);
//!   poll   → hourly resync, exponential backoff after failures, first
//!            attempt FIRST_SYNC_DELAY_MS after boot.
//! Every accepted step >1 s and every rejection emits AuditAction::TimeSet.
//! Gap review 2026-09-29: platform-boot-time-power-01/-v03, board-support-14,
//! drivers-hardware-v03, networking-15.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::logging::{self, LogOutcome};
use crate::kernel::ntp::{self, SyncFailureReason};
use crate::kernel::time_policy::{self, Candidate, Decision, TimeQuality};
use crate::kernel::{crypto, fs, time_civil, wallclock};

const FLOOR_DIR: &str = "/var/lib";
const FLOOR_PATH: &str = "/var/lib/time.floor";
const STEP_AUDIT_THRESHOLD_MS: i64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcKind {
    None,
    Pl031,
    Hym8563,
}

impl RtcKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RtcKind::None => "none",
            RtcKind::Pl031 => "pl031",
            RtcKind::Hym8563 => "hym8563",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcError {
    NotPresent,
    Bus,
    IntegrityLost,
    InvalidDate,
    OutOfRange,
}

impl RtcError {
    pub fn as_str(self) -> &'static str {
        match self {
            RtcError::NotPresent => "not-present",
            RtcError::Bus => "bus",
            RtcError::IntegrityLost => "integrity-lost",
            RtcError::InvalidDate => "invalid-date",
            RtcError::OutOfRange => "out-of-range",
        }
    }
    fn code(self) -> u8 {
        match self {
            RtcError::NotPresent => 2,
            RtcError::Bus => 3,
            RtcError::IntegrityLost => 4,
            RtcError::InvalidDate => 5,
            RtcError::OutOfRange => 6,
        }
    }
    fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            2 => RtcError::NotPresent,
            3 => RtcError::Bus,
            4 => RtcError::IntegrityLost,
            5 => RtcError::InvalidDate,
            6 => RtcError::OutOfRange,
            _ => return None,
        })
    }
}

#[cfg(feature = "rtc-hym8563")]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    use crate::drivers::rtc_hym8563;
    use crate::drivers::rtc_hym8563_regs::Hym8563Error;
    pub const KIND: RtcKind = RtcKind::Hym8563;
    fn map(e: Hym8563Error) -> RtcError {
        match e {
            Hym8563Error::Bus => RtcError::Bus,
            Hym8563Error::IntegrityLost => RtcError::IntegrityLost,
            Hym8563Error::BadBcd | Hym8563Error::BadDate => RtcError::InvalidDate,
            Hym8563Error::OutOfRange => RtcError::OutOfRange,
        }
    }
    pub fn read() -> Result<u64, RtcError> {
        rtc_hym8563::read_unix().map_err(map)
    }
    pub fn write(unix: u64) -> Result<(), RtcError> {
        rtc_hym8563::write_unix(unix).map_err(map)
    }
}

#[cfg(not(any(
    feature = "soc-rk3588",
    feature = "board-raspberry-pi",
    feature = "board-ti-am62x",
    feature = "board-arduino-ventuno-q"
)))]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    use crate::drivers::rtc_pl031;
    pub const KIND: RtcKind = RtcKind::Pl031;
    pub fn read() -> Result<u64, RtcError> {
        if !rtc_pl031::probe() {
            return Err(RtcError::NotPresent);
        }
        rtc_pl031::read_unix().ok_or(RtcError::NotPresent)
    }
    pub fn write(unix: u64) -> Result<(), RtcError> {
        if !rtc_pl031::probe() {
            return Err(RtcError::NotPresent);
        }
        if rtc_pl031::write_unix(unix) {
            Ok(())
        } else {
            Err(RtcError::OutOfRange)
        }
    }
}

#[cfg(all(
    not(feature = "rtc-hym8563"),
    any(
        feature = "soc-rk3588",
        feature = "board-raspberry-pi",
        feature = "board-ti-am62x",
        feature = "board-arduino-ventuno-q"
    )
))]
mod rtc_backend {
    use super::{RtcError, RtcKind};
    pub const KIND: RtcKind = RtcKind::None;
    pub fn read() -> Result<u64, RtcError> {
        Err(RtcError::NotPresent)
    }
    pub fn write(_unix: u64) -> Result<(), RtcError> {
        Err(RtcError::NotPresent)
    }
}

static RTC_STATUS: AtomicU8 = AtomicU8::new(0); // 0 not read, 1 ok, else RtcError::code
static RTC_LAST_VALUE: AtomicU64 = AtomicU64::new(0);
static PERSISTED_FLOOR: AtomicU64 = AtomicU64::new(0);
static NEXT_SYNC_DUE_MS: AtomicU64 = AtomicU64::new(time_policy::FIRST_SYNC_DELAY_MS);
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);
static LAST_SYNC_MONO_MS: AtomicU64 = AtomicU64::new(0); // 0 = never
static LAST_OFFSET_MS: AtomicI64 = AtomicI64::new(0);
static LAST_AGREEING: AtomicU8 = AtomicU8::new(0);
static LAST_REQUIRED: AtomicU8 = AtomicU8::new(0);
static LAST_RTT_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ERROR: AtomicU8 = AtomicU8::new(0);
static AUTO_SYNC: AtomicBool = AtomicBool::new(true);
static IN_SYNC: AtomicBool = AtomicBool::new(false);

pub fn iso(secs: u64) -> String {
    let b = time_civil::iso8601_utc(secs);
    String::from(core::str::from_utf8(&b).unwrap_or("?"))
}

pub fn rtc_kind() -> RtcKind {
    rtc_backend::KIND
}

fn read_rtc() -> Result<u64, RtcError> {
    let r = rtc_backend::read();
    match r {
        Ok(v) => {
            RTC_STATUS.store(1, Ordering::Relaxed);
            RTC_LAST_VALUE.store(v, Ordering::Relaxed);
        }
        Err(e) => RTC_STATUS.store(e.code(), Ordering::Relaxed),
    }
    r
}

/// `time rtc`: read the hardware clock now (does not change the wall clock).
pub fn rtc_read_now() -> Result<u64, RtcError> {
    read_rtc()
}

fn load_persisted_floor() -> Option<u64> {
    let mut buf = [0u8; 32];
    match fs::read_file_path(FLOOR_PATH, &mut buf) {
        Ok(n) if n == time_policy::FLOOR_RECORD_LEN => time_policy::decode_floor(&buf[..n]),
        _ => None,
    }
}

fn maybe_persist_floor(accepted_secs: u64) {
    let new_floor = accepted_secs.saturating_sub(time_policy::FLOOR_SLACK_S);
    wallclock::raise_floor(new_floor);
    if !time_policy::floor_should_persist(PERSISTED_FLOOR.load(Ordering::Acquire), new_floor) {
        return;
    }
    let rec = time_policy::encode_floor(new_floor);
    let _ = fs::create_dir_path(FLOOR_DIR);
    let _ = fs::delete_path(FLOOR_PATH); // EFS2 has no truncate
    if fs::create_file_path(FLOOR_PATH, &rec).is_ok() {
        PERSISTED_FLOOR.store(new_floor, Ordering::Release);
    }
}

fn audit_step(prev_unix_ms: Option<u64>, source: TimeQuality, new_unix_ms: u64) {
    let offset = prev_unix_ms.map(|p| new_unix_ms as i64 - p as i64);
    if let Some(o) = offset {
        if o.abs() < STEP_AUDIT_THRESHOLD_MS {
            return;
        }
    }
    let secs = new_unix_ms / 1_000;
    audit_log(0, AuditAction::TimeSet, "wall_clock", AuditResult::Success, crypto::crc32(&secs.to_le_bytes()));
    let step = match offset {
        Some(o) => format!("{}", o),
        None => String::from("initial"),
    };
    logging::log_security(
        0,
        "time",
        "set",
        "wall_clock",
        LogOutcome::Success,
        &format!("source={} now={} step_ms={}", source.as_str(), iso(secs), step),
    );
}

fn audit_reject(source: TimeQuality, d: Decision) {
    audit_log(0, AuditAction::TimeSet, "wall_clock_rejected", AuditResult::Denied, d as u32);
    logging::log_security(
        0,
        "time",
        "reject",
        "wall_clock",
        LogOutcome::Denied,
        &format!("source={} decision={}", source.as_str(), d.as_str()),
    );
}

#[derive(Clone, Copy, Debug)]
pub struct BootTimeReport {
    pub floor: u64,
    pub persisted_floor: Option<u64>,
    pub rtc: Result<u64, RtcError>,
    pub decision: Option<Decision>,
}

/// Boot step: must run after fs::init (floor file) and before logging::init
/// so every persisted line carries calendar time.
pub fn init_boot() -> BootTimeReport {
    let persisted = load_persisted_floor();
    if let Some(f) = persisted {
        wallclock::raise_floor(f);
        PERSISTED_FLOOR.store(f, Ordering::Release);
    }
    let floor = wallclock::floor_unix();
    let rtc = read_rtc();
    let decision = rtc.ok().map(|unix| {
        let d = time_policy::evaluate(
            &Candidate { unix_secs: unix, source: TimeQuality::Rtc, agreeing: 1, required_quorum: 1 },
            None,
            floor,
        );
        if d == Decision::Accept {
            wallclock::install(unix.saturating_mul(1_000), TimeQuality::Rtc);
            audit_step(None, TimeQuality::Rtc, unix.saturating_mul(1_000));
        } else {
            audit_reject(TimeQuality::Rtc, d);
        }
        d
    });
    BootTimeReport { floor, persisted_floor: persisted, rtc, decision }
}

pub fn boot_report_line(r: &BootTimeReport) -> String {
    let rtc = match (r.rtc, r.decision) {
        (Ok(v), Some(d)) => format!("value={} decision={}", iso(v), d.as_str()),
        (Ok(v), None) => format!("value={}", iso(v)),
        (Err(e), _) => format!("error={}", e.as_str()),
    };
    format!("nexusai: time rtc={} {} floor={}", rtc_backend::KIND.as_str(), rtc, iso(r.floor))
}

#[derive(Clone, Copy, Debug)]
pub struct SyncReport {
    pub unix_secs: u64,
    pub agreeing: u8,
    pub required: u8,
    pub answered: u8,
    pub offset_ms: Option<i64>,
    pub rtt_ms: u64,
}

pub fn sync_now() -> Result<SyncReport, SyncFailureReason> {
    if IN_SYNC.swap(true, Ordering::Acquire) {
        return Err(SyncFailureReason::Busy);
    }
    let r = sync_inner();
    IN_SYNC.store(false, Ordering::Release);
    let now = wallclock::monotonic_ms();
    match &r {
        Ok(_) => {
            CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
            LAST_ERROR.store(0, Ordering::Relaxed);
            NEXT_SYNC_DUE_MS.store(now + time_policy::next_sync_delay_ms(0), Ordering::Release);
        }
        Err(e) => {
            let n = CONSECUTIVE_FAILURES.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            LAST_ERROR.store(e.code(), Ordering::Relaxed);
            NEXT_SYNC_DUE_MS.store(now + time_policy::next_sync_delay_ms(n), Ordering::Release);
            logging::log_system(0, "ntp-sync", LogOutcome::Failure, e.as_message());
        }
    }
    r
}

fn sync_inner() -> Result<SyncReport, SyncFailureReason> {
    let floor = wallclock::floor_unix();
    let pivot = wallclock::now_unix_secs().unwrap_or(floor).max(floor);
    let mut samples = [ntp::NtpSample::EMPTY; ntp::MAX_SERVERS];
    let q = ntp::query_configured(pivot, &mut samples)?;
    // Samples were taken at different monotonic instants; bring each to one
    // reference instant before comparing them.
    let mono_ref = wallclock::monotonic_ms();
    let mut at_ref = [0u64; ntp::MAX_SERVERS];
    for (dst, s) in at_ref.iter_mut().zip(samples[..q.answered].iter()) {
        *dst = s.unix_ms.saturating_add(mono_ref.saturating_sub(s.mono_ms));
    }
    let (agreed_ms, agreeing) =
        time_policy::agree(&at_ref[..q.answered]).ok_or(SyncFailureReason::NoQuorum)?;
    let required = q.configured.min(2) as u8;
    LAST_AGREEING.store(agreeing, Ordering::Relaxed);
    LAST_REQUIRED.store(required, Ordering::Relaxed);
    let current = wallclock::anchor().map(|a| (a.unix_ms_at(mono_ref) / 1_000, a.quality));
    let decision = time_policy::evaluate(
        &Candidate { unix_secs: agreed_ms / 1_000, source: TimeQuality::Ntp, agreeing, required_quorum: required },
        current,
        floor,
    );
    match decision {
        Decision::Accept => {}
        Decision::NeedsQuorum => {
            audit_reject(TimeQuality::Ntp, decision);
            return Err(SyncFailureReason::NoQuorum);
        }
        _ => {
            audit_reject(TimeQuality::Ntp, decision);
            return Err(SyncFailureReason::Implausible);
        }
    }
    let prev = wallclock::install_at(agreed_ms, mono_ref, TimeQuality::Ntp);
    let prev_ms = prev.map(|a| a.unix_ms_at(mono_ref));
    let offset_ms = prev_ms.map(|p| agreed_ms as i64 - p as i64);
    audit_step(prev_ms, TimeQuality::Ntp, agreed_ms);
    let secs = agreed_ms / 1_000;
    // RTC write-back keeps the battery-backed clock within 1 s of NTP so the
    // next cold boot seeds correctly.
    match rtc_backend::read() {
        Ok(r) if r.abs_diff(secs) <= 1 => {}
        _ => {
            if rtc_backend::write(secs).is_ok() {
                RTC_STATUS.store(1, Ordering::Relaxed);
                RTC_LAST_VALUE.store(secs, Ordering::Relaxed);
            }
        }
    }
    maybe_persist_floor(secs);
    let rtt_ms = samples[..q.answered].iter().map(|s| s.rtt_ms).max().unwrap_or(0);
    LAST_SYNC_MONO_MS.store(mono_ref.max(1), Ordering::Relaxed);
    LAST_OFFSET_MS.store(offset_ms.unwrap_or(0), Ordering::Relaxed);
    LAST_RTT_MS.store(rtt_ms, Ordering::Relaxed);
    Ok(SyncReport { unix_secs: secs, agreeing, required, answered: q.answered as u8, offset_ms, rtt_ms })
}

/// Operator-attested time (`time set <UTC> CONFIRM`).  Audited; floor and
/// 20-year bounds apply; never raises the persisted floor (a typo must not
/// lock out later NTP corrections).
pub fn set_manual(unix_secs: u64) -> Result<(), Decision> {
    let now_mono = wallclock::monotonic_ms();
    let current = wallclock::anchor().map(|a| (a.unix_ms_at(now_mono) / 1_000, a.quality));
    let d = time_policy::evaluate(
        &Candidate { unix_secs, source: TimeQuality::Manual, agreeing: 1, required_quorum: 1 },
        current,
        wallclock::floor_unix(),
    );
    if d != Decision::Accept {
        audit_reject(TimeQuality::Manual, d);
        return Err(d);
    }
    let new_ms = unix_secs.saturating_mul(1_000);
    let prev = wallclock::install_at(new_ms, now_mono, TimeQuality::Manual);
    audit_step(prev.map(|a| a.unix_ms_at(now_mono)), TimeQuality::Manual, new_ms);
    if rtc_backend::write(unix_secs).is_ok() {
        RTC_STATUS.store(1, Ordering::Relaxed);
        RTC_LAST_VALUE.store(unix_secs, Ordering::Relaxed);
    }
    Ok(())
}

/// Service-loop hook (main.rs task_service_io).  The SNTP wait is still a
/// blocking spin (dns.rs) until SVC's deadline-based waits land; hourly
/// cadence + backoff bounds the stall.
pub fn poll() {
    if !AUTO_SYNC.load(Ordering::Relaxed) || !crate::kernel::net::is_up() {
        return;
    }
    if wallclock::monotonic_ms() < NEXT_SYNC_DUE_MS.load(Ordering::Acquire) {
        return;
    }
    let _ = sync_now();
}

pub fn set_auto_sync(on: bool) {
    AUTO_SYNC.store(on, Ordering::Relaxed);
}

pub fn auto_sync() -> bool {
    AUTO_SYNC.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug)]
pub struct TimeStatus {
    pub floor: u64,
    pub build_floor: u64,
    pub persisted_floor: Option<u64>,
    pub rtc_kind: RtcKind,
    pub rtc_last: Option<Result<u64, RtcError>>,
    pub last_sync_age_ms: Option<u64>,
    pub last_agreeing: u8,
    pub last_required: u8,
    pub last_rtt_ms: u64,
    pub last_offset_ms: i64,
    pub next_sync_in_ms: u64,
    pub auto_sync: bool,
    pub last_error: Option<SyncFailureReason>,
}

pub fn status() -> TimeStatus {
    let now = wallclock::monotonic_ms();
    let rtc_last = match RTC_STATUS.load(Ordering::Relaxed) {
        0 => None,
        1 => Some(Ok(RTC_LAST_VALUE.load(Ordering::Relaxed))),
        c => RtcError::from_code(c).map(Err),
    };
    let last = LAST_SYNC_MONO_MS.load(Ordering::Relaxed);
    let persisted = PERSISTED_FLOOR.load(Ordering::Relaxed);
    TimeStatus {
        floor: wallclock::floor_unix(),
        build_floor: wallclock::BUILD_FLOOR_UNIX,
        persisted_floor: if persisted == 0 { None } else { Some(persisted) },
        rtc_kind: rtc_backend::KIND,
        rtc_last,
        last_sync_age_ms: if last == 0 { None } else { Some(now.saturating_sub(last)) },
        last_agreeing: LAST_AGREEING.load(Ordering::Relaxed),
        last_required: LAST_REQUIRED.load(Ordering::Relaxed),
        last_rtt_ms: LAST_RTT_MS.load(Ordering::Relaxed),
        last_offset_ms: LAST_OFFSET_MS.load(Ordering::Relaxed),
        next_sync_in_ms: NEXT_SYNC_DUE_MS.load(Ordering::Relaxed).saturating_sub(now),
        auto_sync: auto_sync(),
        last_error: ntp::SyncFailureReason::from_code(LAST_ERROR.load(Ordering::Relaxed)),
    }
}
```

- [ ] **Step 7: Delete the interim shim.** Remove `pub fn set_wall_epoch` from `src/kernel/https_client.rs`. Its only caller was the old ntp.rs; confirm with `grep -rn set_wall_epoch src`, which should print nothing.

- [ ] **Step 8: Wire boot and the service loop in `src/main.rs`.** Immediately before `kernel::logging::init();` insert:

```rust
    // Wall clock (UCF TIME-001): adopt the persisted time floor and seed from
    // the board RTC before the first persisted log/audit line, so records from
    // here on carry calendar time or an explicit "unset" — never a fabricated
    // date (gap review 2026-09-29, platform-boot-time-power-01).
    let time_report = kernel::time_service::init_boot();
    boot_info(&mut uart, kernel::time_service::boot_report_line(&time_report).as_str());
```

  In `task_service_io`, directly after `kernel::dhcp::poll();` insert:

```rust
    // Periodic SNTP discipline (UCF TIME-001): due-time gated inside
    // (first attempt 60 s after boot, hourly after success, backoff on
    // failure).  Its UDP wait is still a spin — SVC owns making it
    // deadline-based (networking-17).
    kernel::time_service::poll();
```

- [ ] **Step 9: Update the agent_control comment** at 1322-1326 to read:

```rust
    // NOTE: TimeSync is not scheduled here: kernel::time_service::poll()
    // (main.rs task_service_io) owns periodic SNTP with backoff (UCF
    // TIME-001).  The on-demand agent job below still calls ntp::sync_time().
    // WeatherCache stays on-demand (`weather <loc>`): dns::resolve() spins.
```

- [ ] **Step 10: Run the guards.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `ok. 2 passed`.
- [ ] **Step 11: Bare-metal checks.** Run all three `cargo check` variants from Global Constraints and the AGENTS.md clippy command. Expected: `Finished`, and no new `clippy::correctness` errors.
- [ ] **Step 12: QEMU smoke.** Run `make test-cli`. Expected: `test-cli: PASS`. Then run `grep -E "nexusai: time rtc=pl031 value=[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}Z decision=accept" .state/serial.log`. Expected: one match. QEMU's PL031 defaults to host time, which is at or after the build floor.
- [ ] **Step 13: Commit.**

```bash
git add src/kernel/ntp.rs src/kernel/time_service.rs src/kernel/dns.rs src/kernel/https_client.rs src/kernel/audit.rs src/kernel/python.rs src/kernel/mod.rs src/main.rs src/kernel/agent_control.rs tests/kernel_unit_tests.rs
git commit -m "feat(time): time service with RTC boot seed, SNTP quorum sync, floor and audit

ntp.rs is now transport only (nonce/origin check, exact source port, RTT,
era pivot); time_service owns every wall-clock write, RTC write-back, the
persisted floor and TIME_SET audit; dns gains poll_udp_response_from because
the DNS-only wait dropped every NTP reply (networking-15,
platform-boot-time-power-01/-v03/-v04, board-support-14).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 7: The `time` CLI verbs and the QEMU `make test-time` harness

**Files:**
- Modify: `src/kernel/cli.rs` (`handle_time_command`, currently 40264-40330; status body 9904 and 9968)
- Create: `tools/time_test/sntp_server.py`, `tools/time_test/run_time_qemu.sh`
- Modify: `Makefile` (add `test-time` after `test-medical-e2e`, ~3760)

**Interfaces:** Consumes `time_service::*`, `ntp::{describe_servers, set_server_override, clear_server_override, diagnose_ntp_readiness, MAX_SERVERS}`, `wallclock::{now_unix_secs, quality}`, `time_civil::parse_iso8601_utc`, `firewall::parse_ipv4`, and the existing console helpers `split_once_space`/`trim_spaces`. Produces the operator verbs `time status|now|sync|rtc|set|server|auto|diag` and `make test-time`.

- [ ] **Step 1: Write the failing QEMU test.** First create `tools/time_test/sntp_server.py`:

```python
#!/usr/bin/env python3
"""Deterministic SNTP (RFC 4330) responder for `make test-time` (UCF TIME-001).

Reached from the QEMU guest as 10.0.2.2:<port> (SLiRP forwards the host alias
to 127.0.0.1).  Reports --unix seconds at start, advancing with host time.
--bad-origin zeroes the originate timestamp to prove the kernel rejects
spoofed/blind replies.
"""
import argparse
import socket
import struct
import time

NTP_UNIX_OFFSET = 2208988800


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=12300)
    ap.add_argument("--unix", type=int, required=True)
    ap.add_argument("--bad-origin", action="store_true")
    ap.add_argument("--duration", type=float, default=180.0)
    a = ap.parse_args()
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", a.port))
    s.settimeout(1.0)
    t0 = time.monotonic()
    while time.monotonic() - t0 < a.duration:
        try:
            req, peer = s.recvfrom(512)
        except socket.timeout:
            continue
        if len(req) < 48:
            continue
        now = a.unix + (time.monotonic() - t0)
        secs = int(now) + NTP_UNIX_OFFSET
        frac = int((now % 1) * (1 << 32))
        origin = bytes(8) if a.bad_origin else req[40:48]
        pkt = (
            struct.pack("!BBbb", (0 << 6) | (4 << 3) | 4, 2, 6, -20)
            + bytes(8)  # root delay + root dispersion
            + b"GPS\x00"  # reference id
            + struct.pack("!II", secs, frac)  # reference timestamp
            + origin  # originate timestamp (echo of our nonce)
            + struct.pack("!IIII", secs, frac, secs, frac)  # receive, transmit
        )
        s.sendto(pkt, peer)


if __name__ == "__main__":
    main()
```

  Then create `tools/time_test/run_time_qemu.sh` (and `chmod +x` it):

```bash
#!/usr/bin/env bash
# QEMU integration test for the kernel time service (UCF TIME-001).
# Invoked by `make test-time`; design notes: docs/architecture/time-service.md.
set -uo pipefail
: "${KERNEL_ELF:?KERNEL_ELF must point at the built kernel}"
STATE_DIR="${STATE_DIR:-.state}"
PYTHON="${PYTHON:-python3}"
QEMU_CPU="${QEMU_CPU:--cpu cortex-a72}"
PORT="${TIME_TEST_SNTP_PORT:-12300}"
OUT="$STATE_DIR/time_test"
mkdir -p "$OUT"

fail() { echo "test-time: $*"; exit 1; }

# run_case <name> <qemu -rtc base> <sntp args | none> <command batch>...
run_case() {
  local name="$1" rtc="$2" sntp="$3"; shift 3
  local log="$OUT/$name.log" fifo="$OUT/$name.serial" spid="" qpid catpid
  rm -f "$fifo.in" "$fifo.out" "$log"
  mkfifo "$fifo.in" "$fifo.out"
  if [ "$sntp" != none ]; then
    # shellcheck disable=SC2086
    "$PYTHON" tools/time_test/sntp_server.py --port "$PORT" $sntp & spid=$!
  fi
  cat "$fifo.out" > "$log" & catpid=$!
  # shellcheck disable=SC2086
  qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
    -device virtio-gpu-pci -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
    -rtc base="$rtc" -serial pipe:"$fifo" -kernel "$KERNEL_ELF" & qpid=$!
  exec 3>"$fifo.in"
  for _ in $(seq 1 120); do grep -q "uart cli ready" "$log" 2>/dev/null && break; sleep 1; done
  for batch in "$@"; do printf '%b' "$batch" >&3; sleep 8; done
  exec 3>&-
  kill "$qpid" 2>/dev/null; wait "$qpid" 2>/dev/null
  kill "$catpid" 2>/dev/null
  if [ -n "$spid" ]; then kill "$spid" 2>/dev/null; wait "$spid" 2>/dev/null; fi
  grep -q "uart cli ready" "$log" || fail "$name: CLI never came up (see $log)"
}
expect() { grep -Eq "$2" "$OUT/$1.log" || fail "$1: missing /$2/ (see $OUT/$1.log)"; }

# 1. RTC seed, then SNTP sync against the local responder (single operator
#    server => quorum 1; +~270 s step is inside the 1-day unquorate limit).
run_case rtc_ntp 2031-05-17T10:20:30 "--unix 1936779900" \
  'time auto off\ntime status\ntime rtc\n' \
  'time server 10.0.2.2:12300\ntime sync\ntime now\n'
expect rtc_ntp 'nexusai: time rtc=pl031 value=2031-05-17T10:2[0-9]:[0-9]{2}Z decision=accept'
expect rtc_ntp 'time: 2031-05-17T10:2[0-9]:[0-9]{2}Z source=rtc'
expect rtc_ntp 'time: rtc pl031 2031-05-17T10:2[0-9]:[0-9]{2}Z'
expect rtc_ntp 'time: server override 10\.0\.2\.2:12300'
expect rtc_ntp 'time: synced source=ntp agreeing=1/1 offset_ms=[0-9]+'
expect rtc_ntp 'time: 2031-05-17T10:(2[5-9]|3[0-9]):[0-9]{2}Z source=ntp'

# 2. RTC below the build floor is refused; the clock stays unset.
run_case below_floor 1999-01-01T00:00:00 none 'time auto off\ntime status\n'
expect below_floor 'nexusai: time rtc=pl031 value=1999-01-01T00:00:[0-9]{2}Z decision=below-floor'
expect below_floor 'time: not set \(source=unset\)'

# 3. A reply that does not echo our nonce is rejected; RTC time survives.
run_case bad_origin 2031-05-17T10:20:30 "--unix 1936779900 --bad-origin" \
  'time auto off\ntime server 10.0.2.2:12300\ntime sync\ntime now\n'
expect bad_origin 'time: sync failed \(NTP server responded with invalid/unsynchronized data\)'
expect bad_origin 'time: 2031-05-17T10:2[0-9]:[0-9]{2}Z source=rtc'

echo "test-time: PASS"
```

  Then add to the `Makefile`, after the `test-medical-e2e` recipe:

```make
.PHONY: test-time
test-time:
	# Kernel time service (UCF TIME-001): PL031 RTC seeding, below-floor
	# rejection, SNTP sync against tools/time_test/sntp_server.py via the
	# SLiRP host alias 10.0.2.2, spoofed-origin rejection.  Same boot
	# prerequisites as test-cli (provisioned FS seed, virtio-gpu build).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@KERNEL_ELF=$(KERNEL_ELF) STATE_DIR=$(STATE_DIR) PYTHON=$(PYTHON) QEMU_CPU="$(QEMU_CPU)" \
	  bash tools/time_test/run_time_qemu.sh
```

- [ ] **Step 2: Run it and confirm it fails.** Run `make test-time`. Expected: `test-time: rtc_ntp: missing /time: 2031-05-17T10:2[0-9]:[0-9]{2}Z source=rtc/`. The old handler prints `time: <iso>` without a source, and `rtc`/`auto`/`server` are unknown.

- [ ] **Step 3: Replace `handle_time_command` in `src/kernel/cli.rs`.**

```rust
/// Parse `a.b.c.d[:port]` (port defaults to 123) for `time server`.
fn parse_time_server(tok: &[u8]) -> Option<([u8; 4], u16)> {
    let (ip_part, port) = match tok.iter().position(|&b| b == b':') {
        Some(i) => {
            let p = core::str::from_utf8(&tok[i + 1..]).ok()?.parse::<u16>().ok()?;
            (&tok[..i], p)
        }
        None => (tok, kernel::time_policy::SNTP_PORT),
    };
    let ip = kernel::firewall::parse_ipv4(ip_part)?.to_be_bytes();
    if ip == [0; 4] || port == 0 {
        return None;
    }
    Some((ip, port))
}

fn write_time_line(uart: &mut drivers::uart::Uart) {
    match kernel::wallclock::now_unix_secs() {
        Some(s) => uart.write_line(&alloc::format!(
            "time: {} source={}",
            kernel::time_service::iso(s),
            kernel::wallclock::quality().as_str()
        )),
        None => uart.write_line("time: not set (source=unset); run 'time sync' or 'time set <UTC> CONFIRM'"),
    }
}

fn write_time_status(uart: &mut drivers::uart::Uart) {
    use kernel::time_service::iso;
    let st = kernel::time_service::status();
    write_time_line(uart);
    uart.write_line(&alloc::format!(
        "  floor: {} (build {}, persisted {})",
        iso(st.floor),
        iso(st.build_floor),
        st.persisted_floor.map_or(alloc::string::String::from("none"), iso)
    ));
    let rtc = match st.rtc_last {
        None => alloc::string::String::from("not-read"),
        Some(Ok(v)) => iso(v),
        Some(Err(e)) => alloc::string::String::from(e.as_str()),
    };
    uart.write_line(&alloc::format!("  rtc: {} last={}", st.rtc_kind.as_str(), rtc));
    match st.last_sync_age_ms {
        Some(age) => uart.write_line(&alloc::format!(
            "  ntp: last-sync={}s-ago agreeing={}/{} rtt_ms={} offset_ms={}",
            age / 1_000,
            st.last_agreeing,
            st.last_required,
            st.last_rtt_ms,
            st.last_offset_ms
        )),
        None => uart.write_line("  ntp: never synced"),
    }
    uart.write_line(&alloc::format!(
        "  ntp: servers={} auto={} next-in={}s last-error={}",
        kernel::ntp::describe_servers(),
        if st.auto_sync { "on" } else { "off" },
        st.next_sync_in_ms / 1_000,
        st.last_error.map_or("none", |e| e.as_message())
    ));
}

/// `time [status|now|sync|rtc|set|server|auto|diag]` — kernel wall clock
/// (UCF TIME-001).  `set`/`server`/`auto` are privileged; CONSOLE gates them
/// once console auth exists (security-crypto-trust-14).
fn handle_time_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    let (subcmd, rest) = split_once_space(trim_spaces(args));
    match subcmd {
        b"sync" => {
            uart.write_line(&alloc::format!("time: syncing (servers: {})", kernel::ntp::describe_servers()));
            match kernel::time_service::sync_now() {
                Ok(r) => {
                    let off = r.offset_ms.map_or(alloc::string::String::from("initial"), |o| alloc::format!("{}", o));
                    uart.write_line(&alloc::format!(
                        "time: synced source=ntp agreeing={}/{} offset_ms={}",
                        r.agreeing, r.required, off
                    ));
                    write_time_line(uart);
                }
                Err(reason) => uart.write_line(&alloc::format!("time: sync failed ({})", reason.as_message())),
            }
        }
        b"rtc" => {
            let kind = kernel::time_service::rtc_kind().as_str();
            match kernel::time_service::rtc_read_now() {
                Ok(v) => uart.write_line(&alloc::format!("time: rtc {} {}", kind, kernel::time_service::iso(v))),
                Err(e) => uart.write_line(&alloc::format!("time: rtc {} error={}", kind, e.as_str())),
            }
        }
        b"set" => {
            let (iso_arg, confirm) = split_once_space(trim_spaces(rest));
            if trim_spaces(confirm) != b"CONFIRM" {
                uart.write_line("time: usage time set YYYY-MM-DDTHH:MM:SSZ CONFIRM");
                return;
            }
            match kernel::time_civil::parse_iso8601_utc(iso_arg) {
                None => uart.write_line("time: set refused (expected YYYY-MM-DDTHH:MM:SSZ, UTC)"),
                Some(unix) => match kernel::time_service::set_manual(unix) {
                    Ok(()) => {
                        uart.write_line("time: set source=manual");
                        write_time_line(uart);
                    }
                    Err(d) => uart.write_line(&alloc::format!("time: set refused ({})", d.as_str())),
                },
            }
        }
        b"server" => {
            let rest = trim_spaces(rest);
            if rest.is_empty() {
                uart.write_line(&alloc::format!("time: servers {}", kernel::ntp::describe_servers()));
                return;
            }
            if rest == b"default" {
                kernel::ntp::clear_server_override();
                uart.write_line(&alloc::format!("time: servers default ({})", kernel::ntp::describe_servers()));
                return;
            }
            let mut list = [([0u8; 4], 0u16); kernel::ntp::MAX_SERVERS];
            let mut n = 0;
            let mut cur = rest;
            while !cur.is_empty() {
                let (tok, tail) = split_once_space(cur);
                match parse_time_server(tok) {
                    Some(s) if n < kernel::ntp::MAX_SERVERS => {
                        list[n] = s;
                        n += 1;
                    }
                    _ => {
                        uart.write_line("time: usage time server <a.b.c.d[:port]> [up to 3] | time server default");
                        return;
                    }
                }
                cur = trim_spaces(tail);
            }
            if kernel::ntp::set_server_override(&list[..n]) {
                uart.write_line(&alloc::format!("time: server override {}", kernel::ntp::describe_servers()));
            } else {
                uart.write_line("time: usage time server <a.b.c.d[:port]> [up to 3] | time server default");
            }
        }
        b"auto" => match trim_spaces(rest) {
            b"on" => {
                kernel::time_service::set_auto_sync(true);
                uart.write_line("time: auto-sync on");
            }
            b"off" => {
                kernel::time_service::set_auto_sync(false);
                uart.write_line("time: auto-sync off");
            }
            _ => uart.write_line(if kernel::time_service::auto_sync() {
                "time: auto-sync on"
            } else {
                "time: auto-sync off"
            }),
        },
        b"diag" => {
            let diag = kernel::ntp::diagnose_ntp_readiness();
            uart.write_line("time: NTP readiness diagnostic:");
            write_bytes(uart, b"  network up:           ");
            uart.write_line(if diag.network_up { "yes" } else { "no" });
            write_bytes(uart, b"  link configured:      ");
            uart.write_line(if diag.link_configured { "yes (IP/MAC assigned)" } else { "no" });
            write_bytes(uart, b"  DNS resolvable:       ");
            uart.write_line(if diag.dns_resolvable { "yes (pool.ntp.org resolved)" } else { "no" });
            write_bytes(uart, b"  UDP/123 sendable:     ");
            uart.write_line(if diag.udp_sendable { "yes" } else { "no" });
            write_bytes(uart, b"  overall ready:        ");
            uart.write_line(if diag.is_ready() { "yes (try 'time sync')" } else { "no (see above)" });
        }
        b"now" => write_time_line(uart),
        _ => write_time_status(uart),
    }
}
```

  In the two status bodies (9904 and 9968), after each `time.current=` line, add:

```rust
            let _ = writeln!(body, "time.quality={}", kernel::wallclock::quality().as_str());
```

  Use the indentation of the surrounding code; at 9968 it is four spaces.

- [ ] **Step 4: Run it again and confirm it passes.** Run `make test-time`. Expected: `test-time: PASS`.
- [ ] **Step 5: Regression check.** Run `make test-cli`. Expected: `test-cli: PASS`.
- [ ] **Step 6: Commit.**

```bash
git add src/kernel/cli.rs tools/time_test/sntp_server.py tools/time_test/run_time_qemu.sh Makefile
git commit -m "feat(time): time status/rtc/set/server/auto CLI and QEMU test-time harness

QEMU proves RTC seeding, below-floor rejection, SNTP sync against a local
responder and spoofed-origin rejection (platform-boot-time-power-01,
networking-15).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 8: Stamp audit records and the security log with wall-clock time

**Files:**
- Create: `src/kernel/audit_record.rs`
- Modify: `src/kernel/audit.rs`:
  - module doc (1-23);
  - `AuditEntry` doc (163-165) and methods (176-216);
  - constants (218-224);
  - `AuditLog` struct and `new` (236-262);
  - `log` (286-331);
  - `verify_chain_locked` (345-405);
  - `get`/`export_recent` (407-435), plus new stamped variants;
  - `persist_enqueue` (548-566) and `init_persist` (570-589);
  - inline tests.
- Modify: `src/kernel/logging.rs` (payload construction, 346-354)
- Modify: `src/kernel/mod.rs` (`pub mod audit_record;`)
- Modify: `tests/kernel_unit_tests.rs` (mount + tests + guard)
- Modify: `tools/time_test/run_time_qemu.sh` (audit/log stamp check)

**Interfaces:** Consumes `wallclock::{audit_stamp, anchor, monotonic_ms}`, `time_civil::iso8601_utc` and `time_policy::unpack_stamp`. Produces `audit_record::{CHAIN_FORMAT_VERSION, MAX_CHAIN_RECORD_BYTES, WALL_STAMP_OFFSET, ChainFields, encode, wall_stamp_of}`, `AuditEntry::serialize_for_chain(&self, wall_stamp: u64, out)`, `AuditEntry::hash_for_chain(&self, wall_stamp: u64)`, `AuditLog::{get_stamped, export_recent_stamped}`, and `logging` lines that carry `utc=`/`tq=`.

- [ ] **Step 1: Write the failing tests.** Append:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/audit_record.rs"]
mod kernel_audit_record;

mod audit_record_tests {
    use super::kernel_audit_record::*;

    fn fields<'a>(prev: &'a [u8; 32], res: &'a [u8], stamp: u64) -> ChainFields<'a> {
        ChainFields { seq: 7, user_id: 3, action: 29, result: 1, data_hash: 0xDEAD_BEEF, prev, wall_stamp: stamp, resource: res }
    }

    #[test]
    fn v2_layout_offsets() {
        let prev = [0xAB; 32];
        let stamp = (2u64 << 56) | 1_936_779_630;
        let mut out = [0u8; MAX_CHAIN_RECORD_BYTES];
        let n = encode(&fields(&prev, b"wall_clock", stamp), &mut out);
        assert_eq!(n, 56 + 10);
        assert_eq!(&out[0..4], &7u32.to_le_bytes());
        assert_eq!(&out[4..8], &3u32.to_le_bytes());
        assert_eq!((out[8], out[9]), (29, 1));
        assert_eq!(&out[10..14], &0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(&out[14..46], &prev);
        assert_eq!(&out[46..54], &stamp.to_le_bytes());
        assert_eq!(&out[54..56], &10u16.to_le_bytes());
        assert_eq!(&out[56..66], b"wall_clock");
        assert_eq!(wall_stamp_of(&out[..n]), Some(stamp));
    }

    #[test]
    fn stamp_changes_the_chained_bytes() {
        let prev = [0u8; 32];
        let (mut a, mut b) = ([0u8; MAX_CHAIN_RECORD_BYTES], [0u8; MAX_CHAIN_RECORD_BYTES]);
        let na = encode(&fields(&prev, b"x", 0), &mut a);
        let nb = encode(&fields(&prev, b"x", (1u64 << 56) | 1), &mut b);
        assert_ne!(&a[..na], &b[..nb]);
    }

    #[test]
    fn resource_is_truncated_to_64_bytes() {
        let prev = [0u8; 32];
        let res = [b'r'; 100];
        let mut out = [0u8; MAX_CHAIN_RECORD_BYTES];
        assert_eq!(encode(&fields(&prev, &res, 0), &mut out), MAX_CHAIN_RECORD_BYTES);
        assert_eq!(MAX_CHAIN_RECORD_BYTES, 120);
    }

    #[test]
    fn short_record_has_no_stamp() {
        assert_eq!(wall_stamp_of(&[0u8; 53]), None);
    }
}
```

  Also extend `time_consumer_guard_tests`:

```rust
    const AUDIT_RS: &str = include_str!("../src/kernel/audit.rs");
    const LOGGING_RS: &str = include_str!("../src/kernel/logging.rs");

    #[test]
    fn audit_and_security_log_carry_wall_time() {
        assert!(AUDIT_RS.contains("wallclock::audit_stamp()"));
        assert!(AUDIT_RS.contains("audit_record::encode"));
        assert!(LOGGING_RS.contains("utc={} tq={} tick={}"));
    }
```

- [ ] **Step 2: Run them and confirm they fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin audit_record`. Expected: `error[E0583]: file not found for module `kernel_audit_record``.

- [ ] **Step 3: Implement `src/kernel/audit_record.rs`.**

```rust
//! Pure v2 serialisation of one audit hash-chain record (UCF LOG-003,
//! TIME-001).  v2 inserts the packed wall stamp (time_policy::pack_stamp:
//! quality in bits 56..63, Unix seconds below) so persisted entries can be
//! dated and ordered across reboots (gap review 2026-09-29,
//! audit-logging-observability-02, platform-boot-time-power-02).
//!
//! Layout (little-endian):
//!   0  seq u32 (the former "timestamp": a per-boot event sequence number)
//!   4  user_id u32 | 8 action u8 | 9 result u8 | 10 data_hash u32
//!   14 prev_entry_hash [32] | 46 wall_stamp u64 | 54 res_len u16 | 56 resource

pub const CHAIN_HASH_BYTES: usize = 32;
pub const MAX_RESOURCE_BYTES: usize = 64;
pub const CHAIN_FORMAT_VERSION: u8 = 2;
pub const WALL_STAMP_OFFSET: usize = 46;
pub const MAX_CHAIN_RECORD_BYTES: usize = 4 + 4 + 1 + 1 + 4 + CHAIN_HASH_BYTES + 8 + 2 + MAX_RESOURCE_BYTES;

pub struct ChainFields<'a> {
    pub seq: u32,
    pub user_id: u32,
    pub action: u8,
    pub result: u8,
    pub data_hash: u32,
    pub prev: &'a [u8; CHAIN_HASH_BYTES],
    pub wall_stamp: u64,
    pub resource: &'a [u8],
}

pub fn encode(f: &ChainFields<'_>, out: &mut [u8; MAX_CHAIN_RECORD_BYTES]) -> usize {
    out[0..4].copy_from_slice(&f.seq.to_le_bytes());
    out[4..8].copy_from_slice(&f.user_id.to_le_bytes());
    out[8] = f.action;
    out[9] = f.result;
    out[10..14].copy_from_slice(&f.data_hash.to_le_bytes());
    out[14..46].copy_from_slice(f.prev);
    out[46..54].copy_from_slice(&f.wall_stamp.to_le_bytes());
    let n = f.resource.len().min(MAX_RESOURCE_BYTES);
    out[54..56].copy_from_slice(&(n as u16).to_le_bytes());
    out[56..56 + n].copy_from_slice(&f.resource[..n]);
    56 + n
}

pub fn wall_stamp_of(rec: &[u8]) -> Option<u64> {
    let b = rec.get(WALL_STAMP_OFFSET..WALL_STAMP_OFFSET + 8)?;
    let mut v = [0u8; 8];
    v.copy_from_slice(b);
    Some(u64::from_le_bytes(v))
}
```

- [ ] **Step 4: Rework `audit.rs`.** Make these edits in order.

  1. Module doc line 4 becomes `//! - timestamp (per-boot event sequence number — NOT time; auto-filled when 0)` and gains a new line `//! - wall stamp (kernel::wallclock::audit_stamp: Unix seconds + TimeQuality, chain v2, UCF TIME-001)`. The field comment at 164 becomes `pub timestamp: u32, // per-boot event sequence number (not time; see wall stamp)`.
  2. Replace `MAX_RESOURCE_BYTES` and `MAX_AUDIT_ENTRY_BYTES` with:

```rust
pub use crate::kernel::audit_record::MAX_RESOURCE_BYTES;
/// Maximum serialised length of a v2 chain record (audit_record.rs layout).
pub const MAX_AUDIT_ENTRY_BYTES: usize = crate::kernel::audit_record::MAX_CHAIN_RECORD_BYTES;
```

  3. Replace the bodies of `serialize_for_chain` and `hash_for_chain`:

```rust
    /// Serialise into the v2 chain layout (see audit_record.rs); `wall_stamp`
    /// is the packed wall-clock stamp taken when the entry was logged.
    pub fn serialize_for_chain(&self, wall_stamp: u64, out: &mut [u8; MAX_AUDIT_ENTRY_BYTES]) -> usize {
        crate::kernel::audit_record::encode(
            &crate::kernel::audit_record::ChainFields {
                seq: self.timestamp,
                user_id: self.user_id,
                action: self.action as u8,
                result: self.result as u8,
                data_hash: self.data_hash,
                prev: &self.prev_entry_hash,
                wall_stamp,
                resource: self.resource.as_bytes(),
            },
            out,
        )
    }

    /// Full SHA-256 of the v2 serialisation.
    pub fn hash_for_chain(&self, wall_stamp: u64) -> [u8; CHAIN_HASH_BYTES] {
        let mut buf = [0u8; MAX_AUDIT_ENTRY_BYTES];
        let n = self.serialize_for_chain(wall_stamp, &mut buf);
        let digest = crate::kernel::crypto::sha256(&buf[..n]);
        let mut out = [0u8; CHAIN_HASH_BYTES];
        out.copy_from_slice(&digest);
        out
    }
```

  4. Add this field to `AuditLog` after `entries`, and initialise it in `new()` with `const ZERO: UnsafeCell<u64> = UnsafeCell::new(0);` and `stamps: [ZERO; MAX_AUDIT_ENTRIES],`:

```rust
    /// Packed wall stamp per slot, parallel to `entries` so the ~60
    /// `AuditEntry { .. }` literals across the kernel stay unchanged.  Taken
    /// in `log()` from `wallclock::audit_stamp()` and chained (UCF TIME-001).
    stamps: [UnsafeCell<u64>; MAX_AUDIT_ENTRIES],
```

  5. Replace `log()` with:

```rust
    pub fn log(&self, mut entry: AuditEntry) {
        if entry.timestamp == 0 {
            entry.timestamp = current_tick();
        }
        // Wall stamp taken OUTSIDE the chain spinlock: wallclock reads are a
        // lock-free seqlock and must never nest inside this lock.
        let stamp = crate::kernel::wallclock::audit_stamp();
        self.with_lock(|| {
            let abs = self.head.load(Ordering::Relaxed);
            entry.prev_entry_hash = if abs == 0 {
                // Genesis of this boot's in-memory segment links to the last
                // entry persisted by a previous boot (zero on first-ever boot),
                // so the hash chain is continuous across power cycles.
                genesis_prev()
            } else {
                let prev_slot = (abs - 1) % MAX_AUDIT_ENTRIES;
                // SAFETY: lock held — no concurrent writer to this slot.
                let (prev, prev_stamp) =
                    unsafe { (*self.entries[prev_slot].get(), *self.stamps[prev_slot].get()) };
                match prev {
                    Some(p) => p.hash_for_chain(prev_stamp),
                    None => [0u8; CHAIN_HASH_BYTES],
                }
            };
            let idx = abs % MAX_AUDIT_ENTRIES;
            // SAFETY: lock held — exclusive access to this slot.
            unsafe {
                *self.entries[idx].get() = Some(entry);
                *self.stamps[idx].get() = stamp;
            }
            self.head.store(abs + 1, Ordering::Release);
            persist_enqueue(&entry, stamp);
        });
    }
```

  6. In `verify_chain_locked`, change `let mut prev: Option<AuditEntry> = None;` to `let mut prev: Option<(AuditEntry, u64)> = None;`. Read `let stamp = unsafe { *self.stamps[slot].get() };` next to the entry read. Change the check to `if let Some((p, ps)) = prev { let expected = p.hash_for_chain(ps); ... }`, and store `prev = Some((entry, stamp));`.
  7. Add after `export_recent`:

```rust
    /// Like `get`, plus the packed wall stamp (time_policy::unpack_stamp).
    pub fn get_stamped(&self, index: usize) -> Option<(AuditEntry, u64)> {
        if index >= MAX_AUDIT_ENTRIES {
            return None;
        }
        let head = self.head.load(Ordering::Acquire) % MAX_AUDIT_ENTRIES;
        let real_idx = head.wrapping_sub(index + 1) % MAX_AUDIT_ENTRIES;
        // SAFETY: lock-free reader, same tolerance as `get`.
        unsafe { (*self.entries[real_idx].get()).map(|e| (e, *self.stamps[real_idx].get())) }
    }

    /// Newest-first export with wall stamps — for AUDIT's mgmt API / gRPC /
    /// Python exports (handoff; UCF TIME-001).
    pub fn export_recent_stamped(&self, out: &mut [(AuditEntry, u64)]) -> usize {
        let mut written = 0;
        for i in 0..out.len().min(MAX_AUDIT_ENTRIES) {
            match self.get_stamped(i) {
                Some(es) => {
                    out[written] = es;
                    written += 1;
                }
                None => break,
            }
        }
        written
    }
```

  8. Change `fn persist_enqueue(entry: &AuditEntry)` to `fn persist_enqueue(entry: &AuditEntry, wall_stamp: u64)`, and its serialise call to `entry.serialize_for_chain(wall_stamp, &mut payload)`.
  9. In `init_persist`, after the seed block and before `stat_path(AUDIT_CHAIN_PATH)`, insert:

```rust
    // Chain record v2 (wall stamp, UCF TIME-001) is not byte-compatible with
    // v1.  On the first v2 boot rotate any v1 file to `.prev` so each file
    // holds exactly one format; the seed sidecar still links the first v2
    // entry to the last v1 entry, so continuity is preserved.
    let mut fmt = [0u8; 4];
    let is_v2 = matches!(
        fs::read_file_path(AUDIT_FORMAT_PATH, &mut fmt),
        Ok(1) if fmt[0] == crate::kernel::audit_record::CHAIN_FORMAT_VERSION
    );
    if !is_v2 {
        if fs::resolve_path(AUDIT_CHAIN_PATH).ok().flatten().is_some() {
            let _ = fs::delete_path(AUDIT_CHAIN_PREV_PATH);
            let _ = fs::rename_path(AUDIT_CHAIN_PATH, AUDIT_CHAIN_PREV_PATH);
        }
        let _ = fs::delete_path(AUDIT_FORMAT_PATH);
        let _ = fs::create_file_path(AUDIT_FORMAT_PATH, &[crate::kernel::audit_record::CHAIN_FORMAT_VERSION]);
    }
```

  and add `const AUDIT_FORMAT_PATH: &str = "/var/log/audit.format";` next to the other paths.
  10. In the inline `#[cfg(test)] mod tests`, change every `.hash_for_chain()` to `.hash_for_chain(0)` and every `serialize_for_chain(&mut ...)` to `serialize_for_chain(0, &mut ...)`. Find them with `grep -n 'hash_for_chain()\|serialize_for_chain(&' src/kernel/audit.rs`.

- [ ] **Step 5: Stamp the security log.** In `src/kernel/logging.rs`, immediately before `let (seq, prev_mac, mac) = LOGGER.with_mut(|state| {` insert:

```rust
    // Calendar time + quality on every persisted line (UCF TIME-001); "unset"
    // is explicit rather than a fabricated date.  `tick` stays as the
    // caller-supplied correlation value (platform-boot-time-power-02).
    let wall = crate::kernel::wallclock::anchor()
        .map(|a| (a.unix_ms_at(crate::kernel::wallclock::monotonic_ms()) / 1_000, a.quality));
    let utc_buf = wall.map(|(s, _)| crate::kernel::time_civil::iso8601_utc(s));
    let utc = utc_buf.as_ref().and_then(|b| core::str::from_utf8(b).ok()).unwrap_or("unset");
    let tq = wall.map_or("unset", |(_, q)| q.as_str());
```

  Then change the payload format to:

```rust
        let payload = format!(
            "utc={} tq={} tick={} seq={} cat={} actor={} action={} target={} outcome={} reason={} prev={:016x}",
            utc, tq, event.tick, seq, category, actor, action, target, outcome, reason, prev_mac
        );
```

  `MAX_LINE_LEN` (256) still bounds the line. The added prefix is at most 37 bytes and the fields are already clamped by `sanitize_field`.

- [ ] **Step 6: Extend the QEMU harness.** In `tools/time_test/run_time_qemu.sh`, append a fourth batch argument to the `rtc_ntp` case: `'cat /var/log/audit.log\n'`. Add after its expectations:

```bash
expect rtc_ntp 'utc=2031-05-17T10:[0-9]{2}:[0-9]{2}Z tq=(rtc|ntp) tick='
expect rtc_ntp 'actor=time action=set target=wall_clock'
```

- [ ] **Step 7: Run all the checks.**
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin audit_record`. Expected: `ok. 4 passed`.
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `ok. 3 passed`.
  - Run the three `cargo check` variants. Expected: `Finished`.
  - Run `make test-time`. Expected: `test-time: PASS`. If the `cat` batch shows an empty file, the idle-gated flusher has not run yet. Raise that batch's pre-sleep by editing the `sleep 8` in `run_case` to `sleep 12`, and keep the expectation unchanged.
- [ ] **Step 8: Commit.**

```bash
git add src/kernel/audit_record.rs src/kernel/audit.rs src/kernel/logging.rs src/kernel/mod.rs tests/kernel_unit_tests.rs tools/time_test/run_time_qemu.sh
git commit -m "feat(audit): chain v2 records and security-log lines carry wall-clock time + quality

Parallel stamp array keeps the ~60 AuditEntry literals unchanged; v1 chain
files rotate once at the format boundary; stamped export API for AUDIT
(audit-logging-observability-02, medical-protocols-compliance-02,
platform-boot-time-power-02).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 9: HL7 and MLLP timestamps from the wall clock, failing closed when unset

**Files:**
- Modify: `src/kernel/hl7.rs`. Change `write_timestamp` (100-141). Delete `days_to_ymd` (142-178). Change the builders and helpers (193-375).
- Modify: `src/kernel/mllp.rs`. Add the `MllpError` variant (60-80), change `build_ack` (208-235) and `write_ack_timestamp` (377-398), and delete `days_to_ymd` (400-430).
- Modify: `src/kernel/mllpd.rs` (612-625)
- Modify: `src/kernel/python.rs` (9270, 9435)
- Modify: `src/kernel/cli.rs` (11486, 33681)
- Modify: `tests/kernel_unit_tests.rs`. Replace the two counter-based tests (676-683, 812-820), switch the gap-test builder calls to `_at`, update the `mod kernel` comment (534-541), and remove the `CURRENT_TICK` shim.

**Interfaces:** Consumes `wallclock::now_unix_secs` and `time_civil::hl7_dtm_utc`. Produces:

- `hl7::Hl7BuildError::ClockUnset`
- `hl7::build_oru_r01(&Hl7Message) -> Result<Vec<u8>, Hl7BuildError>` and `build_oru_r01_at(&Hl7Message, u64) -> Vec<u8>`
- `hl7::build_adt_a01`/`build_adt_a03` (Result) and `build_adt_a01_at`/`build_adt_a03_at`
- `mllp::MllpError::ClockUnset`
- `mllp::build_ack(&AckParams) -> Result<Vec<u8>, MllpError>` and `build_ack_at(&AckParams, u64) -> Vec<u8>`

- [ ] **Step 1: Rewrite the tests first.**
  - In `mod mllp_gap_tests` and `mod hl7_gap_tests`, add `const T0: u64 = 1_936_779_630; // 2031-05-17T10:20:30Z`.
  - Rewrite the builder calls:
    - `build_ack(&params(AckCode::ApplicationAccept, None))` → `build_ack_at(&params(AckCode::ApplicationAccept, None), T0)`, and likewise for the calls at 594, 606, 615 and 628;
    - `build_oru_r01(&sample_msg(&obs))` → `build_oru_r01_at(&sample_msg(&obs), T0)` (753, 769);
    - `build_oru_r01(&m)` → `build_oru_r01_at(&m, T0)` (785);
    - `build_adt_a01(&sample_adt())` → `build_adt_a01_at(&sample_adt(), T0)` (795);
    - `build_adt_a03(&sample_adt())` → `build_adt_a03_at(&sample_adt(), T0)` (805).
  - Replace `fn ack_timestamp_derives_from_current_tick` with:

```rust
    #[test]
    fn ack_msh7_is_wall_clock_utc() {
        let ack = build_ack_at(&params(AckCode::ApplicationAccept, None), T0);
        let s = core::str::from_utf8(&ack).unwrap();
        assert!(s.contains("|20310517102030+0000||ACK||ACK-1|"), "{s}");
    }

    #[test]
    fn ack_refused_when_clock_unset() {
        let _guard = super::PROCESS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        super::kernel::wallclock::reset_for_tests();
        assert_eq!(build_ack(&params(AckCode::ApplicationAccept, None)), Err(MllpError::ClockUnset));
        super::kernel::wallclock::install(T0 * 1_000, super::kernel::wallclock::TimeQuality::Ntp);
        assert!(build_ack(&params(AckCode::ApplicationAccept, None)).is_ok());
        super::kernel::wallclock::reset_for_tests();
    }
```

  - Replace `fn msh7_timestamp_derives_from_current_tick` with:

```rust
    #[test]
    fn msh7_obr7_obx14_carry_the_wall_clock_in_utc() {
        let obs = sample_obs();
        let s = String::from_utf8(build_oru_r01_at(&sample_msg(&obs), T0)).unwrap();
        assert!(s.contains("|20310517102030+0000|"), "{s}");
        // MSH-7 + OBR-7 + one OBX-14 per observation
        assert_eq!(s.matches("20310517102030+0000").count(), 2 + obs.len());
    }

    #[test]
    fn builders_refuse_when_clock_unset() {
        let _guard = super::PROCESS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        super::kernel::wallclock::reset_for_tests();
        let obs = sample_obs();
        assert_eq!(build_oru_r01(&sample_msg(&obs)), Err(Hl7BuildError::ClockUnset));
        assert_eq!(build_adt_a01(&sample_adt()), Err(Hl7BuildError::ClockUnset));
        assert_eq!(build_adt_a03(&sample_adt()), Err(Hl7BuildError::ClockUnset));
        super::kernel::wallclock::install(T0 * 1_000, super::kernel::wallclock::TimeQuality::Ntp);
        let s = String::from_utf8(build_oru_r01(&sample_msg(&obs)).unwrap()).unwrap();
        assert!(s.contains("+0000|"));
        super::kernel::wallclock::reset_for_tests();
    }
```

  - Drop the now-unused `use super::kernel::audit;` and `use std::sync::atomic::Ordering;` from `hl7_gap_tests` only if nothing else in that module uses them. Keep `audit` in `mllp_gap_tests`: the HIPAA gate test uses `security_config`, so check with the compiler.

- [ ] **Step 2: Run them and confirm they fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin gap_tests`. Expected: `error[E0425]: cannot find function `build_ack_at``, and likewise for `build_oru_r01_at`.

- [ ] **Step 3: Implement the HL7 side.** In `src/kernel/hl7.rs`:
  - Replace `write_timestamp` and delete `days_to_ymd`:

```rust
/// Error from the clock-reading builders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hl7BuildError {
    /// Kernel wall clock unset (UCF TIME-001).  MSH-7/EVN-2/OBR-7/OBX-14 must
    /// carry the real time; the previous builder divided an audit *event
    /// counter* by 62.5 MHz and stamped every message ~2026-01-01 (gap review
    /// 2026-09-29, platform-boot-time-power-03, medical-protocols-compliance-01)
    /// — a clinical data-integrity defect.  No message is built instead.
    ClockUnset,
}

/// HL7 v2.5.1 DTM `YYYYMMDDHHMMSS+0000` for `now_unix` (explicit UTC offset).
fn write_timestamp(out: &mut Vec<u8>, now_unix: u64) {
    out.extend_from_slice(&crate::kernel::time_civil::hl7_dtm_utc(now_unix));
}

fn clock_now() -> Result<u64, Hl7BuildError> {
    crate::kernel::wallclock::now_unix_secs().ok_or(Hl7BuildError::ClockUnset)
}
```

  - Rename `pub fn build_oru_r01(msg: &Hl7Message<'_>) -> Vec<u8>` to `pub fn build_oru_r01_at(msg: &Hl7Message<'_>, now_unix: u64) -> Vec<u8>`, and change its three `write_timestamp(&mut out)` calls to `write_timestamp(&mut out, now_unix)`. Then add:

```rust
/// Build `ORU^R01` stamped with the kernel wall clock; refuses while unset.
pub fn build_oru_r01(msg: &Hl7Message<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_oru_r01_at(msg, clock_now()?))
}
```

  - Give `write_adt_msh`, `write_evn` and `write_pv1` a trailing `now_unix: u64` parameter, and pass it to their `write_timestamp` calls.
  - Rename `build_adt_a01`/`build_adt_a03` to `build_adt_a01_at(p, now_unix)`/`build_adt_a03_at(p, now_unix)`, threading `now_unix` into the helpers, and add:

```rust
pub fn build_adt_a01(p: &AdtPatient<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_adt_a01_at(p, clock_now()?))
}

pub fn build_adt_a03(p: &AdtPatient<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_adt_a03_at(p, clock_now()?))
}
```

- [ ] **Step 4: Implement the MLLP side.** In `src/kernel/mllp.rs`:
  - Add to `MllpError`:

```rust
    /// Kernel wall clock unset (UCF TIME-001): an ACK's MSH-7 must be real
    /// time, so no ACK is built (medical-protocols-compliance-01).
    ClockUnset,
```

  - Rename `pub fn build_ack(p: &AckParams<'_>) -> Vec<u8>` to `pub fn build_ack_at(p: &AckParams<'_>, now_unix: u64) -> Vec<u8>`, and change its call to `write_ack_timestamp(&mut out, now_unix);`. Add:

```rust
/// Build an ACK stamped with the kernel wall clock; refuses while unset.
pub fn build_ack(p: &AckParams<'_>) -> Result<Vec<u8>, MllpError> {
    let now = crate::kernel::wallclock::now_unix_secs().ok_or(MllpError::ClockUnset)?;
    Ok(build_ack_at(p, now))
}
```

  - Replace `write_ack_timestamp` and delete `days_to_ymd`:

```rust
fn write_ack_timestamp(out: &mut Vec<u8>, now_unix: u64) {
    out.extend_from_slice(&crate::kernel::time_civil::hl7_dtm_utc(now_unix));
}
```

- [ ] **Step 5: Update the callers.**
  - `src/kernel/mllpd.rs:614`: change `let ack = mllp::build_ack(&mllp::AckParams { .. });` to `let ack = match mllp::build_ack(&mllp::AckParams { .. }) {`, keeping the same field list, and add after the struct literal:

```rust
    }) {
        Ok(a) => a,
        Err(_) => {
            // Wall clock unset (UCF TIME-001): an ACK must carry a real MSH-7.
            // Close WITHOUT acknowledging — HL7 original-mode senders retry an
            // unacknowledged message, so nothing is lost and nothing is falsely
            // timestamped (medical-protocols-compliance-01).  MED's
            // journal-before-AA redesign must keep this branch.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                tick,
                "mllpd",
                "ack-clock-unset",
                "mllp",
                logging::LogOutcome::Denied,
                "connection-closed-no-ack",
            );
            return false;
        }
    };
```

  - `src/kernel/python.rs:9270`: replace `let result = crate::kernel::hl7::build_oru_r01(&msg);` with:

```rust
        // -2 = wall clock unset (UCF TIME-001); the Python shim returns None.
        let result = match crate::kernel::hl7::build_oru_r01(&msg) {
            Ok(r) => r,
            Err(_) => return -2,
        };
```

  - `src/kernel/python.rs:9435`: replace `let ack = crate::kernel::mllp::build_ack(&params);` with:

```rust
        let ack = match crate::kernel::mllp::build_ack(&params) {
            Ok(a) => a,
            Err(_) => return -2, // wall clock unset (UCF TIME-001)
        };
```

  - `src/kernel/cli.rs:11486`: replace `let _payload = kernel::hl7::build_oru_r01(&msg);` with:

```rust
        if kernel::hl7::build_oru_r01(&msg).is_err() {
            write_colored_line_str(
                uart,
                CLI_COLOR_AGENT_INFO,
                "hl7-v2     device clock not set: payload not built (run 'time sync')",
            );
        }
```

  - `src/kernel/cli.rs:33681`: replace `let hl7 = kernel::hl7::build_oru_r01(&msg);` with:

```rust
                let hl7 = match kernel::hl7::build_oru_r01(&msg) {
                    Ok(h) => h,
                    Err(_) => {
                        uart.write_line("medical hl7: device clock not set (run 'time sync'); message not built");
                        return;
                    }
                };
```

- [ ] **Step 6: Clean up the test shim.** Run `grep -rn 'current_tick' src/kernel/hl7.rs src/kernel/mllp.rs`; expect no output. Run `grep -n 'CURRENT_TICK\|fn current_tick' tests/kernel_unit_tests.rs`. If the only hits are inside `pub mod audit` in `mod kernel`, delete the `CURRENT_TICK` static and the `current_tick` fn, together with their doc comment. In the comment at 534-541, replace `` `audit::current_tick` (mllp, hl7), `` with `` `wallclock`/`time_civil` (mllp, hl7 — real modules), ``.

- [ ] **Step 7: Run all the checks.**
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin gap_tests`. Expected: all mllp/hl7 gap tests pass, including the four new ones.
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin kernel_hl7` and `kernel_mllp`. Expected: the inline suites pass.
  - Run `cargo check --target aarch64-unknown-none --features medical-device`, plus the three standard variants. Expected: `Finished`.
  - Run `make test-medical-e2e`. Expected: its existing PASS line (QEMU's PL031 seeds the clock, so ACKs are built).

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/hl7.rs src/kernel/mllp.rs src/kernel/mllpd.rs src/kernel/python.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "fix(hl7): MSH-7/EVN-2/OBR-7/OBX-14/ACK from the wall clock, refuse when unset

Replaces the audit-counter/62.5MHz fabrication with UTC DTM (+0000); mllpd
closes without ACK while the clock is unset so senders retry
(platform-boot-time-power-03, medical-protocols-compliance-01).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 10: Security timers on the monotonic clock, TOTP on the wall clock, and the counter-as-seconds guard

**Files:**
- Modify: `src/kernel/auth/step_up.rs` (84-99 enum; 415-560 `verify_step_up`; 566-590 doc; inline tests 620-763)
- Modify: `src/kernel/auth/session.rs` (866-877)
- Modify: `src/kernel/auth/peer_pin.rs` (306)
- Modify: `src/kernel/rbac.rs` (doc at 538-545)
- Modify: `src/kernel/python.rs` (7981, 8055)
- Modify: `src/kernel/net_policy/mod.rs` (376-398)
- Modify: `src/kernel/webhook.rs` (596)
- Modify: `tests/kernel_unit_tests.rs` (guard)

**Interfaces:** Consumes `wallclock::{monotonic_secs, monotonic_ms, now_unix_secs}`. Produces:

- `step_up::verify_step_up_at(session_token: SessionToken, user_id: u32, code: u32, totp_unix_s: u64, mono_s: u64) -> Result<(), StepUpError>`
- `step_up::verify_step_up(session_token, user_id, code) -> Result<(), StepUpError>`, which reads the clocks itself
- `StepUpError::ClockUnset`

- [ ] **Step 1: Write the failing guard.** Extend `time_consumer_guard_tests`:

```rust
    const PYTHON_RS: &str = include_str!("../src/kernel/python.rs");
    const SESSION_RS: &str = include_str!("../src/kernel/auth/session.rs");
    const PEER_PIN_RS: &str = include_str!("../src/kernel/auth/peer_pin.rs");
    const STEP_UP_RS: &str = include_str!("../src/kernel/auth/step_up.rs");
    const NET_POLICY_RS: &str = include_str!("../src/kernel/net_policy/mod.rs");
    const WEBHOOK_RS: &str = include_str!("../src/kernel/webhook.rs");
    const HL7_RS: &str = include_str!("../src/kernel/hl7.rs");
    const MLLP_RS: &str = include_str!("../src/kernel/mllp.rs");

    #[test]
    fn no_event_counter_used_as_seconds() {
        for (name, src) in [
            ("python.rs", PYTHON_RS),
            ("session.rs", SESSION_RS),
            ("peer_pin.rs", PEER_PIN_RS),
            ("step_up.rs", STEP_UP_RS),
            ("net_policy/mod.rs", NET_POLICY_RS),
            ("webhook.rs", WEBHOOK_RS),
            ("hl7.rs", HL7_RS),
            ("mllp.rs", MLLP_RS),
        ] {
            assert!(!src.contains("current_tick() as u64"), "{name}: audit event counter used as seconds");
            assert!(!src.contains("audit::current_tick()"), "{name}: audit event counter used as a clock");
            assert!(!src.contains("62_500_000"), "{name}: fabricated counter frequency");
        }
        assert!(STEP_UP_RS.contains("pub fn verify_step_up_at("));
        assert!(STEP_UP_RS.contains("StepUpError::ClockUnset"));
    }
```

- [ ] **Step 2: Run it and confirm it fails.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `FAILED ... python.rs: audit event counter used as seconds`.

- [ ] **Step 3: Split the step-up clocks.**
  - In `StepUpError`, add:

```rust
    /// The kernel wall clock is unset (UCF TIME-001): an RFC 6238 TOTP step
    /// cannot be computed, so verification fails closed.
    ClockUnset,
```

  - Rename the existing `pub fn verify_step_up(session_token, user_id, code, now_s)` to `pub fn verify_step_up_at(session_token: SessionToken, user_id: u32, code: u32, totp_unix_s: u64, mono_s: u64)`. Inside it:
    - `locked_until > now_s` → `locked_until > mono_s`;
    - the `verify_code(user_id, &secret_copy, code, now_s, ...)` argument `now_s` → `totp_unix_s`;
    - `now_s.saturating_add(LOCKOUT_SECS)` → `mono_s.saturating_add(LOCKOUT_SECS)`;
    - `record_grant(&session_token, now_s)` → `record_grant(&session_token, mono_s)`.
  - Replace the doc paragraph at 421-422 with:

```rust
/// `totp_unix_s` is wall-clock Unix seconds for the RFC 6238 step;
/// `mono_s` is kernel::wallclock::monotonic_secs() for the lockout and grant
/// timestamps, so a wall-clock correction can neither lift a lockout nor
/// stretch a grant (gap review 2026-09-29, security-crypto-trust-v03: both
/// were previously clocked by the audit *event counter*).
```

  - Add a new wrapper above `verify_step_up_at`:

```rust
/// Production entry point: reads both clocks itself and fails closed while
/// the wall clock is unset (UCF TIME-001).
pub fn verify_step_up(session_token: SessionToken, user_id: u32, code: u32) -> Result<(), StepUpError> {
    let Some(totp_unix_s) = crate::kernel::wallclock::now_unix_secs() else {
        audit_log(
            user_id,
            AuditAction::MfaVerify,
            "step_up_clock_unset",
            AuditResult::Denied,
            crypto::crc32(&user_id.to_le_bytes()),
        );
        return Err(StepUpError::ClockUnset);
    };
    verify_step_up_at(session_token, user_id, code, totp_unix_s, crate::kernel::wallclock::monotonic_secs())
}
```

  - In the doc of `has_recent_step_up` (566-572), state that `now_s` is `wallclock::monotonic_secs()`.
  - In the inline tests, replace every `verify_step_up(tok, <uid>, <code>, <t>)` with `verify_step_up_at(tok, <uid>, <code>, <t>, <t>)`. Enumerate the call sites with `grep -n 'verify_step_up(' src/kernel/auth/step_up.rs`.

- [ ] **Step 4: Move the other auth callers to the monotonic clock.**
  - `python.rs:7981` and `python.rs:8055`: `let now_s = crate::kernel::audit::current_tick() as u64;` → `let now_s = crate::kernel::wallclock::monotonic_secs();`, with the comment `// Session/step-up timers are elapsed-time controls: monotonic seconds, never the audit event counter (security-crypto-trust-v03, UCF TIME-001).`
  - `session.rs:870-876`: the doc line becomes "Records `now_s` = `kernel::wallclock::monotonic_secs()`"; the body line becomes `let now_s = crate::kernel::wallclock::monotonic_secs();`.
  - `peer_pin.rs:306`: `let now_s = crate::kernel::wallclock::monotonic_secs();`.
  - `rbac.rs` doc (543): "`now_s` is `kernel::wallclock::monotonic_secs()`".

- [ ] **Step 5: Move the deny-audit bucket to milliseconds.** In `net_policy/mod.rs`:
  - Replace `const DENY_PERIOD_TICKS: u32 = 4096; // ~1 second at typical audit-tick rate` with `const DENY_PERIOD_MS: u64 = 1_000; // UCF TIME-001: real time, not audit events`.
  - Change the `#[cfg(not(test))] fn current_tick_u64()` body to `crate::kernel::wallclock::monotonic_ms()`.
  - In `try_consume_deny_budget`, replace `>= DENY_PERIOD_TICKS as u64` with `>= DENY_PERIOD_MS`.
  - Update the comment at 379 to name `DENY_PERIOD_MS`.
  - Keep the `#[cfg(test)]` counter variant as is.

- [ ] **Step 6: Take the webhook timestamp from the wall clock.** At `webhook.rs:596`, change `timestamp: crate::kernel::audit::current_tick(),` to:

```rust
                // Unix seconds from the wall clock; 0 = clock unset (UCF TIME-001).
                timestamp: crate::kernel::wallclock::now_unix_secs()
                    .map_or(0, |s| s.min(u32::MAX as u64) as u32),
```

- [ ] **Step 7: Run all the checks.**
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_consumer_guard`. Expected: `ok. 4 passed`.
  - Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_policy`. Expected: the existing tests pass.
  - Run the three `cargo check` variants. Expected: `Finished`.
  - Run `make test-cli`. Expected: `test-cli: PASS`.
- [ ] **Step 8: Commit.**

```bash
git add src/kernel/auth/step_up.rs src/kernel/auth/session.rs src/kernel/auth/peer_pin.rs src/kernel/rbac.rs src/kernel/python.rs src/kernel/net_policy/mod.rs src/kernel/webhook.rs tests/kernel_unit_tests.rs
git commit -m "fix(auth): session/lockout/step-up timers on monotonic time, TOTP on wall clock

The audit event counter clocked idle logoff, MFA lockout and grant TTL, so
generating events lifted a lockout (security-crypto-trust-v03); TOTP now
fails closed while the clock is unset; source guard forbids regressions.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 11: MicroPython `time`: real monotonic ticks and the quality flag

**Files:**
- Modify: `src/kernel/time_service.rs` (add the FFI exports)
- Modify: `micropython_port/nexusai_mp.c` (`_time` block, 3966-4038)
- Modify: `micropython_port/qstrdefsport.h`
- Modify: `micropython_port/time.py`, `micropython_port/utime.py`
- Create: `tests/python/test_time_shim.py`
- Modify: `tests/python/run_python_tests.sh` (`HOST_ONLY_TESTS`)
- Modify: `tools/time_test/run_time_qemu.sh` (Python batch)

**Interfaces:** Consumes `wallclock::{monotonic_ms, quality}`. Produces the C ABI `nexusai_time_ticks_ms() -> u32` and `nexusai_time_quality() -> u32`, `_time.ticks_ms()`, `_time.quality()`, and in `time.py`: `ticks_ms()`, `ticks_diff()` and `time_quality()`.

- [ ] **Step 1: Write the failing test.** Create `tests/python/test_time_shim.py` (CPython; the MicroPython runner skips it):

```python
"""CPython test of micropython_port/time.py against a fake _time (UCF TIME-001).

Run: python3 tests/python/test_time_shim.py
"""
import importlib.util
import pathlib
import sys
import types
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_time(fake):
    sys.modules["_time"] = fake
    spec = importlib.util.spec_from_file_location("nx_time", ROOT / "micropython_port" / "time.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TimeShimTest(unittest.TestCase):
    def fake(self, ticks, quality, now):
        m = types.ModuleType("_time")
        m.time = lambda: now
        m.localtime = lambda *a: (1970, 1, 1, 0, 0, 0, 3, 1)
        m.ticks_ms = lambda: ticks
        m.quality = lambda: quality
        return m

    def test_ticks_come_from_kernel_monotonic_not_wall_clock(self):
        t = load_time(self.fake(ticks=123_456, quality=0, now=0))
        self.assertEqual(t.ticks_ms(), 123_456)  # not time()*1000 == 0

    def test_ticks_diff_is_wrap_aware(self):
        t = load_time(self.fake(ticks=0, quality=0, now=0))
        self.assertEqual(t.ticks_diff(5, (1 << 30) - 5), 10)
        self.assertEqual(t.ticks_diff((1 << 30) - 5, 5), -10)

    def test_time_quality_names(self):
        for code, name in [(0, "unset"), (1, "rtc"), (2, "ntp"), (3, "manual"), (9, "unset")]:
            t = load_time(self.fake(ticks=0, quality=code, now=0))
            self.assertEqual(t.time_quality(), name)


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run it and confirm it fails.** Run `python3 tests/python/test_time_shim.py`. Expected: `FAIL: test_ticks_come_from_kernel_monotonic_not_wall_clock (... 0 != 123456)` and `AttributeError: module 'nx_time' has no attribute 'time_quality'`.

- [ ] **Step 3: Implement the shims.**
  - Append to `src/kernel/time_service.rs`:

```rust
/// MicroPython `_time.ticks_ms()`: monotonic ms since boot, wrapping at 2^30
/// (MicroPython ticks convention).  Replaces time.py's `time()*1000`, which
/// was 0 until NTP and had 1 s resolution (UCF TIME-001).
#[no_mangle]
pub extern "C" fn nexusai_time_ticks_ms() -> u32 {
    (wallclock::monotonic_ms() & ((1 << 30) - 1)) as u32
}

/// MicroPython `_time.quality()`: `TimeQuality` code (0 unset, 1 rtc,
/// 2 ntp, 3 manual).
#[no_mangle]
pub extern "C" fn nexusai_time_quality() -> u32 {
    wallclock::quality() as u32
}
```

  - In `micropython_port/nexusai_mp.c`, after `MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(mp_time_localtime_obj, ...)`, add:

```c
// UCF TIME-001: real monotonic ticks + wall-clock quality from the kernel.
extern unsigned int nexusai_time_ticks_ms(void);
extern unsigned int nexusai_time_quality(void);

// _time.ticks_ms() → int (monotonic ms since boot, wraps at 2^30)
static mp_obj_t mp_time_ticks_ms(void) {
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)nexusai_time_ticks_ms());
}
MP_DEFINE_CONST_FUN_OBJ_0(mp_time_ticks_ms_obj, mp_time_ticks_ms);

// _time.quality() → int (0 unset, 1 rtc, 2 ntp, 3 manual)
static mp_obj_t mp_time_quality(void) {
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)nexusai_time_quality());
}
MP_DEFINE_CONST_FUN_OBJ_0(mp_time_quality_obj, mp_time_quality);
```

    Then add `{ MP_ROM_QSTR(MP_QSTR_ticks_ms), MP_ROM_PTR(&mp_time_ticks_ms_obj) },` and `{ MP_ROM_QSTR(MP_QSTR_quality), MP_ROM_PTR(&mp_time_quality_obj) },` to `time_module_globals_table`.
  - In `micropython_port/qstrdefsport.h`, add `Q(ticks_ms)` and `Q(quality)` next to `Q(localtime)`. They are harmless if the scanner already extracts them.
  - Replace `micropython_port/time.py`. Keep the tab indentation.

```python
# time -- NexusAI OS time shim for MicroPython bare-metal (UCF TIME-001)
#
# time()/localtime() come from the kernel wall clock via _time (0 while the
# clock is unset — check time_quality()).  ticks_ms() is the kernel MONOTONIC
# clock (never steps, 1 ms resolution, wraps at 2^30); it used to be derived
# from time()*1000, which was 0 until NTP and had 1 s resolution.
from _time import time, localtime

try:
	from _time import ticks_ms as _ticks_ms, quality as _quality
except ImportError:  # kernel built before the TIME-001 FFI
	_ticks_ms = None
	_quality = None

_TICKS_PERIOD = 1 << 30
_TICKS_HALF = 1 << 29
_QUALITY = ('unset', 'rtc', 'ntp', 'manual')
_soft_ticks = 0


def ticks_ms():
	global _soft_ticks
	if _ticks_ms is not None:
		return _ticks_ms()
	_soft_ticks = (_soft_ticks + 16) % _TICKS_PERIOD
	return _soft_ticks


def ticks_diff(a, b):
	d = (int(a) - int(b)) % _TICKS_PERIOD
	return d - _TICKS_PERIOD if d >= _TICKS_HALF else d


def time_quality():
	if _quality is None:
		return 'unset' if time() == 0 else 'ntp'
	q = _quality()
	return _QUALITY[q] if 0 <= q < len(_QUALITY) else 'unset'
```

  - In `micropython_port/utime.py`, replace `ticks_ms`/`ticks_diff` with a native-first version. `_time` is a built-in module, so importing it at load time is safe:

```python
try:
	from _time import ticks_ms as _native_ticks_ms  # UCF TIME-001 monotonic
except ImportError:
	_native_ticks_ms = None

_TICKS_PERIOD = 1 << 30
_TICKS_HALF = 1 << 29


def ticks_ms():
	global _last_ticks_ms
	if _native_ticks_ms is not None:
		return _native_ticks_ms()
	# Lightweight monotonic software ticker (host / pre-FFI kernels).
	_last_ticks_ms = (_last_ticks_ms + 16) % _TICKS_PERIOD
	return _last_ticks_ms


def ticks_diff(a, b):
	d = (int(a) - int(b)) % _TICKS_PERIOD
	return d - _TICKS_PERIOD if d >= _TICKS_HALF else d
```

  - Add `"test_time_shim.py"` to `HOST_ONLY_TESTS` in `tests/python/run_python_tests.sh`.
  - In `tools/time_test/run_time_qemu.sh`, append a batch to the `rtc_ntp` case after the sync batch: `'python -c "import time; print(time.time_quality(), time.time() > 1936779000, time.ticks_ms() > 0)"\n'`. Then add `expect rtc_ntp 'ntp True True'`.

- [ ] **Step 4: Run all the checks.**
  - Run `python3 tests/python/test_time_shim.py`. Expected: `OK` (3 tests).
  - Run `make build-with-micropython`. Expected: build succeeds.
  - Run `make test-time`. Expected: `test-time: PASS`.
  - Run `make test-gui-python-ci`. Expected: its existing PASS output. `gui.py` has its own `monotonic_ms` source and does not use `time.ticks_ms`.
- [ ] **Step 5: Commit.**

```bash
git add src/kernel/time_service.rs micropython_port/nexusai_mp.c micropython_port/qstrdefsport.h micropython_port/time.py micropython_port/utime.py tests/python/test_time_shim.py tests/python/run_python_tests.sh tools/time_test/run_time_qemu.sh
git commit -m "feat(python): time.ticks_ms from the kernel monotonic clock, time.time_quality()

ticks_ms was time()*1000 (0 until NTP, 1 s resolution); utime was a fake
+16/call ticker (UCF TIME-001).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 12: UCF TIME-001 and operator/API documentation

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml`. Insert a new "Time" section after `LOG-005`, which ends ~938, and update the `LOG-001` `current_state.notes`.
- Regenerate: `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/ISO27001_SOA.md`, `docs/compliance/RISK_TREATMENT_PLAN.md` (via `--emit`)
- Create: `docs/architecture/time-service.md`
- Modify: `HANDBOOK.md` (new "### 7.6 Time and clock" after "### 7.5 Network policy", ~1017)
- Modify: `README.md` (new "### Time and clock" at the end of "## Run (QEMU)", before "## gRPC Client Example", ~909)
- Modify: `docs/python_api/time.md`, `docs/python_api/utime.md`, `docs/python_api/hl7.md`, `docs/python_api/mllp.md`

**Interfaces:** Consumes C-UCFCHECK (TRUTH). Produces UCF control `TIME-001`.

- [ ] **Step 1: Confirm the gap.** Run `grep -c "A.8.17" docs/compliance/ISO27001_SOA.md`. Expected: `0`, because the finding platform-boot-time-power-21 still stands.

- [ ] **Step 2: Add the control.** Insert into `UCF_CONTROLS.yaml`:

```yaml
# ============================================================
# Time — trusted wall clock (gap review 2026-09-29, theme T1)
# ============================================================
- id: TIME-001
  title: Trusted, monitored wall-clock time for audit records, protocol timestamps and auth timers
  family: Logging & Audit
  type: preventive
  owner: platform-engineering
  description: |
    One kernel wall clock (src/kernel/wallclock.rs) with an explicit quality flag
    (unset / rtc / ntp / manual). Seeded at boot from the board RTC (HYM8563 on the
    Orange Pi 5B, PL031 on QEMU virt), disciplined by SNTP with origin-nonce, RTT,
    era, build/persisted floor and >=2-source agreement checks, written back to the
    RTC, and never fabricated: calendar-time consumers (audit chain v2, security log,
    HL7 MSH-7/EVN-2/OBR-7/OBX-14/ACK, TOTP, cloud request signing, UI clocks) use it
    with its quality or fail closed while unset. Elapsed-time controls (session idle
    and absolute timeout, MFA lockout, step-up TTL, deny-audit bucket) use the
    monotonic clock, which never steps. Every step and rejection is audited (TIME_SET).
  frameworks:
    soc2: [CC7.2]
    iso_27001: [A.8.17, A.8.15]
    hipaa: ["164.312(b)"]
    iec_81001_5_1: ["5.4.6"]
    fda_premarket: ["VI.F audit trail"]
  implementation: |
    src/kernel/{time_civil,time_policy,wallclock,time_service,ntp,audit_record}.rs;
    src/drivers/{rtc_pl031,rtc_hym8563,rtc_hym8563_regs}.rs; CLI
    `time status|now|sync|rtc|set|server|auto|diag`; design record
    docs/architecture/time-service.md.
  test_procedure: |
    1. cargo test --test kernel_unit_tests --target aarch64-apple-darwin time_ (calendar,
       SNTP validation/era/agreement/floor, wallclock seqlock) plus rtc_driver,
       audit_record, gap_tests, time_consumer_guard.
    2. make test-time (QEMU: RTC seed, below-floor rejection, SNTP sync against a local
       responder, spoofed-origin rejection, audit.log utc= stamps, Python time_quality).
    3. Board batch TIME-B1..B8 in docs/superpowers/plans/2026-09-29-gap-time-service.md.
  evidence_artifact:
    - "src/kernel/wallclock.rs"
    - "src/kernel/time_service.rs"
    - "src/kernel/time_policy.rs"
    - "tools/time_test/run_time_qemu.sh"
    - "docs/architecture/time-service.md"
  frequency: continuous
  automation_status: planned
  customer_inheritable: true
  current_state:
    status: partial
    notes: "Wall clock, RTC seeding, SNTP discipline, audit/log stamping and consumer fail-closed paths implemented and host/QEMU tested. Open: SNTP is unauthenticated (no NTS, RFC 8915) — mitigated by origin nonce, >=2-source agreement, 1-day unquorate step limit and a floor; the persisted floor file is CRC-checked only (EFS2 data integrity is the EFS2 workstream); HYM8563 path awaits board verification (TIME-B1..B5); NTP server list is RAM-only until signed config (C-SIGNEDCONF) exists; make test-time is not yet in CI (CI workstream); X.509 validity enforcement is EGRESS; EFS2 mtimes are still boot-relative (EFS2)."
    references: ["src/kernel/wallclock.rs", "src/kernel/time_service.rs", "tools/time_test/run_time_qemu.sh", "docs/architecture/time-service.md"]
  remediation:
    sub_project: SP-2
    target_quarter: 2026-Q4
    effort_pd: 3
```

  Append to `LOG-001` `current_state.notes`: `" Entries are stamped with wall-clock Unix seconds + TimeQuality in the v2 chain record (TIME-001); exported views (mgmt API, Python export, proto/OpenAPI, SIEM schema) do not yet carry the stamp (AUDIT workstream)."`

- [ ] **Step 3: Write `docs/architecture/time-service.md`.** Use these sections and this content:
  1. **Purpose.** Cites UCF TIME-001, ISO 27001 A.8.17 and HIPAA §164.312(b).
  2. **Components.** One paragraph per file from the File Structure table.
  3. **Quality flag semantics.** A table:

| Quality | Set by | Trust | Consumers may... |
|---|---|---|---|
| unset | boot default | none | calendar consumers refuse (HL7/MLLP no build, cloud `ClockUnset`, TOTP `ClockUnset`, UI "TIME NOT SET") |
| rtc | boot seed from HYM8563/PL031 | battery-backed, drifts (±2 ppm class), VL-checked | use, recording `tq=rtc` |
| ntp | quorum SNTP | network-attested, unauthenticated | use |
| manual | `time set … CONFIRM` | operator-attested, audited | use, recording `tq=manual` |

  4. **Trust rules.** Build floor (HEAD commit time), persisted floor (`/var/lib/time.floor`, NXTF + CRC, 1-day slack, rewritten at ≥1 h steps), 20-year ceiling, RTC seeds only an unset clock, NTP quorum = min(2, configured) with a 1-day unquorate step limit, origin nonce, 2 s RTT cap, RFC 5905 era pivot.
  5. **Consumer rules.** Elapsed time → `monotonic_*`; calendar → `now_unix_*` with `None` = refuse; record `quality()`.
  6. **Residual risks and decisions.**
     - Unauthenticated SNTP (NTS deferred; clinic-internal NTP server recommended).
     - Floor file is not authenticated (EFS2).
     - RTC battery absence → unset at cold boot until NTP.
     - The periodic SNTP wait is a blocking spin until SVC lands.
     - `power.rs` SP805 base = PL031 (FAULT).
  7. **Board facts.** HYM8563 @ I2C6 0x51 (DTS lines), shared with ES8388 @0x10, Linux driver citation, `board-verify` status.
  8. **Operator commands.** Each `time` verb with one example line of output, taken verbatim from Task 7.

- [ ] **Step 4: Write the HANDBOOK section.** Add "### 7.6 Time and clock":

```markdown
### 7.6 Time and clock

The device keeps one wall clock with a *quality*: `unset`, `rtc`, `ntp` or
`manual` (UCF TIME-001, `docs/architecture/time-service.md`). At boot it is
seeded from the board RTC (HYM8563 on the Orange Pi 5B; fit the RTC coin cell
or the clock is `unset` after every power loss) and, 60 s after boot and hourly
thereafter, disciplined by SNTP. While it is `unset`, HL7/MLLP messages and
ACKs are not built (MLLP senders will retry), cloud uploads are refused,
MFA step-up fails closed and the screen clock reads `TIME NOT SET`. Audit and
security-log lines always record `utc=` and `tq=`.

| Command | Purpose |
|---|---|
| `time status` | Current time, source, floor, RTC state, last sync, next attempt |
| `time sync` | Query the configured NTP servers now (needs 2 agreeing when ≥2 configured) |
| `time rtc` | Read the hardware RTC without changing the wall clock |
| `time set 2026-10-01T12:00:00Z CONFIRM` | Operator-attested UTC time (audited; also written to the RTC) |
| `time server 192.0.2.10[:123] …` / `time server default` | Use site NTP servers (up to 3, RAM-only) / restore defaults |
| `time auto on|off` | Enable/disable periodic sync |
| `time diag` | Network/DNS/UDP readiness for NTP |

For clinical deployments point the device at a site NTP server
(`time server <ip>`) — public-pool SNTP is unauthenticated.
```

- [ ] **Step 5: Write the README section.** Add "### Time and clock" with three lines: the boot RTC seed, `time status`/`time sync`, and a pointer to HANDBOOK §7.6 and `make test-time`.

- [ ] **Step 6: Update the Python API docs.**
  - `docs/python_api/time.md`: `time()` returns 0 while `time_quality() == 'unset'`; `ticks_ms()` is kernel monotonic milliseconds that wrap at 2^30; `ticks_diff()` is wrap-aware; new `time_quality()` returns one of `'unset'|'rtc'|'ntp'|'manual'`.
  - `docs/python_api/utime.md`: `ticks_ms` is native monotonic when available.
  - `docs/python_api/hl7.md` and `docs/python_api/mllp.md`: `build_oru_r01`/`build_ack` return `None` while the device clock is unset; timestamps are UTC with a `+0000` offset.

- [ ] **Step 7: Regenerate and check.** Run `python3 tools/compliance/ucf_export.py --emit`, then `python3 tools/compliance/ucf_export.py --check`. Expected: `--check` exits 0. Then `grep -c "A.8.17" docs/compliance/ISO27001_SOA.md` should print `1`.

- [ ] **Step 8: Commit.**

```bash
git add docs/compliance/UCF_CONTROLS.yaml docs/compliance/COMPLIANCE_SOC2_CONTROLS.md docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/RISK_TREATMENT_PLAN.md docs/architecture/time-service.md HANDBOOK.md README.md docs/python_api/time.md docs/python_api/utime.md docs/python_api/hl7.md docs/python_api/mllp.md
git commit -m "docs(compliance): add TIME-001 (A.8.17) and document the time service

UCF control + regenerated views, architecture/trust record, HANDBOOK 7.6
operator guide, Python API updates (platform-boot-time-power-21/-v06).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

  Only add the regenerated files that `--emit` actually changed. Check with `git status --porcelain`.

---

## Board verification batch

All TIME board checks fit in **one flash plus one cold power cycle**. The image is the standard kernel-only reflash, which keeps the model blob. `board-orangepi-5b` now pulls in `rtc-hym8563`.

```bash
make flash-orangepi-5b-llm-kernel FLASH_DISK=/dev/diskN
picocom -b 1500000 --flow n --databits 8 --parity n --stopbits 1 /dev/cu.usbserial-0001
```

Before starting, run `lsof /dev/cu.usbserial-0001` and free the port if something holds it. Save the full transcript to `.state/board/time-B-<date>.log` so SOAK/COMPLY can archive it.

| ID | Command / action | Expected output | If it fails, it means |
|---|---|---|---|
| TIME-B1 | Boot and watch the boot log | `nexusai: time rtc=hym8563 error=integrity-lost floor=2026-…` on a never-set or battery-less board, **or** `… value=<≈ real UTC> decision=accept …` | `error=bus`: I2C6 does not reach 0x51 → go to B2. `value=… decision=below-floor`: the RTC holds an old date → B4 fixes it. |
| TIME-B2 | `say probe` | `  probe=ACK (codec present)` (unchanged) | If ES8388 ACKs but B1 said `bus`, the RTC address or part differs from the DT: capture the `time rtc` output and stop. If both fail, the mux/gate path regressed. |
| TIME-B3 | `time rtc` | `time: rtc hym8563 <iso>` or `time: rtc hym8563 error=integrity-lost` | Same as B1. |
| TIME-B4 | `time set <current UTC, e.g. 2026-10-01T12:00:00Z> CONFIRM` | `time: set source=manual` then `time: <iso> source=manual` | `set refused (below-floor)`: the build floor is later than the entered time, so check `time status` floor. |
| TIME-B5 | Wait 10 s, then `time rtc` | `time: rtc hym8563 <B4 time + ~10 s>`; VL cleared | Still `integrity-lost` means the write did not land: STOP-bit sequence or write path. |
| TIME-B6 | `time status` | `time: … source=manual`, `  rtc: hym8563 last=<iso>`, `  ntp: …` lines | Missing lines: CLI regression. |
| TIME-B7 | *(needs NET merged)* `time sync` then `time status` | `time: synced source=ntp agreeing=2/2 …` or `3/2`; `source=ntp`; the RTC is written back | Without NET: `sync failed (network is down / DNS …)` is expected. With NET: `NoQuorum` → check the site firewall for UDP/123; use `time server <site ip>`. |
| TIME-B8 | `cat /var/log/audit.log`, looking at the last 5 lines | Lines start `utc=2026-…Z tq=manual` or `tq=ntp`; a `action=set target=wall_clock` line exists | `utc=unset` after B4: the logging stamp is not wired. |
| TIME-B9 | **Cold power cycle**: unplug for ≥10 s, replug, and watch the boot | With coin cell: `rtc=hym8563 value=<≈ real UTC> decision=accept`. Without: `error=integrity-lost` | A value with a coin cell fitted but wrong by hours means oscillator/battery trouble; record the drift for SOAK. |

B1-B8 need no network except B7. B9 records the operationally important answer: does the fielded unit keep time across power loss?

---

## Handoffs and out of scope

- **NET.**
  - `dns::send_udp_packet` still addresses `gateway_mac()`. NTP on the 5B needs NET's `next_hop`/`resolve_mac` in that path (C-NET).
  - Please parse DHCP option 42 and call `ntp::set_dhcp_servers(&[[u8; 4]])` on lease and renew.
- **SVC.**
  - `dns::poll_udp_response_inner` (shared by DNS and SNTP) is still a spin loop. Converting it to a deadline-based wait (networking-17) also covers `time_service::poll()`, which runs inside `task_service_io` and is skipped while Python/GUI is foreground.
  - The source-IP/port mismatch branch drops UDP rather than re-injecting it (single RX owner).
- **AUDIT.**
  - Carry the wall stamp through every export via `AUDIT_LOG.export_recent_stamped`: `mgmt_api.rs:258-266`, `python.rs:7733-7790` (16-byte record), `docs/api/proto/nexusai_audit_v1.proto:36`, `docs/api/openapi.json:92`, `SIEM_ALERT_RULES.md:28`.
  - Build a host verifier for the v2 chain record (`audit_record.rs` layout, `/var/log/audit.format`).
  - Keep the `wall_stamp` field when moving to keyed HMAC.
  - Date-based retention (`LOG_RETENTION_POLICY.md`) is now possible.
- **EFS2.**
  - Re-base mtimes on `wallclock::now_unix_secs()` (`fs.rs:604-622`, `2081-2088`).
  - Authenticated storage for `/var/lib/time.floor` comes with EFS2's per-extent AEAD.
- **EGRESS.**
  - X.509 validity (platform-boot-time-power-04, security-crypto-trust-01) should consume C-TIME and fail closed on `None`.
  - Keep the configured NTP servers reachable under default-deny (the `main.rs:3776-3790` pre-allow list includes the three NTP hosts).
- **MED.** The mllpd "no ACK while the clock is unset" branch (Task 9) must survive the journal-before-AA redesign.
- **CONSOLE.**
  - Gate `time set`, `time server` and `time auto` as privileged verbs and attribute them to the operator.
  - The idle lock uses `wallclock::monotonic_secs()`.
- **FAULT.**
  - `power.rs:39` `SP805_BASE = 0x0901_0000` is the QEMU **PL031 RTC** (`qemu/hw/arm/virt.c:190`); QEMU virt has no SP805. Arming it writes PL031 RTCLR (SP805 CONTROL @0x08) and reloads the RTC. Do not arm SP805 at that address.
  - Stamp reset-reason records with `wallclock::audit_stamp()`.
- **CI.**
  - Add `make test-time` to the Linux QEMU job.
  - Mount `auth/{session,step_up,mfa}.rs` with C-AUDITSHIM so `verify_step_up_at`/`ClockUnset` get executing tests (today the step-up inline tests never compile on any target).
  - Run `tests/python/test_time_shim.py`.
- **TRUTH.**
  - Correct `SECURITY.md:90` ("No DNS support") and add a time-source trust statement pointing at `docs/architecture/time-service.md`.
  - Add the ISO 14971 hazard "incorrect/unset device time → mis-dated clinical record" with TIME-001 as the control.
- **BOARD.** Confirm from each board's DT whether the Orange Pi 5 Plus, 5 Ultra and AI Station carry an HYM8563 at I2C6/0x51. Add `rtc-hym8563` to those bundles only with that evidence.
- **SOAK.** Record RTC drift over the soak run (`time rtc` vs `time status` hourly).
- **Deferred (not in any task):**
  - NTS (RFC 8915) authenticated time.
  - A persisted NTP server list (needs KEYS' C-SIGNEDCONF).
  - Leap-second smearing policy (Google smears; within the 2 s agreement window).
  - Time zones for UI display (UTC only).

## Open decisions for the owner

1. **MLLP when the clock is unset: no ACK, or an ACK with an empty MSH-7?** Recommendation: **no ACK, close the connection** (as implemented in Task 9). HL7 original-mode senders retry, so nothing is lost and nothing carries a false time. An ACK with a null MSH-7 violates MSH-7's required usage, and many receivers reject it.
2. **Default NTP quorum.** Recommendation: **require 2 agreeing sources whenever ≥2 servers are configured**. A single configured server is accepted alone. A single unquorate source may still slew an already-set clock by up to 1 day. For clinics, configure one site NTP server.
3. **Periodic auto-sync while the SNTP wait is still a blocking spin.** Recommendation: **on by default** (first attempt at 60 s, hourly, backoff to 1 h on failure), with `time auto off` as the escape hatch. A few seconds of console stall per hour is preferable to drifting audit time. Revisit once SVC lands.
4. **Fit an RTC coin cell on fielded 5B units.** Recommendation: **yes**. Without it every cold boot is `unset` until NTP succeeds, which blocks HL7/cloud/TOTP. TIME-B9 records whether the bench unit has one.
5. **HL7 DTM with an explicit `+0000` offset.** Recommendation: **yes** (implemented). It is valid HL7 v2.5.1 TS/DTM, and it removes the local-versus-UTC ambiguity. Confirm that no downstream interface engine insists on offset-less DTM.
6. **`time set` before console authentication exists.** Recommendation: **ship it audited** (TIME_SET entry + security-log line), and have CONSOLE gate it. Without a manual path, a site with no NTP reachability has no way to set the time at all.
