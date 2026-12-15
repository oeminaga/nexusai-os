"""llm_moe_sweep: MoE prompt-length sweep to find the empty-answer cliff
(2026-11-09).  MoE packs (Q4 and Q2S) produce whitespace/empty answers on
~60-token prompts while ~20-token prompts work and dense models are fine at
both.  Runs `llm infer` on the Q2S pack with prompts of increasing word
count and prints each result — the cliff position names the subsystem.

Not a CI gate — a bug-bisection harness.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

PACK_LBA = 65535

WORDS = (
    "answer briefly and plainly in one short sentence without any extra words "
    "or formatting or lists or markdown or bullets or digressions or caveats "
    "or context or introductions or repetitions or quotes or commentary"
).split()


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "8192")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get("NEXUSAI_LLM_MOE_REAL_DISK")
    assert disk, "NEXUSAI_LLM_MOE_REAL_DISK not set"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=1,
        mem=mem,
        extra=[
            *accel_args,
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, out
        con.run("llm model select 0", timeout=60)
        con.run("llm budget 10240", timeout=60)
        for _ in range(18):
            out = con.run("llm open selected", timeout=600)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "failed" not in out.lower(), out
        con.run("llm cache off", timeout=60)

        for n_words in (2, 6, 12, 18, 24, 30, 36, 42, 48):
            filler = " ".join(WORDS[:n_words])
            prompt = f"{filler} what is the capital of france?"
            out = con.run(f"llm infer 10 {prompt}", timeout=900)
            print(f"=== words={n_words} ===")
            print(out)

        # Router-collapse check (2026-11-09): same question, short vs long —
        # if the long prompt's route table collapses to few cells, the hidden
        # state feeding the router degenerated upstream (attention/KV).
        for tag, prompt in (("short", "what is the capital of france?"), ("long", None)):
            con.run("llm moe-routes clear", timeout=60)
            if prompt is None:
                prompt = " ".join(WORDS) + " what is the capital of france?"
            con.run(f"llm infer 10 {prompt}", timeout=900)
            out = con.run("llm moe-routes", timeout=120)
            print(f"=== routes {tag} ===")
            print(out)
