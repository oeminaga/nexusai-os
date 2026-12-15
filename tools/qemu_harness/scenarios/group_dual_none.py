"""test-group-dual, second half: two boards, NO witness (2026-12-09, Task 7).

Image REDUNDANCY=ok_dual_none.json, lab-no-mfa + fault-injection.  With two
members and no witness the group never takes over by itself:

1. one leader; the standby's status says `manual takeover only`;
2. the leader is killed: after well over a lease nobody owns the outputs;
3. an agent-origin `group takeover` (`fault as-agent`) is refused;
4. `group takeover --by <admin> ...` on the standby takes the outputs, and
   the audit chain still verifies with the takeover row in it.
"""
import os
import signal
import time

from scenarios.group import PW, status
from scenarios.group_dual import close, owner_of, setup_pair
from group_hub import Hub


def run(kernel, log, cpu_args):
    hub = Hub(2).start()
    cons = []
    try:
        cons = setup_pair(kernel, log, cpu_args, "n", hub, None)
        leader, t = owner_of(cons, range(2), 60)
        other = 1 - leader
        out = status(cons[other])[2]
        assert "manual takeover only" in out, out[-600:]
        print(f"group-dual[none]: leader member {leader + 1} after {t:.1f} s")

        os.kill(cons[leader].pid, signal.SIGKILL)
        time.sleep(8)
        owns, _, out = status(cons[other])
        assert not owns, "took over by itself with no witness: " + out[-600:]

        out = cons[other].run(f"fault as-agent group takeover --by lab {PW} 000000", 120)
        assert "refused - an agent never moves the outputs" in out, out[-400:]
        assert not status(cons[other])[0]

        out = cons[other].run(f"group takeover --by lab {PW} 000000", 180)
        assert "group takeover:" in out and "refused" not in out, out[-400:]
        owner_of(cons, [other], 15)
        out = status(cons[other])[2]
        assert "claimed the outputs" in out, out[-600:]
        time.sleep(2)  # the main loop writes the queued audit rows
        out = cons[other].run("audit verify", 120)
        assert "audit: in-memory chain OK" in out, out[-500:]
        assert "audit: persisted chain OK" in out, out[-500:]
        print("group-dual[none]: no takeover by itself; agent refused; operator takeover worked")
    finally:
        close(cons, hub, None)
