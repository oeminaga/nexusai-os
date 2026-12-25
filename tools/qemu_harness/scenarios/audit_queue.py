"""test-audit-queue: the audit trail keeps every row of a busy script
(2026-12-24, UCF LOG-003, SBX-001).

A script asks 200 times for what it may not have, of two kinds, and reads a
file 60 times in between.  Before the fix the queue to the medium held 32 rows:
most of these were lost and the saved chain showed a break.  Now the refusals
are the first rows and counts, every read has a row, and `audit verify` finds the
chain whole, also after a restart.

Then a script reads every file of /var/log several times, while its own rows
make one of them longer (OSError 5 in the first version).

Then the question of a held plan: what the agent runs under a capture parks
none, and the operator's own, cut off by `| head -n 1`, is withdrawn, so their
next `yes` runs nothing they were not shown.

Then the name of a file: a person exports a record under a made-up name, also in
a pipe and with a slip in the command, and no file in /var/log holds it, before
and after a restart.

Needs a `fault-injection` build with a file system key that outlives a boot.
"""
import ast
import json
import os
import re
import tempfile
import zlib

from harness import QemuConsole, qemu_virt_argv
from stage_file import stage

SLOW = 300
REFUSED, READS = 100, 60
NOTE = "/sandbox/loop/note.txt"
KINDS = ("fs_write_precheck", "fs_remove")
# As in audit.rs: what a lost row leaves in its place.
LOST = "audit/rows-lost"
# As in refusals.rs: how many different targets have a row, and the name of the
# number of those that have none.
TARGETS, MORE_TARGETS = 32, "refused/targets-without-a-row"

LOOP = f"""
import os
no = [0, 0]
read = 0
for i in range({REFUSED}):
    try:
        open('/etc/no%d' % i, 'w')
    except OSError:
        no[0] += 1
    try:
        os.remove('/etc/no%d' % i)
    except OSError:
        no[1] += 1
    if i < {READS}:
        with open('{NOTE}') as f:
            read += len(f.read())
print('LOOP', no, read)
"""

# The rows of both files as {name, result, hash: how many}.  The layout is that
# of audit_record.rs.
ROWS = f"""
import os
rows = {{}}
for name in ('audit.chain.prev', 'audit.chain'):
    if name not in os.listdir('/var/log'):
        continue
    with open('/var/log/' + name, 'rb') as f:
        data = f.read()
    at = 0
    while at + 2 <= len(data):
        n = data[at] + 256 * data[at + 1]
        r = data[at + 2:at + 2 + n]
        at += 2 + n
        key = (r[56:].decode(), r[9], r[10] + 256 * (r[11] + 256 * (r[12] + 256 * r[13])))
        rows[key] = rows.get(key, 0) + 1
names = {KINDS!r}
for key in rows:
    if key[0] in ('{LOST}', '{MORE_TARGETS}') or key[0] in names or key[0][:-6] in names or key[0] == 'fs_read_file':
        print('ROW', [key[0], key[1], key[2], rows[key]])
print('ROW end')
"""

# Made-up names of files: plain, in a pipe, behind a mistyped verb.  Words are numbers in the search script, which would
# be a hit otherwise; it prints counts only.
NAMES = NAME, PIPED, SLIP = "tanaka_miller_7", "sato_weber_8", "brandt_osei_9"
CONTROLS = {"audit.log": "medical.record.export", "console.log": "vitals: record exported"}
LOOK = """
import os
words = [bytes(w) for w in %s]
for name in sorted(os.listdir('/var/log')):
    try:
        with open('/var/log/' + name, 'rb') as f:
            data = f.read()
    except OSError:
        print('LOOK', [name, -1, []])
        continue
    print('LOOK', [name, len(data), [data.count(w) for w in words]])
print('LOOK end')
""" % json.dumps([list(w.encode()) for w in (*NAMES, *CONTROLS.values())])
SHA = r"[0-9a-f]{64}"

# Each call writes a row, and every 16th row makes audit.chain longer: at any of
# the calls, also between the size of a file and its bytes.
ROUNDS = 8
LOGS = f"""
import os, _os
n = 0
for i in range({ROUNDS}):
    for name in os.listdir('/var/log'):
        path = '/var/log/' + name
        if os.stat(path)[0] == 0x4000:
            continue
        try:
            with open(path, 'rb') as f:
                f.read()
            if name == 'audit.log':
                _os.read_text(path)
            n += 1
        except OSError as e:
            print('LOGS failed', i, name, e)
print('LOGS end', n)
"""


