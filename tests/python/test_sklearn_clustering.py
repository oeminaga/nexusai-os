"""Tests for sklearn Phase 4 (clustering, decomposition, SVM).

Mirrors `tests/python/test_sklearn.py` conventions: loads the
MicroPython source files via sys.path on host CPython. The _skaccel
native module is unavailable on the host, so the pure-Python fallback
paths are exercised here.
"""
import sys

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..',
                                    'micropython_port'))

import sklearn


# ─── helpers ─────────────────────────────────────────────────────────────────

def _approx(a, b, tol=1e-3):
    if abs(a - b) > tol:
        raise AssertionError("expected " + str(a) + " ~= " + str(b)
                             + " (within " + str(tol) + ")")


def _three_blobs():
    """Three well-separated 2D blobs centred near (0,0), (10,0), (5,10)."""
    pts_a = [
        [0.0, 0.0], [0.2, -0.1], [-0.1, 0.3], [0.3, 0.2], [-0.2, -0.2],
    ]
    pts_b = [
        [10.0, 0.0], [10.2, 0.3], [9.7, -0.2], [10.1, 0.1], [9.9, -0.1],
    ]
    pts_c = [
        [5.0, 10.0], [5.2, 9.7], [4.8, 10.3], [5.1, 9.9], [4.9, 10.1],
    ]
    X = pts_a + pts_b + pts_c
    y = [0] * 5 + [1] * 5 + [2] * 5
    return X, y


def _two_rings():
    """Two annular fixtures: outer ring r≈3 and inner ring r≈1."""
    import math
    outer = []
    inner = []
    for k in range(16):
        theta = 2.0 * math.pi * k / 16.0
        outer.append([3.0 * math.cos(theta), 3.0 * math.sin(theta)])
    for k in range(8):
        theta = 2.0 * math.pi * k / 8.0
        inner.append([1.0 * math.cos(theta), 1.0 * math.sin(theta)])
    return outer + inner, [0] * 16 + [1] * 8


def _label_permutation_matches(true_y, pred):
    """Map predicted cluster IDs → true labels by majority vote.

    Returns accuracy after the best permutation. Allows unsupervised label
    swaps when comparing clustering output to a ground-truth labeling.
    """
    n = len(true_y)
    # For each predicted cluster, find its dominant true label.
    pred_set = sorted(set(pred))
    mapping = {}
    for c in pred_set:
        # Dominant true label for cluster c
        counts = {}
        for i in range(n):
            if pred[i] == c:
                counts[true_y[i]] = counts.get(true_y[i], 0) + 1
        if counts:
            mapping[c] = max(counts.items(), key=lambda kv: kv[1])[0]
        else:
            mapping[c] = -999
    correct = 0
    for i in range(n):
        if mapping[pred[i]] == true_y[i]:
            correct += 1
    return correct / n


# ─── decomposition.PCA ───────────────────────────────────────────────────────

def test_pca_recovers_principal_direction():
    # Data lies along the (1, 2)/sqrt(5) direction in 2D.
    raw = [(t, 2 * t) for t in (-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0)]
    X = [[a, b] for (a, b) in raw]
    pca = sklearn.decomposition.PCA(n_components=1, random_state=0).fit(X)
    comp = pca.components_[0]
    # Direction must be ±(1, 2)/sqrt(5) — sign convention picks +
    norm = (comp[0] ** 2 + comp[1] ** 2) ** 0.5
    _approx(norm, 1.0, 1e-3)
    # Ratio of comp[1] / comp[0] should be ~2.0
    if abs(comp[0]) < 1e-6:
        raise AssertionError("PCA picked degenerate axis")
    ratio = comp[1] / comp[0]
    _approx(ratio, 2.0, 1e-2)


def test_pca_explained_variance_ratio_sums_to_one_for_full_rank():
    X = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
    ]
    # Three components on a 3D dataset → ratio sums to ~1.
    pca = sklearn.decomposition.PCA(n_components=3, random_state=0).fit(X)
    s = sum(pca.explained_variance_ratio_)
    _approx(s, 1.0, 1e-2)


def test_pca_inverse_transform_round_trip():
    X = [
        [1.0, 2.0, 3.0],
        [2.0, 4.0, 6.0],
        [3.0, 6.0, 9.0],
        [4.0, 8.0, 12.0],
        [5.0, 10.0, 15.0],
    ]
    # All points lie on a 1D line through origin; n_components=1 round-trip
    # should be near-exact (up to projection error which is ~0).
    pca = sklearn.decomposition.PCA(n_components=1, random_state=0).fit(X)
    Z = pca.transform(X)
    Xb = pca.inverse_transform(Z)
    err = 0.0
    for i in range(len(X)):
        for j in range(len(X[0])):
            err += (X[i][j] - Xb[i][j]) ** 2
    if err > 1e-1:
        raise AssertionError("PCA round-trip error " + str(err))


