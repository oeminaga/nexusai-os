# Medical GUI Settings Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Per-device settings for the medical screens (units, display, simulator defaults, tighten-only alarm limits), configurable from the console (`medical config …`) and from a graphical settings window (`monitor settings`).

**Architecture:** units and the option list are data (`units.json`, `settings_schema.json`). Pure modules `medical_units.rs` and `medical_settings.rs` hold conversion, validation and parsing. A thin glue module `medical_config.rs` owns the global store, RBAC, persistence and audit. Each signal's unit is resolved once at bind time into a `UnitView` that the display formatters take, so a value and its unit label can never come from different units. The console verb and the NXUI `medconfig` handler call the same glue.

**Tech Stack:** Rust `no_std` + `alloc`, `json_lite`, host tests, Python packer + `nxui_check.py` mirror, QEMU harness.

**Spec:** `docs/superpowers/specs/2026-11-06-medical-settings-design.md` (including "Decisions from the builder check"). Builds on `main` at 3455458a (medical GUI phases 1–5).

## Global Constraints

- Everything in the medical GUI plans' Global Constraints still holds: data under `.agents/nexusai/` not Rust literals, real-module host tests (no replicas), commit only own hunks, never edit the shared checkout `/path/to/nexusai-os`, partial redraw, SP1 lock rules (never hold the vitals or settings lock across drawing or MicroPython), 24-char data names.
- Conversion is **display-only and integer-only**; the bus, simulator, catalog, trends, policy and documents' `lo`/`hi` stay in catalog units. No `to_canonical` function exists.
- Settings come only from the console verb and the settings window, both behind `ModifyConfig`; never from a document, a saved preset or the AI path.
- Settings are read once when a window loads; never re-read mid-window.
- `settings.conf` is bounded (8 KiB), written atomically (render only after validation), unknown/duplicate keys on load are ignored, and a hand-edited value that fails validation (including a widening limit) is ignored on load, not applied.
- Handbook budget: the compiled-in handbook is at 632/640 chunks. Put docs in `docs/medical-gui.md`; the on-device `medical.md` may grow at most ~0.5 KiB and must give back an equal amount.

## Review Focus

1. **Label/value mismatch in any unit** (screen, trend, alarm text, bed tile, `vitals show`, record export): for every shipped convertible signal and every alt unit, every formatter's output contains the alt label and never the base label. → Task 3 test `every_formatter_pairs_value_with_its_unit`.
2. **A unit switch changing an alarm decision:** the same stored value alarms identically under `mmhg` and `kpa`. → Task 3 test `violation_is_unit_independent`.
3. **A widening limit in a hand-edited `settings.conf`:** ignored on load. → Task 2 test `conf_with_widening_limit_ignored_on_load`.
4. **A rejected Save:** file unchanged, window stays open, error shown in `#status`, no `error` event. → Task 5 test `medconfig_reject_leaves_window_and_file` (pure part) + QEMU.
5. **Garbage/oversized/duplicate-key conf:** bounded, defaults for everything invalid. → Task 2 test `garbage_conf_is_bounded_and_defaults`.

---

## File Structure

