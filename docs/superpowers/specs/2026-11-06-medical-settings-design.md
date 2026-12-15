# Medical GUI settings — design

Date: 2026-11-06. Status: approved by operator 2026-11-06 ("good", on the
option set below); items marked **my call** were decided by the author.

## Intent

The medical screens (monitoring, ultrasound, forms; see
`2026-11-04-medical-gui-templates-design.md` and `docs/medical-gui.md`) have no
per-device options. The design spec already says unit choices are
**per-device, not per-document**, so an AI edit or a template can never
silently change what a number means. This adds the per-device settings layer,
reachable from both the console and a graphical settings window.

## Option set (operator-approved)

| Key | Values | Meaning |
|---|---|---|
| `units.pressure` | `mmhg` (default), `kpa` | invasive/non-invasive pressures (catalog quantity `pressure`) |
| `units.co2` | `mmhg` (default), `kpa` | EtCO₂, FiCO₂, capnogram (quantity `co2`) |
| `units.temperature` | `c` (default), `f` | quantity `temperature` |
| `units.glucose` | `mgdl` (default), `mmol` | quantity `glucose` |
| `display.ecg_speed` | `25` (default), `50` | sweep speed in mm/s for every wave bound to an ECG lead (**my call**: presets set speeds explicitly, so a generic "default speed" would change nothing) |
| `display.trend_window` | `15m` `1h` (default) `4h` `8h` `24h` | window of `trend` widgets whose document has no `window=` |
| `display.text` | `normal` (default), `large` | `large` makes every vital use the large-value scale list (as `size=l`) |
| `display.contrast` | `normal` (default), `high` | `high` draws the medical colour tokens at full brightness on black (colour mapping only) |
| `sim.scenario` | scenario name, default `normal` | scenario used by `vitals sim start` with no argument |
| `demo.scenario` | scenario name or empty (default) | replaces the preset's `demo_scenario` when `monitor … demo` runs; empty = use the manifest's |
| `limit.<signal>[.<part>].lo` / `.hi` | number in **catalog units** | tighten an alarm limit; never widen |

**My calls (trimmed from the proposal):** no "number of beds" option (the
document's `beds=` attribute defines the layout, and layout stays in
documents); no Settings button on the 24 built-in presets (it would edit 24
data files; settings open with `monitor settings` and the console verb);
no autostart-on-open.

## Goals

1. One validated, persisted settings store; console and graphical window both
   write it through the same pure validator, so they cannot disagree.
