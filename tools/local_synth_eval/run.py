#!/usr/bin/env python3
"""Evaluate on-device local Python synthesis without booting a board.

Runs the EXACT prompt `src/kernel/cli.rs` builds through the same weights the
`.nxllm` pack is packed from, then applies the same acceptance gates, so a
contradiction between the prompt and the gates shows up here in seconds
instead of after a 20-minute image build and QEMU boot.

    python3 tools/local_synth_eval/run.py                 # single attempt per task
    python3 tools/local_synth_eval/run.py --loop          # full repair loop
    python3 tools/local_synth_eval/run.py --model X.gguf --ctx 2048

Requires `llama-cpp-python` and a GGUF on the host; neither is a build
dependency of the kernel.  Defaults to the qwen2.5-1.5B weights that
`make pack-qwen25` converts into the pack.

CAVEAT: llama.cpp's Q4_0 and the kernel's Q4_ROW32 are different dequant
numerics, so pass rates here are indicative, not a board guarantee.  What
transfers exactly is prompt content, tokenizer, chat template and the gates.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from tools.local_synth_eval import gate, prompts  # noqa: E402

DEFAULT_MODEL = os.path.join(
    prompts.REPO_ROOT, ".state", "models", "qwen2.5-1.5b-instruct-q4_0.gguf"
)

# Two classes on purpose: ordinary apps fit the first attempt, `_os.run`
# dashboards are the ones that run long and expose the budget ceiling.
TASKS: list[tuple[str, bool, str]] = [
    ("notes", True, "a notes app that saves typed lines to /var/notes.txt"),
    ("counter", True, "a counter app where SPACE increments and ENTER saves the count to /var/count.txt"),
    ("todo", True, "a todo list where ENTER adds the typed item to the list on screen"),
    ("clock", True, "a clock screen showing elapsed milliseconds since start"),
    ("fw", True, "a firewall viewer showing whether the firewall is enabled and the rule count"),
    ("status", True, "a system status dashboard showing the output of the status command"),
    ("network", True, "a screen showing network status, refreshed when ENTER is pressed"),
    ("vitals", True, "a patient vitals monitor with heart rate, blood pressure, temperature and oxygen rows"),
    # 2026-11-04 board: no template draws a barcode, so this is the model's.
    ("visitor", True, "a gui with two text fields for first name and last name of a new visitor, then generate a barcode on the gui for the entered name"),
    # 2026-11-28 wiring class: one widget drives another.  Before `on=set:`
    # each of these needed a Python handler per button/select/toggle.
    ("viewer3d", True, "a gui that shows a 3d cube with buttons to turn it left and right and a toggle for wireframe"),
    ("counter_display", True, "a gui with a big label and three buttons Low, Medium and High that show the chosen level in the label"),
    ("select_label", True, "a gui with a dropdown of colors red, green and blue and a label that shows the chosen color"),
    ("squares", False, "print the numbers 1 to 10 and their squares"),
    ("ip", False, "print the device IP address"),
]


def bounded_thinking(llm, prompt: str, cap: int) -> tuple[str, int]:
    """Reasoning for `--template chatml-think`, cut off so a script always
    gets written (2026-11-28: Qwen3.5-2B spent 4096 tokens reasoning in 7 of 9
    attempts and never reached the script).  Stops at the model's own
    `</think>`, at `cap` tokens, or as soon as the reasoning LOOPS: a
    non-trivial line it has already written comes round a second time.
    Returns (reasoning text, tokens spent)."""
    text, n, seen = "", 0, set()
    stream = llm.create_completion(
        prompt, max_tokens=cap, temperature=0.0, top_p=1.0, repeat_penalty=1.1,
        stop=["</think>", "<|im_end|>", "<end_of_turn>", "<\uff5cend\u2581of\u2581sentence\uff5c>"], stream=True,
    )
    for chunk in stream:
        piece = chunk["choices"][0]["text"]
        text += piece
        n += 1
        if "\n" in piece:
            done = [l.strip() for l in text.split("\n")[:-1]]
            last = done[-1] if done else ""
            if len(last) >= 24:
                if last in seen:
                    text = text[: text.rstrip("\n").rfind("\n")]  # drop the repeat
                    break
                seen.add(last)
    stream.close()
    return text.strip("\n"), n


# Customize class (2026-12-06): a request one builtin template almost serves.
# `--customize edit` hands the model that template's script to change, as the
# kernel does (`gui_templates::customize_base`, Refine > "Change something");
# `--customize scratch` runs the SAME tasks through the ordinary prompt, the
# A/B baseline.  `must` are substrings the changed script has to contain, a
# cheap check that the change was made at all (the gates only say it runs).
CUSTOMIZE_TASKS: list[tuple[str, str, dict[str, str], str, list[str]]] = [
    ("calc_history", "calculator", {"title": "Calculator"},
     "a gui calculator with a history list that shows the last results", ["list"]),
    ("counter_reset", "counter",
     {"title": "Counter", "label": "Count", "start": "0", "save_path": "/var/counter.txt"},
     "a gui counter with a Reset button that sets the count back to 0", ["Reset"]),
    ("counter_step", "counter",
     {"title": "Counter", "label": "Count", "start": "0", "save_path": "/var/counter.txt"},
     "a gui counter where the plus and minus buttons change the count by 5", ["5"]),
    ("stopwatch_lap", "stopwatch", {"title": "Stopwatch"},
     "a gui stopwatch with a Lap button that adds the current time to a list", ["Lap", "list"]),
    ("logger_clear", "text_logger",
     {"title": "Notes", "hint": "Type text. ENTER saves, ESC quits.", "save_path": "/var/notes.txt"},
     "a gui that saves typed notes to /var/notes.txt. Change: add a Clear button that empties the list on screen", ["Clear"]),
    ("logger_count", "text_logger",
     {"title": "Notes", "hint": "Type text. ENTER saves, ESC quits.", "save_path": "/var/notes.txt"},
     "a gui that saves typed notes to /var/notes.txt. Change: show how many notes were saved", []),
    ("echo_upper", "echo_panel",
     {"title": "Echo", "hint": "Type text. ENTER shows it, ESC quits.", "label": "Text"},
     "a gui where what I type is shown back in upper case", ["upper"]),
    ("countdown_sound", "countdown",
     {"title": "Countdown", "label": "Time left", "minutes": "5"},
     "a gui countdown of 5 minutes with a Restart button", ["Restart"]),
]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--model", default=os.environ.get("QWEN_GGUF", DEFAULT_MODEL))
    ap.add_argument(
        "--legacy-feedback",
        action="store_true",
        help="feed back only the FIRST problem, as the kernel did before the\n"
        "2026-09-14 full-contract change — A/B baseline for that fix.\n"
        "Sampling is greedy with seed=0, so any delta is attributable.",
    )
    ap.add_argument(
        "--ctx",
        type=int,
        default=2048,
        help="context window; must match the device's llm_runtime::max_context_tokens()",
    )
    ap.add_argument(
        "--loop",
        action="store_true",
        help=f"simulate the {prompts.MAX_ATTEMPTS}-attempt repair loop, feeding each failure back",
    )
    ap.add_argument(
        "--blind-retry",
        type=float,
        metavar="TEMP",
        help="A/B only, not the kernel path: attempts 2+ resample the ORIGINAL prompt\n"
        "at this temperature instead of feeding the failure back.  Measured\n"
        "2026-11-28 at 0.7: no gain (qwen2.5-1.5b 7 -> 6 of 14, qwen3-4b 9 -> 6)",
    )
    ap.add_argument(
        "--template",
        choices=("chatml", "chatml-nothink", "chatml-think", "granite", "gemma", "gemma-think", "olmoe", "deepseek-think", "phi3", "phi4"),
        default="chatml",
        help="chat framing for screening OTHER model families (the kernel path is chatml):\n"
        "chatml-nothink pre-fills an empty <think> block (MiniCPM5, Qwen3 hybrids);\n"        "chatml-think opens a <think> block, and the reasoning is cut from the\n"
        "script but still spends the token budget, as it would on the device;\n"
        "granite uses the Granite 4 role tokens; gemma has no system role (the\n"
        "system text leads the user turn); phi3 / phi4 are the Phi-3.5 and Phi-4-mini tags",
    )
    ap.add_argument(
        "--max-tokens",
        type=int,
        metavar="N",
        help="override the kernel's per-attempt token cap (CLI_PYTHON_SYNTH_MAX_TOKENS);\n"
        "for thinking models, with a larger --ctx.  Not the device configuration",
    )
    ap.add_argument(
        "--customize",
        choices=("edit", "scratch"),
        help="run the customize tasks: `edit` gives the model the builtin template to\n"
        "change (the kernel path), `scratch` the same tasks with no script (baseline)",
    )
    ap.add_argument("--json", metavar="PATH", help="write full results (including script bodies)")
    ap.add_argument("--only", metavar="NAME", help="run a single task by name")
    ap.add_argument(
        "--selfcheck",
        action="store_true",
        help="check the prompt/gate/exemplar contradictions only — no model, no weights",
    )
    args = ap.parse_args()

    # Self-check needs neither a GGUF nor llama-cpp, so it runs anywhere
    # (including CI) and is the cheapest way to catch the failure class this
    # harness exists for: a gate that forbids what the prompt demands.
    if args.selfcheck:
        problems = gate.selfcheck()
        if not problems:
            print("selfcheck: ok — prompt, gates and the trusted exemplar agree")
            return 0
        for p in problems:
            print(f"selfcheck: CONTRADICTION — {p}", file=sys.stderr)
        return 1

    if not os.path.exists(args.model):
        print(f"model not found: {args.model}\n(build one with `make download-qwen25`)", file=sys.stderr)
        return 2
    try:
        from llama_cpp import Llama
    except ImportError:
        print("llama-cpp-python is required: pip install llama-cpp-python", file=sys.stderr)
        return 2

    bases: dict[str, str] = {}
    musts: dict[str, list[str]] = {}
    all_tasks = TASKS
    if args.customize:
        all_tasks = [(n, True, t) for n, _, _, t, _ in CUSTOMIZE_TASKS]
        musts = {n: m for n, _, _, _, m in CUSTOMIZE_TASKS}
        if args.customize == "edit":
            bases = {n: prompts.render_template(tpl, slots) for n, tpl, slots, _, _ in CUSTOMIZE_TASKS}
    tasks = [t for t in all_tasks if not args.only or t[0] == args.only]
    if not tasks:
        print(f"no task named {args.only!r}", file=sys.stderr)
        return 2

    llm = Llama(model_path=args.model, n_ctx=args.ctx, n_gpu_layers=-1, verbose=False, seed=0)
    max_attempts = prompts.MAX_ATTEMPTS if args.loop else 1
    results, solved, echoes = [], 0, 0

    for name, gui, task in tasks:
        feedback, attempts = None, []
        problems: list[str] = []
        body = ""
        for attempt in range(1, max_attempts + 1):
            system = prompts.system_instruction(gui)
            user = prompts.user_prompt(
                task, gui, ip_task=(name == "ip"),
                feedback=None if args.blind_retry is not None else feedback,
            )
            if name in bases:
                user = prompts.customize_prompt(task, bases[name], feedback)
            if args.template == "granite":
                full = (
                    "<|start_of_role|>system<|end_of_role|>" + system + "<|end_of_text|>\n"
                    "<|start_of_role|>user<|end_of_role|>" + user + "<|end_of_text|>\n"
                    "<|start_of_role|>assistant<|end_of_role|>"
                )
            elif args.template in ("gemma", "gemma-think"):
                full = "<start_of_turn>user\n" + system + "\n\n" + user + "<end_of_turn>\n<start_of_turn>model\n"
            elif args.template == "olmoe":  # cli.rs chat framing for ArchKind::Olmoe
                full = "<|system|>\n" + system + "\n<|user|>\n" + user + "\n<|assistant|>\n"
            elif args.template == "deepseek-think":  # R1 distills: no system role tag
                full = system + "<\uff5cUser\uff5c>" + user + "<\uff5cAssistant\uff5c>"
            elif args.template == "phi3":
                full = "<|system|>\n" + system + "<|end|>\n<|user|>\n" + user + "<|end|>\n<|assistant|>\n"
            elif args.template == "phi4":
                full = "<|system|>" + system + "<|end|><|user|>" + user + "<|end|><|assistant|>"
            else:
                full = prompts.chatml(system, user)
                if args.template == "chatml-nothink":
                    full += "<think>\n\n</think>\n\n"
            if args.template.endswith("-think"):
                full += "<think>\n"
            n_prompt = len(llm.tokenize(full.encode()))
            budget = min(args.max_tokens or prompts.SYNTH_MAX_TOKENS, args.ctx - n_prompt - 8)
            if budget <= 0:
                problems = [f"PromptTooLong: {n_prompt} tokens >= ctx {args.ctx}"]
                attempts.append({"attempt": attempt, "prompt_tokens": n_prompt, "problems": problems})
                break
            t0 = time.time()
            think_tokens = 0
            if args.template.endswith("-think"):
                thought, think_tokens = bounded_thinking(llm, full, 2 * prompts.SYNTH_MAX_TOKENS)
                full += thought + "\n</think>\n\n"
                budget = min(prompts.SYNTH_MAX_TOKENS, args.ctx - n_prompt - think_tokens - 16)
            out = llm.create_completion(
                full,
                max_tokens=budget,
                # kernel default: greedy; --blind-retry samples attempts 2+
                temperature=args.blind_retry if (args.blind_retry is not None and attempt > 1) else 0.0,
                seed=attempt,
                top_p=1.0,
                repeat_penalty=1.1,  # SAMPLE_REP_PENALTY_MILLI default
                stop=["<|im_end|>", "<|end_of_text|>", "<|end|>", "<end_of_turn>", "<|endoftext|>", "<\uff5cend\u2581of\u2581sentence\uff5c>"],
            )
            raw = out["choices"][0]["text"]
            body = gate.normalize(prompts.strip_fences(raw))
            problems = gate.check(body, gui)
            for want in musts.get(name, []):
                if not problems and want.lower() not in body.lower():
                    problems = [f"change not made: no {want!r} in the script"]
            if not problems and bases.get(name, "").strip() == body.strip():
                problems = ["change not made: the script came back unchanged"]
            attempts.append(
                {
                    "attempt": attempt,
                    "prompt_tokens": n_prompt,
                    "budget": budget,
                    "generated": out["usage"]["completion_tokens"] + think_tokens,
                    "thinking": think_tokens,
                    "finish": out["choices"][0]["finish_reason"],
                    "seconds": round(time.time() - t0, 1),
                    "problems": problems,
                }
            )
            print(
                f"  {name:8s} att{attempt} prompt={n_prompt:5d} budget={budget:4d} "
                f"gen={out['usage']['completion_tokens'] + think_tokens:4d} "
                f"{out['choices'][0]['finish_reason']:6s} "
                + ("OK" if not problems else "fail: " + problems[0][:60]),
                flush=True,
            )
            if not problems:
                break
            # Mirror the kernel: on a structural GUI rejection, feed back the
            # WHOLE contract plus "keep what works", not just the requirement
            # that tripped.  Board 2026-09-14 showed each repair fixing the one
            # named problem and dropping a different unnamed one, so a
            # missing-only list would have changed nothing -- every attempt was
            # short exactly one thing.  See `GUI_STRUCTURAL_CONTRACT` in cli.rs.
            structural = [x for x in problems if x.startswith("gate: missing ")]
            if structural and not args.legacy_feedback:
                feedback = (
                    "GUI script incompatible. Keep what works; the script MUST "
                    "have ALL of: " + "; ".join(gate.STRUCTURAL_CONTRACT)
                )
            else:
                feedback = problems[0]

        ok = not problems
        echo = gui and ok and gate.example_echo(body, name)
        solved += ok
        echoes += echo
        results.append(
            {"task": name, "gui": gui, "solved": ok, "echoed_example": echo,
             "attempts": attempts, "body": body}
        )

    print(
        f"\n{solved}/{len(tasks)} runnable"
        + (f" within {max_attempts} attempts" if args.loop else " on the first attempt")
        + f"; {echoes} echoed the prompt's example (valid code, wrong app)"
    )
    if args.json:
        with open(args.json, "w", encoding="utf-8") as fh:
            json.dump(results, fh, indent=1)
        print(f"wrote {args.json}")
    return 0 if solved == len(tasks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
