#!/usr/bin/env python3
"""Failure-flag audit for console tools (2026-12-02).

Runs every eligible tool once in a deliberately failing way (autonomy off,
missing-file / nonsense arguments) on one QEMU boot, collects the device's W1
rows, and lists the tools whose OUTPUT reads as a failure while the row says
out=ok - i.e. handlers that never call mark_command_failed.

The words below only flag candidates for a human to look at; they are never
used to label data.  `--strict` exits 1 when any tool is flagged (regression
gate, `make test-tool-failure-flags`).
"""

from __future__ import annotations

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import run as corpus  # noqa: E402  (shares tool loading + harness setup)

from harness import QemuConsole, qemu_virt_argv  # noqa: E402
import world_features  # noqa: E402

# A word followed by `=` is a status field (`error=none`, `denied=0`), not a
# failure message.
FAILURE_WORDS = re.compile(
    r"\b(error|denied|not found|no such|unknown command|failed|refused|cannot|can't|"
    r"unavailable|invalid|usage|not loaded|no model|not allowed|disabled|blocked|missing)\b(?!=)",
    re.IGNORECASE,
)
BAD_ARG = "/nope/missing.txt"
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--log", default=os.path.join(corpus.ROOT, ".state", "tool-failure-audit.log"))
    ap.add_argument("--qemu-cpu", default="-cpu max")
    ap.add_argument("--autonomy", default="off")
    ap.add_argument("--strict", action="store_true")
    ap.add_argument("--allow", default=os.path.join(HERE, "failure_audit_allow.txt"),
                    help="tools whose failure-looking output is informational (one per line, # comments)")
    a = ap.parse_args()
    allow = set()
    if os.path.exists(a.allow):
        allow = {l.split("#")[0].strip() for l in open(a.allow)} - {""}

    tools = corpus.load_tools()
    argv = qemu_virt_argv(a.kernel, cpu_args=a.qemu_cpu.split(), extra=["-device", "virtio-gpu-pci"])
    outputs: list[tuple[str, str, str]] = []
    with QemuConsole(argv, a.log) as con:
        con.boot(timeout=300)
        con.run(f"agent autonomy {a.autonomy}", timeout=30)
        for t in tools:
            tpl = t["cli_template"]
            cmd = tpl.replace("{arg}", BAD_ARG) if "{arg}" in tpl else tpl
            try:
                text = con.run(cmd, timeout=90)
            except Exception as e:
                text = f"<no prompt: {e}>"
            outputs.append((t["name"], cmd, ANSI.sub("", text)))
        dump = con.run("agent world export rows", timeout=300)
    rows = [world_features.parse_row(l.strip()) for l in dump.splitlines() if l.startswith("W1 ")]
    # The log maps commands to tools by template; take the outcome per command
    # in order (one row per tool command, same order as issued).
    flagged, ok_rows = [], 0
    for (name, cmd, text), row in zip(outputs, rows):
        body = text  # QemuConsole.run already strips the echoed command
        looks_failed = bool(FAILURE_WORDS.search(body))
        if row["out"] == "ok" and looks_failed and name not in allow:
            first = next((l.strip() for l in body.splitlines() if FAILURE_WORDS.search(l)), "")
            flagged.append((name, cmd, first[:100]))
        ok_rows += row["out"] == "ok"
    print(f"failure-audit: {len(outputs)} tools run, {len(rows)} rows, {ok_rows} ok, "
          f"{len(rows) - ok_rows} fail/prefail, autonomy={a.autonomy}")
    if len(rows) != len(outputs):
        print(f"failure-audit: WARNING {len(outputs)} commands but {len(rows)} rows (pairing may be off)")
    for name, cmd, line in flagged:
        print(f"  FLAG {name:<24} `{cmd}` -> {line}")
    print(f"failure-audit: {len(flagged)} tool(s) print a failure but report ok")
    return 1 if (a.strict and flagged) else 0


if __name__ == "__main__":
    sys.exit(main())
