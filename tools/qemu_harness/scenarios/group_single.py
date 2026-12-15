"""test-group-single: redundancy group on ONE instance (2026-12-09, Task 5).

Built with REDUNDANCY=tests/fixtures/nxgroup/ok_three_boards.json (members
10.0.0.11 .. 10.0.0.13).  Checks what a member does with nobody to talk to:

- on QEMU's default address it is no member: `alone`, says why, owns nothing;
- given a member's address it becomes that member and stays a STANDBY:
  one vote of three never elects, so it never owns the outputs;
- with the address but no group key it stays out and says so; `group key`
  needs 64 hex digits and an Admin sign-in (lab-no-mfa build);
- the operator verbs refuse without a sign-in, and `group log` is empty.

Multi-instance behaviour is `group.py` (Task 6).
"""
import re
import time

from harness import QemuConsole, qemu_virt_argv

PW = "Lab-Group-2026!"


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        alone = con.run("group status", timeout=60)
        cfg = con.run("net config static 10.0.0.11/24", timeout=60)
        time.sleep(1)
        nokey = con.run("group status", timeout=60)
        con.run(f"user add lab admin {PW}", timeout=180)
        con.run(f"user confirm lab {PW} 000000", timeout=180)
        badkey = con.run(f"group key 12ab --by lab {PW} 000000", timeout=180)
        key = con.run(f"group key {'6e' * 32} --by lab {PW} 000000", timeout=180)
        time.sleep(6)  # longer than the longest election timeout (3 s)
        member = con.run("group status", timeout=60)
        time.sleep(4)
        again = con.run("group status", timeout=60)
        take = con.run("group takeover", timeout=60)
        logv = con.run("group log", timeout=60)
        help_ = con.run("group", timeout=60)

    assert re.search(r"group ward-3: 3 members", alone), alone[-400:]
    assert re.search(r"role: alone .*10\.0\.2\.15 is not a member", alone), alone[-400:]
    assert re.search(r"outputs: not owned", alone), alone[-400:]
    assert "saved and applied" in cfg, cfg[-300:]
    assert re.search(r"role: alone \(member 1 by address, but no group key", nokey), nokey[-400:]
    assert re.search(r"outputs: not owned", nokey), nokey[-400:]
    assert "64 hex digits" in badkey, badkey[-300:]
    assert "group key: saved" in key, key[-300:]
    for out in (member, again):
        assert re.search(r"member: 1 \(this device\)", out), out[-500:]
        assert re.search(r"role: standby", out), out[-500:]
        assert re.search(r"leader: none", out), out[-500:]
        assert re.search(r"outputs: not owned", out), out[-500:]
        assert re.search(r"member 2: not heard", out) and re.search(r"member 3: not heard", out), out[-500:]
        assert re.search(r"automatic takeover: on", out), out[-500:]
    assert re.search(r"sign-in required", take), take[-300:]
    assert re.search(r"group log: empty", logv), logv[-300:]
    assert re.search(r"usage: group status", help_), help_[-300:]
    for out in (alone, member, again):
        assert "fault-free" not in out and "fail-safe" not in out
