# Safety MCU alarm core (hardware-independent part of sub-project 2)

**Status:** Approved by the operator (2026-11-17), including the two policy answers in §9
**Parent design:** `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md` (§5.2 responsibilities, §5.3 protocol, §5.4 failure behaviour, §8 item 2)
**Builds on:** `crates/nxsafe-link/` (protocol reference `docs/architecture/safety-link-protocol.md`)
**Evidence:** `docs/research/icu-monitor-real-time-architecture/report.md`

Values marked **DESIGN VALUE** are engineering proposals, not clinical decisions. They live in
data, and a build cannot be marked releasable until the catalog's signer has signed them (§6).

## 1. Intent

Sub-project 2 is the safety microcontroller's firmware. Most of it needs the bench hardware:
the ECG front-end driver, the SpO2 module, the speaker, keys, display, FRAM and watchdog.

One part does not: the logic that decides alarms. This spec covers that part, so it can be
built and tested now, on the host, before any hardware arrives. It is the Class C heart of the
monitor: given measurements, key presses, time and link frames, it decides which alarms exist,
what must sound and light, what the host is told, and whether the host can still be trusted.

Why now: it is the largest piece of Class C logic, it has no hardware dependency, and
sub-project 3 (kernel integration) needs it as its test partner. The parent design says the
QEMU test must run "an MCU emulator built from the real MCU alarm-engine code".

## 2. Goals, non-goals, anti-goals

**Goals**

- G1. One portable crate holds all alarm decisions. The same code runs in the MCU firmware and
  in the host-side emulator. No second implementation exists anywhere.
- G2. Standard alarms from the parent design: limit alarms (HR, SpO2, pulse rate, respiration
  rate, NIBP, temperature), asystole, apnea, and technical alarms (lead-off, sensor-off, stale
  signal, module fault, speaker failure, battery, display failure, link errors, catalog
  mismatch, settings storage failure).
- G3. Nothing the host sends can pause, silence, delay, downgrade or reconfigure an alarm. A
  test proves it: any stream of host frames leaves the physiological alarm outputs unchanged.
- G4. Alarm behaviour is deterministic and driven by virtual time, so alarm-delay distributions
  can be measured in tests and later reproduced on hardware.
- G5. Settings survive power loss and a host update. A torn write never loses the settings.
- G6. Every clinical constant comes from data that carries a sign-off, not from Rust literals.

**Non-goals**

- The QRS detector on raw ECG. The core takes beat events as input. The detector needs
  recorded ECG databases to validate against IEC 60601-2-27 and is its own piece of work.
- Hardware drivers, audio tone patterns, LED flash timing, the RTIC firmware shell, the
  Ferrocene toolchain choice. These need the bench hardware.
- Kernel changes. Sub-project 3.
- AI alerts. The core logs `AiAdvisory` and does nothing else with it.

**Anti-goals**

- A clinical value typed into Rust source.
- A build that can ship with unsigned clinical values without saying so.
- An emulator that re-implements alarm logic.
- Alarm logic that reads a clock, allocates, or depends on call timing it does not control.

## 3. Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| A | **Pure event-driven core crate** (`no_std`, no alloc). Drivers feed it events; it returns decisions. Firmware and emulator both wrap it | One implementation, fully host-testable, deterministic. Costs a clear boundary between "decide" and "do" | **Chosen** |
| B | Alarm logic written inside the RTIC firmware tasks | Natural for firmware, but not host-testable, and the emulator would have to be a replica, which the repo's rules and G1 forbid | Rejected |
| C | Prototype the logic on the host (Python), port it to Rust later | Fast to start, but two implementations and a port in the Class C path | Rejected |

## 4. Design

### 4.1 Shape

A new crate `crates/nxsafe-core/`: `#![no_std]`, no `alloc`, `#![forbid(unsafe_code)]`, the same
no-panic lint gate as `nxsafe-link`, and `nxsafe-link` as its only dependency.

It is sans-IO, like the link crate. The caller owns hardware and time:

```
 drivers / emulator                         core                          drivers / emulator
 ------------------                  -----------------                    ------------------
 measurement(signal, value, quality) ──►                 ──► annunciation (audio priority,
 beat(t)   breath(t)                 ──►   alarm core    ──►   lamps, equipment-failure)
 technical(code, signal, active)     ──►   settings      ──► trusted-display lines
 key(AudioPause | Confirm)           ──►   host watch    ──► link frames to send
 link frame bytes                    ──►   alarm log     ──► AP_RESET request
 tick(now_ms)                        ──►                 ──► storage writes (via Storage trait)
```

