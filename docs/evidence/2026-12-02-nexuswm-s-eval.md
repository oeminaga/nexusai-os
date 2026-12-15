# NexusWM-S evaluation, QEMU corpus v2 (2026-12-02)

Training track T3 (`docs/superpowers/plans/2026-12-02-world-model-training-track.md`).
Script `tools/world_train.py` (env `.venv-wm`: torch, lightgbm, scikit-learn), Mac CPU.

## Data

- Corpus v2: `make world-corpus N=200 STEPS=50 PAR=4 SEED=11`, 8,674 W1 rows,
  outcomes ok 6,821 / denied 1,054 / fail 696 / prefail 103 (21.4 % non-ok), 63 tools.
- State dependence (v2 adds tier-gated one-step plans and QMP link toggling):
  denied share by `agent.autonomy` on a smoke batch: off 31 %, advisory 15 %,
  staged 9 %, full 0 %.
- Splits by episode, seed 0: train 5182, val 1749, test 1743 rows.
- Features: 114 = 46 state dims + 63 tool one-hot + 5 argument classes.
- QEMU only. No board data. The numbers do not describe the 5B.

## Held-out test, success prediction

| Model | Brier | ECE |
|---|---|---|
| per-tool counts (shipped Task 8 layer) | 0.10362 | 0.0179 |
| logistic regression | 0.08976 | 0.0489 |
| LightGBM | **0.08241** | 0.0265 |
| NexusWM-S, 5 MLPs x 33812 params | 0.08348 | 0.0281 |

NexusWM-S also: 3-way outcome accuracy 0.8686, duration MAE
0.4749 (log1p ms), mean ensemble std 0.0142.

## Verdict

- Every state-aware model beats the per-tool counts by ~20 % Brier: the v2 corpus
  carries real state dependence.
- **NexusWM-S does not ship** (track ship rule): it does not beat LightGBM on
  Brier, and its changed-fact head cannot be evaluated - no test row has a fact
  changed by the tool itself (in QEMU no tool really loads a model or moves a
  tracked fact; link changes are external).
- LightGBM is the device candidate (compile to Rust, m2cgen; not done yet).
- What would change the picture: board logs where tools really change facts
  (model load/unload, USB share, sensor), and more state facts with builders.

## Notes

- macOS: LightGBM + PyTorch OpenMP runtimes deadlocked with >1 thread; the script
  pins OMP_NUM_THREADS=1 (fine for these sizes; CUDA on the 4090 is unaffected).

## Perturbation / counterfactual assessment (2026-12-03)

`tools/world_counterfactual.py .state/world_corpus` (same splits/models), test rows 1743.

| check | LightGBM | NexusWM-S | reference |
|---|---|---|---|
| permutation: Brier increase, agent.autonomy | 0.04349 | 0.03951 | all other facts ~0 |
| p_ok autonomy off / advisory / staged / full | 0.5841 / 0.808 / 0.8342 / 0.9048 | 0.5798 / 0.8084 / 0.8299 / 0.9049 | empirical 0.583 / 0.8029 / 0.8343 / 0.9011 |
| rows where more autonomy lowers p_ok (>0.02) | 0.2266 | 0.2381 | should be 0 |
| link up minus down | 0.0117 | 0.0144 | empirical 0.014 |
| fs.free_mb 0 vs 4096, mean abs delta p_ok | 0.0 | **0.2446** | should be ~0 |

Findings:

- Both models use the right fact (autonomy) and match the empirical rates on average.
- ~23 % of rows are non-monotonic in autonomy for both models. Likely cause: the W1
  row does not record whether a command was typed (never tier-gated) or ran as a
  plan step (gated), so the training mix is confounded. Fix: add `origin` to W1.
- NexusWM-S is badly out-of-distribution on `fs.free_mb` (always ~9 MiB in QEMU):
  mean |delta p_ok| 0.24 for a fact that does not matter here. LightGBM stays flat
  (0.0). A second, safety-relevant reason to keep LightGBM; any neural model needs
  input clipping to the training range and an OOD flag.
