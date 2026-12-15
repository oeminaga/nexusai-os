# Safety MCU Alarm Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the hardware-independent alarm logic of the safety MCU as one portable crate, plus a host emulator that wraps it, so it can be tested now and reused unchanged in the firmware.

**Architecture:** `crates/nxsafe-core/` is a sans-IO, `no_std`, no-alloc crate. Drivers (or the emulator) feed it measurements, beat and breath events, technical conditions, key presses, link frames and the time; it returns annunciation state, trusted-display text, link frames to send, an AP-reset request and storage writes. It takes its signal table as a parameter. `tools/safety_mcu_emu/` is a host crate that plays the existing simulator scenarios into the real core.

**Tech Stack:** Rust 2021; `nxsafe-link` is the core's only dependency; Python generator extended; `cargo-fuzz`.

**Spec:** `docs/superpowers/specs/2026-11-17-safety-mcu-alarm-core-design.md` (§9 holds the operator's key and arming policy). Parent: `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`.

## Global Constraints

- Work in the worktree `~/OS-safety-core` (branch `feat/safety-core`); never commit from the shared main checkout.
- `nxsafe-core`: `#![no_std]`, no `alloc`, `#![forbid(unsafe_code)]`, `#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic)]`, dependency on `nxsafe-link` only, `rust-version = "1.82"`, `GPL-2.0-only`, `publish = false`. No input may panic.
- No clinical value as a Rust literal in `nxsafe-core`. Every such value is read from the `Table` (`table.clinical`), which the generator compiles from the `clinical` block of `crates/nxsafe-link/safety_signals.json`.
- The `clinical` block carries `"signoff": null`; the generator emits `CLINICAL_SIGNOFF: bool = false`. Do not set it.
- Nothing a host frame carries may change an alarm, the audio pause, or a setting without the hardware CONFIRM key.
- The core never reads a clock: every entry point takes `now_ms: u64` and uses saturating time arithmetic.
- Do not add or change files under `.agents/nexusai/` (it would stale the agentic and KV seeds). Do not edit `src/kernel/*.rs`.
- `text::alarm_text` must equal `vitals_bus::alarm_text` bit for bit; parity is pinned in `tests/medical_gui_tests.rs`.
- Fixed capacities: `MAX_LIMITS = 32`, `MAX_QUANTITIES = 8`, `MAX_TECH_SLOTS = 32`, numerics ≤ 16, alarms sent ≤ 10.
- Host tests use `--target host-tuple`. `make test-safety-link` must also cover `nxsafe-core`.

## Review Focus

1. **Host traffic cannot touch alarms:** any sequence of host frames, valid or not, leaves physiological alarm outputs identical to a run with a silent host. (Task 6, Task 7)
2. **Power cut during a settings write:** truncating the write at any byte leaves either the old or the new settings readable, never neither. (Task 4)
3. **Nothing attached at power-up:** no asystole, apnea or stale alarm before the first valid measurement, beat or breath. (Task 2)
4. **Pause cannot hide a new alarm or equipment failure:** a new alarm ends the pause at once; equipment failure sounds during a pause. (Task 3)
5. **A healthy but slow host is not reset in a loop:** boot grace and the reset cap hold. (Task 5)

---

### Task 1: Protocol and table extensions in `nxsafe-link`

**Files:** Modify `crates/nxsafe-link/src/{msg.rs,table.rs,text.rs,lib.rs}`, `crates/nxsafe-link/safety_signals.json`, `tools/gen_safety_signal_table.py`, `crates/nxsafe-link/src/generated.rs` (regenerated), `crates/nxsafe-link/tests/{msg_tests.rs,table_tests.rs,text_token_tests.rs}`, `tests/python/test_gen_safety_signal_table.py`, `tests/medical_gui_tests.rs`, `docs/architecture/safety-link-protocol.md`. Create `crates/nxsafe-link/src/alarm_id.rs`.

**Interfaces (produces):**
```rust
// msg.rs
pub const TECH_STALE_SIGNAL: u16 = 12;
pub const TECH_SETTINGS_STORAGE: u16 = 13;      // valid codes are now 1..=13
pub const REJECT_OUT_OF_BOUNDS: u8 = 1; pub const REJECT_NOT_ADJUSTABLE: u8 = 2;
pub const REJECT_UNKNOWN: u8 = 3; pub const REJECT_PENDING: u8 = 4; pub const REJECT_MALFORMED: u8 = 5;
// alarm_id.rs
pub const ASYSTOLE: u16 = 1; pub const APNEA: u16 = 2;
pub fn limit(signal_idx: u16, limit_idx: u8) -> u16;      // 0x0100 + signal_idx * 16 + limit_idx
pub fn technical(code: u16, signal_idx: u16) -> u16;      // 0x8000 + code * 256 + (signal_idx + 1, or 0 for SIGNAL_NONE)
// table.rs
pub struct TechDef { pub code: u16, pub prio: Priority, pub text: &'static str }
pub struct Clinical { pub signoff: bool, pub asystole_ms: u32, pub apnea_ms: u32, pub limit_delay_ms: u32,
    pub pause_duration_s: u16, pub confirm_timeout_s: u16, pub ap_reset_after_ms: u32,
    pub host_boot_grace_ms: u32, pub max_ap_resets: u8, pub min_alarm_slots: u8, pub latch_high: bool,
    pub beat_source: u16, pub breath_source: u16, pub required_numerics: &'static [u16],
    pub asystole_prio: Priority, pub asystole_text: &'static str,
    pub apnea_prio: Priority, pub apnea_text: &'static str, pub tech: &'static [TechDef] }
pub struct Table { pub signals: &'static [SignalDef], pub quantities: &'static [QuantityDef],
                   pub clinical: Clinical, pub digest: [u8; 32] }
impl Table { pub fn signal(&self, idx: u16) -> Option<&SignalDef>; pub fn index_of(&self, id: &str) -> Option<u16>;
             pub fn tech(&self, code: u16) -> Option<&TechDef>; }
// generated.rs
pub const CLINICAL_SIGNOFF: bool = false;
pub static TABLE: Table;                       // signals: &SIGNALS, quantities: &QUANTITIES, digest: CATALOG_DIGEST
// text.rs
pub const ALARM_TEXT_BUF: usize = 32;
/// `SpO2 LOW 86 < 90`, plus ` kPa` when `alt` is Some. Cut at a character boundary if longer than 32 bytes.
pub fn alarm_text<'a>(label: &str, value_x10: i32, limit_x10: i32, low: bool, digits: u8,
                      alt: Option<&AltDef>, out: &'a mut [u8; ALARM_TEXT_BUF]) -> &'a str;
```
- `clinical` block in `safety_signals.json` (all DESIGN VALUES from spec §6 and §7): `signoff: null`, `asystole_ms: 4000`, `apnea_ms: 20000`, `limit_delay_ms: 0`, `pause_duration_s: 120`, `confirm_timeout_s: 30`, `ap_reset_after_ms: 10000`, `host_boot_grace_ms: 30000`, `max_ap_resets: 3`, `min_alarm_slots: 3`, `latch_high: true`, `beat_source: "ecg_ii"`, `breath_source: "resp_wave"`, `required_numerics: ["hr","spo2","nibp","rr"]`, `asystole: {prio: "high", text: "ASYSTOLE"}`, `apnea: {prio: "high", text: "APNEA"}`, `tech`: one entry per code 1..=13 with `prio` and `text` (lead-off and display-fail `med`, self-test-fail `high`, the rest `low`; texts ≤ 24 bytes, e.g. `LEADS OFF`, `SENSOR OFF`, `LOW PERFUSION`, `MODULE FAULT`, `BATTERY LOW`, `ON BATTERY`, `EQUIPMENT FAILURE`, `SPEAKER FAILURE`, `TABLE MISMATCH`, `LINK ERRORS`, `DISPLAY FAILURE`, `NO DATA`, `SETTINGS RESET`).
- Generator: validates the block (every code 1..=13 present once; sources and required ids are listed signals; texts pass the wire text rule and length caps), emits it, refuses `signoff` values other than `null` or an object with `signer` and `date`.
- In `alarm_text`, the value and limit are converted with `alt` when given, and `digits` is the alt's digits in that case (the caller passes the view's digits), matching `vitals_bus::fmt_view`.

