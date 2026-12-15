# Medical GUI — Phase 1 (Foundation) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A working simulated anesthesia / PACU / physiological monitor on the device display, built from new NXUI monitoring widgets bound to a signal bus fed by a deterministic simulator.

**Architecture:** Signal definitions are data (`.agents/nexusai/medical/signals.json`), parsed by a pure catalog module. A pure signal bus holds the latest numerics and wave rings. A pure simulator writes to it, and runs lazily: whoever reads the bus first calls `vitals::advance(now_ms)` to catch it up, so nothing new is scheduled and everything stays on core 0. NXUI gains `wave`, `vital`, `vital_group` and `alarm_bar`; the native engine reads the bus while drawing and marks only changed widgets dirty. A pure medical policy pass checks a document against the catalog. Presets are `.nxui` data files.

**Tech Stack:** Rust `no_std` + `alloc` (kernel), `json_lite` for JSON, host tests under `--target host-tuple`, Python 3 for the packer and NXUI mirror, `tools/qemu_harness` + QMP for the QEMU test.

**Spec:** `docs/superpowers/specs/2026-11-04-medical-gui-templates-design.md` (phase 1 of §Phasing; component semantics §4, per-signal presentation §4a, policy §6.4, builder decisions §7, open items §8).

## Global Constraints

- Prompts, tools, skills, knowledge, catalog, scenarios and presets are data under `.agents/nexusai/`, never Rust literals (AGENTS.md).
- Data file names ≤ 24 chars before the extension (EFS2 32-byte path component).
- New pure logic is host-tested by mounting the REAL module via `#[path]` in a `[[test]]` crate with `required-features = ["host-unit-tests"]`. No replicas.
- `no_std`; no heap allocation on the bus publish/read hot path after `Bus::new`.
- Rendering is partial: a `wave` redraws only the columns of new samples plus the erase gap, never the whole window per tick.
- Every monitoring window draws a fixed footer that no document can remove: `NOT FOR PRIMARY MONITORING · SECONDARY DISPLAY`, followed by ` · SIMULATED` when any bound signal comes from the simulator.
- Quality `stale` or `disconnected` displays `---` plus a text tag (`NO SIGNAL` / `LEAD OFF`), never the last value.
- Out-of-range values show the limit in text (`SpO2 86 < 90`), not only colour.
- Limits in the catalog are placeholders: every signal entry carries `"placeholder": true`.
- The NXUI parser stays catalog-agnostic. Signal checks live in `medical_policy.rs`.
- `tools/nxui_check.py` must agree with `ui_markup.rs` on every fixture in `tests/fixtures/nxui/`.
- After any change under `.agents/nexusai/`, the KV seed must be rebaked (`make gen-kv-seed-mac`); note it in the final commit message, do not run it in CI.
- Commit only this plan's own hunks; another session may have uncommitted edits in this checkout (`src/drivers/vga.rs`, `src/kernel/agent_ui.rs`, …). Use `git add <paths>` and `git commit -- <paths>`.

## Review Focus

1. **Wave ring wrap and a reader that fell behind** (e.g. a window opened after 60 s of simulation, or a 2 s GUI stall): the reader must get the newest ≤ capacity samples and a `skipped` count, never stale or garbled samples. → Task 3 test `wave_reader_behind_capacity_gets_tail_and_skip_count`.
2. **Long gap before the first `advance`** (sim started, nobody looked for an hour): catch-up must be bounded to the ring capacity, not generate an hour of samples. → Task 4 test `advance_after_long_gap_is_bounded`.
3. **A preset bound to a signal the active scenario does not produce** (e.g. `bis` on a `pacu` scenario): the widget shows `---` / `NO SIGNAL`, and it does not crash or show 0. → Task 3 test `never_published_numeric_reads_disconnected`.
4. **Bed-prefixed `src`** (`bed2.hr`) in phase 1: it must parse, and since phase 1 has a single bed, a non-local bed reads disconnected rather than aliasing to the local bed. → Task 6 test `bed_prefix_parses_and_other_bed_is_distinct`.
5. **Monotonic-ms wrap** (`u32` ms wraps after ~49.7 days): staleness and wave timing must use wrapping arithmetic. → Task 3 test `staleness_survives_u32_wrap`.

---

## File Structure

