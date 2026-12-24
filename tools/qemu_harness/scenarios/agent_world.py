"""test-agent-world: agent world model snapshot + plan check on a booted image
(plan docs/superpowers/plans/2026-12-01-agent-world-model.md Task 4).

Under test: the vocabulary ships in the agentic seed and parses on the device,
`agent world show` builds a live snapshot from the status sources, and
`agent world check` simulates registered tools' declared preconditions and
effects.  This image loads no model, so `llm.slot(primary).loaded=false` is a
known fact: a test tool that needs one FAILs after `llm_unload` and passes
after a test tool that loads one eventually; `llm_ask` and `llm_open` FAIL
because no model is selected (`llm_ask` loads the selected one itself).  A step the autonomy level refuses FAILs too.  Enforcement is
RAM-only and only changes the summary line here (Task 5 wires refusal into
plan runs).
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

LOADER = (
    '{"name":"zz_loader","description":"Load the walrus model later",'
    '"cli_template":"llm status","tier":"advisory",'
    '"effects":[{"do":"set llm.slot(primary).loaded = true","when":"eventually"}]}'
)

ASKER = (
    '{"name":"zz_asker","description":"Question the loaded walrus",'
    '"cli_template":"llm status","tier":"advisory","effects":[],'
    '"preconditions":["llm.slot(primary).loaded = true"]}'
)

COMMANDS = [
    "agent autonomy staged",
    f"agent tool add zz_loader {LOADER}",
    f"agent tool add zz_asker {ASKER}",
    "agent world facts",
    "agent world show",
    "agent world check zz_loader zz_asker",
    "agent world check llm_open",
    "agent world check llm_unload zz_asker",
    "agent world check fs_status",
    "agent world enforce on",
    "agent world check llm_ask",
    "agent world enforce off",
    "agent world check bogus_tool",
    "agent tool rm zz_loader",
    "agent tool rm zz_asker",
    "agent autonomy off",
    "agent world check llm_unload",
    "agent autonomy staged",
]

ASSERTIONS = [
    (r"vitals\.source\(\*\)\s+enum", "vocabulary listed from the seed"),
    (r"\nfs\.mounted=true", "fs fact built"),
    (r"\nnet\.link=(up|down)", "net fact built"),
    (r"\nllm\.slot\(primary\)\.loaded=false", "no model loaded on this image"),
    (r"\nagent\.autonomy=(off|advisory|staged|full)", "autonomy fact built"),
    (r"\nsafety\.link=absent", "no safety MCU in this build"),
    (r"\nllm\.selected=false", "no model selected"),
    (r"\nstorage\.sd=false", "no SD card on this machine"),
    (r"world: \d+ facts, enforce off", "show summary"),
    (r"step 1 zz_loader: ok[^\n]*\s+step 2 zz_asker: ok \(relies on an eventual effect\)",
     "eventual effect satisfies the next step"),
    (r"step 2 zz_asker: FAIL needs llm\.slot\(primary\)\.loaded = true \(now false\)",
     "earlier effect breaks a later precondition"),
    (r"step 1 llm_ask: FAIL needs llm\.selected = true \(now false\)", "nothing selected to ask"),
    (r"step 1 llm_open: FAIL needs llm\.selected = true \(now false\)", "nothing selected to open"),
    (r"step 1 llm_unload: FAIL needs autonomy \w+ \(now off\)", "the tier rule is part of the check"),
    # Learned layer v1 (Task 8): shipped prior + this boot's counts.
    (r"step 1 fs_status: ok; p_ok [01]\.\d{3} n=\d+ ~\d+ ms", "calibrated estimate shown"),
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
