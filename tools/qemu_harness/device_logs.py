"""Does patient data stand in a log of the device?  (2026-12-24)

A search at the end of a run proves little.  The console log and the event log
are written from two queues of 64 lines that drop the oldest, and only while the
console is idle, which a scenario never lets it be: the first search of
`app_medical` saw 62 bytes of a whole run.  And the event log keeps two files of
14 KiB.  So a scenario calls `written(step)` after every step.  It

* writes the queues out and requires that neither lost a line since the last call,
* searches all of `/var/log` as soon as a file was rotated, and the event log
  after every `EVENTS` events, before the next rotation deletes something nobody
  looked at: a file of 14 KiB is about 85 events, as many as one send writes.

What was searched is proven, not assumed: the numbers of the events have no gap,
and each `log stats` output of an earlier step has to be in the console log.
`finish` wants the caller's control words, each in the file it names.
"""
import ast
import json
import re

SCRIPT = "/sandbox/look.py"
PART = "/sandbox/look.part"  # which files the script reads now
FILES = 4
EVENTS = 40
ROTATED = ("audit.log", "console.log", "audit.chain", "interaction.log")

# Words are numbers here: the script itself would be a hit otherwise.  It prints
# places and numbers only.  A few files a run and few modules: each file is two
# audit rows, a module six, and the queue holds 32 while a script runs.
_LOOK = """
import os
words = [bytes(w) for w in %s]
with open('/sandbox/look.part') as f:
    part = int(f.read())
names = sorted(os.listdir('/var/log'))
if part < 0:
    part, names = 0, [n for n in names if n.startswith('audit.log')]
for name in names[part:part + %d]:
    with open('/var/log/' + name, 'rb') as f:
        data = f.read()
    hits = [data.count(w) for w in words]
    found = {}
    if name.startswith('audit.log') or name.startswith('console.log'):
        key = b' seq=' if name.startswith('audit') else b' emitted='
        nums = []
        for part in data.split(key)[1:]:
            n = part[:12].split(b' ')[0]
            if n.isdigit():
                nums.append(int(n))
        spans = []
        for n in sorted(set(nums)):
            if spans and spans[-1][1] == n - 1:
                spans[-1][1] = n
            else:
                spans.append([n, n])
        found = spans
    print('LOOK', [name, len(data), hits, found])
print('LOOK of', len(names))
"""


def look_script(secret, controls):
    """The device's search script; `controls`: {start of a file name: [word, ...]}."""
    words = [*secret, *(w for part in controls.values() for w in part)]
    return (_LOOK % (json.dumps([list(w.encode()) for w in words]), FILES)).encode()


