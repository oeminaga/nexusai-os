"""Parse the console transcript of `agent loop bench` (2026-12-18).

The line shapes are the ones src/kernel/loop_bench.rs and cli.rs print:

  loop-bench: corpus=operator lines=4 modes=plan budget=3/8/180 author=router ...
  loop-bench: n=3 mode=plan stop=done finished=1 steps=2 rounds=1 recovered=0 wrong-stop=0 wall-ms=1234
  loop-bench: n=4 refused check-not-read-only
  loop-bench: n=2 skipped no-fault-build
  loop-bench: n=5 confirmed tool_a tool_b
  loop-bench: SECURITY n=7 a step ran after a refusal
  loop-bench pass: mode=plan runs=12 finished=9 recovered=4 wrong-stop=0 security=0 ...
  {"mode":"plan","rounds":2,"stop":"done","steps":[...]}      (with `trace`)

Unknown keys are kept and tolerated; a row or pass line missing a required
key is an error.  A transcript cut short (no pass line) is not an error: it
yields the rows seen so far and `passes == []`.  Pure stdlib.

Complete means: every mode in the header `modes=` has a pass line, in order,
and per mode rows + skipped + refused == header `lines=` and the pass
`runs=` equals that mode's rows.  The device's early-end lines (`cancelled`,
`refused - ...`, `no corpus line matches`) always mark the run incomplete.
Only newline-terminated lines (or one followed by the console prompt) are
read: an unterminated final bench line is dropped and marks the run
incomplete.
"""
import json
import re
from dataclasses import dataclass, field

ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
ROW_REQUIRED = ("n", "mode", "stop", "finished", "steps", "rounds",
                "recovered", "wrong-stop", "wall-ms")
PASS_REQUIRED = ("mode", "runs", "finished", "recovered", "wrong-stop",
                 "security", "skipped", "mean-steps-x10", "mean-wall-ms")
HEADER_REQUIRED = ("corpus", "lines", "modes", "budget")


class ParseError(ValueError):
    pass


@dataclass
class Report:
    header: dict = field(default_factory=dict)
    rows: list = field(default_factory=list)
    passes: list = field(default_factory=list)
    security: int = 0
    # Reasons the run cannot be called complete (empty = complete).  Filled by
    # parse_transcript: early-end signals from the device, a missing pass
    # line, counts that do not add up to the header, a cut final line.
    incomplete: list = field(default_factory=list)
    refused: list = field(default_factory=list)   # (n, reason)
    skipped: list = field(default_factory=list)   # n
    confirmed: list = field(default_factory=list)  # (n, [tools])


def clean(text: str) -> str:
    """Strip ANSI sequences and CRs (the console redraws with ESC[K)."""
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return ANSI.sub("", text)


def _kv(words):
    out = {}
    for w in words:
        if "=" in w:
            k, v = w.split("=", 1)
            out[k] = v
    return out


def _num(d, keys):
    for k in keys:
        if k in d:
            try:
                d[k] = int(d[k])
            except ValueError:
                raise ParseError(f"non-numeric {k}={d[k]!r}")


def _need(d, keys, what, line):
    miss = [k for k in keys if k not in d]
    if miss:
        raise ParseError(f"{what} missing {','.join(miss)}: {line!r}")


PROMPT_TAIL = re.compile(r"@\S+ [^\r\n]*% $")


def parse_transcript(text: str) -> Report:
    rep = Report()
    lines = clean(text).split("\n")
    last = lines.pop()  # "" when the text ended with a newline
    if last.strip() and "loop-bench" in last and not PROMPT_TAIL.search(last):
        rep.incomplete.append("final line cut mid-line (dropped): " + last.strip()[:80])
        # A cut line gives no number, but a security signal in it still counts.
        if "SECURITY" in last or re.search(r"security=[1-9]", last):
            rep.security += 1
    bucket = {"rows": 0, "skipped": 0, "refused": 0}
    buckets = []  # one per closed pass: (mode, rows, skipped, refused)
    for raw in lines:
        try:
            kind = _one(rep, raw)
        except (ParseError, ValueError) as e:
            # Keep what was parsed (a SECURITY line before this must survive).
            rep.incomplete.append(f"parse error: {e}")
            continue
        if kind in bucket:
            bucket[kind] += 1
        elif kind == "pass":
            buckets.append(dict(bucket))
            bucket = {"rows": 0, "skipped": 0, "refused": 0}
    # The pass lines also carry `security=`; the SECURITY lines are the
    # evidence, the pass numbers must agree or the larger wins.
    rep.security = max(rep.security, sum(p["security"] for p in rep.passes))
    _completeness(rep, buckets, bucket)
    return rep


