#!/usr/bin/env python3
"""Host-side NXGraph compiler fidelity smoke test.

Re-runs the `tools/onnx_to_nxgraph.py` self-check path (f32 reference vs
int8-emulated NPU math) for every committed fixture under
`tests/fixtures/nxgraph/` and gates on it.  Catches:

  * Quantization regressions in the compiler (per-row weight scales,
    activation scale from the UNPADDED x, zero-pad-to-padded-K contract).
  * Padding-contract drift: every emitted geometry must satisfy
    cols % 32 == 0, rows % 32 == 0, rows <= 8192 (the `run_int8` gate and
    the 13-bit DPU_DATA_CUBE_CHANNEL ceiling — see docs/npu/nxgraph.md).
  * Fixture rot: a committed `.onnx` whose recompiled self-check no longer
    matches the committed golden input.

Each fixture is recompiled into a temporary directory with the COMMITTED
`input.f32le` (shape from `meta.json`) fed via `--emit-input`, so the
self-check compares against the same activations the kernel-side golden
files were generated from.  The compiler's own exit code is the first gate
(it exits 1 above its 2e-2 relative-error threshold); this script re-parses
the per-matmul RMSE / final rel_err output and asserts independently.

Tolerance: final relative error <= 2e-2 per fixture — the same gate the
compiler self-check enforces, re-asserted host-side so the number is
visible in the summary even when the compiler passes.

Run via `make test-nxgraph-fidelity` (uses $(PYTHON), which prefers
`.venv/bin/python3`); the compiler is invoked as a subprocess with
sys.executable so the same interpreter/venv is inherited.
"""

from __future__ import annotations

import json
import pathlib
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass

import numpy as np

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
FIXTURES_DIR = REPO_ROOT / "tests" / "fixtures" / "nxgraph"
COMPILER = REPO_ROOT / "tools" / "onnx_to_nxgraph.py"

# Same gate as MAX_REL_ERR in tools/onnx_to_nxgraph.py.
REL_ERR_GATE = 2e-2

# ext_tiny was missing from this list until 2026-11-15; vit_real_tiny /
# cnn_real_tiny are the true-ViT and ResNet-style fixtures added that day.
FIXTURES = ["mlp_tiny", "vit_tiny", "cnn_tiny", "ext_tiny",
            "vit_real_tiny", "cnn_real_tiny", "seg_tiny"]

OP_RMSE_RE = re.compile(r"^\s*op\d+\s+(.+?)\s+rmse=([0-9.eE+-]+)\s+"
                        r"maxabs=([0-9.eE+-]+)\s*$", re.MULTILINE)
FINAL_RE = re.compile(r"final output: max_abs_err=([0-9.eE+-]+)\s+"
                      r"rel_err=([0-9.eE+-]+)")


@dataclass
class Result:
    label: str
    passed: bool
    message: str


def check_fixture(name: str) -> Result:
    """Recompile one fixture and gate on self-check rel-err + geometries."""
    fdir = FIXTURES_DIR / name
    onnx_path = fdir / f"{name}.onnx"
    meta_path = fdir / "meta.json"
    input_path = fdir / "input.f32le"
    for p in (onnx_path, meta_path, input_path):
        if not p.exists():
            return Result(name, False, f"missing fixture file {p}")

    meta = json.loads(meta_path.read_text())
    input_dims = [int(d) for d in meta["input_dims"]]
    x = np.fromfile(input_path, dtype="<f4")
    if x.size != int(np.prod(input_dims)):
        return Result(name, False,
                      f"input.f32le has {x.size} elements, meta.json says "
                      f"{input_dims} ({int(np.prod(input_dims))})")
    x = x.reshape(input_dims)

    with tempfile.TemporaryDirectory(prefix=f"nxgraph-fidelity-{name}-") as td:
        tmp = pathlib.Path(td)
        npy_path = tmp / "input.npy"
        np.save(npy_path, x.astype(np.float32))
        out_path = tmp / f"{name}.nxgraph"

        proc = subprocess.run(
            [sys.executable, str(COMPILER), str(onnx_path), str(out_path),
             "--emit-input", str(npy_path)],
            cwd=REPO_ROOT, capture_output=True, text=True)
        if proc.returncode != 0:
            tail = "\n".join((proc.stdout + proc.stderr).splitlines()[-8:])
            return Result(name, False,
                          f"compiler exited rc={proc.returncode}:\n{tail}")

        # ── (1) Per-matmul RMSE + final relative error ─────────────
        ops = OP_RMSE_RE.findall(proc.stdout)
        m = FINAL_RE.search(proc.stdout)
        if m is None:
            return Result(name, False,
                          "could not parse final rel_err from compiler "
                          f"output:\n{proc.stdout[-400:]}")
        max_abs, rel = float(m.group(1)), float(m.group(2))
        msgs = []
        if ops:
            worst = max(ops, key=lambda o: float(o[1]))
            msgs.append(f"{len(ops)} matmul-class op(s), worst rmse="
                        f"{float(worst[1]):.3e} ({worst[0].strip()})")
        msgs.append(f"rel_err={rel:.3e} (gate {REL_ERR_GATE:g})")
        if rel > REL_ERR_GATE:
            return Result(name, False, "; ".join(msgs))

        # ── (2) Geometry padding contract ──────────────────────────
        geom_path = tmp / f"{name}.geometries.json"
        geoms = json.loads(geom_path.read_text()).get("geometries", [])
        bad = [(g["rows"], g["cols"]) for g in geoms
               if g["cols"] % 32 != 0 or g["rows"] % 32 != 0
               or g["rows"] > 8192]
        if bad:
            return Result(name, False,
                          f"geometry contract violated: {bad}")
        msgs.append(f"{len(geoms)} geometr{'ies' if len(geoms) != 1 else 'y'}"
                    f" ok (cols%32, rows%32, rows<=8192)")

    return Result(name, True, "; ".join(msgs))


def main() -> int:
    print("NXGraph compiler fidelity smoke test")
    print("=" * 70)
    all_passed = True
    for name in FIXTURES:
        r = check_fixture(name)
        status = "PASS" if r.passed else "FAIL"
        print(f"  {status:4s}  {r.label:14s}  {r.message}")
        if not r.passed:
            all_passed = False
    print("=" * 70)
    print("RESULT:", "all fixtures pass" if all_passed else "FAILURES")
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