Two traits are supplied by the caller: `Platform` (from `nxsafe-link`: HMAC and nonces) and a new
`Storage` (read and write two fixed-size records and an append-only log region).

### 4.2 Alarm conditions

- **Limit alarms.** One condition per limit in the signal table. Active when the value is
  outside the limit, the reading's quality is OK, and the violation has lasted the condition's
  delay. A reading whose quality is not OK never raises a limit alarm; it raises the matching
  technical alarm instead.
- **Asystole.** No beat event for `asystole_ms` while the ECG leads are on. High priority.
  Cannot be disabled.
- **Apnea.** No breath event for `apnea_ms` while respiration is being measured. High priority.
- **Stale signal.** No measurement for a signal within its `stale_ms` (already in the table).
  Technical alarm; the numeric is sent as `---`.
- **Technical conditions** reported by drivers (lead-off, sensor-off, low perfusion, module
  fault, speaker failure, battery) map one-to-one to the protocol's technical codes.
- **Display failure, link errors, catalog mismatch** come from the host watch (§4.5).
- **Equipment failure** cannot be disabled and is also wired to the independent sounder by
  hardware; the core only reports it.

### 4.3 Alarm behaviour

Per condition: inactive, active, or latched.

- **Priority** comes from the table (limits) or from data (§6) for the rest.
- **Latching.** A high-priority alarm stays latched after its cause ends, until the operator
  presses AUDIO-PAUSE. Medium and low alarms clear on their own. **DESIGN VALUE** (policy).
- **Audio pause.** The hardware AUDIO-PAUSE key pauses alarm audio for `pause_duration_s`. Lamps
  and the host display keep showing every alarm. A new alarm, or an alarm rising in priority,
  ends the pause. **DESIGN VALUE** (policy); to be checked against IEC 60601-1-8 when purchased.
- **What can never be paused:** equipment failure.
- **Annunciation output** is the desired state, not the waveform: highest unpaused audio
  priority, lamp state per priority, and the equipment-failure flag. Tone bursts and flash
  rates are the drivers' job and wait on the purchased IEC 60601-1-8 tables.
- **Alarm list for the host.** The ten highest (priority, then earliest onset) go in
  `AlarmState`, with `total_active` giving the real count.

### 4.4 Settings

- The core holds the authoritative settings: per-limit low and high values, delay and enabled
  flag; pause duration; minimum volume; the unit choice per quantity.
- **Changing a setting:** a host `SettingsPropose` only stages a change. The core validates it
  against the table's hard bounds, shows it on the trusted display, and applies it only when
  the hardware CONFIRM key is pressed within `confirm_timeout_s`. Otherwise it expires. Every
  outcome is echoed to the host (`SettingsEcho`: applied, rejected with a reason, timed out).
- A multi-value proposal (a preset) is confirmed as one unit: the trusted display pages
  through its values, and CONFIRM is accepted only after the last page has been shown.
- **Storage.** Two copies with a sequence number and a CRC. A write goes to the older copy, so
  a power cut mid-write leaves the newer one intact. At start-up the newest valid copy is
  used. If neither is valid: table defaults plus a technical alarm. This is what makes the
  30-second restore rule and "a host update cannot reset alarm settings" hold.

### 4.5 Host watch

The core runs the MCU end of the link (`nxsafe_link::Endpoint`) and judges the host on every
heartbeat, using the checks listed in `nxsafe-link/src/token.rs`:

1. Heartbeats arrive (`PEER_SILENT_MS`: display untrusted; `DISPLAY_FAIL_MS`: technical alarm).
2. `frame_counter` keeps advancing.
3. The rendered alarm and numerics sequence numbers keep up with what was sent.
4. At least `min_alarm_slots` alarms are shown when that many are active, and at least one
   whenever any is active.
5. Every numeric in the required set is in `shown_mask`.
6. The display token equals the core's own.

Any failure is the display-failure technical alarm. After `ap_reset_after_ms` of display
failure the core asks the caller to reset the host. Link error counters past a threshold raise
the link-errors alarm. A catalog digest mismatch raises its own alarm and never stops alarming.

### 4.6 What the core sends

`AlarmState` on change and every 250 ms; `Numerics` at 1 Hz and on change, as display-ready
strings in the selected unit (`nxsafe_link::text`); `TechStatus` and `SettingsEcho` on change.
Waveforms are passed through from the drivers and are not interpreted by the core.

### 4.7 Trusted display and alarm log

- **Trusted display model:** text lines for the small MCU-driven display: HR, SpO2, the highest
  alarm category, and during a confirm the staged value. The driver only draws them.
