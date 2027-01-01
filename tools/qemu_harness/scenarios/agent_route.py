"""test-agent-route: data-driven tools/skills + BM25 router on a booted image
(spec docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §9).

What is under test is the data path, not the planner model: the compiled-in
`.agents/nexusai/` seed lands in /etc/agentic at boot and loads into the
registry; `agent route` ranks the seeded catalog; a tool added at the console
(`agent tool add`, the manifest schema of spec §4.2) is routable immediately
with no rebuild; and a planner template with a placeholder its key does not
allow is refused at `llm prompt set` time, never at plan time.

`agent plan bench` is deliberately NOT run here: this QEMU image registers no
model blob, so only router-planned requests can pass (scenario agent_plan_run
covers those, executed end to end).  The router half of the bench gate (every expected bench
tool inside the first route) is the host golden test over
PLAN_BENCH_CORPUS; the planner half is a board measurement.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

DISK_USAGE = (
    '{"name":"disk_usage","description":"Show filesystem disk usage",'
    '"cli_template":"storage status","tier":"advisory",'
    '"examples":["how full is the disk","disk usage"]}'
)

COMMANDS = [
    'agent route "check the firewall and query the rag for guidelines"',
    # Staged is the agentic-os default; set it explicitly so the tool-add
    # step does not depend on that default.
    "agent autonomy staged",
    f"agent tool add disk_usage {DISK_USAGE}",
    'agent route "how full is the disk"',
    'llm prompt set planner.rules "never {{tools}} here"',
    "agent tool rm disk_usage",
    # 2026-12-31: the memory verb and the routing of its tool and skills.
    "mem advise",
    'agent route "the heap is in pieces, relocate memory"',
]

ASSERTIONS = [
    (r"nexusai: agentic seed written=[1-9]\d* refreshed=\d+ kept=\d+ failed=0",
     "seed installed at boot without failures"),
    (r"nexusai: agent registry 101 tools 60 skills", "registry loaded from seed"),
    # Selected by rank, not by the widened full-catalog fallback.
    (r"route: k=8 tools=\[[^\]]*\bfw_status\b[^\]]*\] skills=\[[^\]]*\] widened=false",
     "fw_status routed"),
    (r"route: k=8 tools=\[[^\]]*\brag_query\b[^\]]*\] skills=\[[^\]]*\] widened=false",
     "rag_query routed"),
    (r"agent: tool disk_usage saved", "custom tool added"),
    # The new manifest SCORED (index rebuilt on the write) and is in the set.
    (r"\n\s+\d+\s+disk_usage\s+\(tool\)", "custom tool scored by the router"),
    (r"route: k=8 tools=\[[^\]]*\bdisk_usage\b", "custom tool routable immediately"),
    (r"llm prompt: rejected planner\.rules: unknown placeholder", "bad template rejected at set"),
    (r"agent tool: removed disk_usage", "custom tool removed"),
    (r"mem: advise (ok: nothing to do|\d+ finding\(s\))", "mem advise gives a verdict"),
    (r"skills=\[[^\]]*\bram-repack\b", "ram-repack routed for a relocate request"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=60)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"nexusai: agent registry FAILED", "registry load failed at boot")
    # 2026-10-11: `agent route "<request>"` and a sentence-bearing
    # `agent tool add` manifest were re-planned as chat (and ran actions)
    # until both verbs joined AGENT_SUBCOMMANDS — every line here is a verb.
    con.assert_not_transcript(r"console: plan \d+/\d+ ->", "an agent verb was re-planned as chat")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
