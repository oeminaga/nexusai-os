"""test-llm-qwen3: real Qwen3-4B-Instruct-2507 (dense, ArchKind::Qwen3).

Boots the real pack (`make download-qwen3-4b && make pack-qwen3-4b`) and
checks the three things the Qwen 3 port changed against Qwen 2:

  1. the pack parses and loads: per-head QK-norm section, no q/k/v bias
     section, head_dim 128 with 32 heads over dim 2560, and theta
     5,000,000 in the whole-unit `rope_theta_x1000` encoding;
  2. `llm status` names arch=qwen3 with the real geometry;
  3. a templated question gets the right answer.  A wrong QK norm, a
     wrong theta or a wrong head split all still LOAD and then decode
     garbage, so the answer is the real check - and the same greedy
     decode twice must give the same text.

The disk image path comes from NEXUSAI_LLM_QWEN3_DISK.  HVF when available
(TEST_QEMU_ACCEL=hvf); under TCG a 36-layer 4 B model is minutes per token.
Not in test-qemu-ci (2.8 GiB pack).
"""
import os
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_QWEN3_DISK"
PACK_LBA = 65535


def decoded_body(out: str) -> list[str]:
    skip = ("llm", "console:", "prompt cache:", "root@")
    lines: list[str] = []
    for ln in out.splitlines():
        # The answer follows the progress line, which names Ctrl-C in a short
        # form while it counts prefill tokens.
        for mark in ("(Ctrl-C to cancel)", "(^C)"):
            if mark in ln:
                ln = ln.rsplit(mark, 1)[1]
        ln = ln.strip()
        if not ln or ln.startswith(skip):
            continue
        lines.append(ln)
    return lines


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "12288")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set (the Makefile target passes the prepared image)"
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
        assert "registered" in out or "slot=0" in out, f"register failed:\n{out}"
        con.run("llm model select 0", timeout=60)
        # Resident policy: pack <= budget / 2.  The pack is 2.85 GiB.
        con.run("llm budget 10240", timeout=60)

        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"Qwen3 pack never admitted:\n{out}")
        assert "error" not in out.lower() and "failed" not in out.lower(), (
            f"Qwen3 pack failed to open:\n{out}"
        )

        out = con.run("llm status", timeout=60)
        assert "arch=qwen3" in out, f"arch label wrong:\n{out}"
        assert "tokenizer=HF_BPE_QWEN2" in out, f"tokenizer label wrong:\n{out}"
        assert "dims=2560 hidden=9728 layers=36" in out, f"geometry wrong:\n{out}"

        con.run("llm cache off", timeout=60)
        question = "llm infer 16 What is the capital of France? Answer in one word."
        first = con.run(question, timeout=1800)
        second = con.run(question, timeout=1800)
        assert "error" not in first.lower(), f"first infer failed:\n{first}"
        body1, body2 = decoded_body(first), decoded_body(second)
        assert body1 and body1 == body2, (
            f"greedy Qwen3 decode not deterministic:\n{first}\n---\n{second}"
        )
        assert "Paris" in " ".join(body1), f"wrong answer from Qwen3:\n{first}"

    con.assert_transcript(BANNER, "missing CLI banner")
