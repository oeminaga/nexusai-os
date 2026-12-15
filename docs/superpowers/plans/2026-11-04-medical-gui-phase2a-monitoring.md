# Medical GUI — Phase 2a (Rest of monitoring) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Complete the monitoring family: trend history, multiple simulated beds, event markers, case timers, NIBP cycle, infusions and fluid balance, a bed grid, and the remaining monitoring presets (induction, icu_bedside, transport, central_station, case_board, anesthesia_record). Also close the two deferred phase-1 defects.

**Architecture:** builds on phase 1 (on `main` at 49a2127b).
- A new pure trend store samples every numeric/group signal once every 5 s into a 24 h ring per signal per bed. It is fed from `vitals::advance`, so nothing new is scheduled.
- The bus becomes one `Bus` per bed: index 0 is the local bed and indexes 1–8 are `bed1`..`bed8`. Each bed has its own simulator.
- Events live in a pure per-bed event log.
- New NXUI widgets are parsed in `ui_markup.rs`, sized in `ui_layout.rs`, drawn natively in `ui_engine.rs` and checked by `medical_policy.rs`.
- Presets are data.

**Tech Stack:** Rust `no_std` + `alloc`; `json_lite`; host tests under `--target host-tuple`; Python 3 for the packer and NXUI mirror; `tools/qemu_harness` + QMP.

**Spec:** `docs/superpowers/specs/2026-11-04-medical-gui-templates-design.md` — phase 2 of §Phasing (the AI customise/create half is a separate plan, 2b). Widget rows are in §4 ("Time series", "Categorical, text, records", "Events, time, place"), presets in §5, history/beds in §7, and display rules in §4a.

## Global Constraints

- Everything in phase 1's Global Constraints still holds (data not Rust literals, ≤ 24-char names, real-module host tests, no allocation on the bus/trend hot path after construction, partial redraw only, fixed footer, `---` + tag on stale/disconnected, limit shown in text, placeholders flagged, parser catalog-agnostic, `nxui_check.py` parity, commit only own hunks, KV-seed rebake noted when `.agents/nexusai/` changes).
- All vitals state stays on core 0 behind the single `vitals` spin::Mutex. It is never held across MicroPython calls or drawing (SP1).
- **Trend store:** 1 sample / 5 s, 24 h = 17 280 samples per series, `i32` ×10 values. Memory is allocated only for beds that have a running source. A missing sample (signal not Ok) is stored as the sentinel `i32::MIN` and drawn as a gap, never as 0.
- **Beds:** no prefix = local bed (index 0); `bed1`..`bed8`. The bus holds bed labels only, never patient identity.
- File writes (anesthesia record export, event log export) go only under `/var/medical/records/`, through `fs_acl::write_allowed`, and each one writes an audit row (`logging`/`audit` ConfigChange-style row with path + SHA-256, never PHI).
- Events are display data. Nothing on screen is computed from them except elapsed times.
- Policy ruling from phase 1 (Ruling 5) still applies: documents may only narrow limits, and any limited reading needs an `alarm_bar`.

## Review Focus

1. **Trend ring behind capacity / long gap** (sim started, window opened 30 h later): the trend shows the newest 24 h, and catch-up sampling is bounded to the ring capacity. → Task 2 test `trend_long_gap_bounded_and_newest_kept`.
2. **Signal goes stale mid-trend:** samples while not Ok are gaps (`i32::MIN`), and the renderer breaks the line, never dropping to 0. → Task 2 test `trend_records_gap_when_not_ok`, Task 6 test `trend_points_break_at_gaps`.
3. **A bed with no source** in a `bed_grid` or `central_station` shows `NO SIGNAL`, and it does not alias the local bed. → Task 3 test `bed_without_source_reads_disconnected`.
4. **Event pressed with no case running** (a `case_timer` before Induction): the timer shows `--:--`, not 00:00 or a negative value. → Task 4 test `case_timer_before_start_shows_dashes`.
5. **Export path traversal / ACL** (`export` with a crafted case name): the name is validated with `valid_name`, writes outside `/var/medical/records/` are refused, and an ACL deny is reported, not ignored. → Task 8 test `record_path_rejects_traversal`.

