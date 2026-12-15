"""llm_moe_pool_repro: pooled-vs-serial MoE decode A/B with LIVE worker cores (2026-11-13).

Every other MoE QEMU gate runs with no worker cores online (HVF boots never
bring up secondaries; llm_moe_real hardcodes smp=1), so the llm_workers pool
fan-out — the suspect in the 2026-11-13 DigiCyst MoE empty-decode (serial
reference answered, pooled produced zero output) — has never run under QEMU.

This scenario boots the resident OLMoE Q2S image under TCG with smp=8 (PSCI
works there, cores 4..7 become workers), then:

  1. prints `npu pool` (worker count must be > 0, else the run is void);
  2. `llm infer` the same prompt twice — pooled, then `npu pool off` serial;
  3. prints both decoded bodies and a POOL-REPRO verdict line.

Not a gate — a bisection harness.  Same pack the board runs, same kernel
build minus qemu-hvf.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_REAL_DISK"
PACK_LBA = 65535
PROMPT = "what is the capital of france?"


def decoded_body(out: str) -> list[str]:
    skip = ("llm", "console:", "prompt cache:", "root@", "npu")
    lines: list[str] = []
    for ln in out.splitlines():
        if "(Ctrl-C to cancel)" in ln:
            ln = ln.rsplit("(Ctrl-C to cancel)", 1)[1]
        ln = ln.strip()
        if not ln or ln.startswith(skip):
            continue
        lines.append(ln)
    return lines


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "8192")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=8,  # the whole point: cores 4..7 come up and run run_worker
        mem=mem,
        extra=[
            *accel_args,
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=900)
        out = con.run("npu pool", timeout=60)
        print(f"=== npu pool ===\n{out}")
        assert "workers=0" not in out, f"no workers online under TCG smp=8 — run is void:\n{out}"

        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, out
        con.run("llm model select 0", timeout=60)
        con.run("llm budget 10240", timeout=60)
        out = ""
        for _ in range(60):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"OLMoE pack never admitted:\n{out}")
        assert "failed" not in out.lower(), f"open failed:\n{out}"
        # The pool-parity probe should have run at the open warmup (MoE +
        # workers + resident): surface its verdict.
        print(f"=== open ===\n{out}")

        con.run("llm cache off", timeout=60)
        pooled = con.run(f"llm infer 16 {PROMPT}", timeout=1800)
        print(f"=== pooled infer ===\n{pooled}")
        # Which expert path the pooled run took (CPU batching is default ON
        # since 2026-11-15): the layer counter must have moved, or this run
        # compared the per-expert path instead.
        batch = con.run("npu moe-experts", timeout=60)
        for ln in batch.splitlines():
            if "cpu batch=" in ln:
                print(f"=== expert path after the pooled run ===\n{ln.strip()}")
        con.run("npu pool off", timeout=60)
        serial = con.run(f"llm infer 16 {PROMPT}", timeout=1800)
        print(f"=== serial infer ===\n{serial}")

        b1, b2 = decoded_body(pooled), decoded_body(serial)
        print(f"=== bodies ===\npooled: {b1}\nserial: {b2}")
        if b1 == b2 and b1:
            print("POOL-REPRO: match (pool reproduces serial — pool not the corruptor here)")
        elif not b1 and b2:
            print("POOL-REPRO: REPRODUCED (pooled empty, serial answered)")
        else:
            print("POOL-REPRO: DIVERGE (pooled text differs from serial)")
