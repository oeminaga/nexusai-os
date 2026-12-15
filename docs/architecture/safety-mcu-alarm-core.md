# Safety MCU alarm core (`nxsafe-core`)

**Status:** implemented and host-tested (2026-11-17). No firmware, driver or kernel code uses it yet.
**Design:** `docs/superpowers/specs/2026-11-17-safety-mcu-alarm-core-design.md`.
**Code:** `crates/nxsafe-core/` (the core), `tools/safety_mcu_emu/` (host emulator).
**Builds on:** `crates/nxsafe-link/` ([protocol reference](safety-link-protocol.md)).

On the ICU monitor a separate safety microcontroller (MCU) reads the sensors and decides the
alarms. This crate is the part of its firmware that decides. It is IEC 62304 Class C. It does
nothing itself: drivers feed it events and act on what it returns. The same code runs in the
firmware and in the host emulator, so no second implementation of alarm logic exists.

The crate is `no_std`, has no `alloc` and no `unsafe`, and depends only on `nxsafe-link`. It
never reads a clock: every call takes the time. No clinical value is written in it; times,
priorities and texts come from the table it is given.

**Every clinical value it uses today is an unsigned design value.** See "Clinical values".

## Inputs and outputs

| In (from drivers or the emulator) | Out |
|---|---|
| `measurement(signal, part, value, quality)` | `annunciation()`: which priority sounds, which lamps are on, equipment failure, pause state |
| `beat()`, `breath()` | `trusted_view()`: text for the MCU's own small display |
| `technical(code, signal, active)` | `next_frame()`: link frames for the host |
| `key(AudioPause \| Confirm)` | `take_ap_reset()`: ask for a host reset |
| `link_rx(frame)` | storage writes through the `Storage` trait |
| `tick(now)` | |

The output is the desired state. Tone bursts and lamp flash rates are the drivers' job.

## Alarm conditions

| Condition | Holds when |
|---|---|
| Limit | An armed signal with OK quality, not stale, is outside an enabled limit for at least the limit delay. A value exactly on a limit is in range. |
| Stale signal | An armed numeric has had no OK reading for its `stale_ms`. Its last value then raises no limit alarm. |
| Asystole | A beat has been seen at some point, the leads are on, and no beat for `asystole_ms`. With leads off, the lead-off alarm is raised instead; when they are back on, the silence is timed from that moment. Supervision survives a lead-off: a patient who arrests while a lead is loose produces no beat to re-arm anything. |
| Apnea | The same, with breaths and the respiration sensor. |
| Technical | Reported by drivers and passed through: lead-off, sensor-off, low perfusion, module fault, battery, self-test failure, speaker failure. |
| Display failure, link errors, catalog mismatch | Raised by the host watch (below). |
| Settings reset | Stored settings existed but none was usable. |

**Arming (operator policy).** A signal is expected only after its first valid measurement
(asystole after the first beat, apnea after the first breath). A monitor with nothing attached
does not alarm at power-up. Once armed, losing the signal is an alarm, and asystole and apnea
stay armed for good.

A deliberate disconnect is acknowledged with AUDIO-PAUSE while the **driver reports the sensor
off** (lead-off or sensor-off). That disarms the signal until the driver reports the sensor
back on or a valid reading arrives. A signal that is only stale, such as a probe on the patient
reading badly, is never disarmed: its alarm is acknowledged like any other and sounds again
when the pause ends.

## What an alarm does

- A new cause makes an active, unacknowledged alarm.
- When its cause ends, a high-priority alarm that was never acknowledged stays **latched** and
  keeps sounding. Every other alarm ends.
- **AUDIO-PAUSE key (operator policy):**
  - with something active and no pause running: acknowledges every active alarm, clears every
    latched one, and pauses audio for the pause duration;
  - with only latched alarms: clears them and starts no pause;
  - during a pause: ends the pause and does nothing else.
- A new alarm ends the pause at once.
- Lamps are never paused. Equipment failure is never paused: it sounds at high priority.
- **Host-origin alarms stand outside the pause.** Display failure, link errors and catalog
  mismatch are raised by what the host does. They never end a pause, a pause does not silence
  them, and the rest of the key's logic ignores them. A key press acknowledges them, which
  silences them for one pause duration; then they sound again if still present. Without this
  separation a host could change what a key press does to physiological alarms.

The host is sent the ten highest alarms (priority, then earliest onset) and the real count.

## Settings

A host can only propose a change. The core validates it against the table's hard bounds, shows
each value on the trusted display for 2 s, and applies it when the hardware CONFIRM key is
pressed after every value has been shown and before the proposal expires. Every outcome is
echoed to the host: applied, rejected with a reason, or timed out. A proposal whose
trusted-display line would not fit in 32 bytes is rejected, so a value is never shown cut.

Adjustable in this release: limit values within their hard bounds, a limit's enabled flag where
the table allows disabling, and the unit of a quantity. Delays, pause duration and minimum
volume are fixed. **The catalog has no hard bounds yet, so against the real table no limit can
be changed.**

