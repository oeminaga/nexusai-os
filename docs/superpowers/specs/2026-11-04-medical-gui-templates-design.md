# Medical GUI templates — design

Date: 2026-11-04. Status: approved by operator 2026-11-04.

## Intent

NexusAI OS targets clinical-adjacent edge devices. Today the GUI template
registry (`src/kernel/gui_templates.rs`, 17 generic skeletons) has nothing a
clinician would recognise. The operator wants a library of medical GUI
templates — patient/physiological monitoring (ECG, SpO₂, anesthesia, case
monitoring), portable ultrasound, and clinical forms — that the on-device AI
can **customise from existing components** ("anesthesia view, add CVP, drop
BIS, ECG lead V5").

**Templates come first.** Real data sources (USB ultrasound probe, HDMI
capture of an ultrasound machine, physical medical devices and sensors) come
afterwards. Until then every template runs on a deterministic simulator, and
the source layer is shaped so those inputs slot in later without touching a
template.

## Decisions (operator)

- Simulator first; real sources later (USB probe, HDMI/UVC capture, physical
  devices/sensors — all three are wanted eventually).
- Posture: **secondary, non-alarming display — "not for primary
  monitoring"**. No claim of IEC 60601-1-8 alarm conformance.
- Scope includes anesthesia, PACU, case overview, anesthesia record,
  **physiological monitoring**, **portable ultrasound**, and the Tier A
  clinical forms.
- The AI customises layouts from a fixed set of components.

## Goals

1. New NXUI monitoring components, rendered natively, fast enough for a
   25 mm/s ECG sweep on the RK3588 and in QEMU.
2. A signal catalog (data) naming every metric a component may bind to.
3. A signal bus in the kernel with a simulator source; future sources publish
   to the same names.
4. A preset library (NXUI documents, data under `.agents/nexusai/`) for the
   three families below.
5. AI customisation and creation: the gate picks a preset (or `new`), the
   model edits it or composes a new GUI from the same components, the device
   validator plus a medical policy check accept or reject the result.
6. Every layout change audited.

## Non-goals (this project)

- USB probe driver, beamforming/scan conversion, sensor-chip drivers,
  11073/HL7 → bus adapters. (Follow-on projects; the bus interface is
  defined here so they have a target.)
- Real alarm system (latching, escalation, audio, distributed alarms).
- Diagnostic algorithms: arrhythmia detection, ST analysis, early-warning
  scores, dose calculation, triage scoring. Values are displayed, not
  interpreted.

## Anti-goals (failure even if it "works")

- The AI can silently change alarm limits, hide the "not for primary
  monitoring" marking, or remove a parameter's limit display.
- A missing or stale signal shows its last value instead of `---`.
- Colour is the only cue for an out-of-range value.
- A preset or component is a Rust literal (violates the data-not-code rule,
  AGENTS.md "Prompts, tools, skills and knowledge are data").
- Waveforms drawn from Python per sample, or full-screen redraws per sweep
  step (the GUI-lag lessons: partial redraw only).

## Architecture

```
 sources ──► signal bus (kernel, ring buffers per signal) ──► NXUI widgets (src=)
 sim now      vitals_bus.rs (pure)                            wave/vital/trend/...
 11073/HL7/   numerics: latest value + timestamp + quality    ui_engine.rs native draw
 sensors/     waves: fixed-rate sample ring                    partial redraw
 probe later  frames: latest image (ultrasound)
```

### 1. Signal catalog (data)

`.agents/nexusai/medical/signals.json` — one entry per signal:

```json
{"id": "ecg_ii", "kind": "wave", "rate_hz": 250, "unit": "mV",
 "range": [-2.5, 2.5], "color": "ecg", "label": "II"}
{"id": "spo2", "kind": "numeric", "unit": "%", "digits": 0,
 "default_limits": [90, 100], "color": "spo2", "label": "SpO2"}
```

Kinds (one per data modality, see §4): `numeric`, `group` (e.g. `nibp` =
sys/dia/map), `wave` (single channel), `waveset` (multi-channel montage, e.g.
EEG 10-20, 12-lead), `spectrum` (time × frequency: EEG DSA, spectral Doppler,
spectrogram), `loop` (x/y pairs: P-V and F-V ventilator loops, vector loops),
`frame` (still image: ultrasound, DICOM), `video` (live stream: HDMI/UVC,
endoscope), `series` (image stack / cine), `state` (categorical: rhythm,
lead status, device connected, vent mode), `text` (notes, reports, HL7
segments), `table` (records with reference ranges: labs, MAR), `event`
(timestamped markers, alarm log), `position` (body-map location / site).
Families:

- Cardiac: `ecg_i..ecg_v6`, `hr`, `pvc`, `st_<lead>`, `rhythm` (text, sim only)
- Oxygenation: `spo2`, `pr`, `pi`, `pleth`
- Pressures: `nibp`, `abp` + `abp_wave`, `cvp` + wave, `pap` + wave, `ppv`, `svv`
- Respiratory/gas: `etco2`, `fico2`, `co2_wave`, `rr`, `fio2`, `eto2`,
  `agent_et`, `agent_fi`, `mac`, `n2o`, `resp_wave`
- Ventilator: `pip`, `pplat`, `peep`, `vte`, `mv`, `cdyn`, `ie`
- Depth/neuro: `bis`, `sqi`, `emg`, `sr`, `sef`, `tof_count`, `tof_ratio`
- Physiological monitoring: `eeg_<ch>` (wave), `emg_wave`, `eog_wave`,
  `resp_effort_chest`/`_abd` (wave), `eda` (skin conductance), `hrv_rmssd`,
  `hrv_sdnn`, `cgm` (glucose), `icp` + wave, `co` (cardiac output), `ci`,
  `temp_core`, `temp_skin`, `steps`/`activity`, `posture`
- Fluids/drugs: `uo` (urine output), `ebl`, `infusion_<n>` (group: drug/rate/unit/total)
- Ultrasound: `us_frame` (frame), `us_depth_cm`, `us_gain_db`, `us_preset`

The kernel parses and validates the catalog at boot like the other agentic
data (same audited write path, same `.seed-shas` bake). Unknown `src=` is a
validation error.

### 2. Signal bus — `src/kernel/vitals_bus.rs` (pure leaf + thin glue)

- Numeric: latest value, timestamp (monotonic ms), quality
  (`ok|stale|noisy|disconnected`). Stale = no update within
  `3 × expected period` (catalog field, default 3 s).
- Wave: fixed-capacity ring per signal (≥ 10 s at `rate_hz`), read by
  absolute sample index so the sweep renderer draws only new samples.
- Frame: latest image + sequence number; cine ring of N frames (memory-bound,
  default 120 frames of 640×480 8-bit).
- Event: append-only list (induction, incision, …) with timestamp.
- Publish API is source-agnostic: `publish_numeric(id, v, q)`,
  `publish_wave(id, &[i16])`, `publish_frame(id, &img)`. Future 11073/HL7,
  sensor and probe adapters call the same API.
- No heap allocation on the publish/read hot path after open.

### 3. Simulator — `src/kernel/vitals_sim.rs` (pure, deterministic)

- Seeded, deterministic (tests compare exact samples).
- Synthetic ECG (PQRST model, rate-driven, leads derived), pleth, ABP, CVP,
  capnogram, respiration, EEG (band-mixed noise), EMG, EDA, numerics with
  slow drift.
- Scenarios (data, `.agents/nexusai/medical/scenarios/*.json`): `normal`,
  `bradycardia`, `tachycardia`, `desaturation`, `hypotension`,
  `hypercapnia`, `artifact`, `lead_off`, `induction_case` (a scripted
  timeline). Console: `vitals sim start <scenario>|stop|status`.
- Ultrasound sim: plays a cine loop from `assets/ultrasound/*.nxcine`
  (small, synthetic or license-clean phantoms) into `us_frame`.
- A visible **SIMULATED** tag is drawn on every widget fed by the simulator.
  It cannot be removed by the layout.

### 4. New NXUI components

All rendered natively in `ui_engine.rs`; Python renderer gets a minimal
fallback. Parser/validator in `ui_markup.rs`, host mirror in
`tools/nxui_check.py`, fixtures in `tests/fixtures/nxui/`.

Components are grouped by the **data modality** they present, so the AI can
pick a component from the kind of signal it has (catalog `kind` → allowed
widgets; the policy check enforces the pairing).

**Scalars and grouped numerics**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `vital` | numeric | big numeric with limits, unit, quality | `src`, `lo`, `hi`, `digits`, `color`, `size` |
| `vital_group` | group | BP sys/dia (MAP), gas Et/Fi pairs, triples | `src`, `layout=bp\|pair\|triple` |
| `gauge` / `metric` | numeric | existing NXUI dial / plain value | (existing) |
| `bar_range` | numeric | value on a target-zone bar (CGM, BIS 40–60, TOF) | `src`, `lo`, `hi`, `target_lo`, `target_hi` |
| `delta` | numeric | value vs baseline with arrow and change | `src`, `baseline=start\|<n>`, `window` |

**Time series**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `wave` | wave | sweep-erase waveform | `src`, `speed=50\|25\|12.5\|6.25` mm/s, `scale=auto\|5\|10\|20`, `color`, `label`, `h` |
| `wave_stack` | waveset | multi-channel montage, shared time base (EEG, 12-lead, PSG) | `src`, `channels="Fp1-F3,..."`, `speed`, `sensitivity` (µV/mm) |
| `twelve_lead` | waveset | 3×4 + rhythm strip ECG grid with mm grid paper | `src`, `speed`, `scale` |
| `strip` | wave | frozen strip of a captured interval (print-style) | `src`, `seconds`, `on` (capture) |
| `trend` | numeric | line trend with limit band | `src`, `window=15m\|1h\|4h\|8h\|24h`, `lo`, `hi` |
| `trend_multi` | numeric ×n | several trends, one time axis | `src="hr,map,spo2"`, `window` |
| `trend_table` | numeric ×n | interval rows (record view) | `src`, `interval=1m\|5m\|15m`, `rows` |
| `histogram` | numeric | distribution / time-in-range (CGM, HR) | `src`, `bins`, `window` |

**Frequency and relationship**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `spectrogram` | spectrum | density spectral array (EEG DSA), spectral Doppler | `src`, `fmax`, `window`, `palette=gray\|heat` |
| `loop` | loop | P-V / F-V ventilator loops, reference loop overlay | `src`, `xlabel`, `ylabel`, `ref=on\|off` |
| `scatter` | numeric ×2 | x/y relationship (e.g. MAP vs ICP) | `x`, `y`, `window` |

**Imaging and video**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `image` | frame | still/live image view (ultrasound B-mode, DICOM) | `src`, `h`, `window_level=on\|off` |
| `cine` | series | cine loop playback, frame scrub | `src`, `fps`, `loop=on\|off` |
| `video` | video | live video (HDMI/UVC capture, endoscope) | `src`, `h`, `fit=contain\|cover` |
| `mmode` | frame→time | M-mode time-motion strip from a line of `image` | `target`, `line`, `speed` |
| `caliper` | overlay | distance / area / ellipse on `image` or `cine` | `kind`, `target`, `unit` |
| `annotate` | overlay | text labels and arrows on an image | `target` |
| `thumbs` | series | grid of saved frames/clips | `src`, `cols` |

**Categorical, text, records**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `state` | state | status chip (rhythm, LEAD OFF, vent mode, device link, battery) | `src`, `map="ok:green,off:red"` |
| `textview` | text | scrolling notes, reports, HL7/DICOM header view | `src`, `rows` |
| `results` | table | lab results with reference range + H/L/critical flags | `src`, `cols`, `rows` |
| `mar_grid` | table | medication administration timeline grid | `src`, `hours` |
| `infusion` | group | drug / rate / unit / running total | `src` |
| `fluid_balance` | numeric ×n | inputs vs outputs | `src="uo,ebl"` + input fields |
| `table` / `list` | table/text | existing NXUI widgets | (existing) |
| `barcode` | text | existing NXUI widget (wristbands, specimens) | (existing) |

**Events, time, place**

| widget | modality | purpose | attributes |
|---|---|---|---|
| `alarm_bar` | event | top banner, limit violations by priority (visual only) | — |
| `alarm_log` | event | history of limit violations with times | `rows` |
| `events` | event | one-tap event markers | `options="Induction,..."`, `on` |
| `timeline` | event | case timeline with event markers and phases | `src`, `window` |
| `case_timer` | time | elapsed / countdown | `kind=case\|tourniquet\|redose`, `seconds` |
| `nibp_cycle` | time | next-BP countdown + start | `interval` |
| `body_map` | position | front/back body outline; mark site (pain, wound, probe, IV) | `src`, `view=front\|back`, `on` |
| `bed_grid` | numeric ×beds | per-bed tiles for central station / case board | `beds`, `src` |

Modality rule: `src` kind must match the widget's modality column; a
mismatch is a validation error with the allowed widgets listed, so the AI
gets a concrete repair hint.

New colour tokens: `ecg` (green), `spo2` (cyan), `art` (red), `pap`
(yellow), `cvp` (blue), `co2` (yellow), `resp`/`temp` (white), `eeg`
(violet). Alarm rendering: high = red, medium = yellow, low = cyan, and the
text repeats the cue (`SpO2 LOW 86 < 90`). Out-of-range numerics also show
the limit, not only colour.

Widget behaviour rules:
- Quality `stale|disconnected` → `---` plus `NO SIGNAL`/`LEAD OFF` text.
- `wave` redraws only the columns between the last drawn sample and now plus
  the erase gap (partial redraw; dirty rect per tick).
- Limits on a `vital` default to the catalog's `default_limits`; a document
  may only **narrow or keep** them (see policy below).
- Every monitoring window gets a fixed footer the document cannot remove:
  `NOT FOR PRIMARY MONITORING · SECONDARY DISPLAY` (+ `SIMULATED` when
  applicable).

Document limits (128 widgets, 16 KiB) stay; an ICU preset must fit.
The AI component reference given to the model is per family (only the
widgets whose modality the family's signals use), to keep the prompt small.

### 4a. Per-signal presentation

How each physiological signal is shown by default. These values live in the
signal catalog (data), so a clinician can change them without a code change.
**The default limits are placeholders until a clinical owner signs them off.**
They are display-only: the screen is non-alarming.

| Signal | Catalog ids | Rate | Default view | Speed / scale | Units | Colour | Default limits (placeholder) | Notes |
|---|---|---|---|---|---|---|---|---|
| ECG (monitoring) | `ecg_i..ecg_v6`, `hr`, `st_<lead>`, `pvc`, `rhythm` | 250–500 Hz | `wave` lead II (+V5 in OR), `vital` HR | 25 mm/s, 10 mm/mV, auto-gain off | mV, bpm, mm | green | HR 50–120 | mm grid optional; pacer-spike marker; `LEAD OFF` state per lead |
| ECG (diagnostic view) | same | 500 Hz | `twelve_lead` 3×4 + rhythm II | 25 mm/s, 10 mm/mV | mV | green on grid | — | frozen capture via `strip`; shows filter setting |
| EEG | `eeg_<ch>` (10-20 names), `bis`, `sef`, `sr`, `sqi`, `emg` | 128–256 Hz | `wave_stack` 2–4 ch, `spectrogram` (DSA), `vital` BIS | 30 mm/s, 7 µV/mm | µV, Hz | violet | BIS 40–60 (target band via `bar_range`) | montage label per channel; `sqi` low → `---` for BIS |
| Pulse oximetry | `spo2`, `pr`, `pi`, `pleth` | 75–125 Hz | `wave` pleth, `vital` SpO₂ + PR, PI small | 25 mm/s, auto scale | %, bpm | cyan | SpO₂ 90–100, PR 50–120 | pleth amplitude = perfusion cue; `PROBE OFF`, `LOW PERFUSION` states |
| Pulse / HR source | `hr`, `pr` | numeric | one `vital` labelled by source | — | bpm | green (ECG) / cyan (SpO₂) | 50–120 | label always says source (`HR ECG` vs `PR SpO2`) |
| NIBP | `nibp` (sys/dia/map), `nibp_time` | per cycle | `vital_group layout=bp` + `nibp_cycle` | — | mmHg | white | sys 90–160, MAP 65–110 | shows age of reading (`12 min ago`); stale after 2× cycle |
| Invasive BP | `abp`, `abp_wave`, `cvp`(+wave), `pap`(+wave), `ppv`, `svv` | 100–250 Hz | `wave` + `vital_group` per line | 25 mm/s, scale 0–200 / 0–20 / 0–40 mmHg | mmHg, % | red / blue / yellow | MAP 65–110, CVP 2–12 | zero-reference state; damping not interpreted |
| Intracranial pressure | `icp`, `icp_wave`, `cpp` | 100 Hz | `wave` + `vital` ICP/CPP | 6.25 mm/s, 0–40 mmHg | mmHg | white | ICP 0–20, CPP 60–80 | CPP = MAP − ICP computed on device, labelled derived |
| Capnography | `etco2`, `fico2`, `co2_wave`, `rr` | 25–50 Hz | `wave` capnogram, `vital` EtCO₂ + RR | 12.5 or 6.25 mm/s, 0–50 mmHg | mmHg / kPa, rpm | yellow | EtCO₂ 30–45, RR 8–25 | unit selectable mmHg/kPa |
| Respiration (impedance / effort) | `resp_wave`, `resp_effort_chest`, `resp_effort_abd`, `rr` | 25–50 Hz | `wave` | 6.25 mm/s, auto | rpm | white | RR 8–25 | apnea shown as `NO BREATH n s` text |
| Ventilator | `paw`, `flow`, `vol` waves; `pip`, `pplat`, `peep`, `vte`, `mv`, `cdyn`, `ie`, `vent_mode` | 50 Hz | 3 `wave`s, `loop` P-V and F-V, `vital_group`, `state` mode | 12.5 mm/s | cmH₂O, L/min, mL | yellow / green / blue | PIP < 35, VTe per profile | reference loop overlay |
| Anesthetic gas | `agent_et`, `agent_fi`, `mac`, `n2o`, `fio2`, `eto2` | numeric | `vital_group layout=pair` per gas + `vital` MAC | — | %, MAC | per-agent colour (sevo yellow, des blue, iso purple) | MAC 0.7–1.3 | agent name always shown as text |
| Neuromuscular | `tof_count`, `tof_ratio` | per stimulus | `bar_range` + `vital` | — | count, % | white | — | time since last TOF shown |
| Temperature | `temp_core`, `temp_skin` | numeric | `vital` ×2, `trend` | — | °C / °F | white | core 36.0–38.0 | site label (eso, bladder, skin) |
| EMG / EOG | `emg_wave`, `eog_wave` | 200–1000 Hz | `wave` | 25 mm/s | µV | gray | — | PSG and neuro presets |
| Skin conductance | `eda` | 4–32 Hz | `wave` + `trend` | 6.25 mm/s | µS | white | — | physio monitor |
| HRV | `hrv_rmssd`, `hrv_sdnn` | derived | `vital` + `trend` | — | ms | green | — | labelled derived from ECG R-R |
| Glucose (CGM) | `cgm` | 1 per 1–5 min | `trend` + `histogram` time-in-range + `bar_range` + `delta` arrow | — | mg/dL / mmol/L | white | 70–180 | rate-of-change arrow; unit selectable |
| Cardiac output | `co`, `ci`, `sv` | numeric | `vital_group` + `trend` | — | L/min, L/min/m², mL | white | CI 2.5–4.0 | method label (thermodilution, pulse contour) |
| Fetal monitoring (CTG) | `fhr`, `toco` | 4 Hz | `wave_stack` FHR over uterine activity, paper-style | 1 or 3 cm/min | bpm, mmHg | green / white | FHR 110–160 | optional OB preset `ctg_monitor` |
| Heart sounds (PCG) | `pcg` | 1–4 kHz | `wave` | 50 mm/s | a.u. | white | — | optional; audio output is out of scope |
| Ultrasound | `us_frame`, `us_doppler` | 20–60 fps | `image`/`cine`, `spectrogram` (Doppler) | — | cm, cm/s | gray / heat | — | depth scale and probe orientation marker always shown |

Display rules that apply to every signal:
- Every number shows its unit, and every wave shows its label and scale bar.
- A derived value (CPP, HRV, MAP from NIBP) is labelled as derived.
- When the same physiological quantity comes from two sources (HR from ECG
  vs PR from SpO₂), the label names the source, so they are never mixed.
- Unit choices (mmHg/kPa, °C/°F, mg/dL/mmol/L) are per-device settings,
  not per-document, so an AI edit cannot silently change a unit.

### 4b. Extended signals (by care setting)

Same rules as §4a; same placeholder status for limits. Grouped by where the
signal is used so presets can pull a family at once.

| Setting | Signal | Catalog ids | Default view | Units | Notes |
|---|---|---|---|---|---|
| Oxygenation+ | Co-oximetry | `sphb`, `spmet`, `spco` | `vital` small, `trend` | g/dL, % | shown next to SpO₂ |
| Oxygenation+ | Oxygen reserve index | `ori` | `bar_range` 0–1 | — | |
| Oxygenation+ | Cerebral/somatic oximetry (NIRS) | `rso2_l`, `rso2_r`, `rso2_som` | `vital` L/R pair + `delta` from baseline + `trend` | % | baseline set at induction (`events`) |
| Oxygenation+ | Transcutaneous gases | `tcpco2`, `tcpo2` | `vital` + `trend` | mmHg | sensor-site timer (`case_timer`) |
| Oxygenation+ | Mixed/central venous saturation | `svo2`, `scvo2` | `vital` + `trend` | % | |
| Point of care labs | Blood gas panel | `ph`, `pao2`, `paco2`, `hco3`, `be`, `lactate`, `na`, `k`, `ca_i`, `glu`, `hb` | `results` with H/L/critical flags + `trend` per analyte | mixed | each row carries sample time; never shown as live |
| Point of care labs | Coagulation | `act`, `inr`, `ptt` | `results` + `trend` (ACT during bypass) | s, ratio | |
| Point of care labs | Viscoelastic (TEG/ROTEM) | `viscoelastic` (wave), `r`, `k`, `alpha`, `ma`, `ly30` | `wave` (amplitude vs time) + `results` | mm, min, ° | curve is a time series; no interpretation |
| Neuro / intraop | Evoked potentials (SSEP/MEP/BAEP) | `ep_<site>` (averaged waveset), `ep_lat`, `ep_amp` | `averaged_wave` with baseline overlay + latency/amplitude `delta` | ms, µV | intraoperative neuromonitoring preset `ionm` |
| Neuro / intraop | Free-run EMG | `emg_<muscle>` | `wave_stack` | µV | nerve-monitoring screens |
| Neuro / ICU | External ventricular drain | `evd_out`, `icp` | `vital` + `trend` + hourly `trend_table` | mL, mmHg | |
| Neuro / sleep | Sleep stage | `sleep_stage` (state) | `state_timeline` (hypnogram) | W/N1/N2/N3/REM | |
| Neuro / wearable | Tremor / motion | `accel_xyz` (waveset), `tremor_hz` | `wave_stack` + `spectrogram` | g, Hz | |
| Cardiac | ECG intervals | `qt`, `qtc`, `pr_int`, `qrs` | `vital` small + `trend` | ms | measured by the source device; displayed, not computed |
| Cardiac | Rhythm over time | `rhythm` (state) | `state_timeline` | — | label from source only; no on-device arrhythmia analysis |
| Cardiac | Impedance cardiography | `icg_wave`, `sv`, `tfc` | `wave` + `vital_group` | mL, 1/kΩ | |
| Cardiac support | IABP | `iabp_wave`, `aug_dia`, `iabp_ratio`, `iabp_trigger` | `wave` + `vital_group` + `state` trigger | mmHg | |
| Cardiac support | ECMO | `ecmo_flow`, `ecmo_rpm`, `p_pre`, `p_post`, `p_ven`, `dp_oxy`, `sweep`, `fdo2` | `vital_group` grid + `trend` + `state` pump status | L/min, RPM, mmHg | `ecmo_monitor` preset |
| Cardiac support | LVAD | `lvad_flow`, `lvad_speed`, `lvad_power`, `lvad_pi` | `vital_group` + `trend` | L/min, RPM, W | |
| Cardiac support | Pacemaker | `pace_mode`, `pace_rate`, `pace_ma`, `capture` | `state` + `vital` | ppm, mA | spike marker on ECG |
| Renal | Urine output | `uo` | `trend_table` hourly + `fluid_balance` | mL, mL/kg/h | |
| Renal | Dialysis / CRRT | `blood_flow`, `uf_rate`, `p_access`, `p_return`, `tmp`, `uf_total` | `vital_group` grid + `trend` + `state` machine mode | mL/min, mmHg, mL | `crrt_monitor` preset |
| Abdominal | Intra-abdominal pressure | `iap` | `vital` + `trend` | mmHg | |
| Infusion | Pump channels | `pump_<n>` (group: drug, rate, VTBI, state) | `infusion` rows + `state` (running/occluded/paused) | mL/h, mcg/kg/min | display only, no pump control |
| NICU | Incubator | `incub_temp`, `incub_humidity`, `incub_o2`, `skin_temp` | `vital_group` + `trend` | °C, %, % | |
| NICU | Apnea/bradycardia/desaturation events | `abd_events` (event) | `alarm_log` style counter + `timeline` | count | `nicu_monitor` preset |
| NICU | Transcutaneous bilirubin | `tcb` | `results` + `trend` | mg/dL | |
| Obstetric | Maternal vitals + CTG | `fhr`, `fhr2` (twins), `toco`, `mhr` | `wave_stack` paper-style + `vital` | bpm, mmHg | maternal HR labelled to avoid FHR confusion |
| Pulmonary | Spirometry | `spiro_fv` (loop), `fev1`, `fvc`, `fev1_fvc`, `pef` | `loop` F-V + `results` vs predicted | L, L/s, % | |
| Pulmonary | Peak flow / home | `pef` | `trend` + `bar_range` zones | L/min | |
| Assessment (entered) | Scores | `pain_nrs`, `rass`, `cpot`, `gcs`, `aldrete` | `vital` + `trend_table` | score | entered by staff via forms; never computed |
| Anthropometric | Weight, height, BMI | `weight`, `height`, `bmi` | `vital` + `trend` | kg, cm | BMI labelled derived |
| Wearable / home | Activity and sleep | `steps`, `activity`, `sleep_stage`, `rhr` | `histogram` daily bars + `state_timeline` | count | `home_monitor` preset |
| Imaging+ | Endoscopy / laparoscopy | `video_<n>` | `video` + snapshot + `annotate` | — | |
| Imaging+ | Dermatology / wound photo | `photo` (frame) | `image` + `caliper` + `body_map` site | cm | |
| Imaging+ | X-ray / DICOM review | `dicom_frame` | `image window_level=on` + `thumbs` | — | review only |

New components this adds to §4:

| widget | modality | purpose | attributes |
|---|---|---|---|
| `state_timeline` | state | categorical value over time (hypnogram, rhythm, vent mode, pump state) | `src`, `window`, `map` |
| `averaged_wave` | waveset | averaged sweeps with a stored baseline overlay (evoked potentials) | `src`, `baseline=on\|off`, `sweeps` |
| `event_counter` | event | count of events per window with last time (NICU A/B/D) | `src`, `window` |

New presets this adds to §5: `ionm` (intraoperative neuromonitoring),
`ecmo_monitor`, `crrt_monitor`, `nicu_monitor`, `cardiac_support` (IABP /
LVAD / pacing), `blood_gas`, `home_monitor`, `endoscopy_view`,
`wound_photo`.

### 5. Presets (data)

`.agents/nexusai/medical/presets/<id>.nxui` + `<id>.json` manifest
(summary, keywords for the router, required features, family). Names ≤ 24
chars (EFS2 rule).

**Patient / physiological monitoring**

| id | layout |
|---|---|
| `anesthesia_or` | ECG II + V5, pleth, ABP, capnogram waves; HR, SpO₂, NIBP, ABP, EtCO₂, MAC/agent, BIS, TOF, temp; events; case timer |
| `induction` | ECG, pleth, capnogram; large HR/SpO₂/NIBP/EtCO₂; NIBP cycle |
| `pacu` | ECG, pleth; HR, SpO₂, NIBP, RR, temp; pain-score entry; recovery timer |
| `icu_bedside` | 6 waves (ECG ×2, pleth, ABP, CVP, resp); 8 h trends; infusions; fluid balance |
| `transport` | 3 waves, extra-large high-contrast numerics |
| `physio_monitor` | general physiological: ECG, resp effort, EEG ×2, EMG; HR, HRV, RR, SpO₂, EDA, temp core/skin, CGM; long trends |
| `neuro_monitor` | EEG ×4, ICP wave + ICP/CPP, BIS/SEF/SR, temp |
| `sleep_monitor` | EEG, EOG, EMG, resp effort chest/abd, SpO₂, posture (polysomnography-style) |
| `central_station` | grid of up to 8 beds, numerics only, worst alarm per tile |
| `case_board` | OR overview: per room phase, elapsed time, worst alarm |
| `vent_monitor` | pressure/flow/volume waves, P-V and F-V loops, PIP/PEEP/VTe/MV/Cdyn, vent mode state |
| `eeg_dsa` | 4-channel EEG stack, DSA spectrogram, BIS/SEF/SR, SQI state |
| `twelve_lead_view` | 12-lead grid + rhythm strip, capture strip, ST values |
| `cgm_dashboard` | glucose trend, time-in-range histogram, target bar, delta |
| `lab_results` | results table with flags, trend of a selected analyte |
| `ctg_monitor` | fetal heart rate over uterine activity, paper-speed strip, events |
| `ionm` | evoked potentials vs baseline, free-run EMG, anesthesia numerics, events |
| `ecmo_monitor` | ECMO flow/RPM/pressures grid, SvO₂, ABP, pump state timeline |
| `crrt_monitor` | dialysis pressures, UF rate/total, fluid balance, machine state |
| `nicu_monitor` | ECG, pleth, resp; incubator values; A/B/D event counter + timeline |
| `cardiac_support` | IABP / LVAD / pacer values and states with ECG and ABP |
| `blood_gas` | blood gas and electrolyte results with flags and trends |
| `home_monitor` | daily activity, sleep hypnogram, resting HR, SpO₂, weight trend |
| `anesthesia_record` | 5-min trend table, drug/fluid log, events; export to file |

**Portable ultrasound** (frame source = sim cine now; HDMI/UVC and probe later)

| id | layout |
|---|---|
| `us_live` | image view; depth/gain/freeze/cine controls; exam preset select (FAST, lung, vascular, nerve block, cardiac, abdomen, OB, MSK); body marker; save frame |
| `us_measure` | frozen image + calipers (distance, area, ellipse), measurement list |
| `us_procedure` | image view + side panel HR/SpO₂/NIBP (vascular access, nerve block under anesthesia) |
| `us_review` | saved frames/cines list, open, annotate |
| `us_doppler` | B-mode + spectral Doppler spectrogram, velocity calipers |
| `video_view` | live HDMI/UVC/endoscope video, snapshot, annotate |
| `endoscopy_view` | endoscope/laparoscope video, snapshot, annotation, case timer |
| `wound_photo` | photo capture, calipers, body-map site, saved series |

**Clinical forms** (Tier A; NXUI forms with `append:` saving)

`patient_checkin`, `wristband_verify`, `specimen_label`, `vitals_entry`,
`vitals_trend`, `pain_scale`, `symptom_checklist`, `med_admin_log`,
`shift_handoff`, `consent_ack`, `room_status_board`, `equipment_checkout`,
`cleaning_log`, `fridge_temp_log`.

### 6. AI customisation and creation

The GUI AI does two things, both limited to the existing components and the
signal catalog (operator, 2026-11-04: "our gui ai to create new gui
customized based on existing components and templates"):

- **Customise** a preset: "anesthesia view, add CVP, drop BIS, ECG V5".
- **Create** a new GUI that no preset covers: "monitor for a cardiac cath
  lab with two pressure lines and ACT", "home sleep screen with SpO₂ and
  snoring". The model composes a fresh NXUI document from the component set,
  using the closest presets as few-shot examples (retrieved by the router's
  BM25 over preset manifests, not a fixed list).

Flow:

1. Router/gate: the existing `synthesis.gate_gui` probe returns either a
   preset id (customise, or render as-is) or `new` plus the family
   (monitoring / ultrasound / form). Preset manifests join the template list
   it sees via data, not a Rust table.
2. The model receives the component reference, the catalog subset for that
   family and either the chosen preset (customise) or the top 1–2 matching
   presets as examples (create), and returns one NXUI document.
3. `nxui_script`-style validation: device parser + id/handler wiring.
4. **Medical policy check** (new pure leaf `medical_policy.rs`; applies
   equally to customised and created GUIs):
   - every `src=` exists in the catalog and matches the widget kind;
   - `lo/hi` may only narrow the catalog defaults (widening = reject);
   - `alarm_bar` present iff any `vital` has limits;
   - the fixed footer cannot be overridden (it is not a document node);
   - no parameter that the preset marks `required` may be removed (e.g.
     SpO₂/HR on `anesthesia_or`) — a removal request is refused with reason.
   - a created GUI with any `vital` limits must also carry an `alarm_bar`;
     `required` parameters come from the closest preset's family manifest.
5. A rejected edit falls back to the unedited preset with the reason shown;
   a rejected creation offers the closest preset instead.
6. Accepted documents are saved under `/var/medical/layouts/<name>.nxui`
   with an audit `ConfigChange` row (who, preset, before/after SHA-256).
7. A created GUI can be saved as a **user preset**
   (`/var/medical/presets/<name>.nxui` + manifest). From then on it is
   routable like a builtin one (audited write, same validation).

### 7. Builder decisions (Claude's calls, 2026-11-04 — operator may override)

- **Customise = edit ops, create = whole document.** Rewriting a 16 KiB
  preset is ~4–5k tokens of prefill at ~335 ms/token on the board, which the
  long-warmup policy forbids. Customisation therefore has the model emit a
  short op list (`add vital cvp`, `remove bis`, `set ecg_ii lead=V5`,
  `move spo2 top`, `size spo2 l`) that a pure, deterministic applier
  (`medical_edit.rs`) runs on the preset; the result then goes through the
  same validator and policy check. Creation emits a whole document, kept
  small by the family's component subset and grammar-constrained NXUI
  decoding (the next NXUI step already planned).
- **Family-first routing.** `gate_gui` gets one extra answer, `medical`; a
  second focused medical gate then picks among the family's presets (BM25
  top-k from manifests, not the whole list). Keeps the existing 0.5B
  routing (15/20) and its baked KV prefix untouched. The 17 existing
  Rust-literal templates are not moved in this project.
- **Beds.** Signal names may carry a bed prefix: `bed3.hr`; no prefix =
  the local bed. The simulator can run up to 8 beds with different
  scenarios. The bus holds bed labels only, never patient identity (no PHI
  in the bus); forms keep identity in their own files.
- **History.** Numerics are sampled into a RAM trend store (1 sample / 5 s,
  24 h, per signal per bed — about 70 KiB per signal). Not persisted;
  reboot clears it. `anesthesia_record` and trend export write to a file
  only on an explicit operator action (ACL `rw` path, audited). The
  simulator, once started, runs in the background without a window.
- **Alarm bar is visual only.** No audio, no latching, no acknowledge
  semantics. The catalog gives each signal tiered limits with a priority
  (`limits: [{"lo":90,"prio":"med"},{"lo":85,"prio":"high"}]`); the bar
  sorts by priority. Limits change only through the document (AI edit or a
  saved layout), and only narrower, never on-screen ad hoc.

### 8. Open items recorded at approval

The operator approved the design without settling these, so they are
recorded as the defaults that apply now:

- **Compliance deliverables:** not produced per phase. The "not for primary
  monitoring" and SIMULATED markings carry the posture while only the
  simulator feeds the screens. **Before any real source (probe, sensor,
  11073/HL7 adapter) is connected**, the IEC 62304 safety class, the
  ISO 14971 hazard entries and the intended-use statement must be decided.
- **Clinical sign-off:** the limits in §4a/§4b and the `required` readings
  per preset are Claude's placeholder drafts, accepted for simulator use
  only. They stay marked `placeholder: true` in the catalog until a clinical
  owner signs them off.

## Constraints

- `no_std`; pure leaves host-testable (`tests/kernel_unit_tests.rs` or a new
  `tests/medical_gui_tests.rs`); never replicas.
- Performance: one ECG wave at 25 mm/s and 250 Hz, plus four more waves,
  within the GUI frame budget on RK3588 without starving the console.
- Presets and catalog bake into the agentic seed; changing them requires the
  KV-seed rebake noted in AGENTS.md.
- Writes only under ACL `rw` roots (`/var/...`).
- PHI: forms write patient identifiers; files stay on the encrypted EFS2
  volume; audit rows carry hashes, never PHI.

## Phasing

Status (2026-11-05, landed on main): phase 1 (foundation), phase 2a (rest of
monitoring) and phase 2b (AI customise/create: edit ops, lexicon, BM25
routing, `monitor save/last`, gate `monitor` route, NXUI creation path),
phase 3 (montage/DSA/loop/12-lead/… widgets, `state` + `table` catalog
kinds, 15 presets), phase 4 (`frame` kind, synthetic sector-scan cine,
imaging widgets, 8 `us_*`/video presets), phase 5 (`mar_grid` + 14 Tier A
forms). Deferred with reasons: `textview` (no `text` signals exist yet),
`body_map` (needs the `position` modality and input plumbing),
`averaged_wave` (needs EP averaging machinery), live `video` sources wait
for the UVC/HDMI capture adapter to publish the bus names.

1. **Foundation**: catalog + bus + simulator + `wave`/`vital`/`vital_group`/
   `alarm_bar`/footer + `anesthesia_or`, `pacu`, `physio_monitor`.
2. **Rest of monitoring**: `trend`, `trend_table`, `events`, timers,
   infusion/fluids; remaining monitoring presets; medical policy check + AI
   customisation path.
3. **More modalities**: `wave_stack`, `twelve_lead`, `strip`, `spectrogram`,
   `loop`, `scatter`, `histogram`, `bar_range`, `delta`, `state`,
   `results`, `textview`, `body_map`, `timeline`; presets `vent_monitor`,
   `eeg_dsa`, `twelve_lead_view`, `cgm_dashboard`, `lab_results`,
   `neuro_monitor`, `sleep_monitor`, plus §4b: `state_timeline`,
   `averaged_wave`, `event_counter` and presets `ionm`, `ecmo_monitor`,
   `crrt_monitor`, `nicu_monitor`, `cardiac_support`, `blood_gas`,
   `home_monitor`, `ctg_monitor`.
4. **Imaging and video**: `image`, `cine`, `video`, `mmode`, `caliper`,
   `annotate`, `thumbs`; cine sim; `us_*` presets, `video_view`,
   `endoscopy_view`, `wound_photo`.
5. **Clinical forms**: 14 Tier A presets (`mar_grid` lands here).

Each phase: host tests for new pure logic, one QEMU screenshot scenario
(`tools/qemu_harness`), board check where the frame budget matters.

## Left to the builder

- Internal data structures of the bus and the renderer.
- Simulator signal models, as long as they look clinically plausible.
- Exact visual sizes/spacing within the theme.
- Python-renderer fidelity for the new widgets (minimal is fine).