- [ ] **Step 1: Failing tests.** `msg_tests`: codes 12 and 13 round-trip in `TechStatus`, code 14 is `BadPayload`. `table_tests`: `TABLE.clinical.asystole_ms == 4000`, `!CLINICAL_SIGNOFF && !TABLE.clinical.signoff`, `TABLE.tech(TECH_DISPLAY_FAIL).unwrap().text == "DISPLAY FAILURE"`, every code 1..=13 has a `TechDef`, `TABLE.clinical.required_numerics == [7, 9, 14, 13]`, `TABLE.digest == CATALOG_DIGEST`, `alarm_id::limit(9, 1) == 0x0191`, `alarm_id::technical(1, 1) == 0x8102`, `alarm_id::technical(11, 0xFFFF) == 0x8B00`. `text_token_tests`: `alarm_text("SpO2", 860, 900, true, 0, None, ..) == "SpO2 LOW 86 < 90"`, a kPa case ends in `" kPa"`, an over-long label is cut at a boundary. Python: a missing tech code, an unknown source id, and a non-null malformed `signoff` are rejected; a signed block emits `CLINICAL_SIGNOFF: bool = true`. Parity in `tests/medical_gui_tests.rs`: `text::alarm_text` equals `vitals_bus::alarm_text` for hr, spo2, nibp (kPa view) and temp_core (°F view) over a value sweep, low and high.
- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link` and the pytest file — expected: the new tests fail.
- [ ] **Step 3: Implement**, regenerate the table (`make gen-safety-table`).
- [ ] **Step 4: Run** `make test-safety-link lint-safety-table`, the pytest file, and `cargo test --target host-tuple --test medical_gui_tests safety_link_parity` — expected: all pass.
- [ ] **Step 5: Commit** `safety link: clinical block, Table, alarm ids, alarm text, two technical codes`.

---

### Task 2: Core scaffold, signal state, alarm conditions

**Files:** Create `crates/nxsafe-core/{Cargo.toml,src/lib.rs,src/signals.rs,src/conditions.rs}`, `crates/nxsafe-core/tests/{common/mod.rs,conditions_tests.rs}`. Modify root `Cargo.toml` (dev-dependency `nxsafe-core`, version `0.1.0`), `Makefile` and `.github/workflows/ci.yml` (`test-safety-link` and the CI step also run `-p nxsafe-core` tests, the aarch64 build and clippy).

**Interfaces (produces):**
```rust
// lib.rs
pub const MAX_LIMITS: usize = 32; pub const MAX_QUANTITIES: usize = 8; pub const MAX_TECH_SLOTS: usize = 32;
pub const MAX_SIGNALS: usize = 32; pub const MAX_PARTS: usize = 3;
// signals.rs — what the core knows about each signal
pub struct Signals { /* per signal: armed, disarmed_by_operator, last_ok_ms, per-part value_x10 + quality */ }
impl Signals {
    pub fn new() -> Self;
    pub fn measurement(&mut self, table: &Table, signal_idx: u16, part: u8, value_x10: i32, quality: u8, now_ms: u64);
    pub fn value(&self, signal_idx: u16, part: u8) -> Option<(i32, u8)>;   // value, quality; None if never measured
    pub fn armed(&self, signal_idx: u16) -> bool;
    pub fn disarm(&mut self, signal_idx: u16);                             // operator's deliberate disconnect
}
// conditions.rs — which alarm conditions hold right now
pub enum Cause { Limit { signal_idx: u16, limit_idx: u8, low: bool, value_x10: i32, limit_x10: i32 },
                 Asystole, Apnea, Technical { code: u16, signal_idx: u16 } }
