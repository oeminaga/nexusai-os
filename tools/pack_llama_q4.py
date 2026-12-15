#!/usr/bin/env python3
"""Deprecated. Use pack_llm_v2.py.

This shim exists only to keep older invocations (Makefile recipes, READMEs,
CI scripts) working during the v1→v2 packer rename. It forwards every
argument verbatim to `pack_llm_v2.py` and exits with the forwarded process's
returncode.
"""
import pathlib
import subprocess
import sys

print(
    "WARN: pack_llama_q4.py is deprecated; forwarding to pack_llm_v2.py",
    file=sys.stderr,
)

here = pathlib.Path(__file__).resolve().parent
sys.exit(
    subprocess.run(
        [sys.executable, str(here / "pack_llm_v2.py"), *sys.argv[1:]]
    ).returncode
)
