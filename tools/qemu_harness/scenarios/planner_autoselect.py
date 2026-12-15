"""test-planner-autoselect: zero-step planner slot selection (2026-10-10).

Board session 2026-10-09: `llm planner open` failed `no-selected-model`
and the operator re-ran `llm model select 1` — the CHAT selection —
trying to fix it.  `open` (and the plan-turn lazy-load) now auto-select
the smallest active non-chat slot and persist it when the operator never
made an explicit planner choice.

This QEMU image has no model blobs at the registered LBAs, so the LOAD
after the auto-select fails — selection, persistence, and script-run
idempotence are what is under test, not the load.
"""
from harness import BANNER, QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        # Fresh registry: two active slots, slot 0 is the chat model.
        con.run("llm model register 0 disk-blob:65535 small", timeout=60)
        con.run("llm model select 0", timeout=60)
        con.run("llm model register 1 disk-blob:6291456 small", timeout=60)
        out = con.run("llm planner status", timeout=60)
        assert "planner not configured" in out, f"planner must start unconfigured:\n{out}"

        # The zero-step path: open auto-selects slot 1 (smallest non-chat
        # slot) and persists it, then the load fails (no blob on this
        # diskless image) — that failure is expected here.
        out = con.run("llm planner open", timeout=180)
        assert "llm: planner auto-selected slot=1" in out, f"auto-select line missing:\n{out}"

        out = con.run("llm planner status", timeout=60)
        assert "llm: planner slot=1" in out, f"persisted slot not visible:\n{out}"
        out = con.run("cat /etc/agentic/llm-models.conf", timeout=60)
        assert "planner_model=1" in out, f"registry file missing planner_model=1:\n{out}"

        # Script support: a one-line setup script is the whole flow.  The
        # second open must NOT auto-select again — the slot is already
        # configured, proving idempotence under `script run`.  (The file
        # is written with the CLI's own `write` command — historically
        # because the device MicroPython had no open(); kept because the
        # CLI write is the shortest path.)
        con.run("write /setup.nxs llm planner open", timeout=60)
        out = con.run("script run /setup.nxs", timeout=180)
        assert "planner open" in out, f"script did not run the open line:\n{out}"
        assert "auto-selected" not in out, f"script-run re-auto-selected:\n{out}"

    assert con.transcript().count("planner auto-selected slot=1") == 1, (
        "auto-select must fire exactly once across both opens"
    )
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"llm: planner select failed", "planner select failed")