pub struct Conditions { /* beat/breath arming and times, driver technical flags, limit violation start times */ }
impl Conditions {
    pub fn new() -> Self;
    pub fn beat(&mut self, now_ms: u64); pub fn breath(&mut self, now_ms: u64);
    pub fn technical(&mut self, code: u16, signal_idx: u16, active: bool);
    /// Calls `f` once for every condition that holds at `now_ms`.
    pub fn evaluate(&mut self, table: &Table, signals: &Signals, limits: &LimitValues, now_ms: u64, f: &mut dyn FnMut(Cause));
}
pub struct LimitValues { /* per flattened limit: lo, hi, enabled — the adjustable settings (Task 4 owns storage) */ }
impl LimitValues { pub fn from_table(table: &Table) -> Self; pub fn get(&self, k: usize) -> Option<LimitValue>; pub fn set(&mut self, k: usize, v: LimitValue); }
pub struct LimitValue { pub lo_x10: Option<i32>, pub hi_x10: Option<i32>, pub enabled: bool }
pub fn limit_index(table: &Table, signal_idx: u16, limit_idx: u8) -> Option<usize>;   // flattened order
```
- `tests/common/mod.rs`: a fixture `Table` (`FIXTURE`) with adjustable hard bounds (hr lo 30..60 hi 100..200, can_disable true on one limit), a group signal, two quantities, and the real clinical values; plus `TestPlatform` (as in nxsafe-link's tests) and a `MemStorage`.
- Rules: a measurement with quality OK arms its signal and clears `disarmed_by_operator`. Limit: armed, not disarmed, enabled, quality OK, outside `lo`/`hi`, for at least `limit_delay_ms`. Stale (numeric and group signals only): armed, not disarmed, no OK measurement for `stale_ms` → `Technical { TECH_STALE_SIGNAL, signal }`. Asystole: a beat has been seen since the leads were last on, no `TECH_LEAD_OFF` active for `beat_source`, `beat_source` not disarmed, no beat for `asystole_ms`. Apnea: the same with breaths, `breath_source` and `TECH_SENSOR_OFF`. Driver technical flags are reported as they are, except those for a disarmed signal.

- [ ] **Step 1: Failing tests** (`conditions_tests.rs`): nothing at power-up for 60 s (Review Focus 3); hr below limit raises `Limit{low: true, value_x10, limit_x10}` and clears when back in range; a `limit_delay_ms` fixture delays it exactly; non-OK quality raises no limit; stale after `stale_ms` and not before; asystole at exactly `asystole_ms` after the last beat, not while lead-off, not before the first beat; apnea likewise; a disarmed signal raises nothing until its next OK measurement; a disabled limit raises nothing; time going backwards raises nothing; unknown signal or part indices are ignored.
- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-core` — expected: compile failure.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass; `cargo clippy -p nxsafe-core --target aarch64-unknown-none -- -D warnings` clean.
- [ ] **Step 5: Commit** `safety core: signal state and alarm conditions`.

