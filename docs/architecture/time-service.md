# Kernel time service

Design record for the kernel wall clock (gap review 2026-09-29, theme T1;
plan `docs/superpowers/plans/2026-09-29-gap-time-service.md`).

## 1. Purpose

Audit records, HL7/MLLP timestamps, TOTP steps, cloud request signatures and
session timers all need to know what time it is. Before this work the kernel
had no wall clock: `audit::current_tick()` is an event counter, and it was
consumed as seconds and divided by 62.5 MHz to fabricate dates around
2026-01-01. The time service gives the kernel one trusted clock with an
explicit quality flag, and it never invents a date.

Controls: UCF **TIME-001** (ISO 27001 A.8.17 clock synchronisation, HIPAA
§164.312(b) audit controls), with LOG-001/LOG-003 for the audit stamp.

## 2. Components

- **`src/kernel/time_civil.rs`** holds pure UTC calendar math (proleptic
  Gregorian) and the wire formatters: ISO-8601 `YYYY-MM-DDTHH:MM:SSZ`, HL7 DTM
  `YYYYMMDDHHMMSS+0000`, SigV4 date/datetime, plus a strict ISO parser.
  Host-tested.
- **`src/kernel/time_policy.rs`** holds the pure trust policy:
  - `TimeQuality` and audit stamp packing
  - SNTP request/reply wire format and validation
  - NTP era resolution (RFC 5905 pivot)
  - plausibility, step and quorum decisions, agreement clustering
  - retry backoff
  - the persisted floor record (NXTF + CRC32)

  Host-tested.
- **`src/kernel/wallclock.rs`** is contract C-TIME. It holds a seqlocked anchor
  (Unix ms at a monotonic ms, plus quality), the CNTVCT-derived monotonic clock
  (never steps) and the floor. `now_unix_secs()` returns `None` while unset.
- **`src/kernel/time_service.rs`** is the only writer of the wall clock. It:
  - seeds from the RTC at boot
  - runs SNTP sync with quorum
  - handles operator manual set
  - writes back to the RTC
  - persists the floor
  - runs the periodic poll
  - reports status
  - emits `TIME_SET` audit entries
  - provides the MicroPython FFI (`_time.ticks_ms`, `_time.quality`)
- **`src/kernel/ntp.rs`** is SNTP transport only: origin nonce, exact
  source-port wait, RTT, and server selection (operator > DHCP option 42 >
  defaults).
- **`src/kernel/audit_record.rs`** is the v2 audit chain record, which carries
  the 8-byte wall stamp inside the hash chain.
- **`src/drivers/rtc_pl031.rs`** is the QEMU virt PL031 RTC at `0x0901_0000`.
- **`src/drivers/rtc_hym8563_regs.rs`** is the pure HYM8563 register codec: BCD,
  the VL integrity bit, and the 2000–2099 range.
- **`src/drivers/rtc_hym8563.rs`** is the Orange Pi 5B HYM8563 transport
  (I2C6, feature `rtc-hym8563`).

## 3. Quality flag semantics

| Quality | Set by | Trust | Consumers may... |
|---|---|---|---|
| unset | boot default | none | Calendar consumers refuse: HL7/MLLP messages are not built, cloud returns `ClockUnset`, TOTP returns `ClockUnset`, the UI shows "TIME NOT SET" |
| rtc | boot seed from HYM8563/PL031 | Battery-backed; drifts (±2 ppm class); VL-checked | Use it, recording `tq=rtc` |
| ntp | quorum SNTP | Network-attested; unauthenticated | Use it |
| manual | `time set … CONFIRM` | Operator-attested; audited | Use it, recording `tq=manual` |

## 4. Trust rules

- **Build floor.** The HEAD commit time (`NEXUSAI_BUILD_EPOCH`, from
  `SOURCE_DATE_EPOCH` or `git log -1`). No source may set a time earlier than
  this.
- **Persisted floor.** Stored in `/var/lib/time.floor` as an NXTF record with a
  CRC. It allows 1 day of slack and is rewritten on steps of an hour or more.
  It stops a reset device from being walked backwards across reboots.
- **Ceiling.** At most 20 years ahead of the floor.
- **RTC seeding.** The RTC seeds only an *unset* clock. It never overrides NTP
  or manual time.
- **NTP quorum.** Requires min(2, configured servers) agreeing sources. A
  single unquorate source may step an already-set clock by at most 1 day.
- **Reply validation.** The origin nonce must echo, RTT must be ≤ 2 s, and
  kiss-o'-death, LI=3, bad mode or version, and zero transmit timestamps are
  rejected. The NTP era is resolved against the floor, which keeps it correct
  after 2036.

