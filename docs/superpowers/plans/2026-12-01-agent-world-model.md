# Agent world model, first slice: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the agent control plane a typed, current model of the device and its environment, the *world state*. The planner reads it, and every plan is checked against it before it runs (simulate, then act). After a run, the plan's predicted effects are compared with the observed state.

**Approach (standard, not bespoke):** a STRIPS/PDDL-style symbolic model. A world state is a set of typed facts. Each tool manifest declares its `preconditions` and `effects` as data. A plan is simulated step by step over a snapshot. This is the classic plan-validation pattern, the same one `VAL` uses for PDDL plans. No neural network is involved in this slice.

**Architecture:**
- Pure leaves, all host-testable:
  - `src/kernel/world_fact.rs`: the fact vocabulary, the parser and the canonical text form.
  - `src/kernel/world_sim.rs`: applies manifests' preconditions and effects to a snapshot, and produces a per-step verdict.
  - `src/kernel/world_diff.rs`: compares predicted with observed facts.
- Glue: `src/kernel/world_state.rs`. It builds a snapshot from the existing status sources: `net`, storage/EFS2, `llm` slots, `sensor_svc`, `vitals_bus` source origins (never values), `usb_export`, `safety_link_svc`, `hw_bus`, camera, autonomy mode and firewall lockdown. It only calls `try_lock`, does no FS writes, and is read-only.
- Data: the fact names, the per-tool `preconditions`/`effects` and the prompt wording all live under `.agents/nexusai/` and are parsed by `agent_manifest.rs`. None of them are Rust literals (AGENTS.md rule).

**Spec:** this plan is the first slice. A design spec, `docs/superpowers/specs/2026-12-01-agent-world-model-design.md`, should be written before Task 4 if the prompt wording changes. That wording is what forces the KV seed re-bake.

## Global constraints

- **No PHI in the world model.** Vitals appear only as source facts, never as numbers (`vitals.source(bed1,spo2)=sensor-unverified`). Transcripts, file contents and user names are never facts.
- **The world model never decides an alarm** and never feeds `nxsafe-core`. It is advisory for the agent planner only (it is outside IEC 62304 Class C).
- The snapshot is built from the existing status functions. No new hardware access and no new locks are allowed: `try_lock` only, and a fact whose lock is busy reads `unknown`.
- Facts are bounded: at most 256 facts, keys up to 48 bytes, values up to 32 bytes. A truncated snapshot says so (`world.truncated=true`).
- A manifest without `effects` keeps today's behaviour. The world model checks only what is declared, so the rollout can be incremental.
- Simulation verdicts are advisory in this slice. A failed precondition is printed and journaled, and the plan still runs unless the operator turns on `agent world enforce on`. That switch is RAM-only and default off until the bench shows no false refusals.
- Writes to the manifest data stay audited (`agentic/*` CONFIG_CHANGE). A world check writes an audit row with the verdict and the step index, never a fact value that could identify anyone.
- `cargo fmt --check`, the AGENTS.md clippy line and `cargo check --target aarch64-unknown-none --no-default-features` stay clean. A new feature, `world-model`, is added to `agentic-os` only after Task 6 passes.

## Review focus

1. A precondition on a fact that is `unknown` because its lock was busy must give the verdict `unchecked`, never `fail`. → Task 2 test `unknown_fact_is_unchecked_not_fail`.
2. If step 2 disables what step 3 needs (`net down` followed by `ntp sync`), the simulation must flag step 3. → Task 2 test `effect_of_earlier_step_breaks_later_precondition`.
3. A manifest with a malformed `effects` entry must be rejected at load with a stable code, and the tool must stay unregistered, as for other manifest errors today. → Task 3 test.
4. A snapshot with vitals sources must never carry a number. → Task 4 host test greps the canonical text for digits after `vitals.`.
5. Predicted-versus-observed drift must not be reported as a failure when the effect is `eventually` (DHCP, model load). → Task 5 `eventual_effect_within_window`.

