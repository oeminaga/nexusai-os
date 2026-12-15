# MoE stacked-expert NPU dispatch — design

Date: 2026-11-15. Status: approved by the operator in session (short design).

## Intent

OLMoE decodes at ~4.6 tok/s on the 5B with attention and classifier on the
NPU; 185 of 215 ms per token is expert matvecs on the CPU. The expert NPU
mode exists (`npu moe-experts on`) but measured no faster (2026-11-09): the
wall is the fixed cost per call, ~0.8 ms x 256 expert calls per token. Make
the experts cheaper per call and fewer calls per token.

## Findings (survey of the dispatch code, 2026-11-15)

- Expert mode default is 0 (CPU). Mode 1 dispatches each expert slice as ONE
  task on NPU core 0, one submit per call; cores 1 and 2 are idle for experts.
- `job::submit_group_and_wait` accepts up to three independent jobs, one per
  core, each with its own fully patched regcmd. The int8 request type above
  it exposes one weight buffer, one input, one output.
- More than two tasks per core per strobe has never completed on the board
  (int4 experiments); three per submit is the proven ceiling.
- Per call: reset pulse (all six soft-reset lines), IOMMU prepare (re-arm =
  DTE write + IOTLB zap + enable poll when bank state is gone), scratch
  lease, blob lookups, input copy + clean, busy-poll for completion.
- A reset before every job is REQUIRED (reset-once wedged the second
  dispatch of every shape, board 2026-07-04). Which of the six lines it
  needs is unverified; so is whether the reset is what drops IOMMU state.
- Blobs are geometry-only (addresses patched per task) and exist for
  2048x2048 (fused gate+up), 1024x2048, 2048x1024.

## Design

1. Measure first: `npu reset-mask [full|core|bus|<hex>]` selects which reset
   lines the per-dispatch pulse toggles (default full = unchanged). Board
   A/B: correctness (`llm npu-validate`, `llm infer`), IOMMU re-arms per
   token (`iommu status`), tok/s. Tells us what a wave will cost and may
   speed every NPU path.
2. Driver: a stacked int8 entry point taking N same-geometry tasks, each
   `{weight_iova, input_offset, output_offset}`; one lease, one input copy,
   one reset/prepare, waves of three jobs across the three cores.
3. Engine: per layer, gather the eight routed experts' staged slices and
   issue two stacked calls — gate/up (shared input) and down (one input per
   expert at offsets in one buffer); dequantize per expert as today.
4. Opt-in `npu moe-experts stack` + a board selftest: stacked result ==
   one-at-a-time result, bit for bit. Default stays CPU until measured.

## Constraints and risks

- Board-only verification (QEMU has no NPU).
- A failed grouped submit disables three-core dispatch for the boot (dense
  paths included): the selftest runs before the mode is trusted.
- Same geometry within a wave (mixed-geometry groups are disabled after a
  board corruption).
- All eight experts must be staged and mapped; the IOVA aperture (768 MiB)
  is smaller than the staging budget (1 GiB) — cap the budget to it.

## Expected gain (estimate, not a measurement)

16 single-core calls per layer become 6 three-core waves. If a wave costs
about one call, expert time falls from ~150 ms to ~65 ms per token: OLMoE
near 8-9 tok/s. Step 1 decides how real that is.
