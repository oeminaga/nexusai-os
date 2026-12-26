#!/usr/bin/env python3
"""A model of how the OS behaves with medical devices, from logged rows.

Reads the `D1` rows a device wrote under `agent world devices on`
(src/kernel/world_device.rs), from saved console output of
`agent world devices export` or a copy of /var/log/world_devices.log.

    python3 tools/device_model.py build  <log>... --out model.json
    python3 tools/device_model.py report model.json
    python3 tools/device_model.py check  model.json <new log>...

The model is counts, nothing trained:
  * per state fact: how often each value was followed by each other value, and
    how long it lasted before that;
  * per set of peers and sensor states: the longest service pause, the heap in
    use and the items received per minute.

`check` lists what a new log shows that the model never saw, and pauses far
above the model's.  It exits 1 when it found something.  A model says nothing
about a state it has few rows for: such lines are marked `few`.  It is for
engineers; nothing on the device reads it, and it is not about patients.
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import defaultdict

VERSION = 1
# Fewer changes / rows than this and a figure is marked, never relied on.
MIN_N = 20
# The facts that say what is connected; the OS figures are kept per
# combination of these.
CONTEXT = ("sensor.state", "safety.link", "camera.open", "os.foreground")


def parse_row(line: str) -> dict:
    head, _, body = line.partition(" |")
    parts = head.split()
    if len(parts) != 3 or parts[0] != "D1":
        raise ValueError("not a D1 row")
    row = dict(p.split("=", 1) for p in parts[1:])
    if row["ev"] not in ("start", "change", "beat"):
        raise ValueError("unknown event")
    facts = dict(t.split("=", 1) for t in body.split())
    if not facts:
        raise ValueError("no facts")
    return {"ms": int(row["ms"]), "ev": row["ev"], "facts": facts}


def read_sequences(paths: list[str]) -> tuple[list[list[dict]], int]:
    """Rows split at `start`, at a clock that went back and at a file's end."""
    seqs: list[list[dict]] = []
    bad = 0
    for path in paths:
        cur: list[dict] = []
        with open(path, encoding="utf-8", errors="replace") as fh:
            for line in fh:
                at = line.find("D1 ms=")
                if at < 0:
                    continue
                try:
                    row = parse_row(line[at:].strip())
                except ValueError:
                    bad += 1
                    # The state across a damaged row is not known.
                    if cur:
                        seqs.append(cur)
                    cur = []
                    continue
                if cur and (row["ev"] == "start" or row["ms"] < cur[-1]["ms"]):
                    seqs.append(cur)
                    cur = []
                cur.append(row)
        if cur:
            seqs.append(cur)
    return seqs, bad


def is_state(value: str) -> bool:
    return not value.isdigit()


def context(facts: dict) -> str:
    keys = [k for k in facts if k in CONTEXT or (k.startswith("peer(") and k.endswith(".state"))]
    return " ".join(f"{k}={facts[k]}" for k in sorted(keys))


def pct(values: list, p: float):
    s = sorted(values)
    return s[min(len(s) - 1, int(p * len(s)))]


def summarise(seqs: list[list[dict]]) -> dict:
    trans: dict = defaultdict(list)  # (fact, from, to) -> durations
    ctx: dict = defaultdict(lambda: {"gap": [], "heap": [], "ms": 0, "items": 0})
    for seq in seqs:
        # When the value began; None = it was already there at the first row,
        # so how long it lasted is not known.
        since: dict = {}
        for prev, row in zip([None] + seq, seq):
            f = row["facts"]
            if prev is None:
                since = {k: None for k in f}
                continue
            for k, val in f.items():
                old = prev["facts"].get(k)
                if old is None or not is_state(val) or old == val:
                    continue
                if "unknown" not in (old, val):
                    began = since.get(k)
                    trans[(k, old, val)].append(None if began is None else row["ms"] - began)
                since[k] = row["ms"]
            # Figures of the interval belong to the state it was spent in.
            c = ctx[context(prev["facts"])]
            c["gap"].append(int(f.get("os.pump_gap_ms", 0)))
            c["heap"].append(int(f.get("os.heap_used_mb", 0)))
            c["ms"] += row["ms"] - prev["ms"]
            for k, val in f.items():
                if k.endswith(".received"):
                    c["items"] += max(0, int(val) - int(prev["facts"].get(k, val)))
    return {"trans": trans, "ctx": ctx}


