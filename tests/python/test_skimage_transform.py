"""Tests for skimage.transform + skimage.feature on MicroPython.

Mirrors test_skimage.py: runs on host CPython via run_python_tests.sh which
loads micropython_port/skimage.py as a plain Python module. The _skaccel
native module is unavailable on the host, so the pure-Python fallback path
is what's exercised here.
"""
import sys

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import skimage


# ─── helpers ─────────────────────────────────────────────────────────────────

def _checker(rows, cols):
    """A small high-contrast pattern for round-trip tests."""
    return [[(255 if ((r // 2) + (c // 2)) & 1 else 0) for c in range(cols)] for r in range(rows)]


def _ramp(rows, cols):
    return [[((r * 17 + c * 23) & 0xff) for c in range(cols)] for r in range(rows)]


# ─── transform.resize / rescale ─────────────────────────────────────────────

def test_resize_doubles_then_halves_round_trip():
    img = _ramp(8, 8)
    big = skimage.transform.resize(img, (16, 16))
    small = skimage.transform.resize(big, (8, 8))
    # Tolerance: bilinear up + bilinear down loses high-frequency content.
    err = 0
    n = 0
    for r in range(8):
        for c in range(8):
            err += abs(small[r][c] - img[r][c])
            n += 1
    avg = err / n
    assert avg < 25.0, "resize round-trip avg error too high: %f" % avg


def test_rescale_half_then_double_preserves_structure():
    img = _checker(12, 12)
    half = skimage.transform.rescale(img, 0.5)
    back = skimage.transform.rescale(half, 2.0)
    # Shape preservation modulo rounding.
    assert len(back) == 12
    assert len(back[0]) == 12
    # Pearson-ish correlation: sign agreement on (px - 128) for the strongest
    # corners of the original. We check that the global mean is roughly the
    # same.
    def mean(im):
        s = 0.0
        n = 0
        for r in range(len(im)):
            for c in range(len(im[0])):
                s += im[r][c]
                n += 1
        return s / n
    assert abs(mean(back) - mean(img)) < 30.0


def test_rescale_tuple_scale():
    img = _ramp(6, 8)
    out = skimage.transform.rescale(img, (2.0, 0.5))
    assert len(out) == 12
    assert len(out[0]) == 4


# ─── transform.rotate ───────────────────────────────────────────────────────

def test_rotate_zero_is_identity():
    img = _ramp(7, 7)
    out = skimage.transform.rotate(img, 0.0)
    for r in range(7):
        for c in range(7):
            assert abs(out[r][c] - img[r][c]) <= 1, (
                "zero-rotation differs at (%d,%d): %d vs %d" % (r, c, out[r][c], img[r][c]))


def test_rotate_360_close_to_identity():
    img = _ramp(8, 8)
    out = skimage.transform.rotate(img, 360.0)
    err = 0
    for r in range(8):
        for c in range(8):
            err += abs(out[r][c] - img[r][c])
    # Two passes of bilinear sampling at the edges accumulates small error.
    assert err / 64.0 < 5.0, "360-rotation drift too high: %f" % (err / 64.0)


def test_rotate_180_flips_image():
    # Use a clear top/bottom asymmetry: top row 255, bottom row 0.
    h, w = 5, 5
    img = [[(255 if r == 0 else 0) for _ in range(w)] for r in range(h)]
    out = skimage.transform.rotate(img, 180.0)
    # After 180° the bright row should be at the bottom.
    top_brightness = sum(out[0])
    bot_brightness = sum(out[h - 1])
    assert bot_brightness > top_brightness, (
        "180° did not flip top↔bottom: top=%d bot=%d" % (top_brightness, bot_brightness))


# ─── transform.warp ─────────────────────────────────────────────────────────

def test_warp_identity_matrix():
    img = _ramp(6, 6)
    identity = [[1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0]]
    out = skimage.transform.warp(img, identity)
    for r in range(6):
        for c in range(6):
            assert out[r][c] == img[r][c], (
                "identity warp altered (%d,%d): %d vs %d" % (r, c, out[r][c], img[r][c]))


def test_warp_translation_inverse_matrix():
    img = _ramp(6, 6)
    # Inverse: input_x = output_x + 1 → so output(x,y) = input(x+1, y) when in-range.
    matrix = [1.0, 0.0, 1.0,
              0.0, 1.0, 0.0,
              0.0, 0.0, 1.0]
    out = skimage.transform.warp(img, matrix)
    for r in range(6):
        for c in range(5):
            assert out[r][c] == img[r][c + 1], (
                "translation warp wrong at (%d,%d): %d vs %d" % (r, c, out[r][c], img[r][c + 1]))


# ─── feature.canny ──────────────────────────────────────────────────────────

def test_canny_step_image_finds_edge():
    # Vertical step edge: left half 0, right half 255.
    w, h = 12, 8
    img = [[(0 if c < w // 2 else 255) for c in range(w)] for _ in range(h)]
    edges = skimage.feature.canny(img, sigma=1.0)
    # Expect at least one strong edge pixel near the centre column.
    found = False
    for r in range(1, h - 1):
        for c in range(w // 2 - 2, w // 2 + 2):
            if edges[r][c] == 255:
                found = True
                break
        if found:
            break
    assert found, "canny missed the step edge"


def test_canny_uniform_image_no_edges():
    img = [[100] * 8 for _ in range(8)]
    edges = skimage.feature.canny(img, sigma=1.0)
    for r in range(8):
        for c in range(8):
            assert edges[r][c] == 0, "spurious edge at (%d,%d)" % (r, c)


def test_canny_explicit_thresholds():
    w, h = 10, 6
    img = [[(0 if c < w // 2 else 255) for c in range(w)] for _ in range(h)]
    edges = skimage.feature.canny(img, sigma=1.0, low_threshold=20, high_threshold=80)
    # Should have edges.
    total = sum(sum(row) for row in edges)
    assert total > 0


# ─── feature.corner_harris / corner_peaks ───────────────────────────────────

def test_corner_harris_peaks_on_l_shape():
    # An L-shape has strong corner responses at the outside bends. We check
    # that *some* corner-like pixel of the L-tip area produces a much
    # stronger response than a pixel deep in a flat region.
    h, w = 14, 14
    img = [[0 for _ in range(w)] for _ in range(h)]
    # Vertical bar
    for r in range(3, 11):
        for c in range(3, 5):
            img[r][c] = 255
    # Horizontal bar
    for r in range(3, 5):
        for c in range(3, 11):
            img[r][c] = 255
    response = skimage.feature.corner_harris(img, sigma=1.0, k=0.05)
    # Sample one of the outside corners (end of vertical bar, around (10,3)).
    corner_resp = response[10][3]
    # And a flat-region pixel.
    flat_resp = response[7][12]
    assert corner_resp > 1000.0, "corner response too low: %f" % corner_resp
    assert corner_resp > flat_resp * 5.0, (
        "corner response (%f) not dominant over flat region (%f)" % (corner_resp, flat_resp))


def test_corner_peaks_returns_list_of_rc():
    # Two well-separated bright dots → two peaks.
    h, w = 14, 14
    img = [[0 for _ in range(w)] for _ in range(h)]
    # Cross at (3,3)
    img[3][3] = 255
    img[2][3] = 255; img[4][3] = 255
    img[3][2] = 255; img[3][4] = 255
    # Cross at (10, 10)
    img[10][10] = 255
    img[9][10] = 255; img[11][10] = 255
    img[10][9] = 255; img[10][11] = 255
    response = skimage.feature.corner_harris(img, sigma=0.8, k=0.05)
    peaks = skimage.feature.corner_peaks(response, min_distance=2, threshold_rel=0.1)
    assert isinstance(peaks, list)
    assert len(peaks) >= 1, "expected at least one corner peak"
    for (r, c) in peaks:
        assert 0 <= r < h
        assert 0 <= c < w


def test_corner_peaks_min_distance_suppresses_neighbours():
    # Constant response surface with a single hot ridge — min_distance should
    # collapse it to a single peak.
    h, w = 8, 8
    response = [[0.0 for _ in range(w)] for _ in range(h)]
    # Three peaks all within min_distance=3 of each other.
    response[2][2] = 1.0
    response[2][3] = 0.9
    response[3][2] = 0.85
    peaks = skimage.feature.corner_peaks(response, min_distance=3, threshold_rel=0.5)
    assert len(peaks) == 1, "expected 1 peak after suppression, got %d" % len(peaks)
    assert peaks[0] == (2, 2)


def test_corner_peaks_empty_on_uniform_response():
    response = [[0.0] * 5 for _ in range(5)]
    peaks = skimage.feature.corner_peaks(response, min_distance=1, threshold_rel=0.1)
    assert peaks == []


if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print('  ' + name + ' OK')
    print('all skimage transform/feature tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_skimage_transform')
