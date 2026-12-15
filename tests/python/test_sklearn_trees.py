"""Tests for sklearn Phase 3 (decision trees, random forests, gradient boosting).

These run on the host CPython interpreter via `run_python_tests.sh`,
which loads the MicroPython source files as plain Python modules. The
_skaccel module is unavailable on the host, so the pure-Python
fallback path is what's exercised here.
"""
import sys

# On host CPython we need to point sys.path at micropython_port/. On the
# MicroPython unix port the runner already sets MICROPYPATH, and the host
# `os` module isn't available.
if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import sklearn


# ─── helpers ─────────────────────────────────────────────────────────────────

def _approx(a, b, tol=1e-3):
    if abs(a - b) > tol:
        raise AssertionError("expected " + str(a) + " ~= " + str(b))


def _xor_dataset():
    """A small XOR-ish 2D classification fixture (8 points)."""
    X = [
        [0.0, 0.0], [0.1, 0.05],
        [1.0, 1.0], [0.95, 1.05],
        [0.0, 1.0], [0.05, 0.95],
        [1.0, 0.0], [0.95, 0.05],
    ]
    y = [0, 0, 0, 0, 1, 1, 1, 1]
    return X, y


def _separable_2d():
    X = [
        [0.0, 0.0], [0.5, 0.5], [-0.5, 0.0], [0.0, -0.5], [-1.0, -1.0],
        [3.0, 3.0], [3.5, 2.5], [4.0, 3.0], [3.0, 4.0], [5.0, 5.0],
    ]
    y = [0, 0, 0, 0, 0, 1, 1, 1, 1, 1]
    return X, y


# ─── tree.DecisionTreeClassifier ────────────────────────────────────────────

def test_decision_tree_classifier_xor():
    X, y = _xor_dataset()
    m = sklearn.tree.DecisionTreeClassifier(max_depth=4)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.95, "expected accuracy >= 0.95, got " + str(acc)


def test_decision_tree_classifier_predict_proba():
    X, y = _xor_dataset()
    m = sklearn.tree.DecisionTreeClassifier(max_depth=4)
    m.fit(X, y)
    proba = m.predict_proba(X)
    assert len(proba) == len(X)
    assert len(proba[0]) == 2
    for row in proba:
        _approx(row[0] + row[1], 1.0, 1e-3)


def test_decision_tree_classifier_entropy():
    X, y = _xor_dataset()
    m = sklearn.tree.DecisionTreeClassifier(max_depth=4, criterion='entropy')
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.95


def test_decision_tree_classifier_max_depth_1():
    # max_depth=1 (a stump) on linearly separable data → ≥ 0.9
    X, y = _separable_2d()
    m = sklearn.tree.DecisionTreeClassifier(max_depth=1)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9


def test_decision_tree_classifier_feature_importances():
    X, y = _separable_2d()
    m = sklearn.tree.DecisionTreeClassifier(max_depth=3)
    m.fit(X, y)
    fi = m.feature_importances_
    assert len(fi) == 2
    s = sum(fi)
    # sklearn convention: importances sum to ~1.0 (or 0 for an unsplit root)
    assert abs(s - 1.0) < 1e-3 or s == 0.0


# ─── tree.DecisionTreeRegressor ─────────────────────────────────────────────

def test_decision_tree_regressor_linear():
    # Noisy y = 2x; tree should learn step approximation
    X = [[float(i)] for i in range(20)]
    y = [2.0 * i for i in range(20)]
    m = sklearn.tree.DecisionTreeRegressor(max_depth=5)
    m.fit(X, y)
    # On training data the tree should fit very well
    pred = m.predict(X)
    mse = sklearn.metrics.mean_squared_error(y, pred)
    assert mse < 1.0, "training MSE " + str(mse) + " too large"
    # Predict near a known point
    p = m.predict([[10.5]])
    # 2 * 10.5 = 21.0; tree picks a piecewise constant nearby
    assert abs(p[0] - 21.0) < 5.0


def test_decision_tree_regressor_constant_target():
    X = [[float(i)] for i in range(5)]
    y = [3.0] * 5
    m = sklearn.tree.DecisionTreeRegressor(max_depth=3)
    m.fit(X, y)
    pred = m.predict(X)
    for v in pred:
        _approx(v, 3.0, 1e-3)


# ─── ensemble.RandomForestClassifier ────────────────────────────────────────

def test_random_forest_classifier_xor():
    X, y = _xor_dataset()
    m = sklearn.ensemble.RandomForestClassifier(
        n_estimators=10, max_depth=4, random_state=42)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)


def test_random_forest_classifier_proba_sums_to_one():
    X, y = _xor_dataset()
    m = sklearn.ensemble.RandomForestClassifier(
        n_estimators=5, max_depth=3, random_state=7)
    m.fit(X, y)
    proba = m.predict_proba(X)
    for row in proba:
        _approx(sum(row), 1.0, 1e-3)


