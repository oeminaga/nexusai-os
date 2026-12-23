# EdgeBench: real LLM and agent benchmarks for NexusAI edge devices

EdgeBench runs actual inference and agent turns on a local QEMU edge image, then generates
raw evidence and statistical summaries. It covers:

- anchored synthetic task correctness and non-empty response rate;
- prefill/decode latency and tokens/second;
- repeated greedy-run byte consistency and UART drops;
- token-confidence calibration, risk–coverage, and AUROC when confidence is available;
- agent plan quality and live plan-execution completion;
- model pack/resident-memory size and matvec execution path;
- energy only when a real meter supplies samples (currently **unmeasured**).

No mock responses are used. Results are not diagnostic-accuracy evidence, clinical
validation, proof of security, or physical-board verification.

## Quick start

```bash
make test-edgebench
```

The default quick matrix runs the primary Qwen2.5-1.5B INT4 and planner Qwen2.5-0.5B INT4,
three quality tasks per model, two decode repetitions, and one indexed live agent run.
Cold plan-prefix warmup is disabled for reproducible smoke runs. For the full six-task,
three-repetition, full plan-sweep, two-agent-run matrix:

```bash
QUICK=0 bash tools/edgebench/run_edgebench.sh
```

For only one model:

```bash
MODELS=primary bash tools/edgebench/run_edgebench.sh
# or
MODELS=planner bash tools/edgebench/run_edgebench.sh
```

The primary pack is looked up in the image: LBA 65535 (`make prepare-llm-real-image`) or
262144 (the board layout `tools/gen_kv_seed_mac.sh` writes into the same file). An image
with neither stops the run with `no model pack for primary`.

Requirements:

- macOS with QEMU/HVF (`qemu-system-aarch64`); `EDGEBENCH_ACCEL=tcg` is a slower fallback;
- `.state/llm-preloaded-encrypted.img` (`make prepare-llm-real-image`);
- `.state/qwen25_05b.nxllm` (`make pack-qwen25-05b`) for the planner slot;
- `.state/fs_key_seed.bin` with the matching provisioned FS key;
- the current kernel builds with `agentic-os,qemu-hvf,medical-device`.

On first run the script creates `.state/edgebench-planner.img` by copying the base image
and appending the 0.5B pack at LBA 6291456. The original image is never modified. The
benchmark copy is opened with `snapshot=on`, so runs do not modify it either. The runner
builds the current kernel into `.state/edgebench-target/` and writes:

- `.state/edgebench/raw.json` — every task, answer, confidence, timing, agent verdict,
  kernel/disk hash, and any fatal error;
- `.state/edgebench/RESULTS.json` — grouped statistics, CIs, calibration and limitations;
- `.state/edgebench/RESULTS.md` — compact result table;
- `.state/edgebench/serial.log` and `build.log` — reproduction evidence.

## Metrics and interpretation

`benchmark.json` defines model slots/LBAs, six synthetic tasks, performance repetitions,
and agent runs. The quick section is a reduced smoke matrix, not a replacement for a full
experiment. Quality tasks require an anchor and reject specified forbidden content; they
are intentionally not clinical questions requiring a physician judge.

Performance uses the kernel's own prefill/decode counters and `llm soak`, which compares
each greedy response byte-for-byte with the first response. Console time is separately
recorded and should not be confused with inference-only time.

Confidence uses `LLM answer_conf` when the engine exposes it. Missing confidence values are
excluded, never imputed. AUROC is `null` if all labels are correct or all are incorrect.
Risk–coverage is reported over confidence thresholds from 0 to 1 in steps of 0.05.

Agent evaluation includes the full `agent plan bench` ten-request semantic gate and selected
`agent plan bench <n> run` executions. Plan validity and execution success are separate metrics.
Agent probes are capped at 120 seconds and recorded as `agent_error` on timeout. Each model
runs in a fresh guest so one stalled probe cannot block the other model or the final analysis.
Cold prefix warmup and grammar constraints are disabled **before** model opening; do not move
those toggles after `llm planner open`, or the optional cold warmup runs first.

Energy remains `unmeasured` until an inline USB-C power meter is attached. Elapsed time is
never converted into joules.

## Physical-board repetition

QEMU/HVF establishes that the harness works with real NexusAI inference. It does not establish
board throughput, memory, thermal behavior, or energy. Repeat the same versioned matrix on
an Orange Pi 5B through the authenticated `nxdev` path, recording the exact image and model
hashes. Example commands (replace the LBA values with the board's actual registry):

```bash
NXDEV="python3 tools/nxdev.py --host 192.168.1.50 --port 22 \
  --user admin --identity $HOME/.ssh/nexusai_admin \
  --known-hosts $HOME/.ssh/nexusai_known_hosts"

$NXDEV exec 'llm model register 0 disk-blob:65535 small'
$NXDEV exec 'llm model select 0'
$NXDEV exec 'llm open selected'
$NXDEV exec 'llm cache off'
$NXDEV exec 'llm soak 3 32 What is the capital of France?'
$NXDEV exec 'llm status'
$NXDEV exec 'agent plan bench'
$NXDEV exec 'agent plan bench 3 run'
```

Do not compare a board's wall-clock rate with QEMU/HVF as if they were equivalent. For a
board result, record fitted RAM, clocks, model/runtime hashes, NPU versus CPU path, thermal
state, repetitions, and power-meter samples. `make test-edgebench` itself is always labeled
QEMU and `board_verified: false`.

## Host checks

```bash
python3 tests/python/test_edgebench.py
bash -n tools/edgebench/run_edgebench.sh
```