---

### Task 1: Fact vocabulary + canonical form (`world_fact.rs`)

**Files:** Create `src/kernel/world_fact.rs`. Create `tests/world_model_tests.rs` with a `[[test]]` in `Cargo.toml` (`required-features = ["host-unit-tests"]`). Create `.agents/nexusai/world/facts.json`, the vocabulary: each fact has a key pattern, a value type (`bool|enum{..}|count|text`) and a one-line description.

**Interfaces:** `pub struct Fact { key, value: Value }`, `pub enum Value { Bool(bool), Enum(&str), Count(u32), Text, Unknown }`, `pub struct Snapshot` (sorted, bounded). `pub fn parse_vocab(json) -> Result<Vocab, VocabError>`, `Snapshot::canonical(&self, out: &mut String)` (one `key=value` per line, sorted; this is the prompt and audit form).

- [ ] Tests: `vocab_round_trip`, `rejects_unknown_type`, `canonical_is_sorted_and_bounded`, `truncation_is_marked`.
- [ ] Run → FAIL. Implement. Run → PASS. Commit `world: fact vocabulary and canonical snapshot form`.

### Task 2: Plan simulation (`world_sim.rs`)

**Files:** Create `src/kernel/world_sim.rs`, tests in `tests/world_model_tests.rs`.

**Interfaces:** `pub struct ToolModel { pre: Vec<Cond>, eff: Vec<Effect> }`, where a `Cond` is `key op value` (`=`, `!=`, `>=` on counts) and an `Effect` is `set`/`clear`/`incr` plus `when: now|eventually`. `pub fn simulate(snap: &Snapshot, steps: &[&ToolModel]) -> Vec<StepVerdict>`. A `StepVerdict` is `Ok`, `Fail{cond}`, `Unchecked{cond}` or `NoModel`. Steps follow the DAG order already produced by `taskgraph`.

- [ ] Tests: `happy_path_all_ok`, `unknown_fact_is_unchecked_not_fail`, `effect_of_earlier_step_breaks_later_precondition`, `tool_without_model_is_nomodel`, `eventual_effect_satisfies_later_precondition` (it counts as satisfied for simulation and is flagged for Task 5).
- [ ] FAIL → implement → PASS. Commit `world: STRIPS-style plan simulation`.

### Task 3: Manifest `preconditions` / `effects` (data)

**Files:** Modify `src/kernel/agent_manifest.rs` (optional fields, validation against the vocabulary, stable error codes `WM01..`) and `tools/build_agentic_bundle.py` (the same validation on the host; `make lint-agentic`). Annotate the first tools in data only: `net_status`, `ntp_sync`, `llm_open`, `usb_share_start`, `sensor_add`, `firewall_lockdown`.

- [ ] Tests: `manifest_effects_parse`, `malformed_effect_rejected_with_code` (Rust host test + `make lint-agentic` failing on a fixture).
- [ ] FAIL → implement → PASS. Commit `agentic: tool preconditions and effects as manifest data`.

### Task 4: Snapshot glue + console verb (`world_state.rs`)

**Files:** Create `src/kernel/world_state.rs` (feature `world-model`) and modify `src/kernel/cli.rs`. The commands are `agent world [show|check <plan-id>|enforce on|off]`. The new tool manifest `.agents/nexusai/tools/world_show.json` (advisory, `plan_step: true`) lets the planner ask for the snapshot.

- [ ] A host test drives the fact builders through stub status inputs, including `vitals_have_no_numbers`.
- [ ] QEMU scenario `make test-agent-world`: `agent world show` lists `net.link`, `llm.primary.loaded` and `fs.mounted`. `vitals source add` (emulator) adds `vitals.source(...)=sensor-unverified`. `agent world show` must answer while the LLM is busy, with `unknown` facts and no hang.
- [ ] Commit `world: live snapshot and agent world verb`.

