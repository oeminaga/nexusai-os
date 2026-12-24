#!/usr/bin/env python3
"""NexusWM-S: train and evaluate the agent world model's learned next-state
model against its baselines (training track T3, 2026-12-02).

docs/superpowers/plans/2026-12-02-world-model-training-track.md.  Runs on the
Mac CPU and, unchanged, on the RTX 4090 box under WSL (`--device cuda`).
Environment: `.venv-wm` (torch, lightgbm, scikit-learn, onnx).

Data: W1 transition rows (tools/world_corpus/run.py).  Splits are by episode
(file) so no episode leaks: 60 % train, 20 % calibration/early-stop, 20 % test.

Features (shared with the kernel, tools/world_features.py): the 46-dim state
encoding + a one-hot tool id + the argument class + the origin (typed/plan).  Targets:
  outcome   ok | fail (incl. prefail) | denied
  duration  log1p(ms)
  changed   per fact key: did its value change

Models, all scored on the same held-out test episodes:
  counts    per-tool Beta(1,1) success rate (the first Task 8 layer)
  arg_counts  the same per (tool, argument class): the shipped layer
  logreg    logistic regression, success only
  lgbm      LightGBM, success only
  nexuswm   ensemble of 5 MLPs (PETS-style), all three heads

Ship rule (track plan): NexusWM-S replaces the counts only if it beats
LightGBM on success Brier AND beats the "nothing changes" baseline on
changed-fact accuracy.  The script prints the verdict; it never ships
anything itself.

    .venv-wm/bin/python tools/world_train.py .state/world_corpus --report out.json [--export dir]
"""

from __future__ import annotations

import argparse
import glob
import json
import math
import os
import random
import sys

# LightGBM and PyTorch each bring an OpenMP runtime; on macOS two runtimes
# with >1 thread deadlocked the first torch op after the LightGBM fit
# (2026-12-02, 0% CPU forever).  The models are tiny: one thread is enough.
# On the 4090 box (CUDA) torch does not use this pool for training.
os.environ.setdefault("OMP_NUM_THREADS", "1")

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import world_calibrate  # noqa: E402
import world_features as wf  # noqa: E402

ROOT = os.path.abspath(os.path.join(HERE, ".."))
FACTS = os.path.join(ROOT, ".agents", "nexusai", "world", "facts.json")
ARG_CLASSES = ["none", "number", "path", "word", "text"]
OUTCOMES = ["ok", "fail", "denied"]  # prefail folds into fail


def load_episodes(paths):
    eps = []
    for p in paths:
        files = sorted(glob.glob(os.path.join(p, "*.w1"))) if os.path.isdir(p) else [p]
        for f in files:
            rows = [wf.parse_row(l) for l in open(f) if l.startswith("W1 ")]
            if rows:
                eps.append(rows)
    return eps


def build(rows, vocab, tools, fact_keys):
    t_index = {t: i for i, t in enumerate(tools)}
    X, y_out, y_dur, y_chg = [], [], [], []
    for r in rows:
        state = wf.encode(vocab, r["pre"])
        tool = [0.0] * len(tools)
        if r["tool"] in t_index:
            tool[t_index[r["tool"]]] = 1.0
        arg = [1.0 if r["arg"] == a else 0.0 for a in ARG_CLASSES]
        # src: typed vs plan (rows before 2026-12-03 have none: both 0).
        src = [1.0 if r.get("src") == "typed" else 0.0, 1.0 if r.get("src") == "plan" else 0.0]
        X.append(state + tool + arg + src)
        o = r["out"]
        y_out.append(OUTCOMES.index("fail" if o == "prefail" else o))
        y_dur.append(math.log1p(r["dur"]))
        y_chg.append([1.0 if r["post"].get(k, "unknown") != r["pre"].get(k, "unknown") else 0.0
                      for k in fact_keys])
    return (np.asarray(X, np.float32), np.asarray(y_out, np.int64),
            np.asarray(y_dur, np.float32), np.asarray(y_chg, np.float32))


def brier(p_ok, y_ok):
    return float(np.mean((p_ok - y_ok) ** 2))


def ece(p, y, bins=10):
    idx = np.minimum((p * bins).astype(int), bins - 1)
    e = 0.0
    for b in range(bins):
        m = idx == b
        if m.any():
            e += m.mean() * abs(p[m].mean() - y[m].mean())
    return float(e)


def counts_model(train_rows, rows):
    stats = {}
    for r in train_rows:
        ok, n = stats.get(r["tool"], (0, 0))
        stats[r["tool"]] = (ok + (r["out"] == "ok"), n + 1)
    out = []
    for r in rows:
        ok, n = stats.get(r["tool"], (0, 0))
        out.append((ok + 1) / (n + 2))
    return np.asarray(out)