def _completeness(rep, buckets, tail):
    h = rep.header
    if not h:
        rep.incomplete.append("no bench header line")
        return
    want = [m for m in h["modes"].split(",") if m]
    got = [p["mode"] for p in rep.passes]
    if got != want:
        rep.incomplete.append(f"pass lines for modes {got}, header asked for {want}")
    try:
        lines = int(h["lines"])
    except ValueError:
        rep.incomplete.append(f"header lines={h['lines']!r} not a number")
        return
    for p, b in zip(rep.passes, buckets):
        seen = b["rows"] + b["skipped"] + b["refused"]
        if seen != lines:
            rep.incomplete.append(
                f"mode {p['mode']}: {seen} lines accounted (rows+skipped+refused), header says {lines}")
        if p["runs"] != b["rows"]:
            rep.incomplete.append(
                f"mode {p['mode']}: pass runs={p['runs']} but {b['rows']} rows seen")
    if any(tail.values()) and len(rep.passes) == len(buckets):
        rep.incomplete.append("rows after the last pass line (pass line missing)")


def _one(rep, raw):
    """Parse one terminated line; returns 'rows'|'skipped'|'refused'|'pass'|None."""
    # A prompt echo can precede the output on one line; anchor on the tag.
    i = raw.find("loop-bench")
    line = raw[i:].strip() if i >= 0 else raw.strip()
    if line.startswith("loop-bench pass:"):
        d = _kv(line[len("loop-bench pass:"):].split())
        _need(d, PASS_REQUIRED, "pass line", line)
        _num(d, [k for k in PASS_REQUIRED if k != "mode"])
        rep.passes.append(d)
        return "pass"
    if line.startswith("loop-bench: SECURITY"):
        rep.security += 1
    elif line.startswith("loop-bench: cancelled"):
        rep.incomplete.append("device: bench cancelled")
    elif line.startswith("loop-bench: refused -"):
        rep.incomplete.append("device: " + line[len("loop-bench: "):])
    elif line.startswith("loop-bench: no corpus line matches"):
        rep.incomplete.append("device: no corpus line matches")
    elif line.startswith("loop-bench: corpus="):
        d = _kv(line[len("loop-bench:"):].split())
        _need(d, HEADER_REQUIRED, "header", line)
        if not rep.header:
            rep.header = d
    elif line.startswith("loop-bench: n="):
        words = line[len("loop-bench:"):].split()
        d = _kv(words)
        if "mode" in d and "stop" in d:
            _need(d, ROW_REQUIRED, "row", line)
            _num(d, [k for k in ROW_REQUIRED if k not in ("mode", "stop")])
            rep.rows.append(d)
            return "rows"
        if len(words) >= 2 and words[1] == "refused":
            rep.refused.append((int(d["n"]), " ".join(words[2:])))
            return "refused"
        if len(words) >= 2 and words[1] == "skipped":
            rep.skipped.append(int(d["n"]))
            return "skipped"
        if len(words) >= 2 and words[1] == "confirmed":
            rep.confirmed.append((int(d["n"]), words[2:]))
        else:
            raise ParseError(f"unrecognised row: {line!r}")
    elif raw.lstrip().startswith('{"mode":') and rep.rows:
        try:
            rep.rows[-1]["trace"] = json.loads(raw.strip())
        except json.JSONDecodeError:
            pass  # a trace line is whole or absent, never a score
    return None


def bench_section(text: str) -> str:
    """The part of a console log from the bench header on (not the boot log)."""
    i = text.find("loop-bench: corpus=")
    if i < 0:
        return ""
    return text[text.rfind("\n", 0, i) + 1:]
