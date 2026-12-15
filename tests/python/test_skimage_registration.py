"""Tests for skimage.registration on MicroPython.

Mirrors test_skimage.py: runs on host CPython via run_python_tests.sh which
loads micropython_port/skimage.py as a plain Python module. The _skaccel
native module is unavailable on the host, so the pure-Python fallback path
is what's exercised here.
"""
import sys
import math

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import skimage


# ─── helpers ─────────────────────────────────────────────────────────────────

def _shift_back(img, dy, dx):
    """Build a new image with `mov[r][c] = img[r+dy][c+dx]`. With clamped
    boundary; pixels outside the image map to the nearest valid index.

    This is the construction the algorithm convention uses: the returned image
    is `img` translated such that registering it onto `img` via
    `moving(x + u) = reference(x)` recovers shift `(dy, dx)`.
    """
    rows = len(img)
    cols = len(img[0])
    out = [[0] * cols for _ in range(rows)]
    for r in range(rows):
        for c in range(cols):
            sr = r + dy
            sc = c + dx
            if sr < 0:
                sr = 0
            elif sr >= rows:
                sr = rows - 1
            if sc < 0:
                sc = 0
            elif sc >= cols:
                sc = cols - 1
            out[r][c] = img[sr][sc]
    return out


def _random_image(rows, cols, seed=0xC0FFEE):
    """Deterministic LCG-based pseudo-random uint8 image."""
    state = seed & 0xFFFFFFFF
    img = [[0] * cols for _ in range(rows)]
    for r in range(rows):
        for c in range(cols):
            state = (state * 1103515245 + 12345) & 0xFFFFFFFF
            img[r][c] = (state >> 8) & 0xFF
    return img


def _ramp(rows, cols):
    """Smooth linear ramp; ideal for TV-L1 because spatial gradient is
    constant so linearisation is exact."""
    return [[float(c * 20) for c in range(cols)] for _ in range(rows)]


def _sinusoidal(rows, cols, phase_y=0.0, phase_x=0.0):
    """Smooth sinusoidal pattern. Used for sub-pixel shift recovery."""
    img = [[0.0] * cols for _ in range(rows)]
    for r in range(rows):
        for c in range(cols):
            img[r][c] = (0.5 + 0.5 * math.cos(2.0 * math.pi * (c + phase_x) / cols * 2.0)
                         * math.cos(2.0 * math.pi * (r + phase_y) / rows * 2.0))
    return img


# ─── phase_cross_correlation ────────────────────────────────────────────────

def test_phase_cross_correlation_integer_shift_recovered():
    ref = _random_image(16, 16, seed=42)
    # Construct moving such that `moving[r][c] = ref[r+3][c+5]`. By the
    # convention `moving(x + u) = reference(x)`, the recovered shift is
    # (dy, dx) = (3, 5).
    mov = _shift_back(ref, 3, 5)
    (sy, sx), err, phd = skimage.registration.phase_cross_correlation(ref, mov)
    assert int(round(sy)) == 3, "expected dy=3, got %s" % sy
    assert int(round(sx)) == 5, "expected dx=5, got %s" % sx
    assert 0.0 <= err <= 1.0, "error out of [0, 1]: %f" % err


def test_phase_cross_correlation_zero_shift():
    ref = _random_image(16, 16, seed=7)
    (sy, sx), err, _ = skimage.registration.phase_cross_correlation(ref, ref)
    assert int(round(sy)) == 0
    assert int(round(sx)) == 0
    # Error of zero-shift on identical images should be ~0.
    assert err < 1e-3, "expected near-zero error, got %f" % err


def test_phase_cross_correlation_opposite_direction_shifts():
    ref = _random_image(16, 16, seed=99)
    # Negative shifts.
    mov = _shift_back(ref, -2, -4)
    (sy, sx), _, _ = skimage.registration.phase_cross_correlation(ref, mov)
    assert int(round(sy)) == -2
    assert int(round(sx)) == -4
    # Positive shifts.
    mov = _shift_back(ref, 4, 2)
    (sy, sx), _, _ = skimage.registration.phase_cross_correlation(ref, mov)
    assert int(round(sy)) == 4
    assert int(round(sx)) == 2


