"""test-agent-world: agent world model snapshot + plan check on a booted image
(plan docs/superpowers/plans/2026-12-01-agent-world-model.md Task 4).

Under test: the vocabulary ships in the agentic seed and parses on the device,
`agent world show` builds a live snapshot from the status sources, and
`agent world check` simulates registered tools' declared preconditions and
effects.  This image loads no model, so `llm.slot(primary).loaded=false` is a
known fact: `llm_ask` alone FAILs, `llm_open` then `llm_ask` passes on the
eventual effect, and `llm_unload` then `llm_ask` FAILs.  Enforcement is
RAM-only and only changes the summary line here (Task 5 wires refusal into
plan runs).
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "agent world facts",
    "agent world show",
    "agent world check llm_open llm_ask",
    "agent world check llm_unload llm_ask",
    "agent world check fs_status",
    "agent world enforce on",
    "agent world check llm_ask",
    "agent world enforce off",
    "agent world check bogus_tool",
]

ASSERTIONS = [
    (r"vitals\.source\(\*\)\s+enum", "vocabulary listed from the seed"),
    (r"\nfs\.mounted=true", "fs fact built"),
    (r"\nnet\.link=(up|down)", "net fact built"),
    (r"\nllm\.slot\(primary\)\.loaded=false", "no model loaded on this image"),
    (r"\nagent\.autonomy=(off|advisory|staged|full)", "autonomy fact built"),
    (r"\nsafety\.link=unknown", "fact without a builder reads unknown"),
    (r"world: \d+ facts, enforce off", "show summary"),
    (r"step 1 llm_open: ok[^\n]*\s+step 2 llm_ask: ok \(relies on an eventual effect\)",
     "eventual effect satisfies the next step"),
    (r"step 2 llm_ask: FAIL needs llm\.slot\(primary\)\.loaded = true \(now false\)",
     "earlier effect breaks a later precondition"),
    (r"step 1 fs_status: no model", "tool without a declaration"),
    # Learned layer v1 (Task 8): shipped prior + this boot's counts.
    (r"step 1 fs_status: no model; p_ok [01]\.\d{3} n=\d+ ~\d+ ms", "calibrated estimate shown"),
    (r"world: enforce on", "enforce switched on"),
    (r"world: 1 step\(s\), 1 fail; enforce on -> this plan would be refused",
     "enforced FAIL reported as a refusal"),
    (r"world: bogus_tool: no such tool", "unknown tool refused"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=60)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"world: vocabulary unavailable", "vocabulary missing from seed")
    con.assert_not_transcript(r"console: plan \d+/\d+ ->", "an agent verb was re-planned as chat")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
