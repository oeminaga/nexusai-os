"""llm_moe_q2s_quality: chat-mode quality probe for the Q2S pack (2026-11-08).

Board paste showed resident Q2S decode degrading on a real question
("what is prostate cancer?" -> "re-r\" (b{n") while the llama.cpp Q2_K
reference answers cleanly.  Runs the SAME chat-mode prompts in QEMU on the
Q2S pack disk so we can tell an engine/quantizer bug (reproduces in QEMU)
from a board-specific one (NPU attention staging interplay).

Not a CI gate — a diagnostic harness.  Prints, doesn't assert.
"""
import os

from harness import QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_REAL_DISK"
PACK_LBA = 65535

PROMPTS = [
    "hello",
    "what is the capital of france",
    "what is prostate cancer?",
]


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
        con.boot(timeout=600)
        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, f"register failed:\n{out}"
        con.run("llm model select 0", timeout=60)
        con.run("llm budget 10240", timeout=60)
        import time

        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=600)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        assert "failed" not in out.lower(), f"open failed:\n{out}"
        con.run("llm cache off", timeout=60)
        # Board parity knob (2026-11-08): the 5B persists ctx=3072 while the
        # pack defaults to 1024 — the KV strides scale with ctx, so the
        # reference probe must match the board's context length.
        con.run("llm context 3072", timeout=60)
        # llm-trace builds only: also dump layer-0 tensors at this decode
        # position (the board divergence starts at the first decode tokens).
        if tp := os.environ.get("NEXUSAI_TRACE_POS"):
            con.run(f"llm tracepos {tp}", timeout=60)
        print("=== Q2S chat-mode quality probe ===")
        for prompt in PROMPTS:
            out = con.run(f"llm infer 12 {prompt}", timeout=600)
            print(f"--- prompt: {prompt}")
            print(out)
        # Route-table reference for the board A/B (2026-11-08): clear, one
        # chat-mode hello, dump.  The board runs the identical sequence and
        # the two MOEROUTE tables are diffed — divergence localises the
        # corruption before the router, identical tables put it in the
        # expert matvecs.
        con.run("llm moe-routes clear", timeout=60)
        con.run("llm infer 12 hello", timeout=600)
        out = con.run("llm moe-routes", timeout=120)
        print("--- moe-routes after one chat hello:")
        print(out)
        # Console chat path on the MoE (2026-11-09, board showed EMPTY
        # answers): a bare question routes through the agent plan gate +
        # system prompt + history assembly — a different prompt pipeline
        # than `llm infer`.  Local repro for the blank-answer bug.
        print("--- console chat on MoE:")
        out = con.run("what is the capital of france?", timeout=900)
        print(out)
        # Long-prompt quality probe: the console path prepends the agent
        # system instruction (~50 tokens of rules); if the Q2S model falters
        # HERE (via llm infer, no pipeline), the empty console answer is a
        # model-quality ceiling, not a pipeline bug.
        print("--- long structured prompt on MoE:")
        out = con.run(
            "llm infer 16 Answer the question following the rules. Rule one: answer in plain English. Rule two: keep it to one short sentence. Rule three: answer only the question asked, no bullet points, no markdown. Question: what is prostate cancer?",
            timeout=900,
        )
        print(out)
        # Staged-int8 CPU twin arm (2026-11-09, mode 2): the expert slices
        # stage once into the int8 LRU and decode runs the bit-exact CPU
        # twin GEMV (int8_gemm) — no NPU needed, so QEMU exercises the real
        # path the board runs under `npu moe-experts cpu`.  Text may differ
        # slightly from the Q2S-CPU arm above (different numeric family);
        # the check is coherence, not equality.
        print("--- moe-experts cpu (staged int8 twin GEMV):")
        out = con.run("npu moe-experts cpu", timeout=60)
        print(out)
        con.run("llm cache clear", timeout=60)
        for prompt in PROMPTS:
            out = con.run(f"llm infer 12 {prompt}", timeout=900)
            print(f"--- [moe-cpu] prompt: {prompt}")
            print(out)
        out = con.run("npu moe-experts", timeout=60)
        print("--- staging lru after cpu-mode infers:")
        print(out)
        # CPU expert batching (2026-11-15, default ON): two pooled dispatches
        # per layer instead of 24 must decode BIT-IDENTICALLY to the
        # per-expert path, and must actually be the path that ran.
        print("--- moe-experts batch A/B (CPU experts):")
        con.run("npu moe-experts off", timeout=60)

        def gen(o):
            keep = [ln for ln in o.replace("\r", "").splitlines()
                    if ln.strip() and not ln.startswith("llm:") and " % " not in ln]
            return "\n".join(keep).split("(Ctrl-C to cancel)")[-1].strip()

        def batch_layers():
            m = __import__("re").search(r"cpu batch=\w+ layers=(\d+)", con.run("npu moe-experts", timeout=60))
            assert m, "cpu batch status line missing"
            return int(m.group(1))

        def tile_layers():
            m = __import__("re").search(r"prefill_layers=(\d+)", con.run("npu moe-experts", timeout=60))
            assert m, "prefill_layers counter missing"
            return int(m.group(1))

        # Long enough that the prefill tile gathers several tokens per
        # expert (the batched tile path, 2026-11-15) before the decode.
        ab_prompt = (
            "The kidneys filter the blood and remove waste as urine. They also "
            "control blood pressure, keep salts in balance and make a hormone "
            "that drives red blood cell production. In one short sentence, "
            "what is the capital of france"
        )
        answers = {}
        ran = {}
        tiles = {}
        for mode in ("off", "on"):
            print(con.run(f"npu moe-experts batch {mode}", timeout=60))
            con.run("llm cache clear", timeout=60)
            # The live KV rows of the previous arm would be reused as a
            # prefix (no prefill at all); an unrelated prompt evicts them.
            con.run("llm infer 1 zebra", timeout=900)
            before = batch_layers()
            tiles_before = tile_layers()
            raw = con.run(f"llm infer 24 {ab_prompt}", timeout=1800)
            for ln in raw.replace("\r", "").splitlines():
                if ln.startswith("llm: prefill tokens="):
                    print(f"batch {mode}: {ln}")
            assert "moe prefill tile abort" not in raw, raw
            answers[mode] = gen(raw)
            ran[mode] = batch_layers() - before
            tiles[mode] = tile_layers() - tiles_before
        print(f"batch off: layers={ran['off']} prefill_layers={tiles['off']}  "
              f"batch on: layers={ran['on']} prefill_layers={tiles['on']}")
        print(answers["on"])
        assert ran["off"] == 0, f"batch off still ran the batched path ({ran['off']} layers)"
        assert ran["on"] > 0, "batch on never ran the batched path"
        assert tiles["off"] == 0, f"batch off still ran the batched tile ({tiles['off']} layers)"
        assert tiles["on"] > 0, "batch on never ran the batched prefill tile"
        assert answers["off"] and answers["off"] == answers["on"], (
            f"CPU expert batching changed the decode:\nOFF:\n{answers['off']}\nON:\n{answers['on']}"
        )

        # Stacked-NPU mode (2026-11-15, mode 3) on a host WITHOUT an NPU:
        # every layer must decline the stack and fall back to the CPU
        # expert path, so the answer equals the mode-0 answer and the stack
        # counters stay at zero.  (The stacked dispatch itself is board-only.)
        print("--- moe-experts stack (no NPU here: must fall back cleanly):")
        con.run("npu moe-experts off", timeout=60)
        con.run("llm cache clear", timeout=60)
        base = con.run("llm infer 12 what is the capital of france", timeout=900)
        print(con.run("npu moe-experts stack", timeout=60))
        con.run("llm cache clear", timeout=60)
        stacked = con.run("llm infer 12 what is the capital of france", timeout=900)
        status = con.run("npu moe-experts", timeout=60)
        print(status)

        def text(o):
            keep = [ln for ln in o.replace("\r", "").splitlines()
                    if ln.strip() and not ln.startswith("llm:") and " % " not in ln]
            return "\n".join(keep).split("(Ctrl-C to cancel)")[-1].strip()

        assert text(base) and text(base) == text(stacked), (
            f"mode 3 without an NPU changed the decode:\nOFF:\n{text(base)}\nSTACK:\n{text(stacked)}"
        )
        assert "stack layers=0 " in status and "npu_calls=0 " in status, status
        con.run("npu moe-experts off", timeout=60)
