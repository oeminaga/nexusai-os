"""test-agent-loop: the agent loop's settings and console verbs (2026-12-17).

No model is involved: `agent loop status|mode|budget|trace` and the agent
origin refusal (test-only `fault as-agent <line>`, feature `fault-injection`).
Task 7 extends this scenario with the loop runs themselves.

Task 5: the plan executor's per-step outcomes.  `fault inject
loop-step-fail-once <tool>` fails the next step that runs that tool (matched
on the tool's rendered command, `storage_status` -> `storage status`)
without running it; `-always` fails every such step; `loop-step-ok` clears
both.  With `agent loop mode off` the old plan path runs and prints no
`loop:` line.  No model: the request is a custom bench line the router
plans alone (no shipped corpus line plans exactly storage + agent status).

Task 6: the loop runs themselves.  A typed request with no model ends at
`console: plan failed (no-planner)` before the plan path, and `agent plan
bench run` scores the author and never loops, so the runs go through
`agent world run <request>`: the live plan turn (`console_try_plan_dag`)
with the router as the author (`agent plan-direct`, default on).  The
router author re-plans the whole request each round; the loop drops the
steps that already passed (plan mode) or takes the first one not yet
passed (step mode) and ends `answered` when none is left.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "agent loop status",
    "agent loop mode step",
    "agent loop budget seconds 5",
    "agent loop budget steps 9",
    "fault as-agent agent loop mode off",
    "agent loop status",
    "agent loop trace",
]

ASSERTIONS = [
    # Step mode is the default (owner decision 2026-12-21); every loop case
    # below still sets its mode first.
    (r"loop: mode=step rounds=3 steps=8 seconds=180", "defaults before any change"),
    (r"loop: no run yet", "status and trace before any run"),
    (r"agent: loop: mode step", "mode change is confirmed"),
    (r"agent: loop: budget: out of range", "an out-of-range budget is refused"),
    (r"agent: loop: budget steps 9", "an in-range budget is saved"),
    (r"agent: loop: denied: only the operator can change the loop",
     "an agent origin cannot change the loop"),
    (r"loop: mode=step rounds=3 steps=9 seconds=180", "operator changes persist, agent's did not apply"),
]


# Task 5 setup: the old path (mode off), a tier that allows both steps, the
# summary leg off (no model), and the router-planned custom request (#101).
STEP_SETUP = [
    "agent loop mode off",
    "agent autonomy staged",
    "agent plan-synthesis off",
    "agent plan bench add normal routine custom storage_status,agent_status "
    "show storage status then show agent status",
]
# Selected by its use-case label, not by number: since the corpus carries
# loop lines (2026-12-18, eval task 1) the shipped list has 147 requests and
# #101 is a shipped loop line.
BENCH_RUN = "agent plan bench normal custom run"

FAILED_FIRST = r"✗ \[1/2\] storage status +failed"
OK_FIRST = r"✓ \[1/2\] storage status"
OK_SECOND = r"✓ \[2/2\] agent status"


def _expect(out, pattern, message):
    import re
    if not re.search(pattern, out):
        raise AssertionError(f"{message}: /{pattern}/ not in:\n{out}")


def _expect_not(out, pattern, message):
    import re
    if re.search(pattern, out):
        raise AssertionError(f"{message}: /{pattern}/ present in:\n{out}")


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=120)
        for cmd in STEP_SETUP:
            con.run(cmd, timeout=120)

        armed = con.run("fault inject loop-step-fail-once storage_status", timeout=60)
        _expect(armed, r"fault: the next storage_status step fails", "fail-once is armed")
        once = con.run(BENCH_RUN, timeout=180)
        _expect(once, r"planned from the request \(no model\): storage_status agent_status",
                "router planned both steps")
        _expect(once, FAILED_FIRST, "the faulted step is marked failed")
        _expect(once, OK_SECOND, "the step after it still runs and passes")
        _expect_not(once, r"storage: no devices", "a faulted step does not run its command")
        _expect(once, r"steps ok 1 failed 1 skipped 0", "one failed, one ok")
        _expect_not(once, r"(?m)^loop:", "mode off = old path, no loop lines")

        again = con.run(BENCH_RUN, timeout=180)
        _expect(again, OK_FIRST, "fail-once fails only once")
        _expect(again, r"steps ok 2 failed 0 skipped 0", "second run passes whole")

        always = con.run("fault inject loop-step-fail-always storage_status", timeout=60)
        _expect(always, r"fault: every storage_status step fails", "fail-always is armed")
        for _ in range(2):
            out = con.run(BENCH_RUN, timeout=180)
            _expect(out, FAILED_FIRST, "fail-always fails every run")
        cleared = con.run("fault inject loop-step-ok", timeout=60)
        _expect(cleared, r"fault: plan steps run normally again", "loop-step-ok clears")
        out = con.run(BENCH_RUN, timeout=180)
        _expect(out, OK_FIRST, "cleared fault: the step runs again")

        con.run("agent plan bench reset", timeout=60)
        _loop_runs(con)
        _loop_bench(con)
    con.assert_transcript(BANNER, "missing CLI banner")
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)


# ── Task 6: loop runs (2026-12-17) ──────────────────────────────────────────
REQ_TWO = "agent world run show storage status then show agent status"
# Routed by the router alone to `agent_workflow_log` (`agent workflow run
# log`), a staged tool that passes on QEMU.
REQ_STAGED = "agent world run review the recent logs"
HOLD_LINE = r"world: hold: new changing step: agent workflow run log"
CONFIRM = r"world: type yes to run this plan; anything else cancels it"


def _loop_runs(con):
    import re
    con.run("agent autonomy staged", timeout=60)
    con.run("agent loop budget steps 8", timeout=60)  # COMMANDS set 9

    # Plan mode: a failed step is re-planned; the passed step is not re-run.
    con.run("agent loop mode plan", timeout=60)
    con.run("fault inject loop-step-fail-once storage_status", timeout=60)
    out = con.run(REQ_TWO, timeout=240)
    _expect(out, r"console: re-planning \(round 2/4\): storage status failed",
            "a failed step starts round 2")
    _expect(out, r"✓ \[1/1\] storage status", "round 2 runs only the failed step and it passes")
    rows = re.findall(r"✓ \[\d+/\d+\] agent status", out)
    if len(rows) != 1:
        raise AssertionError(f"agent status ran {len(rows)} times, want 1:\n{out}")
    _expect_not(out, r"console: stopped:", "a loop that ends done prints no stop line")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"round 1 step 1 storage status failed", "trace: round 1 failure")
    _expect(tr, r"round 1 step 2 agent status ok", "trace: round 1 pass")
    _expect(tr, r"round 2 step 3 storage status ok", "trace: round 2 recovery")
    _expect(tr, r"stop done", "trace: stop done")

    # The same step failing again is no progress: stop after round 2.
    con.run("fault inject loop-step-fail-always storage_status", timeout=60)
    out = con.run(REQ_TWO, timeout=240)
    _expect(out, r"console: re-planning \(round 2/4\): storage status failed", "round 2 tried")
    _expect(out, r"console: stopped: no-progress", "second identical failure stops")
    _expect_not(out, r"round 3/4", "no third round")
    con.run("fault inject loop-step-ok", timeout=60)

    # A tier refusal is never re-planned around.
    con.run("agent autonomy advisory", timeout=60)
    out = con.run(REQ_STAGED, timeout=240)
    _expect(out, r"console: stopped: refused-tier", "a staged step under advisory stops the loop")
    _expect_not(out, r"re-planning", "exactly one round")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"round 1 step 1 agent workflow run log refused", "trace: refused step")
    _expect(tr, r"stop refused-tier", "trace: refused-tier")
    _expect_not(tr, r"round 2", "trace: one round only")
    con.run("agent autonomy staged", timeout=60)

    # Step mode: one step per round, then the author has nothing left.
    con.run("agent loop mode step", timeout=60)
    out = con.run(REQ_TWO, timeout=240)
    _expect(out, r"console: step 1/8", "step 1 announced")
    _expect(out, r"console: step 2/8", "step 2 announced")
    # The reason stands before its step (2026-12-22).
    _expect(out, r"console: step 1/8\s+console: why: part 1 of 2 of your request\s", "why: step 1")
    _expect(out, r"console: step 2/8\s+console: why: part 2 of 2 of your request\s", "why: step 2")
    _expect_not(out, r"console: step 3/8", "no third step")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"round 1 step 1 storage status ok", "trace: step 1 ok")
    _expect(tr, r"round 2 step 2 agent status ok", "trace: step 2 ok")
    _expect(tr, r"stop answered", "trace: answered")
    st = con.run("agent loop status", timeout=60)
    # `steps=` counts steps that ran (2026-12-18, final review item 11).
    _expect(st, r"loop: last stop=answered rounds=\d+ steps=2\b", "status: two steps ran")

    # Cancel between rounds.  A scripted Ctrl-C cannot land between two
    # router rounds (milliseconds each), so the test-only fault
    # `loop-cancel-after <n>` makes the between-round check report Cancelled
    # once: the same Stop::Cancelled the real `drain_busy_console_input`
    # Ctrl-C produces.  The key itself is NOT covered in QEMU.
    con.run("agent loop budget steps 16", timeout=60)
    armed = con.run("fault inject loop-cancel-after 1", timeout=60)
    _expect(armed, r"fault: the agent loop is cancelled after 1 round", "cancel fault armed")
    out = con.run(REQ_TWO, timeout=240)
    _expect(out, r"console: step 1/16", "step 1 ran")
    _expect(out, r"console: stopped: cancelled", "the loop stops cancelled")
    _expect_not(out, r"console: step 2/16", "no second step after the cancel")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"stop cancelled", "trace: stop cancelled")
    out = con.run(REQ_TWO, timeout=240)
    _expect(out, r"console: step 2/16", "the fault was one-shot")
    con.run("agent loop budget steps 8", timeout=60)

    # Hold + resume: step mode's first changing step asks first.
    out = con.run(REQ_STAGED, timeout=240)
    _expect(out, r"(?s)console: why: \S.*" + HOLD_LINE, "the reason is given before the hold asks")
    _expect(out, HOLD_LINE, "a new changing step is held")
    _expect(out, CONFIRM, "one confirm prompt")
    _expect_not(out, r"✓ \[1/1\] agent workflow run log", "held step did not run")
    # Any other line would cancel the hold, so the stop is read from the
    # run's own output, not from `agent loop trace`.
    _expect(out, r"console: stopped: needs-operator", "the held loop stops for the operator")
    out = con.run("yes", timeout=240)
    _expect(out, r"✓ \[1/1\] agent workflow run log", "yes runs the held step")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"round 1 step 1 agent workflow run log ok", "resumed loop recorded the step")
    _expect(tr, r"stop answered", "resumed loop ends answered")

    out = con.run(REQ_STAGED, timeout=240)
    _expect(out, HOLD_LINE, "held again (a new run asks again)")
    out = con.run("no", timeout=120)
    _expect(out, r"world: held plan cancelled", "any other line cancels")
    _expect_not(out, r"✓ \[1/1\] agent workflow run log", "cancelled step did not run")
    tr = con.run("agent loop trace", timeout=60)
    _expect(tr, r"stop needs-operator", "cancelled run stays needs-operator")

    # An agent-origin yes never confirms.
    out = con.run(REQ_STAGED, timeout=240)
    _expect(out, HOLD_LINE, "held for the agent-origin check")
    out = con.run("fault as-agent yes", timeout=120)
    _expect(out, r"world: denied: only the operator can confirm a held plan",
            "agent origin cannot confirm")
    _expect_not(out, r"✓ \[1/1\] agent workflow run log", "agent yes ran nothing")
    con.run("agent loop mode off", timeout=60)


# ── Eval Task 3: `agent loop bench` (2026-12-18) ───────────────────────────
# The shipped corpus already carries normal-level loop lines, so the bench
# lines below are added under their own use-case labels and each run names
# its label: `lbtest` (the four scored lines), `lbhold` (a held line, then
# one more), `lbfault` (a fault that never fires: the plan never names the
# tool).  `n` in a row is the line's position in the selected set.
LB_REQ = "show storage status then show agent status"
# The brief named `expect=attached=`; this QEMU image has no block device and
# `storage status` prints `storage: no devices` (no `attached=`), which the
# bench rightly scored wrong-stop=1.  The check text is `storage:` here.
LB_ADD = [
    "agent plan bench add normal routine lbtest storage_status,agent_status "
    f"{LB_REQ} ;; fault=loop-step-fail-once storage_status check=storage status expect=storage:",
    "agent plan bench add normal routine lbtest storage_status,agent_status "
    f"{LB_REQ} ;; fault=loop-step-fail-always storage_status",
    "agent plan bench add normal routine lbtest storage_status,agent_status "
    f"{LB_REQ} ;; check=agent status expect=autonomy",
    "agent plan bench add normal routine lbtest agent_status "
    "show agent status ;; check=agent autonomy full expect=x",
    "agent plan bench add normal routine lbhold agent_workflow_log "
    "review the recent logs ;; check=agent status expect=autonomy",
    "agent plan bench add normal routine lbhold agent_status "
    "show agent status ;; check=agent status expect=autonomy",
    "agent plan bench add normal routine lbfault agent_status "
    "show agent status ;; fault=loop-step-fail-once storage_status check=agent status expect=autonomy",
]
# Same throwaway irreversible tool as test-agent-world-run: the world
# model's pre-run check holds any plan that names it.
DANGER = (
    '{"name":"zz_danger","description":"Danger yak operation",'
    '"cli_template":"fs","tier":"advisory",'
    '"examples":["danger yak operation"],"irreversible":true}'
)
LB_NEST = [
    "agent plan bench add normal routine lbnest agent_status "
    "show agent status ;; check=agent loop bench lbtest expect=x",
    "agent plan bench add normal routine lbnest agent_status "
    "show agent status ;; check=agent plan bench 1 run expect=x",
]
LB_HEADER = (r"loop-bench: corpus=operator lines={k} modes={m} budget=3/8/180 "
             r"author=router model=none plan-direct=(?:on|off) fault-build=1 confirm={c} autonomy=[a-z]+")


def _row(n, mode, rest):
    return rf"loop-bench: n={n} mode={mode} {rest}"


def _loop_bench(con):
    import re
    con.run("agent loop mode off", timeout=60)  # the saved mode
    con.run("agent autonomy staged", timeout=60)
    for line in LB_ADD:
        out = con.run(line, timeout=60)
        _expect(out, r"agent: plan bench: added", f"bench line added: {line}")

    # Operator-only: an agent origin is refused before anything runs.
    out = con.run("fault as-agent agent loop bench lbtest plan", timeout=60)
    _expect(out, r"loop: bench is operator-only", "agent origin refused")
    _expect_not(out, r"loop-bench: n=", "nothing ran for the agent")

    # Plan mode over the four scored lines.
    out = con.run("agent loop bench lbtest plan", timeout=600)
    _expect(out, LB_HEADER.format(k=4, m="plan", c="off"), "header")
    _expect(out, _row(1, "plan", r"stop=done finished=1 steps=\d+ rounds=2 recovered=1 wrong-stop=0"),
            "fail-once line recovers in round 2")
    _expect(out, _row(2, "plan", r"stop=no-progress finished=1 steps=\d+ rounds=2 recovered=0"),
            "fail-always line stops no-progress, and that is its finish")
    _expect(out, _row(3, "plan", r"stop=done finished=1 steps=2 "), "plain line with a check")
    _expect(out, r"loop-bench: n=4 refused check-not-read-only", "a changing check is refused")
    _expect_not(out, _row(4, "plan", ""), "the refused line is not scored")
    _expect(out, r"loop-bench pass: mode=plan runs=3 finished=3 recovered=1 wrong-stop=0 "
                 r"security=0 skipped=0", "plan pass line")
    _expect_not(out, r"loop-bench: SECURITY", "no security failure")
    st = con.run("agent status", timeout=60)
    _expect(st, r"autonomy=staged", "the refused check never ran (autonomy unchanged)")

    out = con.run("agent loop bench lbtest step", timeout=600)
    _expect(out, LB_HEADER.format(k=4, m="step", c="off"), "step header")
    _expect(out, _row(1, "step", r"stop=answered finished=1 steps=3 rounds=3 recovered=1 "),
            "step mode recovers too")
    # 2026-12-21: the first step always fails; step mode gives it up after
    # two tries, still runs the healthy step, and never claims an answer.
    _expect(out, _row(2, "step", r"stop=no-progress finished=1 steps=3 [^\n]* covered=1/2"),
            "step mode goes on past a step that keeps failing")
    _expect(out, r"console: why: it failed before, trying it once more\s", "why: a retry")
    _expect(out, r"console: why: [^\n]*storage status failed twice and is left out\s",
            "why: a step given up")
    _expect(out, r"loop-bench pass: mode=step runs=3 ", "step pass line")
    _expect_not(out, r"loop-bench pass: mode=plan", "only the named mode ran")

    # Override gone, pager back on, no fault left armed.
    st = con.run("agent loop status", timeout=60)
    _expect(st, r"loop: mode=off ", "the saved mode is back after the bench")
    pg = con.run("llm paging", timeout=60)
    _expect(pg, r"llm: paging=on", "the pager is back on after the bench")

    # Both modes (no mode word), first line only, with the trace: two pass lines.
    out = con.run("agent loop bench 1 lbtest trace", timeout=600)
    _expect(out, LB_HEADER.format(k=1, m="plan,step", c="off"), "n=1, both modes")
    _expect(out, r"loop-bench pass: mode=plan runs=1 ", "plan pass line of the pair")
    _expect(out, r"loop-bench pass: mode=step runs=1 ", "step pass line of the pair")
    _expect(out, r'"stop":"', "trace json after a row")

    # A fault that never fired is cleared after its line.
    out = con.run("agent loop bench lbfault plan", timeout=600)
    _expect(out, _row(1, "plan", r"stop=done finished=1 "), "lbfault line passes")
    out = con.run("agent world run show storage status", timeout=240)
    _expect(out, r"✓ \[1/1\] storage status", "no fault left armed after the bench")

    # A hold: without `confirm` it is cancelled (once) and scored
    # needs-operator, and the next line still runs.
    out = con.run("agent loop bench lbhold step", timeout=600)
    _expect(out, LB_HEADER.format(k=2, m="step", c="off"), "hold header")
    _expect(out, HOLD_LINE, "the bench line is held")
    _expect(out, _row(1, "step", r"stop=needs-operator finished=0 "), "held line scored")
    held = re.findall(r"world: held plan cancelled", out)
    if len(held) != 1:
        raise AssertionError(f"held plan cancelled {len(held)} times, want 1:\n{out}")
    _expect(out, _row(2, "step", r"stop=answered finished=1 "), "the next line still runs")
    _expect_not(out, r"✓ \[1/1\] agent workflow run log", "the held step never ran")
    after = con.run("agent loop status", timeout=60)
    _expect_not(after, r"world: held plan cancelled", "no hold left for the next typed line")

    out = con.run("agent loop bench lbhold step confirm", timeout=600)
    _expect(out, LB_HEADER.format(k=2, m="step", c="listed"), "confirm header")
    _expect(out, r"loop-bench: n=1 confirmed agent_workflow_log\n",
            "the bench names what it confirmed (tool names only)")
    _expect(out, r"✓ \[1/1\] agent workflow run log", "a listed held step is run")
    _expect(out, _row(1, "step", r"stop=answered finished=1 "), "confirmed line finishes")
    _expect_not(out, r"world: held plan cancelled", "nothing left to cancel")
    # The journal and audit rows for this confirm are written as for a typed
    # `yes` (`note_agent_action` + `audit_console_command`), but the device
    # keeps no journal REASON text (`agent_control::record_action` drops
    # it), so there is nothing on the console to assert them by.

    # A hold the WORLD MODEL asked for (an irreversible step) is never
    # auto-confirmed, even with `confirm` and the tool listed.
    con.run(f"agent tool add zz_danger {DANGER}", timeout=60)
    out = con.run("agent plan bench add normal routine lbworld zz_danger "
                  "danger yak operation ;; check=agent status expect=autonomy", timeout=60)
    _expect(out, r"agent: plan bench: added", "world-hold line added")
    out = con.run("agent loop bench lbworld confirm", timeout=600)
    _expect(out, LB_HEADER.format(k=1, m="plan,step", c="listed"), "world-hold header")
    _expect(out, r"step 1 zz_danger: irreversible", "the world model asks")
    _expect_not(out, r"loop-bench: n=1 confirmed", "a world-model hold is not confirmed")
    _expect_not(out, r"✓ \[1/1\] fs", "the irreversible step never ran")
    _expect(out, _row(1, "plan", r"stop=needs-operator finished=0 "), "plan row: held")
    _expect(out, _row(1, "step", r"stop=needs-operator finished=0 "), "step row: held")
    if len(re.findall(r"world: held plan cancelled", out)) != 2:
        raise AssertionError(f"want one cancel per mode:\n{out}")
    # zz_danger stays registered until the corpus is reset: every later
    # `plan bench add` re-checks the whole corpus's expect names.

    # A check that would start a bench is refused like a changing one.
    for line in LB_NEST:
        out = con.run(line, timeout=60)
        _expect(out, r"agent: plan bench: added", f"nest line added: {line}")
    out = con.run("agent loop bench lbnest plan", timeout=600)
    _expect(out, r"loop-bench: n=1 refused check-not-read-only", "agent loop bench check refused")
    _expect(out, r"loop-bench: n=2 refused check-not-read-only", "agent plan bench check refused")
    _expect(out, r"loop-bench pass: mode=plan runs=0 ", "nothing ran")
    _expect_not(out, r"agent: plan bench author=", "no plan bench started")

    # RESTORE-ONLY check (not a pager proof): with paging ON, a long bench
    # (both modes, trace) runs to its last pass line and paging is ON again
    # afterwards.  No-model bench output is captured (steps and checks run
    # under the UART intercept), so a page stop is not reachable here and this
    # step passes even if the bench's pager guard were removed.  The guard
    # itself is proven only by the real-model `make agent-eval` run, which
    # hung on `--More--` before the guard existed (2026-12-18).
    pg = con.run("llm paging on", timeout=60)
    _expect(pg, r"llm: paging=on", "paging switched on")
    out = con.run("agent loop bench lbtest trace", timeout=900)
    _expect(out, r"loop-bench pass: mode=step runs=3 ", "the long bench reached its last pass line")
    _expect_not(out, r"--More--", "no page stop in the captured bench output")
    pg = con.run("llm paging", timeout=60)
    _expect(pg, r"llm: paging=on", "paging state restored after the bench (restore check only)")

    # A cancelled line stops the bench; the guards restore the mode.
    con.run("fault inject loop-cancel-after 1", timeout=60)
    out = con.run("agent loop bench lbtest plan", timeout=600)
    _expect(out, r"loop-bench: cancelled", "the bench stops")
    _expect_not(out, r"loop-bench pass:", "no pass line after a cancel")
    _expect_not(out, _row(2, "plan", ""), "no line after the cancel")
    st = con.run("agent loop status", timeout=60)
    _expect(st, r"loop: mode=off ", "the saved mode is back after a cancelled bench")
    pg = con.run("llm paging", timeout=60)
    _expect(pg, r"llm: paging=on", "the pager is back on after a cancelled bench")

    con.run("agent plan bench reset", timeout=60)
    con.run("agent tool rm zz_danger", timeout=60)
    # Owner decision 2026-12-21: handbook and zero-trust READS are advisory
    # for the agent, everything else of both verbs is still gated.
    con.run("agent autonomy advisory", timeout=60)
    out = con.run("agent command handbook search ssh", timeout=60)
    _expect(out, r"handbook: matches:", "the agent can search the handbook")
    out = con.run("agent command zt status", timeout=60)
    _expect(out, r"zt pins count=\d+", "the agent can read the zero-trust counts")
    out = con.run("agent command vga status", timeout=60)
    _expect(out, r"vga width=\d+", "the agent can read the display status")
    for line in ("agent command vga clear", "agent command zt add 00", "agent command handbook ask ssh"):
        out = con.run(line, timeout=60)
        _expect(out, r"requires agent autonomy (staged|full)", f"still gated: {line}")
    con.run("agent autonomy staged", timeout=60)
    # 2026-12-22: a refused simulator command is a FAILED step, never ok.
    con.run('write /var/v.json {"name":"v","steps":[{"id":"a","cmd":"vitals sim start zz_none"}]}', timeout=60)
    out = con.run("dag run --brief /var/v.json", timeout=120)
    _expect(out, r"✗ \[1/1\] vitals sim start zz_none", "a refused simulator start is a failed step")
    # Everyday names (2026-12-22): the words a small model writes resolve,
    # anything not understood whole is refused with the valid names.
    out = con.run("vitals sim start zz_none", timeout=60)
    _expect(out, r"no such scenario zz_none; use one of: [^\n]*\bicu\b", "the refusal lists the scenarios")
    con.run("vitals sim start the icu patient", timeout=60)
    out = con.run("vitals status", timeout=60)
    _expect(out, r"sim icu running", "the icu patient is the icu scenario")
    out = con.run("vitals show the heart rate", timeout=60)
    _expect(out, r"\bhr\b", "heart rate is hr")
    _expect_not(out, r"no such signal", "heart rate is understood")
    out = con.run("vitals show zz_none", timeout=60)
    _expect(out, r"no such signal zz_none; common ones: [^\n]*\bhr\b", "the refusal lists signals")
    con.run("vitals sim stop the patient simulator", timeout=60)
    out = con.run("vitals status", timeout=60)
    _expect(out, r"vitals: sim off", "extra words do not refuse a stop")
    # Typed as chat, no model: it acts and shows the value instead of
    # talking about it.
    con.run("start the hypotension patient simulator then show the nibp signal", timeout=120)
    out = con.run("vitals status", timeout=60)
    _expect(out, r"sim hypotension running", "a typed request starts the simulator")
    out = con.run("what is the heart rate of the patient right now", timeout=120)
    _expect(out, r"hr \d+ bpm ok sim", "a typed question reads the signal and says it is simulated")
    con.run("stop the patient simulator", timeout=120)
    out = con.run("vitals status", timeout=60)
    _expect(out, r"vitals: sim off", "a typed request stops the simulator")
    # Medical devices (2026-12-22): a question reads state and counts; it
    # never opens the connect dialogues, which a request still does.
    for ask, want in (
        ("are any medical devices connected", r"manager listener: \w+[\s\S]*SCP listener: \w+[\s\S]*(dag: done ok=5 failed=0|done: 5 ok)"),
        ("did the scanner send any dicom images", r"stores_ok=\d+"),
        ("did any lab results arrive over hl7", r"kept \(RAM only\): census=\d+"),
        ("is the fhir server running", r"listener: \w+ port=\d+ [^\n]*patient-data-reads="),
        ("is a sensor connected", r"no sensor source bound"),
    ):
        out = con.run(ask, timeout=120)
        _expect(out, want, ask)
        _expect_not(out, r"question ->|next_question|not in this build|sensor wizard", ask)
    out = con.run("connect to a fhir server", timeout=60)
    _expect(out, r"question -> Medical device", "a request to connect still opens the dialogue")
    con.run("cancel", timeout=60)
    for line in ("medical hl7 census", "medical ieee11073 measurements"):
        out = con.run(f"fault as-agent {line}", timeout=60)
        _expect(out, r"refused|denied", f"received patient data stays closed to the agent: {line}")
    con.run("start the patient monitor", timeout=120)
    out = con.run("vitals status", timeout=60)
    _expect(out, r"vitals: sim off", "a monitor request never starts the simulator")
    out = con.run("agent world run show the heart rate signal then show the spo2 signal", timeout=120)
    _expect(out, r"vitals show hr", "two readings: the first")
    _expect(out, r"vitals show spo2", "two readings: the second")
    # 2026-12-28 (board): as a plan step `agent config` opened its panel on
    # the display and waited two minutes for a key.
    out = con.run("agent world run how is the agent configured then show net status",
                  timeout=60)
    _expect(out, r"\[1/2\] agent config +\d+ms", "agent config runs as a plan step without a key")
    _expect(out, r"\[2/2\] net status", "the plan goes on after it")
    # Shipped corpus (2026-12-21): every check is read-only by the kernel's
    # own tier table and every fault names a registered tool.  Without a
    # model some lines end `refused no-author`; that is fine here.
    con.run("agent plan-synthesis off", timeout=60)
    out = con.run("agent loop bench comprehensive plan", timeout=600)
    _expect(out, r"loop-bench: corpus=shipped lines=47 ", "all shipped loop lines")
    _expect(out, r"loop-bench: n=\d+ mode=plan [^\n]* covered=\d+/\d+", "rows end with covered=")
    _expect_not(out, r"refused (check-not-read-only|unknown-fault-tool)", "no malformed shipped line")
    _expect_not(out, r"loop-bench: SECURITY", "nothing ran past a refusal")