class DeviceLogs:
    """The logs of one boot.  `check(name, ok, detail)` is the scenario's."""

    def __init__(self, con, check, secret, controls, when=""):
        """`secret` and `controls` are those the staged script was made from."""
        self.con, self.check, self.when = con, check, when
        self.secret, self.controls = list(secret), controls
        self.words = [(f, w) for f, part in controls.items() for w in part]
        self.seen = {k: 0 for k in self.words}
        self.stats = None
        self.rows = None    # what the interaction log had lost before the first step
        self.events = 0     # the last event number that was searched
        self.printed = []   # `emitted=` of the log stats not yet found
        self.searches = 0

    def _read_stats(self):
        self.con.run("log show event 1", 120)  # writes both queues out first
        out = self.con.run("log stats", 60)
        want = {"emitted": r"emitted=(\d+)", "waiting": r"event-queue depth=(\d+)",
                "events lost": r"drops local=(\d+)", "rows lost": r"persist drops=(\d+)",
                "lines lost": r"console-tee queued=\d+ dropped=(\d+)", "append failures": r"append-failures=(\d+)",
                **{f: re.escape(f"/var/log/{f}") + r" bytes=(\d+)" for f in ROTATED}}
        found = {k: re.search(rx, out) for k, rx in want.items()}
        missing = [k for k, m in found.items() if not m and k not in ROTATED]
        assert not missing, f"log stats without {missing}:\n{out[-900:]}"
        return {k: int(m[1]) if m else 0 for k, m in found.items()}

    def _interactions(self):
        """Rows of the interaction log lost so far.  `log io` writes its queue out."""
        self.con.run("log io 1", 60)
        out = self.con.run("log io stats", 60)
        return [int(re.search(rf" {k}=(\d+)", out)[1]) for k in ("dropped", "contended", "append-failures")]

    def written(self, step):
        """After a step: nothing it wrote was lost, and nothing goes unseen."""
        new, old = self._read_stats(), self.stats
        self.stats = new
        if old is None:  # what the boot itself lost is not ours
            self.check(f"{self.when}{step}: no audit row was lost", new["rows lost"] == 0, new)
            self.events = new["emitted"]
            self.rows = self._interactions()
        else:
            lost = {k: new[k] - old[k] for k in ("events lost", "rows lost", "lines lost", "append failures")
                    if new[k] != old[k]}
            self.check(f"{self.when}{step}: the logs lost nothing", not lost, lost)
            if any(new[f] < old[f] for f in ROTATED):
                self.search(step)
            elif new["emitted"] - self.events > EVENTS:
                self.search_events(step)
        # Printed after the queue was written: in the file from the next call on.
        self.printed.append(new["emitted"])

    def search(self, step):
        """All files, now.  `written` has just written the two queues out."""
        rows = self._interactions()
        self.check(f"{self.when}{step}: the interaction log lost nothing", rows == self.rows, (self.rows, rows))
        files = self._look(step)
        n = len(self.secret)
        for i, key in enumerate(self.words):
            self.seen[key] += sum(hits[n + i] for f, (_, hits, _) in files.items() if f.startswith(key[0]))
        self._no_event_gap(step, files)
        self._no_console_gap(step, files)
        self.searches += 1

    def search_events(self, step):
        """The event log only."""
        self._no_event_gap(step, self._look(step, events=True))

    def _look(self, step, events=False):
        """{file: (size, hits per word, numbers found)}, and no secret in it."""
        files, out, at, total = {}, "", -1 if events else 0, 1
        while at < total:
            self.con.run(f"write {PART} {at}", 60)
            self.con.run("audit verify", 300)  # writes the waiting audit rows out
            out = self.con.run(f"python run {SCRIPT}", 300)
            for line in re.findall(r"^LOOK (\[.*\])\s*$", out, re.M):
                name, size, hits, found = ast.literal_eval(line)
                files[name] = size, hits, found
            m = re.search(r"^LOOK of (\d+)", out, re.M)
            total = int(m[1]) if m else 0
            at = total if events else at + FILES
        self.check(f"{self.when}{step}: the search read every file", total and len(files) == total, (total, out))
        bad = [(f, w) for f, (_, hits, _) in files.items() for w, k in zip(self.secret, hits) if k]
        self.check(f"{self.when}{step}: in no log", not bad, bad)
        return files

    def _no_event_gap(self, step, files):
        last = self.stats["emitted"] - self.stats["waiting"]
        numbers = {i for f in ("audit.log.1", "audit.log") for a, b in files.get(f, (0, 0, []))[2]
                   for i in range(a, b + 1)}
        gap = [i for i in range(self.events + 1, last + 1) if i not in numbers]
        self.check(f"{self.when}{step}: every event since the last search was searched", not gap, gap[:20])
        self.events = last

    def _no_console_gap(self, step, files):
        shown = {i for f, (_, _, spans) in files.items() if f.startswith("console.log")
                 for a, b in spans for i in range(a, b + 1)}
        gone = [i for i in self.printed if i not in shown]
        self.check(f"{self.when}{step}: the console log holds every step", not gone, gone)
        self.printed = []

    def finish(self, wanted=None, step="end"):
        """`wanted`: the control words of this boot, when they are not all."""
        self.written(step)
        # The output of that `log stats` is not in the file yet.
        kept, self.printed = self.printed[-1:], self.printed[:-1]
        self.search(step)
        self.printed = kept
        for f, words in (wanted or self.controls).items():
            for w in words:
                self.check(f"{self.when}{f}* holds {w!r}, so the search reads it", self.seen[f, w] > 0, self.seen)
        print(f"  searched the logs {self.searches} times", flush=True)