---

## File Structure

| File | Responsibility |
|---|---|
| `src/kernel/vitals_trend.rs` | Pure: per-series 5 s / 24 h ring, gap sentinel, window/interval queries |
| `src/kernel/vitals_events.rs` | Pure: per-bed event log (label, t_ms), case start, elapsed helpers |
| `src/kernel/vitals_bus.rs` | + pure formatting helpers for timers, trend rows, bed tiles |
| `src/kernel/vitals.rs` | Glue: `Vec<BedState>` (bus, sim, trend, events), bed-aware API, demo fix |
| `src/kernel/vitals_sim.rs` | `request_nibp()`, per-bed seed offset |
| `src/kernel/ui_markup.rs`, `ui_layout.rs` | New kinds: parse + size |
| `src/kernel/ui_engine.rs` | New kinds: bind + draw (partial) |
| `src/kernel/medical_policy.rs` | Kind pairings for new widgets |
| `src/kernel/cli.rs` | `vitals sim start <sc> [bed=N]`, `vitals event`, `vitals export`, demo-stop guard |
| `micropython_port/ui.py` | Python-renderer fallback text for new kinds |
| `tools/nxui_check.py`, `tests/fixtures/nxui/` | Mirror + parity fixtures |
| `.agents/nexusai/medical/signals.json` | + `uo`, `ebl`, `infusion_1..4`, NIBP `cycle_s` |
| `.agents/nexusai/medical/scenarios/` | + `icu.json`, `induction_case.json`, `ward.json` |
| `.agents/nexusai/medical/presets/` | + 6 presets with manifests |
| `tests/medical_gui_tests.rs`, `tests/nxui_tests.rs`, `tests/python/test_build_agentic_bundle.py` | Host tests |
| `tools/qemu_harness/scenarios/medical_monitor.py` | QEMU additions |

---

### Task 1: Deferred phase-1 fixes

**Files:** `src/kernel/cli.rs` (`handle_monitor_command`), `src/kernel/ui_engine.rs` (`draw_vital` note line), `src/kernel/vitals_bus.rs`, `tools/build_agentic_bundle.py`, tests.

**Interfaces:** Produces `pub fn note_fit(note: &str, avail_px: i32, width: impl Fn(&str, usize) -> i32) -> Option<usize>` in `vitals_bus.rs`. It returns the largest scale in `[2, 1]` at which the whole note fits, or `None`.

- [ ] **Step 1: Write failing tests:**
  - `note_fit_never_cuts`: a note that fits only at scale 1 → `Some(1)`; a note that fits nowhere → `None`.
  - `test_medical_scenario_loop_nan_rejected` (packer): `"loop_s": NaN` → `ValidationError` mentioning `loop_s`, not a traceback.
- [ ] **Step 2: Run** both crates → FAIL.
- [ ] **Step 3: Implement:**
  - `draw_vital` draws the note at `note_fit`'s scale. On `None` it draws `LIMIT` (the alarm bar carries the full text), never a truncated note.
  - The packer checks `math.isfinite` before `int()`.
  - `handle_monitor_command` stops the simulator on close only if `demo_started && kernel::vitals::demo_active()`.
- [ ] **Step 4: Run** → PASS; `make test-medical-gui` → PASS.
- [ ] **Step 5: Commit** `fix(medical): never cut a limit note; demo close only stops its own sim; loop_s NaN`.

### Task 2: Trend store — `vitals_trend.rs`

**Files:** Create `src/kernel/vitals_trend.rs`; modify `src/kernel/mod.rs`, `tests/medical_gui_tests.rs`.

