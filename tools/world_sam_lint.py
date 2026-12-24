#!/usr/bin/env python3
"""SAM consistency lint: tool annotations vs exported transition logs.

Agent world model, plan Task 7 (docs/superpowers/plans/2026-12-01-agent-world-model.md).
Humans write a tool's `preconditions` / `effects`; this checks them against
what the device actually logged (W1 rows, tools/world_features.py), in the
spirit of Safe Action Model learning (SAM; Juba, Le & Stern, KR 2021):

  * SAM precondition = every fact literal that held in EVERY state where the
    tool succeeded (the safe, most conservative precondition set);
  * SAM effect       = every fact that took the same new value after EVERY
    success.

Findings:
  WM07  a declared precondition was FALSE in a state where the tool still
        succeeded, or a declared `now` effect is absent after a success
        (fact known on both sides).  The log contradicts the annotation.
  WM08  the manifest states its effects (an empty list = "changes nothing"),
        yet a success changed another tracked fact.
  hint  a candidate precondition: held in every success and was false in at
        least one failure (never written automatically; humans decide).
  hint  a candidate effect: same change after every success, undeclared.

It never rewrites a manifest.  `unknown` facts are skipped (no evidence).
Tools with fewer than --min-success successes get no hints (too little data).

    python3 tools/world_sam_lint.py .state/world_corpus [--strict]
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import sys
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import world_features  # noqa: E402

ROOT = os.path.abspath(os.path.join(HERE, ".."))
TOOLS_DIR = os.path.join(ROOT, ".agents", "nexusai", "tools")


def load_rows(paths: list[str]) -> list[dict]:
    rows = []
    for p in paths:
        files = sorted(glob.glob(os.path.join(p, "*.w1"))) if os.path.isdir(p) else [p]
        for f in files:
            for line in open(f):
                if line.startswith("W1 "):
                    rows.append(world_features.parse_row(line))
    return rows


def load_manifests(tools_dir: str) -> dict[str, dict]:
    out = {}
    for f in sorted(os.listdir(tools_dir)):
        if f.endswith(".json"):
            d = json.load(open(os.path.join(tools_dir, f)))
            out[d["name"]] = d
    return out


def holds(cond: str, state: dict[str, str]) -> "bool | None":
    """Mirror of world_sim's condition truth: None = unknown."""
    key, op, val = cond.split()
    got = state.get(key, "unknown")
    if got == "unknown":
        return None
    if op == "=":
        return got == val
    if op == "!=":
        return got != val
    if op == ">=":
        return int(got) >= int(val)
    raise ValueError(cond)


def effect_value(text: str, pre: dict[str, str]) -> tuple[str, "str | None"]:
    """(key, expected value) of an effect; None when not checkable (incr on
    unknown, clear of a non-bool)."""
    parts = text.split()
    verb, key = parts[0], parts[1]
    if verb == "set":
        return key, parts[3]
    if verb == "clear":
        return key, "false" if pre.get(key) in ("true", "false") else None
    if verb == "incr":
        cur = pre.get(key, "unknown")
        return key, None if cur == "unknown" else str(int(cur) + int(parts[2]))
    if verb == "touch":
        return key, None
    raise ValueError(text)


# Facts that change on their own while a tool runs (cable, DHCP, clock, a
# running vitals simulator, the log writing to the volume, a job
# the agent queues for itself): a change next to a
# tool call is no evidence.
EXTERNAL = ("net.", "vitals.source(", "fs.free_mb", "fs.recordings", "llm.remote.active", "agent.worker")


def undeclared_changes(tool: str, m: dict, ok: list[dict]) -> list[dict]:
    """WM08: the manifest states its effects, yet successes changed another
    tracked fact.  This is what holds `"effects": []` to its word."""
    if "effects" not in m:
        return []
    declared = {e["do"].split()[1] for e in m["effects"]}
    seen: dict[str, int] = defaultdict(int)
    for r in ok:
        for k, v in r["post"].items():
            if r["pre"].get(k, "unknown") not in (v, "unknown") and v != "unknown":
                if k not in declared and not k.startswith(EXTERNAL):
                    seen[k] += 1
    return [{"code": "WM08", "tool": tool, "kind": "undeclared", "decl": k, "seen": n, "ms": 0}
            for k, n in sorted(seen.items())]


