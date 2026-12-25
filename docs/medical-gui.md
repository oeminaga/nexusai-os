# NexusAI OS — Medical GUI Guide

Patient-monitoring screens, ultrasound/video screens and clinical forms that
run on the device display. Every screen is a small NXUI document built from a
fixed set of components (`docs/gui/nxui.md`), so the on-device AI and the
operator can change a screen without writing code.

> **Read this first.** By default every number and trace comes from the
> built-in **simulator**. Since 2026-11-30 an operator can connect a sensor
> that speaks NXSS (`vitals source ...`,
> `docs/development/sensor-developer-framework.md`); its readings are marked
> `UNVERIFIED SOURCE` and never raise an alarm. That path is tested in QEMU
> with an emulated and a reference sensor only; no real sensor, monitor or
> probe has been connected. The screens are a **secondary, non-alarming display**
> ("NOT FOR PRIMARY MONITORING"), not a medical device, and nothing here has
> been run on the Orange Pi board yet (QEMU only). The alarm limits and the
> "must keep" readings per template were reviewed and signed off on
> 2026-11-06 by Okyaz Eminaga, MD, as clinical reviewer (the record is in
> `.agents/nexusai/medical/signals.json`). That signs the values as written;
> it is not a regulatory clearance. Do not use these screens to make clinical
> decisions.
>
> **Screens added on 2026-11-27 are outside that sign-off.** The 45 templates
> added that day (23 monitoring, 7 ultrasound / video, 15 forms) use only
> signals and limits already in the catalog, but the "must keep" readings of
> the new monitoring templates have not been reviewed. The record in
> `signals.json` still describes the 2026-11-06 state.

## 1. What is included

| Family | Templates (open with `monitor <name>`) |
|---|---|
| Monitoring (48) | `anesthesia_or` `induction` `pacu` `transport` `icu_bedside` `physio_monitor` `neuro_monitor` `sleep_monitor` `vent_monitor` `eeg_dsa` `twelve_lead_view` `cgm_dashboard` `lab_results` `blood_gas` `ionm` `ecmo_monitor` `crrt_monitor` `nicu_monitor` `cardiac_support` `home_monitor` `ctg_monitor` `central_station` `case_board` `anesthesia_record` `or_controller` `bp_monitor` `capnography` `crrt_trends` `depth_anesthesia` `ecg_six_lead` `ecmo_trends` `eeg_montage` `fluid_monitor` `hemodynamics` `infusion_board` `labor_overview` `nicu_transport` `pulse_oximetry` `resus_board` `rhythm_monitor` `sedation_monitor` `stepdown_monitor` `temperature_monitor` `triage_monitor` `vent_loops` `ward_overview` `ward_round` `weaning_trial` |
| Ultrasound / video (22) | `us_live` `us_measure` `us_doppler` `us_procedure` `us_review` `video_view` `endoscopy_view` `endoscopy_gi` `uro_endoscopy` `gastroscopy` `colonoscopy` `urethrocystoscopy` `turbt` `turp` `wound_photo` `photo_review` `scope_review` `us_dual` `us_ellipse` `us_mmode` `us_vitals` `video_vitals` |
| Clinical forms (30) | `patient_checkin` `wristband_verify` `specimen_label` `vitals_entry` `vitals_trend` `pain_scale` `symptom_checklist` `med_admin_log` `shift_handoff` `consent_ack` `room_status_board` `equipment_checkout` `cleaning_log` `fridge_temp_log` `or_checklist` `bed_assignment` `call_log` `device_check` `fluid_intake_log` `glucose_entry` `linen_request` `maintenance_request` `meal_log` `sample_pickup` `sharps_log` `staff_signin` `supply_count` `transport_request` `visitor_log` `weight_entry` |

The settings window (`monitor settings`, section 7a) is a template too.
Ultrasound screens show a synthetic sector-scan loop; live video sources wait
for the camera/HDMI adapter. The two endoscopy screens (`endoscopy_gi`,
`uro_endoscopy`) play a synthetic scope video with a scripted AI-style
overlay, see section 2b. Forms are opened by name only (they are left out
of word routing on purpose).

