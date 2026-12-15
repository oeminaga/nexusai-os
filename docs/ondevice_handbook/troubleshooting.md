# Troubleshooting

## Console answers are garbage / repetitive / off-topic

Work this checklist in order:

1. `llm route` — confirm which model actually answered. After a reboot the
   remote config may be gone (per-boot FS key) and chat silently falls back
   to the local model. `llm remote status` shows the truth.
2. `llm verify` — CRC32 the loaded pack through the engine read path and
   compare with the host-side pack CRC. Byte-perfect weights exonerate the
   storage path.
3. `llm sampling status` — the loop-breaker penalty (1.1) is on by default
   (rep_penalty_milli=1100).  If it shows 1000 someone turned it off;
   restore with `llm sampling 0 0 1000 1100`, or try 1200 if loops persist.
4. `agent chat reset` — one degenerate reply is replayed from conversation
   history into every later turn and gets parroted. Clear the memory
   (no reboot needed) and retry.
5. `llm infer 200 <same question>` — raw inference bypasses all agent
   scaffolding. If raw output is clean, the issue is in prompt/history;
   if it loops too, it is the model/sampling.

## Slow LLM responses

- `npu status` — check npu_matvec vs cpu_matvec counters and us_per_token.
- `npu offload on` — route LLM matmuls to the NPU (RK3588).
- First token after a model load pays weight-cache staging; later turns are
  faster. `llm resident status` — allow-paging streams weights from SD and
  is ~50x slower; prefer require when RAM allows.

## Model load failures

- `llm model list` — is the slot registered with the right path/profile?
- Transient SD read failures happen on the first big read after boot;
  retry `llm open selected` once.
- `llm verify` after a successful load confirms the pack data.

## Planner problems

- `llm planner status` — planner configured? loaded?
- `agent plan bench verbose` — see exactly what the author was asked and
  what it replied, per corpus request.
- A planner that cannot pass the bench (>= 8/10) should not author plans;
  deselect it and the primary takes over.

## Still stuck

- `status` — aggregate health (fs/security/npu/ota/llm/agent).
- `agent workflow run scan` — threat scan.
- Logs: `/var/log/`; agent actions are journaled to the audit chain.
