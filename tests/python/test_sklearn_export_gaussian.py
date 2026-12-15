#!/usr/bin/env python3
"""Parity tests for Gaussian-process model conversion."""
import unittest

import numpy as np

from test_sklearn_export_extended import ExtendedExportTests


class GaussianProcessExportTests(ExtendedExportTests):
    def test_gaussian_process_regressor_kernels(self):
        from sklearn.gaussian_process import GaussianProcessRegressor
        from sklearn.gaussian_process.kernels import RBF, Matern, RationalQuadratic, DotProduct, ConstantKernel, WhiteKernel
        target = 2.0 * self.X[:, 0] + 1.0
        kernels = [
            RBF(length_scale=1.5),
            Matern(length_scale=1.5, nu=0.3),
            Matern(length_scale=1.5, nu=1.2),
            Matern(length_scale=1.5, nu=1.5),
            Matern(length_scale=1.5, nu=2.5),
            Matern(length_scale=1.5, nu=2.7),
            Matern(length_scale=1.5, nu=4.2),
            RationalQuadratic(length_scale=1.5, alpha=0.8),
            DotProduct(sigma_0=0.5),
            ConstantKernel(2.0) * RBF(length_scale=1.5) + WhiteKernel(noise_level=0.1),
        ]
        for kernel in kernels:
            with self.subTest(kernel=type(kernel).__name__):
                model = GaussianProcessRegressor(kernel=kernel, optimizer=None).fit(self.X, target)
                self.assert_parity(model)

    def test_gaussian_process_regressor_multioutput(self):
        from sklearn.gaussian_process import GaussianProcessRegressor
        from sklearn.gaussian_process.kernels import RBF
        target = np.column_stack([2.0 * self.X[:, 0] + 1.0, -self.X[:, 1]])
        model = GaussianProcessRegressor(kernel=RBF(), optimizer=None).fit(self.X, target)
        self.assert_parity(model)

    def test_gaussian_process_classifier(self):
        from sklearn.gaussian_process import GaussianProcessClassifier
        from sklearn.gaussian_process.kernels import RBF, Matern, ExpSineSquared
        for kernel in (RBF(length_scale=1.5), Matern(length_scale=1.5, nu=0.5),
                       ExpSineSquared(length_scale=1.0, periodicity=0.5)):
            with self.subTest(kernel=type(kernel).__name__):
                model = GaussianProcessClassifier(kernel=kernel, optimizer=None).fit(self.X, self.y)
                self.assert_parity(model, tolerance=0.001)

    def test_gaussian_process_classifier_multiclass(self):
        from sklearn.gaussian_process import GaussianProcessClassifier
        from sklearn.gaussian_process.kernels import RBF
        X, y = self.multiclass_data()
        model = GaussianProcessClassifier(kernel=RBF(), optimizer=None, multi_class="one_vs_rest").fit(X, y)
        self.assert_parity(model, X, tolerance=0.001)
        ovo = GaussianProcessClassifier(kernel=RBF(), optimizer=None, multi_class="one_vs_one").fit(X, y)
        self.assert_parity(ovo, X, tolerance=0.001)


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2)
    if not result.result.wasSuccessful():
        raise SystemExit(1)
    print("PASS: test_sklearn_export_gaussian")
