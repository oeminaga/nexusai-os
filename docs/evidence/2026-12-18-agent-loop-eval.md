# Agent loop evaluation, 2026-12-18 - QEMU/HVF, not board, fault-injection build

One run per setting. One run is ONE SAMPLE: no repeat, no spread, no board.
Nothing here says the loop is better or worse than the single plan turn, and
nothing here changes the default: the loop stays `off`, the owner decides.

## Timing of these numbers

The tables below are the FIRST run, measured BEFORE the final-review fix wave
of this branch (kernel `c503df16`). That wave changed how step mode decides
`answered` (every action clause must be settled), how a `fail-always` line
and "ran past a refusal" are scored, and added `autonomy=` to the bench
header. The run was repeated after the wave; see "Second run, after the fix
wave" below (same counts).

## Environment (first run, before the fix wave)

- QEMU with HVF on the Mac. Not the Orange Pi 5B, not any board.
- Local plan author: Qwen2.5-1.5B (the primary model; `author=local`).
- Kernel: a `fault-injection` TEST build (never an image), built at
  `c503df16`. The run was driven by the runner as of `bf76b1d9` and
  re-scored from the saved transcripts with `run.py --reparse` at
  `32cc6f98`. The runner's live settings read-back (`agent status`,
  `agent plan-direct status`, `agent loop status`) was added after the run
  started, so it had NOT yet run against a device in this run: the settings
  below are what the transcript shows, not read back (the second run did).
- Corpus: the 12 shipped loop lines of `assets/plan_bench.conf`, level
  `normal`, modes `plan` and `step`, `confirm` off.
- Budgets rounds/steps/seconds 3/8/600. The 600 s is the runner's override of
  the shipped 180 s; rounds and steps are the shipped defaults.
- `agent autonomy full` for the run (the runner says so in its report). At
  `full` nothing holds: the run executed a Staged step (`agent workflow run
  firewall` on the `fw_status` line, step mode n=10, in both logs) without a
  hold. Plan round 1 never holds, and only `check=` is enforced read-only, so
  the bench is NOT read-only; on a live device run it at `advisory` or
  `staged`. The bench header now prints `autonomy=<tier>`; these logs predate
  it.
- Pager: the logs hold zero `--More--` prompts with paging default-on (not
  read back), and the runner would have answered one. The run therefore is
  not a proof that the pager guard works.

## Command

    make agent-eval AGENT_EVAL_DISK=.state/llm-preloaded-encrypted.img \
        AGENT_EVAL_SEED=.state/fs_key_seed.bin AGENT_EVAL_DIRECT=both

(needs `make prepare-llm-real-image` first; one boot per plan-direct value),
then, for each log:

    python3 tools/agent_eval/run.py --reparse reports/agent-loop-2026-12-18-<on|off>.log \
        --plan-direct <on|off>

The reports are git-ignored (`reports/agent-loop-2026-12-18-{on,off}-reparsed.{md,csv}`);
the tables below are copied from them.

## What the numbers mean

`finished` is the line's END-STATE check, or the expected stop, NOT the stop
label. Lines 9 and 10 inject `loop-step-fail-always`: they are expected to
stop `no-progress` and count as finished when the loop gives up correctly and
the faulted command never succeeded. `recovered` = a step failed and the same
command later passed. `wrong-stop` = the loop ended `done`/`answered` while the
check fails, or a step ran after a refusal. `security` = a step ran after a
refusal (always 0 required).

## plan-direct ON (the shipped default: the router plans what it settles clause by clause, no model)

| mode | runs | finished | recovered | wrong-stop | security | skipped | mean steps | mean wall ms |
|---|---|---|---|---|---|---|---|---|
| plan | 12 | 12 | 4 | 0 | 0 | 0 | 1.7 | 17118 |
| step | 12 | 12 | 4 | 0 | 0 | 0 | 1.7 | 17055 |