## 2. Quick start

```
monitor anesthesia_or demo      # opens the screen with simulated data already running
```

ESC closes the window. `demo` starts the template's demo scenario if no
simulator is running and stops it again on close, and it never stops a
simulator you started yourself. The footer then reads
`NOT FOR PRIMARY MONITORING - SECONDARY DISPLAY - DEMO - SIMULATED`
(a `·` is drawn instead of `-` where the display font has it).

Without `demo`:

```
vitals sim start normal         # start a scenario on the local bed
monitor pacu                    # open a template
vitals sim stop                 # stop it
```

A reading with no running source shows `---` plus a tag (`NO SIGNAL`,
`LEAD OFF`); it never shows a frozen last value.

## 2a. Demo tour

`monitor <preset> demo` is the quickest way to see a screen working. Each
monitoring, ultrasound and video template names its own demo scenario, so the
screen opens with data that suits it. Run one, watch it, press ESC; the
simulator it started stops again.

| Try | Demo scenario | What you see |
|---|---|---|
| `monitor anesthesia_or demo` (also `pacu`, `physio_monitor`, `transport`) | `demo` | 3-minute loop: SpO2 dips to 86 and recovers, blood pressure drops and recovers, then ECG leads come off |
| `monitor induction demo` (also `anesthesia_record`) | `induction_case` | Induction, Intubation and Incision events appear on the timeline; `export` then writes the record |
| `monitor central_station demo` (also `case_board`) | beds 1-4: `ward`, `demo`, `icu`, `ward` | four beds at once, worst alarm per tile |
| `monitor icu_bedside demo` (also `blood_gas`, `lab_results`) | `icu` | ICU patient: arterial and central pressures, urine output, two infusions |
| `monitor or_controller demo` | `or_controller` | 60-second loop of an operation: blood loss climbs past 500 mL while HR rises and blood pressure falls, equipment status, case and tourniquet timers, case events, record export (section 2c) |
| `monitor gastroscopy demo` / `colonoscopy` / `urethrocystoscopy` / `turbt` / `turp` / `endoscopy_gi` / `uro_endoscopy` | `endoscopy_gi` / `uro_endoscopy` | 2-minute looping scope video with sedation vitals, a stage log and the AI-style overlay (section 2b) |
| `monitor us_live demo` (also `us_doppler`, `us_measure`, `us_review`, `us_procedure`, `video_view`, `endoscopy_view`, `wound_photo`) | `icu` | ICU vitals; the ultrasound and video templates show a synthetic image, not a live source |
| `monitor cardiac_support demo` (also `twelve_lead_view`) | `normal` | steady normal values; good for checking layout |
| `monitor vent_monitor demo` | `vent` | ventilator pressures, volumes and mode |
| `monitor neuro_monitor demo` (also `eeg_dsa`, `ionm`) | `neuro` | intracranial and cerebral perfusion pressure, EEG indices |
| `monitor nicu_monitor demo` / `ctg_monitor demo` / `sleep_monitor demo` | `nicu` / `ctg` / `sleep` | incubator temperature, humidity and O2 / heart rate for the CTG screen / sleep stage and posture |
| `monitor ecmo_monitor demo` / `crrt_monitor demo` | `ecmo` / `crrt` | ECMO flow, RPM and circuit pressures / CRRT flows, access and return pressures |
| `monitor home_monitor demo` (also `cgm_dashboard`) | `home` | steps, weight, resting heart rate and glucose |

The templates added on 2026-11-27, by the scenario their demo runs:

| Try | Demo scenario | Note |
|---|---|---|
| `monitor crrt_trends demo` | `crrt` | added 2026-11-27 |
| `monitor labor_overview demo` | `ctg` | added 2026-11-27 |
| `monitor capnography demo` / `depth_anesthesia` / `resus_board` / `sedation_monitor` | `demo` | added 2026-11-27 |
| `monitor ecmo_trends demo` | `ecmo` | added 2026-11-27 |
| `monitor scope_review demo` | `endoscopy_gi` | added 2026-11-27 |
| `monitor fluid_monitor demo` / `hemodynamics` / `infusion_board` / `photo_review` / `us_dual` / `us_ellipse` / `us_mmode` / `us_vitals` / `video_vitals` | `icu` | added 2026-11-27 |
| `monitor eeg_montage demo` | `neuro` | added 2026-11-27 |
| `monitor nicu_transport demo` | `nicu` | added 2026-11-27 |
| `monitor ecg_six_lead demo` / `pulse_oximetry` / `rhythm_monitor` / `stepdown_monitor` / `temperature_monitor` | `normal` | added 2026-11-27 |
| `monitor vent_loops demo` / `weaning_trial` | `vent` | added 2026-11-27 |
| `monitor bp_monitor demo` / `triage_monitor` / `ward_overview` / `ward_round` | `ward` | added 2026-11-27 |

Forms (section 8) have no demo; open them by name. To use a different
scenario for a demo, set `demo.scenario` (section 7a). To drive a screen
yourself instead, start a scenario and add events while it runs:

```
vitals sim start desaturation
monitor pacu
vitals event "airway suction"
vitals sim stop
```

All demo data is synthetic and every demo screen carries the footer
`NOT FOR PRIMARY MONITORING - SECONDARY DISPLAY - DEMO - SIMULATED`.

## 2b. Endoscopy demos (GI and uro-endoscopy)

`monitor endoscopy_gi demo` and `monitor uro_endoscopy demo` play a synthetic
scope video (320x240, 10 fps, circular field of view, colour) next to HR,
SpO2 and NIBP, a case timer and marker buttons (`Polyp`, `Biopsy`, `Photo`,
`Mark` / `Orifice`, `Lesion`, `Biopsy`, `Stone`, `Photo`). The video loops
every 2 minutes and follows a script:

| Screen | Script (seconds into the loop) |
|---|---|
| GI | 0 advancing, 20 polyp comes into view and grows as the scope nears it, 46 survey, 68 erosion on the far wall, 88 withdrawal |
| Uro | 0 entering the bladder, 8 ureteric orifice, 28 wall survey, 40 papillary lesion, 64 wall survey, 80 calculus (stone), 104 withdrawal |

The yellow boxes with a label and a confidence figure are the AI-style
overlay. **They are a scripted demonstration, not a detector:** the lesion
positions come from the same script that draws the picture, so the box is
always on the lesion, and the confidence is a fixed ramp. The overlay says
`AI DEMO - SIMULATED - NOT FOR DIAGNOSIS` on screen. The video is generated, no
patient footage is stored in the image, and a live scope (USB/HDMI capture)
is not connected to these screens yet.

Widget attributes (also usable in your own templates): `palette=gray|gi|uro`
colours a frame, `ai=on` shows the overlay for the matching palette. The
frame styles for the simulator are `endo_gi` and `endo_uro` (scenario
`frames`).

### Procedure-specific scope screens

Besides the two generic screens there is one screen per procedure; each has
its own palette, anatomy and script (2-minute loop, seconds into the loop):

| Screen | Script |
|---|---|
| `gastroscopy` | 0 oesophagus, 16 gastric body, 30 gastric ulcer, 52 antral polyp, 72 pylorus, 88 duodenum, 108 withdrawal |
| `colonoscopy` | 0 rectum, 16 sigmoid with a diverticulum, 34 descending colon, 44 polyp, 68 transverse colon, 88 caecum, 104 withdrawal |
| `urethrocystoscopy` | 0 urethra, 8 ureteric orifice, 28 wall survey, 40 papillary tumour, 66 wall survey, 84 withdrawal |
| `turbt` | 0 inspection, 8 tumour in view, 26 resection (a wire loop works on it and the tumour shrinks), 50 resection bed, 84 haemostasis check |
| `turp` | 0 urethra, 8 both prostatic lobes, 44 verumontanum, 60 resection (loop, bed grows), 94 haemostasis check |

The same rules apply as in 2b: the overlay is scripted, the picture is
synthetic, nothing is a detector or a clinical measurement.

### Electrosurgery panel on the resection screens (2026-12-06)

