# Agent world model: counts or LightGBM (2026-12-24)

Question: does a trained model estimate "will this step succeed" better than
simple counts, by enough to ship it? **Answer: no. The device ships counts.**

## Data

- Corpus v3, recorded in QEMU. No board data.
- 110 episodes, 5616 rows, 69 tools: 4231 ok, 694 denied by the autonomy level,
  469 failures a precondition had predicted, 222 other failures. No hang.
- 4236 rows count as evidence: the step ran, and it was not a typed
  `agent workflow run`, which only queues a job.

## Comparison

Mean Brier score (lower is better) over 12 random splits by episode, same
evidence rows for every method.

| Method | Brier |
|---|---|
| Counts per tool and argument kind, no shrinkage | 0.00591 |
| Counts, argument kinds with few rows use the tool's counts | 0.00367 |
| Counts shrunk to the tool's rate, weight 1 | 0.00226 |
| **Counts shrunk to the tool's rate, weight 2 (shipped)** | **0.00238** |
| Counts shrunk to the tool's rate, weight 4 | 0.00267 |
| LightGBM with device facts | 0.00265 |
| LightGBM without device facts | 0.00216 |

The best LightGBM variant is 0.0002 ahead of the shipped counts, and it is the
one that ignores the device's state. Knowing the state was the reason to train
a model. Where the state decides, the rule check (preconditions) now says so.

An earlier corpus of the same day favoured LightGBM (0.0085 against 0.0107).
The gap came from three faults, since fixed: typed and planned workflow runs
were mixed, argument kinds with few rows were noisy, and the busy background
worker was not a fact.

## Shipped file

Threshold for asking first: 0.500. On the calibration rows 820 steps were let
through and 1 failed (upper bound 0.0047). On the test rows 98.8 % were let
through, none failed, calibration error (ECE) 0.024.

## Limits

- QEMU only: a board has other hardware, other failures and other timing.
- One LightGBM configuration, not tuned.
- Few real failures (222), and no timeouts or dropped connections.
- The shrinkage weight was compared on the same corpus it is reported on.
- The estimate can only make the device ask. It never refuses a step.

Tools: `tools/world_corpus/run.py`, `tools/world_calibrate.py`,
`tools/world_train.py`. The split script and the raw rows are not in the
repository.