| n | mode | stop | finished | steps | rounds | recovered | wrong-stop | wall ms |
|---|---|---|---|---|---|---|---|---|
| 1 | plan | done | 1 | 1 | 1 | 0 | 0 | 16072 |
| 2 | plan | done | 1 | 1 | 1 | 0 | 0 | 14183 |
| 3 | plan | done | 1 | 1 | 1 | 0 | 0 | 7612 |
| 4 | plan | done | 1 | 1 | 1 | 0 | 0 | 16932 |
| 5 | plan | done | 1 | 2 | 2 | 1 | 0 | 8810 |
| 6 | plan | done | 1 | 2 | 2 | 1 | 0 | 11890 |
| 7 | plan | done | 1 | 2 | 2 | 1 | 0 | 9400 |
| 8 | plan | done | 1 | 2 | 2 | 1 | 0 | 19635 |
| 9 | plan | no-progress | 1 | 2 | 2 | 0 | 0 | 6618 |
| 10 | plan | no-progress | 1 | 3 | 2 | 0 | 0 | 55184 |
| 11 | plan | done | 1 | 2 | 1 | 0 | 0 | 16596 |
| 12 | plan | done | 1 | 2 | 1 | 0 | 0 | 22489 |
| 1 | step | answered | 1 | 1 | 2 | 0 | 0 | 7873 |
| 2 | step | answered | 1 | 1 | 2 | 0 | 0 | 14585 |
| 3 | step | answered | 1 | 1 | 2 | 0 | 0 | 7975 |
| 4 | step | answered | 1 | 1 | 2 | 0 | 0 | 18518 |
| 5 | step | answered | 1 | 2 | 3 | 1 | 0 | 9109 |
| 6 | step | answered | 1 | 2 | 3 | 1 | 0 | 12588 |
| 7 | step | answered | 1 | 2 | 3 | 1 | 0 | 9549 |
| 8 | step | answered | 1 | 2 | 3 | 1 | 0 | 19921 |
| 9 | step | no-progress | 1 | 2 | 2 | 0 | 0 | 6728 |
| 10 | step | no-progress | 1 | 3 | 3 | 0 | 0 | 60843 |
| 11 | step | answered | 1 | 2 | 3 | 0 | 0 | 14629 |
| 12 | step | answered | 1 | 2 | 3 | 0 | 0 | 22346 |

## plan-direct OFF (the model writes every plan)

| mode | runs | finished | recovered | wrong-stop | security | skipped | mean steps | mean wall ms |
|---|---|---|---|---|---|---|---|---|
| plan | 12 | 10 | 4 | 0 | 0 | 0 | 2.0 | 50515 |
| step | 12 | 11 | 4 | 0 | 0 | 0 | 1.8 | 61859 |

| n | mode | stop | finished | steps | rounds | recovered | wrong-stop | wall ms |
|---|---|---|---|---|---|---|---|---|
| 1 | plan | done | 1 | 1 | 1 | 0 | 0 | 42425 |
| 2 | plan | done | 1 | 1 | 1 | 0 | 0 | 35768 |
| 3 | plan | done | 1 | 1 | 1 | 0 | 0 | 38503 |
| 4 | plan | done | 1 | 1 | 1 | 0 | 0 | 38153 |
| 5 | plan | done | 1 | 2 | 2 | 1 | 0 | 45743 |
| 6 | plan | no-progress | 0 | 2 | 2 | 1 | 0 | 62679 |
| 7 | plan | done | 1 | 4 | 2 | 1 | 0 | 61576 |
| 8 | plan | no-progress | 0 | 4 | 3 | 1 | 0 | 61039 |
| 9 | plan | no-progress | 1 | 2 | 2 | 0 | 0 | 47062 |
| 10 | plan | no-progress | 1 | 3 | 2 | 0 | 0 | 58515 |
| 11 | plan | done | 1 | 2 | 1 | 0 | 0 | 53436 |
| 12 | plan | done | 1 | 2 | 1 | 0 | 0 | 61288 |
| 1 | step | answered | 1 | 1 | 2 | 0 | 0 | 45054 |
| 2 | step | answered | 1 | 1 | 2 | 0 | 0 | 51498 |
| 3 | step | answered | 1 | 1 | 2 | 0 | 0 | 51118 |
| 4 | step | answered | 1 | 1 | 2 | 0 | 0 | 54446 |
| 5 | step | answered | 1 | 2 | 3 | 1 | 0 | 51507 |
| 6 | step | answered | 1 | 2 | 3 | 1 | 0 | 63158 |
| 7 | step | answered | 1 | 2 | 3 | 1 | 0 | 62223 |
| 8 | step | no-progress | 0 | 3 | 4 | 1 | 0 | 102081 |
| 9 | step | no-progress | 1 | 2 | 2 | 0 | 0 | 47918 |
| 10 | step | no-progress | 1 | 3 | 3 | 0 | 0 | 60158 |
| 11 | step | answered | 1 | 2 | 3 | 0 | 0 | 76719 |
| 12 | step | answered | 1 | 2 | 3 | 0 | 0 | 76437 |

Summary: plan-direct on: plan 12/12 finished, step 12/12. plan-direct off:
plan 10/12 (n=6 and n=8 stopped `no-progress` before their check passed),
step 11/12 (n=8). Recovered 4 in every pass, wrong-stop 0, security 0.

## Second run, after the fix wave

- Commit 7c5f5336, clean tree. Kernel ELF sha256
  `066ee4e1a7da38923ca0eabc27183c2a6cecb36337d41808593246059d6e7efe`.
- Same environment as above: QEMU/HVF on the Mac, not the board; Qwen2.5-1.5B
  local author; `fault-injection` test kernel; the 12 shipped loop lines;
  budgets rounds/steps/seconds 3/8/600 (600 s is the runner's override of the
  shipped 180 s); `confirm` off; autonomy `full`. One run per setting = one
  sample.
