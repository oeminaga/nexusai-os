"""test-llm-moe: MoE (OLMoE arch, pack v4) end-to-end on a synthetic pack.

Boots QEMU with a small virtio-blk image carrying a deterministic tiny
OLMoE-architecture pack (tools/gen_tiny_moe_pack.py — random weights, fixed
seed; NOT a language model) at LBA 65535, then:

  1. `llm model register 0 disk-blob:65535 small` + `llm model select 0`;
  2. `llm open selected` must load the pack (v4 header + MoE block parse,
     router/expert tensor layout, OLMoE full-dim QK norms);
  3. `llm status` must report `arch=olmoe`, `tokenizer=HF_BPE_GPTNEOX` and
     the MoE geometry `moe=2/8`;
  4. two identical greedy `llm infer` runs must produce identical output —
     the router's top-k selection is deterministic, so any nondeterminism
     in the expert path (uninitialised scratch, stale cache) shows here.

The disk image path comes from NEXUSAI_LLM_MOE_DISK; the Makefile target
`test-llm-moe` builds it with tools/append_pack_to_image.py.
"""
import os
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_DISK"
PACK_LBA = 65535


def run(kernel, log, cpu_args):
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set (the Makefile target passes the prepared image)"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, f"register failed:\n{out}"
        out = con.run("llm model select 0", timeout=60)

        # `llm open` passes through the predictive CPU-admission gate
        # (`resource::try_admit_cpu(ModelLoad)`), which refuses while the
        # boot-time CPU forecast is still high — on TCG that is tens of
        # seconds past the prompt.  Retry with host-side pauses until the
        # gate clears; a REAL pack error never mentions
        # memory-budget-exceeded-unless-deferred, so match the gate's exact
        # refusal string instead of guessing.
        out = ""
        for attempt in range(18):
            out = con.run("llm open selected", timeout=180)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"MoE pack never admitted (CPU gate stuck?):\n{out}")
        assert "error" not in out.lower() and "failed" not in out.lower(), (
            f"MoE pack failed to open:\n{out}"
        )

        out = con.run("llm status", timeout=60)
        assert "LLM family=olmoe-tiny-test-q4" in out, f"family label wrong:\n{out}"
        assert "arch=olmoe" in out, f"arch label wrong:\n{out}"
        assert "tokenizer=HF_BPE_GPTNEOX" in out, f"tokenizer label wrong:\n{out}"
        assert "moe=2/8" in out, f"MoE geometry missing from status:\n{out}"

        # Greedy decode determinism across two identical runs: the expert
        # router + accumulate path must not carry state between inferences.
        # The prompt cache is disabled so BOTH runs compute fresh (a hit
        # replays with a different status line, not different text).
        con.run("llm cache off", timeout=60)
        first = con.run("llm infer raw 8 hello", timeout=180)
        second = con.run("llm infer raw 8 hello", timeout=180)
        assert "error" not in first.lower(), f"first infer failed:\n{first}"

        def decoded_body(out: str) -> list[str]:
            # Keep only the generated-text lines: drop prompts, status
            # chatter, spinners and the per-run timing line.  The prefill
            # spinner can glue itself to the first output piece (no newline
            # between "(Ctrl-C to cancel)" and the text), so cut at the
            # spinner marker instead of dropping the whole line.
            skip = ("llm", "console:", "prompt cache:", "root@")
            lines: list[str] = []
            for ln in out.splitlines():
                if "(Ctrl-C to cancel)" in ln:
                    ln = ln.split("(Ctrl-C to cancel)", 1)[1]
                ln = ln.strip()
                if not ln or ln.startswith(skip):
                    continue
                lines.append(ln)
            return lines

        body1, body2 = decoded_body(first), decoded_body(second)
        assert body1 and body1 == body2, (
            f"greedy MoE decode not deterministic:\n{first}\n---\n{second}"
        )

        # `llm unload all` (2026-11-13): drops the live model (and planner,
        # none here) with a freed-memory account; the pack must then reopen
        # through the smart-admission pre-step and decode the same bytes.
        out = con.run("llm unload all", timeout=120)
        assert "llm: unloaded model (no planner was loaded)" in out, f"unload all:\n{out}"
        assert "MB low heap" in out, f"unload all gave no freed-memory account:\n{out}"
        out = con.run("llm unload all", timeout=120)
        assert "unloaded nothing" in out, f"second unload all not idempotent:\n{out}"
        out = con.run("llm unload everything", timeout=60)
        assert "usage llm unload [all]" in out, f"bad target accepted:\n{out}"
        out = con.run("llm open selected", timeout=180)
        assert "model runtime loaded" in out, f"reopen after unload all failed:\n{out}"
        third = con.run("llm infer raw 8 hello", timeout=180)
        assert decoded_body(third) == body1, (
            f"decode changed after unload all + reopen:\n{first}\n---\n{third}"
        )

    con.assert_transcript(BANNER, "missing CLI banner")