**Storage** is two copies, each with a sequence number, the table digest and a CRC. A write
always goes to the older copy, so a power cut at any byte leaves the settings in force
readable. Every write is read back: a write that did not take is not applied, is echoed to the
host as rejected, and raises the settings-reset alarm. At start-up the newest valid copy is
used, and "valid" includes its contents: every stored limit must be one a proposal could have
produced (same sides as the table, within hard bounds, not disabled unless allowed, not
crossed). If stored settings exist but none is usable, the defaults are used and the
settings-reset alarm is raised.

Slot layout (320 bytes, little-endian): magic `NXS1`, `seq u32`, first 8 bytes of the table
digest, `rev u32`, `units[8]`, 32 limit records of `lo i32, hi i32, flags u8` (bit 0 enabled,
bit 1 has-lo, bit 2 has-hi), CRC-32C in the last 4 bytes.

## Host watch

The core runs the MCU end of the link and judges every host heartbeat. A heartbeat passes only
if all of these hold:

1. The GUI's frame counter is advancing.
2. The alarm list and numerics the host rendered are the latest sent, or the one before while
   the latest is less than 500 ms old.
3. Enough alarms are shown: all of them up to `min_alarm_slots`.
4. Every required numeric is shown.
5. The display token over what was shown equals the core's own.

Checks 3 to 5 need the host to be on the current content, so a lagging heartbeat is only
tolerated, never verified. The host passes only while a verified heartbeat is less than 2 s
old. Otherwise a host could claim to be one step behind for ever and never have its content
checked. Numerics change on the wire at most every 500 ms so that an honest host has time to
render a block and report on it.

Failing or silent for 500 ms: the display is untrusted. For 2 s, outside the boot grace: the
display-failure alarm. Passing for 2 s clears both. After `ap_reset_after_ms` of display
failure the core asks for a host reset; the next request waits a full boot grace plus that
time, and after `max_ap_resets` requests there are no more until the host has recovered.

More than 10 rejected or lost frames in 1 s raises the link-errors alarm, held 5 s.

## What a host frame can do

| Frame | Effect |
|---|---|
| `Heartbeat` | Judged by the host watch: display-failure alarm, later a host reset request. |
| `SettingsPropose` | Staged. Applied only by the hardware CONFIRM key. |
| `AiAdvisory` | Counted. |
| `TimeSync` | Stored for log timestamps. |

Nothing else is read from the host. A test runs a scripted alarm scenario twice, with a silent
host and with bursts of hostile host traffic, and requires identical physiological alarms and
pause state.

## Trusted display and alarm log

`trusted_view()` gives the text for the MCU's own display: HR, SpO2, the highest alarm
priority, and during a confirm the staged value (for example `1/2 HR HI 130 bpm`). That text,
not the host's screen, is what the operator confirms. A value that is no longer being measured
shows as `---` here, as it does on the host.

Onset and end of every high-priority alarm are appended to storage as 16-byte records: kind
(1 onset, 2 end), a zero byte, the alarm id, the MCU time, padding.

## Clinical values

The alarm core needs values the medical catalog does not carry. They live in the `clinical`
block of `crates/nxsafe-link/safety_signals.json` and reach the core through the table.

| Value | Now | |
|---|---|---|
| `asystole_ms` | 4000 | design value |
| `apnea_ms` | 20000 | design value |
| `limit_delay_ms` | 0 | design value |
| `pause_duration_s` | 120 | design value |
| `confirm_timeout_s` | 30 | design value |
| `ap_reset_after_ms`, `host_boot_grace_ms`, `max_ap_resets` | 10000, 30000, 3 | design values |
| `min_alarm_slots`, required numerics | 3; HR, SpO2, NIBP, RR | design values |
| Priorities and texts of asystole, apnea and each technical alarm | see the file | design values |
| High-priority alarms latch | yes | design value |

They are engineering proposals, unverified against IEC 60601-1-8 and IEC 60601-2-27 and not
signed. The block's `signoff` is null and `CLINICAL_SIGNOFF` is false. A release firmware
build must refuse to compile while it is false. Hard bounds for limits are also absent from
the catalog.

## Measured alarm delays

Over 200 phase offsets against a 10 ms evaluation step, from the triggering event to the
annunciation change:

| Alarm | Configured | Measured |
|---|---|---|
| Asystole | 4000 ms | 4000 to 4009 ms |
| Apnea | 20000 ms | 20000 to 20009 ms |
| Limit | 0 ms | 0 to 9 ms |

This is what the logic contributes. Drivers and the audio path add their own on hardware.

## Emulator

`tools/safety_mcu_emu` is the real core driven by the kernel's real vitals simulator. It plays
any medical GUI scenario, plus an optional timeline for what a scenario cannot express (beats
or breaths stopping, a probe coming off, key presses). See its README.

## Not here

The QRS detector on raw ECG (the core takes beat events), hardware drivers, tone and flash
patterns, the firmware shell, kernel integration, and the IEC 60601-1-8 states this design
does not name (alarm off, alarm paused, reminder signals).

## Tests

```bash
make test-safety-link          # nxsafe-link + nxsafe-core: host tests, bare-metal build, no-panic lint
make test-safety-mcu-emu       # emulator end to end + alarm-delay measurement
cd fuzz && cargo fuzz run safety_core_events
```
