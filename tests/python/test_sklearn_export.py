#!/usr/bin/env python3
"""Host-only parity tests for real scikit-learn -> NXSK pipeline export."""
import json
import math
import pathlib
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

try:
    import numpy as np
    import sklearn_export as export
    from sklearn.compose import ColumnTransformer
    from sklearn.ensemble import GradientBoostingClassifier, RandomForestClassifier, RandomForestRegressor
    from sklearn.impute import SimpleImputer
    from sklearn.linear_model import LogisticRegression, Ridge
    from sklearn.pipeline import Pipeline
    from sklearn.preprocessing import OneHotEncoder, StandardScaler
    from sklearn.svm import SVC
except ImportError as error:
    raise unittest.SkipTest("real scikit-learn and numpy are required: " + str(error))


class ExportParityTests(unittest.TestCase):
    def setUp(self):
        self.device = export.device_module()
        self.X = np.array([
            [0.0, 0.0], [0.2, 0.1], [0.1, 0.3], [0.4, 0.2],
            [3.0, 3.0], [3.2, 2.8], [3.5, 3.3], [4.0, 3.8],
            [0.3, 0.1], [3.4, 3.1], [0.2, 0.4], [3.7, 3.4],
        ])
        self.y = np.array([0, 0, 0, 0, 1, 1, 1, 1, 0, 1, 0, 1])

    def assert_parity(self, model, rows):
        converted = export.convert(model, self.device)
        export.check_parity(model, converted, rows)
        document = self.device._model_to_dict(converted, "host")
        restored = self.device._model_from_dict(json.loads(json.dumps(document)), "host")
        export.check_parity(model, restored, rows)
        with self.assertRaisesRegex(RuntimeError, "prediction-only"):
            restored.fit(rows)

    def test_scaled_random_forest_pipeline_and_json_round_trip(self):
        model = Pipeline([
            ("scale", StandardScaler()),
            ("clf", RandomForestClassifier(n_estimators=4, max_depth=3, random_state=7)),
        ]).fit(self.X, self.y)
        self.assert_parity(model, self.X.tolist())

    def test_mixed_column_transformer(self):
        rows = np.array([[0.0, "a"], [0.2, "a"], [np.nan, "a"],
                         [3.0, "b"], [3.2, "b"], [4.0, "b"]], dtype=object)
        model = Pipeline([
            ("prep", ColumnTransformer([
                ("num", Pipeline([("impute", SimpleImputer()), ("scale", StandardScaler())]), [0]),
                ("cat", OneHotEncoder(handle_unknown="ignore", sparse_output=False), [1]),
            ])),
            ("clf", LogisticRegression(max_iter=500)),
        ]).fit(rows, [0, 0, 0, 1, 1, 1])
        self.assert_parity(model, rows.tolist())

    def test_multinomial_logistic_regression_uses_softmax(self):
        extra = np.array([[6.0, 0.0], [0.0, 6.0], [6.0, 6.0],
                          [5.8, 0.2], [0.2, 5.7], [5.5, 5.9]])
        X = np.vstack([self.X, extra])
        y = np.array([0] * len(self.X) + [1, 2, 1, 2, 1, 2])
        model = LogisticRegression(max_iter=1000).fit(X, y)
        self.assert_parity(model, X.tolist())

    def test_random_forest_regressor(self):
        model = RandomForestRegressor(n_estimators=3, max_depth=3, random_state=2)
        model.fit(self.X, 2.0 * self.X[:, 0] + 1.0)
        converted = export.convert(model, self.device)
        for expected, actual in zip(model.predict(self.X), converted.predict(self.X.tolist())):
            self.assertTrue(math.isclose(expected, actual, abs_tol=1e-6))

    def test_binary_gradient_boosting(self):
        model = GradientBoostingClassifier(n_estimators=4, max_depth=2, random_state=1)
        model.fit(self.X, self.y)
        self.assert_parity(model, self.X.tolist())

    def test_additional_supported_estimators(self):
        from sklearn.cluster import KMeans
        from sklearn.decomposition import PCA
        from sklearn.ensemble import GradientBoostingRegressor
        from sklearn.neural_network import MLPClassifier
        from sklearn.svm import LinearSVC

        self.assert_parity(LinearSVC(max_iter=100).fit(self.X, self.y), self.X.tolist())
        self.assert_parity(Ridge(alpha=0.5).fit(self.X, self.y), self.X.tolist())
        self.assert_parity(KMeans(n_clusters=2, n_init=2, random_state=3).fit(self.X), self.X.tolist())
        self.assert_parity(GradientBoostingRegressor(
            n_estimators=3, max_depth=2, random_state=1).fit(self.X, self.y), self.X.tolist())
        mlp = MLPClassifier(hidden_layer_sizes=(3,), max_iter=10, random_state=2).fit(self.X, self.y)
        self.assert_parity(mlp, self.X.tolist())
        pca = PCA(n_components=1, random_state=2).fit(self.X)
        converted = export.convert(pca, self.device)
        for expected, actual in zip(pca.transform(self.X), converted.transform(self.X.tolist())):
            self.assertTrue(math.isclose(expected[0], actual[0], abs_tol=1e-6))

    def test_multioutput_regression(self):
        model = Ridge().fit(self.X, np.column_stack([self.y, self.y]))
        self.assert_parity(model, self.X.tolist())

    def test_signed_artifact_binds_body_and_device_path(self):
        try:
            from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        except ImportError:
            self.skipTest("cryptography is required for the signing test")
        import sign_config
        model = Pipeline([("scale", StandardScaler()), ("reg", Ridge())])
        model.fit(self.X, 2.0 * self.X[:, 0] + 1.0)
        document = export.export_document(model, self.device)
        body = json.dumps(document, sort_keys=True, separators=(",", ":")).encode()
        key = Ed25519PrivateKey.generate()
        path = "/opt/nxmodels/test.nxsk.json"
        from sign_ota_manifest import mldsa_keygen
        with tempfile.TemporaryDirectory() as tmp:
            mldsa_path = pathlib.Path(tmp) / "signer.pem"
            mldsa_keygen(mldsa_path, None)
            record = sign_config.sign_detached(
                body, path, sign_config.ROLE_TAGS["config"], 9, key, mldsa_path,
            )
            public = key.public_key()
            self.assertEqual(
                sign_config.verify_detached(body, record, path, 6, public, mldsa_path), 9,
            )
            with self.assertRaises(ValueError):
                sign_config.verify_detached(body + b" ", record, path, 6, public, mldsa_path)
            with self.assertRaises(ValueError):
                sign_config.verify_detached(
                    body, record, "/opt/nxmodels/other.json", 6, public, mldsa_path,
                )


if __name__ == "__main__":
    result = unittest.main(exit=False, verbosity=2)
    if not result.result.wasSuccessful():
        raise SystemExit(1)
    print("PASS: test_sklearn_export")
