"""test-prefill-cpu-ab: CPU batched prefill A/B (2026-10-31).

Boots the prepared LLM image with SMP (workers online) and checks that
`llm prefill-cpu on` — 8-token Q4xQ8 GEMM tiles with token-parallel
attention and fused SwiGLU/quantise — decodes the SAME greedy text as the
token-serial GEMV prefill, and that tiles actually ran (`tiles_done`
advances; otherwise a residency/format gate silently fell back and the
comparison would be vacuous).  Prompt cache and KV memo are turned off so
neither replays the answer.  Env: TEST_QEMU_ACCEL/CPU/MEM_MB,
NEXUSAI_LLM_CACHE_DISK, TEST_QEMU_SMP (default 5).
"""
import os
import re
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PROMPT_P = "The quick brown fox jumps over the lazy dog." * 10
INFER_TIMEOUT = 1800


def tiles(con):
    out = con.run("llm prefill-cpu status", timeout=60)
    m = re.search(r"tiles_done=(\d+)", out)
    assert m, f"tiles_done missing:\n{out}"
    return int(m.group(1))


def answer(out):
    """Generated text only: strip ANSI, the spinner frames and stat lines."""
    t = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", out).replace("\r", "")
    # The spinner redraws in place; the answer streams after its last frame.
    t = t.split("(Ctrl-C to cancel)")[-1]
    keep = [ln for ln in t.splitlines()
            if ln.strip() and not ln.startswith("llm:") and " % " not in ln]
    return "\n".join(keep).strip()


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "3072")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get("NEXUSAI_LLM_CACHE_DISK",
                          os.path.join(REPO, ".state", "llm-preloaded-encrypted.img"))
    argv = qemu_virt_argv(
        kernel, cpu_args=cpu_args, smp=int(os.environ.get("TEST_QEMU_SMP", "5")), mem=mem,
        extra=[*accel_args, "-device", "virtio-gpu-pci",
               "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
               "-device", "virtio-blk-pci,drive=vdisk0"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=900)
        con.wait_transcript(r"nexusai: llm selected model auto-loaded", timeout=300)
        out = con.run("llm status", timeout=60)
        assert re.search(r"LLM engine loaded=1", out), f"model not loaded:\n{out}"
        con.run("llm cache off", timeout=60)
        con.run("llm kvmemo off", timeout=60)
        con.run("llm prefill-cpu off", timeout=60)

        t0 = time.time()
        off = con.run(f"llm infer raw 8 {PROMPT_P}", timeout=INFER_TIMEOUT)
        t_off = time.time() - t0
        assert "llm: inference failed" not in off, off
        # Replace the live KV so the ON run recomputes the whole prompt.
        con.run("llm infer raw 2 Something entirely different", timeout=INFER_TIMEOUT)

        con.run("llm prefill-cpu on", timeout=60)
        before = tiles(con)
        t0 = time.time()
        on = con.run(f"llm infer raw 8 {PROMPT_P}", timeout=INFER_TIMEOUT)
        t_on = time.time() - t0
        assert "llm: inference failed" not in on, on
        done = tiles(con) - before
        assert done >= 8, f"CPU prefill tiles did not run (delta={done}); gate fell back"
        a_off, a_on = answer(off), answer(on)
        assert a_off and a_off == a_on, f"decoded text differs:\nOFF:\n{a_off}\nON:\n{a_on}"
        print(f"prefill-cpu-ab: tiles={done} t_off={t_off:.1f}s t_on={t_on:.1f}s")
    con.assert_transcript(BANNER, "missing CLI banner")