---

### Task 3: Alarm state machine, audio pause, annunciation

**Files:** Create `crates/nxsafe-core/src/alarms.rs`, `crates/nxsafe-core/tests/alarms_tests.rs`.

**Interfaces (produces):**
```rust
pub enum Phase { Active, Latched }
pub struct Alarm { pub id: u16, pub signal_idx: u16, pub prio: u8, pub phase: Phase, pub acknowledged: bool,
                   pub technical: bool, pub onset_ms: u64, pub cause: Cause }
pub struct Annunciation { pub audio: Option<u8>, pub lamp_high: bool, pub lamp_medium: bool, pub lamp_low: bool,
                          pub equipment_failure: bool, pub audio_paused: bool }
pub struct KeyOutcome { pub disarm: [u16; 8], pub disarm_len: u8 }   // signals to disarm
pub struct Alarms { /* fixed slots */ }
impl Alarms {
    pub fn new() -> Self;
    pub fn begin(&mut self);                                   // start of an evaluation pass
    pub fn hold(&mut self, table: &Table, cause: Cause, now_ms: u64);   // this condition holds
    pub fn end(&mut self, table: &Table, now_ms: u64) -> bool; // close the pass; true if the alarm set changed
    pub fn audio_pause_key(&mut self, table: &Table, signals_absent: &dyn Fn(u16) -> bool, now_ms: u64) -> KeyOutcome;
    pub fn annunciation(&self, now_ms: u64) -> Annunciation;
    pub fn pause_remaining_s(&self, now_ms: u64) -> u16;
    pub fn iter(&self) -> impl Iterator<Item = &Alarm>;
    pub fn top(&self, out: &mut [Alarm; 10]) -> (usize, usize); // written (priority desc, onset asc), total
    pub fn seq(&self) -> u32;                                  // bumps on every change the host must redraw
}
```
- Behaviour is spec §4.3 and §9: priority from the table; a high alarm that is unacknowledged when its cause ends becomes `Latched` (when `latch_high`); others end. The key: during a pause it ends the pause and nothing else; otherwise, with any `Active` alarm, it acknowledges all active alarms, clears all latched ones, starts the pause, and returns the signals of active lead-off, sensor-off and stale alarms whose signal is absent; with only latched alarms it clears them and starts no pause. A new alarm ends the pause. `audio` is the highest priority among active and latched alarms, `None` while paused; equipment failure (`TECH_SELF_TEST_FAIL` active) forces `audio = Some(3)` and `equipment_failure` even while paused.

