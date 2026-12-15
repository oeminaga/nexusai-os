"""llm_long_prompt: MoE-vs-dense × short-vs-long prompt bisection (2026-11-09).

Board + QEMU both showed the MoE packs (Q4 AND Q2S) producing empty/whitespace
answers on a ~60-token structured prompt while short questions work and the
dense model handles the long one.  This run localises the cliff: same prompts,
dense pack (LBA 262144) then MoE pack (LBA 8388608), one switch-disk image.

Not a CI gate — a bug-bisection harness.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

DENSE_LBA = 262144
MOE_LBA = 8388608

SHORT = "what is the capital of france?"
LONG = (
    "Answer the question following the rules. Rule one: answer in plain English. "
    "Rule two: keep it to one short sentence. Rule three: answer only the question "
    "asked, no bullet points, no markdown. Question: what is prostate cancer?"
)


def open_selected(con, budget):
    for _ in range(18):
        out = con.run("llm open selected", timeout=600)
        if "memory-budget-exceeded" not in out:
            return out
        time.sleep(10)
    raise AssertionError(f"open never admitted:\n{out}")


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "8192")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get("NEXUSAI_LLM_MOE_REAL_DISK")
    assert disk, "NEXUSAI_LLM_MOE_REAL_DISK not set (dual-pack switch image)"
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
        out = con.run(f"llm model register 0 disk-blob:{DENSE_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, out
        out = con.run(f"llm model register 2 disk-blob:{MOE_LBA} small", timeout=60)
        assert "registered" in out or "slot=2" in out, out

        for slot, label in ((0, "dense"), (2, "moe")):
            con.run(f"llm model select {slot}", timeout=60)
            # Both packs resident: the Q2S pack needs budget > 2 × 2158 MiB.
            con.run("llm budget 10240", timeout=60)
            open_selected(con, 10240)
            con.run("llm cache off", timeout=60)
            for name, prompt in (("short", SHORT), ("long", LONG)):
                out = con.run(f"llm infer 16 {prompt}", timeout=900)
                print(f"=== {label} / {name} ===")
                print(out)
            # kvmemo A/B (2026-11-09): the 64-token block capture is the
            # suspect for the long-prompt MoE empty-answer — toggle it and
            # re-run the long prompt.
            con.run("llm kvmemo off", timeout=60)
            out = con.run(f"llm infer 16 {LONG}", timeout=900)
            print(f"=== {label} / long / kvmemo OFF ===")
            print(out)
            con.run("llm kvmemo on", timeout=60)