# ─── decomposition.TruncatedSVD ──────────────────────────────────────────────

def test_truncated_svd_reduces_dimension():
    X = [
        [1.0, 0.0, 1.0, 0.0],
        [0.0, 1.0, 0.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        [2.0, 0.0, 2.0, 0.0],
        [0.0, 2.0, 0.0, 2.0],
    ]
    tsvd = sklearn.decomposition.TruncatedSVD(n_components=2, random_state=0).fit(X)
    Z = tsvd.transform(X)
    assert len(Z) == len(X)
    assert len(Z[0]) == 2


def test_truncated_svd_explained_variance_ratio_bounded():
    X = [[float(i + j) for j in range(4)] for i in range(8)]
    tsvd = sklearn.decomposition.TruncatedSVD(n_components=2, random_state=0).fit(X)
    s = sum(tsvd.explained_variance_ratio_)
    # Sum must be ≤ 1 (truncated → at most 100% of variance) and non-negative
    assert -1e-3 <= s <= 1.0 + 1e-3, "ratio sum = " + str(s)


# ─── cluster.KMeans ──────────────────────────────────────────────────────────

def test_kmeans_recovers_three_blobs():
    X, y = _three_blobs()
    km = sklearn.cluster.KMeans(n_clusters=3, n_init=10, random_state=42).fit(X)
    acc = _label_permutation_matches(y, km.labels_)
    assert acc >= 0.95, "KMeans accuracy " + str(acc)


def test_kmeans_predict_matches_labels():
    X, _ = _three_blobs()
    km = sklearn.cluster.KMeans(n_clusters=3, n_init=10, random_state=42).fit(X)
    pred = km.predict(X)
    assert pred == km.labels_


def test_kmeans_n_init_beats_single_init():
    """n_init=10 should not yield higher inertia than n_init=1.

    With multiple restarts we keep the best run, so the result must be at
    least as good (lower or equal inertia).
    """
    X, _ = _three_blobs()
    km1 = sklearn.cluster.KMeans(n_clusters=3, n_init=1, random_state=1).fit(X)
    km10 = sklearn.cluster.KMeans(n_clusters=3, n_init=10, random_state=1).fit(X)
    assert km10.inertia_ <= km1.inertia_ + 1e-6, \
        "n_init=10 inertia " + str(km10.inertia_) + \
        " > n_init=1 inertia " + str(km1.inertia_)


def test_kmeans_fit_predict():
    X, _ = _three_blobs()
    km = sklearn.cluster.KMeans(n_clusters=3, n_init=5, random_state=42)
    labels = km.fit_predict(X)
    assert labels == km.labels_
    assert len(labels) == len(X)


def test_kmeans_inertia_positive():
    X, _ = _three_blobs()
    km = sklearn.cluster.KMeans(n_clusters=3, n_init=5, random_state=42).fit(X)
    assert km.inertia_ >= 0.0


# ─── cluster.DBSCAN ──────────────────────────────────────────────────────────

def test_dbscan_two_blobs():
    """DBSCAN with appropriate eps recovers two well-separated clusters."""
    blob_a = [[0.0 + i * 0.1, 0.0] for i in range(8)]
    blob_b = [[10.0 + i * 0.1, 0.0] for i in range(8)]
    X = blob_a + blob_b
    db = sklearn.cluster.DBSCAN(eps=0.3, min_samples=2).fit(X)
    # All 16 points should be assigned to non-noise clusters.
    n_noise = sum(1 for v in db.labels_ if v == -1)
    assert n_noise == 0, "noise count " + str(n_noise)
    # Exactly 2 distinct cluster ids.
    distinct = sorted(set(db.labels_))
    assert distinct == [0, 1], "labels = " + str(distinct)


def test_dbscan_two_rings_separate():
    """Two concentric rings with appropriate eps detected as 2 clusters."""
    X, _ = _two_rings()
    # eps small enough that points only connect to neighbours within their ring.
    db = sklearn.cluster.DBSCAN(eps=1.5, min_samples=2).fit(X)
    distinct = sorted(set(v for v in db.labels_ if v != -1))
    assert len(distinct) == 2, "expected 2 clusters, got " + str(distinct)


def test_dbscan_isolated_point_is_noise():
    X = [[0.0, 0.0], [0.0, 0.1], [0.0, 0.2], [100.0, 100.0]]
    db = sklearn.cluster.DBSCAN(eps=0.5, min_samples=2).fit(X)
    # The far point must be labeled -1 (noise).
    assert db.labels_[3] == -1


def test_dbscan_core_sample_indices():
    blob = [[0.0, 0.0], [0.1, 0.0], [0.0, 0.1], [0.1, 0.1]]
    db = sklearn.cluster.DBSCAN(eps=0.3, min_samples=2).fit(blob)
    # All four points are core.
    assert sorted(db.core_sample_indices_) == [0, 1, 2, 3]


# ─── svm.SVC ─────────────────────────────────────────────────────────────────

def test_svc_linear_kernel_separable():
    X = [
        [-2.0, -2.0], [-1.5, -1.0], [-1.0, -1.5], [-0.5, -1.0],
        [1.0, 1.0], [1.5, 1.0], [2.0, 1.5], [1.0, 2.0],
    ]
    y = [0, 0, 0, 0, 1, 1, 1, 1]
    svc = sklearn.SVC(kernel='linear', C=1.0, max_iter=100,
                      random_state=42).fit(X, y)
    pred = svc.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.95, "linear SVC accuracy = " + str(acc)


def test_svc_rbf_kernel_solves_xor():
    """RBF kernel handles XOR; linear cannot."""
    # 4-corner XOR-style fixture, replicated for SMO stability.
    X = []
    y = []
    for k in range(3):
        # +1 class: corners (1,1) and (-1,-1)
        X.append([1.0 + 0.05 * k, 1.0 - 0.05 * k])
        y.append(1)
        X.append([-1.0 - 0.05 * k, -1.0 + 0.05 * k])
        y.append(1)
        # 0 class: corners (1,-1) and (-1,1)
        X.append([1.0 - 0.05 * k, -1.0 + 0.05 * k])
        y.append(0)
        X.append([-1.0 + 0.05 * k, 1.0 - 0.05 * k])
        y.append(0)
    svc = sklearn.SVC(kernel='rbf', C=10.0, gamma=1.0, max_iter=200,
                      random_state=42).fit(X, y)
    pred = svc.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "RBF SVC XOR accuracy = " + str(acc)


def test_svc_multiclass_ovo():
    # 3 well-separated classes.
    X = []
    y = []
    centres = [(0.0, 0.0), (5.0, 0.0), (2.5, 5.0)]
    for c, (cx, cy) in enumerate(centres):
        for k in range(5):
            X.append([cx + 0.1 * k, cy + 0.05 * k])
            y.append(c)
    svc = sklearn.SVC(kernel='linear', C=1.0, max_iter=100,
                      random_state=42).fit(X, y)
    pred = svc.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "multiclass SVC accuracy = " + str(acc)


def test_svc_decision_function_shape_binary():
    X = [[-1.0, 0.0], [-2.0, 0.0], [1.0, 0.0], [2.0, 0.0]]
    y = [0, 0, 1, 1]
    svc = sklearn.SVC(kernel='linear', C=1.0, max_iter=50,
                      random_state=0).fit(X, y)
    d = svc.decision_function(X)
    assert len(d) == len(X)
    # Binary case returns one number per sample.
    if isinstance(d[0], list):
        raise AssertionError("binary decision_function should be 1D")


def test_svc_decision_function_shape_multiclass():
    X = []
    y = []
    for c, (cx, cy) in enumerate([(0.0, 0.0), (5.0, 0.0), (0.0, 5.0)]):
        for k in range(4):
            X.append([cx + 0.1 * k, cy + 0.1 * k])
            y.append(c)
    svc = sklearn.SVC(kernel='linear', C=1.0, max_iter=50,
                      random_state=0).fit(X, y)
    d = svc.decision_function(X)
    assert len(d) == len(X)
    assert len(d[0]) == 3, "multiclass decision_function shape = " + str(len(d[0]))


# ─── runner ──────────────────────────────────────────────────────────────────

if __name__ == '__main__':
    failed = []
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            try:
                fn()
                print('  ' + name + ' OK')
            except Exception as e:
                failed.append((name, e))
                print('  ' + name + ' FAIL: ' + str(e))
    if failed:
        print('FAILED ' + str(len(failed)) + ' tests')
        raise SystemExit(1)
    print('all sklearn clustering tests passed')
    print('PASS: test_sklearn_clustering')
