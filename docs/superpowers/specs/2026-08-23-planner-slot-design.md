# Dedicated Planner Slot — Qwen2.5-0.5B Plans, Qwen2.5-1.5B Answers

Date: 2026-08-23
Status: draft for review
Scope: agent-v2 follow-on. A second, always-resident small model authors
the ≤6-step plan-DAG manifests and plan-report synthesis; the primary
model keeps serving chat answers, RAG summaries, and `llm infer`.

## Problem (evidence-backed)

Plan turns are LLM-authored on-device (no-fallback policy, 2026-08-23:
the keyword heuristic silently dropped "query the rag for prostate
cancer guidelines" and was removed as a fallback). With the primary
Qwen2.5-1.5B doing the authoring, a plan turn costs ~40–60 s (146 ms/tok
decode = 6.83 tok/s, plan prompt ~500–700 tok after the filtered
catalog, plan JSON ~100 tok). Operator ruled: find a smaller model for
the top-6-step planner. Per-turn model swapping is net negative (each
`llm open` reload > the planning time saved), so the small model must be
co-resident.

## Model choice

**Qwen2.5-0.5B-Instruct q4** — same arch family (arch kind, RoPE, GQA)
and same tokenizer/vocab (151936) as the loaded 1.5B, so the packer
(`gguf_to_nxllm.py`, pack v3 card name), chat template, and NPU int8
dispatch path work unchanged. Dims: hidden 896, layers 24, heads 14/kv 2
(head_dim 64), ffn 4864. ~⅓ the weights of 1.5B → decode ≈ 18–20 tok/s
projected; plan turn ≈ 15 s.

## Memory layout (the hard constraint)

NPU int8 staging caches MUST be u32-addressable (NPU DMA regs are
32-bit) → low heap only. Today's low heap (ceiling 0xD000_0000 =
3.25 GiB): 1.5B resident pack 1.12 GiB + 1.5B int8 cache 1.09 GiB +
working set ~0.6 GiB ≈ 2.8 GiB. Adding 0.5B (pack ~0.35 GiB + int8
cache ~0.4 GiB + KV ~12 MiB) = ~3.65 GiB → **does not fit**. Raising
the ceiling further collides with the frame-allocator/FB carve-outs.

Resolution: resident PACKS are CPU-only readers → move them to the
high-DRAM MODEL_HEAP ([4 GiB, ram_end), the already-root-caused
2026-07-04 enabler: region was allocated while UNMAPPED; fix is mapping
it). Low heap then holds only the two int8 caches (~1.5 GiB) + working
set — comfortable, and 3B/4B alt-models inherit the same fix.

## Milestones

**M0 — 0.5B as a catalog model (no engine changes).**
- ~7 int8 geometries added for the 896-col family: (896,896) q/o,
  (128,896) k/v, (4864,896) gate/up, (896,4864) down, classifier chunks
  (8192,896)+(4480,896) — vocab 151936 = 18×8192+4480, same split the
  1.5B classifier uses via `int8_split_rows_for_dispatch`; plus 3-core
  slice shapes mirroring the 1.5B set. `make gen-rknpu-int8-blobs`.
- Pack `qwen25_05b.nxllm` (v3, card name "qwen2.5-0.5b-instruct-q4"),
  register in flash manifest + a free model-registry slot (4 max, 2 used).
- Board standalone verify: `llm model select` → `llm open selected` →
  `llm verify` (record golden CRC) → `llm infer` tok/s baseline.
- Board measurement: free-heap headroom after the 1.5B load, to confirm
  the layout math above before any refactor.
- Value even if later milestones stall: this IS the "swap default to
  0.5B" fallback option, and proves pack+blobs end-to-end.

**M1 — high-DRAM MODEL_HEAP enabler (prerequisite).**
- Map [4 GiB, ram_end) Normal-WB XN on rk3588 (8 GB board → 4 GiB
  window; clamp to trained DDR size, never assume 16 GB).
- Sweep-validate the mapping (write/readback across the window — the
  2026-07-04 corruption regression test).
- Route resident-pack allocations to MODEL_HEAP; int8 staging caches
  and every DMA-visible buffer stay low-heap. Re-verify 1.5B: golden
  CRC 0x6C600A1B unchanged, tok/s unchanged, no OOM.

**M2 — engine planner slot.**
- `EngineState` gains a second `LoadedModel` slot (`planner`); per-slot
  int8 weight-cache staging and KV cache; the engine lock serializes
  inference globally (plan turns are sequential — no concurrency work).
- `llm_runtime`: `planner=<slot>` persisted in llm.conf; raise-only boot
  seeding NOT applied (planner is explicit operator choice).
- CLI: `llm planner select <n> | open | status | unload`; `llm status`
  reports both slots.

**M3 — plan glue + quality gate.**
- `console_plan_infer_local` (and synthesis) infer on the planner slot
  when open, else the primary slot; no-fallback semantics unchanged;
  lazy-load extends to the planner slot.
- Plan-quality gate before making 0.5B the default author: 10 canned
  action requests (host-side prompt corpus, board-run); ≥8 must yield
  manifests that pass parse + ≤6-step cap + tools-allowed. Below the
  bar: planner slot stays opt-in (`llm planner select`), 1.5B remains
  the default author, and the result is journaled + documented.
- Board A/B: plan-turn latency 1.5B-author vs 0.5B-author on the
  firewall+rag sentence.

## Success criteria

- Plan turn (firewall+rag sentence) end-to-end < 20 s with both models
  resident (excludes first-boot lazy load).
- Chat/RAG answer path: zero regression (same model, same tok/s ±5%,
  golden CRC intact).
- No OOM at boot or during either model's load; `llm status` shows both
  residencies loudly (same format as the 1064/1064 MB line).
- Ctrl-C, no-fallback aborts, and Staged autonomy gating behave
  identically regardless of which slot authored the plan.

## Non-goals

Speculative/draft-model decoding; a third slot; remote-planner changes;
moving chat or RAG summarization to the 0.5B; TTS/other engine users;
16 GB-board enablement beyond the clamp.

## Risks

- 0.5B plan-JSON discipline is unproven → M3 quality gate + opt-in
  fallback posture; the strict parser and no-fallback aborts bound the
  blast radius.
- High-DRAM mapping regressions (2026-07-04 history) → M1 sweep gate
  before any allocation lands there.
- Heap-math surprises → M0 measures real headroom before M1/M2 start.
