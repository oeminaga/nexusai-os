"""llm_dense_switch: dense Qwen 1.5B -> 0.5B -> 1.5B model switch (2026-11-15).

Board: after `llm model select 1; llm open selected; llm model select 0;
llm open selected` the 1.5B decoded garbage on BOTH the NPU and CPU paths,
survived `llm cache clear`, and `llm verify` matched the host CRC
(0x17e9d49a) — the pack bytes are intact, so the damage is per-model state
that a switch carries over.  A boot that loads the 1.5B and then stages the
0.5B planner shows the same garbage.  QEMU runs the CPU path only, which on
the board was broken too, so this replays the exact operator sequence.

Disk: 1.5B pack at LBA 65535, 0.5B pack at LBA 4194304 (NEXUSAI_DENSE_SWITCH_DISK).
Not a CI gate — a bug-isolation harness.
"""
import os
import time

from harness import QemuConsole, qemu_virt_argv

PRIMARY_LBA = 65535
SMALL_LBA = 4194304


def _open(con, label):
    for _ in range(18):
        out = con.run("llm open selected", timeout=900)
        if "memory-budget-exceeded" not in out:
            break
        time.sleep(10)
    assert "failed" not in out.lower(), f"{label} open:\n{out}"
    return out


def _probe(con, label):
    out = con.run("llm infer 20 hello", timeout=900)
    print(f"--- {label}: infer hello")
    print(out)
    return out


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get("NEXUSAI_DENSE_SWITCH_DISK")
    assert disk, "NEXUSAI_DENSE_SWITCH_DISK not set (dual-pack image)"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=int(os.environ.get("TEST_QEMU_SMP", "4")),
        mem=os.environ.get("TEST_QEMU_MEM_MB", "8192"),
        extra=[
            *accel_args,
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
        # Board image budget (6656 MB): the 1.1 GB pack must go resident
        # (half-budget rule) on non-HVF builds too.
        con.run("llm budget 6656", timeout=60)
        con.run(f"llm model register 0 disk-blob:{PRIMARY_LBA} small", timeout=60)
        con.run(f"llm model register 1 disk-blob:{SMALL_LBA} small", timeout=60)

        # 1. Baseline: the 1.5B on its own.
        con.run("llm model select 0", timeout=60)
        _open(con, "1.5B first")
        print(con.run("llm verify", timeout=600))
        base = _probe(con, "1.5B baseline")

        # 2. The operator's switch: the 0.5B becomes the primary...
        con.run("llm model select 1", timeout=60)
        _open(con, "0.5B")
        _probe(con, "0.5B")

        # 3. ...then back to the 1.5B, no unload in between.
        con.run("llm model select 0", timeout=60)
        _open(con, "1.5B again")
        print(con.run("llm verify", timeout=600))
        after = _probe(con, "1.5B after switch")
        con.run("llm cache clear", timeout=60)
        cleared = _probe(con, "1.5B after switch + cache clear")
        print(con.run("llm status", timeout=60))

        print(con.run("npu pool", timeout=60))

        def text(out):
            # Strip the progress bar prefix and every status line; keep
            # only the decoded body (same rule as llm_dense_pool_repro).
            skip = ("llm", "console:", "prompt cache:", "root@", "npu")
            keep = []
            for ln in out.splitlines():
                if "(Ctrl-C to cancel)" in ln:
                    ln = ln.rsplit("(Ctrl-C to cancel)", 1)[1]
                ln = ln.strip()
                if ln and not ln.startswith(skip):
                    keep.append(ln)
            return "\n".join(keep)

        print("=== baseline:", repr(text(base)))
        print("=== after   :", repr(text(after)))
        print("=== cleared :", repr(text(cleared)))
        print("=== VERDICT:", "REPRODUCED (switch changes output)"
              if text(cleared) != text(base) else "not reproduced (identical)")
