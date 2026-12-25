"""test-agent-world-run: world model checks on a real plan turn (plan Task 5).

No model on this image, so the router plans typed requests itself
(`direct=on`).  Two throwaway tools are added at the console:

* `zz_probe`  (`llm status`) needs `llm.slot(primary).loaded = true`, which
  is known-false here: the pre-run check reports a FAIL, the plan still runs
  (advisory); with `agent world enforce on` the same request is refused
  before any step runs.
* `zz_fakeload` (`llm status`) CLAIMS `set llm.slot(primary).loaded = true`
  but its command loads nothing: the post-run comparison reports one drift.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

PROBE = (
    '{"name":"zz_probe","description":"Probe the zebra model",'
    '"cli_template":"llm status","tier":"advisory",'
    '"examples":["probe the zebra model"],'
    '"preconditions":["llm.slot(primary).loaded = true"]}'
)
DANGER = (
    '{"name":"zz_danger","description":"Danger yak operation",'
    '"cli_template":"fs","tier":"advisory",'
    '"examples":["danger yak operation"],"irreversible":true}'
)
FAKE = (
    '{"name":"zz_fakeload","description":"Fake load of the walrus model",'
    '"cli_template":"llm status","tier":"advisory",'
    '"examples":["walrus model load"],'
    '"effects":[{"do":"set llm.slot(primary).loaded = true"}]}'
)

# A shipped tool with a poor record (`llm budget` got mostly junk in the
# corpus), reworded so that the router can plan it without a model.
BUDGET = (
    '{"name":"llm_budget","description":"Banana budget operation",'
    '"cli_template":"llm budget banana","tier":"advisory",'
    '"examples":["banana budget operation"],"effects":[]}'
)

COMMANDS = [
    "agent autonomy staged",
    "agent plan-synthesis off",
    f"agent tool add zz_probe {PROBE}",
    f"agent tool add zz_fakeload {FAKE}",
    "agent world run probe the zebra model",
    "agent world run walrus model load",
    # `cat` shows the end of a long file only: read the first plan rows here.
    "cat /var/log/world_transitions.log",
    "agent world enforce on",
    "agent world run probe the zebra model",
    "agent world enforce off",
    # `log show event` prints the last 4 KiB only: read it before rows scroll out.
    "log show event 200",
    # Task 9: an irreversible step is held for a typed yes; any other line
    # cancels it and runs as itself.  A step the calibrated layer marks
    # `ask` is held too.
    f"agent tool add zz_danger {DANGER}",
    "agent world run danger yak operation",
    "yes",
    "agent world run danger yak operation",
    "llm status",
    "log show event 200",
    f"agent tool edit llm_budget {BUDGET}",
    "agent world run banana budget operation",
    "no",
    # A cause the facts know is a FAIL, not a bad record of the tool.
    "agent world run load the selected llm model",
    # The autonomy level is part of the check.
    "agent autonomy off",
    "agent world run probe the zebra model",
    "agent autonomy staged",
    # A plan with nothing to report says nothing.
    "agent world run filesystem volume summary",
    "agent tool rm zz_danger",
    # Task 6: typed tool commands are logged too, argument as a class only.
    "llm status",
    "rag build /secretpatientnotes.txt",
    "agent world export",
    "cat /var/log/world_transitions.log",
    "agent tool rm zz_probe",
    "agent tool rm zz_fakeload",
    "log show event 200",
]

ASSERTIONS = [
    (r"agent: tool zz_probe saved", "tool with a precondition added"),
    (r"agent: tool zz_fakeload saved", "tool with an effect added"),
    (r"console: planned from the request \(no model\): zz_probe", "router planned the probe"),
    (r"step 1 zz_probe: FAIL needs llm\.slot\(primary\)\.loaded = true \(now false\)",
     "pre-run check flags the false precondition"),
    (r"world: plan check 1 step\(s\), 1 fail \(advisory; agent world enforce on refuses\)",
     "advisory by default"),
    (r"drift step 1 zz_fakeload: expected llm\.slot\(primary\)\.loaded=true, now false",
     "post-run drift names the step and fact"),
    (r"world: after run 1 effect\(s\) checked, 1 drift, 0 pending", "drift summary"),
    (r"world: plan check 1 step\(s\), 1 fail; enforce on -> refused", "enforced refusal"),
    (r"console: plan failed \(world-refused\)", "plan aborted before any step"),
    (r"step 1 zz_danger: irreversible\s+world: hold: in full: fs\s+world: type yes to run this plan; anything else cancels it",
     "irreversible step held, with the command that would run"),
    (r"% yes\s[^%]*\[1/1\] fs", "typed yes runs the held plan"),
    (r"% llm status\s+world: held plan cancelled\s+LLM ", "another line cancels and runs as itself"),
    (r"step 1 llm_budget: likely to fail \(p_ok 0\.\d\d\d\)", "calibrated layer asks"),
    (r"step 1 llm_open: FAIL needs llm\.selected = true \(now false\)", "missing model is a fact"),
    (r"step 1 zz_probe: FAIL needs autonomy \w+ \(now off\)", "tier refusal said before the run"),
    (r"world/refuse", "refusal recorded"),
    (r"world/hold", "hold recorded"),
    (r"world/confirm", "typed yes recorded"),
    (r"world/cancel", "cancel recorded"),
    (r"world/drift", "drift recorded"),
    (r"world: expected plan success 0\.\d{3} \(1 of 1 step\(s\) with data\)", "plan success estimate"),
    (r"% no\s+world: held plan cancelled", "no cancels"),
    (r"world: transition log on .*/var/log/world_transitions\.log [1-9]\d* B",
     "transition log written"),
    (r"\nW1 ms=\d+ tool=(zz_probe|zz_fakeload|llm_status) arg=none src=plan out=ok dur=\d+ \| [^\n]*llm\.slot\(primary\)\.loaded=false",
     "plan step logged with its pre-snapshot (the test tools share llm_status's template)"),
    (r"\nW1 ms=\d+ tool=llm_status arg=none src=typed out=ok dur=\d+ \| ", "typed tool command logged"),
    (r"\nW1 ms=\d+ tool=rag_build arg=path src=typed out=\w+ dur=\d+ \| ", "argument logged as a class"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=180)
    con.assert_transcript(BANNER, "missing CLI banner")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
    # Plainly ok steps are not worth a line.
    con.assert_not_transcript(r"plan check 1 step\(s\), 0 fail\s+world: expected plan success[^\n]*\s+plan orch",
                              "a plan with nothing to report printed a check")
    con.assert_not_transcript(r"action=world/[^\n]*(zebra|yak|banana budget)", "request text reached the audit log")
    con.assert_not_transcript(r"\nW1 [^\n]*secretpatientnotes", "argument text reached the log")
