# Medical GUI — Phase 2b (AI customise / create) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A clinician can ask for a monitoring screen in words and get one. Typing `monitor anesthesia_or add cvp, drop bis, ECG lead V5, bigger SpO2`, or asking the on-device AI "anesthesia monitor with CVP and no BIS", opens a customised and policy-checked preset. A request that no preset covers gets a new screen composed from the same components. A result can be saved as the operator's own preset, and the save is audited.

**Architecture:** customise is an edit-op list that a pure, deterministic applier (`medical_edit.rs`) runs on a preset document (spec §7). The op list comes from one of two places:
- (a) A pure, data-driven phrase parser (`medical_intent.rs` + `.agents/nexusai/medical/edit_lexicon.json`). It works with no model.
- (b) The on-device gate. `gate_gui` gets ONE new template answer, `monitor`, with params `preset` + `changes`. The model only extracts intent and the deterministic parser turns `changes` into ops. This reuses the existing cached `gate-gui` KV prefix, so no new KV arm is needed; the raw KV region is full (380 of 384 MiB used).

Preset choice is a pure BM25 over preset manifests (`medical_route.rs`). Creation uses the existing NXUI-first model path: its prompt data gains the medical widgets and the catalog signal ids, and `ui_engine::load` already refuses a monitoring document that fails the policy. Saves go to `/var/medical/presets/` with an audit row.

**Tech Stack:** Rust `no_std` + `alloc`, `json_lite`, host tests, Python packer, QEMU harness.

**Spec:** `docs/superpowers/specs/2026-11-04-medical-gui-templates-design.md` §6 (AI customisation and creation) and §7 (edit ops, family-first routing). Phase 2a (`docs/superpowers/plans/2026-11-04-medical-gui-phase2a-monitoring.md`) must be merged first. This plan consumes its widgets and presets.

## Global Constraints