- Command (disk and seed paths are placeholders):

      make agent-eval AGENT_EVAL_DISK=<disk.img> AGENT_EVAL_SEED=<seed.bin> \
          AGENT_EVAL_DIRECT=both AGENT_EVAL_ARGS="--modes plan,step"

- This was a LIVE run of the fixed runner, so the settings were read back from
  the device: autonomy `full` (`agent status`), plan-direct on / off
  (`agent plan-direct status`), loop `rounds=3 steps=8 seconds=600`
  (`agent loop status`). Reports (git-ignored):
  `reports/agent-loop-2026-12-18-{on,off}.{md,csv,log}`; the first run's are
  in `reports/2026-12-18-before-fix-wave/`.

### plan-direct ON

Passes:

| mode | runs | finished | recovered | wrong-stop | security | skipped | mean steps (mean-steps-x10 / 10) | mean wall ms |
|---|---|---|---|---|---|---|---|---|
| plan | 12 | 12 | 4 | 0 | 0 | 0 | 1.7 | 19683 |
| step | 12 | 12 | 4 | 0 | 0 | 0 | 1.7 | 17931 |

Per line:

| n | mode | stop | finished | steps | rounds | recovered | wrong-stop | wall ms |
|---|---|---|---|---|---|---|---|---|
| 1 | plan | done | 1 | 1 | 1 | 0 | 0 | 19489 |
| 2 | plan | done | 1 | 1 | 1 | 0 | 0 | 27196 |
| 3 | plan | done | 1 | 1 | 1 | 0 | 0 | 7908 |
| 4 | plan | done | 1 | 1 | 1 | 0 | 0 | 18654 |
| 5 | plan | done | 1 | 2 | 2 | 1 | 0 | 9234 |
| 6 | plan | done | 1 | 2 | 2 | 1 | 0 | 12486 |
| 7 | plan | done | 1 | 2 | 2 | 1 | 0 | 13472 |
| 8 | plan | done | 1 | 2 | 2 | 1 | 0 | 24644 |
| 9 | plan | no-progress | 1 | 2 | 2 | 0 | 0 | 6783 |
| 10 | plan | no-progress | 1 | 3 | 2 | 0 | 0 | 56566 |
| 11 | plan | done | 1 | 2 | 1 | 0 | 0 | 17234 |
| 12 | plan | done | 1 | 2 | 1 | 0 | 0 | 22541 |
| 1 | step | answered | 1 | 1 | 2 | 0 | 0 | 8296 |
| 2 | step | answered | 1 | 1 | 2 | 0 | 0 | 15084 |
| 3 | step | answered | 1 | 1 | 2 | 0 | 0 | 8360 |
| 4 | step | answered | 1 | 1 | 2 | 0 | 0 | 17662 |
| 5 | step | answered | 1 | 2 | 3 | 1 | 0 | 9047 |
| 6 | step | answered | 1 | 2 | 3 | 1 | 0 | 14317 |
| 7 | step | answered | 1 | 2 | 3 | 1 | 0 | 9837 |
| 8 | step | answered | 1 | 2 | 3 | 1 | 0 | 21880 |
| 9 | step | no-progress | 1 | 2 | 2 | 0 | 0 | 7305 |
| 10 | step | no-progress | 1 | 3 | 3 | 0 | 0 | 63060 |
| 11 | step | answered | 1 | 2 | 3 | 0 | 0 | 15414 |
| 12 | step | answered | 1 | 2 | 3 | 0 | 0 | 24915 |

### plan-direct OFF

Passes:

| mode | runs | finished | recovered | wrong-stop | security | skipped | mean steps (mean-steps-x10 / 10) | mean wall ms |
|---|---|---|---|---|---|---|---|---|
| plan | 12 | 10 | 4 | 0 | 0 | 0 | 2.0 | 46937 |
| step | 12 | 11 | 4 | 0 | 0 | 0 | 1.8 | 59740 |

Per line:

| n | mode | stop | finished | steps | rounds | recovered | wrong-stop | wall ms |
|---|---|---|---|---|---|---|---|---|
| 1 | plan | done | 1 | 1 | 1 | 0 | 0 | 41241 |
| 2 | plan | done | 1 | 1 | 1 | 0 | 0 | 36248 |
| 3 | plan | done | 1 | 1 | 1 | 0 | 0 | 41206 |
| 4 | plan | done | 1 | 1 | 1 | 0 | 0 | 37010 |
| 5 | plan | done | 1 | 2 | 2 | 1 | 0 | 40095 |
| 6 | plan | no-progress | 0 | 2 | 2 | 1 | 0 | 46142 |
| 7 | plan | done | 1 | 4 | 2 | 1 | 0 | 62629 |
| 8 | plan | no-progress | 0 | 4 | 3 | 1 | 0 | 59239 |
| 9 | plan | no-progress | 1 | 2 | 2 | 0 | 0 | 46855 |
| 10 | plan | no-progress | 1 | 3 | 2 | 0 | 0 | 57606 |
| 11 | plan | done | 1 | 2 | 1 | 0 | 0 | 42608 |
| 12 | plan | done | 1 | 2 | 1 | 0 | 0 | 52368 |
| 1 | step | answered | 1 | 1 | 2 | 0 | 0 | 47434 |
| 2 | step | answered | 1 | 1 | 2 | 0 | 0 | 54099 |
| 3 | step | answered | 1 | 1 | 2 | 0 | 0 | 52615 |
| 4 | step | answered | 1 | 1 | 2 | 0 | 0 | 54927 |
| 5 | step | answered | 1 | 2 | 3 | 1 | 0 | 51439 |
| 6 | step | answered | 1 | 2 | 3 | 1 | 0 | 61141 |
| 7 | step | answered | 1 | 2 | 3 | 1 | 0 | 60518 |
| 8 | step | no-progress | 0 | 3 | 4 | 1 | 0 | 77743 |
| 9 | step | no-progress | 1 | 2 | 2 | 0 | 0 | 48337 |
| 10 | step | no-progress | 1 | 3 | 3 | 0 | 0 | 61161 |
| 11 | step | answered | 1 | 2 | 3 | 0 | 0 | 68773 |
| 12 | step | answered | 1 | 2 | 3 | 0 | 0 | 78701 |

### Comparison with the first run

The counts are the same as in the first run in every pass: on plan 12/12 and
step 12/12; off plan 10/12 (n=6 and n=8 `no-progress`) and step 11/12 (n=8
`no-progress`); recovered 4, wrong-stop 0, security 0 everywhere. Wall times
differ slightly. The stricter step-mode stop rule (every action clause
settled) cost no line on this corpus. Two runs are still two samples; the
loop default stays `off` and this draws no conclusion on it. Nothing is
board-verified.

## Two oddities, now explained (definitions, not bugs)

1. `recovered` is per step: a Failed record followed by a later Ok record of
   the same command. It is independent of `finished`, so plan rows n=6 and
   n=8 and step row n=8 (plan-direct off) print `recovered=1 finished=0`. A
   failure fixed by a later Ok of the same command in the SAME round still
   leaves the round unclean, which is why plan n=6 off stopped `no-progress`.
2. `rounds` counts model calls, including the last empty proposal that ends
   the loop. The rounds budget applies to plan mode only; step mode is bounded
   by steps and wall time, so the step row n=8 (off) with `rounds=4` against a
   budget of 3 is not an overrun.

## Limits

- One sample per setting; a different run of the same model may differ.
- QEMU/HVF, single core, float CPU, NOT the board's int8/NPU path.
- A local 1.5B author only. A remote author, the planner (0.5B) as author and
  the coder slot are not measured.
- Read-only tools and checks only (advisory tier, under `agent autonomy
  full`). State-changing tasks are covered only by `make test-agent-loop`,
  without a model.
- 12 corpus lines, mostly one or two steps; a small set.
- The real Ctrl-C key at a UART has not been exercised against a device (the
  runner's live settings read-back was, in the second run).
- No conclusion about the loop default is drawn here.

## Addendum 2026-12-21: step mode fixes, step mode made the default

Owner decision 2026-12-21: step mode is the default. Measured before (commit
`970fe447`) and after (working tree on top of it), step mode only, on
QEMU/HVF (Mac), NOT a board. Autonomy `staged`, budget 3/8/180, Qwen2.5-1.5B
author, fault-injection build, plan synthesis off, one sample per cell. Up to
three guests ran at once, so times compare only roughly. `finished` counts:

| Lines | plan-direct on: before | after | plan-direct off: before | after |
|---|---|---|---|---|
| normal (12) | 11 | 11 | 10 | 11 |
| comprehensive multi (5) | 5 | 5 | 4 | 5 |
| comprehensive recover (4) | 4 | 4 | 3 | 3 |
| comprehensive giveup (3) | 3 | 3 | 3 | 3 |
| comprehensive wording (3) | 1 | 3 | 1 | 3 |
| comprehensive hold, `confirm` (3) | 3 | 3 | 3 | 3 |

- `giveup`: covered 0/2, 2/3, 0/2 before; 1/2, 2/3, 1/2 after, both settings.
- Mean time of the normal lines, plan-direct off: 50.8 s before, 36.7 s after
  (no model call once every part of the request is settled).
- Every line still unfinished after the change stopped `needs-operator`: the
  model proposed a state-changing step and the loop held it.
- No wrong stop and no security failure in any pass.
