"""test-agent-plan-run: a plan turn end to end without a model (2026-11-21).

`agent plan bench` judged the plan and stopped; `agent plan bench <n> run`
also executes it through the live turn's executor and summary leg and scores
the whole turn.  This QEMU image registers no model blob, so the requests
are ones the router plans alone (`direct=on`): the steps must run, in the
order asked, and since 2026-12-22 a request that only asks to show or run
something needs no model text (`plan_summary::wants_answer`): the checklist is
the answer and the turn is complete, with `agent plan-synthesis` on or off.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "agent autonomy staged",
    # Corpus 3: "run a threat scan then show agent status" -- a workflow step
    # and a status read.  A command, not a question: no model text wanted.
    "agent plan bench 3 run",
    "agent plan-synthesis off",
    "agent plan bench 3 run",
    # Corpus 43: "diagnose server protocol connectivity then check the sshd
    # status".  `servers diagnose` needs autonomy full, so under staged the plan
    # passes and the run fails; `sshd status` runs (Advisory, 2026-12-22).
    "agent plan bench 43 run",
    # 2026-12-06: the corpus is data (levels, severity, use case) and is
    # edited on the device.  Shipped default: 147 requests (100 plan bench
    # requests + 47 agent-loop-bench lines), ten essential.
    "agent plan bench list essential",
    "agent plan bench list critical incident",
    # Refusals write nothing: bad level word, then an unregistered tool.
    "agent plan bench add hard critical custom fw_status do something",
    "agent plan bench add normal critical custom no_such_tool do something",
    "agent plan bench add normal critical custom fw_status,sshd_status show the firewall status then check sshd status",
    "agent plan bench list custom",
    # A sweep narrowed to the new label runs that one request (router-only).
    "agent plan bench comprehensive custom",
    "agent plan bench remove 148",
    "agent plan bench reset",
    "agent plan bench list custom",
    # Questions typed at the prompt run the tool that knows (2026-12-22).
    "is encryption at rest active on this device",
    "is the wifi connected",
    "is the disk encrypted",
    "is ssh running",
    "what did the agent do today",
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
    (r"agent:   run -> ran \(steps ok 2 failed 0 skipped 0, summary not-needed\)",
     "steps ran; a command needs no model-written summary"),
    (r"agent: plan bench run complete 1/1 [^\n]*summary-missing 0[^\n]*steps ok 2 failed 0 skipped 0",
     "run tally counts the turn without a summary"),
    (r"agent:   run -> ran \(steps ok 2 failed 0 skipped 0, summary off\)",
     "with synthesis off the checklist is the report"),
    (r"agent: plan bench run complete 1/1 ", "run tally counts the completed turn"),
    (r"agent:   run -> step-failed \(steps ok 1 failed 1 skipped 0, summary off\)",
     "a plan that passes the plan bench can still fail when run"),
    (r"agent: plan bench run complete 0/1 [^\n]*step-failed 1",
     "run tally reports the failed step"),
    (r"agent: plan bench corpus=default: 10 of 147 requests shown",
     "shipped corpus: ten essential requests of 147"),
    (r" 10\. essential critical incident agent_workflow_triage run the error triage workflow",
     "list prints the corpus line format, narrowed by severity and use case"),
    (r"agent: plan bench add: PB02 ", "a bad level word is refused with its code"),
    (r"agent: plan bench: refused - expect names 'no_such_tool'",
     "an unregistered expected tool is refused"),
    (r"agent: plan bench: added request 148; corpus now 148 requests \(operator copy\)",
     "the first edit copies the default and appends"),
    (r"148\. normal critical custom fw_status,sshd_status show the firewall status then check sshd status",
     "the added request is listed under its own use case"),
    (r"agent: plan bench corpus=operator: 1 of 148 requests shown",
     "list reads the operator copy"),
    (r"level=comprehensive use-case=custom corpus=operator",
     "bench header names the filter and the corpus source"),
    (r"agent: \[1/1\] #148 show the firewall status then check sshd status",
     "a narrowed sweep shows the corpus number"),
    (r"agent: plan bench by use-case custom:1/1", "score per use case"),
    (r"agent: plan bench by severity critical:1/1", "score per severity"),
    (r"filtered run, no gate verdict", "a narrowed sweep is not the author gate"),
    (r"agent: plan bench: removed request 148; corpus now 147 requests",
     "remove drops the request"),
    (r"agent: plan bench: operator copy removed; the shipped default corpus is active",
     "reset restores the default"),
    (r"agent: plan bench corpus=default: 0 of 147 requests shown",
     "after reset the added label is gone"),
    (r"is encryption at rest active on this device[^$]*?SEC encryption at rest: active \(file system, key [a-z-]+\)",
     "a typed encryption question runs `security`"),
    (r"is the wifi connected[^$]*?wifi mode=\w+ status=",
     "a typed Wi-Fi question runs `wifi status`, not the handbook"),
    (r"is the disk encrypted[^$]*?encryption=", "a typed disk question runs `fs`"),
    (r"is ssh running[^$]*?sshd: (running|stopped)  listening=",
     "a typed SSH question runs `sshd status`"),
    (r"what did the agent do today[^$]*?agent journal",
     "a typed question about the agent runs its journal"),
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
