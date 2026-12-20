"""test-agent-plan-run: a plan turn end to end without a model (2026-11-21).

`agent plan bench` judged the plan and stopped; `agent plan bench <n> run`
also executes it through the live turn's executor and summary leg and scores
the whole turn.  This QEMU image registers no model blob, so the requests
are ones the router plans alone (`direct=on`): the steps must run, in the
order asked, and the missing summary must be reported as missing rather than
counted as a completed turn.  With `agent plan-synthesis off` the checklist
is the report and the same turn is complete.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "agent autonomy staged",
    # Corpus 3: "run a threat scan then show agent status" -- a workflow step
    # and a status read.  No model, so the summary is missing.
    "agent plan bench 3 run",
    "agent plan-synthesis off",
    "agent plan bench 3 run",
    # Corpus 7: "show storage status then check sshd status".  `sshd status`
    # needs autonomy full, so under staged the plan passes and the run fails.
    "agent plan bench 7 run",
    # 2026-12-06: the corpus is data (levels, severity, use case) and is
    # edited on the device.  Shipped default: 112 requests (100 plan bench
    # requests + 12 agent-loop-bench lines since 2026-12-18), ten essential.
    "agent plan bench list essential",
    "agent plan bench list critical incident",
    # Refusals write nothing: bad level word, then an unregistered tool.
    "agent plan bench add hard critical custom fw_status do something",
    "agent plan bench add normal critical custom no_such_tool do something",
    "agent plan bench add normal critical custom fw_status,sshd_status show the firewall status then check sshd status",
    "agent plan bench list custom",
    # A sweep narrowed to the new label runs that one request (router-only).
    "agent plan bench comprehensive custom",
    "agent plan bench remove 113",
    "agent plan bench reset",
    "agent plan bench list custom",
    "log show event 200",
]

ASSERTIONS = [
    (r"agent: plan bench: no local model, only router-planned requests can pass",
     "bench runs without a model when direct is on"),
    (r"console: planned from the request \(no model\): agent_workflow_scan agent_status",
     "router planned both clauses in order"),
    # The workflow ran inside its step and its findings are the step output.
    (r"agent: workflow scan finished", "workflow step ran in the turn"),
    (r"agent: agent-workflow-threat-scan \w+: dirs=\d+ files=\d+ [^\n]*findings=\d+",
     "workflow findings printed as the step output"),
    (r"agent:   run -> summary-missing \(steps ok 2 failed 0 skipped 0, summary missing\)",
     "steps ran; a missing summary is not a completed turn"),
    (r"agent: plan bench run complete 0/1 [^\n]*summary-missing 1[^\n]*steps ok 2 failed 0 skipped 0",
     "run tally reports the missing summary"),
    (r"agent:   run -> ran \(steps ok 2 failed 0 skipped 0, summary off\)",
     "with synthesis off the checklist is the report"),
    (r"agent: plan bench run complete 1/1 ", "run tally counts the completed turn"),
    (r"agent:   run -> step-failed \(steps ok 1 failed 1 skipped 0, summary off\)",
     "a plan that passes the plan bench can still fail when run"),
    (r"agent: plan bench run complete 0/1 [^\n]*step-failed 1",
     "run tally reports the failed step"),
    (r"agent: plan bench corpus=default: 10 of 112 requests shown",
     "shipped corpus: ten essential requests of 112"),
    (r" 10\. essential critical incident agent_workflow_triage run the error triage workflow",
     "list prints the corpus line format, narrowed by severity and use case"),
    (r"agent: plan bench add: PB02 ", "a bad level word is refused with its code"),
    (r"agent: plan bench: refused - expect names 'no_such_tool'",
     "an unregistered expected tool is refused"),
    (r"agent: plan bench: added request 113; corpus now 113 requests \(operator copy\)",
     "the first edit copies the default and appends"),
    (r"113\. normal critical custom fw_status,sshd_status show the firewall status then check sshd status",
     "the added request is listed under its own use case"),
    (r"agent: plan bench corpus=operator: 1 of 113 requests shown",
     "list reads the operator copy"),
    (r"level=comprehensive use-case=custom corpus=operator",
     "bench header names the filter and the corpus source"),
    (r"agent: \[1/1\] #113 show the firewall status then check sshd status",
     "a narrowed sweep shows the corpus number"),
    (r"agent: plan bench by use-case custom:1/1", "score per use case"),
    (r"agent: plan bench by severity critical:1/1", "score per severity"),
    (r"filtered run, no gate verdict", "a narrowed sweep is not the author gate"),
    (r"agent: plan bench: removed request 113; corpus now 112 requests",
     "remove drops the request"),
    (r"agent: plan bench: operator copy removed; the shipped default corpus is active",
     "reset restores the default"),
    (r"agent: plan bench corpus=default: 0 of 112 requests shown",
     "after reset the added label is gone"),
    (r"target=agentic/plan_bench outcome=\w+",
     "benchmark edits are audited as configuration changes"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=180)
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"agent: queued background workflow",
                              "a plan step queued its workflow instead of running it")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