- [ ] **Step 1: Failing tests:** each bullet above as its own test; plus Review Focus 4; a re-raised latched alarm becomes active and unacknowledged with a new onset; `top` orders by priority then onset and reports `total` beyond 10; `seq` changes on raise, end, acknowledge and latch-clear and not on an unchanged pass; the pause expires by itself after `pause_duration_s`.
- [ ] **Step 2: Run** — expected: compile failure. **Step 3: Implement. Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `safety core: alarm state machine, audio pause, annunciation`.

---

### Task 4: Settings, staging, confirm, two-copy storage

**Files:** Create `crates/nxsafe-core/src/{settings.rs,storage.rs}`, `crates/nxsafe-core/tests/settings_tests.rs`.

**Interfaces (produces):**
```rust
// storage.rs
pub const SLOT_LEN: usize = 320; pub const LOG_REC_LEN: usize = 16;
pub trait Storage { fn read_slot(&mut self, slot: u8, out: &mut [u8; SLOT_LEN]) -> bool;
                    fn write_slot(&mut self, slot: u8, data: &[u8; SLOT_LEN]);
                    fn append_log(&mut self, rec: &[u8; LOG_REC_LEN]); }
// settings.rs
pub enum Staged { None, Pending { proposal_id: u32, deadline_ms: u64, page: u8, pages: u8, all_shown: bool },
                  Outcome { proposal_id: u32, staged: u8, reject_reason: u8 } }
pub struct Settings { /* LimitValues, units [u8; MAX_QUANTITIES], rev, staged entries */ }
impl Settings {
    pub fn load<S: Storage>(table: &Table, storage: &mut S) -> (Self, bool);   // bool: storage was bad -> defaults
    pub fn limits(&self) -> &LimitValues; pub fn unit(&self, quantity: u8) -> u8; pub fn rev(&self) -> u32;
    pub fn propose(&mut self, table: &Table, proposal_id: u32, entries: &[SettingEntry], now_ms: u64) -> u8; // STAGED_*
    pub fn tick(&mut self, table: &Table, now_ms: u64);                         // paging and timeout
    pub fn confirm_key<S: Storage>(&mut self, table: &Table, storage: &mut S, now_ms: u64) -> bool; // applied?
    pub fn staged(&self) -> &Staged;
    pub fn staged_line<'a>(&self, table: &Table, out: &'a mut [u8; 32]) -> Option<&'a str>; // current trusted-display page
    pub fn take_echo(&mut self) -> bool;                                        // an echo is due
    pub fn echo_entries(&self, table: &Table, out: &mut [SettingEntry; 128]) -> usize;
}
pub const CONFIRM_PAGE_MS: u64 = 2000;   // how long each staged value stays on the trusted display
```
- Slot layout (little-endian): magic `NXS1`, `seq u32`, first 8 bytes of the table digest, `rev u32`, `units[8]`, 32 limit records of `lo i32, hi i32, flags u8` (bit0 enabled, bit1 has-lo, bit2 has-hi), zero padding, CRC-32C in the last 4 bytes. A slot is valid when magic, digest prefix and CRC match. Load takes the valid slot with the higher `seq`; write goes to the other slot with `seq + 1`.
- Validation of a proposal, in this order: empty or over 32 entries → `REJECT_MALFORMED`; a proposal already pending → `REJECT_PENDING`; per entry: unknown signal, part, field, quantity or alternative → `REJECT_UNKNOWN`; delay, global fields → `REJECT_NOT_ADJUSTABLE`; a limit value outside its hard bounds, or a disable where `can_disable` is false → `REJECT_OUT_OF_BOUNDS`, except that bounds with min == max and a value different from the default are `REJECT_NOT_ADJUSTABLE`; after applying all entries a limit with `lo >= hi` → `REJECT_OUT_OF_BOUNDS`. Field mapping: `FIELD_LO_MEDIUM`/`FIELD_HI_MEDIUM` address the limit with that `part` and priority medium, `..._HIGH` priority high, `FIELD_ENABLED` both priorities of that part.
- CONFIRM applies only when a proposal is pending, not expired, and every page has been shown (`CONFIRM_PAGE_MS` each).