`turp` and `turbt` show the state of the electrosurgical unit under the scope
picture. The panel only **reads** six catalog signals; it never commands a
generator, and none of the six has an alarm limit.

| Signal | Kind | Shown as | Values |
|---|---|---|---|
| `esu_mode` | state | `Energy` | 0 Monopolar, 1 Bipolar |
| `esu_output` | state | `Output`, and the `Activation` band over 15 minutes | 0 Standby, 1 Cut, 2 Coag |
| `irrigant` | state | `Irrigant` | 0 Glycine, 1 Saline, 2 Sorbit/mann (sorbitol-mannitol), 3 Water |
| `return_pad` | state | `Return pad` | 0 Not needed, 1 Contact OK, 2 CHECK PAD |
| `esu_cut_w` | numeric, W | `Cut W` bar, 0-300 W span | the cut power setting |
| `esu_coag_w` | numeric, W | `Coag W` bar, 0-200 W span | the coagulation power setting |

The bar spans are display ranges, not limits. The screen does not check that
the values agree with each other (for example monopolar energy with saline, or
monopolar energy without a return pad): it shows what the source reports.

In the demos the simulator supplies the values. `monitor turp demo` is a
**bipolar** resection in saline with no return pad (160 W cut, 80 W coag);
`monitor turbt demo` is a **monopolar** resection in glycine with the return
pad in contact (120 W cut, 60 W coag). In both, `Output` switches between Cut
and Coag while the loop works and returns to Standby afterwards. The powers
are demonstration values, not recommendations.

Outside the demo there is no source for the panel yet. An operator-connected
sensor (`docs/development/sensor-developer-framework.md`) can publish the two
power settings, marked `UNVERIFIED SOURCE`, but NXSS 1 carries no state
signals, so mode, output, irrigant and return pad show `---` until a
generator adapter exists.

### Irrigation fluid panel on the uro-endoscopy screens (2026-12-06)

`uro_endoscopy`, `urethrocystoscopy`, `turbt` and `turp` show the irrigation
fluid in the right column, under the vitals. The panel only **reads** five
catalog signals; it controls no pump, and none of the five has an alarm
limit.

| Signal | Unit | Shown as |
|---|---|---|
| `irrig_flow` | mL/min | `Flow mL/min` bar, 0-1000 span |
| `irrig_pressure` | mmHg (kPa with `units.pressure=kpa`) | `Pressure` bar, 0-150 span |
| `irrig_in` | mL | `In mL` bar, 0-30000 span |
| `irrig_out` | mL | `Out mL` bar, 0-30000 span |
| `irrig_deficit` | mL | `Fluid deficit`, a large numeric beside NIBP |

The spans are display ranges, not limits. `irrig_deficit` is a signal of its
own: the screen shows what the source reports and does not compute in minus
out itself. No deficit threshold is shown or alarmed; one would be a clinical
limit and needs sign-off.

In the demos the simulator supplies the values, and they are demonstration
numbers: flow and pressure rise during the working phase of each script, the
volumes climb over the 2-minute loop (and start again with it), and the
deficit is the scripted in minus out. Outside the demo an operator-connected
sensor can publish all five (they are plain numerics), marked
`UNVERIFIED SOURCE`; without a source they show `---`.

To make room, HR, SpO2, NIBP and the deficit are now a 2 x 2 grid on these
four screens.

## 2c. Operation controller and surgical checklist

`monitor or_controller demo` is an intraoperative control screen: HR, SpO2,
NIBP and EtCO2, a **blood-loss tally** (mL) with a 0-1000 mL bar, urine
output, the fluid infusion, an **equipment table** (patient monitor,
ventilator, electrosurgery, suction canister, cell saver, warmer, tourniquet,
infusion pump, scope tower), a case timer and a tourniquet timer, case event
buttons (`Time-out`, `Incision`, `Tourniquet` - which starts the tourniquet
timer -, `Counts`, `Blood`, `Closure`) and an `Export` button that writes the audited anesthesia record
(`/var/medical/records`, the blood-loss column and the logged events included).

What is simulated and what is not:

