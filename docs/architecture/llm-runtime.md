# LLM Runtime

## Supported Model Families

The runtime now targets the TOP-5 small open-source models through one shared
decoder, dispatching per family on the pack v2 `ModelArch` descriptor block:

| Family | `arch_kind` | tokenizer (`tokenizer_kind`) | act_fn  | norm                | SWA window | softcaps (attn / final) | tie embeds |
|--------|------------:|------------------------------|---------|---------------------|-----------:|------------------------:|-----------:|
| TinyLlama 1.1B / Llama 1 | 1 (Llama)  | 1 (SpLlama1)     | SiLU    | RMSNorm             |          0 |                    0/0  |          0 |
| Llama 3.2 1B / 3B        | 1 (Llama)  | 4 (HfBpeLlama3)  | SiLU    | RMSNorm             |          0 |                    0/0  |          0 |
| Gemma 2 2B               | 2 (Gemma2) | 3 (SpGemma)      | GELU-tanh | RMSNorm-Gemma     |       4096 |              50000/30000 |         1 |
| Phi-3.5 mini             | 3 (Phi3)   | 2 (SpLlama2)     | SiLU    | RMSNorm             |          0 |                    0/0  |          1 |
| Qwen 2.5 1.5B            | 4 (Qwen2)  | 5 (HfBpeQwen2)   | SiLU    | RMSNorm             |          0 |                    0/0  |          1 |
| Qwen3 4B (Instruct 2507) | 7 (Qwen3)  | 5 (HfBpeQwen2)   | SiLU    | RMSNorm + per-head QK-norm | 0 |                 0/0  |          1 |
| OLMoE-1B-7B (MoE)        | 6 (Olmoe)  | 6 (HfBpeGptNeox) | SiLU    | RMSNorm + full-dim QK-norm | 0 |                0/0  |          0 |

