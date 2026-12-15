#!/usr/bin/env python3
"""Perturbation / counterfactual assessment of the learned world models
(2026-12-03, training track T3 follow-up).

Do the models react to the facts that really matter, in the right
direction, and ignore the ones that do not?  Uses the same data, splits and
models as tools/world_train.py (LightGBM + NexusWM-S ensemble), then on the
held-out TEST rows:

1. Permutation importance: shuffle one fact (all its feature columns
   together) across test rows; report the Brier increase.
2. Autonomy counterfactual: set agent.autonomy to off/advisory/staged/full
   on every test row; mean predicted success per level, monotonicity
   violations per row, and the EMPIRICAL success rate per level from the
   data (the reference the predictions should follow).
3. Link counterfactual: net.link up vs down, predicted vs empirical effect.
4. Spurious sensitivity: perturb facts that do not affect outcomes in this
   corpus (fs.free_mb, camera/usb/sensor/safety, llm.remote) and report the
   mean |delta p_ok|; large values mean a shortcut the model learned.

    .venv-wm/bin/python tools/world_counterfactual.py .state/world_corpus --report out.json
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import random
import sys

os.environ.setdefault("OMP_NUM_THREADS", "1")  # see world_train.py

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import world_features as wf  # noqa: E402
import world_train as wt  # noqa: E402

AUTONOMY = ["off", "advisory", "staged", "full"]
SPURIOUS = ["fs.free_mb", "camera.capturing", "usb.share", "sensor.source", "safety.link", "llm.remote.active"]


def fact_columns(vocab):
    """fact key -> list of feature column indices (state block only)."""
    cols, i = {}, 0
    for key, f in wf.keys(vocab):
        t = f["type"]
        if t == "text":
            continue
        n = {"bool": 1, "count": 1, "enum": len(f.get("values", []))}[t] + 1
        cols[key] = list(range(i, i + n))
        i += n
    return cols


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("logs", nargs="+")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--members", type=int, default=5)
    ap.add_argument("--report")
    a = ap.parse_args()
    targs = argparse.Namespace(seed=a.seed, members=a.members, width=128, epochs=200, patience=15,
                               batch=256, lr=2e-3, device="cpu")

    vocab = json.load(open(wt.FACTS))
    eps = wt.load_episodes(a.logs)
    rng = random.Random(a.seed)
    rng.shuffle(eps)
    n = len(eps)
    tr = [r for e in eps[: int(0.6 * n)] for r in e]
    va = [r for e in eps[int(0.6 * n): int(0.8 * n)] for r in e]
    te = [r for e in eps[int(0.8 * n):] for r in e]
    tools = sorted({r["tool"] for r in tr})
    fact_keys = [k for k, f in wf.keys(vocab) if f["type"] != "text"]
    Xtr, otr, dtr, ctr = wt.build(tr, vocab, tools, fact_keys)
    Xva, ova, dva, cva = wt.build(va, vocab, tools, fact_keys)
    Xte, ote, _, _ = wt.build(te, vocab, tools, fact_keys)
    y_ok = (ote == 0).astype(float)

    import lightgbm as lgb
    gbm = lgb.LGBMClassifier(n_estimators=400, learning_rate=0.05, num_leaves=31, min_child_samples=10,
                             verbose=-1, random_state=a.seed, n_jobs=1)
    gbm.fit(Xtr, otr == 0, eval_set=[(Xva, ova == 0)], callbacks=[lgb.early_stopping(30, verbose=False)])
    members = wt.train_nexuswm(Xtr, otr, dtr, ctr, Xva, ova, dva, cva, targs)
    models = {
        "lgbm": lambda X: gbm.predict_proba(X)[:, 1],
        "nexuswm": lambda X: wt.predict_nexuswm(members, X, "cpu")[0][:, 0],
    }

    cols = fact_columns(vocab)
    nrng = np.random.default_rng(a.seed)
    rep = {"test_rows": len(te), "models": {}}

    # Empirical references from ALL rows (train+val+test).
    allrows = tr + va + te
    emp_aut = {}
    for lvl in AUTONOMY:
        rr = [r for r in allrows if r["pre"].get("agent.autonomy") == lvl]
        emp_aut[lvl] = round(sum(r["out"] == "ok" for r in rr) / len(rr), 4) if rr else None
    emp_link = {}
    for lvl in ["up", "down"]:
        rr = [r for r in allrows if r["pre"].get("net.link") == lvl]
        emp_link[lvl] = round(sum(r["out"] == "ok" for r in rr) / len(rr), 4) if rr else None
    rep["empirical"] = {"success_by_autonomy": emp_aut, "success_by_link": emp_link}

    def with_fact(rows, key, value):
        out = []
        for r in rows:
            r2 = copy.copy(r)
            r2["pre"] = dict(r["pre"])
            r2["pre"][key] = value
            out.append(r2)
        return wt.build(out, vocab, tools, fact_keys)[0]

    for name, f in models.items():
        m = {}
        base = f(Xte)
        base_brier = wt.brier(base, y_ok)
        # 1. permutation importance
        imp = {}
        for key, cs in cols.items():
            Xp = Xte.copy()
            perm = nrng.permutation(len(Xp))
            Xp[:, cs] = Xte[perm][:, cs]
            imp[key] = round(wt.brier(f(Xp), y_ok) - base_brier, 5)
        m["permutation_brier_increase"] = dict(sorted(imp.items(), key=lambda kv: -kv[1]))
        # 2. autonomy counterfactual
        preds = {lvl: f(with_fact(te, "agent.autonomy", lvl)) for lvl in AUTONOMY}
        m["autonomy_mean_p_ok"] = {lvl: round(float(p.mean()), 4) for lvl, p in preds.items()}
        P = np.stack([preds[l] for l in AUTONOMY], 1)
        viol = (np.diff(P, axis=1) < -0.02).any(1)  # tolerate 0.02 noise
        m["autonomy_monotonic_violation_rate"] = round(float(viol.mean()), 4)
        # 3. link counterfactual
        up, down = f(with_fact(te, "net.link", "up")), f(with_fact(te, "net.link", "down"))
        m["link_mean_delta_up_minus_down"] = round(float((up - down).mean()), 4)
        # 4. spurious sensitivity
        spur = {}
        for key in SPURIOUS:
            if key not in cols:
                continue
            fdef = dict(wf.keys(vocab))[key]
            if fdef["type"] == "count":
                vals = ["0", "4096"]
            elif fdef["type"] == "bool":
                vals = ["true", "false"]
            else:
                vals = fdef["values"][:2]
            a0, a1 = f(with_fact(te, key, vals[0])), f(with_fact(te, key, vals[1]))
            spur[key] = round(float(np.abs(a0 - a1).mean()), 4)
        m["spurious_mean_abs_delta"] = spur
        m["test_brier"] = round(base_brier, 5)
        rep["models"][name] = m

    print(json.dumps(rep, indent=2))
    if a.report:
        json.dump(rep, open(a.report, "w"), indent=2)
    return 0


if __name__ == "__main__":
    sys.exit(main())