- All phase-1/2a Global Constraints hold (data not literals, real-module host tests, policy is the gate, partial redraw, footer, placeholders, parity, SP1 lock rule, commit own hunks, KV-seed rebake note).
- **No new KV arm, no change to `kv_raw_region` slots.** The only gate change is one new template line plus at most 2 examples in `gate_gui.md`. Everything else in the gate prompt stays byte-identical.
- Ops never weaken safety. Every edited or created document goes through `ui_markup::parse` → `medical_policy::check` (with the source preset's `required` for customise, `[]` for create) → `ui_layout` overflow refusal. A refused op is reported with its reason; it is never applied silently.
- Op grammar (one op per line, max 12 ops, each line ≤ 120 B):
  - `add <widget> <src> [after <id>|before <id>|in <id>] [<attr>=<value>…]`
  - `remove <id>`
  - `set <id> <attr>=<value>`
  - `move <id> top|bottom|before <id>|after <id>`
  - `size <id> s|m|l`

  `<widget>` ∈ the medical kinds. Attributes are validated by the parser after the edit, not by the op parser.
- Default placement for `add`:
  - a `wave` goes after the last `wave` in the document
  - a `vital` / `vital_group` / `trend` goes after the last node of the same kind
  - if there is none, before the first container's end
- Saves: `/var/medical/presets/<name>.nxui` + `<name>.json`. `<name>` passes `valid_name` and must not shadow a builtin preset name. Writes check `fs_acl::write_allowed`. Every save writes `audit_log(0, AuditAction::ConfigChange, "medical/presets", AuditResult::Success, sha256-prefix)`. No PHI is in a preset.
- The lexicon, the gate wording and the prompt additions are data under `.agents/nexusai/`. Rust only parses and applies them.

## Review Focus

1. **Op targets an id the preset doesn't have** (`remove cvp` on pacu): the op is refused with `no-such-id cvp`, the other ops still apply, and the result is still policy-checked. → Task 2 test `unknown_target_refused_others_applied`.
2. **Removing a required reading** (`remove spo2` on anesthesia_or): the policy refuses the result, and the console prints the code and the dropped op. It never opens a window without SpO₂. → Task 5 test `customise_refuses_required_removal` (pure pipeline fn).
3. **The phrase parser and an ambiguous word** ("pressure" = abp, nibp, cvp or pap): it picks the catalog's lexicon default and says which one, and never adds several. → Task 3 test `ambiguous_term_uses_lexicon_default`.
4. **Saving over a builtin name or with traversal** (`monitor save anesthesia_or`, `monitor save ../x`): refused. → Task 6 test `save_name_rules`.
5. **The gate hallucinating a preset name** (`"preset":"cardiac_icu"`): BM25 on the task text decides instead, and the gate's invalid name is ignored. → Task 7 test `gate_unknown_preset_falls_back_to_route`.

---

## File Structure

| File | Responsibility |
|---|---|
| `src/kernel/ui_markup.rs` | + `pub fn render(doc: &Doc) -> String` (canonical source, round-trips) |
| `src/kernel/medical_edit.rs` | Pure: op grammar parse + apply on `Doc` |
| `src/kernel/medical_intent.rs` | Pure: words → ops using the lexicon |
| `src/kernel/medical_route.rs` | Pure: BM25 over preset manifests |
| `src/kernel/medical_pipeline.rs` | Pure: route → load preset text → ops → apply → render → parse → policy → layout; returns doc text + report |
| `src/kernel/cli.rs` | `monitor` grammar extensions, `monitor save`, gate `monitor` route branch |
| `src/kernel/gui_templates.rs` | `TemplateId::Monitor` (slots `preset`, `changes`) routed to the medical pipeline, not rendered as Python |
| `.agents/nexusai/medical/edit_lexicon.json` | Synonyms → signal ids / widgets, verbs → op kinds, defaults |
| `.agents/nexusai/prompts/synthesis/{gate_gui,gui_templates,gui_api}.md` | One template line + ≤2 examples; NXUI medical widget reference for creation |
| `tools/build_agentic_bundle.py`, `tools/agentic_schema.json` | Validate the lexicon |
| `tests/medical_gui_tests.rs`, `tests/kernel_unit_tests.rs` (gate catalog drift test), `tests/python/…` | Tests |
| `tools/qemu_harness/scenarios/medical_monitor.py` | QEMU additions |

---

### Task 1: Canonical NXUI renderer — `ui_markup::render`

**Files:** `src/kernel/ui_markup.rs`, `tests/nxui_tests.rs`.

**Interfaces:** `pub fn render(doc: &Doc) -> String`. It emits 2-space indentation by depth and the line order `type #id "text" attrs…` (attributes in stored order). It quotes values that are not WORD tokens, escapes `\"`/`\\`, and writes `#id` only when the source had an explicit id. Requires `Node` to keep an `explicit_id: bool` flag; add it at parse time.

- [ ] **Step 1: Failing tests:**
  - `render_round_trips_every_valid_fixture`: for every `tests/fixtures/nxui/valid/*.nxui`, `parse(render(parse(src)))` equals `parse(src)` node for node (kind, id, text, attrs, depth).
  - `render_round_trips_shipped_presets`: the same for every `.agents/nexusai/medical/presets/*.nxui`.
  - `render_quotes_and_escapes`.
- [ ] **Step 2–4:** run → FAIL; implement; run → PASS.
- [ ] **Step 5: Commit** `feat(nxui): canonical renderer, round-trips every fixture and preset`.

### Task 2: Edit ops — `medical_edit.rs`

**Files:** create `src/kernel/medical_edit.rs`; `src/kernel/mod.rs`; `tests/medical_gui_tests.rs`.

**Interfaces:**
```rust
pub enum Place { After(String), Before(String), In(String), Top, Bottom, Default }
pub enum Op { Add { widget: String, src: String, place: Place, attrs: Vec<(String,String)> },
              Remove { id: String }, Set { id: String, key: String, value: String },
              Move { id: String, place: Place }, Size { id: String, size: String } }
pub struct OpError { pub op: usize, pub code: &'static str, pub detail: String }
pub fn parse_ops(text: &str) -> (Vec<Op>, Vec<OpError>);            // bad lines → OpError, others kept
pub fn apply(doc: &mut Doc, ops: &[Op]) -> Vec<OpError>;           // applies in order; a failing op is skipped
pub fn op_text(op: &Op) -> String;                                  // canonical one-line form, for reports
```
Codes:
- `bad-op`: unknown verb or grammar
- `too-many-ops`: more than 12 ops
- `no-such-id`
- `bad-widget`: not a medical kind
- `duplicate-id`: an add whose slug collides with an existing id
- `bad-place`: a `before`/`after`/`in` target missing, or `in` on a non-container

`apply` keeps pre-order and depth consistent, so `render` works.

- [ ] **Step 1: Failing tests:**
  - `parse_ops_grammar` (each verb, placements, attrs, quoted values; bad lines reported with their index)
  - `add_wave_default_after_last_wave`
  - `add_vital_after_last_vital`
  - `remove_and_set_and_size`
  - `move_top_bottom_before_after`
  - `unknown_target_refused_others_applied`
  - `duplicate_add_refused`
  - `too_many_ops`
  - `apply_then_render_parses`
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): deterministic edit-op parser and applier`.

### Task 3: Words → ops — `medical_intent.rs` + lexicon

**Files:** create `src/kernel/medical_intent.rs`, `.agents/nexusai/medical/edit_lexicon.json`; packer + schema; tests.

**Interfaces:**
- Lexicon JSON:
  ```json
  {"version":1,
   "signals":{"cvp":["cvp","central venous","central venous pressure"],"bis":["bis","depth of anesthesia"],"abp":["arterial line","art line","abp","invasive bp"],"nibp":["nibp","cuff","blood pressure"],"spo2":["spo2","sat","saturation","oxygen"],"ecg_ii":["ecg","ekg"],"etco2":["etco2","co2","capno","capnography"], "...": []},
   "ambiguous":{"pressure":"nibp","bp":"nibp"},
   "verbs":{"add":["add","with","include","show","plus"],"remove":["remove","drop","without","no","hide"],"bigger":["bigger","larger","big"],"smaller":["smaller","small"],"top":["at the top","first"]},
   "wave_for":{"cvp":"cvp_wave","abp":"abp_wave","spo2":"pleth","etco2":"co2_wave","rr":"resp_wave"},
   "lead_words":["lead"]}
  ```
  Every signal id must exist in signals.json (packer + Rust check). Phase 2a adds `cvp`/`cvp_wave` only if 2a added them. Otherwise this task adds `cvp` (numeric, mmHg, limits 2–12 med, placeholder) and `cvp_wave` (wave 100 Hz, range [0,40], colour `cvp`) to signals.json.
- Pure API:
  ```rust
  pub struct Lexicon { … }
  impl Lexicon { pub fn parse(json: &[u8], cat: &Catalog) -> Result<Lexicon, CatalogError>; }
  pub struct Intent { pub ops: Vec<Op>, pub notes: Vec<String> }  // notes e.g. "pressure → nibp"
  pub fn intent_ops(text: &str, lex: &Lexicon, doc: &Doc, cat: &Catalog) -> Intent;
  ```
- Rules:
  - Split on `,` / `;` / ` and `. For each clause: a verb plus the longest signal synonym → op.
  - For `add` of a signal: add its wave (`wave_for`) when the document has waves, plus a `vital`/`vital_group` (by catalog kind).
  - For `remove` of a signal: remove every widget bound to it.
  - `lead V5` / `lead II` on ECG: `set ecg_ii src=ecg_v5` style (src change on the first ECG wave).
  - `bigger X`: `size X l`.
  - Words matching nothing become a note `ignored: "<clause>"`, never a guess.

- [ ] **Step 1: Failing tests:**
  - `intent_add_cvp_drop_bis_lead_v5_bigger_spo2`: the exact op list on anesthesia_or.
  - `ambiguous_term_uses_lexicon_default`
  - `unknown_words_become_notes`
  - `remove_signal_removes_all_bound_widgets`
  - `lexicon_rejects_unknown_signal`
  - Packer: `test_medical_lexicon_validated`
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): words-to-ops with a data lexicon` (note the KV seed rebake).

