# NexusWM: our own learned world model, training track

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Train our own world models for the agent control plane, deploy them frozen on the 5B, and measure them against the calibrated success counts. The deterministic baseline is Task 8 of `2026-12-01-agent-world-model.md`.

**Depends on:**
- Tasks 1–6 of the main plan: the facts, the simulation, the snapshot, and the transition log with its shared feature layout.
- Task 8 of the main plan: the baseline that every model must beat.

**Research basis:** `reports/Edge-device-world-models.md`.
- No published world model covers OS or tool state on a small device, which is why we build our own.
- Small state-based models fit the 5B, and video world models do not.
- A fine-tuned ≤1.5B model learns structured transitions. Without fine-tuning it adds nothing.
- One-step prediction is enough, and the models should rank, not block.

## Hardware split

| Machine | Role |
|---|---|
| Mac (Apple Silicon) | Kernel builds; QEMU+HVF corpus runs; on-device-path checks (NXGraph, LLM packs); host tests |
| Windows, RTX 4090 24 GB, 192 GB RAM | All training and evaluation. Use WSL2 Ubuntu with CUDA PyTorch, so the same `tools/*.py` run on both machines. Also extra corpus runs, with QEMU TCG under WSL2 |
| Orange Pi 5B | Real transitions (the board logs are the gold test set); on-board latency of the deployed models |

The 192 GB of RAM holds the whole corpus in memory. The 4090 trains the small models in minutes, and a full fine-tune of a 0.5B model or a LoRA on a 1.5B one in a few hours.

## Global rules (from the spec)

- **No PHI in training data.**
  - Rows hold only facts, the argument class and outcomes, as the main plan's Task 6 enforces.
  - The corpus never contains patient data, raw argument text or transcripts.
  - A dataset card, `docs/evidence/world-dataset-card.md`, records sources, counts and filters, following GMLP principles 3, 5 and 7.
- **Frozen on the device.** Weights change only through signed OTA, and each release gets a model card and an eval record in the PCCP style. There is no on-device training.
- **Advisory only.** The models rank, ask for a typed yes, and give estimates. Only a symbolic `Fail` blocks a plan.
- **Rules the models never break:**
  - Free RAM is never predicted; `llm_budget` stays authoritative.
  - Nothing feeds the alarm core.
- **Ship gate:** a model ships only if, on the held-out board transitions, it beats the Task 8 counts on the Brier score for the outcome, and its ECE is at most 0.1.

---

### T1: Corpus generator (Mac + WSL2)

**Files:** `tools/world_corpus/` contains:
- `run.py`, which drives N QEMU instances through `tools/qemu_harness`;
- `scenarios.yaml`;
- `make world-corpus N=<inst> STEPS=<k>`.

**How it works:**
- Each episode boots, randomizes the device state (models loaded or unloaded, network up or down, sensor emulator, USB share, buses, disk fill) and runs random sequences of valid tool calls drawn from the manifests.
- Fault injection uses the `fault-injection` build: `fault inject` for link drops, slow storage and timeouts. Without it there would be no failure transitions, because the happy path dominates.
- At the end, `agent world export` copies the logs to the host.

**Target:** 10⁵ transitions, about 20× the 10⁴–2×10⁴ the research suggests.
- Mac: 4 HVF instances.
- WSL2: 8–16 TCG instances. They are slower, but the 192 GB of RAM allows many.

- [ ] Run a smoke test of 500 transitions. The checks:
  - the class balance has at least 10% non-`ok` outcomes;
  - every tool appears at least 50 times.
- [ ] Commit `world: QEMU corpus generator with fault injection`.

### T2: Dataset pipeline + splits

**Files:** `tools/world_data.py`. It reads the exported rings and decodes them with `tools/world_features.py`, so the layout stays the same as in the kernel.

**Splits:**
- by episode, so no episode leaks across splits;
- a separate **OOD split** of held-out tool combinations;
- a **board split** of the real 5B logs, used for test only.

It writes Parquet files plus the dataset card.