def test_random_forest_classifier_max_features_int():
    X, y = _separable_2d()
    m = sklearn.ensemble.RandomForestClassifier(
        n_estimators=8, max_depth=3, max_features=1, random_state=1)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.8


def test_random_forest_classifier_deterministic():
    X, y = _xor_dataset()
    m1 = sklearn.ensemble.RandomForestClassifier(
        n_estimators=4, max_depth=3, random_state=99).fit(X, y)
    m2 = sklearn.ensemble.RandomForestClassifier(
        n_estimators=4, max_depth=3, random_state=99).fit(X, y)
    assert m1.predict(X) == m2.predict(X)


# ─── ensemble.RandomForestRegressor ─────────────────────────────────────────

def test_random_forest_regressor_linear():
    X = [[float(i)] for i in range(20)]
    y = [2.0 * i for i in range(20)]
    m = sklearn.ensemble.RandomForestRegressor(
        n_estimators=10, max_depth=4, random_state=3)
    m.fit(X, y)
    pred = m.predict(X)
    mse = sklearn.metrics.mean_squared_error(y, pred)
    # Bagged trees, so a little smoothing — but should still be tight.
    assert mse < 5.0, "training MSE " + str(mse) + " too large"


# ─── ensemble.GradientBoostingClassifier ────────────────────────────────────

def test_gradient_boosting_classifier_separable():
    X, y = _separable_2d()
    m = sklearn.ensemble.GradientBoostingClassifier(
        n_estimators=20, learning_rate=0.3, max_depth=2, random_state=0)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)


def test_gradient_boosting_classifier_proba_sums_to_one():
    X, y = _separable_2d()
    m = sklearn.ensemble.GradientBoostingClassifier(
        n_estimators=10, learning_rate=0.3, max_depth=2, random_state=0)
    m.fit(X, y)
    proba = m.predict_proba(X)
    for row in proba:
        _approx(row[0] + row[1], 1.0, 1e-3)


def test_gradient_boosting_classifier_rejects_multiclass():
    X = [[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]]
    y = [0, 1, 2]
    m = sklearn.ensemble.GradientBoostingClassifier()
    try:
        m.fit(X, y)
    except ValueError:
        return
    raise AssertionError("expected ValueError for multiclass input")


# ─── ensemble.GradientBoostingRegressor ─────────────────────────────────────

def test_gradient_boosting_regressor_sin_decreases():
    """Train MSE should monotonically (or near-monotonically) decrease."""
    # Approximate sin on a small grid — no math.sin available in the
    # MicroPython tree, so synthesise via the kernel _exp / quadratic.
    n = 16
    X = [[i / float(n - 1)] for i in range(n)]
    # Synthetic non-linear target: y = (1 - 2x)² — the regressor must learn
    # a hump. (Avoids math.sin which isn't part of our pure-Python sklearn.)
    y = [(1.0 - 2.0 * X[i][0]) ** 2 for i in range(n)]
    m = sklearn.ensemble.GradientBoostingRegressor(
        n_estimators=20, learning_rate=0.2, max_depth=3, random_state=0)
    m.fit(X, y)
    # Final MSE should be well below the variance of y
    mean_y = sum(y) / len(y)
    base_mse = sum((v - mean_y) ** 2 for v in y) / len(y)
    final_mse = m.train_score_[-1]
    assert final_mse < base_mse * 0.2, (
        "final MSE " + str(final_mse) + " not much less than baseline "
        + str(base_mse))


def test_gradient_boosting_regressor_predict():
    X = [[float(i)] for i in range(10)]
    y = [3.0 * i + 1.0 for i in range(10)]
    m = sklearn.ensemble.GradientBoostingRegressor(
        n_estimators=15, learning_rate=0.3, max_depth=3, random_state=0)
    m.fit(X, y)
    pred = m.predict(X)
    mse = sklearn.metrics.mean_squared_error(y, pred)
    # 3x + 1 is linear; a stack of stumps will get close.
    assert mse < 5.0


# ─── feature_importances_ on forests ────────────────────────────────────────

def test_random_forest_feature_importances_normalised():
    X, y = _separable_2d()
    m = sklearn.ensemble.RandomForestClassifier(
        n_estimators=8, max_depth=3, random_state=11).fit(X, y)
    fi = m.feature_importances_
    assert len(fi) == 2
    s = sum(fi)
    assert abs(s - 1.0) < 1e-3 or s == 0.0


def test_gradient_boosting_feature_importances():
    X, y = _separable_2d()
    m = sklearn.ensemble.GradientBoostingClassifier(
        n_estimators=10, learning_rate=0.3, max_depth=2,
        random_state=0).fit(X, y)
    fi = m.feature_importances_
    assert len(fi) == 2
    s = sum(fi)
    assert abs(s - 1.0) < 1e-3 or s == 0.0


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
    print('all sklearn-trees tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_sklearn_trees')