**Interfaces:**
```rust
pub const TREND_PERIOD_MS: u32 = 5_000;
pub const TREND_SAMPLES: usize = 17_280;          // 24 h
pub const GAP: i32 = i32::MIN;
pub struct Series { /* ring of i32, head: u64 (absolute sample index), t0_ms */ }
impl Series {
    pub fn new() -> Series;                          // allocates TREND_SAMPLES once
    pub fn push(&mut self, v: Option<i32>);          // None → GAP
    pub fn head(&self) -> u64;
    pub fn window(&self, samples: usize, out: &mut [i32]) -> usize; // newest `samples`, oldest first
    pub fn at_interval(&self, every: usize, rows: usize, out: &mut [i32]) -> usize; // newest `rows` points spaced `every` samples, oldest first
}
pub struct Trend { /* one Series per numeric signal and per group part, catalog order */ }
impl Trend {
    pub fn new(cat: &Catalog) -> Trend;
    pub fn series(&self, signal: usize, part: usize) -> Option<&Series>;
    pub fn sample(&mut self, bus: &Bus, cat: &Catalog, now_ms: u32);  // pushes due samples since last call
}
```
`sample` pushes `floor((now - last) / 5000)` samples, capped at `TREND_SAMPLES`. Each push records the bus value if its quality is Ok, else `GAP`. Catch-up beyond one sample repeats the current reading (the bus keeps no history). If the gap is longer than the signal's `stale_ms`, it pushes `GAP` instead.

- [ ] **Step 1: Write failing tests:**
  - `trend_samples_every_5s`: publish hr=720; sample at 0, 5000, 10 000 → head 3, `window(3)` = [720,720,720].
  - `trend_records_gap_when_not_ok`: never-published spo2 → `window` holds `GAP`.
  - `trend_long_gap_bounded_and_newest_kept`: sample at 0 then at 30 h → head grows by exactly `TREND_SAMPLES`, and `window(TREND_SAMPLES)` contains no garbage (every value equals the reading or `GAP`).
  - `trend_at_interval_5min`: 60 samples of a ramp, `at_interval(every=60/5min→60 samples)`, rows=… → spacing and order exact.
  - `trend_group_parts_separate`: nibp parts sampled into 3 series.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(medical): 24 h trend store, 5 s cadence, gap sentinel`.

### Task 3: Multiple beds + event log in the glue

**Files:** Create `src/kernel/vitals_events.rs`; modify `src/kernel/vitals.rs`, `src/kernel/vitals_sim.rs`, `src/kernel/cli.rs`, `src/kernel/ui_engine.rs` (binding resolves bed), `src/kernel/medical_policy.rs` (bed-prefixed `required` unchanged), tests.

**Interfaces:**
```rust
// vitals_events.rs (pure)
pub struct Event { pub label: String, pub t_ms: u32 }
pub struct EventLog { /* bounded: 256 events, oldest dropped */ }
impl EventLog { pub fn new() -> EventLog; pub fn push(&mut self, label: &str, t_ms: u32);
    pub fn events(&self) -> &[Event]; pub fn case_start(&self) -> Option<u32>; // first "Induction" (or first event when none)
    pub fn last(&self, label: &str) -> Option<u32>; }
