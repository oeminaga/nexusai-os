#!/usr/bin/env python3
"""moe_route_analysis.py — aggregate `llm moe-routes` dumps for expert pruning.

Usage: python3 tools/moe_route_analysis.py <serial.log>

Parses `MOEROUTE <layer> <expert> <count>` lines (from the llm_moe_routes
QEMU scenario), aggregates per expert id across layers, and prints the
routing-mass concentration table that answers: "if we keep only the top-N
experts (same ids in every layer), what fraction of routes survive?"
"""
import re
import sys
from collections import Counter


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    text = open(sys.argv[1], errors="replace").read()
    per_expert: Counter[int] = Counter()
    layers = set()
    for m in re.finditer(r"MOEROUTE (\d+) (\d+) (\d+)", text):
        layer, expert, count = int(m.group(1)), int(m.group(2)), int(m.group(3))
        per_expert[expert] += count
        layers.add(layer)
    if not per_expert:
        print("no MOEROUTE lines found")
        return 1

    total = sum(per_expert.values())
    ranked = per_expert.most_common()
    n_layers = len(layers)
    n_experts = max(per_expert) + 1
    print(f"layers touched: {n_layers}  experts seen: {len(per_expert)}/{n_experts}")
    print(f"total routed slots: {total}")
    print()
    print(f"{'keep-N':>6} {'route share':>11}")
    for keep in (8, 16, 24, 32, 40, 48, 56, 64):
        if keep > len(ranked):
            break
        share = sum(c for _, c in ranked[:keep]) / total
        print(f"{keep:>6}  {share:10.1%}")
    print()
    print("expert id : share of all routes (top 20)")
    for expert, count in ranked[:20]:
        print(f"{expert:>9} : {count / total:6.2%}  (n={count})")
    cold = [e for e in range(n_experts) if e not in per_expert]
    print()
    print(f"never routed in this corpus: {cold}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
