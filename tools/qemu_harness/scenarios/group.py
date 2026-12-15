"""test-group: three-member redundancy group over Ethernet (2026-12-09, Task 6).

Three QEMU instances of ONE image (REDUNDANCY=ok_three_boards.json, members
10.0.0.11..13) on a Python hub (`group_hub.py`) that can cut links.  Each
instance gets an Admin (lab-no-mfa build), the group key and its address.

Checked:
1. exactly one leader that owns the outputs, two standbys;
2. a HUNG leader (QEMU process stopped with SIGSTOP) is replaced, and the
   time from the stop to the new owner is printed;
3. when the hung leader resumes it owns nothing (it lets go before it
   does anything else) and becomes a standby;
4. a leader cut off from both others lets go, and the two that still see
   each other elect a new one;
5. after the network heals every member shows the same group log;
6. at no poll did two members say they own the outputs;
7. (Task 8) a client host on the hub finds the service address 10.0.0.10 at
   the owner (ARP + ping answered from 10.0.0.10), and again at the new
   owner after the takeover; a standby drops a SYN to the DICOM listener
   (11112) that the owner answers; the standby says STANDBY and the owner
   says REDUNDANCY DEGRADED while a member is down, and stops saying it
   when the member is back.

Times are QEMU (TCG) wall-clock, not board figures.
"""
import os
import re
import signal
import time

from group_hub import Hub
from group_host import EthHost
from harness import QemuConsole, qemu_virt_argv

PW = "Lab-Group-2026!"
KEY = "6e" * 32
SLOW = 180
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


def status(con):
    out = con.run("group status", timeout=60)
    owns = bool(re.search(r"outputs: owned", out))
    role = re.search(r"role: (\S+)", out)
    return owns, (role.group(1) if role else "?"), out


def owners(cons, live):
    found, texts = [], []
    for i in live:
        owns, _, out = status(cons[i])
        texts.append(out)
        if owns:
            found.append(i)
    return found, texts


def wait_owner(cons, live, timeout, exclude=()):
    t0 = time.time()
    while time.time() - t0 < timeout:
        o, texts = owners(cons, live)
        assert len(o) <= 1, f"two owners: {o}\n" + "\n---\n".join(t[-500:] for t in texts)
        if o and o[0] not in exclude:
            return o[0], time.time() - t0
        time.sleep(0.5)
    raise AssertionError("no owner within %ss:\n%s" % (timeout, "\n---\n".join(t[-600:] for t in texts)))


