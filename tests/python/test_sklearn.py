"""Tests for sklearn (Phase 2: linear estimators, scalers, metrics, model_selection).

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


def _separable_2d():
    """Return (X, y) that are linearly separable in 2D."""
    X = [
        [0.0, 0.0], [0.5, 0.5], [-0.5, 0.0], [0.0, -0.5], [-1.0, -1.0],
        [3.0, 3.0], [3.5, 2.5], [4.0, 3.0], [3.0, 4.0], [5.0, 5.0],
    ]
    y = [0, 0, 0, 0, 0, 1, 1, 1, 1, 1]
    return X, y


# ─── linear_model.LinearRegression ───────────────────────────────────────────

def test_linear_regression_exact_line():
    # y = 2x + 1
    X = [[1.0], [2.0], [3.0], [4.0]]
    y = [3.0, 5.0, 7.0, 9.0]
    m = sklearn.linear_model.LinearRegression()
    m.fit(X, y)
    _approx(m.coef_[0], 2.0, 1e-3)
    _approx(m.intercept_, 1.0, 1e-3)
    pred = m.predict([[5.0]])
    _approx(pred[0], 11.0, 1e-3)


def test_linear_regression_multifeature():
    # y = 1*x0 + 2*x1 + 3
    X = [[1.0, 1.0], [2.0, 1.0], [1.0, 2.0], [3.0, 2.0], [2.0, 3.0]]
    y = [1 + 2 + 3, 2 + 2 + 3, 1 + 4 + 3, 3 + 4 + 3, 2 + 6 + 3]
    m = sklearn.LinearRegression()
    m.fit(X, y)
    _approx(m.coef_[0], 1.0, 1e-3)
    _approx(m.coef_[1], 2.0, 1e-3)
    _approx(m.intercept_, 3.0, 1e-3)


# ─── linear_model.Ridge ──────────────────────────────────────────────────────

def test_ridge_zero_alpha_matches_linear():
    # alpha=0 with no fit_intercept on a square design → exact LS
    X = [[1.0, 0.0], [0.0, 1.0]]
    y = [3.0, 4.0]
    m = sklearn.Ridge(alpha=0.0, fit_intercept=False)
    m.fit(X, y)
    _approx(m.coef_[0], 3.0, 1e-3)
    _approx(m.coef_[1], 4.0, 1e-3)


def test_ridge_shrinks_with_alpha():
    # Larger alpha should shrink coefficients toward zero
    X = [[1.0], [2.0], [3.0], [4.0]]
    y = [2.0, 4.0, 6.0, 8.0]
    m1 = sklearn.Ridge(alpha=0.001, fit_intercept=False).fit(X, y)
    m2 = sklearn.Ridge(alpha=10.0, fit_intercept=False).fit(X, y)
    assert abs(m2.coef_[0]) < abs(m1.coef_[0])


# ─── linear_model.LogisticRegression ─────────────────────────────────────────

def test_logistic_regression_separable():
    X, y = _separable_2d()
    m = sklearn.LogisticRegression(max_iter=200, lr=0.1)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)
    proba = m.predict_proba(X)
    assert len(proba) == len(X)
    assert len(proba[0]) == 2
    # Probabilities sum to ~1
    for row in proba:
        _approx(row[0] + row[1], 1.0, 1e-3)


def test_logistic_regression_multiclass_ovr():
    # 3-class linearly-separable points
    X = [
        [0.0, 0.0], [0.1, 0.0],
        [5.0, 0.0], [5.1, 0.1],
        [0.0, 5.0], [0.0, 5.1],
    ]
    y = [0, 0, 1, 1, 2, 2]
    m = sklearn.LogisticRegression(max_iter=300, lr=0.1)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.8, "expected accuracy >= 0.8 in 3-class, got " + str(acc)


# ─── linear_model.SGDClassifier ──────────────────────────────────────────────

def test_sgd_classifier_hinge():
    X, y = _separable_2d()
    m = sklearn.SGDClassifier(loss='hinge', max_iter=50, lr=0.05, random_state=42)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)


def test_sgd_classifier_log_loss():
    X, y = _separable_2d()
    m = sklearn.SGDClassifier(loss='log_loss', max_iter=50, lr=0.1, random_state=42)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)


# ─── svm.LinearSVC ───────────────────────────────────────────────────────────

def test_linear_svc_separable():
    X, y = _separable_2d()
    m = sklearn.svm.LinearSVC(C=1.0, max_iter=200, lr=0.005, random_state=42)
    m.fit(X, y)
    pred = m.predict(X)
    acc = sklearn.metrics.accuracy_score(y, pred)
    assert acc >= 0.9, "expected accuracy >= 0.9, got " + str(acc)


# ─── preprocessing.StandardScaler ────────────────────────────────────────────

def test_standard_scaler_basic():
    X = [[1.0, 10.0], [2.0, 20.0], [3.0, 30.0]]
    s = sklearn.StandardScaler()
    s.fit(X)
    _approx(s.mean_[0], 2.0, 1e-3)
    _approx(s.mean_[1], 20.0, 1e-3)
    # var = 2/3, std = sqrt(2/3) ≈ 0.8165
    _approx(s.scale_[0], 0.8165, 1e-2)
    _approx(s.scale_[1], 8.165, 1e-1)
    Z = s.transform(X)
    # After scaling, mean should be ~0
    col0 = sum(row[0] for row in Z) / len(Z)
    col1 = sum(row[1] for row in Z) / len(Z)
    _approx(col0, 0.0, 1e-3)
    _approx(col1, 0.0, 1e-3)


def test_standard_scaler_fit_transform_inverse():
    X = [[1.0, 10.0], [2.0, 20.0], [3.0, 30.0]]
    s = sklearn.StandardScaler()
    Z = s.fit_transform(X)
    Xb = s.inverse_transform(Z)
    for i in range(len(X)):
        for j in range(len(X[i])):
            _approx(Xb[i][j], X[i][j], 1e-3)


# ─── preprocessing.MinMaxScaler ──────────────────────────────────────────────

def test_min_max_scaler_basic():
    X = [[1.0, 10.0], [2.0, 20.0], [3.0, 30.0]]
    s = sklearn.MinMaxScaler()
    Z = s.fit_transform(X)
    _approx(Z[0][0], 0.0, 1e-3)
    _approx(Z[2][0], 1.0, 1e-3)
    _approx(Z[0][1], 0.0, 1e-3)
    _approx(Z[2][1], 1.0, 1e-3)


def test_min_max_scaler_custom_range():
    X = [[0.0], [10.0]]
    s = sklearn.MinMaxScaler(feature_range=(-1.0, 1.0))
    Z = s.fit_transform(X)
    _approx(Z[0][0], -1.0, 1e-3)
    _approx(Z[1][0], 1.0, 1e-3)


# ─── preprocessing.LabelEncoder ──────────────────────────────────────────────

def test_label_encoder_basic():
    le = sklearn.LabelEncoder()
    y = ['cat', 'dog', 'cat', 'fish', 'dog']
    enc = le.fit_transform(y)
    # Sorted classes: ['cat', 'dog', 'fish'] → 0, 1, 2
    assert le.classes_ == ['cat', 'dog', 'fish']
    assert enc == [0, 1, 0, 2, 1]
    back = le.inverse_transform(enc)
    assert back == y


# ─── metrics ─────────────────────────────────────────────────────────────────

def test_accuracy_score():
    assert sklearn.metrics.accuracy_score([0, 1, 2, 3], [0, 1, 2, 3]) == 1.0
    assert sklearn.metrics.accuracy_score([0, 1, 2, 3], [0, 1, 2, 4]) == 0.75
    assert sklearn.metrics.accuracy_score([], []) == 0.0


def test_confusion_matrix_known():
    # 3-class fixture
    y_true = [0, 1, 2, 0, 1, 2, 0]
    y_pred = [0, 1, 2, 1, 1, 0, 0]
    M = sklearn.metrics.confusion_matrix(y_true, y_pred)
    # Row = true, col = pred
    # class 0: 2 correct, 1 misclassified as 1 → row [2, 1, 0]
    # class 1: 2 correct                        → row [0, 2, 0]
    # class 2: 1 correct, 1 misclassified as 0  → row [1, 0, 1]
    assert M == [[2, 1, 0], [0, 2, 0], [1, 0, 1]]


def test_confusion_matrix_with_labels():
    y_true = [0, 1, 0]
    y_pred = [0, 0, 1]
    M = sklearn.metrics.confusion_matrix(y_true, y_pred, labels=[0, 1])
    assert M == [[1, 1], [1, 0]]


def test_precision_recall_f1_binary():
    y_true = [1, 1, 0, 0, 1]
    y_pred = [1, 0, 0, 1, 1]
    # tp=2, fp=1, fn=1, tn=1 → P=2/3, R=2/3, F1=2/3
    _approx(sklearn.metrics.precision_score(y_true, y_pred), 2.0 / 3.0, 1e-3)
    _approx(sklearn.metrics.recall_score(y_true, y_pred), 2.0 / 3.0, 1e-3)
    _approx(sklearn.metrics.f1_score(y_true, y_pred), 2.0 / 3.0, 1e-3)


def test_f1_macro():
    y_true = [0, 1, 2, 0, 1]
    y_pred = [0, 2, 2, 0, 1]
    # Sanity: macro-F1 should be in [0, 1]
    f1 = sklearn.metrics.f1_score(y_true, y_pred, average='macro')
    assert 0.0 <= f1 <= 1.0


def test_roc_auc_perfect():
    y_true = [0, 0, 1, 1]
    y_score = [0.1, 0.2, 0.8, 0.9]
    _approx(sklearn.metrics.roc_auc_score(y_true, y_score), 1.0, 1e-3)


def test_roc_auc_inverted():
    y_true = [0, 0, 1, 1]
    y_score = [0.9, 0.8, 0.2, 0.1]
    _approx(sklearn.metrics.roc_auc_score(y_true, y_score), 0.0, 1e-3)


def test_roc_auc_random():
    y_true = [0, 1, 0, 1]
    y_score = [0.5, 0.5, 0.5, 0.5]
    # All-tie: AUC should be 0.5
    _approx(sklearn.metrics.roc_auc_score(y_true, y_score), 0.5, 1e-3)


def test_mse_mae_r2():
    y_true = [3.0, -0.5, 2.0, 7.0]
    y_pred = [2.5, 0.0, 2.0, 8.0]
    # Diffs: 0.5, -0.5, 0, -1
    # MSE = (0.25 + 0.25 + 0 + 1) / 4 = 0.375
    _approx(sklearn.metrics.mean_squared_error(y_true, y_pred), 0.375, 1e-3)
    _approx(sklearn.metrics.mean_absolute_error(y_true, y_pred), 0.5, 1e-3)
    # R2 should be reasonably high (close fit)
    r2 = sklearn.metrics.r2_score(y_true, y_pred)
    assert r2 > 0.9


# ─── model_selection.train_test_split ────────────────────────────────────────

def test_train_test_split_sizes():
    X = [[i] for i in range(20)]
    y = list(range(20))
    Xtr, Xte, ytr, yte = sklearn.train_test_split(X, y, test_size=0.25, random_state=42)
    assert len(Xtr) == 15
    assert len(Xte) == 5
    assert len(ytr) == 15
    assert len(yte) == 5
    # X / y stay aligned: y_train[i] == X_train[i][0]
    for x_row, y_val in zip(Xtr, ytr):
        assert x_row[0] == y_val
    for x_row, y_val in zip(Xte, yte):
        assert x_row[0] == y_val


def test_train_test_split_deterministic():
    X = [[i] for i in range(20)]
    y = list(range(20))
    a1 = sklearn.train_test_split(X, y, test_size=0.25, random_state=42)
    a2 = sklearn.train_test_split(X, y, test_size=0.25, random_state=42)
    assert a1[0] == a2[0]
    assert a1[1] == a2[1]
    assert a1[2] == a2[2]
    assert a1[3] == a2[3]


def test_train_test_split_no_y():
    X = [[i] for i in range(10)]
    Xtr, Xte = sklearn.train_test_split(X, test_size=0.3, random_state=1)
    assert len(Xtr) + len(Xte) == 10


# ─── model_selection.KFold ───────────────────────────────────────────────────

def test_kfold_yields_n_splits():
    X = [[i] for i in range(10)]
    kf = sklearn.KFold(n_splits=5)
    splits = kf.split(X)
    assert len(splits) == 5
    # Each fold has 2 test samples
    for tr, te in splits:
        assert len(te) == 2
        assert len(tr) == 8
    # Test indices across all folds form a partition of [0, 10)
    seen_test = []
    for _tr, te in splits:
        seen_test.extend(te)
    assert sorted(seen_test) == list(range(10))


def test_kfold_uneven():
    # n=11, k=5 → folds of sizes [3, 2, 2, 2, 2]
    X = [[i] for i in range(11)]
    kf = sklearn.KFold(n_splits=5)
    splits = kf.split(X)
    sizes = sorted(len(te) for _tr, te in splits)
    assert sizes == [2, 2, 2, 2, 3]


def test_kfold_shuffle_deterministic():
    X = [[i] for i in range(10)]
    kf1 = sklearn.KFold(n_splits=5, shuffle=True, random_state=42)
    kf2 = sklearn.KFold(n_splits=5, shuffle=True, random_state=42)
    s1 = kf1.split(X)
    s2 = kf2.split(X)
    for (tr1, te1), (tr2, te2) in zip(s1, s2):
        assert tr1 == tr2
        assert te1 == te2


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
    print('all sklearn tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_sklearn')
