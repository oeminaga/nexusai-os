"""test-agent-journal: console VIEW over the agent action journal.

Board 2026-10-25: a widened zero-hit route planned `agent_journal` for
"check cpu" and the console dumped the raw 1 KiB journal tail — multi-line
`tick=` rows wrapping mid-screen between the `dag: [i/N]` progress lines.
The on-disk journal keeps its `tick= action= outcome= reason=` audit
format; the console rendering (relative ages, aligned columns, routine
heartbeat collapse, substring filter) is the pure `console_view` leaf —
host tests cover the render rules, this scenario covers the CLI wiring:
dispatch arg split, tail-window read, and UART output shape.

Journal entries come from `agent workflow run <name>`: a successful queue
immediately persists an `outcome=queued` entry (agent_control.rs
queue_background_job), and job completion adds the routine `*-review
success` heartbeat the default view collapses. CLI verbs themselves
deliberately do NOT persist journal entries on the console hot path
(agent_control::record_action). Queueing goes through the predictive CPU
admission gate (resource::try_admit_cpu), which refuses during the TCG
boot spike — hence the retry loop.
"""
import time

from harness import BANNER, HarnessTimeout, QemuConsole, qemu_virt_argv

ASSERTIONS = [
    (BANNER, "missing CLI banner"),
    (r"agent journal: \d+ entries", "journal header missing"),
    # The queued entry is visible in the DEFAULT view (only successful
    # workflow heartbeats are collapsed) and carries a relative age. The
    # queue-time action label is `agent-workflow-run` for every workflow
    # kind (BackgroundJobKind::action_label), the reason carries the kind.
    (r"\d+[smhd] ago\s+agent-workflow-run\s+queued\s+log", "queued entry not rendered"),
    # Raw counter values never reach the console view.
    (r"filter 'queued': [1-9]\d* match", "filter match count missing"),
    (r"filter 'zzz-no-such-action': 0 matches", "filter miss count missing"),
    (r"\(nothing to show\)", "empty-filter note missing"),
]

FORBIDDEN = [
    # The console view must never leak the raw journal wire format.
    (r"tick=\d+ action=", "raw journal line leaked into the console view"),
]


def queue_workflow(con, name: str) -> None:
    # The admission gate rejects while the boot CPU spike drains; poll.
    for _ in range(30):
        out = con.run(f"agent workflow run {name}", timeout=60)
        if "queued background workflow" in out:
            return
        time.sleep(10)
    raise AssertionError(f"workflow {name}: never admitted past the CPU gate")


def run(kernel, log, cpu_args):
    completed = False
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("agent enable", timeout=60)
        # Board 2026-12-22: this question was answered with "queued" and an
        # `agent status` dump.  A chat turn runs the workflow and prints what
        # it found; a TYPED `agent workflow run` (below) still queues.
        out = con.run("how to fix the errors in the operating system", timeout=120)
        for want in ("agent: workflow triage finished", "triage: ", " -> "):
            assert want in out, f"chat triage: {want!r} missing in {out!r}"
        for bad in ("queued background workflow", "AGENT available="):
            assert bad not in out, f"chat triage: {bad!r} in {out!r}"
        queue_workflow(con, "log")
        queue_workflow(con, "firewall")
        # Job completion adds the routine heartbeat entries; it depends on
        # the idle-window scheduler, so tolerate it not landing in time.
        try:
            con.wait_transcript(r"<summary>workflow log completed", 120)
            con.wait_transcript(r"<summary>workflow firewall completed", 120)
            completed = True
        except HarnessTimeout:
            pass
        for cmd in (
            "agent journal",
            "agent journal all",
            "agent journal queued",
            "agent journal zzz-no-such-action",
        ):
            con.run(cmd, timeout=60)
        for pattern, message in ASSERTIONS:
            con.assert_transcript(pattern, message)
        if completed:
            # With the heartbeats persisted, the default header reports the
            # collapse and `all` renders the routine entries.
            con.assert_transcript(
                r"agent journal: \d+ entries, [1-9]\d* routine hidden",
                "routine-collapse header missing",
            )
            con.assert_transcript(
                r"\d+[smhd] ago\s+agent-workflow-log-review\s+success",
                "log-review heartbeat not rendered in 'all' view",
            )
        for pattern, message in FORBIDDEN:
            con.assert_not_transcript(pattern, message)