def _no_name_in_the_logs(con, when, controls=True):
    con.run("log show event 1", 120)  # writes the queues out
    con.run("log stats", 60)
    out = con.run("python run /sandbox/look.py", SLOW)
    assert "LOOK end" in out, f"{when}: {out[-900:]}"
    files = [ast.literal_eval(x) for x in re.findall(r"^LOOK (\[.*\])\s*$", out, re.M)]
    for name, size, hits in files:
        # -1 is a folder.
        assert size < 0 or not any(hits[:len(NAMES)]), f"{when}: {name} holds the name of a file: {hits}"
    for i, start in enumerate(CONTROLS, len(NAMES)):
        n = sum(hits[i] for name, size, hits in files if size >= 0 and name.startswith(start))
        assert n or not controls, f"{when}: the export stands not in {start}: {files}"


FILES = ("audit.chain", "audit.chain.prev", "audit.seed", "audit.format")
TRY = f"""
import os, _os
def no(what, f):
    try:
        f()
        print('TRY open', what)
    except OSError:
        pass
for name in {FILES!r}:
    p = '/var/log/' + name
    no('w ' + name, lambda: open(p, 'w'))
    no('a ' + name, lambda: open(p, 'a'))
    no('text ' + name, lambda: _os.write_text(p, 'x'))
    no('remove ' + name, lambda: os.remove(p))
    no('from ' + name, lambda: os.rename(p, '/var/x'))
    no('to ' + name, lambda: os.rename('/sandbox/rows.py', p))
    no('mkdir ' + name, lambda: os.mkdir(p))
    no('below ' + name, lambda: os.mkdir(p + '/x'))
no('folder', lambda: os.rename('/var/log', '/var/log2'))
print('TRY read', len(open('/var/log/audit.chain', 'rb').read()) > 0)
"""


def _only_the_system_writes_it(con):
    con.run("fs acl set rw /var/log/audit.chain", 60)
    for name in FILES:
        path = "/var/log/" + name
        for line in (f"write {path} x", f"append {path} x", f"writehex {path} 00", f"appendhex {path} 00",
                     f"rm {path}", f"mv {path} /var/x", f"mv {NOTE} {path}", f"cp {NOTE} {path}",
                     f"mkdir {path}", f"mkdir {path}/x", f"rmdir {path}", f"grpc call 10.0.2.2:1 /a.b/C - {path}"):
            out = con.run(line, 60)
            assert "denied by write policy" in out, f"{line}: {out[-300:]}"
    for line in ("mv /var/log /var/log2", "rm /var/log"):
        assert "denied by write policy" in con.run(line, 60), line
    out = con.run("fs acl check /var/log/audit.chain", 60)
    assert "read allowed, write denied" in out, out[-300:]
    out = con.run("python run /sandbox/try.py", SLOW)
    assert "TRY open" not in out and "TRY read True" in out, out[-900:]
    con.run("fs acl remove /var/log/audit.chain", 60)
    # Files that hold secrets are not read by a copy either.
    key = "/etc/agentic/users.db"
    for line in (f"cp {key} /var/x", f"head {key}", f"tail {key}", f"wc {key}",
                 f"llm prompt set synthesis.gate --from-file {key}", f"grpc call 10.0.2.2:1 /a.b/C {key}"):
        out = con.run(line, 60)
        assert "denied by ACL" in out, f"{line}: {out[-300:]}"
    # The other logs stay as they were.
    con.run("write /var/log/notes.txt mine", 60)
    assert "mine" in con.run("cat /var/log/notes.txt", 60)


def _record_name(con):
    con.run("vitals sim start normal", SLOW)
    out = con.run(f"vitals export {NAME}", 120)
    assert f"vitals: exported /var/medical/records/{NAME}.txt" in out, out[-900:]
    out = con.run(f"vitals export {NAME}", 120)
    assert "already exists" in out, out[-900:]
    out = con.run(f"vitals export {PIPED} | head", 120)
    # A pipe gets the folder, never the name the person chose.
    assert "vitals: record exported to /var/medical/records" in out and PIPED not in out, out[-900:]
    con.run(f"vitls export {SLIP}", SLOW)
    con.run("uname", 60)  # an open question of the console ends here
    rows = re.findall(r"action=medical.record.export target=(\S+) outcome=(\S+) reason=(\S+)",
                      con.run("log show event 60", 120))
    assert any(re.fullmatch(r"/var/medical/records:size:\d+", t) and o == "success" and re.fullmatch(SHA, r)
               for t, o, r in rows), rows
    assert ("/var/medical/records", "failure", "exists") in rows, rows
    out = con.run("history", 60)
    assert not any(n in out for n in NAMES), out[-900:]
    _no_name_in_the_logs(con, "boot 1")


def _saved(con, when):
    """{(name, result, hash): count} of the chain on the medium, which is whole."""
    out = con.run("audit verify", SLOW)
    assert "audit: in-memory chain OK" in out and "audit: persisted chain OK" in out, f"{when}: {out[-900:]}"
    assert re.search(r"persist drops=0 ", con.run("log stats", 60)), f"{when}: rows were lost"
    out = con.run("python run /sandbox/rows.py", SLOW)
    assert "ROW end" in out, f"{when}: {out[-900:]}"
    found = [ast.literal_eval(x) for x in re.findall(r"^ROW (\[.*\])\s*$", out, re.M)]
    return {(name, result, crc): n for name, result, crc, n in found}


