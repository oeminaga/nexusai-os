"""Nearest-neighbour Resize lowering (OP_RESIZE_NEAREST, 2026-12-09).

Run: python3 -m pytest tests/python/test_onnx_to_nxgraph_resize.py -q
"""

from __future__ import annotations

import pathlib
import sys

import numpy as np
import onnx
import onnxruntime as ort
import pytest
from onnx import TensorProto, helper

REPO = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
sys.path.insert(0, str(REPO / "tests" / "python"))

import onnx_to_nxgraph as nx  # noqa: E402
from test_onnx_to_nxgraph_vit import _init, _resize_inits, _save  # noqa: E402

DET = REPO / "tests" / "fixtures" / "det"


def _node(**attrs):
    return helper.make_node("Resize", ["x", "ROI", "SC"], ["y"], name="up",
                            **attrs)


GOOD = dict(mode="nearest", coordinate_transformation_mode="asymmetric",
            nearest_mode="floor")


def test_nearest_2x_emits_op_and_matches_onnxruntime(tmp_path):
    path = _save(tmp_path, "rn", [_node(**GOOD)],
                 _resize_inits([1, 1, 2, 2]), [1, 3, 2, 2], [1, 3, 4, 4])
    comp, _ = nx.compile_model(path, tmp_path / "o.nxgraph", "rn")
    assert [(o.opcode, o.attrs[0]) for o in comp.ops] == [
        (nx.OP_RESIZE_NEAREST, 0)]
    x = np.arange(12, dtype=np.float32).reshape(1, 3, 2, 2)
    ok, got = nx.self_check(comp, x)
    want = ort.InferenceSession(str(path)).run(None, {"x": x})[0]
    np.testing.assert_array_equal(got.reshape(want.shape), want)
    assert ok


@pytest.mark.parametrize("attrs,msg", [
    (dict(mode="nearest"), "asymmetric"),  # ONNX defaults: half_pixel
    (dict(mode="nearest", coordinate_transformation_mode="asymmetric",
          nearest_mode="round_prefer_floor"), "floor"),
    (dict(mode="nearest", coordinate_transformation_mode="half_pixel",
          nearest_mode="floor"), "asymmetric"),
])
def test_other_nearest_variants_refused(tmp_path, attrs, msg):
    path = _save(tmp_path, "rn_bad", [_node(**attrs)],
                 _resize_inits([1, 1, 2, 2]), [1, 3, 2, 2], [1, 3, 4, 4])
    with pytest.raises(nx.CompileError, match=rf"Resize 'up'.*{msg}"):
        nx.compile_model(path, tmp_path / "o.nxgraph", "rn_bad")


def test_detector_with_upsample_converts_and_matches_onnxruntime(tmp_path):
    src = DET / "tiny_det_up.onnx"
    comp, dims = nx.compile_model(src, tmp_path / "o.nxgraph", "tiny_det_up")
    assert nx.OP_RESIZE_NEAREST in [o.opcode for o in comp.ops]
    x = np.fromfile(DET / "img0_input.bin", np.float32).reshape(tuple(dims))
    _, got = nx.self_check(comp, x)
    want = ort.InferenceSession(str(src)).run(None, {"x": x})[0]
    np.testing.assert_allclose(got.reshape(want.shape), want, atol=1e-4)
