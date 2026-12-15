# KV cache and the KV seed

Operator explanation. For the build recipe see `README.md` (KV seed bullet);
the region layout is `src/kernel/kv_raw_region.rs`.

## What "KV" is

A transformer language model reads a prompt token by token. For every token and
every layer it keeps two vectors, a **key** and a **value**. Later tokens
attend to those vectors to "look back" at what came before. That store is the
**KV cache**.

Without it the model would recompute every earlier token for each new one.
With it, only the new token is computed. Building the cache for a prompt that
has not been seen is called **prefill**.

## Why the device needs a saved copy

NexusAI OS drives its on-device model with long, fixed system prompts: GUI
synthesis, the plain-script prompt, the first-gate requirement extractor, the
GUI gate and the agent planner. Their text is data under `.agents/nexusai/`.

On the Orange Pi 5B, prefill runs one token at a time (M=1 GEMV, about 335 ms
per token). A cold prefill of these prompts takes minutes. Because the prompts
never change between requests, their KV cache can be computed once, saved, and
loaded at boot instead.

## The six arms

The seed holds one snapshot ("arm") per system prompt:

| Arm | Model | Prompt |
|---|---|---|
| `gui` | primary 1.5B | GUI synthesis (NXUI) |
| `plain` | primary 1.5B | plain-script synthesis |
| `gate` | primary 1.5B | first-gate requirement extractor |
| `gate-planner` | planner 0.5B | gate for the planner |
| `gate-gui` | planner 0.5B | focused GUI route gate |
| `plan` | planner 0.5B | agent planner |

All six live in one 384 MiB raw region, `kv-region.bin`, ending at the EFS2
base on the boot media. A snapshot is pinned to its model's manifest path
`disk-blob:<LBA>`, so the LBAs used when baking must equal the board image's.

## At boot

The device restores the cache into RAM and skips prefill. A prompt with no
cached prefix never triggers a prefill by itself (`agent synth auto` is off by
default): the request falls back to the deterministic templates at once and the
notice states the cost. `agent synth warm` pays the prefill explicitly and
reports whether the result was PERSISTED or RAM-only.

## Why a seed goes stale

A snapshot is only valid for the exact prompt text it was computed from. The
seed records a digest of the planner data (prompts, tools, skills, router,
medical data). The image build **refuses** a seed whose digest differs
(`KV_SEED_ALLOW_STALE=1` overrides). Snapshots also bind the token ids to the
tokenizer; bump `llm_engine::PREFIX_IDS_TOKENIZER_EPOCH` whenever a tokenizer
change could encode the same text differently.

Re-bake after **any** change under `.agents/nexusai/`, including
`.agents/nexusai/medical/` (units, settings schema, presets, signals).

## Re-baking

```bash
make gen-kv-seed-mac    # ~25 min on Apple Silicon; writes .state/kv-region.bin
```

It boots both models under QEMU with HVF on the Mac, warms the six arms,
exports them over the console and writes the region plus
`kv-region.bin.meta.json` (the digest and primary LBA). Needs the packs
`.state/qwen25.nxllm` and `.state/qwen25_05b.nxllm` and the pinned MicroPython
tree. The host-computed snapshot carries a backend tag (0x80); the board
accepts it, relaxing only the numeric-path pin (float CPU versus int8 NPU
drift).

`make flash` for the 5B `llm` images re-bakes automatically when the seed is
missing or stale (`KV_SEED=auto`). Take a seed from a board that has warmed
its own card with `make export-kv-region EXPORT_DEV=/dev/rdiskN`.

## Integrity

The region is checksum-protected, not authenticated: under the default
per-boot random filesystem key there is no stable secret to sign with. An
offline write to the card is out of scope in `SECURITY.md`. With a
provisioned filesystem key the authenticated EFS2 file is used instead.