- [ ] Tests:
  - `no_episode_crosses_split`;
  - `feature_layout_matches_kernel_fixture`;
  - `no_arg_text_columns`.
- [ ] Commit.

### T3: NexusWM-S, the state-space world model (main model)

This model is our own: a supervised, factored next-state model in the PETS style. It is **not** JEPA.

JEPA predicts in latent space to avoid reconstructing high-dimensional, noisy inputs such as pixels. Our input is a few hundred structured, fully observed facts, and we need readable outputs (which fact changes, and to what). A latent-only target would add the risk of representation collapse and would hide exactly what we want to check. The research did not recommend it for state like ours.

**Architecture:**
- An MLP trunk takes two inputs:
  - the fact vector, which is one-hot, log1p and the unknown mask;
  - the action, an embedding of the tool and the arg class.
- Heads on the trunk predict the next state directly. They are listed below.
- Ablation, optional: an auxiliary latent-consistency loss in the TD-MPC2 style. Keep it only if it improves held-out Brier or changed-fact accuracy.
- Heads:
  - outcome: a 4-class softmax over `ok`, `precondition_fail`, `transient_fail` and `timeout`;
  - duration: log-normal;
  - fact-delta: per fact, a "changed" probability plus the new value;
  - later, telemetry for temperature and tok/s.
- **Uncertainty:** a deep ensemble of 5 members, in the PETS style the research recommends. Their disagreement feeds the "ask" threshold.

**Size:** 0.5–3M parameters per member, so the ensemble totals under 15M. That is under 15 MB at INT8.
- Training on the 4090 takes minutes.
- A sweep over width, depth and the loss weights is cheap.

**Files:**
- `tools/world_train.py`;
- `tools/world_eval.py`, which reports Brier, ECE, reliability diagrams, accuracy of the changed facts, and the OOD and board splits;
- `tools/world_export.py`, which goes to ONNX and then to NXGraph (`onnx_to_nxgraph.py`).

**Baselines in the same report:**
- the Task 8 counts;
- logistic regression;
- **LightGBM**, one model per head;
- **TabPFN-2.5 as a teacher**, on the 4090 only. Its distilled tree or MLP students are entered too. TabPFN-2.5 is licensed for research and evaluation, and production use needs a commercial license, so we ship only our own students trained on our data. Get the license reviewed before any student ships.

**Ship rule:** the device model is whichever is best on the board split.
- LightGBM ships compiled to dependency-free Rust: `m2cgen` emits the code into `src/kernel/world_gbm_gen.rs`, and `make lint-world-gbm` checks the generated file for drift.
- NexusWM-S replaces it only if it beats LightGBM on the Brier score of the outcome **and** on changed-fact accuracy.

- [ ] Commit `world: NexusWM-S training, eval and export`. The evidence file is `docs/evidence/2026-12-xx-nexuswm-s-eval.md`.

### T4: On-device inference for NexusWM-S

**Files:** `src/kernel/world_learned.rs` (glue). It loads the signed `/system/models/nexuswm-s.nxg`, runs the 5 members on the NXGraph CPU executor, and fills `p_ok`, the duration and the uncertainty. If the model is missing or its signature check fails, it falls back to the Task 8 counts.

- [ ] Host test: the NXGraph output matches onnxruntime within 1e-4 on fixtures.
- [ ] QEMU: `agent world check` shows `src=nexuswm-s`.
- [ ] Board: measure the latency per step. The budget is under 5 ms for all 5 members together.
- [ ] Commit.

### T5: NexusWM-T, text world model on the planner (second model)

The fine-tuned LLM path, built so that it does not add a fourth resident model.

**Model:** a **multi-task fine-tune of the Qwen2.5-0.5B planner.** It keeps planning, and adds a one-step prediction task:
- input: the snapshot plus the command;
- output: one outcome line plus the facts that changed.

