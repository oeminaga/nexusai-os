#!/usr/bin/env python3
"""Host check of the `synthesis.gate_gui` prompt: which template does the
planner pick for a GUI task?

The prompt is read from the seed data (`.agents/nexusai/prompts/synthesis/
gate_gui.md` + `gui_templates.md`) and assembled the way `cli.rs
gate_prompt_parts` does it: ChatML scaffold, "build a gui for <task>" user
turn, reply primed with `{`.  Greedy decode on the planner GGUF through
llama-cpp-python (host float numerics, NOT the board's int8 path: the score is
indicative, the prompt text and tokenizer are what transfer exactly).

    python3 tools/local_synth_eval/gate_gui_eval.py
    python3 tools/local_synth_eval/gate_gui_eval.py --prompt /tmp/candidate.md -v

Run it before and after any edit of the gate prompt and keep the edit only
when the score does not drop (2026-11-02: a wordier prompt went 15/20 ->
13/20 with invented template names).  The tasks are held out: none of them
may be copied into the prompt as an example.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SYNTH = ROOT / ".agents/nexusai/prompts/synthesis"
DEFAULT_MODEL = ROOT / ".state/models/qwen2.5-0.5b-instruct-q8_0.gguf"

# (task as typed after `gui `, accepted templates).  More than one accepted
# name = the task reads either way; "none" = the model must write the script.
TASKS: list[tuple[str, tuple[str, ...]]] = [
    ("a visitor log that writes each name to a file", ("text_logger",)),
    ("journal where every line I type is appended to /var/journal.txt", ("text_logger",)),
    ("three buttons open, close and lock", ("menu_dashboard",)),
    ("main menu with settings, network and about", ("menu_dashboard",)),
    ("ask the operator to confirm before deleting", ("confirm_dialog",)),
    ("yes or no question: start the pump?", ("confirm_dialog",)),
    ("show the contents of /var/log/boot.txt", ("list_viewer",)),
    ("scroll through the file /var/notes.txt", ("list_viewer",)),
    ("patient intake with name, birth date and ward saved to a file", ("form",)),
    ("registration with email and phone fields, save to /var/reg.txt", ("form",)),
    ("count people entering the room", ("counter",)),
    ("tally with plus and minus buttons", ("counter",)),
    ("show how long the device has been running", ("clock_panel", "sysinfo_panel")),
    ("status board with pump on, valve closed and temp 36", ("status_board",)),
    ("warning box that says door open", ("alert_box",)),
    ("loading bar that fills in 5 seconds", ("progress_demo",)),
    ("notepad to write several lines and save them", ("text_editor",)),
    ("switches for wifi, bluetooth and sound", ("settings_toggles",)),
    ("stopwatch", ("stopwatch",)),
    ("show screen size and uptime", ("sysinfo_panel",)),
    ("calculator", ("calculator",)),
    ("type something and see it on the screen", ("echo_panel",)),
    ("enter a name and show a qr code of it", ("badge",)),
    ("ticket number field then a barcode of the number", ("badge",)),
    ("todo list with buy milk, call bob and pay rent to tick off", ("checklist",)),
    ("10 minute timer that tells me when it is over", ("countdown",)),
    ("vote on lunch: pizza, salad or soup", ("poll",)),
    ("drop-down to pick a language from english, german and french", ("selector",)),
    ("number pad to enter a room number on a touch screen", ("keypad",)),
    ("scan qr codes with the camera and save them", ("scanner",)),
    ("rotating 3d torus", ("viewer3d",)),
    ("part name and size fields next to a 3d preview of a cylinder", ("form3d",)),
    ("icu monitor with heart rate and spo2", ("monitor",)),
    ("snake game", ("none",)),
    ("bar chart of the cpu load", ("none",)),
    ("draw a red circle that follows the mouse", ("none",)),
    ("show the camera picture", ("none",)),
    ("paint program", ("none",)),
    ("line graph of temperature over time", ("none",)),
    ("tic tac toe", ("none",)),
    # Vague requests seen on the board (2026-12-08 "gui list all options").
    ("list all options", ("menu_dashboard", "selector", "none")),
    ("something to pick one of red, green or blue", ("selector", "menu_dashboard", "poll")),
]


def build_system(gate_path: Path) -> str:
    gate = gate_path.read_text()
    templates = (SYNTH / "gui_templates.md").read_text().rstrip("\n")
    return gate.replace("{{gui_templates}}", templates).rstrip("\n")


def template_names() -> set[str]:
    names = set()
    for line in (SYNTH / "gui_templates.md").read_text().splitlines():
        if " — " in line:
            names.add(line.split(" — ", 1)[0].strip())
    return names


def picked_template(reply: str) -> str | None:
    """The `gui_template` value, read the way `synth_gate::gui_template_token`
    does: a key scan, so a reply cut off before its last brace still counts."""
    m = re.search(r'"gui_template"\s*:\s*"([^"]*)"', reply)
    return m.group(1) if m else None


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--model", type=Path, default=DEFAULT_MODEL)
    ap.add_argument("--prompt", type=Path, default=SYNTH / "gate_gui.md")
    ap.add_argument("--ctx", type=int, default=3072)
    ap.add_argument("--max-tokens", type=int, default=96)  # CLI_GATE_MAX_TOKENS
    ap.add_argument("-v", "--verbose", action="store_true", help="print every reply")
    args = ap.parse_args()

    try:
        from llama_cpp import Llama
    except ImportError:
        print("needs llama-cpp-python (pip install llama-cpp-python)", file=sys.stderr)
        return 2
    if not args.model.exists():
        print(f"no model at {args.model} (make download-qwen25-05b or --model)", file=sys.stderr)
        return 2

    system = build_system(args.prompt)
    names = template_names() | {"none"}
    llm = Llama(model_path=str(args.model), n_ctx=args.ctx, verbose=False, seed=0)
    head = f"<|im_start|>system\n{system}<|im_end|>\n<|im_start|>user\nbuild a gui for "
    tail = "<|im_end|>\n<|im_start|>assistant\n{"
    print(f"prompt: {args.prompt}  system tokens: {len(llm.tokenize(system.encode()))}")

    ok = invented = unparsed = 0
    for task, accepted in TASKS:
        out = llm.create_completion(
            head + task + tail,
            max_tokens=args.max_tokens,
            temperature=0.0,
            stop=["<|im_end|>"],
        )
        reply = "{" + out["choices"][0]["text"].split("\n")[0]
        picked = picked_template(reply)
        if picked is None:
            unparsed += 1
            mark = "UNPARSED"
        elif picked not in names:
            invented += 1
            mark = "INVENTED"
        elif picked in accepted:
            ok += 1
            mark = "ok"
        else:
            mark = "MISS"
        if args.verbose or mark != "ok":
            print(f"{mark:8} {task!r} -> {picked!r} (want {'|'.join(accepted)})")
            if args.verbose or mark == "UNPARSED":
                print(f"         {reply}")
    print(f"score: {ok}/{len(TASKS)}  invented: {invented}  unparsed: {unparsed}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