pub fn elapsed_text(start: Option<u32>, now_ms: u32) -> String;   // "--:--" when None, "MM:SS" <1 h, "H:MM:SS" after
pub fn countdown_text(start: Option<u32>, seconds: u32, now_ms: u32) -> String; // "--:--" / "MM:SS" / "DUE" at 0
// vitals.rs
pub const MAX_BEDS: usize = 9;  // 0 = local, 1..=8
pub fn sim_start_bed(bed: usize, scenario: &str) -> Result<(), &'static str>;
pub fn sim_stop_bed(bed: usize);
pub fn with_bed<R>(bed: usize, f: impl FnOnce(&Bus, &Trend, &EventLog, &Catalog) -> R) -> Option<R>;
pub fn push_event(bed: usize, label: &str) -> Result<(), &'static str>;
pub fn request_nibp(bed: usize);
// vitals_sim.rs
impl Sim { pub fn request_nibp(&mut self, now_ms: u32); }   // next advance publishes nibp at now
```
- The existing `sim_start`/`with_bus` keep working as bed 0 wrappers.
- Each bed's sim seed is `scenario.seed + bed`, so beds differ.
- `advance(now)` advances every running bed and samples every running bed's trend.
- CLI changes:
  - `vitals sim start <scenario> [bed=N]`, `vitals sim stop [bed=N]` (no bed = 0)
  - `vitals event <label> [bed=N]`
  - `vitals status` lists running beds
- The engine binds `bedN.x` to bed N's bus. A bed with no source reads Disconnected.

- [ ] **Step 1: Write failing tests** (pure parts in `tests/medical_gui_tests.rs`):
  - `event_log_bounded_and_case_start`: 300 pushes → 256 kept, oldest dropped; `case_start` = first Induction.
  - `case_timer_before_start_shows_dashes`: `elapsed_text(None, …) == "--:--"`; `elapsed_text(Some(0), 65_000) == "01:05"`; `elapsed_text(Some(0), 3_725_000) == "1:02:05"`.
  - `countdown_text_due`: 60 s countdown at 61 s → `"DUE"`.
  - `sim_request_nibp_publishes_now`: after `request_nibp(t)`, `advance(t+1)` → `group(nibp).age_ms ≤ 1`.
  - `beds_get_distinct_seeds`: two Sims of the same scenario, seed offsets 1 and 2 → different ecg samples.
  - `bed_without_source_reads_disconnected`: pure helper `pub fn bed_index(src: &SignalRef) -> usize` (local → 0, bedN → N); a bed bus never published → Disconnected.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS; aarch64 build OK.
- [ ] **Step 5: Commit** `feat(medical): up to 8 simulated beds, per-bed trends and event log`.

### Task 4: Catalog + scenario data for phase 2a

**Files:** `.agents/nexusai/medical/signals.json`, new scenarios `icu.json`, `induction_case.json`, `ward.json`, `tools/build_agentic_bundle.py` (new keys), `src/kernel/medical_catalog.rs` (new keys), tests.

**Interfaces:**
- Signals added (placeholder: true):
  - `uo` (numeric, mL/h, digits 0, limits lo 30 med)
  - `ebl` (numeric, mL, digits 0)
  - `infusion_1`..`infusion_4` (group, parts `rate`,`total`, units `mL/h`; label `Infusion N`; no limits)
- Optional numeric/group key `cycle_s` (NIBP: 300). Parsed into `Signal.cycle_s: u32` (0 = none). The NIBP sim cycle reads it instead of a hard-coded 300.
- Optional signal key `drug` is NOT added. The drug name is an NXUI `label=` on the `infusion` widget (display text, not catalog data).
- Scenarios:
  - `icu.json`: normal-ish vitals, cvp, uo 60, infusion_1 [5.0, 0], infusion_2 [12.0, 0]; totals ramp linearly.
  - `induction_case.json`: normal vitals with events scripted via a new optional scenario key `"events": [{"label":"Induction","at_s":10},{"label":"Intubation","at_s":40},{"label":"Incision","at_s":120}]`. It adds a hypotension dip after induction and a MAC rise after intubation.
  - `ward.json`: hr/spo2/nibp/rr/temp only.
- The sim pushes scripted events into the bed's `EventLog` (Task 3) at `at_s` (once per loop when `loop_s` is set).

- [ ] **Step 1: Write failing tests:** `catalog_parses_cycle_s`; `scenario_events_parse_and_fire` (the sim fires Induction at 10 s into the event log); packer `test_medical_scenario_events_validated` (unknown key / negative `at_s` rejected).
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS; `make lint-agentic` OK.
- [ ] **Step 5: Commit** `feat(medical): uo/ebl/infusions, NIBP cycle_s, scripted scenario events`.

### Task 5: NXUI widgets (parser + layout + mirror)

**Files:** `src/kernel/ui_markup.rs`, `src/kernel/ui_layout.rs`, `tools/nxui_check.py`, `docs/gui/nxui.md`, fixtures, `tests/nxui_tests.rs`.

**Interfaces:** new kinds and attributes (`src` uses `Rule::Signal`; a list of signals uses a new `Rule::SignalList` = 1..6 comma-separated signals):

| widget | attributes | required | id kind | height |
|---|---|---|---|---|
| `trend` | `src`, `window=15m\|1h\|4h\|8h\|24h` (default 1h), `lo`, `hi`, `color`, `label`, `h` 48..600 (default 120) | `src` | yes (slug from src) | `h` |
| `trend_table` | `src` (SignalList), `interval=1m\|5m\|15m` (default 5m), `rows` 1..20 (default 8) | `src` | yes | 40 × (rows+1) |
| `events` | `options` (List, 1..8), `on` | `options` | yes | 56 |
| `case_timer` | `kind=case\|tourniquet\|redose` (default case), `seconds` 60..86400 (redose/tourniquet), `label`, `bed` 0..8 | — | yes | 80 |
| `nibp_cycle` | `src` (group, default `nibp`), `bed` 0..8 | — | yes | 80 |
| `infusion` | `src` (group), `label` Text 24 | `src` | yes | 56 |
| `fluid_balance` | `src` (SignalList of outputs, e.g. `uo,ebl`), `label` | `src` | yes | 120 |
| `bed_grid` | `beds` 1..8, `cols` 1..4 (default 4), `mode=vitals\|case` (default vitals) | `beds` | yes (`bed_grid`) | 140 × ceil(beds/cols) |

- `events` slugs its id from text, else `events`.
- `case_timer`, `nibp_cycle` and `fluid_balance` slug from text, else from kind.
- The `lo < hi` cross-check from `vital` also applies to `trend`.

- [ ] **Step 1: Write failing tests:** `phase2a_kinds_parse` (one doc with all eight), `signal_list_rule` (`hr,spo2` ok; 7 items, empty item or bad token → `bad-value`), `trend_lo_ge_hi`, `bed_grid_requires_beds`, `layout_heights_phase2a`, plus valid/invalid fixtures for parity.
- [ ] **Step 2: Run** nxui_tests + `pytest tests/python/test_nxui_check.py` → FAIL. **Step 3: Implement + mirror.** **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(nxui): trend, trend_table, events, case_timer, nibp_cycle, infusion, fluid_balance, bed_grid`.

