"""Local-chat length instruction on a real OLMoE pack (2026-11-14).

Board report (DigiCyst, OLMoE Q2S and Q3S): knowledge questions answered
in 4+ sentences and ran into the token cap although the built-in local
instruction says "1-2 short sentences ... Stop after the answer".  The
instruction WAS in the prompt; OLMoE-Instruct simply weights a
`<|system|>` block weakly for length limits.  This scenario asks a fixed
set of knowledge questions through the console chat path and counts, per
answer, the sentences and whether the model stopped on its own (answer
ends in terminal punctuation instead of being cut by the cap).

Prints one row per question; with NEXUSAI_MOE_LENGTH_MIN=<n> it asserts
that at least n answers are compliant (<= 2 sentences AND self-stopped).

Disk image: NEXUSAI_LLM_MOE_REAL_DISK (pack at LBA 65535).
"""
import os
import re
import time

from harness import QemuConsole, qemu_virt_argv

QUESTIONS = [
    "what is prostate cancer?",
    "what is diabetes?",
    "how does a vaccine work?",
    "what is the capital of France?",
    "what is DNA?",
    "why is the sky blue?",
]


def answer_text(out: str) -> str:
    skip = ("console:", "llm:", "root@", "prompt cache:", "nexusai", "chat ")
    keep = []
    for ln in out.splitlines():
        if "(Ctrl-C to cancel" in ln:
            continue
        ln = ln.strip()
        if ln and not ln.startswith(skip):
            keep.append(ln)
    return " ".join(keep)


def run(kernel, log, cpu_args):
    cpu_args = ["-cpu", "host"]
    mem = os.environ.get("TEST_QEMU_MEM_MB", "12288")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem=mem, extra=[
        "-accel", "hvf", "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={os.environ['NEXUSAI_LLM_MOE_REAL_DISK']},format=raw,id=vdisk0,snapshot=on",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
        con.run("llm enable", timeout=60)
        con.run("llm mode interactive", timeout=60)
        con.run("llm model register 0 disk-blob:65535 small", timeout=60)
        con.run("llm model select 0", timeout=60)
        con.run("llm budget 10240", timeout=60)
        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "resident" in out, out
        con.run("llm cache off", timeout=60)
        limit = os.environ.get("NEXUSAI_MOE_OUTPUT_LIMIT")
        if limit:
            print("[length]", con.run(f"llm output-limit {limit}", timeout=60).strip().splitlines()[-2:])
        good = 0
        for q in QUESTIONS:
            text = answer_text(con.run(q, timeout=600))
            sentences = [s for s in re.split(r"(?<=[.!?])\s+", text) if s.strip()]
            stopped = text.rstrip().endswith((".", "!", "?"))
            ok = bool(text) and len(sentences) <= 2 and stopped
            good += ok
            print(f"[length] {'OK ' if ok else 'BAD'} sentences={len(sentences)} "
                  f"stopped={stopped} words={len(text.split())} q={q!r}\n         {text[:300]}")
        print(f"[length] compliant {good}/{len(QUESTIONS)}")
        need = int(os.environ.get("NEXUSAI_MOE_LENGTH_MIN", "0"))
        assert good >= need, f"only {good}/{len(QUESTIONS)} answers obey the length instruction (need {need})"
