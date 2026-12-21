"""llm_dense_pool_repro: pooled-vs-serial DENSE decode A/B with LIVE worker cores (2026-11-13).

Sibling of llm_moe_pool_repro for the dense Qwen2.5-1.5B path: the DigiCyst
board failure was `llm infer 10 hello!` -> zero output on the accelerated
path while the serial reference answered.  The dense pool paths (Q4 SDOT
matvec fan-out incl. the 151k-row classifier) only execute on SMP boards —
the stock LLM image is single_core and every QEMU gate boots with zero
worker cores — so this is the first emulation-side exercise of them.

Boots the prepared run-llm disk (Qwen2.5-1.5B auto-loads at boot) under TCG
with smp=8 (PSCI works -> cores 4..7 become workers), then:

  1. prints `npu pool` (worker count must be > 0, else the run is void);
  2. `llm infer 10 hello!` pooled, then the same prompt after `npu pool off`;
  3. prints both decoded bodies and a POOL-REPRO verdict line.

A gate since 2026-11-17 (`make test-llm-dense-pool`): the load-time pool
parity probe must match and pooled text must equal serial text.  Needs the
prepared real-model disk, so it is not in test-qemu-ci.
"""
import os

from harness import QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_CACHE_DISK"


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
        smp=8,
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
        # The parity probe runs from the console's idle tick (no key for 3 s
        # at the prompt, 2026-12-20) and a typed byte abandons the run, so
        # wait for its verdict before typing.  The line reaches the UART
        # because this target builds with NEXUSAI_CONSOLE_NOTICES=1.
        con.wait_transcript(r"llm: (pool parity ok|POOL PARITY FAIL)", timeout=1800)
        out = con.run("npu pool", timeout=60)
        print(f"=== npu pool ===\n{out}")
        assert "workers=0" not in out, f"no workers online under TCG smp=8 — run is void:\n{out}"
        # The prepared image auto-loads the dense model at boot (QWen2.5-1.5B,
        # slot 0).  Wait for the load bar to finish if it is still running.
        con.run("llm status", timeout=120)
        # Load-time pool parity probe (dense since 2026-11-17): two short
        # greedy runs, pooled vs serial, both on the CPU matvec family.  It
        # must have run and matched before any prompt is trusted.
        con.wait_transcript(r"llm: (pool parity ok|POOL PARITY FAIL)", timeout=1800)
        con.assert_not_transcript(r"POOL PARITY FAIL", "dense pool parity probe diverged")
        out = con.run("npu pool", timeout=60)
        assert "state=enabled" in out, f"pool not enabled after the parity probe:\n{out}"
        con.run("llm cache off", timeout=60)
        pooled = con.run("llm infer 10 hello!", timeout=1800)
        print(f"=== pooled infer ===\n{pooled}")
        # `llm soak` (2026-11-18): the repeat-and-compare verb the board
        # soak uses.  Three pooled runs of one greedy prompt must be the
        # same bytes, and the verb itself must work before it costs a flash.
        soak = con.run("llm soak 3 6 hello!", timeout=1800)
        print(f"=== soak ===\n{soak}")
        assert "runs=3 mismatches=0" in soak and "PASS" in soak, f"llm soak did not pass:\n{soak}"
        # Decode mode (phase 2): workers poll between jobs and core 0 claims
        # no tiles.  Scheduling only, so the text must not move.
        con.run("npu pool spin on", timeout=60)
        con.run("npu pool primary off", timeout=60)
        out = con.run("npu pool", timeout=60)
        assert "primary=OFF" in out and "spin=ON" in out, f"decode mode not set:\n{out}"
        decode_mode = con.run("llm infer 10 hello!", timeout=1800)
        print(f"=== decode-mode infer ===\n{decode_mode}")
        con.run("npu pool spin off", timeout=60)
        con.run("npu pool primary on", timeout=60)
        con.run("npu pool off", timeout=60)
        serial = con.run("llm infer 10 hello!", timeout=1800)
        print(f"=== serial infer ===\n{serial}")
        b3 = decoded_body(decode_mode)
        assert b3 == decoded_body(serial), f"decode-mode {b3!r} != serial {decoded_body(serial)!r}"

        b1, b2 = decoded_body(pooled), decoded_body(serial)
        print(f"=== bodies ===\npooled: {b1}\nserial: {b2}")
        # Gate (2026-11-17, decode-speed plan phase 1): pooled text must equal
        # serial text and be non-empty.  The verdict lines below stay for the
        # bisection use this scenario started as.
        assert b1 and b1 == b2, f"pooled {b1!r} != serial {b2!r}"
        if b1 == b2 and b1:
            print("POOL-REPRO: match (pool reproduces serial — pool not the corruptor here)")
        elif not b1 and b2:
            print("POOL-REPRO: REPRODUCED (pooled empty, serial answered)")
        else:
            print("POOL-REPRO: DIVERGE (pooled text differs from serial)")