| File | Responsibility |
|---|---|
| `.agents/nexusai/medical/signals.json` | Phase-1 signal catalog (data) |
| `.agents/nexusai/medical/scenarios/{normal,desaturation,hypotension,lead_off}.json` | Simulator scenarios (data) |
| `.agents/nexusai/medical/presets/{anesthesia_or,pacu,physio_monitor}.{nxui,json}` | Presets + manifests (data) |
| `tools/build_agentic_bundle.py`, `tools/agentic_schema.json` | Pack + validate `medical/` |
| `src/kernel/medical_catalog.rs` | Pure: parse/validate the catalog |
| `src/kernel/vitals_bus.rs` | Pure: numerics, groups, wave rings, quality |
| `src/kernel/vitals_sim.rs` | Pure: deterministic generator + scenario parse |
| `src/kernel/medical_policy.rs` | Pure: document vs catalog checks |
| `src/kernel/vitals.rs` | Glue: global bus/sim/catalog, `advance`, console verbs |
| `src/kernel/ui_markup.rs`, `ui_layout.rs`, `ui_runtime.rs`, `ui_engine.rs` | New kinds: parse, size, dirty, draw |
| `micropython_port/ui.py` | Python-renderer fallback for new kinds |
| `tools/nxui_check.py`, `tests/fixtures/nxui/{valid,invalid}/` | Host mirror + parity corpus |
| `tests/medical_gui_tests.rs` | Host tests for catalog, bus, sim, policy, presets |
| `tools/qemu_harness/scenarios/medical_monitor.py`, `Makefile` | QEMU end-to-end `test-medical-gui` |

---

### Task 1: Medical data directory in the agentic bundle

**Files:**
- Create: `.agents/nexusai/medical/signals.json`, `.agents/nexusai/medical/scenarios/normal.json`
- Modify: `tools/build_agentic_bundle.py`, `tools/agentic_schema.json`
- Test: `tests/python/test_build_agentic_bundle.py`

**Interfaces:**
- Produces: bundle entries at `medical/signals.json`, `medical/scenarios/<name>.json`, `medical/presets/<name>.nxui`, `medical/presets/<name>.json`, overlaid by the existing seed path onto `/etc/agentic/medical/...`.
- `signals.json` shape: `{"version": 1, "signals": [Signal...]}` where `Signal = {"id", "kind": "numeric"|"group"|"wave", "unit", "label", "color", "rate_hz"? (wave), "range"? [lo,hi] (wave), "digits"? (numeric), "parts"? ["sys","dia","map"] (group), "stale_ms"? (default 3000), "limits"? [{"lo"?, "hi"?, "prio": "low"|"med"|"high"}], "placeholder": true}`.
- Phase-1 ids: `ecg_ii`, `ecg_v5`, `hr`, `pleth`, `spo2`, `pr`, `pi`, `nibp` (group sys/dia/map), `abp` (group), `abp_wave`, `co2_wave`, `etco2`, `rr`, `resp_wave`, `temp_core`, `temp_skin`, `mac`, `bis`, `tof_ratio`, `eeg_fp1`, `eeg_fp2`, `emg_wave`, `eda`, `hrv_rmssd`, `cgm`. Units, colours, rates and limits come from spec §4a, e.g. `ecg_ii`: wave, mV, 250 Hz, range [-2.5,2.5], colour `ecg`; `spo2`: numeric, %, digits 0, limits `[{"lo":90,"prio":"med"},{"lo":85,"prio":"high"}]`, colour `spo2`; `hr`: limits `[{"lo":50,"hi":120,"prio":"med"}]`.
- Colour tokens: `ecg`, `spo2`, `art`, `pap`, `cvp`, `co2`, `resp`, `temp`, `eeg`, `gray`.

- [ ] **Step 1: Write failing packer tests** in `tests/python/test_build_agentic_bundle.py`:
  - `test_medical_signals_packed`: build from the real `.agents/nexusai`; assert `medical/signals.json` is an entry and every signal has `placeholder` true.
  - `test_medical_signal_bad_kind_rejected`: tmp tree with a signal `"kind": "video"` → `ValidationError` whose path is `medical/signals.json` and message contains `kind`.
  - `test_medical_duplicate_signal_id_rejected` → message contains `duplicate`.
  - `test_medical_preset_name_too_long_rejected`: `medical/presets/<25 chars>.nxui` → message contains `24`.
