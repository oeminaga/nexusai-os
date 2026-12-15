"""llm_moe_routes: MoE routing-frequency corpus run (expert-pruning analysis).

Boots the resident real OLMoE pack (same disk image as llm_moe_real), clears
the route counters, runs a small mixed corpus (chat / medical / code /
reasoning) with the prompt cache OFF so every token actually decodes, then
dumps `llm moe-routes`.  The MOEROUTE lines land in the serial log for
tools/moe_route_analysis.py.

Not a CI gate — an analysis harness (`make moe-route-analysis`).
"""
import os
import time

from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_ENV = "NEXUSAI_LLM_MOE_REAL_DISK"
PACK_LBA = 65535

# Deliberately mixed: the pruning question is "does the router concentrate
# on few experts for the prompts this device actually serves".
CORPUS = [
    "hello, how are you",
    "what is the capital of france",
    "explain what a kidney does in one paragraph",
    "what are common symptoms of diabetes",
    "how is hypertension diagnosed",
    "what does a creatinine blood test measure",
    "write a python function that reverses a string",
    "write a sql query that counts rows per day",
    "summarize the plot of a mystery novel in two sentences",
    "what is the difference between a virus and a bacterium",
    "list three side effects of ibuprofen",
    "how do i take a patients blood pressure correctly",
    "what is the normal range for blood glucose",
    "translate good morning to german",
    "what is 17 times 23",
    "explain the difference between tcp and udp",
    "give me a short bedtime story about a robot",
    "what is the meaning of the word triage",
    "how does an ecg machine work",
    "what should a patient do before a blood draw",
    "explain photosynthesis to a ten year old",
    "what is the boiling point of water at sea level",
    "how do i treat a minor burn at home",
    "what causes high cholesterol",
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
        con.run("llm budget 10240", timeout=60)
        # The predictive CPU-admission gate defers loads while the boot
        # forecast is hot — retry with pauses (same as llm_moe_real).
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
        con.run("llm cache off", timeout=60)
        out = con.run("llm moe-routes clear", timeout=60)
        assert "cleared" in out, f"moe-routes clear failed:\n{out}"

        for i, prompt in enumerate(CORPUS):
            out = con.run(f"llm infer raw 6 {prompt}", timeout=600)
            assert "error" not in out.lower(), f"infer {i} failed:\n{out}"

        out = con.run("llm moe-routes", timeout=120)
        assert "MOEROUTE" in out, f"no route counters:\n{out}"

    con.assert_transcript(BANNER, "missing CLI banner")
