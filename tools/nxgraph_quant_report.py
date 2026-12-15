#!/usr/bin/env python3
"""Quantization report for an exported model: kernel int8 vs float.

Input: a directory written by tools/pathology_export.py
(model.onnx, inputs/*.f32le, float/*.f32le, meta.json).

  1. Compiles model.onnx to NXGraph (tools/onnx_to_nxgraph.py) and prints
     what the kernel will need: ops, weights, peak activation arena.
  2. Runs every input through the REAL kernel executor on this machine
     (`nx_real_model_from_env` in tests/kernel_unit_tests.rs) with
     `Int8CpuBackend` — int8 weights AND int8 activations with exact i32
     accumulation, the arithmetic the board performs.  These embeddings are
     the authoritative figure.
  3. Reports cosine similarity of each kernel embedding against the float
     embedding (onnxruntime), with mean and minimum, and the host time per
     tile (single-threaded scalar code — NOT a board estimate).
  4. With --diagnostic, prints the compiler's per-matmul f32-vs-int8 RMSE
     table for the first input, labelled as what it is: an emulation in
     NumPy, useful for finding the worst layer, not a result.

A run on the seeded noise tensor (no --tiles at export) is a smoke check of
the pipeline, not a quality figure: embeddings of noise are not what the
model is used for.  Use real tiles before drawing conclusions.

Needs only the main .venv (numpy, onnx) plus cargo.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import subprocess
import sys

import numpy as np

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))

import onnx_to_nxgraph as nx  # noqa: E402

MAX_ARENA_F32 = 1 << 23  # src/kernel/nxgraph.rs


def cosine(a: np.ndarray, b: np.ndarray) -> float:
    a = a.astype(np.float64).reshape(-1)
    b = b.astype(np.float64).reshape(-1)
    d = np.linalg.norm(a) * np.linalg.norm(b)
    return float(a @ b / d) if d > 0 else 0.0


def channel_corr(a: np.ndarray, b: np.ndarray) -> float:
    """Pearson r between two maps; 1.0 for two (near-)constant maps that
    agree, 0.0 for a constant map against a varying one."""
    a = a.astype(np.float64).reshape(-1)
    b = b.astype(np.float64).reshape(-1)
    sa, sb = a.std(), b.std()
    if sa < 1e-9 or sb < 1e-9:
        return 1.0 if np.max(np.abs(a - b)) < 1e-6 else 0.0
    return float(np.mean((a - a.mean()) * (b - b.mean())) / (sa * sb))


def map_report(meta, rows_raw, label):
    """Image-to-image models (e.g. GigaTIME-Flash, H&E -> virtual mIF):
    compare every output channel of the kernel's int8 maps with the float
    maps — correlation and absolute error in output units (probabilities
    when the export applies a sigmoid).  An embedding cosine would hide a
    single bad channel."""
    dims = meta["output_dims"]
    c = dims[1]
    names = meta.get("channels") or [f"ch{i}" for i in range(c)]
    per_ch = np.zeros((len(rows_raw), c))
    tiles = []
    print(f"\nkernel executor, {label}, vs float — per-channel maps "
          f"({c} x {dims[2]} x {dims[3]}):")
    print(f"  {'tile':24s} {'mean r':>8s} {'min r':>8s} {'max |d|':>8s} "
          f"{'mean |d|':>9s} {'host s':>7s}")
    for t, (stem, got, want, secs) in enumerate(rows_raw):
        g = got.reshape(dims[1:])
        w = want.reshape(dims[1:])
        for ch in range(c):
            per_ch[t, ch] = channel_corr(g[ch], w[ch])
        d = np.abs(g - w)
        tiles.append({"tile": stem, "mean_r": float(per_ch[t].mean()),
                      "min_r": float(per_ch[t].min()),
                      "min_r_channel": names[int(per_ch[t].argmin())],
                      "max_abs": float(d.max()), "mean_abs": float(d.mean()),
                      "host_s": secs})
        print(f"  {stem:24s} {per_ch[t].mean():8.5f} {per_ch[t].min():8.5f} "
              f"{d.max():8.4f} {d.mean():9.5f} {secs:7.1f}")
    print("\n  per channel, worst tile:")
    order = np.argsort(per_ch.min(axis=0))
    for ch in order:
        print(f"    {names[ch]:14s} min r {per_ch[:, ch].min():.5f}   "
              f"mean r {per_ch[:, ch].mean():.5f}")
    print(f"  tiles={len(tiles)}  mean r={per_ch.mean():.5f}  min r="
          f"{per_ch.min():.5f} ({names[int(order[0])]})  max |d|="
          f"{max(x['max_abs'] for x in tiles):.4f}  host s/tile="
          f"{np.mean([x['host_s'] for x in tiles]):.1f} (single-threaded "
          f"scalar; not a board estimate)")
    return {"tiles": tiles,
            "channel_min_r": {names[ch]: float(per_ch[:, ch].min())
                              for ch in range(c)},
            "mean_r": float(per_ch.mean()), "min_r": float(per_ch.min())}


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Kernel-executor int8 vs float report for an exported "
                    "model directory")
    ap.add_argument("--dir", required=True,
                    help="directory from tools/pathology_export.py")
    ap.add_argument("--backend", choices=["int8", "cpu"], default="int8",
                    help="int8 = board arithmetic (default); cpu = float "
                         "activations (weight quantization only)")
    ap.add_argument("--diagnostic", action="store_true",
                    help="also print the compiler emulation's per-matmul "
                         "RMSE table for the first input")
    args = ap.parse_args()

    d = pathlib.Path(args.dir).resolve()
    meta = json.loads((d / "meta.json").read_text())
    onnx_path = d / "model.onnx"
    nxg = d / "model.nxgraph"
    name = meta["name"] + ("-random" if meta.get("random_init") else "")

    print(f"== {name} ==")
    try:
        comp, in_dims = nx.compile_model(onnx_path, nxg, name)
    except nx.CompileError as e:
        print(f"COMPILE ERROR: {e}")
        (d / "report.json").write_text(json.dumps(
            {"name": name, "compile_error": str(e)}, indent=1) + "\n")
        return 1
    nx.write_nxgraph(nxg, comp)
    nx.write_geometries(nxg.with_suffix(".geometries.json"), comp)
    peak = nx.peak_arena_f32(comp)
    int8_bytes = sum(w.rows * w.cols for w in comp.weights if w.kind == 1)
    print(f"compiled: {len(comp.ops)} ops, {len(comp.tensors)} tensors, "
          f"{len(comp.weights)} weights; int8 weights "
          f"{int8_bytes / 2**20:.0f} MiB; file "
          f"{nxg.stat().st_size / 2**20:.0f} MiB")
    print(f"peak activation arena: {peak} f32 "
          f"({peak * 4 / 2**20:.1f} MiB, {100 * peak / MAX_ARENA_F32:.0f}% "
          f"of the kernel cap)")
    if peak > MAX_ARENA_F32:
        print("  -> exceeds the kernel cap: the kernel will refuse this "
              "model (NxError::Budget)")

    out_dir = d / f"kernel_{args.backend}"
    out_dir.mkdir(exist_ok=True)
    for old in out_dir.glob("*.out.f32le"):
        old.unlink()
    env = dict(os.environ,
               NXGRAPH_MODEL=str(nxg),
               NXGRAPH_INPUT_DIR=str(d / "inputs"),
               NXGRAPH_OUT_DIR=str(out_dir),
               NXGRAPH_BACKEND=args.backend)
    cmd = ["cargo", "test", "--locked", "--target", "host-tuple",
           "--test", "kernel_unit_tests", "nx_real_model_from_env",
           "--", "--ignored", "--nocapture"]
    print("running the kernel executor on the host ...", flush=True)
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), env=env,
                          capture_output=True, text=True)
    times = dict(re.findall(r"^(\S+) us=(\d+)$", proc.stdout, re.MULTILINE))
    if proc.returncode != 0:
        tail = "\n".join((proc.stdout + proc.stderr).splitlines()[-15:])
        print(f"KERNEL RUN FAILED:\n{tail}")
        (d / "report.json").write_text(json.dumps(
            {"name": name, "peak_arena_f32": peak,
             "kernel_error": tail}, indent=1) + "\n")
        return 1

    label = ("int8 weights + int8 activations (board arithmetic)"
             if args.backend == "int8"
             else "int8 weights, float activations")
    if meta.get("task", "") and "image-to-image" in meta["task"]:
        raw = []
        for stem in meta["inputs"]:
            got = np.fromfile(out_dir / f"{stem}.out.f32le", dtype="<f4")
            want = np.fromfile(d / "float" / f"{stem}.f32le", dtype="<f4")
            if got.size != want.size:
                print(f"{stem}: kernel output has {got.size} values, float "
                      f"reference {want.size}")
                return 1
            raw.append((stem, got, want, int(times.get(stem, 0)) / 1e6))
        summary = map_report(meta, raw, label)
        if meta.get("noise_inputs"):
            print("  SMOKE CHECK ON NOISE — not a quality figure")
        if meta.get("patch_embed_lora_gap"):
            gap = meta["patch_embed_lora_gap"]
            print(f"  for scale: merging the patch-embed LoRA adapter the "
                  f"authors' notebook ignores moves the float output by up "
                  f"to {gap['max_abs']:.4f} (mean {gap['mean_abs']:.5f})")
        report = {"name": name, "backend": args.backend,
                  "task": meta["task"], "ops": len(comp.ops),
                  "weights": len(comp.weights),
                  "int8_weight_bytes": int(int8_bytes),
                  "peak_arena_f32": int(peak), **summary,
                  "host_s_per_tile": float(np.mean(
                      [t["host_s"] for t in summary["tiles"]]))}
        (d / "report.json").write_text(json.dumps(report, indent=1) + "\n")
        print(f"\nwrote {d / 'report.json'}")
        return 0

    rows = []
    for stem in meta["inputs"]:
        got = np.fromfile(out_dir / f"{stem}.out.f32le", dtype="<f4")
        want = np.fromfile(d / "float" / f"{stem}.f32le", dtype="<f4")
        if got.size != want.size:
            print(f"{stem}: kernel output has {got.size} values, float "
                  f"reference {want.size}")
            return 1
        rows.append((stem, cosine(got, want),
                     float(np.max(np.abs(got - want))
                           / max(float(np.max(np.abs(want))), 1e-12)),
                     int(times.get(stem, 0)) / 1e6))

    print(f"\nkernel executor, {label}, vs float:")
    print(f"  {'tile':24s} {'cosine':>9s} {'max rel err':>12s} "
          f"{'host s':>8s}")
    for stem, cos, rel, secs in rows:
        print(f"  {stem:24s} {cos:9.5f} {rel:12.4f} {secs:8.1f}")
    cos = [r[1] for r in rows]
    secs = [r[3] for r in rows]
    print(f"  tiles={len(rows)}  cosine mean={np.mean(cos):.5f}  "
          f"min={np.min(cos):.5f}  host s/tile={np.mean(secs):.1f} "
          f"(single-threaded scalar; not a board estimate)")
    if meta.get("random_init"):
        print("  RANDOM WEIGHTS — proves the architecture compiles, fits "
              "and runs; says nothing about a trained model's quality")
    if meta.get("noise_inputs"):
        print("  SMOKE CHECK ON NOISE — not a quality figure; re-export "
              "with --tiles <dir of real tiles>")

    if args.diagnostic:
        print("\ndiagnostic only (compiler emulation, first input):")
        x = np.fromfile(d / "inputs" / f"{meta['inputs'][0]}.f32le",
                        dtype="<f4").reshape(in_dims)
        nx.self_check(comp, x)

    report = {
        "name": name,
        "backend": args.backend,
        "random_init": bool(meta.get("random_init")),
        "noise_inputs": bool(meta.get("noise_inputs")),
        "ops": len(comp.ops),
        "weights": len(comp.weights),
        "int8_weight_bytes": int(int8_bytes),
        "peak_arena_f32": int(peak),
        "tiles": [{"tile": s, "cosine": c, "max_rel_err": r, "host_s": t}
                  for s, c, r, t in rows],
        "cosine_mean": float(np.mean(cos)),
        "cosine_min": float(np.min(cos)),
        "host_s_per_tile": float(np.mean(secs)),
    }
    (d / "report.json").write_text(json.dumps(report, indent=1) + "\n")
    print(f"\nwrote {d / 'report.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
