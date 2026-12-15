#!/usr/bin/env python3
"""Parity tests for boosted ensembles and IsolationForest conversion."""
import unittest

import numpy as np

from test_sklearn_export_extended import ExtendedExportTests
import sklearn_export as export


class EnsembleExportTests(ExtendedExportTests):
    def test_multiclass_gradient_boosting(self):
        from sklearn.ensemble import GradientBoostingClassifier
        X, y = self.multiclass_data()
        model = GradientBoostingClassifier(n_estimators=4, max_depth=2, random_state=1).fit(X, y)
        self.assert_parity(model, X)

    def test_adaboost_classifier_and_regressor(self):
        from sklearn.ensemble import AdaBoostClassifier, AdaBoostRegressor
        self.assert_parity(AdaBoostClassifier(n_estimators=4, random_state=1).fit(self.X, self.y))
        X, y = self.multiclass_data()
        self.assert_parity(AdaBoostClassifier(n_estimators=4, random_state=1).fit(X, y), X)
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(AdaBoostRegressor(n_estimators=4, random_state=1).fit(self.X, target))

    def test_adaboost_with_linear_base_estimators(self):
        from sklearn.ensemble import AdaBoostClassifier, AdaBoostRegressor
        from sklearn.linear_model import LogisticRegression, Ridge
        self.assert_parity(AdaBoostClassifier(
            estimator=LogisticRegression(max_iter=100), n_estimators=3, random_state=2).fit(self.X, self.y))
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(AdaBoostRegressor(
            estimator=Ridge(), n_estimators=3, random_state=2).fit(self.X, target))

    def test_hist_gradient_boosting(self):
        from sklearn.ensemble import HistGradientBoostingClassifier, HistGradientBoostingRegressor
        self.assert_parity(HistGradientBoostingClassifier(
            max_iter=4, max_depth=3, random_state=1).fit(self.X, self.y))
        X, y = self.multiclass_data()
        self.assert_parity(HistGradientBoostingClassifier(
            max_iter=4, max_depth=3, random_state=1).fit(X, y), X)
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(HistGradientBoostingRegressor(
            max_iter=4, max_depth=3, random_state=1).fit(self.X, target))

    def test_hist_gradient_boosting_categorical(self):
        from sklearn.ensemble import HistGradientBoostingClassifier
        X = np.array([[0, 0], [0, 1], [1, 0], [1, 1], [2, 0], [2, 1],
                      [0, 2], [1, 2], [2, 2], [0, 0], [1, 0], [2, 1]], dtype=float)
        y = np.array([0, 0, 1, 1, 2, 2, 0, 1, 2, 0, 1, 2])
        model = HistGradientBoostingClassifier(
            max_iter=4, max_depth=3, categorical_features=[0], random_state=1).fit(X, y)
        self.assert_parity(model, X)

    def test_isolation_forest(self):
        from sklearn.ensemble import IsolationForest
        model = IsolationForest(n_estimators=5, max_samples=8, random_state=3).fit(self.X)
        self.assert_parity(model)
        converted = export.convert(model, self.device)
        for expected, actual in zip(model.decision_function(self.X),
                                    converted.decision_function(self.X.tolist())):
            self.assertAlmostEqual(expected, actual, delta=1e-5)


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2)
    if not result.result.wasSuccessful():
        raise SystemExit(1)
    print("PASS: test_sklearn_export_ensembles")
