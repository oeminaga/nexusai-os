"""test-bt: the `bt` console verb against the simulated controller (2026-12-19).

A `bt-sim` kernel carries the stack's own virtual controller with one
simulated heart-rate sensor ("NX-HRM", `crates/nxbt/src/sim.rs`), built to
answer a pairing as a device with a display and yes/no keys
(`NEXUSAI_BT_SIM_IO=1`).  No radio is involved.  Proves:
* off at boot, and nothing works before an Admin switches it on;
* `bt on` needs an Admin sign-in, an agent line is refused;
* scan finds the sensor, connect, services and characteristics list;
* the protected record is refused before pairing;
* pairing shows six digits and waits for the typed yes, then the link is
  encrypted with the identity proven and the record reads;
* a notification arrives after `bt subscribe`;
* a second pairing never replaces the saved one (the link is closed);
* the pairing is listed, removed with an Admin sign-in, and `bt off` closes
  the connection;
* audit rows exist and no value read from the device is in the console log.
"""
import os
import re

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PW = "LabPassw0rd!"
BY = f"--by lab {PW} 000000"
SLOW = 300  # PBKDF2 600k iterations under TCG
PEER = "c0:ff:ee:00:00:01"


PY = (
    "import bluetooth as b; s=b.status(); print('PY up', s['up'], len(s['connections'])); "
    "d=b.Device(0,'x'); c=d.characteristics(); print('PY chars', len(c), c[1]['uuid']); "
    "print('PY record', len(d.read(12))); n=d.wait_notification(5); print('PY note', n[0], len(n[1])); "
    "print('PY haspair', hasattr(d,'pair') and hasattr(b,'forget'))"
)
# An app pairs by itself (owner decision 2026-12-30): digits, yes, saved, removed.
PY_PAIR = (
    "import bluetooth as b; d=b.connect('%s'); r=d.pair(); print('PY pair', r['state'], len(r.get('digits',''))); "
    "r=d.confirm(True); print('PY paired', r['state'], r.get('authenticated')); "
    "print('PY bonds', [(x['addr'], x['authenticated']) for x in b.bonds()]); "
    "print('PY record2', len(d.read(12))); d.close(); "
    "print('PY forget', b.forget('%s'), len(b.bonds()))"
) % (PEER, PEER)
PY_SWITCH = "import bluetooth as b; print('PY on', b.on()); print('PY off', b.off())"
# Every place taken and no signed policy: "no room", not "refused by policy".
PY_FULL = "exec(%r)" % (
    "import bluetooth as b\nprint('PY none', b.forget('02:00:00:00:00:77'))\nd=b.connect('" + PEER + "')\n"
    "try:\n d.pair()\nexcept b.Denied as e:\n print('PY wrong', e.args[0])\n"
    "except OSError as e:\n print('PY full', e.args)\nd.close()"
)
PY_AGENT_PAIR = "exec(%r)" % (
    "import bluetooth as b\ntry:\n b.on()\n print('PY agent switched')\n"
    "except b.Denied:\n print('PY agent on Denied')"
)
# Right after a connect, at a sensor whose first answer takes 3 s.
PY_SLOW = (
    "import bluetooth as b; d=b.connect('%s'); print('PY slow chars', len(d.characteristics())); d.close(); "
    "d=b.connect('%s'); d.write(9, bytes(30), response=False); print('PY slow write ok'); d.close()"
) % (PEER, PEER)
PY_AGENT = "exec(%r)" % (
    "import bluetooth as b\ntry:\n b.scan(1)\n print('PY agent ran')\n"
    "except b.Denied:\n print('PY agent Denied')"
)


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "bt-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
    ])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        add = con.run(f"user add lab admin {PW}", SLOW)
        confirm = con.run(f"user confirm lab {PW} 000000", SLOW)
        off_status = con.run("bt status", 60)
        off_scan = con.run("bt scan 2", 60)
        off_conn = con.run("bt connect #1", 60)
        no_signin = con.run("bt on", SLOW)
        agent_on = con.run(f"fault as-agent bt on {BY}", SLOW)
        on = con.run(f"bt on {BY}", SLOW)
        up = ""
        for _ in range(20):
            up = con.run("bt status", 60)
            if "bt: up" in up:
                break
        early_conn = con.run("bt connect #1", 60)
        scan = con.run("bt scan 3", 120)
        far_conn = con.run("bt connect #99", 60)
        agent_scan = con.run("fault as-agent bt scan 2", 60)
        agent_devices = con.run("fault as-agent bt devices", 60)
        conn = con.run("bt connect #1", 120)
        services = con.run("bt services 0", 120)
        chars = con.run("bt chars 0", 120)
        name = con.run("bt read 0 3", 120)
        locked = con.run("bt read 0 12", 120)
        pair_nosign = con.run("bt pair 0", SLOW)
        pair = con.run(f"bt pair 0 {BY}", SLOW)
        digits = re.search(r"must show (\d{6})", pair)
        paired = con.run("bt confirm 0 yes", 120)
        status = con.run("bt status", 60)
        record = con.run("bt read 0 12", 120)
        sub = con.run("bt subscribe 0 7", 120)
        notes = ""
        for _ in range(10):
            notes = con.run("bt notes", 60)
            if "handle 6" in notes:
                break
        # Device Python on the paired link: list, read the protected record,
        # a notification.  Then the same module for agent origin.
        py = con.run("python -c " + PY, 240)
        py_agent = con.run("fault as-agent python -c " + PY_AGENT, 120)
        agent_read = con.run("fault as-agent bt read 0 12", 120)
        con.run("fault as-agent bt disconnect 0", 60)
        status_after_agent = con.run("bt status", 60)
        agent_pair = con.run(f"fault as-agent bt forget {PEER} {BY}", SLOW)
        # A second pairing under an identity that already has one is never
        # stored: the saved pairing stays and the link is closed.
        again = con.run(f"bt pair 0 {BY}", SLOW)
        again_done = con.run("bt confirm 0 yes", 120) if "must show" in again else again
        bonds = con.run("bt bonds", 60)
        closed = con.run("bt status", 60)
        forget = con.run(f"bt forget {PEER} {BY}", SLOW)
        py_pair = con.run('python -c "' + PY_PAIR + '"', 300)
        # The view shows the newest rows only: take the pairing rows now.
        audit_mid = con.run("log show event 200", 120)
        con.run("fault inject bt-bonds-full", 60)
        py_full = con.run("python -c " + PY_FULL, 300)
        off = con.run(f"bt off {BY}", SLOW)
        after = con.run("bt status", 60)
        py_switch = con.run('python -c "' + PY_SWITCH + '"', 120)
        app_rows = con.run("log show event 60", 120)
        py_agent_on = con.run("fault as-agent python -c " + PY_AGENT_PAIR, 120)
        after_py = con.run("bt status", 60)
        # A sensor that takes 3 s for its first answer (a Mac took up to
        # 1.9 s, board 2026-12-30): the next request waits for it.
        con.run("fault inject bt-sim-slow 3000", 60)
        con.run(f"bt on {BY}", SLOW)
        for _ in range(20):
            if "bt: up" in con.run("bt status", 60):
                break
        slow_conn = con.run(f"bt connect {PEER}", 120)
        slow_services = con.run("bt services 0", 120)
        con.run("bt disconnect 0", 60)
        slow_py = con.run('python -c "' + PY_SLOW + '"', 240)
        # The agent's own link: it connects, lists and reads there.
        agent_conn = con.run(f"fault as-agent bt connect {PEER}", 120)
        agent_services = con.run("fault as-agent bt services 0", 120)
        agent_own_read = con.run("fault as-agent bt read 0 3", 120)
        # It pairs the device it connected and answers the digits itself
        # (owner decision 2026-12-30); never with a sign-in.
        agent_by = con.run(f"fault as-agent bt pair 0 {BY}", SLOW)
        agent_own_pair = con.run("fault as-agent bt pair 0", SLOW)
        agent_paired = con.run("fault as-agent bt confirm 0 yes", 120)
        agent_record = con.run("fault as-agent bt read 0 12", 120)
        agent_bonds = con.run("bt bonds", 60)
        con.run("fault as-agent bt disconnect 0", 60)
        agent_forget = con.run(f"bt forget {PEER} {BY}", SLOW)
        audit = con.run("log show event 200", 120)
        console_log = con.run("log show 400", 120)

    assert "user: lab active" in confirm, f"admin: {add[-400:]} {confirm[-400:]}"
    assert "bt: off" in off_status, f"not off at boot: {off_status[-400:]}"
    assert "switched off" in off_scan, f"scan while off: {off_scan[-400:]}"
    # A radio that cannot scan never says it is scanning (board, 2026-12-30).
    assert "scanning for" not in off_scan, f"scan while off: {off_scan[-400:]}"
    assert "switched off" in off_conn, f"connect #1 while off: {off_conn[-400:]}"
    assert "nothing heard yet" in early_conn, f"connect before a scan: {early_conn[-400:]}"
    assert "no #99 in the list" in far_conn, f"connect #99: {far_conn[-400:]}"
    assert "scanning for 3 s" in scan, f"scan: {scan[-600:]}"
    assert "bt: denied: sign in" in no_signin, f"on without sign-in: {no_signin[-400:]}"
    assert "never by an agent" in agent_on, f"agent switched it on: {agent_on[-400:]}"
    assert "bt: on" in on, f"bt on: {on[-400:]}"
    assert "bt: up (controller: simulated" in up, f"not up: {up[-600:]}"
    assert "NX-HRM" in scan and PEER in scan, f"scan: {scan[-600:]}"
    # Owner decision 2026-12-30: the agent finds devices and talks to them.
    assert "scanning for 2 s" in agent_scan, f"agent could not scan: {agent_scan[-400:]}"
    assert "NX-HRM" in agent_devices, f"agent may list: {agent_devices[-400:]}"
    assert "bt: connected, connection 0" in conn, f"connect: {conn[-600:]}"
    assert "180d heart rate" in services, f"services: {services[-600:]}"
    assert "2a37 heart rate measurement  [notify]" in chars, f"chars: {chars[-800:]}"
    assert "NX-HRM" in name, f"device name: {name[-400:]}"
    assert "bytes" not in locked, f"protected record read before pairing: {locked[-400:]}"
    assert "bt: denied: sign in" in pair_nosign, f"pair without sign-in: {pair_nosign[-400:]}"
    assert digits, f"no six digits to compare: {pair[-600:]}"
    assert "identity is proven" in paired, f"pairing: {paired[-600:]}"
    assert "encrypted, identity proven" in status, f"status after pairing: {status[-600:]}"
    assert "bt: handle 12: 300 bytes" in record, f"record after pairing: {record[-600:]}"
    assert "2 bytes written" in sub, f"subscribe: {sub[-400:]}"
    assert "handle 6" in notes, f"no notification: {notes[-600:]}"
    assert "PY up True 1" in py, f"python status: {py[-800:]}"
    assert "PY chars 4 2a37" in py, f"python characteristics: {py[-800:]}"
    assert "PY record 300" in py, f"python read on the paired link: {py[-800:]}"
    assert "PY note 6 2" in py, f"python notification: {py[-800:]}"
    assert "PY haspair True" in py, "the script module offers no pairing"
    assert "PY pair confirm 6" in py_pair, f"app pairing showed no digits: {py_pair[-800:]}"
    assert "PY paired done True" in py_pair, f"app pairing: {py_pair[-800:]}"
    assert f"PY bonds [('{PEER}', True)]" in py_pair, f"app bonds: {py_pair[-800:]}"
    assert "PY record2 300" in py_pair, f"read on the app's pairing: {py_pair[-800:]}"
    assert "PY forget True 0" in py_pair, f"app forget: {py_pair[-800:]}"
    assert "PY on True" in py_switch and "PY off True" in py_switch, f"app switch: {py_switch[-600:]}"
    assert "PY none False" in py_full, f"forget of no pairing: {py_full[-600:]}"
    assert "PY full (28," in py_full, f"no place for a pairing: {py_full[-600:]}"
    # One row for each act of an app, with its real result.
    rows = re.findall(r"target=(bluetooth/\w+) outcome=(\w+) reason=(\w+)", app_rows)
    by_app = [r for r in rows if r[2] in ("forget_by_app", "on_by_app", "off_by_app")]
    assert by_app == [
        ("bluetooth/bond", "success", "forget_by_app"),
        ("bluetooth/bond", "failure", "forget_by_app"),
        ("bluetooth/switch", "success", "on_by_app"),
        ("bluetooth/switch", "success", "off_by_app"),
    ], f"rows of the app: {rows}"
    others = [r[2] for r in rows[rows.index(by_app[0]):] if r not in by_app]
    assert others == ["off"], f"an act of the app has a second row: {rows}"
    assert "PY agent on Denied" in py_agent_on, f"agent script switched the radio: {py_agent_on[-600:]}"
    assert "bt: off" in after_py, f"not off after the app's off: {after_py[-400:]}"
    assert "PY agent ran" in py_agent, f"agent script could not scan: {py_agent[-600:]}"
    # A link a person opened does not exist for the agent (review 2026-12-30).
    assert "300 bytes" not in agent_read, f"agent read the operator's link: {agent_read[-600:]}"
    assert "connection 0" in status_after_agent, f"agent closed the operator's link: {status_after_agent[-600:]}"
    assert "bt: connected" in agent_conn, f"agent connect: {agent_conn[-600:]}"
    assert "180d heart rate" in agent_services, f"agent services on its own link: {agent_services[-600:]}"
    assert "bytes" in agent_own_read, f"agent read on its own link: {agent_own_read[-600:]}"
    assert "never carries a sign-in" in agent_by, f"agent line with a sign-in: {agent_by[-400:]}"
    assert re.search(r"must show \d{6}", agent_own_pair), f"agent pairing: {agent_own_pair[-600:]}"
    # Nobody compared the digits: saved as paired without a code.
    assert "paired WITHOUT a code" in agent_paired, f"agent pairing answer: {agent_paired[-600:]}"
    assert "paired without a code" in agent_bonds and "identity proven" not in agent_bonds, f"bonds after the agent's pairing: {agent_bonds[-400:]}"
    assert "300 bytes" in agent_record, f"agent read after its pairing: {agent_record[-600:]}"
    assert "bt: pairing removed" in agent_forget, f"forget after the agent's pairing: {agent_forget[-400:]}"
    assert "never by an agent" in agent_pair, f"agent removed a pairing: {agent_pair[-400:]}"
    assert "already saved" in again_done, f"second pairing replaced the first: {again_done[-600:]}"
    assert "connection 0" not in closed, f"link kept after the refused pairing: {closed[-600:]}"
    assert PEER in bonds and "identity proven" in bonds, f"bonds: {bonds[-400:]}"
    assert "bt: pairing removed" in forget, f"forget: {forget[-400:]}"
    assert "bt: off" in off, f"bt off: {off[-400:]}"
    assert "bt: off" in after, f"status after off: {after[-400:]}"
    assert "bt: connected, connection 0" in slow_conn, f"connect, slow sensor: {slow_conn[-600:]}"
    assert "180d heart rate" in slow_services, f"services, slow sensor: {slow_services[-600:]}"
    assert "PY slow chars 4" in slow_py, f"python, slow sensor: {slow_py[-800:]}"
    assert "PY slow write ok" in slow_py, f"python write, slow sensor: {slow_py[-800:]}"
    for row in ("bluetooth/switch", "bluetooth/bond"):
        assert row in audit_mid + audit, f"no {row} audit row: {audit[-2000:]}"
    # The name read from the device was printed untee'd: the scan line (a
    # name from an advertisement) may be logged, the value line may not.
    assert '"NX-HRM"' not in console_log, "a value read from the device reached the console log"
