"""test-package-deploy: an agent package (nxpackage/1) end to end
(spec docs/superpowers/specs/2026-12-06-agent-package-design.md, 2026-12-06).

The disk is staged by the Makefile target with the files `nxdev package
push` would upload (canonical JSON + signature under
/var/nxpackages/incoming/) and files the device must refuse (/var/pktest/).
The kernel is built with a throwaway config-signing key
(NEXUSAI_CONF_VERIFY_PUBKEY) and NEXUSAI_ALLOW_CLASSICAL=1, so the
signature is Ed25519-only: the hybrid (ML-DSA-65) path is NOT exercised
here.

Boot 1:
- refusals that leave nothing behind: agent origin, the manifest without a
  signature, a signature over other bytes, a signed manifest at another
  path, format nxpackage/2, no `yes`, a wrong Admin password,
- a signed install confirmed by an Admin adds tools, skills, a prompt, a
  policy and an agent as one unit and deletes the staged upload,
- its items are changed only through the package verbs,
- its workflow runs under the package policy; a tool the policy lists under
  require_approval is refused until a person approves it, once,
- `agent use` refuses an agent whose model is not loaded (QEMU has none),
- a skills-only package installs unsigned, with no sign-in.
Boot 2 (same disk): both packages are restored, the workflow still runs,
removal takes everything away, and the audit chain verifies.

NOT covered here (host tests only): a selected agent's narrowed catalog,
prompt and step limit - that needs a loaded model.

Needs features `fault-injection` (test-only `fault as-agent`) and
`lab-no-mfa` (sign-in with code 000000); neither is ever in a shipped
image.  Not in test-qemu-ci.
"""
import os
import re

from harness import BANNER, QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
INCOMING = "/var/nxpackages/incoming"
PW = "Lab-Passw0rd-42!"
BY = f"--by lab {PW} 000000"
LAST = [""]
INSTALLED = (r"agent: package installed acme-ward-kit 1\.0\.0 publisher=acme-medical "
             r"\(unverified\) signed tools=2 skills=2 prompts=1 policies=1 agents=1")


def _runner(con):
    def r(line):
        out = con.run(line, timeout=180)
        LAST[0] = f"after `{line}`: {out[-600:]}"
        return out
    return r


def run(kernel, log, cpu_args):
    try:
        _run(kernel, log, cpu_args)
    except AssertionError as err:
        if str(err):
            raise
        raise AssertionError(LAST[0]) from err


