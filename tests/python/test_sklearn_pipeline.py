"""MicroPython tests for sklearn composition, search and model persistence."""
import sys

if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import sklearn


def _approx(a, b, tol=1e-4):
    assert abs(a - b) <= tol, str(a) + " != " + str(b)


def _data():
    X = [[0.0, 0.0], [0.2, 0.1], [0.1, 0.3], [0.4, 0.2],
         [3.0, 3.0], [3.2, 2.8], [3.5, 3.3], [4.0, 3.8],
         [0.3, 0.1], [3.4, 3.1], [0.2, 0.4], [3.7, 3.4]]
    y = [0, 0, 0, 0, 1, 1, 1, 1, 0, 1, 0, 1]
    return X, y


def test_simple_imputer_strategies():
    X = [[1.0, None], [3.0, 2.0], [None, 4.0]]
    imp = sklearn.SimpleImputer(strategy='mean')
    assert imp.fit_transform(X) == [[1.0, 3.0], [3.0, 2.0], [2.0, 4.0]]
    imp = sklearn.SimpleImputer(strategy='most_frequent')
    assert imp.fit_transform([['a'], ['a'], ['b']])[0] == ['a']
    imp = sklearn.SimpleImputer(strategy='constant', fill_value=9.0)
    assert imp.fit_transform([[None]]) == [[9.0]]


def test_one_hot_encoder_and_unknown():
    enc = sklearn.OneHotEncoder(handle_unknown='ignore')
    encoded = enc.fit_transform([['red', 1], ['blue', 1], ['red', 0]])
    assert encoded == [[0.0, 1.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0],
                       [0.0, 1.0, 1.0, 0.0]]
    assert enc.transform([['green', 0]]) == [[0.0, 0.0, 1.0, 0.0]]
    dropped = sklearn.OneHotEncoder(drop='first')
    assert dropped.fit_transform([['a'], ['b'], ['a']]) == [[0.0], [1.0], [0.0]]


def test_column_transformer_pipeline():
    ct = sklearn.ColumnTransformer([
        ('num', sklearn.make_pipeline(
            sklearn.SimpleImputer(strategy='mean'), sklearn.StandardScaler()), [0]),
        ('cat', sklearn.OneHotEncoder(handle_unknown='ignore'), [1]),
    ])
    pipe = sklearn.Pipeline([('prep', ct), ('clf', sklearn.LogisticRegression(max_iter=150))])
    X = [[0.0, 'a'], [0.2, 'a'], [None, 'a'], [3.0, 'b'], [3.2, 'b'], [4.0, 'b']]
    y = [0, 0, 0, 1, 1, 1]
    pipe.fit(X, y)
    assert pipe.predict(X) == y
    assert pipe.named_steps['prep'] is ct
    assert pipe.get_params()['clf__C'] == 1.0


def test_pipeline_random_forest_round_trip():
    X, y = _data()
    pipe = sklearn.Pipeline([
        ('scale', sklearn.StandardScaler()),
        ('clf', sklearn.RandomForestClassifier(n_estimators=3, max_depth=3, random_state=7)),
    ]).fit(X, y)
    expected = pipe.predict(X)
    path = '/tmp/nxsklearn-pipeline-test.json'
    pipe.save(path)
    restored = sklearn.Pipeline.load(path)
    assert restored.predict(X) == expected
    for a, b in zip(pipe.predict_proba(X), restored.predict_proba(X)):
        for pa, pb in zip(a, b):
            _approx(pa, pb)


def test_standalone_estimator_round_trip():
    model = sklearn.Ridge(alpha=0.1).fit([[0.0], [1.0], [2.0]], [1.0, 3.0, 5.0])
    path = '/tmp/nxsklearn-ridge-test.json'
    sklearn.save_model(model, path)
    restored = sklearn.load_model(path)
    for a, b in zip(model.predict([[3.0], [4.0]]), restored.predict([[3.0], [4.0]])):
        _approx(a, b)


def test_cross_val_score_does_not_mutate_estimator():
    X, y = _data()
    pipe = sklearn.make_pipeline(sklearn.StandardScaler(),
                                sklearn.LogisticRegression(max_iter=80))
    scores = sklearn.cross_val_score(pipe, X, y, cv=3)
    assert len(scores) == 3
    assert pipe.steps[0][1].mean_ is None
    assert min(scores) >= 0.75, str(scores)


def test_grid_search_cv():
    X, y = _data()
    pipe = sklearn.make_pipeline(sklearn.StandardScaler(),
                                sklearn.LogisticRegression(max_iter=100))
    search = sklearn.GridSearchCV(pipe, {
        'logisticregression__C': [0.1, 1.0],
        'logisticregression__lr': [0.05, 0.1],
    }, cv=3).fit(X, y)
    assert search.best_params_['logisticregression__C'] in (0.1, 1.0)
    assert len(search.cv_results_['mean_test_score']) == 4
    assert len(search.cv_results_['split0_test_score']) == 4
    assert search.best_estimator_ is not pipe
    assert search.predict(X) == search.best_estimator_.predict(X)


def test_grid_search_standalone_parameter():
    X, y = _data()
    search = sklearn.model_selection.GridSearchCV(
        sklearn.RandomForestClassifier(random_state=3),
        {'n_estimators': [2, 3], 'max_depth': [2]}, cv=3).fit(X, y)
    assert search.best_params_['max_depth'] == 2


def test_local_load_refuses_host_origin():
    import json
    path = '/tmp/nxsklearn-origin-test.json'
    document = {'format': 'nxsklearn', 'version': 1, 'origin': 'host',
                'model': {'__estimator__': 'StandardScaler', 'params': {},
                          'state': {'mean_': [0.0], 'scale_': [1.0]}}}
    with open(path, 'w') as handle:
        handle.write(json.dumps(document))
    try:
        sklearn.load_model(path)
        raise AssertionError('unsigned host model was accepted')
    except ValueError:
        pass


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
    print('PASS: test_sklearn_pipeline')