### Task 4: Preset routing — `medical_route.rs`

**Files:** create `src/kernel/medical_route.rs`; tests.

**Interfaces:**
```rust
pub struct PresetDoc { pub id: String, pub text: String }          // summary + keywords + id words
pub struct Router { … }
impl Router { pub fn new(presets: &[PresetDoc]) -> Router;
              pub fn best(&self, request: &str) -> Option<(String, f32)>;   // None below min score
              pub fn top(&self, request: &str, k: usize) -> Vec<(String, f32)>; }
```
- BM25 (k1 1.2, b 0.75) over lower-cased word tokens; tokenisation reuses `agent_router::tokenize` with no stopwords from data.
- Minimum score: the preset must share ≥ 1 non-generic token. Generic tokens (`monitor`, `screen`, `gui`, `display`, `show`) come from the lexicon under `"generic"`.

- [ ] **Step 1: Failing tests** (against the shipped manifests read via `include_str!`):
  - "anesthesia monitor" → anesthesia_or
  - "ICU bedside with infusions" → icu_bedside
  - "watch four beds" → central_station
  - "recovery room" → pacu
  - "EEG and skin conductance" → physio_monitor
  - "monitor" alone → None
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): BM25 preset routing over manifests`.

### Task 5: Pipeline — `medical_pipeline.rs`

**Files:** create `src/kernel/medical_pipeline.rs`; tests.

**Interfaces:**
```rust
pub struct Outcome { pub preset: String, pub doc_src: String, pub applied: Vec<String>, pub refused: Vec<String>, pub notes: Vec<String> }
pub enum PipelineError { NoPreset, Parse(String), Policy(String), Overflow }
pub fn customise(preset_id: &str, preset_src: &str, required: &[&str], ops: &[Op],
                 cat: &Catalog, screen: (i32, i32)) -> Result<Outcome, PipelineError>;
