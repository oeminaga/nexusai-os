"""test-llm-bitnet: real BitNet b1.58 2B4T (ternary weights, ArchKind::BitNet).

Boots the real pack (`make download-bitnet-2b && make pack-bitnet-2b`):

  1. the ternary kernel selftest passes on this CPU;
  2. the pack parses and loads: quant 5, the two sub-layer norm sections,
     squared-ReLU activation, Llama 3 BPE from tokenizer.json;
  3. two questions get the text the Hugging Face implementation gives
     (greedy, f32, 2026-12-23).  A wrong norm, activation or weight order
     still LOADS and then decodes garbage, so the text is the real check;
  4. the same greedy decode twice gives the same text.

With NEXUSAI_LLM_BITNET_POOL=1 (`make test-llm-bitnet-pool`: TCG, 8 cores, a
kernel without `qemu-hvf`) worker cores are live, and step 3/4 become one
question decoded pooled and then serial: same text, pool really used.

The disk image path comes from NEXUSAI_LLM_BITNET_DISK.  HVF when available
(TEST_QEMU_ACCEL=hvf).  Not in test-qemu-ci (0.9 GB pack).
"""
import os
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_BITNET_DISK"
PACK_LBA = 65535
# (command, start of the reference greedy text).  The second text is cut
# before its first near-tie (top-2 logit margin 0.10), which the Q8 embedding
# may settle differently from the f32 reference.
REFERENCE = (
    ("llm infer 16 What is the capital of France? Answer in one word.", "Paris"),
    ("llm infer 16 Explain in two sentences why the sky is blue.", "The sky appears blue because"),
)


def decoded_body(out: str) -> list[str]:
    skip = ("llm", "console:", "prompt cache:", "root@")
    lines: list[str] = []
    for ln in out.splitlines():
        # The answer starts on the spinner's line, in either of its forms.
        for spinner in ("(Ctrl-C to cancel)", "(^C)"):
            ln = ln.rsplit(spinner, 1)[-1]
        ln = ln.strip()
        if not ln or ln.startswith(skip):
            continue
        lines.append(ln)
    return lines


def run(kernel, log, cpu_args):
    pool = os.environ.get("NEXUSAI_LLM_BITNET_POOL") == "1"
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "6144")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get(DISK_ENV)
    assert disk, f"{DISK_ENV} not set (the Makefile target passes the prepared image)"
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=8 if pool else 1,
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

        out = con.run(f"llm model register 0 disk-blob:{PACK_LBA} small", timeout=60)
        assert "registered" in out or "slot=0" in out, f"register failed:\n{out}"
        con.run("llm model select 0", timeout=60)
        selftest = con.run("llm ternary-selftest", timeout=60)
        assert "kernel=sdot" in selftest and " PASS" in selftest, selftest
        # Resident policy: pack <= budget / 2.  The pack is 860 MiB.
        con.run("llm budget 3072", timeout=60)

        out = ""
        for _ in range(18):
            out = con.run("llm open selected", timeout=900)
            if "memory-budget-exceeded" not in out:
                break
            time.sleep(10)
        else:
            raise AssertionError(f"BitNet pack never admitted:\n{out}")
        assert "error" not in out.lower() and "failed" not in out.lower(), (
            f"BitNet pack failed to open:\n{out}"
        )

        out = con.run("llm status", timeout=60)
        assert "arch=bitnet" in out, f"arch label wrong:\n{out}"
        assert "tokenizer=HF_BPE_LLAMA3" in out, f"tokenizer label wrong:\n{out}"
        assert "dims=2560 hidden=6912 layers=30" in out, f"geometry wrong:\n{out}"

        con.run("llm cache off", timeout=60)
        if pool:
            question, expected = REFERENCE[0]
            workers = con.run("npu pool", timeout=60)
            assert "workers=0" not in workers, f"no worker cores, the run is void:\n{workers}"
            pooled = con.run(question, timeout=1800)
            status = con.run("llm status", timeout=60)
            assert "par_sdot=0 " not in status, f"the pool never ran:\n{status}"
            con.run("npu pool off", timeout=60)
            serial = con.run(question, timeout=1800)
            assert decoded_body(pooled) == decoded_body(serial), f"{pooled}\n---\n{serial}"
            assert expected in " ".join(decoded_body(pooled)), pooled
            print(status)
            return
        for question, expected in REFERENCE:
            first = con.run(question, timeout=1800)
            second = con.run(question, timeout=1800)
            assert "error" not in first.lower(), f"infer failed:\n{first}"
            body1, body2 = decoded_body(first), decoded_body(second)
            assert body1 and body1 == body2, (
                f"greedy BitNet decode not deterministic:\n{first}\n---\n{second}"
            )
            assert expected in " ".join(body1), f"not the reference text:\n{first}"
        # ANY scalar matvec means the ternary rows left the fast kernel.
        print(con.run("llm status", timeout=60))

    con.assert_transcript(BANNER, "missing CLI banner")
