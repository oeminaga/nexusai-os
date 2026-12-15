#!/usr/bin/env python3
"""Host check of the `synthesis.gate` prompt: does the gate model read the
requirements of a script task, and does it say when the request names no
task at all (`"clear":false` -> the console asks instead of writing)?

The prompt is read from the seed data and assembled the way `cli.rs
gate_prompt_parts` does it (ChatML scaffold, raw console line as the user
turn, reply primed with `{`); the capability meta block is left out.  Greedy
decode through llama-cpp-python: host float numerics, so the score is
indicative; prompt text and tokenizer are what transfer exactly.

    python3 tools/local_synth_eval/gate_eval.py
    python3 tools/local_synth_eval/gate_eval.py --prompt /tmp/candidate.md -v

Run it before and after any edit of the gate prompt.  The tasks are held
out: none of them may be copied into the prompt as an example.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SYNTH = ROOT / ".agents/nexusai/prompts/synthesis"
DEFAULT_MODEL = ROOT / ".state/models/qwen2.5-1.5b-instruct-q4_0.gguf"

# (console line, expected fields).  Only the listed fields are scored.
TASKS: list[tuple[str, dict[str, object]]] = [
    # No task named: the gate must say so (board 2026-12-08).
    ("write a good script", {"clear": False}),
    ("create some python code", {"clear": False}),
    ("i need a script", {"clear": False}),
    ("can you write me a nice little program", {"clear": False}),
    ("script please", {"clear": False}),
    ("write a useful script for me", {"clear": False}),
    # A task is named, however short.
    ("write a script that prints hello", {"clear": True, "reads_input": False}),
    ("write a countdown script", {"clear": True}),
    ("script to list the files in /var", {"clear": True, "reads_input": False}),
    ("write a script that asks my name and greets me", {"clear": True, "reads_input": True}),
    ("make a program that adds two numbers i type", {"clear": True, "reads_input": True}),
    ("take text input and print it back, repeat 4 times",
     {"clear": True, "count": 4, "reads_input": True, "echoes_input": True}),
    ("write a script that blinks a message forever", {"clear": True, "must_terminate": False}),
    ("ask for five words and save them to a file",
     {"clear": True, "count": 5, "reads_input": True, "writes_file": True}),
    ("print the first 10 prime numbers", {"clear": True, "reads_input": False}),
    ("write a script showing the uptime", {"clear": True, "reads_input": False}),
    ("guess the number game", {"clear": True, "reads_input": True}),
    ("write code that reverses a word", {"clear": True}),
]


def field(reply: str, key: str) -> object:
    m = re.search(rf'"{key}"\s*:\s*"?([a-z0-9]+)"?', reply)
    if not m:
        return "?"
    tok = m.group(1)
    if tok in ("true", "false"):
        return tok == "true"
    return int(tok) if tok.isdigit() else None


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--model", type=Path, default=DEFAULT_MODEL)
    ap.add_argument("--prompt", type=Path, default=SYNTH / "gate.md")
    ap.add_argument("--max-tokens", type=int, default=96)  # CLI_GATE_MAX_TOKENS
    ap.add_argument("-v", "--verbose", action="store_true", help="print every reply")
    args = ap.parse_args()
    try:
        from llama_cpp import Llama
    except ImportError:
        print("needs llama-cpp-python (pip install llama-cpp-python)", file=sys.stderr)
        return 2
    if not args.model.exists():
        print(f"no model at {args.model}", file=sys.stderr)
        return 2
    system = args.prompt.read_text().rstrip("\n")
    llm = Llama(model_path=str(args.model), n_ctx=2048, verbose=False, seed=0)
    head = f"<|im_start|>system\n{system}<|im_end|>\n<|im_start|>user\n"
    tail = "<|im_end|>\n<|im_start|>assistant\n{"
    print(f"prompt: {args.prompt}  system tokens: {len(llm.tokenize(system.encode()))}")
    right = total = clear_right = clear_total = 0
    for task, want in TASKS:
        out = llm.create_completion(
            head + task + tail, max_tokens=args.max_tokens, temperature=0.0, stop=["<|im_end|>"]
        )
        reply = "{" + out["choices"][0]["text"].split("\n")[0]
        wrong = []
        for key, value in want.items():
            got = field(reply, key)
            total += 1
            if key == "clear":
                clear_total += 1
                clear_right += got == value
            if got == value:
                right += 1
            else:
                wrong.append(f"{key}={got} want {value}")
        if wrong or args.verbose:
            print(f"  {'ok  ' if not wrong else 'MISS'} {task!r}: {'; '.join(wrong) or reply}")
            if wrong and args.verbose:
                print(f"       {reply}")
    print(f"fields {right}/{total}  clear {clear_right}/{clear_total}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
