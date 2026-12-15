"""test-group-dual: two boards with vendor lines (2026-12-09, Task 7).

Image REDUNDANCY=ok_dual_arbiter.json (witness vendor-arbiter, fence and
select lines), feature `group-peer-qemu`: each instance's second serial port
goes to `tools/group_witness_emu.py`, which plays the vendor's arbiter and
lines.  Ethernet runs through the hub (`group_hub.py`).

Checked:
1. one leader; the select line points at it;
2. the leader's QEMU is killed: the standby fences it (FENCED), claims, and
   the select line moves to it;
3. a new pair, Ethernet cut with both alive: the arbiter's choice keeps the
   outputs, the other one owns nothing and says "link lost, peer alive".

The witness-none half (manual takeover only, `group takeover`, agent origin
refused) is `group_dual_none.py`, built from another declaration.
"""
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time

from scenarios.group import KEY, PW, REPO, SLOW, status
from group_hub import Hub
from harness import QemuConsole, qemu_virt_argv


def setup_pair(kernel, log, cpu_args, tag, hub, socks, same_address=False):
    cons = []
    for i in range(2):
        disk = os.path.join(REPO, ".state", f"group-dual-{tag}-{i}.img")
        with open(disk, "wb") as fh:
            fh.truncate(64 * 1024 * 1024)
        extra = [
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vd{i}",
            "-device", f"virtio-blk-pci,drive=vd{i}",
            *hub.qemu_args(i),
        ]
        if socks:
            # The second -serial is pl011@9040000: the peer lines.
            extra += ["-chardev", f"socket,id=hw{i},path={socks[i]},server=on,wait=off",
                      "-serial", f"chardev:hw{i}"]
        argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
        cons.append(QemuConsole(argv, log.replace(".log", f"-{tag}{i}.log")).start())
    for con in cons:
        con.boot(timeout=300)
    for i, con in enumerate(cons):
        con.run(f"user add lab admin {PW}", SLOW)
        c = con.run(f"user confirm lab {PW} 000000", SLOW)
        assert "user: lab active" in c, c[-400:]
        k = con.run(f"group key {KEY} --by lab {PW} 000000", SLOW)
        assert "group key: saved" in k, k[-400:]
        for _ in range(30):
            n = con.run(f"net config static 10.0.0.{11 if same_address else 11 + i}/24", SLOW)
            if "DHCP exchange is in progress" not in n:
                break
            time.sleep(2)
        if same_address and i == 1:
            # The second board's address is refused (RFC 5227 probe): it
            # matches no member and stays out of the group.
            assert "address in use on the LAN" in n, n[-300:]
        else:
            assert "saved and applied" in n, n[-300:]
    return cons


def owner_of(cons, live, timeout):
    t0 = time.time()
    while time.time() - t0 < timeout:
        o = [i for i in live if status(cons[i])[0]]
        assert len(o) <= 1, f"two owners: {o}"
        if o:
            return o[0], time.time() - t0
        time.sleep(0.5)
    raise AssertionError("no owner within %ss:\n%s" % (
        timeout, "\n---\n".join(status(cons[i])[2][-700:] for i in live)))


def emu_state(path):
    try:
        with open(path) as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return {}


def wait_select(path, member, timeout):
    t0 = time.time()
    while time.time() - t0 < timeout:
        if emu_state(path).get("select") == member:
            return
        time.sleep(0.3)
    raise AssertionError(f"select line never moved to {member}: {emu_state(path)}")


def close(cons, hub, emu):
    for con in cons:
        try:
            os.kill(con.pid, signal.SIGCONT)
        except Exception:
            pass
        try:
            con.__exit__(None, None, None)
        except Exception:
            pass
    if hub:
        hub.stop()
    if emu:
        emu.terminate()
        emu.wait(timeout=10)


def round_(kernel, log, cpu_args, tag):
    tmp = tempfile.mkdtemp(prefix="nxg")
    socks = [os.path.join(tmp, f"hw{i}.sock") for i in range(2)]
    state = os.path.join(tmp, "emu.json")
    hub = Hub(2).start()
    emu = None
    cons = []
    try:
        cons = setup_pair(kernel, log, cpu_args, tag, hub, socks)
        emu = subprocess.Popen([sys.executable, os.path.join(REPO, "tools", "group_witness_emu.py"),
                                "--sock", socks[0], "--sock", socks[1], "--state", state])
        leader, t = owner_of(cons, range(2), 60)
        wait_select(state, leader + 1, 15)
        print(f"group-dual[{tag}]: leader member {leader + 1} after {t:.1f} s, select line on it")
        out = status(cons[leader])[2]
        assert "peer hardware: emulator" in out, out[-500:]
        return cons, hub, emu, state, leader
    except BaseException:
        close(cons, hub, emu)
        raise


def run(kernel, log, cpu_args):
    # 1 + 2: kill the leader.
    cons, hub, emu, state, leader = round_(kernel, log, cpu_args, "a")
    try:
        other = 1 - leader
        before = emu_state(state).get("fence_count", {}).get(str(leader + 1), 0)
        os.kill(cons[leader].pid, signal.SIGKILL)
        t0 = time.time()
        new, _ = owner_of(cons, [other], 30)
        took = time.time() - t0
        wait_select(state, other + 1, 10)
        st = emu_state(state)
        assert st.get("fence_count", {}).get(str(leader + 1), 0) > before, st
        out = status(cons[other])[2]
        assert re.search(rf"fence of member {leader + 1}: confirmed", out), out[-800:]
        print(f"group-dual: leader killed -> member {other + 1} fenced it and owns the outputs after {took:.1f} s")
    finally:
        close(cons, hub, emu)

    # 3: Ethernet cut with both alive.
    cons, hub, emu, state, leader = round_(kernel, log, cpu_args, "b")
    try:
        other = 1 - leader
        t0 = time.time()
        while not re.search(rf"member {leader + 1}: heard", status(cons[other])[2]):
            assert time.time() - t0 < 30, "the standby never heard the leader on Ethernet"
            time.sleep(0.5)
        hub.isolate(leader)
        time.sleep(6)  # several leases and election timeouts
        for _ in range(4):
            assert status(cons[leader])[0], "the arbiter's choice lost the outputs"
            owns, _, out = status(cons[other])
            assert not owns, out[-600:]
            time.sleep(0.5)
        assert emu_state(state).get("select") == leader + 1, emu_state(state)
        assert re.search(rf"member {leader + 1}: link lost, peer alive", out), out[-800:]
        print(f"group-dual: Ethernet cut, both alive -> the arbiter kept member {leader + 1}; member {other + 1} owns nothing")
        hub.heal()
    finally:
        close(cons, hub, emu)
