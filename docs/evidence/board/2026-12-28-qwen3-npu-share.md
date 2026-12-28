# Qwen3-4B: NPU and CPU on every layer

Board: Orange Pi 5 Plus, 32 GB. Model: Qwen3-4B-Instruct-2507, Q4 pack, model
slot 5. Date: 2026-12-28. Source: console output pasted by the operator; the
running kernel's commit was not read back.

**Result: all 36 layers are shared and decoding is about 13 % faster (one run
each). `llm npu-validate all` has not been run on the board.**

| | Whole matrices (before) | NPU shares (`31c214a4`) |
|---|---|---|
| Time per token | 165.7 ms | 147.1 ms |
| Decode speed | 6.03 tok/s | 6.79 tok/s |
| Layers using NPU and CPU | about 24-25 of 36 | 36 of 36 |
| Weights in NPU memory | 2497 MiB (732 high) | 2019 MiB (226 high) |

Both runs: `llm infer 60 Explain what the heart does.` The "before" run had the
prompt cache off. The memory figure of the old kernel comes from an earlier load
the same day.

## Console output, new kernel

```
llm: ms_per_tok=147.1 tok_per_sec=6.79
npu pool: hybrid ON -- FFN gate/up split NPU+workers; splits=420 not_concurrent=0 npu_rows=10240 cls_rows=98304 cls_splits=15 down_rows=960 down_splits=420 wo_rows=768 wo_splits=420 qkv=on qkv_splits=444
npu pool: share target=571 live=571 splits=28767 not_concurrent=144 staged=2019 MiB high=226 MiB
```

A pass through the model is 144 splits (36 layers x 4 matrix groups), so 28767
splits are about 200 passes. `not_concurrent=144` is one pass in which the CPU
rows were computed after the NPU's; its cause was not looked into.

The answer was sensible. Its wording differs a little from the old kernel's.

## The old kernel's split settings made no difference

Same prompt, whole matrices, one run each:

| Setting | Time per token |
|---|---|
| default | 165.7 ms |
| `npu pool hybrid rows 9792` | 168.8 ms |
| and `down 1344` | 168.0 ms |
| and `down 1536` | 167.4 ms |

## Open

- `llm npu-validate all`: expected PASS with `served=36/36` on each line.
- Other shares: `npu pool hybrid share 500` and `640`, then `llm unload`,
  `llm model select 5`, `llm open selected`. The default of 571 (4/7) is the
  best value of the 1.5B model, not a measurement of this one.
- Repeated runs; every figure above is a single run.