def _run(kernel, log, cpu_args):
    disk = os.environ.get("NEXUSAI_PACKAGE_TEST_DISK") or os.path.join(
        REPO, ".state", "package-test", "disk.img")
    assert os.path.isfile(disk), f"staged package disk is missing: {disk}"
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    good = f"{INCOMING}/acme-ward-kit.json"

    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        r = _runner(con)
        assert "agent: packages: none" in r("agent package list")
        out = r("agent package models")
        assert out.count("not loaded") == 3 and "agent: model planner" in out, out
        assert "user: added lab" in r(f"user add lab admin {PW}")
        assert "user: lab active" in r(f"user confirm lab {PW} 000000")
        r("agent autonomy staged")

        # Refusals: none may leave anything behind.
        assert "agent: this verb is operator-only" in r(
            f"fault as-agent agent package install {good} yes {BY}")
        assert "it must be signed" in r(f"agent package install /var/pktest/unsigned.json yes {BY}")
        assert "agent: package refused: signature not valid" in r(
            f"agent package install {INCOMING}/tamper.json yes {BY}")
        assert "agent: package refused: signature not valid" in r(
            f"agent package install /var/pktest/moved.json yes {BY}")
        assert "agent: package refused: PK03 " in r("agent package install /var/pktest/v2.json")
        out = r(f"agent package install {good}")
        assert "signed, would add:" in out and "tool acme_time [advisory] -> time status" in out, out
        assert "agent acme-ward-agent model=primary" in out, out
        assert "agent: package not installed: repeat with" in out, out
        out = r(f"agent package install {good} yes --by lab Wrong-Passw0rd-1! 000000")
        assert "agent: package refused:" in out and "package installed" not in out, out
        assert "agent: packages: none" in r("agent package list")
        assert "acme_time" not in r("agent tool list")

        out = r(f"agent package install {good} yes {BY}")
        assert re.search(INSTALLED, out), out
        staged = r(f"ls {INCOMING}")
        assert "acme-ward-kit.json" not in staged, "staged upload not deleted after install"
        assert "tamper.json" in staged, "a refused upload must be left for inspection"

        out = r("agent package list")
        assert re.search(r"acme-ward-kit 1\.0\.0 publisher=acme-medical \(unverified\) signed", out), out
        out = r("agent package show acme-ward-kit")
        assert "policy acme-ward-rules tools=5 max_tier=advisory egress=deny approval=1" in out, out
        assert "acme_time" in r("agent tool list")
        assert "ward-morning-check" in r("agent workflow list")
        # Only the package verbs change what a package installed.
        assert "installed by a package" in r("agent tool rm acme_time")
        assert "installed by a package" in r("agent workflow remove ward-morning-check")
        assert "installed by a package" in r("agent skill rm acme-bed-review")
        assert "agent: this verb is operator-only" in r(
            "fault as-agent agent package remove acme-ward-kit")

        # Its workflow runs under the package policy.
        r("agent autonomy full")
        out = con.run("agent workflow run ward-morning-check", timeout=240)
        assert "dag: done ok=3 failed=0 skipped=0" in out, out
        out = con.run("agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert ("policy: agent_journal refused by acme-ward-rules (needs-approval)" in out
                and "agent approve agent_journal" in out), out
        assert "dag: done" not in out, "a step the policy refuses must stop the run: " + out
        assert "agent: this verb is operator-only" in r("fault as-agent agent approve agent_journal")
        assert "agent: approved agent_journal for one use" in r("agent approve agent_journal")
        out = con.run("agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert "policy:" not in out and "dag: done ok=2 failed=0 skipped=0" in out, out
        out = con.run("agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert "needs-approval" in out, "an approval is good for one use: " + out
        # The refusal holds a y/n question (2026-12-08): an agent-origin line
        # never answers it, the operator's `y` approves and runs the request.
        assert "needs your approval for one use" in out, "held-ask 1: " + out
        assert "agent:   agent skill run acme-bed-review bed=firewall" in out, "held-ask 2: " + out
        out = r("fault as-agent y")
        assert "approved agent_journal" not in out, "held-ask 3: " + out
        out = con.run("agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert "needs your approval for one use" in out, "held-ask 4: " + out
        out = con.run("y", timeout=240)
        assert ("agent: approved agent_journal for one use" in out
                and "dag: done ok=2 failed=0 skipped=0" in out), "held-ask 5: " + out
        out = con.run("agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert "needs-approval" in out, "the held yes is one use too: " + out
        assert "agent: left as it is" in r("n")
        # An agent-origin request is refused as before and holds no question,
        # so the operator's next `y` cannot run it.
        out = con.run("fault as-agent agent workflow run acme-bed-review bed=firewall", timeout=240)
        assert "needs your approval" not in out, "held-ask 6: " + out
        out = r("y")
        assert "approved agent_journal" not in out and "dag: done" not in out, "held-ask 7: " + out
        # A missing workflow input is asked for; the answer re-runs the command.
        out = con.run("agent workflow run acme-bed-review", timeout=240)
        assert "acme-bed-review needs a value for bed" in out, "held-ask 8: " + out
        out = con.run("firewall", timeout=240)
        assert "agent skill run acme-bed-review bed=firewall" in out, "held-ask 9: " + out
        assert "needs your approval for one use" in out, "held-ask 10: " + out
        assert "agent: left as it is" in r("n")

        # Agents: listed; selecting one needs its model, and QEMU has none.
        out = r("agent use")
        assert "acme-ward-agent package=acme-ward-kit model=primary" in out, out
        assert "agent: using default" in out, out
        out = r("agent use acme-ward-agent")
        assert "agent: use refused: its model (primary) is not loaded" in out, out
        assert "agent: this verb is operator-only" in r("fault as-agent agent use acme-ward-agent")
        assert "agent: use refused: no such agent" in r("agent use nobody")
        assert "agent: using default" in r("agent use default")

        # A signed package is not replaced by an unsigned manifest of its name.
        out = r("agent package install /var/pktest/samename.json")
        assert "a signed package is replaced only by a signed one" in out, out
        assert "acme_time" in r("agent tool list")

        # Skills and workflows alone: unsigned, no sign-in.
        r("agent autonomy staged")
        out = r(f"agent package install {INCOMING}/os-looks.json")
        assert re.search(r"agent: package installed os-looks 0\.2\.0 publisher=acme-medical "
                         r"\(unverified\) unsigned tools=0 skills=2", out), out
        r("sync")
    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"nexusai: agent registry FAILED", "registry load failed at boot")
    con.assert_not_transcript(r"console: plan \d+/\d+ ->", "an agent verb was re-planned as chat")
    print("package_deploy: boot 1 PASS")

    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        r = _runner(con)
        out = r("agent package list")
        assert "acme-ward-kit 1.0.0" in out and "os-looks 0.2.0" in out, (
            "installed packages did not survive the reboot: " + out)
        assert "NOT LOADED" not in out, out
        assert "agent: using default" in r("agent use"), "a selected agent must not persist"
        r("agent autonomy full")
        out = con.run("agent workflow run os-look", timeout=240)
        assert "dag: done ok=1 failed=0 skipped=0" in out, out
        out = con.run("agent workflow run ward-morning-check", timeout=240)
        assert "dag: done ok=3 failed=0 skipped=0" in out, out
        # A sign-in typed on a package line is never kept in the history.
        assert PW not in r("history"), "the Admin password reached the console history"
        assert PW not in r("cat /var/log/console-command-history.log")
        # The stored manifests are the kernel's: no operator write reaches them.
        r("fs acl set rw /etc/agentic")
        out = r("write /etc/agentic/packages/signed/evil.json x")
        assert "evil.json" not in r("ls /etc/agentic/packages/signed"), out
        # Removing a signed package needs the Admin sign-in its install needed.
        out = r("agent package remove acme-ward-kit")
        assert "agent: package refused:" in out and "--by" in out, out
        assert "agent: package removed acme-ward-kit" in r(
            f"agent package remove acme-ward-kit {BY}")
        assert "acme_time" not in r("agent tool list")
        assert "ward-morning-check" not in r("agent workflow list")
        assert "agent: package removed os-looks" in r("agent package remove os-looks")
        assert "agent: packages: none" in r("agent package list")
        out = con.run("audit verify", timeout=180)
        assert "audit: persisted chain OK" in out, out
    con.assert_not_transcript(r"nexusai: agent registry FAILED", "registry load failed at boot 2")
    print("package_deploy: boot 2 PASS")