def arg_counts_model(train_rows, rows):
    """The shipped layer since 2026-12-24 (tools/world_calibrate.py)."""
    model = world_calibrate.fit(train_rows)
    out = [world_calibrate.p_ok(model, r, min_n=1) for r in rows]
    return np.asarray([0.5 if p is None else p for p in out])


def train_nexuswm(Xtr, otr, dtr, ctr, Xva, ova, dva, cva, args):
    import torch
    from torch import nn

    dev = torch.device(args.device)

    class Net(nn.Module):
        def __init__(self, d_in, n_chg):
            super().__init__()
            self.trunk = nn.Sequential(
                nn.Linear(d_in, args.width), nn.GELU(),
                nn.Linear(args.width, args.width), nn.GELU(),
            )
            self.out = nn.Linear(args.width, len(OUTCOMES))
            self.dur = nn.Linear(args.width, 1)
            self.chg = nn.Linear(args.width, n_chg)

        def forward(self, x):
            h = self.trunk(x)
            return self.out(h), self.dur(h).squeeze(-1), self.chg(h)

    T = lambda a: torch.from_numpy(a).to(dev)  # noqa: E731
    xtr, otr_, dtr_, ctr_ = T(Xtr), T(otr), T(dtr), T(ctr)
    xva, ova_, dva_, cva_ = T(Xva), T(ova), T(dva), T(cva)
    members = []
    for m in range(args.members):
        torch.manual_seed(args.seed * 1000 + m)
        net = Net(Xtr.shape[1], ctr.shape[1]).to(dev)
        opt = torch.optim.AdamW(net.parameters(), lr=args.lr, weight_decay=1e-4)
        best, best_state, bad = float("inf"), None, 0
        n = xtr.shape[0]
        for epoch in range(args.epochs):
            net.train()
            perm = torch.randperm(n, device=dev)
            for i in range(0, n, args.batch):
                b = perm[i:i + args.batch]
                lo, ld, lc = net(xtr[b])
                loss = (nn.functional.cross_entropy(lo, otr_[b])
                        + 0.2 * nn.functional.mse_loss(ld, dtr_[b])
                        + nn.functional.binary_cross_entropy_with_logits(lc, ctr_[b]))
                opt.zero_grad()
                loss.backward()
                opt.step()
            net.eval()
            with torch.no_grad():
                lo, ld, lc = net(xva)
                vl = (nn.functional.cross_entropy(lo, ova_)
                      + 0.2 * nn.functional.mse_loss(ld, dva_)
                      + nn.functional.binary_cross_entropy_with_logits(lc, cva_)).item()
            if vl < best - 1e-4:
                best, best_state, bad = vl, {k: v.clone() for k, v in net.state_dict().items()}, 0
            else:
                bad += 1
                if bad >= args.patience:
                    break
        net.load_state_dict(best_state)
        net.eval()
        members.append(net)
    return members


