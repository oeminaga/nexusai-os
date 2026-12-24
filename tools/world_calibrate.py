#!/usr/bin/env python3
"""Calibrate the agent world model's learned layer v1 (2026-12-02).

Plan Task 8 (docs/superpowers/plans/2026-12-01-agent-world-model.md).  Input:
W1 transition logs (tools/world_corpus/run.py, board exports).  Output:
.agents/nexusai/world/thresholds.json, the shipped prior + threshold the
kernel's world_stats.rs reads.  Nothing about it changes on the device.

Model: a Beta(1,1)-smoothed success rate per tool, p = (ok+1)/(n+2), and per
argument class shrunk towards it, (ok + 2p)/(n+2), plus the tool's median and
p90 duration (the kernel's `Thresholds::estimate` is the same rule).  Only steps that RAN count (2026-12-24): a
refusal by the autonomy tier and a failure a declared precondition had
predicted are the symbolic layer's to say, and counting them here taught the
prior facts about the QEMU corpus ("llm_open never works": it has no model).  The "ask" threshold is chosen with risk
control in the Learn-then-Test style (Angelopoulos et al. 2021; exact
binomial bound): on the
CALIBRATION split, the smallest threshold t such that the upper confidence
bound of the failure rate among steps with p_ok >= t is <= --alpha.  Steps
below t would ask the operator.  t is never under ASK_FLOOR: a step that
fails more often than it works is asked about even where the average allows
it.  (Every threshold above the chosen one passed the scan too, so raising t
keeps the bound.)  The report gives coverage (share acted
without asking), realised risk and the expected calibration error on the
held-out TEST split.  Splits are by episode (file), so no episode leaks.

The plan named MAPIE; the threshold here is one scalar, so the standard
procedure is written out instead of adding a dependency.

    python3 tools/world_calibrate.py .state/world_corpus [--alpha 0.1] [--write]
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import random
import sys
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import world_features  # noqa: E402

ROOT = os.path.abspath(os.path.join(HERE, ".."))
OUT = os.path.join(ROOT, ".agents", "nexusai", "world", "thresholds.json")
MIN_N = 10  # below this a tool reports "insufficient data" on the device
ASK_FLOOR = 0.5
GRID = [x / 100 for x in range(90, 49, -5)]


def ran(rows: list[dict]) -> list[dict]:
    return [r for r in rows if r["out"] in ("ok", "fail") and is_evidence(r)]


def is_evidence(r: dict) -> bool:
    """A typed `agent workflow run` only queues a job; a plan step runs it
    (kernel: world_stats::is_evidence)."""
    return r.get("src") == "plan" or not r["tool"].startswith("agent_workflow_")


def episodes(paths: list[str]) -> list[list[dict]]:
    eps = []
    for p in paths:
        files = sorted(glob.glob(os.path.join(p, "*.w1"))) if os.path.isdir(p) else [p]
        for f in files:
            rows = [world_features.parse_row(l) for l in open(f) if l.startswith("W1 ")]
            if rows:
                eps.append(rows)
    return eps


def fit(rows: list[dict]) -> dict[str, dict]:
    stats: dict[str, dict] = defaultdict(lambda: {"ok": 0, "n": 0, "durs": [], "args": {}})
    for r in rows:
        s = stats[r["tool"]]
        s["n"] += 1
        s["ok"] += r["out"] == "ok"
        s["durs"].append(r["dur"])
        c = s["args"].setdefault(r["arg"], {"ok": 0, "n": 0})
        c["n"] += 1
        c["ok"] += r["out"] == "ok"
    out = {}
    for tool, s in stats.items():
        d = sorted(s["durs"])
        out[tool] = {
            "ok": s["ok"],
            "n": s["n"],
            "dur_p50_ms": d[len(d) // 2],
            "dur_p90_ms": d[min(len(d) - 1, int(math.ceil(0.9 * len(d))) - 1)],
        }
        if len(s["args"]) > 1:
            out[tool]["args"] = dict(sorted(s["args"].items()))
    return out


def p_ok(model: dict[str, dict], row: dict, min_n: int = MIN_N) -> "float | None":
    s = model.get(row["tool"])
    if s is None or s["n"] < min_n:
        return None
    p = (s["ok"] + 1) / (s["n"] + 2)
    c = s.get("args", {}).get(row["arg"])
    return p if c is None else (c["ok"] + 2 * p) / (c["n"] + 2)


def binom_cdf(k: int, n: int, p: float) -> float:
    """P[X <= k] for X ~ Binomial(n, p), summed in log space (n is small)."""
    if p <= 0.0:
        return 1.0
    if p >= 1.0:
        return 1.0 if k >= n else 0.0
    total = 0.0
    for i in range(k + 1):
        log_term = (math.lgamma(n + 1) - math.lgamma(i + 1) - math.lgamma(n - i + 1)
                    + i * math.log(p) + (n - i) * math.log1p(-p))
        total += math.exp(log_term)
    return min(1.0, total)


def risk_ucb(fails: int, n: int, delta: float) -> float:
    """Exact (Clopper-Pearson) one-sided upper confidence bound on a failure
    rate.  Hoeffding was tried first and is far too loose at these sizes: 0
    failures in 30 bounds at ~0.20 (Hoeffding) vs ~0.074 (exact), which made
    the fixed-sequence scan stop at the very first threshold (2026-12-02)."""
    if n == 0:
        return 1.0
    lo, hi = fails / n, 1.0
    for _ in range(60):
        mid = (lo + hi) / 2
        if binom_cdf(fails, n, mid) > delta:
            lo = mid
        else:
            hi = mid
    return hi


def choose_threshold(model, cal_rows, alpha: float, delta: float) -> tuple[float, dict]:
    scored = [(p_ok(model, r), r["out"] == "ok") for r in cal_rows]
    scored = [(p, ok) for p, ok in scored if p is not None]
    best = (1.01, {"acted": 0, "fails": 0, "ucb": None})
    # Candidate thresholds: a grid fixed in advance; the smallest passing one
    # wins (max coverage).  Scan from high to low, Learn-then-Test fixed
    # sequence: stop at the first failure so the family-wise guarantee holds.
    # (Until 2026-12-24 every distinct score was a candidate.  With a rate per
    # argument class the top score belongs to a handful of rows, whose bound
    # is wide however good they are, and the scan ended where it began.)
    for t in GRID:
        acted = [(p, ok) for p, ok in scored if p >= t]
        fails = sum(1 for _, ok in acted if not ok)
        ucb = risk_ucb(fails, len(acted), delta)
        if ucb > alpha:
            break
        best = (t, {"acted": len(acted), "fails": fails, "ucb": round(ucb, 4)})
    return best


def ece(model, rows, bins: int = 10) -> float:
    buckets = defaultdict(list)
    for r in rows:
        p = p_ok(model, r)
        if p is not None:
            buckets[min(bins - 1, int(p * bins))].append((p, r["out"] == "ok"))
    n = sum(len(b) for b in buckets.values())
    if n == 0:
        return 0.0
    return sum(len(b) / n * abs(sum(p for p, _ in b) / len(b) - sum(ok for _, ok in b) / len(b))
               for b in buckets.values())


def split(eps: list[list[dict]], seed: int) -> tuple[list[dict], list[dict], list[dict]]:
    """Train / calibration / test rows, 60 / 20 / 20 by episode."""
    eps = list(eps)
    random.Random(seed).shuffle(eps)
    a, b = int(0.6 * len(eps)), int(0.8 * len(eps))
    return tuple([r for e in part for r in e] for part in (eps[:a], eps[a:b], eps[b:]))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("logs", nargs="+")
    ap.add_argument("--alpha", type=float, default=0.10, help="target failure rate among steps acted on")
    ap.add_argument("--delta", type=float, default=0.10, help="1 - confidence of the risk bound")
    ap.add_argument("--replace", default="", help="corpus that supplies the --replace-tools rows")
    ap.add_argument("--replace-tools", default="", help="the tools (comma list) --replace takes over")
    ap.add_argument("--exclude", default="", help="tools (comma list) QEMU cannot judge: no prior is shipped for them")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--write", action="store_true", help=f"write {os.path.relpath(OUT, ROOT)}")
    a = ap.parse_args()

    eps = episodes(a.logs)
    new: list[list[dict]] = []
    if a.replace:
        # Rows of the named tools come from the new corpus only (2026-12-22:
        # the old ones ran the vitals tools with junk arguments).
        new = episodes([a.replace])
        redone = set(a.replace_tools.split(",")) & {r["tool"] for e in new for r in e}
        new = [[r for r in e if r["tool"] in redone] for e in new]
        eps = [[r for r in e if r["tool"] not in redone] for e in eps]
        print("world-calibrate: rows replaced for " + " ".join(sorted(redone)))
    skip = set(filter(None, a.exclude.split(",")))
    seen = sum(len(e) for e in eps + new)
    eps, new = ([[r for r in ran(e) if r["tool"] not in skip] for e in part] for part in (eps, new))
    print(f"world-calibrate: {sum(len(e) for e in eps + new)} of {seen} rows are steps that ran")
    if len(eps) < 5:
        print("world-calibrate: need at least 5 episodes", file=sys.stderr)
        return 1
    # Each corpus is split on its own, so replacing one tool's rows never
    # reshuffles the episodes the other tools' priors come from.
    n = len(eps) + len(new)
    train, cal, test = (x + y for x, y in zip(split(eps, a.seed), split(new, a.seed)))

    model = fit(train)
    t, cal_info = choose_threshold(model, cal, a.alpha, a.delta)
    t = max(t, ASK_FLOOR)
    scored = [(p_ok(model, r), r["out"] == "ok") for r in test]
    known = [(p, ok) for p, ok in scored if p is not None]
    acted = [(p, ok) for p, ok in known if p >= t]
    test_risk = (sum(1 for _, ok in acted if not ok) / len(acted)) if acted else 0.0
    coverage = len(acted) / len(known) if known else 0.0
    test_ece = ece(model, test)
    report = {
        "episodes": n, "rows": {"train": len(train), "cal": len(cal), "test": len(test)},
        "excluded": sorted(skip), "alpha": a.alpha, "delta": a.delta, "ask_below": round(t, 4), "cal": cal_info,
        "test": {"coverage": round(coverage, 4), "risk": round(test_risk, 4), "ece": round(test_ece, 4),
                 "insufficient_share": round(1 - len(known) / len(test), 4) if test else 0.0},
    }
    print(json.dumps(report, indent=2))

    if a.write:
        # Ship priors fitted on train+cal (test stays held out for the report).
        prior = fit(train + cal)
        doc = {
            "version": 1,
            "generated_by": "tools/world_calibrate.py",
            "min_n": MIN_N,
            "ask_below_milli": int(round(t * 1000)),
            "calibration": report,
            "tools": {k: prior[k] for k in sorted(prior)},
        }
        with open(OUT, "w") as fh:
            json.dump(doc, fh, indent=1, sort_keys=False)
            fh.write("\n")
        print(f"world-calibrate: wrote {os.path.relpath(OUT, ROOT)} ({len(prior)} tools)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