### Task 6: Policy pairings + native drawing

**Files:** `src/kernel/medical_policy.rs`, `src/kernel/ui_engine.rs`, `src/kernel/vitals_bus.rs` (pure draw helpers), `micropython_port/ui.py`, tests.

**Interfaces:**
- Policy kind pairs (`kind-mismatch` otherwise):
  - `trend`: Numeric or Group (a group trends its last part, e.g. MAP)
  - `trend_table`: each item Numeric or Group
  - `infusion`: Group with parts `rate,total`
  - `fluid_balance`: each item Numeric
  - `nibp_cycle`: Group with a `cycle_s` > 0

  `limit-widened` applies to `trend` lo/hi exactly as for `vital`. `alarm-bar-missing` is unchanged (trends don't count).
- Pure helpers in `vitals_bus.rs` (host-tested):
  - `pub fn trend_points(samples: &[i32], w: i32, h: i32, lo: i32, hi: i32) -> Vec<Option<(i32,i32)>>`: `None` at `GAP`, y clamped to the rect.
  - `pub fn trend_scale(samples: &[i32], cat_range: Option<(i32,i32)>, limits: (Option<i32>,Option<i32>)) -> (i32,i32)`: the axis covers data and limits with 10 % headroom; a flat series gets ±1 unit.
  - `pub fn trend_row_text(t_label: &str, vals: &[Option<i32>], digits: &[u8]) -> String` (`---` for a gap).
  - `pub fn bed_tile_lines(bed: usize, hr: Reading, spo2: Reading, nibp: (Reading, [i32;3]), worst: Option<&str>) -> [String; 3]`.
  - `pub fn fluid_text(in_ml: i32, out_ml: i32) -> String` (`IN 1200  OUT 450  NET +750`).
- Drawing:
  - `trend`: axis labels at the min/max of the scale, the limit band as a dim fill, and the line broken at gaps. It redraws only when the trend head advanced, i.e. every 5 s.
  - `trend_table`: header row with signal labels and time stamps (`-5m`, `-10m`, …).
  - `events`: one button per option; pressing one calls `vitals::push_event(bed,label)` and marks every `trend` in the window dirty. Trends draw a small tick plus the first letter at each event time.
  - `case_timer`: `elapsed_text` / `countdown_text`. Tourniquet starts at the last `Tourniquet` event and redose at the last `Antibiotic` event.
  - `nibp_cycle`: `Next BP MM:SS` from the group's age and `cycle_s`, plus a "Start BP" button → `vitals::request_nibp`.
  - `infusion`: `label  rate mL/h  total mL`.
  - `fluid_balance`: an `input` box for IN mL (typed by the operator, stored in widget state) plus OUT summed from the `src` signals' latest totals, rendered via `fluid_text`.
  - `bed_grid`: one tile per bed with the bed name, HR/SpO₂/NIBP and the worst violation text (`mode=case`: phase = last event label + `elapsed_text(case_start)`).
- `ui.py`: each new kind draws its `ui_get` display string in a box (trend shows `trend (native only)`).

- [ ] **Step 1: Write failing tests:** `policy_phase2a_pairs` (trend on wave → mismatch; infusion on nibp → mismatch; nibp_cycle on hr → mismatch; trend lo widened → `limit-widened`); `trend_points_break_at_gaps`; `trend_scale_covers_limits_and_flat`; `trend_row_text_gaps`; `bed_tile_lines_no_signal`; `fluid_text_net_sign`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** host crates → PASS; aarch64 build + clippy correctness + fmt clean; `make test-nxui` and `make test-medical-gui` → PASS.
- [ ] **Step 5: Commit** `feat(medical): draw trends, tables, events, timers, infusions, fluids, bed grid`.

### Task 7: Presets

**Files:** `.agents/nexusai/medical/presets/{induction,icu_bedside,transport,central_station,case_board,anesthesia_record}.{nxui,json}`, `tests/medical_gui_tests.rs`.

**Interfaces:**
- Manifests carry `summary`, `keywords`, `family: "monitoring"`, `required` and `demo_scenario`.
- Required lists (placeholders):
  - induction: hr, spo2, nibp, etco2
  - icu_bedside: hr, spo2, nibp, rr
  - transport: hr, spo2, nibp
  - central_station: [] (uses `bed_grid`)
  - case_board: []
  - anesthesia_record: hr, spo2, nibp, etco2
- Demo scenarios: induction → `induction_case`; icu_bedside → `icu`; transport → `demo`; central_station → `ward` (the demo command starts beds 1..4 with `ward`, `demo`, `icu`, `ward`, via the manifest key `"demo_beds": ["ward","demo","icu","ward"]`, an optional key validated by the packer); case_board → same `demo_beds`; anesthesia_record → `induction_case`.
- Layouts (spec §5):
  - `induction`: ECG, pleth, capnogram + large HR/SpO₂/NIBP/EtCO₂ + `nibp_cycle` + `events`.
  - `icu_bedside`: ECG ×2, pleth, ABP, CVP, resp; `trend` hr/map 8h; 2 `infusion`; `fluid_balance src="uo,ebl"`.
  - `transport`: 3 waves, `size=l` vitals.
  - `central_station`: `bed_grid beds=4`.
  - `case_board`: `bed_grid beds=4 mode=case`.
  - `anesthesia_record`: `trend_table src="hr,spo2,nibp,etco2,mac" interval=5m rows=12`, `events`, `case_timer`, an `export` button (Task 8).
- `monitor <preset> demo` honours `demo_beds`: it starts each listed bed that has no running sim and stops only the beds it started.

- [ ] **Step 1: Write failing test** `phase2a_presets_parse_fit_and_pass_policy`: all six parse, pass the policy with their `required`, fit 1280×720 above the footer with no overflow, and the worst-case value text fits (same checks as the phase-1 preset test; reuse its helper rather than copying it).
- [ ] **Step 2: Run** → FAIL. **Step 3: Write presets + `demo_beds` handling** (packer + cli). **Step 4: Run** → PASS; `make lint-agentic`; `nxui_check.py` on the presets.
- [ ] **Step 5: Commit** `feat(medical): induction, icu_bedside, transport, central_station, case_board, anesthesia_record presets` (note the KV seed rebake).

### Task 8: Anesthesia record export

**Files:** `src/kernel/vitals.rs`, `src/kernel/vitals_bus.rs` (pure record text + path), `src/kernel/cli.rs` (`vitals export [bed=N] <case-name>`), `src/kernel/ui_engine.rs` (`export` button handler `on=export`), `src/kernel/ui_markup.rs` + `tools/nxui_check.py` (`export` as a builtin handler), tests.

**Interfaces:**
- `pub fn record_path(case: &str) -> Option<String>`: `/var/medical/records/<case>.txt` when `valid_name(case)`, else `None`.
- `pub fn record_text(cat: &Catalog, trend: &Trend, events: &EventLog, interval_samples: usize, rows: usize, now_ms: u32) -> String`:
  - header line `NOT FOR PRIMARY MONITORING - SIMULATED|DEVICE - exported <uptime>`
  - one CSV row per interval (`t,-label…`) using `trend_row_text`
  - then `event,<label>,<elapsed>` lines
  - no patient identity anywhere
- `vitals::export(bed, case) -> Result<String /*path*/, &'static str>`:
  - `mkdir -p` the records dir
  - check `fs_acl::write_allowed`
  - write the file
  - write an audit row with the path and SHA-256 of the content
- The NXUI handler `export` (new builtin, like `save:`) exports with case name `case<YYYYMMDD-HHMMSS>` from wallclock, or `case<uptime_s>` without one.

- [ ] **Step 1: Write failing tests:** `record_path_rejects_traversal` (`../x`, `a/b`, empty → None; `case_1` → `/var/medical/records/case_1.txt`); `record_text_shape` (header line first, row count, `---` for gaps, events listed, no text that isn't from the catalog labels/units/events); nxui `export_handler_parses`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(medical): anesthesia record export, audited, /var/medical/records only`.

### Task 9: QEMU end-to-end additions

**Files:** `tools/qemu_harness/scenarios/medical_monitor.py`.

- [ ] **Step 1: Add steps:**
  1. `vitals sim start ward bed=1` and `vitals sim start icu bed=2` → `vitals status` lists beds 1 and 2.
  2. `monitor central_station demo` → `monitor: demo …`; a screendump shows four tiles (non-background ink in each quadrant); ESC.
  3. `monitor anesthesia_record demo`. Wait for the guest log to show `Induction` (poll `vitals status` events count ≥ 1). Press the `export` button via QMP (Tab to it + Enter). Expect `vitals: exported /var/medical/records/case`; `cat` that file → the first line contains `NOT FOR PRIMARY MONITORING`; ESC.
  4. `vitals export ../x` → `vitals: bad case name`.
  5. `vitals sim stop bed=1`, `vitals sim stop bed=2`; `vitals status` shows no beds.
- [ ] **Step 2: Run** `make test-medical-gui` → PASS. Then prove it can fail by breaking one expectation, see FAIL, and revert.
- [ ] **Step 3:** run the full host suite; list failures (the known 2 rknpu tests in `kernel_unit_tests` and 3 packer tests are pre-existing).
- [ ] **Step 4: Commit** `test(medical): QEMU beds, central station, record export`.

---

## Self-review notes

- Spec phase 2 (monitoring half): `trend` ✓ T5–6, `trend_table` ✓, `events` ✓, timers (`case_timer`, `nibp_cycle`) ✓, infusion/fluids ✓, remaining monitoring presets (induction, icu_bedside, transport, central_station, case_board, anesthesia_record) ✓ T7, history §7 ✓ T2, beds §7 ✓ T3, export §7 ✓ T8. `trend_multi` and `alarm_log`/`timeline` are deferred to phase 3 with the other event/time-series widgets. Plan 2b covers the policy-check AI customisation path.
- The phase-1 deferred items that matter (note truncation, demo stop guard, NaN loop) are in T1.
