"""test-llm-q8: a real dense Q8 pack (QUANT_DENSE_Q8) end to end (2026-11-15).

Boots the kernel under QEMU/HVF with the Qwen2.5-0.5B Q8 pack at LBA 65535
and checks the whole CPU path the board falls back to whenever the NPU is
unavailable (no NPU, staging latched off, `npu offload off`, CPU rescue):

  1. the pack loads and reports its `-q8` family (KV snapshots and the
     prompt cache key on that name, so it must differ from the Q4 build);
  2. `llm q8-selftest` passes;
  3. knowledge questions asked through the console chat path come back
     non-empty, factually anchored, and byte-identical across two runs
     (greedy decode with the prompt cache off — a Q8 tensor misread as Q4
     nibbles produces garbage or run-to-run noise, never this).

  4. batched CPU prefill (`llm prefill-cpu on`) runs Q8 tiles and decodes
     byte-identically to the per-token path.

Prints `ms_per_tok` from a short `llm infer` for the record (no assertion).

Disk image: NEXUSAI_LLM_Q8_DISK (pack at LBA 65535).
"""
import os
import re
import time

from harness import QemuConsole, qemu_virt_argv

CHECKS = [
    ("what is the capital of France?", ("paris",)),
    ("what is DNA?", ("deoxyribonucleic", "genetic")),
]


def answer_text(out: str) -> str:
    skip = ("console:", "llm:", "root@", "prompt cache:", "nexusai", "npu:")
    keep = []
    for ln in out.splitlines():
        # The prefill spinner redraws in place; the answer's first line
        # follows its last frame on the same serial line.
        if "(Ctrl-C to cancel)" in ln:
            ln = ln.rsplit("(Ctrl-C to cancel)", 1)[1]
        ln = re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", ln).strip()
        if ln and not ln.startswith(skip) and not ln.endswith("?"):
            keep.append(ln)
    return " ".join(keep)


def tiles_done(con) -> int:
    out = con.run("llm prefill-cpu status", timeout=60)
    m = re.search(r"tiles_done=(\d+)", out)
    assert m, f"tiles_done missing:\n{out}"
    return int(m.group(1))


def raw_answer(out: str) -> str:
    """Generated text of an `llm infer raw`: strip ANSI, spinner, stat lines."""
    t = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", out).replace("\r", "")
    t = t.split("(Ctrl-C to cancel)")[-1]
    keep = [ln for ln in t.splitlines()
            if ln.strip() and not ln.startswith("llm:") and " % " not in ln]
    return "\n".join(keep).strip()


def run(kernel, log, cpu_args):
    cpu_args = ["-cpu", "host"]
    mem = os.environ.get("TEST_QEMU_MEM_MB", "4096")
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, smp=8, mem=mem, extra=[
        "-accel", "hvf", "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={os.environ['NEXUSAI_LLM_Q8_DISK']},format=raw,id=vdisk0,snapshot=on",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
        con.run("llm enable", timeout=60)
        con.run("llm mode interactive", timeout=60)
        con.run("llm model register 0 disk-blob:65535 small", timeout=60)
        con.run("llm model select 0", timeout=60)
        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "resident" in out, out

        status = con.run("llm status", timeout=60)
        family = re.search(r"LLM family=(\S+)", status)
        assert family and family.group(1).endswith("-q8"), f"family not -q8:\n{status}"
        print(f"[q8] family={family.group(1)}")

        selftest = con.run("llm q8-selftest", timeout=60)
        assert "llm q8-selftest:" in selftest and " PASS" in selftest, selftest

        con.run("llm cache off", timeout=60)
        for question, anchors in CHECKS:
            first = answer_text(con.run(question, timeout=600))
            second = answer_text(con.run(question, timeout=600))
            print(f"[q8] q={question!r}\n     {first[:300]}")
            assert first, f"empty answer for {question!r}"
            assert first == second, f"non-deterministic for {question!r}:\n{first}\n--\n{second}"
            assert any(a in first.lower() for a in anchors), (
                f"answer for {question!r} lacks any of {anchors}:\n{first}"
            )

        # Batched CPU prefill A/B: the Q8 tile GEMM must reproduce the
        # per-token path exactly (prefilled and decoded KV rows are one
        # numeric family) and must actually run.
        prompt = "The quick brown fox jumps over the lazy dog. " * 10
        con.run("llm kvmemo off", timeout=60)
        con.run("llm prefill-cpu off", timeout=60)
        t0 = time.time()
        off = raw_answer(con.run(f"llm infer raw 8 {prompt}", timeout=900))
        t_off = time.time() - t0
        con.run("llm infer raw 2 Something entirely different", timeout=600)
        con.run("llm prefill-cpu on", timeout=60)
        before = tiles_done(con)
        t0 = time.time()
        on = raw_answer(con.run(f"llm infer raw 8 {prompt}", timeout=900))
        t_on = time.time() - t0
        ran = tiles_done(con) - before
        print(f"[q8] prefill-cpu A/B: tiles={ran} t_off={t_off:.1f}s t_on={t_on:.1f}s")
        assert ran >= 8, f"Q8 CPU prefill tiles did not run (delta={ran}); gate fell back"
        assert off and off == on, f"tile prefill changed the decode:\nOFF:\n{off}\nON:\n{on}"

        infer = con.run("llm infer 32 hello", timeout=600)
        rate = re.search(r"ms_per_tok=([0-9.]+) tok_per_sec=([0-9.]+)", infer)
        print(f"[q8] infer: {rate.group(0) if rate else 'no rate line'}")
        status = con.run("llm status", timeout=60)
        paths = re.search(r"LLM matvec .*", status)
        print(f"[q8] {paths.group(0) if paths else ''}")
        assert "scalar=0" in status, f"Q8 decode hit the row-at-a-time path:\n{status}"