| File | Responsibility |
|---|---|
| `.agents/nexusai/medical/units.json` | quantities, base units, alt units (integer num/den/add_x10, digits) |
| `.agents/nexusai/medical/settings_schema.json` | option keys, kinds, allowed values, defaults |
| `.agents/nexusai/medical/signals.json` | + `quantity` per convertible signal |
| `.agents/nexusai/medical/presets/medical_settings.{nxui,json}` | the settings window (family `settings`) |
| `src/kernel/medical_units.rs` | pure: parse `units.json`, `UnitView`, conversion |
| `src/kernel/medical_settings.rs` | pure: schema, `Settings`, validate/set/reset, conf parse/render, limit override lookup |
| `src/kernel/medical_config.rs` | glue: global store, RBAC, persist, audit |
| `src/kernel/medical_catalog.rs` | + `quantity: Option<String>` |
| `src/kernel/vitals_bus.rs`, `vitals_trend.rs`, `vitals.rs`, `ui_engine.rs` | formatters take `&UnitView`; bind-time resolution; effective limits; display options |
| `src/kernel/ui_markup.rs`, `tools/nxui_check.py`, `tests/fixtures/nxui/` | `medconfig` builtin handler |
| `src/kernel/cli.rs` | `medical config show|set|reset`, `monitor settings` |
| `tools/build_agentic_bundle.py`, `tools/agentic_schema.json` | validate the new data |
| `tests/medical_gui_tests.rs`, `tests/nxui_tests.rs`, `tests/python/test_build_agentic_bundle.py` | tests |
| `tools/qemu_harness/scenarios/medical_monitor.py` | QEMU steps |
| `docs/medical-gui.md`, `docs/ondevice_handbook/medical.md` | docs |

---

### Task 1: Units data, catalog `quantity`, `medical_units.rs`

**Files:** create `.agents/nexusai/medical/units.json`, `src/kernel/medical_units.rs`; modify `signals.json`, `src/kernel/medical_catalog.rs`, `src/kernel/mod.rs`, `tools/build_agentic_bundle.py`, `tools/agentic_schema.json`, `tests/medical_gui_tests.rs`, `tests/python/test_build_agentic_bundle.py`.

**Interfaces:**
- Produces:
  ```rust
  pub struct Alt { pub label: String, pub num: i64, pub den: i64, pub add_x10: i32, pub digits: u8 }
  pub struct Quantity { pub name: String, pub base: String, pub alts: Vec<(String, Alt)> } // alt key e.g. "kpa"
  pub struct Units { pub quantities: Vec<Quantity> }
  impl Units { pub fn parse(json: &[u8], cat: &Catalog) -> Result<Units, CatalogError>; pub fn quantity(&self, n: &str) -> Option<&Quantity>; }
  pub struct UnitChoice { /* per quantity: Option<String> alt key; default = base */ }
  impl UnitChoice { pub fn base() -> UnitChoice; pub fn with(self, quantity: &str, alt: &str) -> UnitChoice; }
  pub struct UnitView { /* label, digits, Option<Alt> */ }
  impl UnitView { pub fn identity(unit: &str, digits: u8) -> UnitView; pub fn convert(&self, v_x10: i32) -> i32; pub fn label(&self) -> &str; pub fn digits(&self) -> u8; }
  pub fn view_for(sig: &Signal, units: &Units, choice: &UnitChoice) -> UnitView;
  ```
  `Signal.quantity: Option<String>` in `medical_catalog.rs`. Rounding: `(in * num + sign*den/2) / den + add_x10` (half away from zero), in `i64`.
- `units.json` shape as in the spec (quantities `pressure`, `co2`, `temperature`, `glucose`). `signals.json`: tag the 16 mmHg signals (`etco2`, `fico2` if present, `co2_wave` as `co2`; the rest `pressure`), the 3 `°C` signals `temperature`, `cgm` `glucose`. Parse error codes: `bad-quantity` (unknown quantity), `unit-mismatch` (signal unit ≠ quantity base).

- [ ] **Step 1: Failing tests** (`tests/medical_gui_tests.rs`, mount `medical_units.rs`):
  - `units_parse_shipped_file` (4 quantities, `view_for(abp, kpa)` label `kPa`).
  - `convert_known_values`: 1200→160 (120 mmHg = 16.0 kPa); 368→982 (36.8 °C = 98.2 °F); 1100→61 (110 mg/dL = 6.1 mmol/L); −5.0 °C (−50)→232 (23.2 °F); identity view returns input unchanged.
  - `catalog_rejects_quantity_unit_mismatch` (`unit-mismatch`), `…unknown_quantity` (`bad-quantity`).
  - Packer: `test_medical_units_validated` (bad `den` 0, missing base, unknown alt field, signal quantity not in units.json).
- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test medical_gui_tests` → FAIL. **Step 3: Implement** (+ packer checks mirroring the Rust). **Step 4: Run** → PASS; `make lint-agentic`; aarch64 build.
- [ ] **Step 5: Commit** `feat(medical): units table, signal quantities, pure unit conversion`.

### Task 2: Settings module, persistence, RBAC, audit

**Files:** create `.agents/nexusai/medical/settings_schema.json`, `src/kernel/medical_settings.rs`, `src/kernel/medical_config.rs`; modify `src/kernel/mod.rs`, packer + schema, tests.

**Interfaces:**
- `settings_schema.json`: `{"version":1,"keys":[{"key":"units.pressure","kind":"enum","values":["mmhg","kpa"],"default":"mmhg"}, … ,{"key":"sim.scenario","kind":"scenario","default":"normal"},{"key":"demo.scenario","kind":"scenario_or_empty","default":""},{"pattern":"limit.<signal>[.<part>].<lo|hi>","kind":"limit"}]}` covering every key in the spec's table.
- Pure:
  ```rust
  pub struct Schema { … }  impl Schema { pub fn parse(json: &[u8]) -> Result<Schema, CatalogError>; }
  pub struct Settings { /* only non-default values */ }
  pub enum SetError { UnknownKey, BadValue, WouldWiden, UnknownSignal, NoLimit }   // .code(): "unknown-key","bad-value","would-widen","unknown-signal","no-limit"
  impl Settings {
      pub fn new() -> Settings;
      pub fn parse_conf(text: &str, schema: &Schema, cat: &Catalog, scenarios: &[&str]) -> Settings;  // invalid/duplicate/unknown/oversized → ignored
      pub fn render_conf(&self) -> String;
      pub fn get(&self, key: &str, schema: &Schema) -> String;           // value or default
      pub fn is_default(&self, key: &str) -> bool;
      pub fn set(&mut self, key: &str, value: &str, schema: &Schema, cat: &Catalog, scenarios: &[&str]) -> Result<(), SetError>;
      pub fn reset(&mut self, key: Option<&str>);
      pub fn unit_choice(&self) -> UnitChoice;
      pub fn limit_override(&self, signal: &str, part: Option<&str>) -> (Option<i32>, Option<i32>);   // catalog units ×10
  }
  ```
  Limit validation uses the same least-severe rule as `medical_policy::least_severe_part`: `lo` must be ≥ the catalog's least-severe `lo` and `< hi`; `hi` ≤ least-severe `hi`; a signal/part with no catalog limit on that side → `no-limit`. Values accept one decimal.
- Glue (`medical_config.rs`, not pure): `pub fn load()`, `pub fn snapshot() -> Settings`, `pub fn apply_set(key, value, origin) -> Result<(), &'static str>`, `pub fn apply_reset(key: Option<&str>, origin) -> Result<(), &'static str>`, `pub fn show_lines(out: &mut Vec<String>)`. File `/etc/agentic/medical/settings.conf` (mkdir on demand, atomic replace, 8 KiB cap). `ModifyConfig` check via the hw-bus `Origin` pattern (`handle_bus_command`); `denied` otherwise. On success: `audit_log(0, AuditAction::ConfigChange, "medical/settings", Success, sha-prefix)` + `log_event` with `key old→new`; on any refusal a `Failure` row.

- [ ] **Step 1: Failing tests:**
  - `schema_parses_shipped_file`; `settings_default_values`.
  - `limit_tighten_ok_widen_rejected`: `limit.spo2.lo` 92 ok; 80 → `would-widen`; `limit.spo2.lo=92` leaves the high tier (85) alone via `limit_override`; `lo>=hi` → `bad-value`.
  - `limit_group_part`: `limit.nibp.map.lo` 70 ok, 60 rejected; `limit.nibp.lo` → `no-limit`.
  - `unknown_key_and_signal`; `enum_rejects_unlisted_value`.
  - `conf_roundtrip_is_stable` (render→parse→render identical).
  - `conf_with_widening_limit_ignored_on_load`; `garbage_conf_is_bounded_and_defaults` (100 KiB, NULs, duplicate keys, no `=`).
  - `reset_one_and_all`.
- [ ] **Steps 2–4** as before (+ packer test for the schema). **Step 5: Commit** `feat(medical): validated settings store with tighten-only limits, audited`.

### Task 3: Display layer — `UnitView` threading, display options, effective limits, record units

**Files:** `src/kernel/vitals_bus.rs`, `vitals_trend.rs`, `vitals.rs`, `ui_engine.rs`, tests.

**Interfaces / behaviour:**
- Formatters take `&UnitView` in place of `label`/`digits`: `fmt_x10`, `limit_note`, `alarm_text`, `group_text`, `trend_row_text` (a slice of views), `bed_tile_lines`, `record_text`, `show_line`. Conversion is applied to the value **and** to a limit's displayed number; comparisons use canonical values only.
- `Medical::bind` snapshots `medical_config::snapshot()` once and resolves a `UnitView` per bound signal; it computes the effective limits (merge rule in the spec) and passes the override as one more document-style bound into `vitals_bus::violation`.
- Display options: `display.ecg_speed` replaces `speed` for waves whose catalog colour is `ecg`; `display.trend_window` for `trend` widgets without `window=`; `display.text=large` uses the `size=l` scale list for every vital; `display.contrast=high` maps medical colour tokens to a full-brightness set on black (colour mapping only, in one pure function `med_color(token, high: bool)`).
- Wave header range text and trend axis labels are converted; sample math is not.
- `record_text` prints `units,pressure=<u>,co2=<u>,temperature=<u>,glucose=<u>` right after the banner line.
- `vitals sim start` with no scenario argument uses `sim.scenario`; `monitor … demo` uses `demo.scenario` when non-empty else the manifest's.

- [ ] **Step 1: Failing tests (host):**
  - `every_formatter_pairs_value_with_its_unit` (all convertible shipped signals × all alts × every formatter above: output has the alt label, never the base label).
  - `violation_is_unit_independent` (same stored value alarms identically for `mmhg` and `kpa`).
  - `effective_limit_merge` (catalog 90, doc 91, override 92 → 92; override only → used; none → catalog).
  - `ecg_speed_applies_only_to_ecg_waves`, `trend_window_default_only_without_attr`, `med_color_high_contrast_distinct` (every token distinct, brightness ≥ threshold).
  - `record_text_has_units_line`.
- [ ] **Steps 2–4**: also `make test-nxui`, `make test-medical-gui` must still pass. **Step 5: Commit** `feat(medical): unit-aware display, display options, effective limits, record units`.

### Task 4: Console `medical config`

**Files:** `src/kernel/cli.rs` (`handle_medical_command` + help + command-name tables + CLI-history rule), tests.

**Behaviour:** `medical config show` prints every key, its value, `(default)` marker, and the effective limit overrides with units; `set <key> <value>`; `reset [<key>]`. Errors print `medical config: <code>: <detail>` (`unknown-key`, `bad-value`, `would-widen`, `unknown-signal`, `no-limit`, `denied`). Success prints `medical config: <key> = <value>` and, for units/display keys, `applies the next time a screen is opened`. A pure helper `config_command(args) -> ConfigCmd` is host-tested for parsing.

- [ ] **Step 1: Failing tests:** `config_command_parses` (show; set a b; set with spaces rejected; reset; reset key; junk → usage).
- [ ] **Steps 2–4.** **Step 5: Commit** `feat(medical): medical config console verb`.

### Task 5: Settings window

**Files:** `.agents/nexusai/medical/presets/medical_settings.{nxui,json}`, `src/kernel/ui_markup.rs` (`Handler::MedConfig`, parse `on=medconfig`), `tools/nxui_check.py`, `tests/fixtures/nxui/{valid,invalid}/`, `src/kernel/ui_engine.rs` (action + status reporting), `src/kernel/cli.rs` (`monitor settings`), `docs/gui/nxui.md` (handlers table), tests.

**Behaviour:** the preset has `select` widgets for every enum key (ids = key with `.`→`_`), a signal `select`, a bound `select` (`lo|hi`), a limit `input kind=number`, `label #status`, buttons Save / Reset / Quit, and a fixed note "changes apply the next time a screen is opened". `on=medconfig` on Save/Reset collects values via `record_json`, calls the validator + `medical_config` writer, writes the outcome into `#status` (`saved`, or the error code + reason); a rejection never raises an `error` event and never closes the window. `monitor settings` opens it (family `settings`: not in the routing pool, not in the `monitor <words>` pool). `ModifyConfig` is checked at open and at Save; without it Save writes `denied` to `#status`.