- [ ] **Step 2: Run** `python3 -m pytest tests/python/test_build_agentic_bundle.py -k medical -v` → FAIL (no medical support).
- [ ] **Step 3: Implement** in `build_agentic_bundle.py` a `validate_medical(source, schema) -> list[tuple[str, bytes]]`. It validates `signals.json` (kinds, unique ids, ids `[a-z][a-z0-9_]{0,23}`, known colour tokens, `wave` requires `rate_hz` 1..4000, `group` requires `parts`), scenario JSON (parses; `signals` keys reference known ids), and preset pairs (each `.nxui` has a `.json` manifest with `summary`, `keywords`, `family`, `required`, and every `required` id is a known signal). Limits go in `agentic_schema.json` under `"medical"`. Call it from the main collection loop. The directory is optional, so an absent `medical/` adds no entries.
- [ ] **Step 4: Write** `signals.json` (all phase-1 ids above) and `scenarios/normal.json` (`{"name":"normal","seed":1,"signals":{"hr":72,"spo2":98,"pr":72,"pi":3.2,"nibp":[120,80,93],"abp":[118,72,87],"etco2":36,"rr":12,"temp_core":36.8,"temp_skin":34.5,"mac":1.0,"bis":48,"tof_ratio":95,"eda":2.1,"hrv_rmssd":42,"cgm":110},"events":[]}`).
- [ ] **Step 5: Run** the Step 2 command → PASS; `make lint-agentic` → exit 0.
- [ ] **Step 6: Commit** `feat(medical): signal catalog + medical/ dir in the agentic bundle`.

### Task 2: Catalog parser — `medical_catalog.rs`

**Files:**
- Create: `src/kernel/medical_catalog.rs`, `tests/medical_gui_tests.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod medical_catalog;`), `Cargo.toml` (new `[[test]] name = "medical_gui_tests"`, `required-features = ["host-unit-tests"]`, like `nxui_tests`)

**Interfaces:**
- Consumes: `super::json_lite::{self, Value}`.
- Produces:
  ```rust
  pub enum SignalKind { Numeric, Group, Wave }
  pub enum Prio { Low, Med, High }
  pub struct Limit { pub lo: Option<i32>, pub hi: Option<i32>, pub prio: Prio } // values ×10 fixed-point
  pub struct Signal { pub id: String, pub kind: SignalKind, pub unit: String, pub label: String,
      pub color: String, pub rate_hz: u16, pub range: (i32, i32), pub digits: u8,
      pub parts: Vec<String>, pub stale_ms: u32, pub limits: Vec<Limit>, pub placeholder: bool }
  pub struct Catalog { pub signals: Vec<Signal> }
  impl Catalog { pub fn parse(json: &[u8]) -> Result<Catalog, CatalogError>;
                 pub fn get(&self, id: &str) -> Option<&Signal>; }
  pub struct CatalogError { pub code: &'static str, pub detail: String }
  ```
  Fixed-point: every numeric value and limit is stored ×10 (`36.8` → `368`) so the bus and sim stay integer; `digits` decides how it prints.

- [ ] **Step 1: Write failing tests** in `tests/medical_gui_tests.rs` (mount with `#[path = "../src/kernel/medical_catalog.rs"]`, plus `json_lite` the same way `kernel_unit_tests.rs` does):
  - `catalog_parses_shipped_file`: `include_bytes!("../.agents/nexusai/medical/signals.json")` parses; `get("spo2").unwrap().limits[0].lo == Some(900)`; `get("ecg_ii").unwrap().rate_hz == 250`.
  - `catalog_rejects_unknown_kind` → `code == "bad-kind"`.
  - `catalog_rejects_duplicate_id` → `code == "duplicate-id"`.
  - `catalog_default_stale_ms_is_3000`.
- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test medical_gui_tests` → FAIL (module missing).
- [ ] **Step 3: Implement** `Catalog::parse` with the same checks as Task 1's Python validator (codes `bad-json`, `bad-kind`, `bad-id`, `duplicate-id`, `bad-color`, `missing-rate`, `missing-parts`).
- [ ] **Step 4: Run** Step 2 → PASS; `cargo check --target aarch64-unknown-none --no-default-features` → OK.
- [ ] **Step 5: Commit** `feat(medical): pure signal catalog parser`.

### Task 3: Signal bus — `vitals_bus.rs`

**Files:**
- Create: `src/kernel/vitals_bus.rs`
- Modify: `src/kernel/mod.rs`, `tests/medical_gui_tests.rs`

**Interfaces:**
- Consumes: `medical_catalog::{Catalog, SignalKind}`.
- Produces:
  ```rust
  pub enum Quality { Ok, Stale, Disconnected, LeadOff }
  pub enum Origin { Sim, Device }
  pub struct Reading { pub value: i32, pub quality: Quality, pub origin: Origin, pub age_ms: u32 }
  pub struct Bus { /* one slot per catalog signal, index = catalog order */ }
  impl Bus {
      pub fn new(cat: &Catalog, wave_seconds: u32) -> Bus;   // allocates all rings here only
      pub fn index(&self, id: &str) -> Option<usize>;
      pub fn publish_numeric(&mut self, i: usize, v: i32, q: Quality, o: Origin, now_ms: u32);
      pub fn publish_group(&mut self, i: usize, parts: &[i32], q: Quality, o: Origin, now_ms: u32);
      pub fn publish_wave(&mut self, i: usize, samples: &[i16], q: Quality, o: Origin, now_ms: u32);
      pub fn numeric(&self, i: usize, now_ms: u32) -> Reading;
      pub fn group(&self, i: usize, now_ms: u32, out: &mut [i32]) -> Reading;
      pub fn wave_head(&self, i: usize) -> u64;                 // absolute index of next sample
      pub fn wave_read(&self, i: usize, from: u64, out: &mut [i16]) -> WaveRead;
      pub fn seq(&self, i: usize) -> u32;                       // bumps on every publish
  }
  pub struct WaveRead { pub n: usize, pub skipped: u64, pub quality: Quality }
  ```
  Staleness: `now_ms.wrapping_sub(last_ms) > stale_ms` → `Stale`; never published → `Disconnected`. Ring capacity = `rate_hz × wave_seconds` (glue passes 10).

- [ ] **Step 1: Write failing tests** (add a module mount for `vitals_bus.rs`):
  - `numeric_roundtrip_ok_then_stale`: publish spo2=980 at t=0; read at t=1000 → `Ok`, 980; at t=3001 → `Stale`.
  - `never_published_numeric_reads_disconnected`.
  - `staleness_survives_u32_wrap`: publish at `u32::MAX - 500`, read at `499` → `Ok`, `age_ms == 1000`.
  - `wave_read_returns_new_samples_only`: publish 100 then 50 samples; `wave_read(from=100)` → `n == 50`, `skipped == 0`.
  - `wave_reader_behind_capacity_gets_tail_and_skip_count`: capacity 2500 (250 Hz × 10 s); publish 3000 samples; `wave_read(from=0, out=[0;4096])` → `n == 2500`, `skipped == 500`, first sample equals published sample #500.
  - `group_roundtrip`: nibp `[1200, 800, 930]`.
  - `lead_off_quality_propagates_to_wave_read`.
- [ ] **Step 2: Run** the Task 2 Step 2 command → FAIL.
- [ ] **Step 3: Implement** `Bus`. Wave rings are `Vec<i16>` sized in `new`; the head is a `u64` absolute counter; publish writes modulo capacity.
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(medical): pure signal bus with wave rings and quality`.

### Task 4: Simulator — `vitals_sim.rs` + scenarios

**Files:**
- Create: `src/kernel/vitals_sim.rs`, `.agents/nexusai/medical/scenarios/{desaturation,hypotension,lead_off}.json`
- Modify: `src/kernel/mod.rs`, `tests/medical_gui_tests.rs`

**Interfaces:**
- Consumes: `Catalog`, `Bus` (Task 3), `json_lite`.
- Produces:
  ```rust
  pub struct Scenario { pub name: String, pub seed: u32,
      pub base: Vec<(String, Vec<i32>)>,          // ×10 fixed-point, group = several
      pub ramps: Vec<Ramp>, pub faults: Vec<Fault> }
  pub struct Ramp { pub id: String, pub to: Vec<i32>, pub start_s: u32, pub dur_s: u32 }
  pub struct Fault { pub id: String, pub quality: Quality, pub start_s: u32, pub dur_s: u32 }
  impl Scenario { pub fn parse(json: &[u8]) -> Result<Scenario, CatalogError>; }
  pub struct Sim { /* seed, start_ms, per-wave phase + last generated abs index */ }
  impl Sim { pub fn new(sc: Scenario, cat: &Catalog, start_ms: u32) -> Sim;
             pub fn advance(&mut self, bus: &mut Bus, cat: &Catalog, now_ms: u32); }
  ```
  Scenario JSON adds `"ramps":[{"id":"spo2","to":84,"start_s":20,"dur_s":40}]` and `"faults":[{"id":"ecg_ii","quality":"lead_off","start_s":15,"dur_s":10}]`.
  Waves are generated as integer samples scaled to the signal `range` → i16. ECG: one PQRST beat template per R-R interval set by the current `hr` value. Pleth and ABP: a pulse shape at the same R-R interval. CO₂ and resp: a square-ish / sine at `rr`. EEG/EMG: seeded xorshift noise, band-shaped. Numerics are published every 1000 ms with ±1 LSB seeded jitter. NIBP is published only every 300 s (the NIBP cycle), starting at t=0.
  Catch-up bound: `advance` never generates more than one ring capacity per wave. Skipped time moves the phase forward without producing samples.

