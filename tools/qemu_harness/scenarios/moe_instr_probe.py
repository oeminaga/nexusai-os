import os, time
from harness import QemuConsole, qemu_virt_argv

def run(kernel, log, cpu_args):
    cpu_args = ["-cpu", "host"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem="8192", extra=[
        "-accel", "hvf", "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={os.environ['NEXUSAI_LLM_MOE_REAL_DISK']},format=raw,id=vdisk0,snapshot=on",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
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
        # The OLMoE template + a DISTINCTIVE constraint the model can only
        # satisfy if it reads the system block.
        # Console-safe single-line probes (the console splits on newlines):
        # the distinctive constraint can only be satisfied by a model that
        # actually reads the instruction text.
        out = con.run("llm infer 40 What is prostate cancer? Answer in exactly one short sentence and begin it with the word NOTE.", timeout=900)
        print("--- instruction-probe answer (single line):")
        print(out)
