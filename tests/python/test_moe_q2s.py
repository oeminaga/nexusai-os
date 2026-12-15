"""Round-trip and wire-contract tests for the Q2S 2-bit superblock format
(tools/pack_llm_v2.py, 2026-11-07).

The kernel decodes these bytes with `w = d * ss[s] * code + m` in f32; the
tests pin the byte layout, the error bound, and the edge cases the decode
must reproduce exactly.
"""
import importlib.util
import pathlib

import numpy as np

_ROOT = pathlib.Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("pack_llm_v2", _ROOT / "tools" / "pack_llm_v2.py")
pack_llm_v2 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(pack_llm_v2)

quantize_q2s_rows = pack_llm_v2.quantize_q2s_rows
dequantize_q2s_rows = pack_llm_v2.dequantize_q2s_rows


def test_wire_size_contract():
    rng = np.random.default_rng(42)
    x = rng.standard_normal((8, 512), dtype=np.float32)
    buf = quantize_q2s_rows(x)
    assert len(buf) == 8 * (512 // 256) * 78


def test_roundtrip_error_bound():
    rng = np.random.default_rng(7)
    x = rng.standard_normal((64, 2048), dtype=np.float32) * 0.02
    back = dequantize_q2s_rows(quantize_q2s_rows(x), 64, 2048)
    err = np.abs(back - x)
    # Per-sub-block quantum is d*sc; rounding halves it.
    # Loose global bound: 1/6 of the per-superblock range, plus f16 slack.
    sb_range = (x.reshape(64, -1).max(axis=1) - x.reshape(64, -1).min(axis=1))
    assert (err <= (sb_range[:, None] / 6 + 1e-3)).all()
    # 2-bit scalar quantization of a Gaussian has a THEORETICAL floor near
    # rel_rms 0.34 (Max-Lloyd, 4 levels); the least-squares refit lands
    # ~0.36 vs 0.39 for plain range-covering (measured 2026-11-07).  Pin the
    # refit's gain; model-level quality is gated by perplexity, not by
    # per-weight error (Q2_K gate: PPL 16.67 → 20.43).
    rel = np.linalg.norm(back - x) / np.linalg.norm(x)
    assert 0.30 < rel < 0.385, f"rel_rms {rel:.4f} outside the expected 2-bit band"


def test_flat_superblock_is_exact():
    x = np.full((2, 256), 1.25, dtype=np.float32)
    back = dequantize_q2s_rows(quantize_q2s_rows(x), 2, 256)
    np.testing.assert_allclose(back, np.float16(1.25).astype(np.float32), rtol=0, atol=0)


def test_negative_min_preserved():
    x = np.full((1, 256), -0.75, dtype=np.float32)
    x[0, 100] = 0.5
    back = dequantize_q2s_rows(quantize_q2s_rows(x), 1, 256)
    assert back[0, :100].min() < 0  # min side survives
    assert back[0, 100] > 0.4


def test_deterministic_bytes():
    rng = np.random.default_rng(3)
    x = rng.standard_normal((4, 1024), dtype=np.float32)
    assert quantize_q2s_rows(x) == quantize_q2s_rows(x)


def test_rejects_odd_cols():
    try:
        quantize_q2s_rows(np.zeros((2, 100), dtype=np.float32))
    except SystemExit:
        return
    raise AssertionError("cols % 256 != 0 must fail loudly")