- [ ] **Step 1: Failing tests:** defaults on empty storage with `bad == false` when both slots are simply blank and `true` when a slot has a magic but a bad CRC; apply → `rev + 1`, persisted, reloaded equal; reject cases for every reason; confirm before all pages shown does nothing; timeout gives `STAGED_TIMED_OUT`; a second proposal while one is pending is rejected and the first stays; unit choice applies; against the real `TABLE` every limit proposal is `REJECT_NOT_ADJUSTABLE`; **power-cut test (Review Focus 2):** for every truncation length 0..=320 of the new slot's write, a reload returns exactly the old or exactly the new settings; a slot written for another table digest is ignored; echo lists every limit and unit.
- [ ] **Step 2: Run** — expected: compile failure. **Step 3: Implement. Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `safety core: settings staging, hardware confirm, two-copy storage`.

---

### Task 5: Host watch

**Files:** Create `crates/nxsafe-core/src/hostwatch.rs`, `crates/nxsafe-core/tests/hostwatch_tests.rs`.

**Interfaces (produces):**
```rust
pub struct Sent<'a> { pub alarm_seq: u32, pub alarm_changed_ms: u64, pub alarms: &'a [AlarmEntry<'a>],
                      pub block_seq: u32, pub block_changed_ms: u64, pub numerics: &'a [NumericEntry<'a>] }
pub struct HostWatch { /* fail_since, pass_since, alarm, resets, grace_until, last frame_counter + time */ }
impl HostWatch {
    pub fn new(table: &Table, now_ms: u64) -> Self;
    pub fn heartbeat(&mut self, table: &Table, hb: &Heartbeat, sent: &Sent<'_>, now_ms: u64);
    pub fn tick(&mut self, table: &Table, silent_for_ms: u64, now_ms: u64);
    pub fn untrusted(&self) -> bool; pub fn display_failure(&self) -> bool;
    pub fn take_ap_reset(&mut self) -> bool;
}
```
- A heartbeat passes when: `frame_counter` differs from the previous heartbeat's, or the previous one is less than `PEER_SILENT_MS` old; each rendered sequence equals the sent one, or the sent one changed less than `PEER_SILENT_MS` ago; when both sequences are current, `alarms_shown >= min(alarms.len(), min_alarm_slots)` and at least 1 if any alarm is sent, every entry whose signal is in `required_numerics` has its bit in `shown_mask`, and `token == display_token(alarms, alarms_shown, numerics, shown_mask)`.
- `tick`: silence over `PEER_SILENT_MS` is a failure too. Failing continuously for `PEER_SILENT_MS` → untrusted; for `DISPLAY_FAIL_MS` and outside the grace period → display failure. Passing continuously for `DISPLAY_FAIL_MS` clears both. Display failure for `ap_reset_after_ms` → one reset request, then a new grace of `host_boot_grace_ms`; at most `max_ap_resets` requests until the host has passed once.

- [ ] **Step 1: Failing tests:** each check failing alone raises display failure at `DISPLAY_FAIL_MS` and not before; a one-heartbeat lag after a change is tolerated; a blank screen report (`alarms_shown == 0` with an alarm sent) fails; recovery clears after `DISPLAY_FAIL_MS` of passes; no alarm during boot grace with a silent host; **Review Focus 5:** a host that never comes up gets exactly `max_ap_resets` reset requests, spaced by grace plus `ap_reset_after_ms`, and the alarm stays; the reset count restarts after a pass.
- [ ] **Step 2: Run** — expected: compile failure. **Step 3: Implement. Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `safety core: host watch (display trust, failure alarm, bounded AP reset)`.

---

### Task 6: The core: wiring, outbound frames, trusted view, alarm log

**Files:** Create `crates/nxsafe-core/src/core.rs`, `crates/nxsafe-core/tests/core_tests.rs`.

