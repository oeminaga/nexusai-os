"""test-workflow-deploy: a deployed workflow file (nxworkflow/1) end to end
(spec docs/superpowers/specs/2026-12-06-workflow-file-design.md, 2026-12-06).

The disk is staged by the Makefile target with the files `nxdev workflow
push` would upload (canonical JSON under /var/nxworkflows/incoming/) and a
set of files the device must refuse (/var/wftest/).

Boot 1:
- nothing installed; `agent workflow install` installs the example, prints
  name/version/publisher(unverified)/steps and deletes the staged upload,
- `list` / `show` print it, the router ranks it for its example request,
- `agent workflow run` runs it through the skill executor (autonomy full),
  and is refused under staged - never easier than `agent skill run`,
- a workflow with an input runs with `k=v`,
- refusals: unknown tool, a seed skill's name, a compiled-in workflow's
  name, format nxworkflow/2 (WF03), a truncated upload (WF01, staged file
  kept), agent origin (`fault as-agent`), `agent skill rm` of it, `agent
  tool rm` of a tool it uses,
- installing the same name again is an upgrade.
Boot 2 (same disk): it is still installed, installs again as an upgrade,
is removed, and the audit chain verifies.

Needs feature `fault-injection` (test-only `fault as-agent`); not in
test-qemu-ci.
"""
import os
import re

from harness import BANNER, QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
INCOMING = "/var/nxworkflows/incoming"
NAME = "ward-morning-check"
INSTALLED = (r"agent: workflow installed ward-morning-check 1\.0\.0 "
             r"publisher=acme-medical \(unverified\) steps=3")


def run(kernel, log, cpu_args):
    disk = os.environ.get("NEXUSAI_WORKFLOW_TEST_DISK") or os.path.join(
        REPO, ".state", "workflow-test", "disk.img")
    assert os.path.isfile(disk), f"staged workflow disk is missing: {disk}"
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        r = lambda line: con.run(line, timeout=120)  # noqa: E731
        out = r("agent workflow list")
        assert "agent: installed: none" in out, out
        r("agent autonomy staged")

        # Refusals first: none of them may leave anything behind.
        assert "agent: workflow install is operator-only" in r(
            f"fault as-agent agent workflow install {INCOMING}/{NAME}.json")
        assert "agent: workflow refused: unknown tool" in r(
            "agent workflow install /var/wftest/badtool.json")
        assert "agent: workflow refused: name taken" in r(
            "agent workflow install /var/wftest/seedname.json")
        assert "agent: workflow refused: name taken" in r(
            "agent workflow install /var/wftest/builtin.json")
        assert "agent: workflow refused: WF03 " in r(
            "agent workflow install /var/wftest/v2.json")
        assert "agent: workflow refused: WF01 " in r(
            f"agent workflow install {INCOMING}/trunc.json")
        assert "agent: workflow file not found" in r(
            "agent workflow install /var/wftest/absent.json")
        assert "agent: installed: none" in r("agent workflow list")
        staged = r(f"ls {INCOMING}")
        assert "trunc.json" in staged and f"{NAME}.json" in staged, staged

        out = r(f"agent workflow install {INCOMING}/{NAME}.json")
        assert re.search(INSTALLED, out), out
        staged = r(f"ls {INCOMING}")
        assert f"{NAME}.json" not in staged, "staged upload not deleted after install"
        assert "trunc.json" in staged, "a refused upload must be left for inspection"

        out = r("agent workflow list")
        assert re.search(r"agent: installed:\s+ward-morning-check 1\.0\.0 "
                         r"publisher=acme-medical \(unverified\) steps=3", out), out
        out = r(f"agent workflow show {NAME}")
        assert "agent: workflow file ward-morning-check" in out, out
        assert "agent: workflow installed" not in out, out
        assert "storage: storage_status needs=os" in out, out
        assert "note: agent_journal needs=storage" in out, out
        out = r('agent route "run the ward morning check"')
        assert re.search(r"skills=\[[^\]]*\bward-morning-check\b", out), out

        # Run: the skill executor's tier (full), never the workflow verbs'.
        out = r(f"agent workflow run {NAME}")
        assert "denied" in out.lower() or "requires" in out.lower(), (
            "an installed workflow ran below the agent-skill-run tier: " + out)
        r("agent autonomy full")
        out = con.run(f"agent workflow run {NAME}", timeout=180)
        assert "agent: workflow not found" not in out, out
        assert "dag: done ok=3 failed=0 skipped=0" in out, out
        assert "dag: [2/3] storage ... ok" in out, out

        out = r("agent workflow install /var/wftest/topic.json")
        assert re.search(r"agent: workflow installed topic-look 0\.2\.0 ", out), out
        out = con.run("agent workflow run topic-look topic=firewall", timeout=180)
        assert "handbook" in out.lower(), out
        out = r("agent workflow run topic-look")
        assert "unresolved placeholder" in out or "skill-needs-params" in out, out

        # The other verbs respect it.
        out = r(f"agent skill rm {NAME}")
        assert "installed workflow" in out, out
        out = r("agent tool rm storage_status")
        assert "used by an installed workflow" in out, out
        out = r(f"agent workflow edit {NAME}")
        assert "agent: workflow refused: installed workflow" in out, out
        assert "agent: workflow remove is operator-only" in r(
            f"fault as-agent agent workflow remove {NAME}")
        assert "agent: workflow refused: not a workflow" in r("agent workflow remove net-check")

        out = r("agent workflow install /var/wftest/ward2.json")
        assert re.search(r"agent: workflow upgraded ward-morning-check 1\.0\.1 ", out), out
        r("sync")
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"nexusai: agent registry FAILED", "registry load failed at boot")
    con.assert_not_transcript(r"console: plan \d+/\d+ ->", "an agent verb was re-planned as chat")
    print("workflow_deploy: boot 1 PASS")

    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        r = lambda line: con.run(line, timeout=120)  # noqa: E731
        out = r("agent workflow list")
        assert re.search(r"ward-morning-check 1\.0\.1 publisher=acme-medical \(unverified\)", out), (
            "installed workflow did not survive the reboot: " + out)
        assert "topic-look 0.2.0" in out, out
        r("agent autonomy staged")
        out = r("agent workflow install /var/wftest/ward2.json")
        assert "agent: workflow reinstalled ward-morning-check 1.0.1" in out, out
        assert "agent: workflow removed ward-morning-check" in r(f"agent workflow remove {NAME}")
        assert "agent: workflow removed topic-look" in r("agent workflow remove topic-look")
        assert "agent: installed: none" in r("agent workflow list")
        out = r("agent tool rm storage_status")
        assert "used by an installed workflow" not in out, out
        out = con.run("audit verify", timeout=180)
        assert "audit: persisted chain OK" in out, out
    con.assert_not_transcript(r"nexusai: agent registry FAILED", "registry load failed at boot 2")
    print("workflow_deploy: boot 2 PASS")
