"""test-group-dual, third part: two boards flashed with the SAME member
(final review C2, 2026-12-09).  Image REDUNDANCY=ok_dual_none.json.

A member is chosen by address, so two boards with one member number share
an IPv4 address.  The second board's address is refused by the RFC 5227
probe, so it never joins: it must own nothing and stay out of the group,
while the first runs on.  (Two boards that probe at the SAME moment both
get the address; the address-conflict counter then sends both to `alone`
in group_svc - that race is not reproduced here.)
"""
import re
import time

from scenarios.group import status
from scenarios.group_dual import close, setup_pair
from group_hub import Hub


def run(kernel, log, cpu_args):
    hub = Hub(2).start()
    cons = []
    try:
        cons = setup_pair(kernel, log, cpu_args, "d", hub, None, same_address=True)
        time.sleep(4)
        first, second = status(cons[0])[2], status(cons[1])[2]
        assert not status(cons[1])[0], "the board with the refused address owns the outputs"
        assert re.search(r"role: alone", second), second[-700:]
        assert "role: alone" not in first, "the first board left the group: " + first[-700:]
        print("group-dupid: the second board with the same member address is refused and owns nothing")
    finally:
        close(cons, hub, None)