def lint(rows: list[dict], manifests: dict[str, dict], min_success: int = 5) -> dict:
    by_tool: dict[str, list[dict]] = defaultdict(list)
    for r in rows:
        by_tool[r["tool"]].append(r)
    report = {"errors": [], "hints": [], "tools": {}}
    for tool, rs in sorted(by_tool.items()):
        ok = [r for r in rs if r["out"] == "ok"]
        bad = [r for r in rs if r["out"] != "ok"]
        report["tools"][tool] = {"rows": len(rs), "ok": len(ok), "fail": len(bad)}
        m = manifests.get(tool, {})
        # WM07: declared preconditions contradicted by a success.
        for cond in m.get("preconditions", []):
            for r in ok:
                if holds(cond, r["pre"]) is False:
                    report["errors"].append(
                        {"code": "WM07", "tool": tool, "kind": "precondition",
                         "decl": cond, "seen": r["pre"].get(cond.split()[0]), "ms": r["ms"]})
                    break
        # WM07: declared now-effects absent after a success.
        for e in m.get("effects", []):
            if e.get("when", "now") != "now":
                continue
            for r in ok:
                key, want = effect_value(e["do"], r["pre"])
                got = r["post"].get(key, "unknown")
                if want is not None and got != "unknown" and got != want:
                    report["errors"].append(
                        {"code": "WM07", "tool": tool, "kind": "effect",
                         "decl": e["do"], "seen": got, "ms": r["ms"]})
                    break
        report["errors"] += undeclared_changes(tool, m, ok)
        if len(ok) < min_success:
            continue
        # SAM preconditions: literals true in every success.
        common = None
        for r in ok:
            lits = {(k, v) for k, v in r["pre"].items() if v != "unknown"}
            common = lits if common is None else common & lits
        declared_keys = {c.split()[0] for c in m.get("preconditions", [])}
        for k, v in sorted(common or ()):
            if k in declared_keys:
                continue
            refuted_by_failure = any(r["pre"].get(k, "unknown") not in ("unknown", v) for r in bad)
            if refuted_by_failure:
                report["hints"].append({"tool": tool, "kind": "precondition", "suggest": f"{k} = {v}",
                                        "successes": len(ok)})
        # SAM effects: same change after every success.
        changes = None
        for r in ok:
            ch = {(k, v) for k, v in r["post"].items() if r["pre"].get(k) != v and v != "unknown"}
            changes = ch if changes is None else changes & ch
        declared_eff = {e["do"].split()[1] for e in m.get("effects", [])}
        for k, v in sorted(changes or ()):
            if k not in declared_eff:
                report["hints"].append({"tool": tool, "kind": "effect", "suggest": f"set {k} = {v}",
                                        "successes": len(ok)})
    return report


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("logs", nargs="+", help="*.w1 files or directories of them")
    ap.add_argument("--tools", default=TOOLS_DIR)
    ap.add_argument("--min-success", type=int, default=5)
    ap.add_argument("--json", help="write the full report here")
    ap.add_argument("--strict", action="store_true", help="exit 1 on any WM07")
    a = ap.parse_args()
    rows = load_rows(a.logs)
    rep = lint(rows, load_manifests(a.tools), a.min_success)
    print(f"world-sam-lint: {len(rows)} rows, {len(rep['tools'])} tools")
    for e in rep["errors"]:
        print(f"  WM07 {e['tool']}: {e['kind']} '{e['decl']}' contradicted (saw {e['seen']}, row ms={e['ms']})")
    for h in rep["hints"]:
        print(f"  hint {h['tool']}: candidate {h['kind']} '{h['suggest']}' ({h['successes']} successes)")
    print(f"world-sam-lint: {len(rep['errors'])} WM07, {len(rep['hints'])} hint(s)")
    if a.json:
        json.dump(rep, open(a.json, "w"), indent=2)
    return 1 if (a.strict and rep["errors"]) else 0


if __name__ == "__main__":
    sys.exit(main())
