import os, time
from harness import QemuConsole, qemu_virt_argv

PROMPT = "llm infer 8 " + "Tell me about preventive health screening and its benefits. " * 6
REPS = 3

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
        con.run("llm kvmemo off", timeout=60)
        results = {}
        for label, pre in [("batch-ON", None), ("batch-OFF", "llm prefill-cpu off")]:
            if pre:
                print(con.run(pre, timeout=60))
            walls = []
            text = ""
            for rep in range(REPS):
                # Break the engine's in-memory KV prefix reuse so every rep
                # pays a full 72-token prefill.
                con.run(f"llm infer 1 prefix-breaker-{label}-{rep}", timeout=300)
                t0 = time.time()
                out = con.run(PROMPT, timeout=900)
                dt = time.time() - t0
                walls.append(dt)
                if rep == 0:
                    for line in out.splitlines():
                        line = line.strip()
                        if "ms_per_tok" in line:
                            print(f"[{label}] {line}")
                        elif line and not line.startswith(("llm:", "console:", "root@")):
                            text += line + "\n"
            results[label] = (min(walls), text.strip())
            print(f"[{label}] walls={['%.1f' % w for w in walls]} min={min(walls):.1f}s")
            out = con.run("llm prefill-cpu status", timeout=60)
            print(out.strip().splitlines()[-1])
        on, off = results["batch-ON"], results["batch-OFF"]
        same = on[1] == off[1]
        print(f"[cmp] outputs_identical={same}")
        if not same:
            print(f"[cmp] ON : {on[1][:200]!r}")
            print(f"[cmp] OFF: {off[1][:200]!r}")
        speedup = off[0] / on[0] if on[0] > 0 else 0.0
        print(f"[cmp] prefill_wall_speedup={speedup:.2f}x")
        assert same, "tile path changed the output"
        assert speedup > 1.0, f"tile not faster: {speedup:.2f}x"