**Method:**
- **DyMo** (arXiv 2506.02918): state-prediction supervision over run logs, plus self-verification sampling. The model samples k candidate calls, predicts the outcome of each, and asks the operator when no candidate is confident.
- **GTM's CARG** (arXiv 2512.04535): the generate-then-validate data recipe, used to widen the corpus with synthetic tool responses that are checked against the real QEMU outcomes.
- No weights from either paper are available, so we reimplement the methods.

**Licensing:** start only from our Apache-2.0 Qwen2.5 weights. Hammer2.1 and other CC-BY-NC function-calling models are excluded.

**Training on the 4090:**
- A full fine-tune in bf16 fits in 24 GB with gradient checkpointing.
- The planning share of the mix is replayed from the existing plan data, so planning does not regress.
- Repack with `tools/pack_llm_v2.py`.

**Ship gate:**
- `agent plan bench 10 run` does not drop compared with the current planner;
- prediction beats NexusWM-S on the changed-fact accuracy for the OOD split.

If it fails the gate, it stays a measurement only.

**KV seed:** the planner weights change, so the seed must be re-baked (`make gen-kv-seed-mac`).

- [ ] Commit `world: NexusWM-T planner multi-task fine-tune`. The evidence file is `docs/evidence/2026-12-xx-nexuswm-t-eval.md`.

### T6: Release + regulatory record

- [ ] Write a model card for each model: the data, the splits, the metrics on the board split, and the known failure modes.
- [ ] Add a PCCP-style modification protocol, which says what may be retrained, on which data, with which gates, and how it ships by signed OTA.
- [ ] Extend the ISO 14971 hazard rows from Task 12 of the main plan.
- [ ] Add a UCF row.
- [ ] Record the sha256 of the signed models in the release notes.

### T7 (later): Telemetry dynamics + continual retraining loop

- **Telemetry:** forecast temperature, throttling and decode tok/s from board logs.
  - **Candidate:** **IBM Granite TTM-r2** (Tiny Time Mixers, from about 1M parameters, Apache-2.0), fine-tuned on the 4090. It is MLP-Mixer only, so it is expected to need few or no new NXGraph ops.
  - **Baselines:**
    - linear/ARX;
    - **Chronos-Bolt tiny** (9M, Apache-2.0), host-only, because the T5 encoder-decoder is not on the NXGraph path;
    - LightGBM on lag features.
  - **Ship rule:** ship the smallest model that is within 5% of the best quantile loss, and measure its latency on the board.
- **Retraining loop:**
  1. Board logs are exported.
  2. The model is retrained on the Windows box.
  3. The eval gate runs.
  4. The new model ships by signed OTA.

  This is the only update path.

## Ready-made components (checked 2026-12-02)

| Component | Use | License / note |
|---|---|---|
| LightGBM + m2cgen | Outcome/duration device model, compiled to Rust | OSS; the codegen output is ours |
| TabPFN-2.5 | Teacher on the 4090 only | Research/eval license; commercial license for production |
| MAPIE | Conformal thresholds for main-plan Task 8 | OSS |
| mbrl-lib / PETS, TD-MPC2 code | Reference ensemble/dynamics training code | Code only; checkpoints don't transfer |
| SAM learning code | Main-plan Task 7 `WM07` lint | Check the license before use |
| Granite TTM-r2 | Telemetry forecaster | Apache-2.0 |
| Chronos-Bolt tiny | Telemetry baseline (host) | Apache-2.0; Chronos-2 is its successor |
| Qwen2.5-0.5B/1.5B | NexusWM-T base | Apache-2.0 |
| GTM, DyMo | Methods only, no weights released | — |
| Hammer2.1 | **Excluded** | CC-BY-NC |
| V-JEPA 2, Cosmos, Genie, DreamerV3 ckpts | **Excluded** on the 5B | Too large, or the wrong domain |

## Order

1. Main plan Tasks 1–6.
2. T1 and T2.
3. Main plan Task 8, the baseline.
4. T3 and T4.
5. T5, only once T3 has shipped or failed its gate.
6. T6, together with each shipped model.