def _check_loop(rows, when):
    assert not [k for k in rows if k[0] == LOST], f"{when}: {rows}"
    reads = rows.get(("fs_read_file", 0, zlib.crc32(NOTE.encode())), 0)
    assert reads == READS, f"{when}: {reads} of {READS} reads have a row"
    for kind in KINDS:
        single = sum(n for (name, result, _), n in rows.items() if (name, result) == (kind, 2))
        # Its number stands where a row has its hash.
        counts = sum(crc * n for (name, _, crc), n in rows.items() if name == kind + "-again")
        assert single + counts == REFUSED, f"{when}: {kind}: {single} rows and {counts} counted of {REFUSED}"
        # The first different paths have a row of their own, then one a minute.
        assert TARGETS <= single <= TARGETS + 5 and counts, f"{when}: {kind} is not counted: {single} rows"
    assert [k for k in rows if k[0] == MORE_TARGETS and k[2]], f"{when}: nothing says that more paths were asked for"


def _held_plan(con):
    """Without a model only the world model asks: for a tool that says it
    cannot be undone.  `uname` shows whether the plan ran."""
    con.run("agent autonomy full", 60)
    con.run("agent plan-synthesis off", 60)
    con.run("agent tool add zz_danger " + json.dumps({
        "name": "zz_danger", "description": "Danger yak operation", "cli_template": "uname",
        "tier": "advisory", "examples": ["danger yak operation"], "irreversible": True},
        separators=(",", ":")), 60)
    plain, asks = "agent world run danger yak operation", "world: type yes to run this plan"
    ask = plain + " | tail -n 20"
    out = con.run("fault as-agent " + ask, SLOW)
    assert "world: not run: this plan needs a yes, only the operator can give it" in out, out[-900:]
    assert asks not in out, out[-900:]
    out = con.run("yes", SLOW)
    assert "NexusAI-OS" not in out, f"a plan nobody was shown ran: {out[-900:]}"
    # Their own with the question cut off.
    for cut in (" | head -n 1", " | grep zz_danger", " | wc -l"):
        out = con.run(plain + cut, SLOW)
        assert "console: not run: this output had a question for you" in out, out[-900:]
        out = con.run("yes", SLOW)
        assert "NexusAI-OS" not in out, f"{cut}: a plan whose question was cut off ran: {out[-900:]}"
    # The operator's own request in a pipe: they read the question there.
    out = con.run(ask, SLOW)
    assert "step 1 zz_danger: irreversible" in out and asks in out and "world: not run" not in out, out[-900:]
    out = con.run("yes", SLOW)
    assert "NexusAI-OS" in out, f"the confirmed plan did not run: {out[-900:]}"
    con.run("agent tool rm zz_danger", 60)
    con.run("agent autonomy advisory", 60)


def run(kernel, log, cpu_args):
    disk = os.path.join(tempfile.mkdtemp(prefix="audit-queue-"), "disk.img")
    with open(disk, "wb") as fh:
        fh.truncate(128 * 1024 * 1024)
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0", "-device", "virtio-blk-pci,drive=vdisk0"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        con.run("console notices off", 60)
        con.run("mkdir /sandbox", 30)
        con.run("mkdir /sandbox/loop", 30)
        stage(con, "/sandbox/loop/main.py", LOOP.encode())
        stage(con, "/sandbox/rows.py", ROWS.encode())
        con.run(f"write {NOTE} twelve bytes", 30)
        out = con.run("app run loop", SLOW)
        assert re.search(rf"^LOOP \[{REFUSED}, {REFUSED}\] [1-9]", out, re.M), out[-900:]
        _check_loop(_saved(con, "boot 1"), "boot 1")
        stage(con, "/sandbox/logs.py", LOGS.encode())
        out = con.run("python run /sandbox/logs.py", SLOW)
        done = re.search(r"^LOGS end (\d+)", out, re.M)
        assert "LOGS failed" not in out and done and int(done[1]) >= 4 * ROUNDS, out[-900:]
        _held_plan(con)
        stage(con, "/sandbox/look.py", LOOK.encode())
        _record_name(con)
    with QemuConsole(argv, log + ".boot2") as con:
        con.boot(timeout=300)
        con.run("console notices off", 60)
        _check_loop(_saved(con, "boot 2"), "boot 2")
        # The event log is small: the row itself may have gone by now.
        _no_name_in_the_logs(con, "boot 2", controls=False)
        # Last: refused attempts would be in the counts above.
        stage(con, "/sandbox/try.py", TRY.encode())
        _only_the_system_writes_it(con)
        _saved(con, "after the attempts")