def build(seqs: list[list[dict]]) -> dict:
    s = summarise(seqs)
    out_of: dict = defaultdict(int)
    for (k, a, _), d in s["trans"].items():
        out_of[(k, a)] += len(d)
    transitions = []
    for (k, a, b), d in sorted(s["trans"].items()):
        known = [x for x in d if x is not None]
        transitions.append({
            "fact": k, "from": a, "to": b, "n": len(d),
            "share": round(len(d) / out_of[(k, a)], 3),
            "lasted_ms_p50": pct(known, 0.5) if known else None,
            "lasted_ms_p90": pct(known, 0.9) if known else None,
        })
    contexts = [{
        "state": key, "n": len(c["gap"]), "minutes": round(c["ms"] / 60000, 2),
        "gap_ms_p50": pct(c["gap"], 0.5), "gap_ms_max": max(c["gap"]),
        "heap_mb_p50": pct(c["heap"], 0.5), "heap_mb_max": max(c["heap"]),
        "items_per_min": round(c["items"] * 60000 / c["ms"], 2) if c["ms"] else 0.0,
    } for key, c in sorted(s["ctx"].items())]
    return {"version": VERSION, "sequences": len(seqs), "rows": sum(map(len, seqs)),
            "transitions": transitions, "contexts": contexts}


def report(m: dict) -> list[str]:
    few = lambda n: "  few" if n < MIN_N else ""  # noqa: E731
    out = [f"{m['rows']} rows in {m['sequences']} sequence(s)", "", "Changes:"]
    for t in m["transitions"]:
        lasted = "" if t["lasted_ms_p50"] is None else f", after {t['lasted_ms_p50'] / 1000:.0f} s (median)"
        out.append(f"  {t['fact']}: {t['from']} -> {t['to']}  {t['share']:.0%} of {t['from']}, "
                   f"n={t['n']}{lasted}{few(t['n'])}")
    out += ["", "The OS while in a state:"]
    for c in m["contexts"]:
        out.append(f"  {c['state']}")
        out.append(f"    {c['minutes']} min, n={c['n']}, pause p50 {c['gap_ms_p50']} ms max {c['gap_ms_max']} ms, "
                   f"heap max {c['heap_mb_max']} MiB, {c['items_per_min']} items/min{few(c['n'])}")
    return out


def check(m: dict, seqs: list[list[dict]]) -> list[str]:
    new = build(seqs)
    known = {(t["fact"], t["from"], t["to"]) for t in m["transitions"]}
    ctx = {c["state"]: c for c in m["contexts"]}
    out = [f"new change: {t['fact']}: {t['from']} -> {t['to']} (n={t['n']})"
           for t in new["transitions"] if (t["fact"], t["from"], t["to"]) not in known]
    for c in new["contexts"]:
        old = ctx.get(c["state"])
        if old is None:
            out.append(f"new state: {c['state']}")
        elif old["n"] >= MIN_N and c["gap_ms_max"] > 2 * max(old["gap_ms_max"], 50):
            out.append(f"longer pause: {c['gap_ms_max']} ms, model max {old['gap_ms_max']} ms, in {c['state']}")
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("logs", nargs="+")
    b.add_argument("--out", required=True)
    sub.add_parser("report").add_argument("model")
    c = sub.add_parser("check")
    c.add_argument("model")
    c.add_argument("logs", nargs="+")
    a = ap.parse_args(argv)
    model = None
    if a.cmd != "build":
        with open(a.model, encoding="utf-8") as fh:
            model = json.load(fh)
        if model.get("version") != VERSION:
            print("device_model: unknown model version", file=sys.stderr)
            return 2
    if a.cmd == "report":
        print("\n".join(report(model)))
        return 0
    seqs, bad = read_sequences(a.logs)
    if bad:
        print(f"device_model: {bad} damaged row(s) skipped", file=sys.stderr)
    if not seqs:
        print("device_model: no D1 rows found", file=sys.stderr)
        return 2
    if a.cmd == "build":
        m = build(seqs)
        with open(a.out, "w", encoding="utf-8") as fh:
            json.dump(m, fh, indent=1)
            fh.write("\n")
        print("\n".join(report(m)))
        return 0
    found = check(model, seqs)
    print("\n".join(found) if found else "nothing the model has not seen")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