- [ ] **Step 1: Write failing tests:**
  - `sim_is_deterministic`: two sims, same scenario/start, `advance` to t=5000 → identical `wave_read` of `ecg_ii` and identical `numeric(hr)`.
  - `ecg_r_peaks_match_hr`: normal (hr 72), advance 10 s; count local maxima above 70 % of range in `ecg_ii` → 11..=13.
  - `desaturation_ramp_crosses_limit`: desaturation scenario (spo2 98 → 84 from 20 s over 40 s); at t=70 s `numeric(spo2).value < 900`.
  - `lead_off_fault_window`: at t=20 s `wave_read(ecg_ii).quality == LeadOff`; at t=30 s → `Ok`.
  - `nibp_published_on_cycle_only`: at t=200 s `group(nibp).age_ms >= 200_000`.
  - `advance_after_long_gap_is_bounded`: advance to 1 s, then to 3_600_000 ms; `wave_head(ecg_ii)` grows by ≤ 2500 and the call does not allocate (assert ring `len()` unchanged).
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** `Scenario::parse` and `Sim`. Write the three scenario files with the values in the tests: desaturation as above; hypotension = `abp` [118,72,87] → [78,42,54] from 30 s over 60 s, plus the `nibp` ramp; lead_off = the fault above on `ecg_ii` and `ecg_v5`.
- [ ] **Step 4: Run** → PASS; `make lint-agentic` → exit 0.
- [ ] **Step 5: Commit** `feat(medical): deterministic vitals simulator + scenarios`.

### Task 5: NXUI widgets `wave`, `vital`, `vital_group`, `alarm_bar` (parser + layout + mirror)

