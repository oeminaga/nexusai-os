"""MicroPython tests: code written for real scikit-learn runs on the shim.

Submodule imports, score / get_params / set_params / clone, stratified
splitting, classification_report, and table-like inputs (tuples, the numpy
shim's 1-D arrays as rows, the pandas shim's DataFrame).
"""
import sys

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import sklearn

X = [[0.0, 0.0], [0.2, 0.1], [0.1, 0.3], [0.4, 0.2],
     [3.0, 3.0], [3.2, 2.8], [3.5, 3.3], [4.0, 3.8]]
Y = [0, 0, 0, 0, 1, 1, 1, 1]


def test_submodule_imports():
    from sklearn.linear_model import LogisticRegression, LinearRegression, Ridge
    from sklearn.preprocessing import StandardScaler, OneHotEncoder
    from sklearn.model_selection import (train_test_split, KFold, StratifiedKFold,
                                         cross_val_score, GridSearchCV)
    from sklearn.metrics import accuracy_score, classification_report
    from sklearn.ensemble import RandomForestClassifier
    from sklearn.tree import DecisionTreeClassifier
    from sklearn.svm import SVC
    from sklearn.cluster import KMeans
    from sklearn.decomposition import PCA
    from sklearn.neural_network import MLPClassifier
    from sklearn.pipeline import Pipeline, make_pipeline
    from sklearn.compose import ColumnTransformer
    from sklearn.impute import SimpleImputer
    from sklearn.base import clone, BaseEstimator, TransformerMixin
    from sklearn.exceptions import NotFittedError
    import sklearn.metrics
    import sklearn.linear_model as lm
    assert LogisticRegression is sklearn.LogisticRegression
    assert lm.Ridge is sklearn.Ridge
    assert sklearn.metrics.accuracy_score([1], [1]) == 1.0
    assert sklearn.__version__


def test_ported_script_runs_unchanged():
    from sklearn.model_selection import train_test_split
    from sklearn.preprocessing import StandardScaler
    from sklearn.linear_model import LogisticRegression
    from sklearn.pipeline import make_pipeline
    from sklearn.metrics import accuracy_score
    X_train, X_test, y_train, y_test = train_test_split(
        X, Y, test_size=0.25, random_state=42, stratify=Y)
    model = make_pipeline(StandardScaler(), LogisticRegression(max_iter=50))
    model.fit(X_train, y_train)
    assert accuracy_score(y_test, model.predict(X_test)) == 1.0
    assert model.score(X_test, y_test) == 1.0


def test_score_classifier_and_regressor():
    clf = sklearn.RandomForestClassifier(n_estimators=3, random_state=0).fit(X, Y)
    assert clf.score(X, Y) == 1.0
    reg = sklearn.LinearRegression().fit([[0.0], [1.0], [2.0]], [1.0, 3.0, 5.0])
    assert abs(reg.score([[0.0], [1.0], [2.0]], [1.0, 3.0, 5.0]) - 1.0) < 1e-4


def test_get_set_params_and_clone():
    clf = sklearn.LogisticRegression(C=2.0)
    assert clf.get_params()['C'] == 2.0
    assert clf.set_params(C=0.5) is clf and clf.C == 0.5
    try:
        clf.set_params(nope=1)
        raise AssertionError('unknown parameter accepted')
    except ValueError:
        pass
    fitted = sklearn.DecisionTreeClassifier(max_depth=2).fit(X, Y)
    copy = sklearn.clone(fitted)
    assert copy is not fitted and copy.max_depth == 2
    from sklearn.exceptions import NotFittedError
    try:
        sklearn.clone(sklearn.LogisticRegression()).predict(X)
        raise AssertionError('unfitted predict returned')
    except NotFittedError:
        pass


def test_train_test_split_forms():
    a, b = sklearn.train_test_split(X, test_size=2, random_state=0)
    assert len(a) == 6 and len(b) == 2
    parts = sklearn.train_test_split(X, Y, Y, train_size=0.5, random_state=0)
    assert len(parts) == 6 and len(parts[0]) == 4 and parts[2] == parts[4]
    y = [0] * 12 + [1] * 4
    rows = [[i] for i in range(16)]
    tr, te, ytr, yte = sklearn.train_test_split(rows, y, test_size=0.25,
                                                random_state=3, stratify=y)
    assert sorted(yte) == [0, 0, 0, 1] and sorted(ytr) == [0] * 9 + [1] * 3
    assert sorted(r[0] for r in tr + te) == list(range(16))


def test_stratified_kfold_and_integer_cv():
    y = [0] * 8 + [1] * 4
    rows = [[float(i)] for i in range(12)]
    seen = []
    for train, test in sklearn.StratifiedKFold(n_splits=4).split(rows, y):
        assert sorted(y[i] for i in test) == [0, 0, 1]
        assert not [i for i in test if i in train]
        seen.extend(test)
    assert sorted(seen) == list(range(12))
    # Labels sorted by class: plain folds would train on a single class.
    scores = sklearn.cross_val_score(sklearn.LogisticRegression(max_iter=30), X, Y, cv=2)
    assert len(scores) == 2
    search = sklearn.GridSearchCV(sklearn.LogisticRegression(max_iter=30),
                                  {'C': [0.1, 1.0]}, cv=2).fit(X, Y)
    assert search.best_params_['C'] in (0.1, 1.0)


def test_classification_report():
    text = sklearn.classification_report([0, 0, 1, 1], [0, 1, 1, 1])
    assert 'precision' in text and 'weighted avg' in text
    d = sklearn.classification_report([0, 0, 1, 1], [0, 1, 1, 1], output_dict=True)
    assert d['0']['precision'] == 1.0 and d['0']['recall'] == 0.5
    assert abs(d['1']['precision'] - 2.0 / 3.0) < 1e-5 and d['1']['support'] == 2
    assert d['accuracy'] == 0.75


