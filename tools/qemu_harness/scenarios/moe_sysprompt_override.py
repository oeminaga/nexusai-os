import os, time
from harness import QemuConsole, qemu_virt_argv

# Operator system-prompt override on the LOCAL chat route (2026-11-12):
# `llm prompt set system_prompt` must steer the on-device answer verbatim.
def run(kernel, log, cpu_args):
    cpu_args = ["-cpu", "host"]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem="8192", extra=[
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
        out = con.run("llm prompt set system_prompt You are a grumpy pirate. Start every answer with the word Arr.", timeout=60)
        print(out.strip().splitlines()[-1] if out.strip() else "")
        out = con.run("llm prompt show system_prompt", timeout=60)
        assert "(override)" in out, out
        out = con.run("chat what is prostate cancer?", timeout=300)
        low = out.lower()
        assert "arr" in low, f"override not reflected in answer: {out[-400:]}"
        print("[override] answer starts per override: OK")
