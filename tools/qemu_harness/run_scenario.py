#!/usr/bin/env python3
"""Run one QEMU scenario (C-QEMUHARNESS, CI gap plan Task 15).

Usage: run_scenario.py NAME --kernel ELF --log PATH [--qemu-cpu "-cpu max"]
Prints `test-<name>: PASS` (underscores become dashes) or exits 1 with the reason.
"""
import argparse
import importlib
import os
import shlex
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("name")
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--qemu-cpu", default="-cpu max")
    args = ap.parse_args(argv)
    label = "test-" + args.name.replace("_", "-")
    scenario = importlib.import_module(f"scenarios.{args.name}")
    try:
        scenario.run(args.kernel, args.log, shlex.split(args.qemu_cpu))
    except AssertionError as err:
        print(f"{label}: FAIL: {err}", file=sys.stderr)
        return 1
    print(f"{label}: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