BitNet b1.58 (`arch_kind` 8) is described under
[Ternary packs](#ternary-packs-2026-12-23).

### MoE packs (v4, 2026-11-06)

Pack **v4** appends a 16-byte MoE block after the v3 model-card name section:
`[expert_count u32][expert_used u32][flags u32][reserved u32]`, where flags
bit 0 is `norm_topk_prob` (renormalize selected routing weights to sum 1 —
Qwen-MoE style; OLMoE/Mixtral keep raw softmax weights). `expert_count == 0`
is a dense pack. `src/kernel/llm_pack_header.rs::MoeHeader` validates the
block (`1 <= expert_used <= expert_count <= 256`, reserved/flag bits zero).

For an MoE pack the v1-header `hidden_dim` is the **per-expert** FFN width
and the dense w1/w2/w3 tensor sections are replaced by, in wire order:
router `[layers*E, dim]`, gate `[layers*E*hidden, dim]`,
down `[layers*E*dim, hidden]`, up `[layers*E*hidden, dim]` — all Q4 row-32,
layer-major / expert-minor (expert `e` of layer `l` starts at row
`(l*E + e) * rows_per_expert`).  OLMoE additionally ships full-dim QK-norm
arrays (`layers * q_dim` / `layers * kv_dim`) in the same wire position as
Gemma 3's per-head ones — llama.cpp `build_olmoe` norms Q/K **before** the
head reshape, so the kernel applies one RMSNorm over the whole projection
vector (`src/kernel/llm_engine.rs`, `forward_token`).

The forward path per layer: router matvec (always CPU — 64 rows is below the
NPU staging break-even) → `llm_moe::route_topk` (stable softmax over all
experts, top-k, deterministic tie-break toward lower index) → per-expert
SwiGLU (`gate`/`up` → SiLU-mul → `down`) → weight-accumulate into the FFN
output.  Expert matvecs run on the CPU SDOT path by default (the measured
sane default: only the active experts' weights stream per token).
`npu moe-experts on` routes expert gate/up/down through
`run_moe_expert_int8`, whose per-slot staging cache is BOUNDED by an LRU
byte budget (`src/kernel/llm_moe_cache.rs`, default 256 MiB,
`npu moe-experts budget <mb>`; eviction frees the slice's DMA buffer) —
unlike the dense per-layer caches, which are uncapped and would grow to
~3072 expert slices (~6 GiB int8 on OLMoE-1B-7B).  The uncapped dense
caches never see expert slices.  Batched prefill (`npu prefill-batch`,
`llm prefill-cpu`) is dense-only — `batched_prefill_m` returns `None` for
MoE packs.

Host tooling: `tools/pack_llm_v2.py --arch olmoe` (HF safetensors with
per-expert or pre-stacked 3D expert tensors) and
`tools/gguf_to_nxllm.py` (GGUF `ffn_gate_inp` / `ffn_*_exps` mapping; expert
tensors arrive as `[expert, out, in]` after GGUF dim reversal).  MoE
conversion MUST go through the streaming builder
(`pack_llm_v2.build_pack_moe_streaming`, selected automatically when
`num_experts > 0`): the eager dict path materialises ~14 GB FP16 + ~13 GB
f32 expert stacks for OLMoE-1B-7B and froze the first conversion host into
a forced reboot (2026-11-06).  The streaming builder holds one layer-slice
at a time; byte-parity with the in-memory path is pinned by
`tests/python/test_moe_pack_streaming.py`.  The
in-kernel GGUF loader (`llm_gguf.rs`) rejects `olmoe` GGUFs via its arch
allowlist — MoE conversion is host-side only.  Bring-up without a 4.5 GB
download: `tools/gen_tiny_moe_pack.py` (deterministic 2-layer/8-expert
synthetic pack) + `make test-llm-moe`; with the real model:
`make download-olmoe && make pack-olmoe && make test-llm-moe-real`
(QEMU/HVF, 12 GB RAM image, greedy-decode determinism gate).

**Board bring-up (Orange Pi 5B):** `make image-orangepi-5b-full` (the image
`make flash` builds; the `image-orangepi-5b-moe*` names were removed
2026-11-29) builds a
UNIFIED card: dense primary (Qwen2.5-1.5B @ LBA 262144, resident) + planner
(0.5B @ 3 GiB) + OLMoE (@ 4 GiB, registered as slot 2, never auto-selected;
bake `NEXUSAI_LLM_PRIMARY_SLOT=2` via `MOE_PRIMARY_SLOT=2` to boot straight
into OLMoE).  A streamed MoE `open` skips the warmup forward — the warmup
exists to pre-stage NPU caches inside the open window, and a streamed
forward would re-read the pack through the SD window (minutes) for zero
expert-staging benefit; dense and resident models keep the warmup.
+ KV raw region + EFS2 at 8.5 GiB (`NEXUSAI_FS_SD_BASE_LBA=17825792`).
The MoE pack (4.03 GiB) exceeds the 8 GB board's 4.00 GiB high-DRAM window,
so it streams via the MoE residency carve-out: `header_is_moe` exempts MoE
packs from the require-resident refusal with a loud console note, while
dense packs keep the hard refusal that caught the 2026-08-23 silent-degrade
incident.  Expect seconds-per-token for MoE on the 8 GB board (expert
weights page from SD); a 16 GB board with `NEXUSAI_RAM_GB=16` runs it fully
resident.

Since this paragraph was written the full image also carries the coder slot
(Qwen2.5-Coder-1.5B at LBA 3145728, `MOE_CODER`), the Whisper pack (LBA
2621440) and the voice pack (LBA 2949120), and the MoE slot defaults to the
2.11 GiB Q2S pack when it has been built (`MOE_SLOT_PACK`), which is
RAM-resident on the 8 GB board (`make test-llm-moe-q2s`); the 4.03 GiB Q4
pack streams as described. With the extra MoE packs staged the EFS2 base
moves up (`MOE_FS_BASE_LBA` in the Makefile).

**Disk-layout hazard (2026-11-06):** any QEMU image that carries a pack blob
MUST stage a confined EFS2 volume below it
(`tools/stage_nexusai_fs_image.py --region-end-lba <pack-lba>`).  An
unconfined whole-device volume lets boot-time log/audit writes land inside
the pack; streamed (windowed) model reads then pull corrupted weights
mid-inference (observed as a deterministic NaN at OLMoE layer 9 — the
resident path was immunized because it reads the pack into RAM before the
writes land).


Constants are mirrored on both sides of the wire: `src/kernel/llm_model_arch.rs`
defines the enums; `tools/pack_llm_v2.py::ARCH_DEFAULTS` writes them. The
pack v2 header (`NXLLMPK1`, version=2) is a strict superset of v1: the legacy
20-u32 header is followed by a 16-u32 `ModelArch` block, so a v2 pack with
`arch_kind=Llama, act_fn=Silu, norm_kind=Rmsnorm, swa_window=0,
final_logit_softcap_x1000=0, attn_logit_softcap_x1000=0` is byte-equivalent
in decoder behaviour to the original v1 TinyLlama pack.

Key files for the dispatch path:
- `src/kernel/llm_model_arch.rs` — leaf module with `ArchKind`, `ActFn`,
  `NormKind`, `TokenizerKind` enums + `ModelArch` struct + `validate()`.
- `src/kernel/llm_numerics.rs` — `apply_softcap`, `gelu_tanh`,
  `rmsnorm_in_place` (per-norm-kind branch).
- `src/kernel/llm_pack_header.rs` — pack v1/v2 header parser.
- `src/kernel/llm_tokenizer.rs` — HF-BPE pre-tokeniser + BPE merger.
- `src/kernel/llm_gguf.rs` — GGUF metadata + tensor table parser (Track-2,
  feature `llm-gguf-direct`).
- `tools/pack_llm_v2.py` — host packer with per-arch ModelArch emission.
- `tools/gguf_to_nxllm.py` — GGUF → .nxllm v2 converter (full dequant +
  requant + audit sidecar).
- `tests/fixtures/llm/build_fixtures.py` — produces five 1-layer toy
  fixtures committed under `tests/fixtures/llm/<family>/model.nxllm`,
  exercised by `tests/python/test_family_fixtures.py`.

### Qwen3-4B

Qwen3-4B-Instruct-2507 is an optional second model for the Orange Pi 5 Plus:

```bash
make download-qwen3-4b    # 2.4 GB, pinned by sha256
make pack-qwen3-4b        # .state/qwen3-4b.nxllm, 2.85 GiB; needs about 21 GB of memory
make test-llm-qwen3       # QEMU: real pack, 12 GiB guest
```

- **On a card.** `make flash BOARD=orangepi-5-plus` carries the pack as model
  slot 5 when it exists (`QWEN3_SLOT_PACK=` leaves it out). On the board:
  `llm unload`, `llm model select 5`, `llm open selected`. `QWEN3_PRIMARY=1`
  boots it as the console model. The pack moves the card's file system
  3.25 GiB up, so a card flashed without it does not keep its files. The 5B
  card does not carry it.
- **NPU and CPU.** The whole model does not fit the memory the NPU can reach.
  The NPU therefore gets the first rows of every layer matrix and the CPU
  computes the others at the same time; the output layer runs on the CPU. `npu pool hybrid` shows the counters.
- **Measured** on a 5 Plus with 32 GB, 2026-12-28, one run: 147.1 ms per token
  (6.79 tok/s), all 36 layers shared. `llm npu-validate all` has not been run
  there. See the [board note](../evidence/board/2026-12-28-qwen3-npu-share.md).
- **Limits.** Prefill is token by token, so long prompts are slow to start.
  GGUF files of this model are not read on the device.

### Ternary packs (2026-12-23)

Models **trained** with weights of -1, 0 and +1 ("1.58-bit") run from packs
that keep those weights as they are, 2 bits each. The first one is Microsoft's
BitNet b1.58 2B4T (MIT):

```bash
make download-bitnet-2b   # 1.2 GB, pinned by sha256
make pack-bitnet-2b       # .state/bitnet-2b-t2.nxllm, 860 MiB
make test-llm-bitnet      # QEMU: real pack, compared with the reference text
```

An ordinary model cannot be converted: forcing its weights to three values
destroys it, and the packer refuses to.

- **Format.** Pack v3, `quant` = 5 (`QUANT_DENSE_T2`), dense only. A body row
  is `[f32 LE scale][cols/4 code bytes]` with `w = scale * (code - 1)`. 64
  weights share 16 bytes: weight `i` of the group is in byte `i % 16`, bits
  `2 * (i / 16)`. Row widths must be a multiple of 64. The embedding (tied
  classifier) is Q8. Kernel leaf: `src/kernel/llm_ternary.rs`.
- **Arithmetic.** Each activation vector gets one int8 scale, the quantizer
  the model was trained with. A row is one exact integer sum, so the SDOT,
  scalar and multi-core paths give identical bits (`llm ternary-selftest`).
- **Architecture.** `ArchKind::BitNet` = 8 is the Llama block plus a norm
  before `o_proj` and one before `down_proj` (two f32 sections after
  `final_rms`: `layers*q_dim`, `layers*hidden_dim`) and a squared-ReLU gate
  (`ActFn::Relu2` = 3). Chat turns are `User: ...<|eot_id|>Assistant: `.
- **Limits.** Layer weights run on the CPU only; the NPU has no 2-bit weight
  mode. Prefill is token by token, so long prompts are slow to start. GGUF
  files of these models are not read.
- **Measured** on an Orange Pi 5 Plus, 2026-12-27: correct text, 64 ms per
  token (15.7 tok/s), slower than Qwen2.5 1.5B. The faster kernel added after
  that run halves the time in QEMU on a Mac (73-74 to 36-38 ms, one core); it
  has not been timed on a board.
- **On a card.** `image-orangepi-5-plus-full` carries the pack as model slot 6
  when it exists (`BITNET_SLOT_PACK=` leaves it out). It is not the boot
  model: `llm unload`, `llm model select 6`, `llm open selected`. It moves the
  card's file system 1.25 GiB up, so a card flashed without the pack does not
  keep its files. The 5B card does not carry it.

## Runtime Shape

The LLM loader and inference path are written from scratch for this codebase. The runtime does not delegate decode, tokenization, or model execution to the generic ONNX path or to an external inference library inside the kernel.

The kernel-side decoder lives in `src/kernel/llm_engine.rs` and currently provides:
- packed-model manifest loading,
- sharded pack assembly,
- SentencePiece-style piece lookup and greedy BPE merge tokenization,
- INT4 row-wise matvec kernels,
- NPU-backed Q4 matvec offload through the shared NPU subsystem when the active backend exposes a custom primitive contract for the LLM matvec path,
- Llama-style RMSNorm, RoPE, attention, and SwiGLU decode,
- greedy next-token generation.

The control-plane and registry state remain in `src/kernel/llm_runtime.rs`.

## Packaging Flow

Host-side packer:

```bash
python3 tools/pack_llama_q4.py \
  --config /path/to/config.json \
  --tokenizer-model /path/to/tokenizer.model \
  --safetensors /path/to/model.safetensors \
  --host-out-dir .state/tinystories20m-pack \
  --edge-dir /models/tinystories20m \
  --family tinystories-llama-20m-q4
```

Dependencies:

```bash
python3 -m pip install numpy safetensors sentencepiece
```

The packer writes:
- a manifest file, for example `manifest.nxllm`
- a sequence of shard files, for example `manifest.000.bin`, `manifest.001.bin`, ...

The manifest contains the OS-visible shard paths. Upload the manifest and all shards to the matching path inside NexusAI OS.

## Kernel CLI Flow

Register the manifest path in the model registry:

```text
llm model register 0 /models/tinystories20m/manifest.nxllm small 1024
llm model select 0
```

Load and run the runtime:

```text
llm open selected
llm infer 32 hello from nexusai
```

Unload the runtime:

```text
llm unload
```

Inspect runtime state:

```text
llm status
```

Run the direct offload self-test without loading a model:

```text
llm selftest
```

The status output now reports:
- active NPU backend name,
- last offload mode: `hardware`, `emulated`, or `unavailable`,
- successful NPU matvec offloads,
- CPU fallback count.

## Operator verbs

<!-- BEGIN GENERATED: llm-verbs -->
Generated from the console help table in `src/kernel/cli.rs` by `python3 tools/docs/doc_truth.py --emit`.

| Verb | Help text |
|---|---|
| `llm status` | runtime state |
| `llm setup` | first-run model setup |
| `llm open [selected\|<manifest-path>]` | load a model |
| `llm unload` | unload the current model |
| `llm unload all` | unload model + planner, report freed memory |
| `llm infer [raw] [max_tokens] <prompt>` | generate text |
| `llm selftest` | built-in inference selftest |
| `llm enable / disable` | turn the LLM service on/off |
| `llm mode <off\|shadow\|interactive>` | agent console mode |
| `llm remote [status\|list\|key <api_key> [model]\|configure …\|select …]` | remote endpoints |
| `llm save / load` | persist LLM settings |
| `llm reload` | unload + reopen selected model (recovery) |
| `llm reset` | factory-default persisted config (no reboot) |
| `llm paging [on\|off\|status]` | weight paging |
| `llm resident [require\|allow\|status]` | resident-model policy |
| `llm budget <mb>` | memory budget |
| `llm cache [status\|on\|off\|clear\|entries <n>]` | prompt/response cache |
| `llm kvmemo [status\|on\|off\|clear\|budget <mb>]` | KV prefix memoization |
| `llm kvsnap clear` | drop captured KV prefix snapshots |
| `llm context <tokens>` | context window size |
| `llm profile <tiny\|small\|custom>` | memory profile preset |
| `llm quant [int8\|smooth [on\|off]\|status]` | quantization paths |
| `llm prefill-cpu [on\|off\|status\|selftest [planner]]` | CPU batched prefill (8-token Q4 GEMM tiles, multi-core) |
| `llm model [list\|register <slot> <path> [profile] [ctx]\|select <slot>]` | model registry |
| `llm prompt [list\|show <n>\|set <n> <text>\|set <n> --from-file <path>\|reset <n>\|reload]` | system prompts |
| `llm planner [status\|select <n>\|none\|open\|unload\|verify]` | planner model |
| `llm priority <remote-first\|local-first\|remote-only\|local-only>` | inference source priority |
| `llm context-limit <bytes> / output-limit <tokens>` | I/O clamps |
| `llm sampling [<temp_milli> <top_k> <top_p_milli> [rep_milli]\|status]` | sampler parameters |
<!-- END GENERATED: llm-verbs -->

## Avoid-recompute caches (2026-10-20)

Prefill on RK3588 is N sequential M=1 GEMV forwards at ~335 ms/token
(weight-streaming bound; batched M>1 GEMM is board-refuted and fail-closed
off — `docs/npu/BATCHED_PREFILL_GEMM.md`), so the engine's deployed strategy
is *avoiding* recompute rather than accelerating it. (That was the state on
2026-10-20. Since 2026-12-04 the M>1 INT8 regcmds are synthesised at run time
and `npu prefill-batch` arms itself per model after a bit-exact self-check;
the self-arm is board-pending, see `docs/npu/BATCHED_PREFILL_GEMM.md`.)
Three layers now exist,
and `generate()` takes the longest of what they offer
(`reuse = max(live_lcp, store_prefix, snapshot_restore_len)`):

1. **Live LCP reuse** — the KV rows still resident in the workspace from the
   previous `generate()` are reused for the longest common prefix with the
   new prompt (`kv_cached_tokens`). Free, but only helps back-to-back turns
   against the same prefix.
2. **KV prefix block store ("kvmemo")** — chain-hashed 64-token block store,
   below. Restores any previously computed prefix from RAM.
3. **Persisted declared-prefix snapshots** — `src/kernel/kv_snapshot.rs`,
   four whole-prefix slots at `/etc/agentic/kv-snapshot*.bin`. The **only**
   persisted KV; the two layers above are RAM-only and deliberately add no
   persistence surface (responses and KV may derive from PHI).

### KV prefix memoization — `llm kvmemo`

`src/kernel/kv_prefix_store.rs` (pure leaf, reuses `KvGeometry` from
`kv_snapshot.rs`; host tests `kv_prefix_store_tests`), wired into
`generate()` (~`llm_engine.rs:12238-12398`). RadixAttention semantics with
TokenChunkCache mechanics: an open-addressing flat table of fixed 64-token
blocks holding `[layer][kv_head][64][head_size]` K/V bytes, keyed by an
FNV-1a-64 chain hash.

**Soundness invariant (do not weaken):** a token's KV depends on the entire
preceding context — attention over all previous tokens plus
absolute-position RoPE — so per-token or mid-sequence reuse is unsound and
only contiguous-from-position-0 prefixes are representable. The chain hash
enforces this by construction: block *i*'s key commits to block *i-1*'s key
(and transitively to the model identity seed as block 0's parent), so an
entry can only be found by walking from position 0, and there is no API that
restores a block at a non-zero absolute start or under a different parent.

Every entry carries the backend tag live at capture; NPU-int8, CPU-f32 and
W4A4 KV bytes differ, and a restore across backends would be silent
corruption, so `resolve` rejects mismatched tags. The store lives on the
`LoadedModel`, so it parks/swaps/drops with the model and is additionally
cleared on `llm context` changes and backend-mode changes.

Budgets are hard caps, not targets (KV bytes/token = layers × kv_heads ×
head_size × 2 × f32: Qwen2.5-1.5B 56 KiB/token → 3.5 MiB/block): default
256 MiB on `npu-high-dram-model-heap` builds (~70 blocks ≈ 4,500 tokens of
1.5B KV), capped at 32 MiB elsewhere to protect the 2.81 GiB low heap
(2026-10-02 staging-OOM incident class). Allocations are MODEL_HEAP-routed
and `try_reserve`'d, fail-soft: an allocation failure skips caching, never
aborts the inference that produced the KV. Eviction is LRU by bytes;
evicting a block recursively drops its children, whose chain hash commits
to the evicted parent and which could never be resolved again.

`llm kvmemo [status|on|off|clear|budget <mb>]`: status prints
`kvmemo:`-prefixed lines for the live and parked (planner) slots
(blocks/tokens/bytes/hits/misses/evictions); `budget <mb>` resizes with LRU
eviction to fit. `on`/`off`/`clear`/`budget` emit `ConfigChange` audit rows
(SOC 2 CC8.1).

### Prompt → response cache — `llm cache`

`src/kernel/prompt_cache.rs` (pure leaf; host tests `prompt_cache_tests`),
hooked in `infer_with_progress_control_inner` after the model-loaded check,
before `generate()`. Wires the formerly vestigial `prompt_cache_entries`
config field (now live; round-trips through `llm save`) to a real
exact-match cache: an identical repeated prompt under identical generation
parameters replays the response bytes from RAM (~0 ms TTFT) instead of
running prefill *and* decode.

Key = FNV-1a-64 over model identity seed + full sampling parameter set +
`max_tokens` + `stop_at_plan_envelope` + prompt token ids. The key is a
lookup accelerator only: every candidate hit is re-verified by an exact
token-vector compare, because a response cannot self-check and hash-only
matching could serve wrong text.

**Greedy-only gate (do not weaken):** the cache is consulted and stored only
when `sampling().is_greedy()`. Under temperature > 0 a replayed answer would
defeat sampling (every "random" answer to a repeated prompt would be the
same one), so non-greedy calls bypass (counted in status).

Capacity = `prompt_cache_entries` (default 16) and a 4 MiB byte budget,
whichever binds first; LRU. RAM-only: `llm cache clear` zeroes the buffers
before release, and the store is dropped on model unload/reload and on
`llm sampling` changes (the key commits to the sampling params, so a stale
hit is impossible anyway; the drop is defence in depth).

Audit: a hit emits a `DataRead` row on `llm_prompt_cache` carrying a CRC32
fingerprint of the *key* — never prompt or response content (same discipline
as the `llm_inference` / `llm_pack_load` rows); `on`/`off`/`clear`/`entries`
emit `ConfigChange` rows (SOC 2 CC8.1).

`llm cache [status|on|off|clear|entries <n>]`: status prints
`prompt cache:`-prefixed lines (enabled/entries/bytes/hits/misses/bypasses/
evictions). A hit prints `prompt cache: hit reused=<n> tokens` and reports
prefill stats as reused = prompt length, computed = 0, so console telemetry
shows a hit as a hit rather than as impossibly fast compute. Both caches
also surface as trailer lines in `llm status` (`LLM prompt_cache=…`,
`LLM kvmemo blocks=…`).

## Numerical Conventions

RMSNorm epsilon:
- Llama / TinyLlama / Phi-3.5 / Qwen 2.5 use `eps = 1e-5` (Llama codebase convention; matches the NEON `rms_norm` fast path in `src/kernel/llm_engine.rs`).
- Gemma 2 uses `eps = 1e-6` (Gemma reference). This is part of the `RmsnormGemma` variant in `src/kernel/llm_numerics.rs::rmsnorm_in_place`.

Packer authors do not need to set the epsilon — the decoder dispatches on `ModelArch.norm_kind`.

## Current Limits (2026-09-29)

- Model size is bounded by RAM and the model heap, not by the filesystem: EFS2 has no file-size limit and board images stream Qwen2.5 0.5B–1.5B packs from a raw disk-blob LBA. One primary model plus one parked planner model can be resident; run `llm unload` before switching models. (Since 2026-11-29 the 5B full image also keeps a third resident model, the CPU-only coder slot, and registers OLMoE packs as further slots; see the MoE section above and `AGENTS.md`.)
- On RK3588 the production path is the raw-MMIO RKNPU2 regcmd path (`src/drivers/npu.rs`, `src/drivers/rknpu/`): INT8 matvec by default; INT4 W4A4 modes are refused while `LLM_SAFE_MODE` is true in `src/kernel/cli.rs`. Attention, RoPE, RMSNorm, softmax and tokenization run on the CPU.
- The vendor-firmware mailbox backend and the stub backend remain for bring-up and QEMU; `llm selftest` exercises the offload path on either.
- Sampling supports temperature, top-k, top-p and repetition penalty (`src/kernel/llm_sample.rs`), set with `llm sampling`.
