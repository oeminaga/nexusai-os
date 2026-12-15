"""llm_moe_switch: replicate the board boot order — dense primary opens and
infers FIRST, then the operator switches to the Q2S MoE slot (2026-11-08).

Board showed Q2S decode garbage after exactly this sequence while a direct
Q2S-only open is clean.  Disk layout mirrors the board image: dense pack at
LBA 262144, Q2S pack at LBA 8388608 (NEXUSAI_SWITCH_DENSE_DISK /
NEXUSAI_LLM_MOE_REAL_DISK are pre-combined by the Make target / caller).

Not a CI gate — a bug-isolation harness.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

DENSE_LBA = 262144
MOE_LBA = 8388608


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "8192")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get("NEXUSAI_LLM_MOE_REAL_DISK")
    assert disk, "NEXUSAI_LLM_MOE_REAL_DISK not set (dual-pack image)"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=int(os.environ.get("TEST_QEMU_SMP", "8")),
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
        # 1. Dense primary first — the board's boot order.
        out = con.run(f"llm model register 0 disk-blob:{DENSE_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, f"dense register:\n{out}"
        con.run("llm model select 0", timeout=60)
        for _ in range(18):
            out = con.run("llm open selected", timeout=600)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "failed" not in out.lower(), f"dense open:\n{out}"
        out = con.run("llm infer 8 hello", timeout=600)
        print("--- dense (slot 0) hello:")
        print(out)

        # 2. Switch to the Q2S MoE slot, exactly like the operator did.
        out = con.run(f"llm model register 2 disk-blob:{MOE_LBA} small", timeout=60)
        assert "registered" in out or "slot=2" in out, f"moe register:\n{out}"
        con.run("llm model select 2", timeout=60)
        # Match the board image's baked budget so the 2.11 GiB Q2S pack
        # goes RESIDENT here too (default 4096 budget would stream it).
        con.run("llm budget 4400", timeout=60)
        for _ in range(18):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "failed" not in out.lower(), f"moe open:\n{out}"
        print("--- moe open:", out.strip().splitlines()[-1] if out.strip() else "?")
        con.run("llm cache off", timeout=60)
        for prompt in ("hello", "what is the capital of france", "what is prostate cancer?"):
            out = con.run(f"llm infer 12 {prompt}", timeout=900)
            print(f"--- moe chat: {prompt}")
            print(out)
        out = con.run("llm infer raw 12 hello", timeout=900)
        print("--- moe raw hello:")
        print(out)