def test_table_like_inputs():
    tuples = [tuple(row) for row in X]
    assert sklearn.LogisticRegression(max_iter=30).fit(tuples, tuple(Y)).predict(tuples) == Y
    assert len(sklearn.StandardScaler().fit_transform(tuples)) == 8
    try:
        import numpy as np
        import pandas as pd
    except ImportError:
        return
    A = np.array(X)                         # 2-D array, as in a ported script
    b = np.array(Y)
    assert A.shape == (8, 2)
    fitted = sklearn.LogisticRegression(max_iter=30).fit(A, b)
    assert fitted.predict(A) == Y and fitted.score(A, b) == 1.0
    assert len(sklearn.StandardScaler().fit_transform(A)) == 8
    parts = sklearn.train_test_split(A, b, test_size=0.25, random_state=0, stratify=b)
    assert len(parts[0]) == 6 and len(parts[1]) == 2
    assert len(sklearn.cross_val_score(sklearn.DecisionTreeClassifier(), A, b, cv=2)) == 2
    rows = [np.array(row) for row in X]
    clf = sklearn.RandomForestClassifier(n_estimators=3, random_state=0).fit(rows, np.array(Y))
    assert clf.score(rows, np.array(Y)) == 1.0
    if not hasattr(pd.DataFrame({'a': [1]}), '_d'):
        return                              # real pandas on a CPython host
    frame = pd.DataFrame({'a': [r[0] for r in X], 'b': [r[1] for r in X], 'y': Y})
    model = sklearn.make_pipeline(sklearn.StandardScaler(),
                                  sklearn.LogisticRegression(max_iter=30))
    model.fit(frame[['a', 'b']], frame['y'])
    assert model.predict(frame[['a', 'b']]) == Y
    assert len(sklearn.train_test_split(frame[['a', 'b']], frame['y'], test_size=2)[1]) == 2


def test_neighbors_and_naive_bayes():
    from sklearn.neighbors import KNeighborsClassifier, KNeighborsRegressor
    from sklearn.naive_bayes import GaussianNB
    knn = KNeighborsClassifier(n_neighbors=3).fit(X, Y)
    assert knn.predict(X) == Y and knn.score(X, Y) == 1.0
    assert knn.predict_proba([[0.1, 0.1]]) == [[1.0, 0.0]]
    assert knn.get_params() == {'n_neighbors': 3, 'weights': 'uniform'}
    # 2 of the 3 nearest are class 0; by distance the single near class-1 point wins.
    rows = [[0.0], [1.0], [1.1], [5.0]]
    labels = [1, 0, 0, 0]
    assert KNeighborsClassifier(n_neighbors=3).fit(rows, labels).predict([[0.1]]) == [0]
    assert KNeighborsClassifier(n_neighbors=3, weights='distance').fit(rows, labels).predict([[0.1]]) == [1]
    reg = KNeighborsRegressor(n_neighbors=2).fit([[0.0], [1.0], [2.0], [3.0]], [0.0, 10.0, 20.0, 30.0])
    assert reg.predict([[0.4], [2.6]]) == [5.0, 25.0]
    try:
        KNeighborsClassifier(n_neighbors=9).fit(X, Y)
        raise AssertionError('more neighbours than samples accepted')
    except ValueError:
        pass
    nb = GaussianNB().fit(X, Y)
    assert nb.predict(X) == Y
    # Reference values from scikit-learn 1.x GaussianNB on the same rows.
    assert abs(nb.theta_[0][0] - 0.175) < 1e-5 and abs(nb.theta_[1][1] - 3.225) < 1e-5
    assert abs(nb.var_[0][0] - 0.021875) < 1e-5 and nb.class_prior_ == [0.5, 0.5]
    probs = nb.predict_proba([[0.2, 0.2], [3.4, 3.2]])
    assert probs[0][0] > 0.999 and probs[1][1] > 0.999
    assert abs(sum(probs[0]) - 1.0) < 1e-5
    path = '/tmp/nxsklearn-compat-test.json'
    sklearn.save_model(knn, path)
    assert sklearn.load_model(path).predict(X) == Y
    sklearn.save_model(nb, path)
    assert sklearn.load_model(path).predict(X) == Y
    assert len(sklearn.cross_val_score(GaussianNB(), X, Y, cv=2)) == 2


def test_user_estimator_with_mixins():
    from sklearn.base import BaseEstimator, TransformerMixin

    class AddOne(BaseEstimator, TransformerMixin):
        _param_names = ('amount',)

        def __init__(self, amount=1.0):
            self.amount = amount

        def fit(self, X, y=None):
            return self

        def transform(self, X):
            return [[v + self.amount for v in row] for row in X]

    step = AddOne()
    assert step.fit_transform([[1.0]]) == [[2.0]]
    assert step.set_params(amount=2.0).get_params() == {'amount': 2.0}
    pipe = sklearn.Pipeline([('add', step), ('clf', sklearn.DecisionTreeClassifier(max_depth=2))])
    assert pipe.fit(X, Y).predict(X) == Y


if __name__ == '__main__':
    failed = []
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            try:
                fn()
                print('  ' + name + ' OK')
            except Exception as e:
                failed.append((name, e))
                print('  ' + name + ' FAIL: ' + type(e).__name__ + ' ' + str(e))
    if failed:
        print('FAILED ' + str(len(failed)) + ' tests')
        raise SystemExit(1)
    print('PASS: test_sklearn_compat')