- [ ] **Step 1: Failing tests:** `medconfig_handler_parses` + `medconfig_bad_forms_rejected` (`on=medconfig:x`), fixtures + mirror parity, `medconfig_reject_leaves_window_and_file` (pure decision fn: invalid map → `Err`, file text unchanged), preset parses and fits (`check_presets` helper), `settings_family_excluded_from_routing`.
- [ ] **Steps 2–4**; `make test-nxui`. **Step 5: Commit** `feat(medical): settings window and medconfig handler`.

### Task 6: QEMU, docs, final checks

**Files:** `tools/qemu_harness/scenarios/medical_monitor.py`, `docs/medical-gui.md`, `docs/ondevice_handbook/medical.md`, `HANDBOOK.md` (one line only if budget allows).

- [ ] **Step 1: QEMU steps:** (a) `medical config show` lists defaults; `medical config set units.pressure kpa` → `monitor anesthesia_or demo` → `vitals show abp` prints `kPa`; the window screendump still shows MAP; `medical config reset`. (b) `medical config set limit.spo2.lo 80` → `would-widen`; `limit.spo2.lo 92` ok, `desaturation` alarm text uses 92. (c) `monitor settings`: change a select via keys, Save → `#status` shows `saved` (read back with `medical config show`); an invalid limit → status shows the error, window still open (screendump), then ESC. (d) export after `units.temperature f` contains the `units,` line with `temperature=f`.
- [ ] **Step 2:** `docs/medical-gui.md` new "Settings" section (keys table, tighten-only rule, applies-on-open, persistence note, kPa rounding note); `medical.md` +≤0.5 KiB (trim an equal amount); run `python3 tools/docs/doc_truth.py --check` (the 4 known pre-existing errors only), the handbook tests (`cargo test … --test kernel_unit_tests handbook`), the chunk budget stays ≤ 640.
- [ ] **Step 3:** full verification: host crates + full suite, `make lint-agentic`, aarch64 build, clippy correctness, fmt, `make test-nxui`, `make test-medical-gui`, `make test-gui-chat-badge`, `make test-barcode`.
- [ ] **Step 4: Commit** `test(medical): settings QEMU steps; docs`. Note the KV seed rebake (`make gen-kv-seed-mac`) is owed.

---

## Self-review notes

- Spec coverage: option table ✓ T1–T3; narrow-only limits ✓ T2/T3; console ✓ T4; graphics ✓ T5; audit/RBAC ✓ T2; record units ✓ T3; docs/QEMU ✓ T6; builder-check decisions 1–8 ✓ (1 and 2 in T5, 3 in T2/T5, 5 via existing least-severe-part path in T3, 6 in T1 `digits`, 7 in T3, 8 in T3).
- The seed rebake and the push are the controller's, after Task 6, and need the operator's OK.
