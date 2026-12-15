"""test-llm-moe-real: real OLMoE-1B-7B-Instruct (pack v4 MoE) end-to-end.

Unlike test-llm-moe (synthetic 2-layer pack), this boots the REAL
4.3 GB `olmoe-instruct-hf-q4` pack (allenai/OLMoE-1B-7B-0924-Instruct via
tools/gguf_to_nxllm.py's streaming builder) and verifies:

  1. the 64-expert / top-8 pack parses and loads (`llm open selected`);
  2. `llm status` reports arch=olmoe, tokenizer=HF_BPE_GPTNEOX, moe=8/64
     and the real geometry (dim 2048, 16 layers, vocab 50304);
  3. two identical greedy decodes produce identical text — with real
     weights this is a meaningful sentence, and determinism pins the
     router/expert accumulate path against cross-run state leaks.

Memory: the pack is 4.3 GB resident, so QEMU gets -m 8192 (host RAM
permitting; the streaming disk-blob path bounds the rest).  HVF when
available (TEST_QEMU_ACCEL=hvf); TCG works but is minutes per token.
The disk image path comes from NEXUSAI_LLM_MOE_REAL_DISK.
"""
import os
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_REAL_DISK"
PACK_LBA = 65535


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "8192")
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
        # The operator memory budget defaults to 2 GiB and the resident
        # policy requires pack <= budget/2 — the 4.3 GB OLMoE pack needs an
        # explicit raise first (`llm budget <mb>`, persisted config knob).
        # EXCEPT under NEXUSAI_MOE_STREAM=1 (the board-path rehearsal):
        # streamed weights must stay windowed — the default 4 GiB budget
        # puts 4.03 GiB over budget/2, which is exactly what selects the
        # streaming window instead of a resident pull.
        if not os.environ.get("NEXUSAI_MOE_STREAM"):
            out = con.run("llm budget 10240", timeout=60)
        # Streamed rehearsal needs NO residency override since 2026-11-06:
        # the MoE carve-out (llm_engine::header_is_moe) streams MoE packs
        # under the require-resident default — dense packs still refuse.
        # Deliberately exercising that default path here is the point.

        # The predictive CPU-admission gate defers loads while the boot
        # forecast is hot — retry with pauses (see llm_moe.py).
        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=600)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"OLMoE pack never admitted (CPU gate stuck?):\n{out}")
        assert "error" not in out.lower() and "failed" not in out.lower(), (
            f"OLMoE pack failed to open:\n{out}"
        )

        out = con.run("llm status", timeout=60)
        # Q2S pack (test-llm-moe-q2s) carries its own family label.
        expect_family = os.environ.get("NEXUSAI_MOE_EXPECT_FAMILY", "olmoe-instruct-hf-q4")
        assert f"LLM family={expect_family}" in out, f"family label wrong:\n{out}"
        assert "arch=olmoe" in out, f"arch label wrong:\n{out}"
        assert "tokenizer=HF_BPE_GPTNEOX" in out, f"tokenizer label wrong:\n{out}"
        assert "moe=8/64" in out, f"MoE geometry missing from status:\n{out}"
        assert "dims=2048 hidden=1024 layers=16" in out, f"geometry wrong:\n{out}"

        con.run("llm cache off", timeout=60)
        # Streamed rehearsal (2026-11-07): arm the raw-Q4 expert-slice RAM
        # cache so the two decodes below pin BOTH cache properties that
        # matter — the cache actually fills (slices > 0), and cached slices
        # decode bit-identically to disk-read ones (the determinism gate
        # below compares infer 1, which fills the cache, against infer 2,
        # which serves the hot prefix of it from RAM).  512 MiB fits the
        # 4 GiB stream guest; hit RATE is router-locality-dependent and
        # deliberately NOT asserted (LRU + sequential scan thrashes below
        # the working-set size).
        if os.environ.get("NEXUSAI_MOE_STREAM"):
            out = con.run("llm moe-cache 512", timeout=60)
            assert "budget updated" in out, f"moe-cache set failed:\n{out}"
            out = con.run("llm moe-cache", timeout=60)
            assert "budget_mb=512" in out, f"moe-cache status wrong:\n{out}"
        first = con.run("llm infer raw 8 hello", timeout=1800)
        second = con.run("llm infer raw 8 hello", timeout=1800)
        assert "error" not in first.lower(), f"first infer failed:\n{first}"

        def decoded_body(out: str) -> list[str]:
            skip = ("llm", "console:", "prompt cache:", "root@")
            lines: list[str] = []
            for ln in out.splitlines():
                if "(Ctrl-C to cancel)" in ln:
                    # Spinner can print twice on one line (warmup-skipped
                    # first infer); the decoded text follows the LAST marker.
                    ln = ln.rsplit("(Ctrl-C to cancel)", 1)[1]
                ln = ln.strip()
                if not ln or ln.startswith(skip):
                    continue
                lines.append(ln)
            return lines

        body1, body2 = decoded_body(first), decoded_body(second)
        assert body1 and body1 == body2, (
            f"greedy MoE decode not deterministic:\n{first}\n---\n{second}"
        )

        if os.environ.get("NEXUSAI_MOE_STREAM"):
            out = con.run("llm moe-cache", timeout=60)
            import re

            m = re.search(r"slices=(\d+)", out)
            assert m and int(m.group(1)) > 0, (
                f"Q4 slice cache never filled in stream mode:\n{out}"
            )

    con.assert_transcript(BANNER, "missing CLI banner")