def predict_nexuswm(members, X, device):
    import torch
    x = torch.from_numpy(X).to(torch.device(device))
    with torch.no_grad():
        outs = [m(x) for m in members]
    p_out = np.stack([torch.softmax(o[0], -1).cpu().numpy() for o in outs])  # M,N,3
    p_chg = np.stack([torch.sigmoid(o[2]).cpu().numpy() for o in outs])
    dur = np.stack([o[1].cpu().numpy() for o in outs])
    return p_out.mean(0), p_out[:, :, 0].std(0), p_chg.mean(0), dur.mean(0)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("logs", nargs="+")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--ran-only", action="store_true",
                    help="only steps that ran (no tier refusal, no predicted failure): what the shipped layer estimates")
    ap.add_argument("--no-mlp", action="store_true", help="skip the PyTorch ensemble (counts, logreg, lgbm only)")
    ap.add_argument("--members", type=int, default=5)
    ap.add_argument("--width", type=int, default=128)
    ap.add_argument("--epochs", type=int, default=200)
    ap.add_argument("--patience", type=int, default=15)
    ap.add_argument("--batch", type=int, default=256)
    ap.add_argument("--lr", type=float, default=2e-3)
    ap.add_argument("--device", default="cpu")
    ap.add_argument("--report", help="write the JSON report here")
    ap.add_argument("--export", help="directory for ONNX members (only if the ship rule passes)")
    a = ap.parse_args()

    vocab = json.load(open(FACTS))
    eps = load_episodes(a.logs)
    if a.ran_only:
        eps = [e for e in ([r for r in world_calibrate.ran(e)] for e in eps) if e]
    rng = random.Random(a.seed)
    rng.shuffle(eps)
    n = len(eps)
    split = {"train": eps[: int(0.6 * n)], "val": eps[int(0.6 * n): int(0.8 * n)], "test": eps[int(0.8 * n):]}
    rows = {k: [r for e in v for r in e] for k, v in split.items()}
    tools = sorted({r["tool"] for r in rows["train"]})
    fact_keys = [k for k, _ in wf.keys(vocab) if _["type"] != "text"]
    data = {k: build(v, vocab, tools, fact_keys) for k, v in rows.items()}
    Xtr, otr, dtr, ctr = data["train"]
    Xva, ova, dva, cva = data["val"]
    Xte, ote, dte, cte = data["test"]
    y_ok = (ote == 0).astype(float)
    res = {"episodes": n, "rows": {k: len(v) for k, v in rows.items()},
           "features": int(Xtr.shape[1]), "tools": len(tools), "facts": len(fact_keys),
           "test_outcomes": {o: int((ote == i).sum()) for i, o in enumerate(OUTCOMES)}, "models": {}}

    def score(name, p_ok, extra=None):
        res["models"][name] = {"brier": round(brier(p_ok, y_ok), 5), "ece": round(ece(p_ok, y_ok), 4),
                               **(extra or {})}

    score("counts", counts_model(rows["train"] + rows["val"], rows["test"]))
    score("arg_counts", arg_counts_model(rows["train"] + rows["val"], rows["test"]))

    from sklearn.linear_model import LogisticRegression
    lr = LogisticRegression(max_iter=2000).fit(np.vstack([Xtr, Xva]), np.concatenate([otr, ova]) == 0)
    score("logreg", lr.predict_proba(Xte)[:, 1])

    import lightgbm as lgb
    gbm = lgb.LGBMClassifier(n_estimators=400, learning_rate=0.05, num_leaves=31, min_child_samples=10,
                             verbose=-1, random_state=a.seed, n_jobs=1)
    gbm.fit(Xtr, otr == 0, eval_set=[(Xva, ova == 0)], callbacks=[lgb.early_stopping(30, verbose=False)])
    score("lgbm", gbm.predict_proba(Xte)[:, 1])

    if a.no_mlp:
        print(json.dumps(res, indent=2))
        if a.report:
            json.dump(res, open(a.report, "w"), indent=2)
        return 0

    members = train_nexuswm(Xtr, otr, dtr, ctr, Xva, ova, dva, cva, a)
    p_out, p_std, p_chg, dur = predict_nexuswm(members, Xte, a.device)
    pred_chg = p_chg > 0.5
    chg_acc = float((pred_chg == (cte > 0.5)).mean())
    nochange_acc = float((cte < 0.5).mean())
    changed_rows = cte.sum(1) > 0
    exact_on_changed = float((pred_chg[changed_rows] == (cte[changed_rows] > 0.5)).all(1).mean()) if changed_rows.any() else None
    score("nexuswm", p_out[:, 0], {
        "outcome_acc": round(float((p_out.argmax(1) == ote).mean()), 4),
        "changed_fact_acc": round(chg_acc, 5),
        "nochange_baseline_acc": round(nochange_acc, 5),
        "exact_change_set_on_rows_that_changed": None if exact_on_changed is None else round(exact_on_changed, 4),
        "dur_mae_log1p": round(float(np.abs(dur - dte).mean()), 4),
        "ensemble_std_mean": round(float(p_std.mean()), 4),
        "params_per_member": int(sum(p.numel() for p in members[0].parameters())),
    })
    m = res["models"]
    ship = m["nexuswm"]["brier"] < m["lgbm"]["brier"] and chg_acc > nochange_acc
    res["ship_rule"] = {"beats_lgbm_brier": m["nexuswm"]["brier"] < m["lgbm"]["brier"],
                        "beats_nochange": chg_acc > nochange_acc, "ship": ship}
    print(json.dumps(res, indent=2))
    if a.report:
        json.dump(res, open(a.report, "w"), indent=2)
    if a.export and ship:
        import torch
        os.makedirs(a.export, exist_ok=True)
        for i, net in enumerate(members):
            torch.onnx.export(net.cpu(), torch.zeros(1, Xtr.shape[1]), os.path.join(a.export, f"nexuswm_s_{i}.onnx"),
                              input_names=["x"], output_names=["outcome", "dur", "changed"], dynamo=False)
        json.dump({"tools": tools, "arg_classes": ARG_CLASSES, "outcomes": OUTCOMES, "fact_keys": fact_keys},
                  open(os.path.join(a.export, "nexuswm_s_meta.json"), "w"), indent=1)
        print(f"world-train: exported {len(members)} members to {a.export}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