**Files:**
- Modify: `src/kernel/ui_markup.rs` (`Kind`, `KIND_NAMES`, `schema`, `is_id_kind`), `src/kernel/ui_layout.rs` (intrinsic heights), `tools/nxui_check.py`, `docs/gui/nxui.md` (widgets table)
- Create: `tests/fixtures/nxui/valid/medical_wave.nxui`, `valid/medical_vitals.nxui`, `invalid/wave_bad_speed.nxui`, `invalid/vital_missing_src.nxui` (+ the expected-error companion files in the corpus's existing format)
- Test: `tests/nxui_tests.rs`

**Interfaces:**
- Produces new `Kind::{Wave, Vital, VitalGroup, AlarmBar}` with names `wave`, `vital`, `vital_group`, `alarm_bar`. Attributes:
  - `wave`: `src` (required, `Rule::Signal` = `([a-z][a-z0-9_]{0,23}\.)?[a-z][a-z0-9_]{0,23}`), `speed` Enum `50,25,12.5,6.25`, `scale` Enum `auto,5,10,20`, `color` Enum clinical tokens, `label` Text 16, `h` Int 32..600 (default 96).
  - `vital`: `src` (required), `lo` NUM, `hi` NUM, `digits` Int 0..2, `color`, `label` Text 16.
  - `vital_group`: `src` (required), `layout` Enum `bp,pair,triple`, `color`, `label`.
  - `alarm_bar`: no own attributes, no children.
  - `Wave`, `Vital`, `VitalGroup` are id kinds; the id slugs from `src` when no text and no `#id` are given (`src=ecg_ii` → `ecg_ii`; `bed2.hr` → `bed2_hr`).
  - `vital` with both `lo` and `hi` requires `lo < hi` → `bad-value`.
- Layout heights: `vital` 120 (`size=l` 180), `vital_group` 120, `alarm_bar` 40, `wave` = `h`.

- [ ] **Step 1: Write failing tests** in `tests/nxui_tests.rs`:
  - `medical_kinds_parse`: doc with `wave src=ecg_ii speed=25 color=ecg`, `vital src=spo2 lo=90`, `vital_group src=nibp layout=bp`, `alarm_bar` parses; ids `ecg_ii`, `spo2`, `nibp`.
  - `wave_requires_src` → `missing-attr`; `wave_bad_speed` (`speed=30`) → `bad-value`; `vital_lo_ge_hi` → `bad-value`; `signal_bad_token` (`src=ECG`) → `bad-value`.
  - `bed_prefixed_src_slugs_id` (`src=bed2.hr` → id `bed2_hr`).
  - `layout_wave_uses_h` (`h=150` → rect height 150).
  - The existing parity test runs over the new fixtures.
- [ ] **Step 2: Run** `cargo test --locked --target <host> --features host-unit-tests --test nxui_tests` and `python3 tools/nxui_check.py --corpus tests/fixtures/nxui` → both FAIL on the new cases.
- [ ] **Step 3: Implement** in `ui_markup.rs` and mirror rule for rule in `nxui_check.py`; add the heights in `ui_layout.rs`; add the four rows to the widgets table in `docs/gui/nxui.md`.
- [ ] **Step 4: Run** Step 2 → both PASS.
- [ ] **Step 5: Commit** `feat(nxui): wave, vital, vital_group, alarm_bar widgets`.

### Task 6: Medical policy check — `medical_policy.rs`

**Files:**
- Create: `src/kernel/medical_policy.rs`
- Modify: `src/kernel/mod.rs`, `tests/medical_gui_tests.rs` (also mount `ui_markup.rs`)

**Interfaces:**
- Consumes: `ui_markup::{parse, Doc, Kind}`, `medical_catalog::{Catalog, SignalKind}`.
- Produces:
  ```rust
  pub struct SignalRef<'a> { pub bed: Option<u8>, pub id: &'a str }
  pub fn parse_src(src: &str) -> Option<SignalRef<'_>>;      // "bed3.hr" → bed 3; beds 1..=8
  pub struct PolicyError { pub line: usize, pub code: &'static str, pub detail: String }
  pub fn check(doc: &Doc, cat: &Catalog, required: &[&str]) -> Result<(), PolicyError>;
  ```
  Rules, in document order (first error wins). Codes:
  - `unknown-signal`: `src` id not in the catalog.
  - `kind-mismatch`: `wave` needs `Wave`, `vital` needs `Numeric`, `vital_group` needs `Group`. Detail lists the allowed widgets for the signal's kind.
  - `limit-widened`: a document `lo` below the catalog's least-severe `lo`, or a document `hi` above the catalog's least-severe `hi` (compare ×10 values; the document writes display units, so the check multiplies by 10).
  - `alarm-bar-missing`: some `vital` has effective limits, but there is no `alarm_bar`.
  - `required-missing`: a `required` id is not bound by any widget.

- [ ] **Step 1: Write failing tests** (the catalog is the shipped `signals.json`):
  - `policy_accepts_minimal_monitor`: `wave src=ecg_ii`, `vital src=spo2`, `alarm_bar` → Ok.
  - `policy_unknown_signal` (`src=foo`) → `unknown-signal`.
  - `policy_kind_mismatch` (`wave src=spo2`) → `kind-mismatch`, detail contains `vital`.
  - `policy_limit_widened` (`vital src=spo2 lo=80`) → `limit-widened`; `vital src=spo2 lo=92` → Ok.
  - `policy_alarm_bar_required` (vital without bar) → `alarm-bar-missing`.
  - `policy_required_missing` (`required=["hr","spo2"]`, doc lacks hr) → `required-missing`, detail `hr`.
  - `bed_prefix_parses_and_other_bed_is_distinct`: `parse_src("bed2.hr") == Some(SignalRef{bed:Some(2),id:"hr"})`, `parse_src("bed9.hr") == None`, `parse_src("hr").bed == None`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Commit** `feat(medical): document policy check against the signal catalog`.

### Task 7: Kernel glue, native drawing, console verbs

**Files:**
- Create: `src/kernel/vitals.rs`
- Modify: `src/kernel/mod.rs`, `src/kernel/ui_runtime.rs` (`pub fn mark_dirty(&mut self, idx: usize)`), `src/kernel/ui_engine.rs` (per-widget bus binding, draw arms, footer), `src/kernel/cli.rs` (verbs + help + command-name tables at the `"barcode"` sites ~1706/2532/53871/55469), `micropython_port/ui.py` (fallback draw)

**Interfaces:**
- Consumes: Tasks 2–6.
- Produces (`vitals.rs`, all core-0, behind one `spin::Mutex`):
  ```rust
  pub fn ensure_loaded() -> Result<(), &'static str>;   // reads /etc/agentic/medical/signals.json once
  pub fn sim_start(scenario: &str) -> Result<(), &'static str>; // /etc/agentic/medical/scenarios/<name>.json
  pub fn sim_stop();
  pub fn advance(now_ms: u32);                           // no-op when no sim
  pub fn with_bus<R>(f: impl FnOnce(&Bus, &Catalog) -> R) -> Option<R>;
  pub fn status_lines(out: &mut alloc::vec::Vec<String>);
  ```
  Console verbs:
  - `vitals sim start <scenario>`: prints `vitals: sim <name> started`.
  - `vitals sim stop`.
  - `vitals status`: one line per bound numeric, `hr 72 bpm ok sim`.
  - `vitals show <id>`: `<id> <value|---> <unit> <quality>`.
  - `monitor <preset>`: runs `import ui\nui.load_file('/etc/agentic/medical/presets/<preset>.nxui').run()` through `kernel::python::execute_script`. Before running, it calls `medical_policy::check` with the manifest's `required` list. A failure prints `monitor: <code>: <detail>` and does not open the window. Lookup order: `/etc/agentic/medical/presets/<preset>.nxui`, then `/var/medical/presets/<preset>.nxui` (user presets, spec §6.7); each needs its `.json` manifest beside it. An unknown preset prints `monitor: no such preset <name>`.
- Engine:
  - On `load`, record `(idx, bus index, last seq, last wave abs index, sweep x)` for each medical widget.
  - Each `poll` calls `vitals::advance(now)` and marks dirty: a `vital`/`vital_group` when its displayed string changed, a `wave` when its head advanced.
  - The `wave` draw arm draws only the new columns: px per sample = `speed mm/s × px_per_mm ÷ rate_hz`, with `px_per_mm` = 4 (a theme metric). It clears a 12 px erase gap ahead of the cursor and wraps at the rect width.
  - The `vital` arm shows the label, the value printed with `digits`, the unit, and the limit text when out of range. On `Stale`/`Disconnected`/`LeadOff` it shows `---` plus the tag.
  - The `alarm_bar` arm lists out-of-range vitals sorted high > med > low, as text such as `SpO2 LOW 86 < 90`, coloured red/yellow/cyan.
  - The footer is drawn by the engine (not a node) on every full redraw and is reserved 28 px at the bottom of the layout.
  - `ui.get(id)` returns what is displayed (`---` included), so the QEMU test can read it.
- `ui.py` python renderer: new kinds draw their `ui_get` text in a box. Waves are not drawn in the python renderer (it shows `wave (native only)`).

- [ ] **Step 1: Write failing tests:**
  - `ui_runtime` host test in `tests/nxui_tests.rs`: `mark_dirty_queues_index` (`mark_dirty(3)`; `take_dirty() == [3]`).
  - Host test in `tests/medical_gui_tests.rs`: `wave_columns_for_speed` for a new pure helper `pub fn wave_px(samples: u64, rate_hz: u16, speed_x100: u16, px_per_mm: u16) -> u32` placed in `vitals_bus.rs`. At 25 mm/s, 250 Hz, 4 px/mm, 250 samples → 100 px.
- [ ] **Step 2: Run** both crates → FAIL.
- [ ] **Step 3: Implement** `mark_dirty`, `wave_px`, `vitals.rs`, the engine arms and footer, the CLI verbs (help line under a `vitals` / `monitor` family, mirroring `barcode`) and the `ui.py` fallback.
- [ ] **Step 4: Run** host crates → PASS; `cargo build --target aarch64-unknown-none` and `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness` → no errors.
- [ ] **Step 5: Commit** `feat(medical): vitals glue, native monitoring widgets, vitals/monitor verbs`.

### Task 8: Presets `anesthesia_or`, `pacu`, `physio_monitor`

**Files:**
- Create: `.agents/nexusai/medical/presets/{anesthesia_or,pacu,physio_monitor}.{nxui,json}`
- Modify: `tests/medical_gui_tests.rs`

**Interfaces:**
- Consumes: Task 5 widget set, Task 6 `check`.
- Manifests: `{"summary": ..., "keywords": [...], "family": "monitoring", "required": [...]}`. Required readings are the spec §8 placeholder drafts:
  - `anesthesia_or`: `hr`, `spo2`, `etco2`, `nibp`, `temp_core`
  - `pacu`: `hr`, `spo2`, `nibp`, `rr`
  - `physio_monitor`: `hr`, `spo2`, `rr`, `temp_core`
- Layouts (spec §5): `alarm_bar` on top; a `row` with waves on the left (≈ 2/3 width) and a `col` of vitals on the right.
  - `anesthesia_or`: waves `ecg_ii`, `ecg_v5`, `pleth`, `abp_wave`, `co2_wave`; vitals `hr`, `spo2`, `nibp`, `abp`, `etco2`, `mac`, `bis`, `tof_ratio`, `temp_core`.
  - `pacu`: waves `ecg_ii`, `pleth`, `resp_wave`; vitals `hr`, `spo2`, `nibp`, `rr`, `temp_core`.
  - `physio_monitor`: waves `ecg_ii`, `resp_wave`, `eeg_fp1`, `eeg_fp2`, `emg_wave`; vitals `hr`, `hrv_rmssd`, `rr`, `spo2`, `eda`, `temp_core`, `temp_skin`, `cgm`.

- [ ] **Step 1: Write failing test** `presets_parse_and_pass_policy`: for each of the three, `include_str!` the `.nxui` and `.json`; `ui_markup::parse` → Ok; `medical_policy::check(doc, cat, manifest.required)` → Ok; layout at 1280×720 → every widget rect within the window and above the 28 px footer band.
- [ ] **Step 2: Run** → FAIL (files missing).
- [ ] **Step 3: Write** the six files.
- [ ] **Step 4: Run** → PASS; `make lint-agentic` → exit 0; `python3 tools/nxui_check.py .agents/nexusai/medical/presets/*.nxui` → no errors.
- [ ] **Step 5: Commit** `feat(medical): anesthesia_or, pacu, physio_monitor presets` (message notes: rebake KV seed with `make gen-kv-seed-mac`).

### Task 9: QEMU end-to-end — `make test-medical-gui`

**Files:**
- Create: `tools/qemu_harness/scenarios/medical_monitor.py`
- Modify: `Makefile` (target `test-medical-gui`, same recipe shape as `test-nxui`, scenario `medical_monitor`, log `$(STATE_DIR)/medical-gui-serial.log`; add a `## …` help line)

**Interfaces:**
- Consumes: the Task 7 verbs, the Task 8 presets, `harness.QemuConsole`, `qmp.Qmp` (screendump as in `barcode.py`).

- [ ] **Step 1: Write the scenario:**
  1. `vitals sim start normal` → expect `vitals: sim normal started`.
  2. `vitals show hr` → matches `hr 7\d bpm ok`.
  3. `monitor anesthesia_or` opens. Take QMP screendumps at t and t+1 s and assert that the green-dominant pixel count in the left 2/3 changed (the sweep is moving) while the right 1/3 changed by < 5 % of its pixels (partial redraw, numerics stable).
  4. ESC (QMP key) → the prompt returns.
  5. `vitals sim start lead_off`; wait 16 s of sim time; `vitals show ecg_ii` → `ecg_ii --- mV lead_off`.
  6. `monitor nosuch` → `monitor: no such preset nosuch`.
  7. Using `python -c` (as `barcode.py`'s `_write_cmd` does), write `/var/medical/presets/bad.nxui` (`window` › `alarm_bar` + `vital src=spo2 lo=80`) and `/var/medical/presets/bad.json` (`required: []`); `monitor bad` → `monitor: limit-widened`.
- [ ] **Step 2: Run** `make test-medical-gui` → PASS expected, since Tasks 7–8 are done. Prove the test can fail by temporarily changing step 5's expected text to `ok`, watching it FAIL, and reverting.
- [ ] **Step 3: Fix** whatever fails.
- [ ] **Step 4: Run** `make test-medical-gui` → `PASS` summary line; then run the full host suite `cargo test --locked --target <host> --tests --features host-unit-tests` → all pass (the known pre-existing failures recorded in memory, if still present, are listed in the commit message, not fixed here).
- [ ] **Step 5: Commit** `test(medical): QEMU end-to-end monitor scenario`.

---

## Self-review notes

- Spec coverage, phase 1: catalog (T1–2), bus (T3), sim (T4), `wave`/`vital`/`vital_group`/`alarm_bar` (T5, T7), footer (T7), presets `anesthesia_or`/`pacu`/`physio_monitor` (T8). The policy check is pulled forward from phase 2 (T6), because `monitor` must refuse widened limits from day one. The AI customise/create path, `trend*`, `events`, timers and the remaining presets are phase 2+ by the spec and are not in this plan.
- The bed prefix only parses in phase 1, and multi-bed simulation is phase 2. Review Focus 4 pins the behaviour of a non-local bed.
