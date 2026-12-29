---
name: nexusai-models
description: Manage the AI models on a NexusAI OS device or image - list, select, load, unload, verify and switch the language model, planner or coder model, set up a remote model endpoint, choose which models a board image carries, and diagnose a model that does not load, is slow or gives bad answers. Use for "which model is running", "switch the model", "add a model to the image" and similar requests.
---

# Managing models on NexusAI OS

Work in the NexusAI OS repository root. To convert, quantize or train a model
use `nexusai-model-dev`; to call a model from an app use `nexusai-ai`.

References: `docs/ondevice_handbook/models.md` (daily use),
`docs/ondevice_handbook/remote.md` (remote endpoints),
`docs/architecture/llm-runtime.md` (every `llm` verb, formats, memory). Never
invent a verb: use the ones listed there.

## What runs where

| Role | Serves | Verbs |
| --- | --- | --- |
| Primary | chat, `llm infer` | `llm model ...`, `llm open`, `llm unload` |
| Planner | agent plans | `llm planner ...` |
| Coder | script and window writing | `llm coder ...` |
| Remote | chat and agent turns, by priority | `llm remote ...`, `llm priority ...` |
| Speech to text | `listen`, Python `voice` | `listen status`, `listen load <lba>` |
| Vision (`.nxgraph`) | `ai nxgraph run`, Python `nn`, `detect` | `detect status` |

Only one of each language-model role is loaded at a time.

## Look first

These device commands read only. Start with `llm route`: it says which model
serves each job.

```text
llm route
llm model list
llm status
llm planner status
llm remote status
```

From the host, open the device console over SSH as described in
`docs/development/remote-developer-tool.md`.

## Change the loaded model

Loading, unloading and switching interrupt the device's chat and agent.
Confirm the device and the change with the user first; an explicit request
for that change on a named device is the confirmation.

```text
llm unload
llm model select <slot>
llm open selected
llm verify
llm infer 32 <a short prompt>
```

- **Unload before opening another model.** Opening over a loaded one has hung
  a board.
- `llm verify` prints a CRC-32 of the pack as the device reads it. Compare it
  with the pack file's CRC-32 on the host.
- `llm infer` skips the agent, so it is the cleanest check of the model.
- On a default board image, settings saved on the device are lost at reboot,
  because the file system gets a new key at every boot. A lasting choice is
  made when the image is built.

## Remote models

The operator types the key on the device: `llm remote key <api_key> [model]`,
or `llm remote configure ...` for Azure. Never ask for a key in the chat, put
one in a file, a command you run or an image, or print one.

The default priority is `remote-first`: once a remote model is configured,
chat text leaves the device. Tell the user this, and offer
`llm priority local-only` when the text must stay on the device. The `^T` Ask AI
panel of the on-device editor uses the local coder model for `.py` files when
one is loaded. Do not turn off the HIPAA gate or server certificate checks to
make a connection work.

## Models in a board image

`make help` lists the model targets; the Makefile holds the variables.

```bash
make download-qwen25-coder15 pack-qwen25-coder15
make image-orangepi-5b-full LLM_REAL_FLAT_PACK=.state/<model>.nxllm
```

- `LLM_REAL_FLAT_PACK` is the primary. `MOE_PLANNER=0` and `MOE_CODER=0` leave
  out the planner and coder, and `MODELS=0` with `make flash` leaves out all.
- Never place a pack at a disk address by hand. The image recipe checks that
  packs, the KV region and the file system do not overlap.
- After changing a model, or anything under `.agents/nexusai/`, the saved
  prompt cache (KV seed) is stale: run `make gen-kv-seed-mac` on a Mac, about
  25 minutes. Read `docs/architecture/kv-seed.md`. Do not use
  `KV_SEED_ALLOW_STALE=1` unless the user asks.
- `make flash` erases an SD card. Run it only when the user asked for it and
  confirmed the disk.
- Check the model's licence before it goes into an image that is given away.

The Orange Pi 5 Plus card can carry two more models; the 5B card cannot:

| Model | Targets | On the device |
| --- | --- | --- |
| Qwen3-4B | `make download-qwen3-4b pack-qwen3-4b` | `llm model select 5` |
| BitNet 2B, ternary | `make download-bitnet-2b pack-bitnet-2b` | `llm model select 6` |

`make flash BOARD=orangepi-5-plus` adds each pack that exists. A new pack moves
the card's file system, so files from an older card are not kept: tell the user
first. Both read a prompt token by token, so long prompts start slowly. Memory,
speed and limits: `docs/architecture/llm-runtime.md`.

## When something is wrong

| Symptom | Check |
| --- | --- |
| Will not load, "resident" or budget message | `llm status`; the pack must fit in half of `llm budget` |
| Answers got worse after a reboot | `llm route`, `llm remote status`: the remote settings may be gone |
| Slow | `llm status` for the NPU state; `npu offload` may be off |
| Repeats itself | `llm sampling status` |
| Nonsense | `llm verify`, then `llm infer` with a short prompt |

Change one thing at a time and measure again.

## Finish with evidence

Report which model serves which role now, the commands run and their output,
and what was not tested. A speed or quality figure needs the device, the model
and the prompt beside it. A QEMU result is not a board result.
