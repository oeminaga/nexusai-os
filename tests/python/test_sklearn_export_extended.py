#!/usr/bin/env python3
"""Parity tests for the extended real-sklearn NXSK conversion surface."""
import json
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

try:
    import numpy as np
    import sklearn_export as export
except ImportError as error:
    raise unittest.SkipTest("real scikit-learn and numpy are required: " + str(error))


class ExtendedExportTests(unittest.TestCase):
    def setUp(self):
        self.device = export.device_module()
        self.X = np.array([
            [0.0, 0.0], [0.2, 0.1], [0.1, 0.3], [0.4, 0.2],
            [3.0, 3.0], [3.2, 2.8], [3.5, 3.3], [4.0, 3.8],
            [0.3, 0.1], [3.4, 3.1], [0.2, 0.4], [3.7, 3.4],
        ])
        self.y = np.array([0, 0, 0, 0, 1, 1, 1, 1, 0, 1, 0, 1])

    def assert_parity(self, model, rows=None, tolerance=1e-5):
        rows = self.X if rows is None else np.asarray(rows, dtype=object).tolist()
        if hasattr(rows, "tolist"):
            rows = rows.tolist()
        converted = export.convert(model, self.device)
        export.check_parity(model, converted, rows, tolerance)
        document = self.device._model_to_dict(converted, "host")
        restored = self.device._model_from_dict(json.loads(json.dumps(document)), "host")
        export.check_parity(model, restored, rows, tolerance)
        with self.assertRaisesRegex(RuntimeError, "prediction-only"):
            restored.fit(rows)

    def multiclass_data(self):
        extra = np.array([[6.0, 0.0], [0.0, 6.0], [6.0, 6.0],
                          [5.8, 0.2], [0.2, 5.7], [5.5, 5.9]])
        return np.vstack([self.X, extra]), np.array([0] * len(self.X) + [1, 2, 1, 2, 1, 2])

    def test_multiclass_linear_classifiers(self):
        from sklearn.linear_model import SGDClassifier
        from sklearn.svm import LinearSVC
        X, y = self.multiclass_data()
        self.assert_parity(LinearSVC(max_iter=200).fit(X, y), X)
        self.assert_parity(SGDClassifier(loss="log_loss", max_iter=100, random_state=1).fit(X, y), X)

    def test_multioutput_trees_and_forests(self):
        from sklearn.ensemble import RandomForestClassifier, RandomForestRegressor
        from sklearn.tree import DecisionTreeClassifier, DecisionTreeRegressor
        y_class = np.column_stack([self.y, 1 - self.y])
        y_reg = np.column_stack([self.y * 2.0, self.y * -1.0])
        for model in (
            DecisionTreeClassifier(max_depth=3, random_state=1).fit(self.X, y_class),
            RandomForestClassifier(n_estimators=3, max_depth=3, random_state=1).fit(self.X, y_class),
            DecisionTreeRegressor(max_depth=3, random_state=1).fit(self.X, y_reg),
            RandomForestRegressor(n_estimators=3, max_depth=3, random_state=1).fit(self.X, y_reg),
        ):
            with self.subTest(model=type(model).__name__):
                self.assert_parity(model)

    def test_extra_trees_and_linear_regularization(self):
        from sklearn.ensemble import ExtraTreesClassifier, ExtraTreesRegressor
        from sklearn.linear_model import ElasticNet, Lasso
        self.assert_parity(ExtraTreesClassifier(n_estimators=4, max_depth=3, random_state=2).fit(self.X, self.y))
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(ExtraTreesRegressor(n_estimators=4, max_depth=3, random_state=2).fit(self.X, target))
        self.assert_parity(ElasticNet(alpha=0.01, l1_ratio=0.2).fit(self.X, target))
        self.assert_parity(Lasso(alpha=0.01).fit(self.X, target))

    def test_pca_whitening(self):
        from sklearn.decomposition import PCA
        model = PCA(n_components=2, whiten=True, random_state=1).fit(self.X)
        converted = export.convert(model, self.device)
        for expected, actual in zip(model.transform(self.X), converted.transform(self.X.tolist())):
            for a, b in zip(expected, actual):
                self.assertAlmostEqual(a, b, delta=1e-5)

    def test_named_columns_boolean_masks_and_sparse_one_hot(self):
        from sklearn.compose import ColumnTransformer
        from sklearn.linear_model import LogisticRegression
        from sklearn.pipeline import Pipeline
        from sklearn.preprocessing import OneHotEncoder, StandardScaler
        self.assertEqual(export.columns("age", 3, ["age", "group", "ignored"]), [0])
        self.assertEqual(export.columns(["age", "group"], 3, ["age", "group", "ignored"]), [0, 1])
        rows = np.array([[10.0, "a", 0], [11.0, "a", 0], [12.0, "a", 0],
                         [50.0, "b", 1], [51.0, "b", 1], [52.0, "b", 1]], dtype=object)
        labels = [0, 0, 0, 1, 1, 1]
        masked = Pipeline([
            ("prep", ColumnTransformer([
                ("num", StandardScaler(), [True, False, False]),
                ("cat", OneHotEncoder(sparse_output=True), [False, True, False]),
            ])),
            ("clf", LogisticRegression(max_iter=200)),
        ]).fit(rows, labels)
        self.assert_parity(masked, rows)


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2)
    if not result.result.wasSuccessful():
        raise SystemExit(1)
    print("PASS: test_sklearn_export_extended")