### Task 5: Pre-run check + post-run diff (`world_diff.rs`)

**Files:** Create `src/kernel/world_diff.rs` and modify the plan-run path in `src/kernel/agent_plan.rs` / `agent_runtime.rs`. Before execution, the simulation verdicts are printed and journaled. After execution, a new snapshot is taken and compared with the predicted one. `now` effects are checked at once and `eventually` effects within a window (default 10 s, from `.agents/nexusai/world/facts.json`). Mismatches go into the `agent journal` and the `agent plan bench … run` tally (a new column, `world_drift`).

- [ ] Tests: `diff_reports_missed_now_effect`, `eventual_effect_within_window`, `enforce_off_never_blocks`, `enforce_on_blocks_fail_but_not_unchecked`.
- [ ] Extend `make test-agent-plan-run`: a plan that runs `net down` and then needs the network shows a step-2 `Fail` and still runs with enforce off. With enforce on it is refused with the stable message.
- [ ] Commit `world: pre-run simulation and post-run drift`.


### Task 6: Transition log, the dataset (moved before prompting)

All console verbs that map to a tool manifest are logged, not only plan runs. Plan runs alone are too rare to fill the table cells (research: `reports/Edge-device-world-models.md`).

**Files:**
- Create `src/kernel/world_features.rs` (pure leaf): the fixed feature vector, with one-hot enums, `log1p` counts and an unknown mask.
- Create `tools/world_features.py`, which generates the same layout from `facts.json`.
- Create `tests/fixtures/world/features/`, which pins kernel and host to the same layout.
- Add a per-step outcome enum: `ok`, `precondition_fail`, `transient_fail`, `timeout`.
- Append rows to `/var/log/world_transitions.bin`, a 64 MiB ring. The argument class is stored, never the raw argument text.
- Add `agent world export`.

- [ ] Tests:
  - `feature_layout_matches_python_fixture`;
  - `ring_wraps_without_tearing`;
  - `transition_row_has_no_arg_text`;
  - `console_verb_logged_like_plan_step`.
- [ ] QEMU: run three plans and five direct verbs, then check the export row count.
- [ ] Commit `world: transition log and shared feature layout`.

### Task 7: Action-model consistency lint (SAM, offline)

Humans author the preconditions and effects. Safe Action Model learning (SAM; Juba, Le & Stern, KR 2021) is run over exported logs, on the host only. It flags annotations that the log contradicts: an effect that never appears, or a precondition that is violated in successful runs.

**Files:** create `tools/world_sam_lint.py` and add a `make lint-world-sam LOG=<export>` target. It reports error code `WM07`. Nothing is learned on the device.

- [ ] Tests:
  - a fixture log with a missing effect gives `WM07`;
  - a consistent log gives no output.
- [ ] Commit `world: SAM consistency lint over transition logs`.

### Task 8: Learned layer v1, calibrated success counts (pure Rust)

**Files:** create `src/kernel/world_stats.rs` (pure leaf). It stores Beta-smoothed counts of success, transient failure and timeout per (tool, arg class), plus the median and p90 duration.

**Thresholds:**
- A conformal threshold (KnowNo / Learn-then-Test) is calibrated on the host from exported logs (`tools/world_calibrate.py`: Learn-then-Test fixed-sequence scan with an exact binomial bound; MAPIE was planned, but for one scalar threshold the standard procedure is written out instead of adding a dependency). It ships as signed data in `.agents/nexusai/world/thresholds.json`.
- On the device the counts update, bounded to at most ×2 drift from the shipped prior. The thresholds never change on the device; they are recomputed only on OTA. This follows the PCCP rationale in the spec.

`agent world check` prints `p_ok`, `n`, the duration, and `ask` when `p_ok` is below the threshold. A row with `n < 10` prints `insufficient data`.