```
Steps:
1. Parse the preset.
2. Apply the ops.
3. Render.
4. Re-parse.
5. Run `medical_policy::check(required)`.
6. Lay out at `screen`, then refuse on overflow via the same `monitoring_gate` decision as `ui_engine::load`, reusing that fn and not copying it.

On a policy failure, retry once without the ops whose targets the policy names (e.g. a removed required id), and report them as refused. If it still fails, return Err.

- [ ] **Step 1: Failing tests:**
  - `customise_applies_and_reports`
  - `customise_refuses_required_removal` (`remove spo2` on anesthesia_or: Outcome without that op, `refused` names it, the result still has spo2)
  - `customise_overflow_refused` (add 6 waves to anesthesia_or → Overflow)
  - `customise_widened_limit_refused` (`set spo2 lo=80` → refused)
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): customise pipeline with policy-led op refusal`.

### Task 6: Console — `monitor` words, `monitor save`, `monitor last`

**Files:** `src/kernel/cli.rs`, `src/kernel/vitals.rs` (remember the last shown doc + preset), `src/kernel/medical_pipeline.rs` (pure `save_name_ok`), tests.

**Interfaces / behaviour:**
- `monitor <preset> [demo] [<changes…>]`: when words follow (other than `demo`), `intent_ops` → `customise`. Before opening it prints `monitor: <preset>` + `monitor: applied <op>` lines + `monitor: refused <op> (<code>)` + `monitor: note <note>`.
- `monitor <words…>` where the first word is not a preset: `Router::best` picks the preset (print `monitor: chose <preset> (<score>)`), then the same flow. None → `monitor: no preset matches; try: <top-3 ids>`.
- The existing chat routing for English sentences after `monitor` (the `should_route_known_command_to_chat` heuristic) changes so that `monitor <words>` stays on the verb whenever the router returns a preset, and goes to chat otherwise. "monitor the cpu load" must still go to chat. Add that phrase as a test of the pure decision fn.
- `monitor last [demo]` reopens the last shown document.
- `monitor save <name>`: writes the last shown doc + a manifest (`summary: "saved from <preset>"`, `keywords` from the preset, `family`, `required` = the source preset's, `demo_scenario` = source's) to `/var/medical/presets/`. ACL check, audit row `medical/presets`. Prints `monitor: saved <name>`.
- `pub fn save_name_ok(name: &str, builtin: &[&str]) -> Result<(), &'static str>`: `bad-name` / `builtin-name`.

- [ ] **Step 1: Failing tests:** `save_name_rules`; `monitor_words_route_decision` (pure fn: `("anesthesia_or", ["add","cvp"])` → Customise; `("the cpu load")` → Chat; `("icu","with","cvp")` → Route).
- [ ] **Step 2–4** (+ aarch64 build/clippy/fmt). **Step 5: Commit** `feat(medical): monitor <words>, monitor save/last, audited user presets`.

### Task 7: On-device AI route — `TemplateId::Monitor`