2. Units are converted **only at the display boundary**. Everything inside
   (bus, simulator, catalog, trends, policy, documents' `lo`/`hi`) stays in
   catalog units, so a settings change can never alter a limit's meaning.
3. Limit overrides are narrow-only against the catalog, with the same
   "least-severe tier" semantics the policy already uses.
4. Every change is RBAC-gated, audited and visible (`medical config show`).
5. Exported records are self-describing about units.

## Non-goals

Widening a limit; per-user profiles; changing a setting while a window is
open; network sync; alarm audio/latching; editing templates; unit choices for
quantities other than the four above (cmH₂O, mL, bpm … are never converted).

## Anti-goals (failure even if it "works")

- A unit switch that changes a stored limit or a comparison (only text moves).
- A value shown in one unit with the other unit's label, anywhere: screen,
  trend axis, alarm text, `vitals show`, bed tiles, record export.
- A setting (including `limit.*`) accepted from a document, the AI path or a
  saved preset; settings come only from the console verb and the settings
  window, both behind `ModifyConfig`.
- A rejected value leaving a half-applied file, or closing the window with a
  traceback.
- Conversion constants or option names as Rust literals (data rule).

## Design

### Data: units and quantities

`.agents/nexusai/medical/units.json` (new, validated by the packer):

```json
{"version":1,"quantities":{
  "pressure":   {"base":"mmHg","alts":{"kpa":{"label":"kPa","num":133322,"den":1000000,"add_x10":0,"digits":1}}},
  "co2":        {"base":"mmHg","alts":{"kpa":{"label":"kPa","num":133322,"den":1000000,"add_x10":0,"digits":1}}},
  "temperature":{"base":"°C","alts":{"f":{"label":"°F","num":9,"den":5,"add_x10":320,"digits":1}}},
  "glucose":    {"base":"mg/dL","alts":{"mmol":{"label":"mmol/L","num":555,"den":10000,"add_x10":0,"digits":1}}}}}
```

Integer-only: `out_x10 = (in_x10 * num + den/2) / den + add_x10` (round half away
from zero; the builder picks the exact rounding fn and pins it with tests).
`signals.json` gains an optional `"quantity"` per signal (`pressure`, `co2`,
`temperature`, `glucose`); the packer and the Rust catalog parser check that
the quantity exists and the signal's `unit` equals the quantity's `base`.
Pressure signals are tagged `pressure` except `etco2`, `fico2`, `co2_wave`
(`co2`). Waves convert their displayed range label only; sample math stays
canonical.

### Pure modules

- `src/kernel/medical_units.rs` (pure): parse `units.json`;
  `display_value(sig, v_x10, &Units) -> (v_x10, label, digits)`;
  `to_canonical` is **not** provided (nothing accepts display-unit input).
- `src/kernel/medical_settings.rs` (pure): key table (data-driven from the
  option list above), `parse_conf`, `render_conf`, `validate(key, value, &Catalog)` (key table loaded from `.agents/nexusai/medical/settings_schema.json`),
  `Settings` struct with defaults, `set`/`reset`, `limit_override(signal, part)`.

### Limit overrides (narrow-only)

`limit.spo2.lo=92` raises the **least-severe** `lo` tier of that signal (the
highest part-less `lo`, exactly `medical_policy::least_severe`'s rule); more
severe tiers are untouched. `hi` mirrors with the lowest `hi`. Group signals use
the part: `limit.nibp.map.lo`. Rejected: a value that would widen (`lo` below
the catalog's, `hi` above), `lo >= hi`, an unknown signal, a signal/part with
no catalog limit on that side, a non-number. Limits are entered and shown in
**catalog units** with the unit printed next to the value (**my call**: no
display-unit input).

Overrides live in `Settings`, not in the catalog. `medical_policy::check` is
unchanged (documents are checked against the catalog baseline). At bind time the
engine merges: effective `lo` = the highest of {catalog least-severe `lo`,
document `lo` if any, override `lo` if any}; effective `hi` = the lowest of the
corresponding values. The existing `vitals_bus::violation` evaluation receives
the override as one more document-style bound, so alarm text, the alarm bar and
bed tiles all use the same effective limit.

### Storage, access, audit

- File: `/etc/agentic/medical/settings.conf`, `key=value` lines, written by the
  kernel (ACL bypass, like `fs_acl.conf`), atomic replace, size-capped, unknown
  keys ignored on load (kept off the in-memory table, warned once).
- Every `set`/`reset` needs RBAC `ModifyConfig` (same gate as `bus enable`), writes
  a chained `ConfigChange` audit row (resource `medical/settings`) and a
  `log_event` carrying `key old→new` (limit changes included; no PHI).
- With the default per-boot random FS key the file does not survive a reboot, like
  every runtime config; with `provisioned-hmac` it does. Documented, not changed.

### Console

```
medical config show                 # every key, value, default marker, and effective limits
medical config set <key> <value>
medical config reset [<key>]        # one key, or all
```

Errors name the key and the reason (`bad-value`, `would-widen`, `unknown-key`,
`unknown-signal`, `denied`). `medical` is an existing verb family; the builder
adds the `config` sub-verb beside `status`.

### Graphics

A built-in preset `medical_settings` (family `settings`, not in the routing pool,
opened only by `monitor settings`). NXUI `select` widgets for the enumerated
keys, `input kind=number` for a limit being edited plus `select` for the
signal, a `label #status`, and buttons Save / Reset / Quit. A new NXUI builtin
handler `medconfig` collects the widget values (ids are the keys with `.` → `_`),
runs the same validator and writer, and reports the result in `#status`; a
rejected value never raises `error` and never closes the window. The window shows
"changes apply the next time a screen is opened".

### Where settings are applied

Read once when a monitoring window loads (`Medical::bind`) and by the console
verbs; never re-read mid-window. Conversion happens in one place — a
`DisplayCtx { units, text, contrast, ecg_speed, trend_window }` passed to the
existing pure formatters (`fmt_x10`, `limit_note`, `alarm_text`, `group_text`,
`trend_row_text`, `bed_tile_lines`, `record_text`, `show_line`) — not at 34
call sites independently (**builder's design**, but no site may format a
catalog-unit value with a display-unit label).

### Record export

`record_text` prints, after the banner line, a `units,pressure=<u>,co2=<u>,temperature=<u>,glucose=<u>`
line, and every converted value is in those units.

## Decisions from the builder check (author's calls)

1. **`medconfig` is a new NXUI builtin handler.** It extends `Handler`
   (`ui_markup.rs`), the parse rules, `tools/nxui_check.py` and the fixture
   corpus. The settings window is a **plain NXUI app** (no `wave`/`vital`
   widget, so no footer, no `Medical::bind`, no vitals lock).
2. **Collecting widget values:** reuse `App::record_json()` (the same
   collector the `append:` builtin uses); if `select` values are missing from it,
   add the accessor. Limit editing is **one signal `select` + one `input` per
   Save** (one limit per Save), with `Reset` clearing the chosen key.
3. **Writer and identity:** kernel-internal writer in a new
   `src/kernel/medical_config.rs` (global `Settings` behind its own
   `spin::Mutex`; creates `/etc/agentic/medical/` on demand; `settings.conf` is
   not in the seed, so the seed overlay and `.seed-shas` never touch it). Audit
   is `AuditAction::ConfigChange`, resource `medical/settings`. The window
   inherits the **origin of the console session that opened it** (the hw-bus
   `Origin` pattern); `ModifyConfig` is checked at open and again at Save. Without
   it the window still opens read-only and Save reports `denied` in `#status`.
4. **Seed rebake:** accepted, once, after the last task (`units.json`,
   `settings_schema.json`, the preset and the `quantity` tags all change the
   digest; the digest check is strict by design).
5. **Group trend bands** follow `limit.<signal>.<part>.*` exactly as they follow the
   catalog (the existing `least_severe_part` path).
6. **Rounding:** converted values show the quantity's `digits` (1 for kPa, °F,
   mmol/L). Only text is rounded; every comparison runs on canonical values, so a
   displayed limit may differ from the real one in the last digit (CVP 5 mmHg
   shows 0.7 kPa). Accepted, and `docs/medical-gui.md` says so. **Operator may
   override** to 2 digits for kPa.
7. **Formatter shape (corrects the first draft):** each signal's unit is resolved
   once at bind time into a `UnitView { label, digits, conversion }`; the pure
   formatters take a `&UnitView` in place of today's `label`/`digits`
   parameters, and every caller passes the resolved view. There is no global
   `DisplayCtx` that formatters read; that would hide the label/value pairing.
8. **`display.ecg_speed` applies to waves whose signal has catalog colour `ecg`**
   (data), overriding the document's `speed=`; all other waves keep the document's
   speed. `display.trend_window` applies only where the document has no `window=`.

## Constraints

- `no_std`; new logic is pure and host-tested through the real modules.
- Data (units table, option list defaults, preset) under `.agents/nexusai/medical/`;
  KV-seed rebake after, per AGENTS.md.
- No allocation on the per-frame draw path beyond what the widgets already do.
- The 8-chunk handbook budget: docs go in `docs/medical-gui.md`; the on-device
  `medical.md` gains at most ~0.5 KiB (trim an existing line to compensate).
- Commit only own hunks; never edit in the shared checkout.

## Tasks (for the plan)

1. `units.json` + catalog `quantity` + `medical_units.rs`.
2. `medical_settings.rs` (parse/validate/render/limit overrides) + persistence + audit + RBAC glue.
3. `DisplayCtx` threaded through the formatters + engine (units, text, contrast, ecg_speed, trend_window) + record export line.
4. Console `medical config …`.
5. `medical_settings` preset + `medconfig` handler + `monitor settings`.
6. QEMU scenario, docs (`docs/medical-gui.md` §, on-device topic), final review.

## Left to the builder

Rounding function details; internal struct layout; exact widget geometry of the
settings window; the high-contrast palette values (any full-brightness set
that stays distinguishable per token).
