"""Tests for skimage.segmentation on MicroPython.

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

def _unique_count(labels):
    seen = []
    for row in labels:
        for v in row:
            if v not in seen:
                seen.append(v)
    return len(seen)


def _quadrants_rgb(n):
    img = []
    for r in range(n):
        row = []
        for c in range(n):
            if r < n // 2 and c < n // 2:
                row.append((255, 0, 0))
            elif r < n // 2:
                row.append((0, 255, 0))
            elif c < n // 2:
                row.append((0, 0, 255))
            else:
                row.append((255, 255, 255))
        img.append(row)
    return img


def _bright_disk(n):
    img = [[0] * n for _ in range(n)]
    cy = n / 2.0
    cx = n / 2.0
    rad = n * 0.25
    for r in range(n):
        for c in range(n):
            d = ((r - cy) ** 2 + (c - cx) ** 2) ** 0.5
            if d <= rad:
                img[r][c] = 255
    return img, cy, cx, rad


def _iou(mask, gt):
    n = len(mask)
    inter = 0
    union = 0
    for r in range(n):
        for c in range(len(mask[0])):
            a = bool(mask[r][c])
            b = bool(gt[r][c])
            if a and b:
                inter += 1
            if a or b:
                union += 1
    return (inter / union) if union else 0.0


# ─── watershed ──────────────────────────────────────────────────────────────

def test_watershed_two_marker_two_regions():
    # Ridge in the middle column separates left from right.
    rows, cols = 5, 9
    img = [[0] * cols for _ in range(rows)]
    for r in range(rows):
        for c in range(cols):
            d = abs(c - cols // 2)
            v = 200 - d * 50
            if v < 0:
                v = 0
            img[r][c] = v
    markers = [[0] * cols for _ in range(rows)]
    markers[2][0] = 1
    markers[2][cols - 1] = 2
    labels = skimage.segmentation.watershed(img, markers)
    assert len(labels) == rows
    assert len(labels[0]) == cols
    n_regions = _unique_count(labels)
    # Should be 2 regions (no zeros remaining).
    assert n_regions == 2, "expected 2 regions, got %d" % n_regions
    # Markers' own labels survive.
    assert labels[2][0] == 1
    assert labels[2][cols - 1] == 2


def test_watershed_three_markers_three_regions():
    rows, cols = 6, 9
    img = [[100] * cols for _ in range(rows)]
    markers = [[0] * cols for _ in range(rows)]
    markers[1][1] = 1
    markers[1][cols // 2] = 2
    markers[1][cols - 2] = 3
    labels = skimage.segmentation.watershed(img, markers)
    n_regions = _unique_count(labels)
    assert n_regions == 3, "expected 3 regions, got %d" % n_regions
    # Each marker should keep its label.
    assert labels[1][1] == 1
    assert labels[1][cols // 2] == 2
    assert labels[1][cols - 2] == 3


def test_watershed_mask_excludes_pixels():
    rows, cols = 4, 4
    img = [[100] * cols for _ in range(rows)]
    markers = [[0] * cols for _ in range(rows)]
    markers[0][0] = 1
    markers[rows - 1][cols - 1] = 2
    mask = [[1] * cols for _ in range(rows)]
    for r in range(rows):
        mask[r][2] = 0  # mask out a column
    labels = skimage.segmentation.watershed(img, markers, mask)
    for r in range(rows):
        assert labels[r][2] == 0, "masked column pixel should remain 0"


# ─── felzenszwalb ───────────────────────────────────────────────────────────

def test_felzenszwalb_four_quadrants_yields_about_four_segments():
    img = _quadrants_rgb(8)
    labels = skimage.segmentation.felzenszwalb(img, scale=50, sigma=0.0,
                                               min_size=2)
    n = _unique_count(labels)
    # Allow ±1 from upstream behaviour.
    assert 3 <= n <= 5, "expected ~4 segments, got %d" % n


def test_felzenszwalb_uniform_image_one_segment():
    rows, cols = 6, 6
    img = [[(50, 60, 70)] * cols for _ in range(rows)]
    labels = skimage.segmentation.felzenszwalb(img, scale=10, sigma=0.0,
                                               min_size=2)
    assert _unique_count(labels) == 1


def test_felzenszwalb_min_size_merges_small_components():
    # 4-quadrant fixture but with a very large min_size — small components
    # should be eaten by their neighbours, leaving fewer regions.
    img = _quadrants_rgb(6)
    big_min = 6 * 6  # everything below total goes into one
    labels = skimage.segmentation.felzenszwalb(img, scale=10, sigma=0.0,
                                               min_size=big_min)
    # The min_size pass walks *all* edges, so the entire image collapses.
    assert _unique_count(labels) == 1


# ─── slic ───────────────────────────────────────────────────────────────────

def test_slic_solid_quadrants_recovers_about_n_segments():
    img = _quadrants_rgb(12)
    labels = skimage.segmentation.slic(img, n_segments=4, compactness=20.0,
                                       max_num_iter=5)
    n = _unique_count(labels)
    # Allow some slack: SLIC may collapse or split regions slightly.
    assert 2 <= n <= 6, "expected ~4 segments, got %d" % n


def test_slic_returns_image_shaped_label_grid():
    img = _quadrants_rgb(8)
    labels = skimage.segmentation.slic(img, n_segments=4, compactness=10.0,
                                       max_num_iter=3)
    assert len(labels) == 8
    assert len(labels[0]) == 8
    for row in labels:
        for v in row:
            assert v >= 0


def test_slic_few_segments_gives_few_labels():
    # n_segments=1 → all pixels get the same cluster id.
    img = _quadrants_rgb(8)
    labels = skimage.segmentation.slic(img, n_segments=1, compactness=10.0,
                                       max_num_iter=2)
    assert _unique_count(labels) == 1


# ─── chan_vese ──────────────────────────────────────────────────────────────

def test_chan_vese_recovers_bright_disk():
    n = 24
    img, cy, cx, rad = _bright_disk(n)
    mask = skimage.segmentation.chan_vese(img, mu=0.1, lambda1=1, lambda2=1,
                                          max_num_iter=200, tol=1e-5,
                                          init_level_set='checkerboard')
    gt = [[1 if (((r - cy) ** 2 + (c - cx) ** 2) ** 0.5) <= rad else 0
           for c in range(n)] for r in range(n)]
    # Chan-Vese is symmetric in label polarity; accept either mask or its
    # complement, take the better IoU.
    inv = [[1 - mask[r][c] for c in range(n)] for r in range(n)]
    iou_a = _iou(mask, gt)
    iou_b = _iou(inv, gt)
    best = iou_a if iou_a > iou_b else iou_b
    assert best > 0.7, "chan_vese IoU too low: %f" % best


def test_chan_vese_returns_binary_mask():
    n = 12
    img, _, _, _ = _bright_disk(n)
    mask = skimage.segmentation.chan_vese(img, max_num_iter=20)
    assert len(mask) == n
    assert len(mask[0]) == n
    for row in mask:
        for v in row:
            assert v in (0, 1)


def test_chan_vese_rejects_oversized_image():
    huge = [[0] * 257 for _ in range(257)]
    failed = False
    try:
        skimage.segmentation.chan_vese(huge, max_num_iter=1)
    except ValueError:
        failed = True
    assert failed, "expected ValueError for image >256"


if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print('  ' + name + ' OK')
    print('all skimage segmentation tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_skimage_segmentation')