**Files:**
- `src/kernel/gui_templates.rs`: new `TemplateId::Monitor`, slots `preset` (TextLine 24, default ""), `changes` (OptionalText 120, default ""). `render` is never used for it. `template_fits`/`match_request_confident` route medical keywords (from the lexicon's `"route_words"`: monitor, vitals, ecg, anesthesia, icu, spo2, …, data-driven via a lookup the cli passes in, or a small static list if `gui_templates` cannot reach `/etc/agentic`; prefer data).
- `src/kernel/cli.rs`: in the template-first branch of `run_local_python_synthesis`, `TemplateId::Monitor` calls the same function `monitor <words>` uses, with `preset` (validated: an unknown name falls to `Router::best(task)`) and `changes` (→ `intent_ops`). It never renders Python.
- `.agents/nexusai/prompts/synthesis/gui_templates.md`: one line, `monitor — patient monitoring screen from a preset, with optional changes (preset, changes)`.
- `.agents/nexusai/prompts/synthesis/gate_gui.md`: two examples:
  - `Task "anesthesia monitor with cvp, no bis" -> {"gui_template":"monitor","params":{"preset":"anesthesia_or","changes":"add cvp, remove bis"}}`
  - `Task "show vitals for bed 2 and 3" -> {"gui_template":"monitor","params":{"preset":"central_station","changes":""}}`
- Tests: the existing drift tests in `tests/kernel_unit_tests.rs` (`system_gui_prompt_catalog_matches_the_registry` and the gate_gui test near line 69267) must pass with the new line.

- [ ] **Step 1: Failing tests:**
  - `gate_route_monitor_token` (`gate_route(b"monitor")` → Template(Monitor))
  - `gate_unknown_preset_falls_back_to_route` (pure decision fn: gate preset "cardiac_icu" + task "icu bedside monitor" → icu_bedside)
  - `keyword_fallback_routes_medical_requests` ("gui anesthesia monitor" with no gate → Monitor)
  - Drift tests updated
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): gate routes monitoring requests to the preset pipeline` (note: rebake the KV seed; the gate_gui prefix changed).

### Task 8: Creation via the NXUI model path

**Files:** `.agents/nexusai/prompts/synthesis/gui_api.md` (or whichever synthesis prompt holds the NXUI widget reference; find it), `src/kernel/cli.rs` (the repair-loop feedback for a monitoring policy refusal), tests.

**Behaviour:**
- The NXUI reference in the synthesis prompt gains the medical widgets' one-line syntax and a `{{medical_signals}}` placeholder. The placeholder is rendered at prompt-assembly time from the catalog (ids + kind + unit, one line each, ≤ 1 KiB, phase-1/2a signals) via `plan_template::render`, the same mechanism as `{{gui_templates}}`.
- When `ui.load` refuses a monitoring document (`layout-overflow`, policy codes), the repair loop feeds back `monitoring screen refused: <code>: <detail>` as the retry reason.
- Gate answer `monitor` with `preset:"new"` → the model path (create), with the closest 1–2 presets (Router::top) appended to the prompt as examples (rendered source, ≤ 2 KiB total).

- [ ] **Step 1: Failing tests:**
  - `medical_signals_block_render` (pure fn producing the block from the shipped catalog: every line `id kind unit`, ≤ 1 KiB)
  - `refusal_feedback_text` (pure)
  - `gate_new_routes_to_model_with_examples` (pure decision)
- [ ] **Step 2–4.** **Step 5: Commit** `feat(medical): create new monitoring screens on the NXUI model path` (note the KV seed rebake).

### Task 9: QEMU end-to-end

**Files:** `tools/qemu_harness/scenarios/medical_monitor.py`.

- [ ] **Step 1: Add:**
  1. `monitor anesthesia_or add cvp, drop bis, bigger spo2` → expect `monitor: applied add wave cvp_wave`, `monitor: applied remove bis`, `monitor: applied size spo2 l`; window opens; ESC.
  2. `monitor anesthesia_or remove spo2` → `monitor: refused remove spo2 (required-missing)`; window opens with SpO₂; ESC.
  3. `monitor recovery room` → `monitor: chose pacu`; ESC.
  4. `monitor save mymon` → `monitor: saved mymon`; `monitor mymon` opens; ESC; `monitor save anesthesia_or` → `builtin-name`.
  5. `gui anesthesia monitor without bis`, with no model loaded (keyword fallback) → `monitor: chose anesthesia_or` and `applied remove bis`; ESC.
  6. `monitor the cpu load` still goes to chat (expect the chat path's marker, not `monitor:`).
- [ ] **Step 2:** `make test-medical-gui` → PASS. Prove a failure, then revert. Full host suite.
- [ ] **Step 3: Commit** `test(medical): QEMU customise, route, save, gate fallback`.

---

## Self-review notes

Spec §6 coverage:
- customise ✓ T2–T6
- create ✓ T8
- family-first routing: the spec's "second focused medical gate" is replaced by one gate template + BM25 (Ruling: the KV region has no room for a new arm, and spec §7 already allows BM25 top-k) ✓ T4, T7
- user presets + audit ✓ T6
- policy on both paths ✓ T5 + phase-1 `ui.load` gate

Board-only items (LLM routing accuracy on the 0.5B) are measured after flashing. The host has no real model. T7/T8 test the deterministic decisions around the model's answer.
