#!/usr/bin/env python3
"""Parity tests for kernel, neighbor and Naive Bayes NXSK conversion."""
import unittest

import numpy as np

from test_sklearn_export_extended import ExtendedExportTests


class FamilyExportTests(ExtendedExportTests):
    def test_svc_binary_and_multiclass_with_probabilities(self):
        from sklearn.svm import SVC
        self.assert_parity(SVC(kernel="rbf", probability=True, random_state=1).fit(self.X, self.y), tolerance=0.0002)
        X, y = self.multiclass_data()
        self.assert_parity(SVC(kernel="rbf", probability=True, random_state=1).fit(X, y), X)

    def test_svc_kernels_and_nu_svc(self):
        from sklearn.svm import NuSVC, SVC
        for kernel in ("linear", "poly", "sigmoid"):
            with self.subTest(kernel=kernel):
                self.assert_parity(SVC(kernel=kernel, degree=2, coef0=0.1).fit(self.X, self.y))
        self.assert_parity(NuSVC(nu=0.5, kernel="rbf").fit(self.X, self.y))

    def test_precomputed_svm_kernels(self):
        from sklearn.svm import SVC, SVR
        gram = self.X @ self.X.T
        self.assert_parity(SVC(kernel="precomputed").fit(gram, self.y), gram)
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(SVR(kernel="precomputed").fit(gram, target), gram)

    def test_svr_and_one_class_svm(self):
        from sklearn.svm import NuSVR, OneClassSVM, SVR
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(SVR(kernel="rbf").fit(self.X, target))
        self.assert_parity(NuSVR(kernel="linear").fit(self.X, target))
        self.assert_parity(OneClassSVM(kernel="rbf", nu=0.5).fit(self.X))

    def test_knn_classifier_and_regressor(self):
        from sklearn.neighbors import KNeighborsClassifier, KNeighborsRegressor
        for weights in ("uniform", "distance"):
            with self.subTest(weights=weights):
                self.assert_parity(KNeighborsClassifier(n_neighbors=3, weights=weights).fit(self.X, self.y))
        target = 2.0 * self.X[:, 0] + 1.0
        self.assert_parity(KNeighborsRegressor(n_neighbors=3, weights="distance").fit(self.X, target))
        self.assert_parity(KNeighborsRegressor(n_neighbors=2, p=1).fit(
            self.X, np.column_stack([target, -target])))

    def test_naive_bayes_families(self):
        from sklearn.naive_bayes import BernoulliNB, CategoricalNB, ComplementNB, GaussianNB, MultinomialNB
        self.assert_parity(GaussianNB().fit(self.X, self.y))
        X = np.rint(self.X).astype(int)
        for model in (MultinomialNB(), ComplementNB(), BernoulliNB(binarize=1.0), CategoricalNB()):
            with self.subTest(model=type(model).__name__):
                self.assert_parity(model.fit(X, self.y))


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2)
    if not result.result.wasSuccessful():
        raise SystemExit(1)
    print("PASS: test_sklearn_export_families")