- **Alarm log:** onset and end of every high-priority alarm, with MCU time, appended to
  storage in a bounded ring. This is the minimal log IEC 60601-1-8 expects; the full history
  stays in the host's audit chain.

### 4.8 Emulator

A host-only program, `tools/safety_mcu_emu/` (its own crate, `std`): it plays the existing
simulator scenarios (`.agents/nexusai/medical/scenarios/*.json`: steady values, ramps, faults)
into the real core and speaks the link protocol over a byte stream. Keys are scripted or typed.
It contains no alarm logic. Sub-project 3 connects it to QEMU; here it is tested over an
in-process pipe against a host endpoint.

## 5. Testing

- Host unit tests for every condition, behaviour and settings path, in virtual time.
- **No-authority test (G3):** run a scenario twice, once with a quiet host and once with a host
  sending arbitrary valid and invalid frames; the physiological alarm outputs must be equal.
- **Alarm-delay measurement (G4):** for each condition, the delay from the triggering event to
  the annunciation change, over many phase offsets; reported as a distribution, since the IFU
  must disclose it.
- **Power-cut test (G5):** interrupt a settings write at every byte; the settings read back are
  always the old set or the new set, never a mix or a loss.
- A fuzz target feeding arbitrary event sequences: nothing panics; invariants hold (equipment
  failure never paused; a disabled-forbidden alarm never disabled; counts consistent).
- End-to-end: emulator and a host endpoint over a pipe, through a full scenario.

## 6. Clinical values and sign-off

The catalog (`signals.json`) already gives limits and priorities and carries a sign-off. The
core needs more values that the catalog does not have. They go in data, next to the signal
list, in a `clinical` block that the existing generator compiles into the table:

| Value | Proposal | Status |
|---|---|---|
| `asystole_ms` | 4000 | **DESIGN VALUE** (a typical product declaration; IEC 60601-2-27 clause to verify) |
| `apnea_ms` | 20000 | **DESIGN VALUE** |
| Limit alarm delays | 0 for every limit | **DESIGN VALUE**; SpO2 monitors commonly use 10 s |
| `pause_duration_s` | 120 | **DESIGN VALUE** |
| `confirm_timeout_s` | 30 | **DESIGN VALUE** |
| `ap_reset_after_ms` | 10000 | **DESIGN VALUE** |
| `min_alarm_slots` | 3 | **DESIGN VALUE** |
| Required numerics on screen | HR, SpO2, NIBP, respiration rate | **DESIGN VALUE** |
| Priorities of asystole, apnea and each technical alarm | high; high; lead-off and display failure medium; others low | **DESIGN VALUE** |
| Latching and pause-break policy | as §4.3 | **DESIGN VALUE** |

The block has a `signoff` field, empty for now. The generator emits `CLINICAL_SIGNOFF: bool`.
The emulator and tests run with it false. The firmware's release build must refuse to compile
while it is false. Hard bounds for limits (still absent from the catalog) are covered by the
same flag: while they are absent, limits stay fixed.

## 7. Calls made in this design (correct any)

- The QRS detector is out; beats arrive as events. The emulator derives beat events from the
  scenario's heart rate.
- Acknowledge and audio pause are one key (AUDIO-PAUSE), as the parent design has two keys.
- The core, not the drivers, runs the link endpoint.
- Clinical values live in the `clinical` block of `crates/nxsafe-link/safety_signals.json`, not
  in `signals.json`, so the medical GUI's signed catalog and its KV seed are not disturbed.
- The crate is named `nxsafe-core`; the emulator `safety_mcu_emu`.
- Tone and flash patterns are not modelled here.
- **This work extends `nxsafe-link`** (nothing is deployed, so no version bump is needed):
  - Two technical codes are added: 12 stale signal, 13 settings storage failure.
  - `SettingsEcho.reject_reason` gets defined values: 1 out of hard bounds, 2 not adjustable,
    3 unknown signal or field, 4 another proposal is pending, 5 malformed.
  - **Alarm ids** are stable numbers generated into the table: 1 asystole, 2 apnea;
    `0x0100 + signal_idx * 16 + limit index` for limit alarms; `0x8000 + technical code * 256 +
    (signal_idx + 1, or 0 for none)` for technical alarms.
  - **Alarm text** for a limit alarm is built by a no-alloc port of the kernel's
    `vitals_bus::alarm_text` (`SpO2 LOW 86 < 90`), held equal to it by a parity test, like the
    other text ports. Text for asystole, apnea and each technical alarm is data in the
    `clinical` block.