def test_phase_cross_correlation_upsample_subpixel():
    # Sinusoidal pattern with a known sub-pixel phase difference. The
    # registration must recover dy=0.5, dx=1.25 to within ±0.5 pixel.
    ref = _sinusoidal(16, 16, phase_y=0.0, phase_x=0.0)
    mov = _sinusoidal(16, 16, phase_y=0.5, phase_x=1.25)
    (sy, sx), _, _ = skimage.registration.phase_cross_correlation(ref, mov,
                                                                   upsample_factor=4)
    # The sinusoidal cos((c+phase_x)·...) means mov samples ref translated
    # by -phase_x in x; so registration should recover dx = +1.25 (note the
    # sign carried by the convention).
    assert abs(sy - 0.5) < 0.5, "expected dy≈0.5, got %f" % sy
    assert abs(sx - 1.25) < 0.5, "expected dx≈1.25, got %f" % sx


def test_phase_cross_correlation_shape_mismatch_rejected():
    a = [[0] * 4 for _ in range(4)]
    b = [[0] * 4 for _ in range(8)]
    failed = False
    try:
        skimage.registration.phase_cross_correlation(a, b)
    except ValueError:
        failed = True
    assert failed, "expected ValueError on shape mismatch"


# ─── optical_flow_tvl1 ──────────────────────────────────────────────────────

def test_optical_flow_tvl1_identical_images_zero_flow():
    img = _ramp(8, 8)
    fy, fx = skimage.registration.optical_flow_tvl1(img, img,
                                                     num_warp=3, num_iter=5)
    assert len(fy) == 8 and len(fx) == 8
    max_y = 0.0
    max_x = 0.0
    for r in range(8):
        for c in range(8):
            if abs(fy[r][c]) > max_y:
                max_y = abs(fy[r][c])
            if abs(fx[r][c]) > max_x:
                max_x = abs(fx[r][c])
    assert max_y < 0.1, "expected flow_y≈0 on identical images, got %f" % max_y
    assert max_x < 0.1, "expected flow_x≈0 on identical images, got %f" % max_x


def test_optical_flow_tvl1_horizontal_shift_recovered():
    # Smooth ramp + 1-pixel shift in x. Convention: mov[r][c] = ref[r][c+1]
    # registers as flow_x ≈ -1 (because moving(x + u) = reference(x) → u=-1).
    # Tolerance per spec: ±0.5 px.
    img = _ramp(12, 12)
    mov = _shift_back(img, 0, 1)
    fy, fx = skimage.registration.optical_flow_tvl1(img, mov,
                                                     num_warp=10, num_iter=10,
                                                     lambda_=0.5)
    # Check central pixel (avoid border effects from clamped sampling).
    cx = fx[6][6]
    cy = fy[6][6]
    assert abs(cx - (-1.0)) < 0.5, "expected flow_x≈-1, got %f" % cx
    assert abs(cy) < 0.5, "expected flow_y≈0, got %f" % cy


def test_optical_flow_tvl1_returns_correct_shape():
    img = _ramp(6, 8)
    fy, fx = skimage.registration.optical_flow_tvl1(img, img,
                                                     num_warp=2, num_iter=3)
    assert len(fy) == 6
    assert len(fy[0]) == 8
    assert len(fx) == 6
    assert len(fx[0]) == 8


def test_optical_flow_tvl1_rejects_shape_mismatch():
    a = [[0.0] * 4 for _ in range(4)]
    b = [[0.0] * 4 for _ in range(8)]
    failed = False
    try:
        skimage.registration.optical_flow_tvl1(a, b, num_warp=1, num_iter=1)
    except ValueError:
        failed = True
    assert failed, "expected ValueError on shape mismatch"


if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print('  ' + name + ' OK')
    print('all skimage registration tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_skimage_registration')