def run(kernel, log, cpu_args):
    hub = Hub(4).start()  # port 3: the client host
    host = None
    cons = []
    try:
        for i in range(3):
            disk = os.path.join(REPO, ".state", f"group-{i}.img")
            with open(disk, "wb") as fh:
                fh.truncate(64 * 1024 * 1024)
            argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
                "-device", "virtio-gpu-pci",
                "-drive", f"if=none,file={disk},format=raw,id=vd{i}",
                "-device", f"virtio-blk-pci,drive=vd{i}",
                *hub.qemu_args(i),
            ])
            cons.append(QemuConsole(argv, log.replace(".log", f"-{i}.log")).start())
        for con in cons:
            con.boot(timeout=300)
        for i, con in enumerate(cons):
            con.run(f"user add lab admin {PW}", SLOW)
            c = con.run(f"user confirm lab {PW} 000000", SLOW)
            assert "user: lab active" in c, c[-400:]
            k = con.run(f"group key {KEY} --by lab {PW} 000000", SLOW)
            assert "group key: saved" in k, k[-400:]
            # No DHCP server on the hub: the boot exchange times out on its own.
            for _ in range(30):
                n = con.run(f"net config static 10.0.0.{11 + i}/24", SLOW)
                if "DHCP exchange is in progress" not in n:
                    break
                time.sleep(2)
            assert "saved and applied" in n, n[-300:]

        # 1. one leader
        leader, t = wait_owner(cons, range(3), 60)
        print(f"group: first leader member {leader + 1} after {t:.1f} s")
        roles = [status(c)[1] for c in cons]
        assert roles.count("leader") == 1 and roles.count("standby") == 2, roles

        # 7a. outputs from outside: the service address and the listener
        host = EthHost(hub, 3, "10.0.0.50")
        time.sleep(2)  # a few heartbeats: every member heard
        mac = lambda i: f"52:54:00:47:52:{i + 1:02x}"
        got = host.ping("10.0.0.10")
        assert got == (mac(leader), "10.0.0.10"), f"service address answered by {got}, leader {mac(leader)}"
        standby = [i for i in range(3) if i != leader][0]
        assert host.syn(f"10.0.0.{11 + leader}", 11112) == "synack", "owner did not accept on 11112"
        assert host.syn(f"10.0.0.{11 + standby}", 11112) is None, "standby accepted a listener connection"
        out = status(cons[standby])[2]
        assert "screen notice: STANDBY" in out, out[-600:]
        assert "connections refused while not owning: " in out, out[-600:]
        t0 = time.time()
        while "screen notice:" in (out := status(cons[leader])[2]):
            # A member briefly counted lost under TCG load says DEGRADED
            # until it is heard again; it must clear by itself.
            assert time.time() - t0 < 15, "the owner's notice never cleared: " + out[-600:]
            time.sleep(0.5)
        print("group: service address and DICOM listener on the owner only; standby says STANDBY")

        # 2. hung leader
        os.kill(cons[leader].pid, signal.SIGSTOP)
        live = [i for i in range(3) if i != leader]
        new, t = wait_owner(cons, live, 30)
        print(f"group: takeover after a hang: member {new + 1} owns the outputs {t:.1f} s after the stop")
        got = host.ping("10.0.0.10")
        assert got == (mac(new), "10.0.0.10"), f"after takeover the service address answered by {got}"
        out = status(cons[new])[2]
        assert "screen notice: REDUNDANCY DEGRADED" in out, out[-600:]
        print("group: the client host reaches the service address at the new owner")

        # 3. the hung one resumes and must own nothing
        os.kill(cons[leader].pid, signal.SIGCONT)
        time.sleep(1.0)
        o, _ = owners(cons, range(3))
        assert o == [new], f"after resume owners={o}"
        time.sleep(5)
        owns, role, out = status(cons[leader])
        assert not owns and role == "standby", out[-600:]
        assert "screen notice: REDUNDANCY DEGRADED" not in status(cons[new])[2], "degraded notice stayed"

        # 4. leader cut off from both other members (the client host still
        # reaches it): it lets go, and a DICOM session opened while it owned
        # the outputs is reset, not left serving next to the new owner.
        sport = host.connect(f"10.0.0.{11 + new}", 11112)
        assert sport is not None, "no session to the owner on 11112"
        rest = [i for i in range(3) if i != new]
        for r in rest:
            hub.cut(new, r)
        t0 = time.time()
        assert host.wait_rst(sport, 12), "the session opened while owning was not reset on release"
        print(f"group: isolated leader let go and reset its open session after {time.time() - t0:.1f} s")
        while status(cons[new])[0]:
            assert time.time() - t0 < 15, "isolated leader kept the outputs"
            time.sleep(0.5)
        assert "connections reset on release: 1" in status(cons[new])[2]
        third, t = wait_owner(cons, rest, 30)
        print(f"group: member {third + 1} took over after the partition ({t:.1f} s)")
        assert not status(cons[new])[0], "isolated member owns the outputs again"

        # 5. heal: one owner, same log everywhere
        hub.heal()
        time.sleep(8)
        o, _ = owners(cons, range(3))
        assert len(o) == 1, o
        logs = []
        for c in cons:
            text = c.run("group log", timeout=60)
            logs.append([l.strip() for l in text.splitlines() if re.match(r"^[ *]\s*\d+ term", l)])
        committed = [[l for l in lg if not l.startswith("*")] for lg in logs]
        shortest = min(len(c) for c in committed)
        assert shortest >= 3, logs
        for c in committed[1:]:
            assert c[:shortest] == committed[0][:shortest], logs
        for c in cons:
            out = status(c)[2]
            assert "fault-free" not in out and "fail-safe" not in out
    finally:
        for con in cons:
            try:
                os.kill(con.pid, signal.SIGCONT)
            except Exception:
                pass
            try:
                con.__exit__(None, None, None)
            except Exception:
                pass
        if host:
            host.close()
        hub.stop()
