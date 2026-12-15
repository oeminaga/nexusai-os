# Models: local registry, planner slot, verification

## Concepts

- **Primary model**: the selected registry slot. Serves `llm infer`, console
  chat (local route), and plan authoring when no planner is configured.
- **Planner slot**: an optional second model reserved for authoring agent
  plans (`llm planner select <slot>`). Faster planning; never replaces the
  primary. The planner is a SECOND slot — do not register it over slot 0.
- **Remote**: an OpenAI-compatible/Azure endpoint. Never baked into the
  image; configured at runtime (see `handbook show remote`).

## Everyday commands

- `llm route` — one-screen answer to "which model serves chat / plans /
  bench right now", plus priority and sampling. Start here when behavior
  changes unexpectedly.
- `llm model list` — registry slots (path, profile, ctx).
- `llm model select <slot>` then `llm open selected` — switch primary.
- `llm status` — loaded model, geometry, decode stats.
- `llm verify` — CRC32 over the whole pack through the engine's own read
  path. Compare against the host-side pack CRC to convict/exonerate the
  stored weights before debugging anything else.
- `llm infer <max_tokens> <prompt>` — raw local inference, bypasses all
  agent scaffolding. The cleanest "is the model healthy?" test.

## Planner

- `llm planner open` is the whole setup: with none configured it
  auto-selects + persists the smallest non-chat slot (2026-10-10).
  `llm planner select <slot>` / `none` stay explicit overrides.
- A configured planner authors plan turns and `agent plan bench`
  (lazy-loaded). Scripts: `script run` a file holding `llm planner open`.

## Sampling and repetition loops

Greedy decoding without a repetition penalty makes small Q4 models loop
("The answer text is..." repeated).  The engine therefore boots with
greedy + 1.1 penalty ON (`temp=0 topk=0 topp=1000 rep_penalty=1100`) —
no randomness, and prompt tokens are never penalized, so plan JSON keeps
its structural tokens.

- `llm sampling status` — show current values.
- `llm sampling 0 0 1000 1000` — restore penalty-free historic greedy.
- `llm sampling 0 0 1000 1200` — stronger penalty if loops still appear.

Sampling is runtime-only state; a manual change resets at reboot.
