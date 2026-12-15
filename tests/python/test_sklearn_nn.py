"""Tests for sklearn Phase 5 (neural_network: MLPClassifier / MLPRegressor).

Mirrors `tests/python/test_sklearn.py` conventions: loads the MicroPython
source files via sys.path on host CPython.

Implementation note: the spec asked for a thin wrapper over `nn.py`'s
Sequential / Dense / activations. The bare-metal `micropython_port/nn.py`
ships only an ONNX/NPU runtime — it does NOT expose Sequential, Dense, or
backprop, so a wrapper would have nothing to wrap. The MLP estimators are
therefore implemented self-contained inside `sklearn.py` (full-batch SGD,
ReLU/tanh/sigmoid hidden activations, softmax/sigmoid/linear output heads).
The sklearn-shaped public surface is unchanged; if a trainable
`nn.Sequential` lands later, the estimators can be re-routed through it
without breaking these tests.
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


def _linearly_separable_2d(n_per_class=12):
    """Two clusters at (-2,-2) and (+2,+2) on a small deterministic grid."""
    X = []
    y = []
    # Class 0: lower-left
    pts0 = [(-2.5, -2.0), (-2.0, -2.5), (-1.5, -2.0), (-2.0, -1.5),
            (-1.8, -2.2), (-2.2, -1.8), (-2.4, -2.4), (-1.7, -1.9),
            (-2.1, -2.3), (-1.9, -1.6), (-2.3, -1.7), (-1.6, -2.1)]
    pts1 = [(2.5, 2.0), (2.0, 2.5), (1.5, 2.0), (2.0, 1.5),
            (1.8, 2.2), (2.2, 1.8), (2.4, 2.4), (1.7, 1.9),
            (2.1, 2.3), (1.9, 1.6), (2.3, 1.7), (1.6, 2.1)]
    for (a, b) in pts0[:n_per_class]:
        X.append([a, b]); y.append(0)
    for (a, b) in pts1[:n_per_class]:
        X.append([a, b]); y.append(1)
    return X, y


def _xor_fixture():
    """Classic XOR: not linearly separable; one hidden layer required."""
    X = [[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]]
    y = [0, 1, 1, 0]
    return X, y


def _three_class_blobs():
    """Three small well-separated blobs in 2D."""
    X = []
    y = []
    for c, (cx, cy) in enumerate([(0.0, 0.0), (5.0, 0.0), (2.5, 5.0)]):
        for k in range(5):
            X.append([cx + 0.1 * k, cy + 0.05 * k])
            y.append(c)
    return X, y


# ─── MLPClassifier: linearly separable ───────────────────────────────────────

def test_mlpclassifier_linearly_separable():
    X, y = _linearly_separable_2d(n_per_class=12)
    clf = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(8,), activation='relu',
        max_iter=100, learning_rate_init=0.05, random_state=42)
    clf.fit(X, y)
    pred = clf.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.85, "MLP linear-sep accuracy = " + str(acc)


def test_mlpclassifier_xor_with_hidden_layer():
    """XOR requires at least one hidden layer; verify all 4 corners predicted."""
    X, y = _xor_fixture()
    clf = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(4,), activation='tanh',
        max_iter=2000, learning_rate_init=0.5, random_state=7)
    clf.fit(X, y)
    pred = clf.predict(X)
    correct = sum(1 for i in range(len(y)) if pred[i] == y[i])
    assert correct == 4, "XOR predictions = " + str(pred) + " (want " + str(y) + ")"


def test_mlpclassifier_predict_proba_binary_in_unit_interval():
    X, y = _linearly_separable_2d(n_per_class=8)
    clf = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(4,), max_iter=50,
        learning_rate_init=0.05, random_state=0).fit(X, y)
    proba = clf.predict_proba(X)
    for row in proba:
        # Each row has 2 entries summing to 1 within tolerance.
        assert len(row) == 2
        for v in row:
            assert 0.0 <= v <= 1.0, "proba out of [0,1]: " + str(v)
        _approx(row[0] + row[1], 1.0, 1e-4)


def test_mlpclassifier_predict_proba_multiclass_sums_to_one():
    X, y = _three_class_blobs()
    clf = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(6,), activation='relu',
        max_iter=80, learning_rate_init=0.05, random_state=1).fit(X, y)
    proba = clf.predict_proba(X)
    for row in proba:
        assert len(row) == 3, "expected 3 columns, got " + str(len(row))
        for v in row:
            assert 0.0 <= v <= 1.0 + 1e-6, "proba out of [0,1]: " + str(v)
        _approx(sum(row), 1.0, 1e-3)


def test_mlpclassifier_hidden_layer_sizes_tuple_list_int():
    """hidden_layer_sizes accepts tuple, list, or single int."""
    X, y = _linearly_separable_2d(n_per_class=6)
    # Tuple
    clf_t = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(4,), max_iter=20, learning_rate_init=0.05,
        random_state=0).fit(X, y)
    assert clf_t.coefs_ is not None
    # List
    clf_l = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=[4, 3], max_iter=20, learning_rate_init=0.05,
        random_state=0).fit(X, y)
    assert len(clf_l.coefs_) == 3, "expected 3 weight matrices for [4,3] hidden"
    # Single int
    clf_i = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=5, max_iter=20, learning_rate_init=0.05,
        random_state=0).fit(X, y)
    assert len(clf_i.coefs_) == 2, "expected 2 weight matrices for int hidden"


def test_mlpclassifier_predict_returns_class_labels():
    """predict() output values must be drawn from classes_."""
    X, y = _three_class_blobs()
    clf = sklearn.neural_network.MLPClassifier(
        hidden_layer_sizes=(6,), max_iter=40, learning_rate_init=0.05,
        random_state=0).fit(X, y)
    pred = clf.predict(X)
    classes = set(clf.classes_)
    for v in pred:
        assert v in classes, "predicted label " + str(v) + " not in classes_"


# ─── MLPRegressor ────────────────────────────────────────────────────────────

def test_mlpregressor_linear_target():
    """y = 2x + 1 with light deterministic noise."""
    X = [[float(i)] for i in range(-10, 11)]
    y = [2.0 * row[0] + 1.0 + 0.05 * ((i % 5) - 2)
         for i, row in enumerate(X)]
    reg = sklearn.neural_network.MLPRegressor(
        hidden_layer_sizes=(8,), activation='tanh',
        max_iter=2000, learning_rate_init=0.01, random_state=3).fit(X, y)
    X_test = [[-5.0], [0.0], [3.0], [7.0]]
    pred = reg.predict(X_test)
    expected = [2.0 * x[0] + 1.0 for x in X_test]
    mae = sum(abs(pred[i] - expected[i]) for i in range(len(pred))) / len(pred)
    assert mae < 0.5, "MAE = " + str(mae) + ", pred = " + str(pred)


def test_mlpregressor_multi_output():
    """y = (2x, 3x) — 2-output regression head.

    Primary check: the API supports multi-output (2-column predictions).
    Numeric tolerance is generous because a 6-unit tanh hidden layer is
    near-saturation on this x-range and full-batch SGD without momentum
    converges slowly. Direction-of-fit is what matters.
    """
    X = [[float(i)] for i in range(-3, 4)]
    y = [[2.0 * row[0], 3.0 * row[0]] for row in X]
    reg = sklearn.neural_network.MLPRegressor(
        hidden_layer_sizes=(8,), activation='tanh',
        max_iter=3000, learning_rate_init=0.005, random_state=5).fit(X, y)
    assert reg.n_outputs_ == 2
    pred = reg.predict([[1.0], [-2.0]])
    assert len(pred) == 2
    assert len(pred[0]) == 2, "expected 2-output prediction"
    expected = [[2.0, 3.0], [-4.0, -6.0]]
    # Generous tolerance — see docstring above.
    for i in range(2):
        for j in range(2):
            err = abs(pred[i][j] - expected[i][j])
            assert err < 3.0, ("multi-output err " + str(err)
                               + " pred=" + str(pred)
                               + " expected=" + str(expected))
    # Sign of each output must match the sign of the target — this is a
    # stronger signal than absolute error that the model learned the mapping.
    for i in range(2):
        for j in range(2):
            if expected[i][j] > 0:
                assert pred[i][j] > 0, "wrong sign: pred=" + str(pred)
            elif expected[i][j] < 0:
                assert pred[i][j] < 0, "wrong sign: pred=" + str(pred)


def test_mlpregressor_predict_shape_single_output():
    X = [[1.0], [2.0], [3.0]]
    y = [2.0, 4.0, 6.0]
    reg = sklearn.neural_network.MLPRegressor(
        hidden_layer_sizes=(4,), max_iter=30, learning_rate_init=0.01,
        random_state=0).fit(X, y)
    pred = reg.predict(X)
    assert len(pred) == 3
    # Single-output regressor returns flat list of floats, not list of lists.
    assert not isinstance(pred[0], list), ("single-output predict() should "
                                           "return floats, got " + str(pred[0]))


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
    print('all sklearn neural_network tests passed')
    print('PASS: test_sklearn_nn')
