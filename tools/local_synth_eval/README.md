# local_synth_eval — prompt-vs-gate regression check

Evaluates the console's **local Python script synthesis** (`console: create a
gui ...` answered by the on-device model) without building an image or booting
a board.

## Why this exists

On 2026-09-13 local GUI synthesis failed on every attempt, and the synthesis
prompt turned out to be correct — each failure was a *contradiction* between
the prompt and something downstream of it:

| contradiction | symptom |
| --- | --- |
| prompt ~1350 tokens vs a 1024-token context | `PromptTooLong` before a token was decoded |
| repair feedback named `gui.App` / `app.run` | the gate rejects exactly those — every repair unsatisfiable |
| gate's own hint table named `gui.InputField()` | same defect one level down |
| prompt's example used `chr(10)` | the security scan blocks `chr(` as obfuscation |
| scan blocked `chr(`, which the exemplar needs for keycodes | 3 identical `BLOCKED [obfuscation]` repairs, then failure (2026-09-13, second sighting) |
| security rejection fed back a fixed "remove eval/exec/os.system" string | the model never learned *what* was blocked, so every repair repeated it |
| feedback cited a traceback nobody captured | model asked to fix an error it could not see |

None of these are visible from reading the prompt alone, and all of them cost a
20-minute image build plus a QEMU boot to observe. This harness surfaces the
whole class in seconds.

## What it checks

`prompts.py` reads the system instructions from the seed data
(`.agents/nexusai/prompts/synthesis/*.md`) and **parses the user-prompt
fragments and numeric limits out of `src/kernel/cli.rs`** rather than copying
them, so it cannot drift: edit the prompt and the next run evaluates the
edited text. The same is true of the numeric limits
(`CLI_PYTHON_SYNTH_MAX_TOKENS`, `CLI_LOCAL_PYTHON_SYNTH_MAX_ATTEMPTS`,
`CLI_REMOTE_RETRY_FEEDBACK_MAX_CHARS`).

`gui_api.py` parses `micropython_port/nexusai_mp.c` for the real `_gui`
function table **and each function's arity**, so `gate.py` predicts the exact
`AttributeError` / `TypeError` a script would raise on the board. The kernel
only catches those at runtime, so a PASS here is a conservative lower bound.

`gate.py` also mirrors `gui_generated_script_is_compatible`, and **parses**
the security scan's rule table out of cli.rs for the same no-drift reason.

## Self-check (no model required)

```
python3 tools/local_synth_eval/run.py --selfcheck
```

Needs neither a GGUF nor llama-cpp, so it runs in CI. It asserts the one
invariant every entry in the table above violated in some form: **the
exemplar must pass the gate that judges its imitations.**
`CONSOLE_GUI_NATIVE_TEXT_APP` is what the prompt tells the model to copy,
but it executes as a trusted builtin and never meets the gates itself — so
a rule that matches it makes every faithful imitation unsatisfiable, and no
amount of repair can converge.

## Usage

```sh
pip install llama-cpp-python          # host-only, not a kernel build dep
make download-qwen25                  # or point --model at any GGUF

python3 tools/local_synth_eval/run.py            # one attempt per task
python3 tools/local_synth_eval/run.py --loop     # full repair loop
python3 tools/local_synth_eval/run.py --only status --json /tmp/out.json
```

`--ctx` must match the device's `llm_runtime::max_context_tokens()` — 3072 on
the board (seeded in `main.rs` under `board-local-llm`, raised from 2048 on
2026-10-19 with the plan budget increase) and 3072 under QEMU
(staged into `llm.conf` by `make prepare-run-llm-image`). Setting it to 1024
reproduces the `PromptTooLong` failure above.

## Caveats

- llama.cpp's Q4_0 and the kernel's Q4_ROW32 are **different dequant
  numerics**, so pass rates are indicative, not a board guarantee. What
  transfers exactly: prompt content, tokenizer, chat template, sampling
  defaults (greedy + 1.1 repetition penalty) and the gates.
- No gate — here or on the board — detects a script that is valid `_gui` code
  but the *wrong app*. `gate.example_echo` is a heuristic for the common case
  (the model keeping the example's `'Notes'` title / `/var/notes.txt` path),
  reported separately from the pass count.
- Adding text to the GUI prompt costs script budget. An anti-echo line and a
  hard line-cap were both measured and made the 3-attempt outcome *worse*
  (10/10 → 7/10 and 6/6 → 4/6). Re-measure with `--loop` before trading any
  block of the prompt away; a single-attempt run will mislead you.

## GUI gate routing (2026-12-08)

`gate_gui_eval.py` scores the `synthesis.gate_gui` prompt on the planner: 42
held-out tasks, greedy, the reply read by the same key scan as the kernel.

```sh
python3 tools/local_synth_eval/gate_gui_eval.py                       # the seed prompt
python3 tools/local_synth_eval/gate_gui_eval.py --prompt cand.md -v   # a candidate
```

Qwen2.5-0.5B Q8, host llama.cpp (not the board's int8 path):

| prompt | right | invented name | wrong template |
| --- | --- | --- | --- |
| 14 examples (until 2026-12-08) | 20/42 | 9 | 13 |
| + "how to choose" prose rules | 21/42 | 2 | 19 |
| catalog reworded, 14 examples | 19/42 | 10 | 13 |
| catalog after the examples | 13/42 | 20 | 9 |
| **one example per template (seed)** | 24/42 | 3 | 15 |
| the same + catalog reworded | 26/42 | 3 | 13 |

Examples are the only lever that moved the score; prose rules and catalog
wording did not. An invented name is the cheap failure (the kernel falls back
to keywords), a wrong template is the expensive one. Differences of two tasks
are noise. The tasks must stay out of the prompt. Any edit of the prompt
stales the KV seed (`make gen-kv-seed-mac`).

## Screening another model (2026-11-28)

`--template chatml-nothink|granite` frames the prompt for other model
families; the kernel path is `chatml`.  Results with the 3-attempt loop at
`--ctx 3072`, 14 tasks, after `normalize` learned to delete handlers that a
widget's built-in `on=` shadows (before that fix in brackets):

| model (Q4) | runnable of 14 |
| --- | --- |
| Qwen2.5-Coder-1.5B-Instruct | 9 (6) |
| Qwen3-4B-Instruct-2507 | 9 (7) |
| Qwen2.5-1.5B-Instruct (board primary) | 7 (7) |
| Granite 4.0 Micro | 6 (4) |
| MiniCPM5-2B (Q4_K_M, needs llama-cpp-python >= 0.3.38) | 6 (3) |

Second round, fix already in, with 12 further held-out GUI tasks (total of
26): Qwen2.5-Coder-1.5B 9 + 7 = 16, Gemma 3 4B 11 + 4 = 15, Qwen3.5-2B
5 + 6 = 11, Qwen2.5-1.5B 7 + 3 = 10, Gemma 2 2B 6 + 4 = 10, Qwen3.5-4B
6 + 4 = 10, Phi-4-mini 2 + 2 = 4, Phi-3.5-mini 2 + 0 = 2 (Qwen3.5 with an
empty think block; Gemma and Phi with their own chat tags).  Greedy decoding makes each run deterministic, so the only
variance is across tasks; treat a one-task gap as noise.  Public
instruction-following scores did not predict any of this ranking.

Thinking (`--template chatml-think`, `--ctx 8192`; reasoning closed at the
first repeated line or at twice the script cap, then the script is written),
total of 26 with thinking on / off: Qwen3.5-2B 13 / 11, Qwen3.5-4B 12 / 10,
MiniCPM5-2B 11 / (6 of 14 only), Qwen2.5-Coder-1.5B 5 / 16.  Unbounded,
Qwen3.5-2B spent 4096 tokens reasoning in 7 of 9 attempts.  Average tokens
per attempt with thinking: 1080, 510, 1570 and 200; the coder model writes a
passing script in about 100-130 tokens without it.  It was not trained to
think and a forced scratchpad wrecks it.

Third round (total of 26): Tiny-Agent-a-1.5B 15, Qwen3-1.7B 15 without
thinking and 10 with, OLMoE-1B-7B (host Q4; the board runs 2/3-bit experts)
8, DeepSeek-R1-Distill-Qwen-1.5B 2.  Nothing beat Qwen2.5-Coder-1.5B (16);
15 against 16 is inside the noise.
