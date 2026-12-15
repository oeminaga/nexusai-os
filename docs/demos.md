# Demos

Everything on the device that you can run to see it working. All demo data is
synthetic. Close a window with ESC. Operator overview: `HANDBOOK.md`.

## 1. Medical screens (`monitor <name> demo`)

`monitor <name> demo` opens the screen and runs its own simulated scenario
while it is open; ESC closes it and stops the simulator. All screens are a
secondary display, labelled DEMO and SIMULATED (guide: `docs/medical-gui.md`).

| Command | Scenario | What you see |
|---|---|---|
| `monitor anesthesia_or demo` (also `pacu`, `physio_monitor`, `transport`) | `demo` | 3-minute loop: SpO2 dips and recovers, blood pressure drops and recovers, ECG leads come off |
| `monitor induction demo` (also `anesthesia_record`) | `induction_case` | Induction, Intubation and Incision events; `export` writes the record |
| `monitor or_controller demo` | `or_controller` | Operating room: blood loss climbing past 500 mL, vitals reacting, equipment status (one device with no signal), case and tourniquet timers, case events, record export |
| `monitor gastroscopy demo` | `gastroscopy` | Gastroscopy (EGD): oesophagus, stomach with a gastric ulcer and antral polyp, pylorus, duodenum; AI-style overlay (scripted) |
| `monitor colonoscopy demo` | `colonoscopy` | Colonoscopy: rectum to caecum with a diverticulum and a polyp; AI-style overlay (scripted) |
| `monitor urethrocystoscopy demo` | `urethrocystoscopy` | Urethrocystoscopy: urethra, bladder survey, ureteric orifice, papillary tumour; AI-style overlay (scripted) |
| `monitor turbt demo` | `turbt` | TURBT: papillary tumour resected with a loop, then the resection bed and a haemostasis check; AI-style overlay (scripted); electrosurgery panel in monopolar mode (glycine, return pad) |
| `monitor turp demo` | `turp` | TURP: prostatic urethra, two lateral lobes, verumontanum, resection with a loop, resection bed; AI-style overlay (scripted); electrosurgery panel in bipolar mode (saline) |
| `monitor endoscopy_gi demo` | `endoscopy_gi` | Synthetic GI scope video, polyp and erosion, AI-style overlay (scripted), sedation vitals |
| `monitor uro_endoscopy demo` | `uro_endoscopy` | Synthetic cystoscopy video, ureteric orifice, papillary lesion, stone, AI-style overlay (scripted) |
| `monitor central_station demo` (also `case_board`) | `ward` | four beds at once, worst alarm per tile |
| `monitor icu_bedside demo` (also `blood_gas`, `lab_results`) | `icu` | ICU patient: arterial and central pressures, urine output, two infusions |
| `monitor us_live demo` (also `us_doppler`, `us_measure`, `us_procedure`, `us_review`, `video_view`, `endoscopy_view`, `wound_photo`) | `icu` | ICU vitals with a synthetic ultrasound or video image |
| `monitor cardiac_support demo` (also `twelve_lead_view`) | `normal` | steady normal values; good for checking layout |
| `monitor vent_monitor demo` | `vent` | ventilator pressures, volumes, mode |
| `monitor neuro_monitor demo` (also `eeg_dsa`, `ionm`) | `neuro` | intracranial and cerebral perfusion pressure, EEG indices |
| `monitor nicu_monitor demo` | `nicu` | incubator temperature, humidity, O2 |
| `monitor ctg_monitor demo` | `ctg` | fetal heart rate and contractions |
| `monitor sleep_monitor demo` | `sleep` | sleep stage, posture |
| `monitor ecmo_monitor demo` | `ecmo` | ECMO flow, rpm, pressures |
| `monitor crrt_monitor demo` | `crrt` | renal replacement pressures and fluid balance |
| `monitor home_monitor demo` (also `cgm_dashboard`) | `home` | home readings, glucose |

More screens, grouped by the scenario their demo runs (`ward_overview` shows eight beds):

| Command | Scenario | What you see |
|---|---|---|
| `monitor crrt_trends demo` | `crrt` | added 2026-11-27 |
| `monitor labor_overview demo` | `ctg` | added 2026-11-27 |
| `monitor capnography demo` (also `depth_anesthesia`, `resus_board`, `sedation_monitor`) | `demo` | added 2026-11-27 |
| `monitor ecmo_trends demo` | `ecmo` | added 2026-11-27 |
| `monitor scope_review demo` | `endoscopy_gi` | added 2026-11-27 |
| `monitor fluid_monitor demo` (also `hemodynamics`, `infusion_board`, `photo_review`, `us_dual`, `us_ellipse`, `us_mmode`, `us_vitals`, `video_vitals`) | `icu` | added 2026-11-27 |
| `monitor eeg_montage demo` | `neuro` | added 2026-11-27 |
| `monitor nicu_transport demo` | `nicu` | added 2026-11-27 |
| `monitor ecg_six_lead demo` (also `pulse_oximetry`, `rhythm_monitor`, `stepdown_monitor`, `temperature_monitor`) | `normal` | added 2026-11-27 |
| `monitor vent_loops demo` (also `weaning_trial`) | `vent` | added 2026-11-27 |
| `monitor bp_monitor demo` (also `triage_monitor`, `ward_overview`, `ward_round`) | `ward` | added 2026-11-27 |

`monitor list` shows every template (100). Forms (`or_checklist`, `patient_checkin`,
and the other clinical forms) open by name without a demo: `monitor or_checklist`.

## 2. Graphics and media

| Command | What you see |
|---|---|
| `gui demo` | classic desktop demo scene |
| `gui widgets` | Widget Studio dashboard (every widget, tabs, dialogs) |
| `video demo` | plays the built-in test clip |
| `vga 3d-demo [frames] [fps]` | software 3D cube |
| `vga gl-demo [frames]` | OpenGL ES demo |
| `barcode <qr\|code128\|ean13\|upca\|datamatrix> <text>` | a barcode on the display |

## 3. GUI templates (ask for them in words)

Type a request such as `write a gui confirm dialog` and one of 26 built-in
templates opens: confirm dialog, alert box, clock, counter, progress bar,
status board, menu dashboard, settings toggles, echo panel, system info, list
viewer, stopwatch, text logger, form, text editor, calculator, badge, checklist,
countdown, poll, selector (drop-down), keypad, 3D viewer, 3D form, barcode
scanner (camera), vision overlay (live video with detection layers). They are
NXUI data files in `assets/gui_templates/`; see `docs/gui/nxui.md`.

## 4. AI and agents

| Command | What it does |
|---|---|
| `ai nxgraph selftest` | NPU graph backend self-test |
| `ai nxgraph run <path>` | run a compiled NXGraph model |
| `ai cgraph selftest` | compute-graph self-test |
| `agents demo` | agent runtime demo |
| `llm infer <prompt>` | ask the loaded local model (needs a model pack) |

## 5. Apps

| Command | What it does |
|---|---|
| `app list`, `app run hello` | sandboxed Wasm example app (`examples/nxapps/hello`) |

## 6. Python demo scripts

Run from the Python console. Details: `docs/python_api/examples_demos.md`.

| Script | Run |
|---|---|
| theme and desktop customization | `import demo_gui_customization; demo_gui_customization.run_demo()` |
| medical protocol builders | `import demo_medical_protocols` |
| native RAG round trip | `import demo_native_rag; demo_native_rag.run_demo()` |
| media player with transport controls | `import demo_video_interactive; demo_video_interactive.run_demo()` |
| Widget Studio | `gui widgets` |