- **The core takes its table as a parameter** (`&'static Table`: signals, quantities, clinical
  values). The firmware and the emulator pass the generated one, whose digest the handshake
  checks. Tests pass fixture tables with real hard bounds, so the settings paths can be
  exercised before the catalog has bounds.
- **What is adjustable in this release:** limit values (within hard bounds, so none until the
  catalog has them), a limit's enabled flag (only where `can_disable`), and the unit choice
  (any alternative the table lists). Delays, pause duration and minimum volume are fixed at
  their `clinical` values; a proposal to change them is rejected as "not adjustable".
- **The emulator mounts the real simulator** (`src/kernel/vitals_sim.rs` and the leaves it
  needs, by `#[path]`, as the kernel's host tests do) and reads measurements off its bus. Beat
  and breath events are derived from the simulated heart and respiration rates. It does not
  re-implement scenario playback.
- **Alarm test scenarios** that the medical GUI's scenario format cannot express (asystole,
  apnea, sensor-off, key presses, host faults) are separate timeline files under
  `tools/safety_mcu_emu/timelines/`, layered over a base scenario. Nothing is added under
  `.agents/nexusai/`, so the agentic seed and the KV seed are untouched.
- **Host watch tolerances:** a check must fail continuously for `PEER_SILENT_MS` to mark the
  display untrusted, and for `DISPLAY_FAIL_MS` to raise the alarm. A sequence number or token
  that lags by less than `PEER_SILENT_MS` after a change is normal. The alarm clears after the
  host has passed every check continuously for `DISPLAY_FAIL_MS`.
- **Host absent or starting:** the display-failure alarm is held off for `host_boot_grace_ms`
  after MCU start-up and after each host reset (**DESIGN VALUE** 30000). The core asks for at
  most `max_ap_resets` resets in a row (**DESIGN VALUE** 3); after that it stops resetting and
  keeps the alarm.
- **Equipment failure** is raised by a driver-reported self-test failure
  (`TECH_SELF_TEST_FAIL`) or by the core detecting a broken internal invariant. Settings
  storage failure and speaker failure are ordinary technical alarms (the backup sounder is the
  drivers' job). `TECH_ON_BATTERY` is a low-priority technical condition.

## 8. Left to the builder and open risks

- Exact record layouts for storage and the alarm log.
- The link-error threshold and its window.
- IEC 60601-1-8 has more states than this design names (alarm off, alarm paused, reminder
  signals). They are deferred until the standard is purchased; the behaviour here must not
  make them harder to add.
- Until the detector exists, asystole is only as good as the beat events fed in.
- Every DESIGN VALUE above is unverified against the standards and unsigned.

## 9. Decided by the operator (2026-11-17)

**The AUDIO-PAUSE key**

- A press acknowledges every alarm active at that moment and pauses alarm audio for
  `pause_duration_s`. Acknowledged alarms carry the wire flag `ALARM_ACKNOWLEDGED`.
- An acknowledged high-priority alarm clears by itself when its cause ends. An unacknowledged
  one stays latched, still sounding, until a press.
- A press when only latched alarms remain (their causes have ended) clears them and starts no
  pause.
- A press during a running pause ends the pause.
- A new alarm, or one rising in priority, also ends the pause.

**When a missing signal alarms**

- A signal is armed by its first valid measurement. Asystole is armed by the first beat while
  the leads are on; apnea by the first breath.
- Once armed, losing the signal raises the sensor-off, lead-off or stale-signal technical
  alarm. Asystole and apnea stay armed.
- A deliberate disconnect is cleared by pressing AUDIO-PAUSE while that technical alarm is
  active and the signal is still absent: the signal is disarmed until it measures again.
  Asystole is evaluated only while the ECG leads are on, so lead-off raises the lead-off
  alarm, not asystole.

**Refinements made while building (final review, 2026-11-17) — confirmed by the operator 2026-11-17**

- *Disarm is narrower than approved.* A press disarms a signal only when the driver reports
  its sensor off (lead-off or sensor-off). "No valid data" alone (stale) is not enough: a
  probe that is on the patient but reading badly would otherwise lose its supervision on any
  key press. A disarm ends when the driver reports the sensor back on, or a valid reading
  arrives.
- *Asystole and apnea survive a lead-off.* When the leads come back the silence is timed from
  that moment, with no new beat needed. As first built, a brief lead-off during an arrest
  switched asystole supervision off for good.
- *Host-origin alarms stand outside the pause.* Display failure, link errors and catalog
  mismatch never end a pause and are not silenced by one. A press acknowledges them for one
  pause duration, after which they sound again. This differs from "a new alarm ends the
  pause" for these three alarms; without it a compromised host could change what a key press
  does to physiological alarms.