- The blood loss, vitals and events follow a scripted 60-second loop. The
  equipment table is a fixed list: it shows how a connected, standby, missing
  (`Not connected`) and failed (`NO SIGNAL`) device look, it does not read any
  device. Real equipment (suction weighing, cell saver, tourniquet, pumps) needs
  device adapters that do not exist yet; they would feed the same signals.
- **Blood loss has no alarm limit.** An allowable blood loss depends on the
  patient and is a clinical value; the catalog is fully signed off and an
  invented limit would not be, so the number is shown and trended only.
  Adding a limit is a sign-off decision (section 10).
- The equipment table is not part of the exported record.

`monitor or_checklist` opens a surgical safety checklist adapted from the three
WHO phases (sign in, time out, sign out) with sponge, needle and instrument
counts and notes (labels are short on purpose: a three-column form fits about
22 characters per item). Save appends the record to `/var/medical/or_checklist.txt`.
It is documentation support, not a substitute for the team's own checklist
procedure.

## 3. Simulator and beds

```
vitals sim start <scenario> [bed=N]     # N = 0..8; 0 (default) is the local bed
vitals sim stop [bed=N]
vitals status                           # running beds and scenarios
vitals show <id>                        # e.g. "hr 72 bpm ok sim" (sim, sensor or device = the source)
vitals event <label> [bed=N]            # timestamped marker, 1-24 printable characters
```

Scenarios live in `/etc/agentic/medical/scenarios`: `normal`, `demo` (a
3-minute loop through desaturation, hypotension and a lead-off),
`desaturation`, `hypotension`, `lead_off`, `induction_case` (scripted
Induction/Intubation/Incision events), `icu`, `ward`, `vent`, `neuro`,
`sleep`, `nicu`, `ecmo`, `crrt`, `ctg`, `home`.

Beds 1-8 are separate simulated patients (labels only, no patient identity).
A document binds to bed N with a `bedN.` prefix on a signal name
(`bed2.hr`); no prefix means the local bed. A bed with no running scenario
shows `NO SIGNAL`. `central_station` and `case_board` show beds 1-4; their
demo starts those beds and stops only the ones it started.

Trends keep 24 hours of history (one sample every 5 s) in RAM per running
bed. History is not saved across a reboot.

## 4. Changing a screen

Add the changes after the template name, separated by commas:

```
monitor anesthesia_or add cvp, drop bis, bigger spo2
```

The console reports each change: `monitor: applied …`, `monitor: refused …`,
`monitor: note …`. Words it does not understand are listed as notes and
ignored; it never guesses. Verbs: `add`/`with`/`include`/`show`, `remove`/
`drop`/`without`/`hide`, `bigger`, `smaller`. Signal names and common
synonyms (`ecg`, `heart rate`, `art line`, `cuff`, `sat`, ...) come from
`/etc/agentic/medical/edit_lexicon.json`. Ambiguous words use a documented
default (`bp` and `pressure` mean `nibp`) and say so.

You can also describe a screen and let the device pick the template:

```
monitor recovery room            # prints "monitor: chose pacu (score)"
monitor last                     # reopen the last screen shown
monitor save mymon               # keep it as /var/medical/presets/mymon.{nxui,json}
monitor mymon                    # open your saved screen
```

If no template matches, `monitor: no preset matches` is printed. Sentences
that are not about monitoring (`monitor the cpu load`) still go to chat.
Saving is audited and refuses a built-in name or an invalid name
(lower-case letters, digits, `_`, at most 24 characters).

Free-form requests typed as `gui anesthesia monitor without bis` use the same
pipeline, but need a loaded AI model; without one the device refuses
free-form synthesis and you should use `monitor <words>` instead. When no
template fits, the model may compose a new screen from the same components.
Model routing has been checked on the host only, not yet on the board.

## 5. What the device refuses

Every screen, however it was made (hand-written, changed, saved, or composed
by the model), is checked when it is opened. It cannot be opened if it:

| Code | Meaning |
|---|---|
| `unknown-signal` | binds a signal that is not in the catalog |
| `kind-mismatch` | uses the wrong widget for that kind of data |
| `limit-widened` | sets an alarm limit wider than the catalog (limits may only be tightened) |
| `bad-limit` | has a limit that is not a plain number |
| `alarm-bar-missing` | shows limited readings without an alarm bar |
| `required-missing` | drops a reading the template requires |
| `layout-overflow` | does not fit above the footer |
| `no-catalog` | the signal catalog could not be loaded |

Asking to remove a required reading prints
`monitor: note spo2: required on this preset, kept` and the screen opens
unchanged. The footer ("NOT FOR PRIMARY MONITORING", plus `DEMO` and
`SIMULATED` when they apply) is drawn by the device and cannot be removed
from a document. The alarm bar is visual only: no sound, no latching, no
acknowledge.

## 6. Reading the screen

- Every number shows its unit; a value outside its limit also shows the limit
  as text (`SpO2 87 < 92`), not only a colour.
- A derived value (for example CPP) is labelled as derived, and HR from the
  ECG is labelled differently from pulse rate from the pulse oximeter.
- Trend lines break at gaps; a gap is never drawn as zero.
- Screens fill the whole height above the footer: on a taller display the waves, tiles and trends grow in proportion (large numbers are drawn larger too), so one template looks right at 1280x800 and at 1080p.
- A monitoring screen is drawn on pure black whatever the desktop theme
  (`monitor_surface_color`); body text keeps a WCAG 2.x contrast ratio of at
  least 7:1 on it, and the colour tokens at least 4.5:1. No standard fixes the
  background colour: IEC 60601-1-8 covers alarm colours and timing (red high,
  yellow medium, cyan low is the standard's own suggestion), and there is no
  agreed ECG/SpO2 trace colour scheme (APSF), so colour is never the only cue.
- Out-of-range values come from the catalog limits (clinically signed off,
  see the note at the top; a signal marked `placeholder` is not).

## 7. Anesthesia record export

```
vitals export [bed=N] <case>      # writes /var/medical/records/<case>.txt
```

The `anesthesia_record` template has an Export button that does the same for
the local bed. The case name uses lower-case letters, digits and `_` (at most
24 characters) and **must not identify the patient**. An existing file is
never overwritten. The first line of the file is
`NOT FOR PRIMARY MONITORING - SIMULATED - exported …` (it says `DEVICE` only
if every sample came from a real device, which does not happen yet). The
file holds interval rows of the trended readings (`---` for gaps) and the
event list, and no patient identity.

Every export writes a chained audit row (`medical/records`); a refused export
(ACL deny, file exists, write failure) writes a failure row. A second log row
`medical.record.export` carries the folder, the size and the full SHA-256 of the
content, not the name you gave the file; see it with `log show event`. To find
the row of a file, compare the SHA-256 of a copy. Writes follow the operator file ACL
(`fs acl check /var/medical/records/x.txt`).

## 7a. Settings (units, display, limits)

Per-device options for the screens. Only the console and the settings window
can change them; a template, a saved screen or the AI cannot.

```
medical config show                  # every setting, its value, "(default)" or "(tightened)"
medical config set <key> <value>
medical config reset [<key>]         # one setting, or all
monitor settings                     # the same, as a window (Save, Reset limit, Quit)
```

| Key | Values | Meaning |
|---|---|---|
| `units.pressure` | `mmhg` (default), `kpa` | blood and other pressures |
| `units.co2` | `mmhg`, `kpa` | EtCO₂ and the capnogram |
| `units.temperature` | `c`, `f` | |
| `units.glucose` | `mgdl`, `mmol` | |
| `display.ecg_speed` | `25` (default), `50` | `25` keeps each template's own speed; `50` forces 50 mm/s on ECG leads |
| `display.trend_window` | `15m` `1h` (default) `4h` `8h` `24h` | for trends whose template gives no window |
| `display.text` | `normal`, `large` | `large` uses the large value size everywhere |
| `display.contrast` | `normal`, `high` | the clinical colours at full brightness |
| `sim.scenario` | a scenario name | used by `vitals sim start` with no name |
| `demo.scenario` | a scenario name or empty | replaces the template's demo scenario |
| `limit.<signal>[.<part>].lo` / `.hi` | a number, one decimal | tighten an alarm limit |

- **Units change only what is shown.** Stored values, alarm decisions, limits
  and templates stay in mmHg, °C and mg/dL, so switching units can never move
  an alarm. A converted number shows one decimal and names its unit (alarm
  text, bed tiles, the table's unit line, exported records); the display is
  rounded, so a limit may differ from the real one in the last digit (a CVP
  limit of 5 mmHg shows as 0.7 kPa).
- **Limits are entered in the catalog's units** (mmHg, bpm, %, °C) and can only
  be **tightened**: `limit.spo2.lo 92` is accepted, `limit.spo2.lo 80` is
  refused (`would-widen`). Group signals take a part:
  `limit.nibp.map.lo 70`. The low bound must stay below the high bound, and a
  signal with no catalog limit on that side has nothing to tighten
  (`no-limit`).
- **Settings apply the next time a screen is opened.** A window that is open
  keeps what it started with.
- **Who may change them:** the local console, or a session holding the
  `ModifyConfig` permission. Every change is audited (`medical/settings`) and
  logged with `old->new`; a refused change changes nothing. The settings
  window saves all changed fields at once or none, and reports the reason in
  its status line. Refusals (including a missing permission) are audited too,
  naming the refused key. The window opens only from the built-in preset,
  unedited: a user preset claiming the settings family is refused.
- **Where they live:** `/etc/agentic/medical/settings.conf`, written by the
  device. A hand-edited file goes through the same checks when it loads:
  anything invalid, including a widening limit, is ignored. Like all runtime
  configuration it is lost on reboot with the default per-boot filesystem key;
  `fs_key_persistence_strategy: provisioned-hmac` keeps it (`HANDBOOK.md`,
  Configuration).

## 8. Forms

Forms append what you type to a file under `/var/medical/` (for example
`patient_checkin` appends to `/var/medical/checkin.txt`). They collect patient
data, so treat the files as PHI. The default ACL makes `/var` writable. With
the default per-boot random filesystem key the files are gone after a reboot;
keep them across reboots only with `fs_key_persistence_strategy:
provisioned-hmac` (`HANDBOOK.md`, Configuration and Per-device provisioning).

## 9. Files on the device

| Path | Content |
|---|---|
| `/etc/agentic/medical/signals.json` | signal catalog (units, colours, limits) |
| `/etc/agentic/medical/scenarios/` | simulator scenarios |
| `/etc/agentic/medical/presets/` | built-in templates (`.nxui` + `.json`) |
| `/etc/agentic/medical/edit_lexicon.json` | words used by `monitor <preset> <changes>` |
| `/etc/agentic/medical/units.json` | display-unit conversion table |
| `/etc/agentic/medical/settings_schema.json` | the list of settings and their allowed values |
| `/etc/agentic/medical/settings.conf` | this device's settings (written by `medical config` / the settings window) |
| `/var/medical/presets/` | your saved screens |
| `/var/medical/records/` | exported records |

## 10. Adding or changing templates (developers)

Templates, scenarios, the catalog and the lexicon are data under
`.agents/nexusai/medical/`; the kernel parses and checks them but authors
none of it.

1. Edit or add the file. A template is `<name>.nxui` plus `<name>.json` with
   `summary`, `keywords`, `family` (`monitoring`, `ultrasound`, `form`, `settings`) and
   `required` (readings that may never be removed); names are at most 24
   characters. Optional `demo_scenario` and `demo_beds` drive `demo`.
2. Check it: `make lint-agentic`, then `python3 tools/nxui_check.py <file>`
   for a single document.
3. Run `make test-medical-gui` (QEMU) and, for the widget set, `make test-nxui`.
4. **Re-bake the KV seed** with `make gen-kv-seed-mac` (about 25 minutes). Any
   change under `.agents/nexusai/` changes the seed digest, and the board
   image build refuses a stale seed.

Display units live in `units.json` (integer factors; a signal opts in with a
`quantity` tag in `signals.json`) and the list of settings in
`settings_schema.json`; a test keeps the settings window's widgets in step
with that list.

New widgets are added in `src/kernel/ui_markup.rs` (parser), `ui_layout.rs`
(size), `ui_engine.rs` (drawing) and `medical_policy.rs` (which signal kinds
a widget accepts), with the Python mirror `tools/nxui_check.py` kept in step.
Design and plans: `docs/superpowers/specs/2026-11-04-medical-gui-templates-design.md`.

## 11. Known limits of this release

- Simulated data by default. An operator-connected NXSS sensor can feed the
  numerics as an `UNVERIFIED SOURCE` that never alarms (QEMU-tested with an
  emulated sensor, board-unverified). No probe, monitor or HDMI source feeds
  the screens. Before any real source is used clinically, the IEC 62304 safety class,
  the ISO 14971 hazard entries and the intended-use statement must be decided.
- Alarm limits and required readings were signed off 2026-11-06 (Okyaz
  Eminaga, MD) as written. A new signal starts as a `placeholder` until it is
  reviewed; a reviewed limit is only accepted under the catalog's `signoff`
  record. The sign-off is not regulatory clearance: the IEC 62304 / ISO 14971
  package is still to do.
- Not tested on the board; the frame budget for several live waveforms there
  is unmeasured.
- Not built yet: `textview`, `body_map` and `averaged_wave`. The `video`
  widget has a live pane since 2026-12-10 (`src=live`, the frame the
  detection service analysed; `docs/gui/nxui.md`), QEMU-tested and
  board-untested; the medical templates do not use it.

## 12. Troubleshooting

| You see | Cause |
|---|---|
| `---` and `NO SIGNAL` everywhere | no simulator is running for that bed: `vitals sim start <scenario> [bed=N]` |
| `monitor: no such preset <name>` | check the name against section 1, or `monitor save` first |
| `monitor: catalog: not loaded` | the medical data did not load; check `/etc/agentic/medical/` |
| `monitor: refused …` or a code from section 5 | the change was rejected; the message names the reason |
| `medical config: would-widen` | limits can only be tightened; use a value inside the catalog limit |
| `medical config: denied` | changing settings needs `ModifyConfig` (the local console always has it) |
| settings window says `denied` on Save | it was not opened with `monitor settings` from a console that may change settings |
| `vitals: export: write denied by fs acl` | `/var/medical/records` is not writable under the ACL |
| `vitals: export: …already exists` | pick another case name; nothing is overwritten |

## For agents

The on-device agent reaches these screens through data under
`.agents/nexusai/`, the same way as every other tool:

| Tool | Command | Tier |
|---|---|---|
| `vitals_status`, `vitals_show <id>` | `vitals status`, `vitals show <id>` | advisory |
| `monitor_list` | `monitor list` | advisory |
| `medical_config_show` | `medical config show` | advisory |
| `monitor_open <preset> [changes]` | `monitor <preset> …` | staged |
| `vitals_sim start <scenario>` / `stop` | `vitals sim …` | staged |
| `vitals_export <case>` | `vitals export <case>` | staged |

Everyday words work, typed as a command, as chat or by the model
(2026-12-22): "start the icu patient simulator", "what is the heart rate of
the patient right now", "stop the patient simulator". The words are the lists
in `.agents/nexusai/medical/edit_lexicon.json` (`signals`, `arg_words`,
`start_words`, `stop_words`, `sim_words`, `live_words`, `screen_words`). A
request is understood whole or not at all: "the normal heart rate", "heart
rate of bed 2" and "start the patient monitor" are not turned into a vitals
command, and a refusal lists the valid names. Chat takes this route without a
model, one step after the other, through the same autonomy tiers. Every value
`vitals show` prints ends with its source (`sim`, `sensor`, `device`).

The skill `medical-monitor` tells the planner how to combine them. Chat GUI
requests ("anesthesia monitor with cvp") also reach `monitor` through the GUI
gate.

**Settings are human-only.** `medical config set|reset` and the settings window
(`monitor settings`) are refused for any agent-origin command, at every
autonomy level (the access table is `medical_route::agent_access`, pinned by
host tests). An alarm limit or unit changed by an AI is a clinical-safety
action the sign-off does not cover; an agent may only read the settings.