## 5. Consumer rules

- **Elapsed time** (session idle/absolute timeout, MFA lockout, step-up TTL,
  rate buckets) uses `wallclock::monotonic_secs()` or `monotonic_ms()`. A
  wall-clock step must never lengthen or shorten a security timer.
- **Calendar time** uses `wallclock::now_unix_secs()`. `None` means refuse and
  say so; never substitute a default date.
- **Record the quality.** Audit chain records carry `audit_stamp()` (seconds +
  quality); security-log lines carry `utc=` and `tq=`.
- **X.509 validity** (EGRESS) must require `now_unix_secs().is_some()`.
- **Reset-reason records** (FAULT) are stamped with `audit_stamp()`.
- **EFS2 mtimes** use `now_unix_secs()`, falling back to boot-relative time only
  when `None`.

## 6. Residual risks and decisions

- **SNTP is unauthenticated.** NTS (RFC 8915) is deferred. Mitigations: the
  origin nonce, ≥2-source agreement, the 1-day unquorate step limit and the
  floor. For clinical sites, point the device at a site NTP server
  (`time server <ip>`).
- **A wrong accepted time raises the floor.** A single configured server, or
  an operator typo in `time set`, can move the floor forward; every later
  correct source is then rejected as `BelowFloor`/`Implausible`. Recovery:
  `time floor reset CONFIRM` (audited, TIME_SET on `wall_clock_floor_reset`)
  lowers the floor to the build epoch and deletes `/var/lib/time.floor`; then
  run `time sync` or `time set`.
- **The floor file is CRC-checked only.** It gains authentication with EFS2's
  per-extent AEAD.
- **Without an RTC coin cell**, every cold boot starts `unset` until NTP
  succeeds, which blocks HL7, cloud and TOTP. Fit the cell on fielded units.
- **The SNTP wait is still a blocking spin** (`dns::poll_udp_response`) until
  the SVC workstream makes it deadline-based. Periodic auto-sync is on by
  default (first attempt 60 s after boot, then hourly, backing off on failure).
  `time auto off` disables it.
- **`power.rs` has a wrong base address.** Its `SP805_BASE = 0x0901_0000` is
  actually the QEMU PL031 RTC; QEMU virt has no SP805. The FAULT workstream
  must not arm a watchdog at that address.
- **MLLP with an unset clock** closes the connection without an ACK. HL7
  original-mode senders retry, so no message is lost or falsely timestamped.
- **The QEMU `test-time` harness does not yet check persisted security-log
  stamps.** In that harness the idle-gated log flusher in `task_service_io` does
  not run. The payload format is pinned by host guards. Re-enable the check once
  SVC's service pump lands.

## 7. Board facts (Orange Pi 5B)

- **Device:** HYM8563 at I2C6 (`0xFEC8_0000`), 7-bit address `0x51`.
- **Source:** mainline `arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5.dtsi`,
  node `hym8563: rtc@51` under `&i2c6`.
- **Bus sharing:** the bus is shared with the ES8388 codec at `0x10`, whose
  mux and clock path (`cru_rk3588::enable_i2c(6)`, `enable_i2c6m3_pins()`) was
  proven on silicon on 2026-07-12.
- **Register map:** Linux `drivers/rtc/rtc-hym8563.c`.
- **Status:** **board-verify**, via checks TIME-B1..B5 and B9 in the plan's
  board batch.

## 8. Operator commands

Examples below are taken from `make test-time`:

```
time status
time: 2031-05-17T10:20:31Z source=rtc
  floor: 2026-09-30T03:18:40Z (build 2026-09-30T03:18:40Z, persisted none)
  rtc: pl031 last=2031-05-17T10:20:30Z
  ntp: never synced
  ntp: servers=pool.ntp.org, time.google.com, time.cloudflare.com auto=off next-in=58s last-error=none

time now                      -> time: 2031-05-17T10:25:09Z source=ntp
time rtc                      -> time: rtc pl031 2031-05-17T10:20:31Z
time sync                     -> time: synced source=ntp agreeing=1/1 offset_ms=270102
time server 10.0.2.2:12300    -> time: server override 10.0.2.2:12300
time auto off                 -> time: auto-sync off
time set <UTC> CONFIRM        -> time: set source=manual
time diag                     -> network / DNS / UDP readiness for NTP
(unset clock)                 -> time: not set (source=unset); run 'time sync' or 'time set <UTC> CONFIRM'
```
