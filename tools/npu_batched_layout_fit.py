#!/usr/bin/env python3
"""Fit the RK3588 NPU batched (M>1) INT8 cube layout from a board rawdump.

Consumes the output of `npu int8-batched-selftest 8 dump` (one-hot) and/or
`... 8 full dump` (distinct-row fixture), pasted to a text file, and searches
the candidate hardware-map families for the (input, output) byte maps that
reproduce the observed readback EXACTLY.

Background (docs/npu/BATCHED_PREFILL_GEMM.md): the 2026-10-07 9-combo sweep
failed every {input}x{output} hypothesis, and the offline fit proved no
bijective permutation of the vendor cube layouts explains slot 0 (rm-probe
one-hot got=7 — multi-marker mixing no permutation produces).  The full
512-word raw dump carries enough constraints to solve the map (or refute
the whole family again, which is itself diagnostic).

Usage:
  tools/npu_batched_layout_fit.py <dump.txt> [--m 8] [--one-hot] [--full]

The dump file may contain multiple dumps (one-hot and full); the tool
separates them by the `one_hot=` header line.  With both present it fits
against both fixtures jointly (strongest).
"""

import argparse
import itertools
import re
import sys

M = 8
N = 64
K = 64


def w(r, c):
    return ((r * 7 + c * 3) % 11) - 5


def full_x(mi, k):
    return ((mi * 31 + k * 17 + mi * k * 3) % 11) - 5


def tiled_w_idx(r, c, cols):
    return (r // 32) * 32 * cols + (c // 32) * 1024 + (c % 32) + (r % 32) * 32


WBUF = [0] * (N * K)
for _r in range(N):
    for _c in range(K):
        WBUF[tiled_w_idx(_r, _c, K)] = w(_r, _c)


def Wt(n, k):
    return WBUF[tiled_w_idx(n, k, K)]


def logical_input(probe_in, mi, k, one_hot):
    return (1 if k == mi % K else 0) if one_hot else full_x(mi, k)


# ── candidate map families ────────────────────────────────────────────────
def mk_plane(P, L):
    """[K/P-blocked][M with stride L][32] — bijective only for specific P,L."""
    def f(mi, k):
        i = (k // 32) * P + mi * L + (k % 32)
        return i if 0 <= i < M * K else -1
    return f


def named_maps():
    def i_rm(mi, k):
        return mi * K + k

    def i_km(mi, k):
        return k * M + mi

    def i_kp(mi, k):
        return (k // 32) * (M * 32) + mi * 32 + (k % 32)

    def i_ip(mi, k):
        return (mi + k // 32) * 32 + (k % 32)

    maps = [("rm", i_rm), ("km", i_km), ("kp", i_kp), ("ip", i_ip)]
    for P in (32, 64, 128, 224, 256, 288, 512):
        for L in (4, 8, 16, 32, 64):
            maps.append((f"P{P}L{L}", mk_plane(P, L)))
    # channel-major stride variants
    for S in (8, 16, 32):
        maps.append((f"cs{S}", lambda mi, k, S=S: (k % 32) * S + (k // 32) * (M * 32) + mi
                     if (k % 32) * S + (k // 32) * (M * 32) + mi < M * K else -1))
    return maps


def parse_dumps(path):
    """Return list of (one_hot, m, raw[int])."""
    dumps = []
    cur = None
    for line in open(path):
        line = line.strip()
        m = re.match(r"int8-batched-dump: m=(\d+) one_hot=(\d)", line)
        if m:
            cur = {"m": int(m.group(1)), "one_hot": bool(int(m.group(2))), "raw": []}
            dumps.append(cur)
            continue
        m = re.match(r"int8-batched-dump: \d+:(.*)", line)
        if m and cur is not None:
            cur["raw"] += [int(v) for v in m.group(1).split()]
    return [d for d in dumps if d["raw"]]


def acc_table(hw_in, one_hot):
    A = {}
    for mi in range(M):
        for n in range(N):
            s = 0
            for k in range(K):
                idx = hw_in(mi, k)
                if idx >= 0:
                    s += Wt(n, k) * logical_input_rm(idx, one_hot)
            A[(mi, n)] = s
    return A


def logical_input_rm(byte_idx, one_hot):
    """The probe packs rm: byte (mi*K+k) holds logical (mi,k)."""
    mi, k = divmod(byte_idx, K)
    return logical_input(None, mi, k, one_hot)


def fit(dump):
    raw = dump["raw"]
    one_hot = dump["one_hot"]
    assert len(raw) == M * N, f"expected {M*N} slots, got {len(raw)}"
    results = []
    maps = named_maps()
    for in_name, hw_in in maps:
        A = acc_table(hw_in, one_hot)
        for out_name, hw_out in maps:
            good = 0
            for mi in range(M):
                for n in range(N):
                    o = hw_out(mi, n)
                    if o >= 0 and raw[o] == A[(mi, n)]:
                        good += 1
            results.append((good, in_name, out_name))
    results.sort(reverse=True)
    return results


def free_solve(dump):
    """Per-slot inverse: for each candidate hw-in, which (mi,n) could each
    slot hold?  Reports slots where NO (hw-in, mi, n) matches — those are
    stale/unwritten or model-breaking evidence."""
    raw = dump["raw"]
    one_hot = dump["one_hot"]
    tables = {name: acc_table(fn, one_hot) for name, fn in named_maps()}
    unmatched = []
    for s, v in enumerate(raw):
        hits = [(name, mi, n) for name, A in tables.items()
                for (mi, n), a in A.items() if a == v]
        if not hits:
            unmatched.append((s, v))
    return unmatched


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dump")
    args = ap.parse_args()
    dumps = parse_dumps(args.dump)
    if not dumps:
        sys.exit("no dumps found (want lines 'int8-batched-dump: 0000: ...')")
    for d in dumps:
        tag = "one-hot" if d["one_hot"] else "full"
        print(f"=== dump: {tag} m={d['m']} slots={len(d['raw'])}")
        results = fit(d)
        good, in_name, out_name = results[0]
        print(f"best: in={in_name} out={out_name} match={good}/{M*N}")
        exact = [r for r in results if r[0] == M * N]
        if exact:
            print(f"EXACT FIT(S): {exact}")
        else:
            print("top 5:", results[:5])
            unmatched = free_solve(d)
            print(f"slots with NO candidate (hw-in,mi,n) explanation: "
                  f"{len(unmatched)} (first 16: {unmatched[:16]})")


if __name__ == "__main__":
    main()