- [ ] Tests:
  - `success_rate_converges`;
  - `low_n_reports_insufficient`;
  - `device_update_bounded_by_prior`;
  - `threshold_file_signature_required`.
- [ ] Host evaluation: report coverage, ECE and the ask rate on held-out logs in `docs/evidence/2026-12-xx-world-calibration.md`.
- [ ] Commit `world: calibrated per-tool success statistics`.

### Task 9: Use the learned layer to rank and ask, never to block

- Planner retry ranks candidate plans by one-step `p_ok` times duration, one step ahead only.
- A step needs the operator's typed `yes` before it runs when:
  - it is tagged `"irreversible": true` in its manifest (`usb_share_start`, `format`, `ota apply`, `sensor confirm`), or
  - the threshold says `ask`.
- Only a symbolic `Fail` with `enforce on` blocks a plan. The memory and OOM warning comes from the `llm_budget` arithmetic, not from a learned model.

- [ ] Tests:
  - `irreversible_step_requires_yes`;
  - `low_p_ok_asks_not_blocks`;
  - `ranking_prefers_higher_p_ok`.
- [ ] Extend `make test-agent-plan-run` with these tests.
- [ ] Commit `world: rank and confirm from learned success`.

### Task 10: Planner sees the world (prompt data)

The planner layout gets a `{{world}}` slot, limited to the facts that the routed tools' preconditions mention, at most 24 lines. `rules.md` gets one line.

- [ ] Re-bake the KV seed (`make gen-kv-seed-mac`). This step is mandatory.
- [ ] Run `agent plan bench 10 run` with the slot on and off. Keep the slot only if the score does not drop. Record the result in `docs/evidence/2026-12-xx-world-model-bench.md`.
- [ ] Add `world-model` to `agentic-os`. Commit `agentic: planner reads the world snapshot`.

### Task 11: LLM-as-predictor baseline (measurement only)

- [ ] With `world predict on`, the loaded planner states the expected one-step outcome of each step. Score it against Task 8 in the same evidence file. Expect a near-zero gain: untrained models of this size added nothing in WebDreamer.
- [ ] Nothing is wired into decisions.

### Task 12: Docs and risk file

- [ ] Write `docs/architecture/agent-world-model.md`. It covers:
  - the method names (STRIPS/PDDL, VAL-style validation, SAM, shielding, conformal thresholds);
  - the fact vocabulary and how to annotate a tool;
  - the verdict semantics;
  - the recalibration procedure on OTA.
- [ ] Add AGENTS.md and HANDBOOK.md entries.
- [ ] Add ISO 14971 hazards for wrong predictions to the risk register, each with a control that does not depend on the model: the symbolic check, the typed yes, the alarm core segregation, and the `llm_budget` limits.
- [ ] Add a UCF row and a PCCP-style change description for the threshold data.

## Later slices (not in this plan, each gated on its own evidence)

- **Our own learned world models (NexusWM-S state-space ensemble, NexusWM-T planner fine-tune, telemetry heads)** are now their own plan, trained on the RTX 4090 box: `docs/superpowers/plans/2026-12-02-world-model-training-track.md`.
- **Out of scope on the 5B:** JEPA, video and generative world models (V-JEPA 2-AC, Cosmos and Genie are far beyond 8 GB and the compute budget).
- `world` facts for NXUI, Wasm apps and `autonomous.rs` remediation.
- A board run: the 5B status sources are unverified on silicon.

## Status and open gaps (2026-12-03, updated 2026-12-24)

Tasks 1-10 and training-track T1/T3 are committed on local main (QEMU/host
evidence only). T3 verdict: LightGBM beats NexusWM-S
(`docs/evidence/2026-12-02-nexuswm-s-eval.md`, incl. the perturbation /
counterfactual assessment). Gaps, by what they block:

### P0 - before the world model means anything on the 5B
- [ ] G1 Board run: no fact builder or log row has been seen on silicon; collect real W1 logs.
- [x] G2 Fact builders missing (read `unknown`): usb.share, bus(*), sensor.source, vitals.source(*), safety.link, camera.capturing, firewall.lockdown, llm.remote.active, net.time_synced, llm.slot(moe). **2026-12-24: every declared fact has a source, plus llm.selected, storage.sd, fs.recordings, rag.chunks, vitals.recorded, agent.enabled, agent.worker.**
- [ ] G3 thresholds.json is calibrated on QEMU data; recalibrate on board logs before an image ships it. **Recalibrated 2026-12-24 on corpus v3, still QEMU.**
- [ ] G4 KV seed stale (prompt data changed) and Task 10 bench A/B not yet completed (re-run 2026-12-03 in progress). **2026-12-24: A/B on the Mac (QEMU/HVF, 1.5B author, first ten bench lines, one run each): 10/10 with the World block and 10/10 without. The seed is still stale; bake it after the merge.**
- [x] G5 Audit rows for world decisions (check / hold / confirm / refuse) - required by the spec, not written. **2026-12-24: AuditAction::WorldCheck = 41.**

### P1 - correctness and safety
- [x] G6 Only 7/70 tools annotated; none marked irreversible. **2026-12-24: all 76 state their effects; none is irreversible because none deletes anything.**
- [ ] G7 Console hangs: plan turn with no model hangs past Ctrl-C (only guarded in `agent world run`); a second hang dropped 2 corpus episodes. Root-cause both. **0 hangs in the 110 episodes of corpus v3 (2026-12-24); no root cause found, so still open.**
- [ ] G8 Failure flags: the audit exercised one failure mode per tool; other error branches may still report ok. **A busy or rejected workflow / baseline job reports a failure since 2026-12-24; not audited beyond that.**
- [x] G9 `eventually` effects: no recheck at the end of the window (only `pending` right after the run). **2026-12-24: looked at again when the window ends (world_state::tick).**
- [ ] G10 No timeout / transient-failure outcomes in the data: needs real fault injection (slow storage, dropped connections). **Open.**
- [x] G11 Tools sharing a cli_template are logged under the first one. **No two shipped tools share a template (checked 2026-12-24).**
- [x] G12 No QEMU test of an agent-origin `yes` being refused (needs the fault-injection build). **Covered by make test-agent-loop (fault as-agent yes).**
- [ ] G13 Any neural model needs input clipping to the training range + an OOD flag (NexusWM-S swung 0.24 on fs.free_mb). **Moot while no neural model ships.**

### P2 - features not built yet
- [x] G14 `src=typed|plan` in W1 (written, not built) -> corpus v3 -> counterfactual re-run; LightGBM compiled to Rust on the device. **2026-12-24: corpus v3 made; LightGBM dropped, no gain worth a model on steps that ran (docs/evidence/2026-12-24-agent-world-model-lightgbm.md).**
- [ ] G15 Plan ranking (planner yields one plan per attempt). **Not planned: the agent loop authors one step per call.**
- [ ] G16 `world_drift` bench column; NexusWM-T; telemetry model; a 4090/WSL training run.
- [ ] G17 `world-model` Cargo feature (planned, never added). **Not planned.**

### P3 - docs, compliance, process
- [x] G18 Task 12: architecture doc, AGENTS.md, HANDBOOK, ISO 14971 hazard rows, UCF row, PCCP-style threshold change description. **2026-12-24.**
- [ ] G19 New QEMU targets and test-tool-failure-flags not in test-qemu-ci.
- [ ] G20 W1 log retention/export policy; privacy review of bed/signal ids in vitals facts.
- [ ] G21 QEMU test targets share target/.../nexusai with other builds (mid-run swaps); only corpus/audit targets boot a private copy.
- [x] G22 ~25 commits unpushed on a checkout shared with other sessions. **On origin/main.**

Next: board run (G1, G3).
