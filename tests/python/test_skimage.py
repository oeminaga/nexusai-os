"""Tests for skimage on MicroPython.

These run on the host CPython interpreter via `run_python_tests.sh`,
which loads the MicroPython source files as plain Python modules. The
_skaccel module is unavailable on the host, so the pure-Python
fallback path is what's exercised here.
"""
import sys

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import skimage


# ─── filters ─────────────────────────────────────────────────────────────────

def test_gaussian_smooths_step():
    # Synthetic step edge: left half 0, right half 255.
    w, h = 16, 4
    img = [[(0 if x < w // 2 else 255) for x in range(w)] for _ in range(h)]
    out = skimage.filters.gaussian(img, sigma=2.0)
    # The peak gradient before and after smoothing.
    def max_diff(im):
        m = 0
        for r in range(h):
            for c in range(1, w):
                d = abs(im[r][c] - im[r][c - 1])
                if d > m:
                    m = d
        return m
    pre = max_diff(img)
    post = max_diff(out)
    assert pre == 255
    assert post < pre, "gaussian failed to reduce gradient: %d vs %d" % (post, pre)
    # The output remains uint8.
    for r in range(h):
        for c in range(w):
            assert 0 <= out[r][c] <= 255

def test_gaussian_uniform_image_unchanged():
    img = [[128] * 6 for _ in range(5)]
    out = skimage.filters.gaussian(img, sigma=1.0)
    for r in range(5):
        for c in range(6):
            assert abs(out[r][c] - 128) <= 1

def test_sobel_horizontal_edge():
    # Top half 0, bottom half 255 — horizontal edge.
    w, h = 6, 8
    img = [[(0 if r < h // 2 else 255) for _ in range(w)] for r in range(h)]
    out = skimage.filters.sobel(img)
    # Maximum gradient should be near the centre row (h//2 - 1 or h//2).
    mx = 0
    for r in range(h):
        for c in range(w):
            if out[r][c] > mx:
                mx = out[r][c]
    assert mx > 100, "sobel max %f too low" % mx
    # Top-left corner is in a flat region → small.
    assert out[0][0] < 20

def test_sobel_vertical_edge():
    # Left half 0, right half 255 — vertical edge.
    w, h = 8, 6
    img = [[(0 if c < w // 2 else 255) for c in range(w)] for _ in range(h)]
    out = skimage.filters.sobel(img)
    mx = 0
    for r in range(h):
        for c in range(w):
            if out[r][c] > mx:
                mx = out[r][c]
    assert mx > 100

def test_threshold_otsu_recovers_separator():
    # Bimodal image with values exclusively at 50 and 200. The optimal
    # between-class-variance threshold is achieved at the lower mode
    # (any T in [50, 200) cleanly separates the two classes).
    img = [[50, 50, 200, 200], [50, 200, 50, 200], [200, 50, 200, 50]]
    t = skimage.filters.threshold_otsu(img)
    assert 50 <= t < 200, "otsu returned %f" % t

def test_threshold_li_returns_finite():
    img = [[50, 50, 200, 200], [50, 200, 50, 200], [200, 50, 200, 50]]
    t = skimage.filters.threshold_li(img)
    # Li may converge anywhere between the two modes; just check it's reasonable.
    assert 30.0 < t < 220.0

def test_threshold_mean():
    img = [[10, 20, 30], [40, 50, 60]]
    t = skimage.filters.threshold_mean(img)
    expected = (10 + 20 + 30 + 40 + 50 + 60) / 6.0
    assert abs(t - expected) < 1e-3

def test_median_3x3():
    # Replace a single salt-and-pepper noise pixel.
    img = [
        [100, 100, 100, 100],
        [100, 100, 100, 100],
        [100, 100, 255, 100],
        [100, 100, 100, 100],
    ]
    out = skimage.filters.median(img)
    # Centre of the 255 spike must drop back to 100.
    assert out[2][2] == 100
    # Corners (boundary) reflect-padded — should remain at ~100.
    assert out[0][0] == 100


# ─── morphology ──────────────────────────────────────────────────────────────

def test_binary_erosion_shrinks_block():
    # 4x4 solid block surrounded by zeros — erosion should leave 2x2.
    img = [
        [0, 0, 0, 0, 0, 0],
        [0, 1, 1, 1, 1, 0],
        [0, 1, 1, 1, 1, 0],
        [0, 1, 1, 1, 1, 0],
        [0, 1, 1, 1, 1, 0],
        [0, 0, 0, 0, 0, 0],
    ]
    out = skimage.morphology.binary_erosion(img)
    expected = [
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 0, 1, 1, 0, 0],
        [0, 0, 1, 1, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
    ]
    assert out == expected

def test_binary_dilation_grows_point():
    img = [
        [0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0],
        [0, 0, 1, 0, 0],
        [0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0],
    ]
    out = skimage.morphology.binary_dilation(img)
    expected = [
        [0, 0, 0, 0, 0],
        [0, 1, 1, 1, 0],
        [0, 1, 1, 1, 0],
        [0, 1, 1, 1, 0],
        [0, 0, 0, 0, 0],
    ]
    assert out == expected

def test_binary_opening_idempotent_on_block():
    img = [
        [0, 0, 0, 0, 0],
        [0, 1, 1, 1, 0],
        [0, 1, 1, 1, 0],
        [0, 1, 1, 1, 0],
        [0, 0, 0, 0, 0],
    ]
    out1 = skimage.morphology.binary_opening(img)
    out2 = skimage.morphology.binary_opening(out1)
    assert out1 == out2

def test_binary_closing_idempotent_on_hole():
    img = [
        [1, 1, 1, 1, 1],
        [1, 1, 1, 1, 1],
        [1, 1, 0, 1, 1],
        [1, 1, 1, 1, 1],
        [1, 1, 1, 1, 1],
    ]
    out1 = skimage.morphology.binary_closing(img)
    out2 = skimage.morphology.binary_closing(out1)
    assert out1 == out2
    # The single-pixel hole should have been filled.
    assert out1[2][2] == 1

def test_skeletonize_line():
    img = [
        [0, 0, 0, 0, 0, 0],
        [1, 1, 1, 1, 1, 1],
        [1, 1, 1, 1, 1, 1],
        [1, 1, 1, 1, 1, 1],
        [0, 0, 0, 0, 0, 0],
    ]
    sk = skimage.morphology.skeletonize(img)
    # Skeleton should be a thin line (at most 1 pixel thick across rows).
    for c in range(6):
        col_sum = sum(sk[r][c] for r in range(5))
        assert col_sum <= 2  # at most a couple pixels


# ─── measure ─────────────────────────────────────────────────────────────────

def test_label_4_blobs_4connectivity():
    # 4 separated 1-pixel "blobs" → 4 components.
    img = [
        [1, 0, 0, 0, 1],
        [0, 0, 0, 0, 0],
        [0, 0, 1, 0, 0],
        [0, 0, 0, 0, 0],
        [1, 0, 0, 0, 0],
    ]
    lbl, n = skimage.measure.label(img, connectivity=1)
    assert n == 4
    labels_seen = set()
    for r in range(5):
        for c in range(5):
            if lbl[r][c]:
                labels_seen.add(lbl[r][c])
    assert labels_seen == {1, 2, 3, 4}

def test_label_diagonal_8connectivity():
    # Diagonal pixels are connected only under 8-connectivity.
    img = [
        [1, 0, 0],
        [0, 1, 0],
        [0, 0, 1],
    ]
    _, n4 = skimage.measure.label(img, connectivity=1)
    _, n8 = skimage.measure.label(img, connectivity=2)
    assert n4 == 3
    assert n8 == 1

def test_regionprops_rectangle():
    # 3x4 rectangle starting at (1, 2).
    img = [[0] * 8 for _ in range(6)]
    for r in range(1, 4):
        for c in range(2, 6):
            img[r][c] = 1
    lbl, n = skimage.measure.label(img)
    assert n == 1
    rps = skimage.measure.regionprops(lbl)
    assert len(rps) == 1
    p = rps[0]
    assert p.area == 12  # 3x4
    # Centroid: rows 1..3 mean=2, cols 2..5 mean=3.5
    assert abs(p.centroid[0] - 2.0) < 1e-3
    assert abs(p.centroid[1] - 3.5) < 1e-3
    assert p.bbox == (1, 2, 4, 6)
    # Eccentricity of a non-square rectangle is positive.
    assert p.eccentricity > 0.0

def test_regionprops_square_low_eccentricity():
    img = [
        [0, 0, 0, 0],
        [0, 1, 1, 0],
        [0, 1, 1, 0],
        [0, 0, 0, 0],
    ]
    lbl, n = skimage.measure.label(img)
    assert n == 1
    rps = skimage.measure.regionprops(lbl)
    p = rps[0]
    assert p.area == 4
    # Square should have eccentricity ~0.
    assert p.eccentricity < 0.1


# ─── exposure ────────────────────────────────────────────────────────────────

def test_equalize_hist_broadens_range():
    # Low-contrast image, all pixels in 100..120.
    img = [[100 + (r * 4 + c) % 20 for c in range(5)] for r in range(5)]
    out = skimage.exposure.equalize_hist(img)
    # Output must span a wider range than input.
    in_min = min(min(row) for row in img)
    in_max = max(max(row) for row in img)
    out_min = min(min(row) for row in out)
    out_max = max(max(row) for row in out)
    assert (in_max - in_min) <= 20
    assert (out_max - out_min) >= 200

def test_rescale_intensity_known_range():
    img = [[10, 50, 90], [50, 90, 10]]
    out = skimage.exposure.rescale_intensity(img, in_range=(10, 90), out_range=(0, 255))
    # 10 → 0, 50 → 127.5, 90 → 255
    assert abs(out[0][0] - 0.0) < 1e-3
    assert abs(out[0][2] - 255.0) < 1e-3
    assert abs(out[0][1] - 127.5) < 1.0

def test_adjust_gamma_identity_at_one():
    # Gamma=1 must be (almost) identity for uint8 input.
    img = [[0, 64, 128, 192, 255]]
    out = skimage.exposure.adjust_gamma(img, gamma=1.0)
    for c in range(5):
        assert abs(out[0][c] - img[0][c]) <= 1

def test_adjust_gamma_below_one_brightens():
    img = [[64, 128, 192]]
    out = skimage.exposure.adjust_gamma(img, gamma=0.5)
    # gamma < 1 → output brighter.
    for c in range(3):
        assert out[0][c] >= img[0][c]


# ─── color ───────────────────────────────────────────────────────────────────

def test_rgb2gray_matches_bt601():
    # Single pixel RGB image: pure red.
    img = [[(255, 0, 0)]]
    g = skimage.color.rgb2gray(img)
    expected = 0.299 * 255.0
    assert abs(g[0][0] - expected) < 1e-3
    # White → 255.
    img = [[(255, 255, 255)]]
    g = skimage.color.rgb2gray(img)
    assert abs(g[0][0] - 255.0) < 1e-3

def test_rgb2hsv_pure_colors():
    # Pure red in [0,1]: H=0, S=1, V=1.
    img = [[(1.0, 0.0, 0.0)]]
    hsv = skimage.color.rgb2hsv(img)
    h, s, v = hsv[0][0]
    assert abs(h) < 1e-3
    assert abs(s - 1.0) < 1e-3
    assert abs(v - 1.0) < 1e-3
    # Pure green: H=1/3.
    img = [[(0.0, 1.0, 0.0)]]
    hsv = skimage.color.rgb2hsv(img)
    h, s, v = hsv[0][0]
    assert abs(h - (1.0 / 3.0)) < 1e-3
    # Pure blue: H=2/3.
    img = [[(0.0, 0.0, 1.0)]]
    hsv = skimage.color.rgb2hsv(img)
    h, s, v = hsv[0][0]
    assert abs(h - (2.0 / 3.0)) < 1e-3

def test_rgb_hsv_round_trip():
    pixels = [
        (0.2, 0.5, 0.8),
        (0.9, 0.1, 0.3),
        (0.4, 0.7, 0.6),
        (0.0, 0.0, 0.0),
        (1.0, 1.0, 1.0),
        (0.5, 0.5, 0.5),
    ]
    img = [[p for p in pixels]]
    hsv = skimage.color.rgb2hsv(img)
    rgb = skimage.color.hsv2rgb(hsv)
    for c in range(len(pixels)):
        for ch in range(3):
            assert abs(rgb[0][c][ch] - pixels[c][ch]) < 1e-3, \
                "channel %d of pixel %d round-trip failed: %f vs %f" % (
                    ch, c, rgb[0][c][ch], pixels[c][ch])


if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print('  ' + name + ' OK')
    print('all skimage tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_skimage')