**Interfaces (produces):**
```rust
pub enum Key { AudioPause, Confirm }
pub struct TrustedView<'a> { pub hr: &'a str, pub spo2: &'a str, pub alarm: u8 /* 0 none, 1..=3 */, pub staged: Option<&'a str> }
pub struct Core<P: Platform, S: Storage> { /* ... */ }
impl<P: Platform, S: Storage> Core<P, S> {
    pub fn new(table: &'static Table, platform: P, storage: S, device_key: [u8; 32], identity: Identity, now_ms: u64) -> Self;
    pub fn measurement(&mut self, signal_idx: u16, part: u8, value_x10: i32, quality: u8, now_ms: u64);
    pub fn beat(&mut self, now_ms: u64); pub fn breath(&mut self, now_ms: u64);
    pub fn technical(&mut self, code: u16, signal_idx: u16, active: bool, now_ms: u64);
    pub fn key(&mut self, key: Key, now_ms: u64);
    pub fn link_rx(&mut self, frame: &[u8], now_ms: u64, reply: &mut [u8]) -> usize;   // reply length, 0 if none
    pub fn tick(&mut self, now_ms: u64);
    pub fn next_frame(&mut self, now_ms: u64, out: &mut [u8]) -> usize;                // 0 when nothing is due
    pub fn annunciation(&self, now_ms: u64) -> Annunciation;
    pub fn trusted_view<'a>(&self, buf: &'a mut [u8; 64]) -> TrustedView<'a>;
    pub fn take_ap_reset(&mut self) -> bool;
    pub fn alarms(&self) -> impl Iterator<Item = &Alarm>;
    pub fn storage(&self) -> &S; pub fn ai_advisories(&self) -> u32;
}
```
- `tick`: settings tick → conditions → alarms (adding host-watch display failure, link errors, catalog mismatch and settings-storage technical causes) → host watch tick → alarm log (a 16-byte record on every high-priority onset and end: kind, alarm id, `now_ms`).
- `next_frame`, only when the link is established: `AlarmState` when the alarm sequence changed or 250 ms passed; `Numerics` when a value's text changed or 1 s passed; `TechStatus` and `SettingsEcho` (all pages) when changed. The last sent `AlarmState` and `Numerics` payloads are kept and are what the host watch compares against.
- Numeric text: `---` unless the signal is armed, not stale and quality OK; otherwise `fmt_x10(convert(value))` in the unit chosen for its quantity; unit text through `display_safe`.
- Link errors: more than 10 rejected or lost frames within 1 s raises `TECH_LINK_ERRORS`, held for 5 s after the last burst (builder's values, spec §8).
- `link_rx`: `Heartbeat` → host watch; `SettingsPropose` → settings; `AiAdvisory` → counted only; `TimeSync` → stored offset. Nothing else has any effect.

- [ ] **Step 1: Failing tests:** an end-to-end pair (core + a host `Endpoint`): handshake, then `AlarmState` within 250 ms of a limit violation carrying the id from `alarm_id::limit`, the generated text and priority; numerics text and unit, `---` when stale, °F after a confirmed unit change; propose → trusted view shows the staged line → CONFIRM → `SettingsEcho` applied and the limit moves; a quiet host raises `DISPLAY FAILURE` after grace and `take_ap_reset` fires; a correct heartbeat stream (built with `display_token` over what was received) keeps the display trusted; high-priority onset and end are in the storage log; **Review Focus 1:** a scripted alarm scenario run twice, once with a silent host and once with 5,000 pseudo-random host frames (valid heartbeats with wrong tokens, proposals, advisories, garbage), gives identical sequences of `(time, id, phase, acknowledged)` for non-technical alarms and identical audio priority whenever no technical alarm is active.
- [ ] **Step 2: Run** — expected: compile failure. **Step 3: Implement. Step 4: Run** `make test-safety-link` — expected: pass, clippy clean, aarch64 build works.
- [ ] **Step 5: Commit** `safety core: core wiring, outbound frames, trusted view, alarm log`.

---

### Task 7: Emulator and alarm-delay measurement

**Files:** Create `tools/safety_mcu_emu/{Cargo.toml,Cargo.lock,src/lib.rs,src/main.rs,src/timeline.rs,timelines/*.json,tests/emu_tests.rs,README.md}`. Modify root `Cargo.toml` (`exclude`), `Makefile` (`test-safety-mcu-emu`), `.github/workflows/ci.yml`.

**Interfaces (produces):**
```rust
pub struct Emu { /* Core<HostPlatform, MemStorage>, the mounted kernel Sim + Bus + Catalog, a Timeline */ }
impl Emu {
    pub fn new(scenario_json: &[u8], timeline: Timeline, device_key: [u8; 32]) -> Result<Emu, String>;
    pub fn step(&mut self, now_ms: u64);                       // advance sim, feed the core, tick
    pub fn core(&mut self) -> &mut Core<HostPlatform, MemStorage>;
}
pub struct Timeline { pub events: Vec<TimedEvent> }             // at_ms + Beats(on/off) | Breaths(on/off) | Tech{code, signal, active} | Key(..)
impl Timeline { pub fn parse(json: &[u8]) -> Result<Timeline, String>; pub fn empty() -> Timeline; }
```
- The crate mounts `src/kernel/{json_lite,medical_catalog,vitals_bus,vitals_sim}.rs` (and whatever leaves they need) by `#[path]`, as `tests/medical_gui_tests.rs` does. Each step it advances the real `Sim`, reads every table signal's numeric or group reading off the `Bus`, and passes value and quality to the core. Beats are emitted at the simulated heart rate and breaths at the simulated respiration rate unless the timeline switches them off. It contains no alarm logic.
- `main.rs`: `safety_mcu_emu <scenario.json> [timeline.json]`, frames over stdin/stdout with a 2-byte little-endian length prefix, key presses from the timeline. Wall-clock driven; everything else is the library.
- It is excluded from the workspace (own `Cargo.lock`, like `tools/miot-provision`), built for the host: `cargo test --manifest-path tools/safety_mcu_emu/Cargo.toml --target host-tuple`.

- [ ] **Step 1: Failing tests:** the `desaturation` scenario raises the SpO2 limit alarms and no others; a timeline that stops beats raises `ASYSTOLE`, and one that stops breaths raises `APNEA`; a full scenario over an in-process pipe with a host `Endpoint` answering heartbeats keeps the display trusted throughout; **alarm-delay measurement:** for asystole, apnea and a limit step, over 200 phase offsets of the 10 ms step, the delay from the triggering event to the annunciation change is within `[configured delay, configured delay + one step]`, and the test prints min/mean/max.
- [ ] **Step 2: Run** — expected: compile failure. **Step 3: Implement. Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `safety mcu emulator: real core driven by the kernel simulator, alarm-delay measurement`.

---

### Task 8: Fuzz target, documentation, wiring

**Files:** Create `fuzz/fuzz_targets/safety_core_events.rs`, `docs/architecture/safety-mcu-alarm-core.md`. Modify `fuzz/Cargo.toml`, `.github/workflows/fuzz-nightly.yml`, `AGENTS.md`.

- Fuzz target: decode the input into a sequence of core events (measurement, beat, breath, technical, key, link frame, time advance up to 5 s) against the fixture table. Nothing panics. After every event: `equipment_failure` implies `audio == Some(3)`; no alarm exists for a disarmed signal; the number of alarms never exceeds the slots; an alarm whose table limit has `can_disable == false` is never disabled.
- The document describes inputs, outputs, each alarm condition, the key and arming policy, settings flow, storage layout, host watch, the DESIGN VALUES and the sign-off flag, and what is not here (detector, drivers, tone patterns).

- [ ] **Step 1: Run the fuzz target** for 120 s on the pinned nightly — expected: no crash. Fix anything it finds with a regression test first.
- [ ] **Step 2: Gates:** `cargo fmt --check`, both clippy commands, `python3 tools/ci/check_tree_hygiene.py`, `check_workflow_policy.py`, `cargo deny check` (baseline: advisories fail on main).
- [ ] **Step 3: Write the document and the AGENTS.md entries.**
- [ ] **Step 4: Final run:** `make test-safety-link lint-safety-table test-safety-mcu-emu`, the pytest file, `cargo test --target host-tuple --test medical_gui_tests`.
- [ ] **Step 5: Commit** `safety core: fuzz target, alarm-core reference, wiring`.

## Not in this plan

QRS detection, drivers, tone and flash patterns, the RTIC firmware and Ferrocene, kernel integration, the remaining IEC 60601-1-8 states (alarm off, alarm paused, reminder signals), clinical hard bounds and the sign-off itself.
