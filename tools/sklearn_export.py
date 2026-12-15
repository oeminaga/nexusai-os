#!/usr/bin/env python3
"""Export a fitted scikit-learn pipeline to NexusAI's signed NXSK v1 format.

The input is a joblib file containing a FITTED estimator or Pipeline. Loading
joblib can execute code: only load artifacts produced by your own training
process. The output JSON contains no pickle/opcodes and is safe to parse on the
device. With --key, a detached NXSC record binds the exact bytes to --device-path
using the device's ConfigVerify role (trusted-key slot 0xD607).

Example:
  .venv-wm/bin/python tools/sklearn_export.py \
    --model .state/clinical.joblib --out .state/clinical.nxsk.json \
    --device-path /opt/nxmodels/clinical.nxsk.json --key $KEY_PEM \
    --check-input .state/check-rows.json

Deploy both the .json and .json.sig files, then use
``sklearn.load_model(path, signed=True)`` on the device. Provisioning the public
key uses NEXUSAI_CONF_VERIFY_PUBKEY at image-build/provisioning time.

Dependencies: scikit-learn and joblib for export; cryptography for signing.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import pathlib
import sys
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parent.parent


def device_module():
    spec = importlib.util.spec_from_file_location(
        "nxsklearn_device", ROOT / "micropython_port" / "sklearn.py"
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def plain(value: Any) -> Any:
    """Convert numpy/scipy scalar and array values to bounded JSON values."""
    # ndarray.item() also accepts a one-element array and would silently turn
    # [x] into x. tolist() preserves the fitted state's rank in every case.
    if hasattr(value, "tolist"):
        return plain(value.tolist())
    if hasattr(value, "item") and not isinstance(value, (str, bytes)):
        return plain(value.item())
    if type(value).__name__ == "RandomState":
        return None
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, float) and not math.isfinite(value):
        return None
    if value is None or isinstance(value, (str, bool, int, float)):
        return value
    raise TypeError(f"cannot convert {type(value).__name__} to model JSON")


def columns(value: Any, n_features: int, feature_names: Any = None) -> list[int]:
    if isinstance(value, slice):
        return list(range(n_features))[value]
    if isinstance(value, str):
        if feature_names is None:
            raise TypeError("named columns require fitted feature_names_in_")
        return [list(feature_names).index(value)]
    if isinstance(value, int) or hasattr(value, "item") and not hasattr(value, "tolist"):
        return [int(value)]
    raw = value.tolist() if hasattr(value, "tolist") else value
    if isinstance(raw, int):
        return [raw]
    if isinstance(raw, (list, tuple)) and all(isinstance(v, bool) for v in raw):
        if len(raw) != n_features:
            raise TypeError("boolean column mask has the wrong length")
        return [i for i, selected in enumerate(raw) if selected]
    if isinstance(raw, (list, tuple)) and all(isinstance(v, str) for v in raw):
        if feature_names is None:
            raise TypeError("named columns require fitted feature_names_in_")
        return [list(feature_names).index(name) for name in raw]
    if isinstance(raw, (list, tuple)) and all(isinstance(v, int) for v in raw):
        return list(raw)
    raise TypeError("unsupported column selector")


def svm_state(model: Any) -> dict[str, Any]:
    classifier = type(model).__name__ in ("SVC", "NuSVC")
    n_support = plain(model._n_support)
    if not classifier:
        n_support = [0, len(model.support_)]
    return {
        "support_vectors": plain(model.support_vectors_),
        "support": plain(model.support_),
        "dual_coef": plain(model.dual_coef_),
        "intercept": plain(model.intercept_),
        "n_support": n_support,
        "classes": plain(getattr(model, "classes_", [0, 1])),
        "kernel": model.kernel,
        "gamma": float(model._gamma),
        "degree": int(model.degree),
        "coef0": float(model.coef0),
        "probability": bool(getattr(model, "probability", False)),
        "probA": plain(getattr(model, "_probA", [])),
        "probB": plain(getattr(model, "_probB", [])),
    }


def gp_kernel_state(kernel: Any) -> dict[str, Any]:
    kind = type(kernel).__name__
    if kind in ("Sum", "Product"):
        return {"kind": kind, "k1": gp_kernel_state(kernel.k1), "k2": gp_kernel_state(kernel.k2)}
    state = {"kind": kind}
    for attr in ("constant_value", "length_scale", "noise_level", "sigma_0", "nu", "alpha", "periodicity"):
        if hasattr(kernel, attr):
            state[attr] = plain(getattr(kernel, attr))
    return state


def gpc_state(model: Any) -> dict[str, Any]:
    return {
        "X": plain(model.X_train_), "y": plain(model.y_train_), "pi": plain(model.pi_),
        "W_sr": plain(model.W_sr_), "L": plain(model.L_), "kernel": gp_kernel_state(model.kernel_),
        "classes": plain(model.classes_),
    }


def convert(model: Any, device: Any | None = None) -> Any:
    """Return the equivalent device-shim object, never a pickled object."""
    device = device or device_module()
    name = type(model).__name__

    if name == "Pipeline":
        return device.Pipeline([(step_name, convert(step, device))
                                for step_name, step in model.steps])

    if name == "ColumnTransformer":
        transformers = []
        for step_name, transformer, selected in model.transformers_:
            if step_name == "remainder":
                continue
            selected = columns(selected, model.n_features_in_, getattr(model, "feature_names_in_", None))
            if transformer in ("drop", "passthrough"):
                converted = transformer
            else:
                converted = convert(transformer, device)
            transformers.append((step_name, converted, selected))
        result = device.ColumnTransformer(transformers, remainder=model.remainder)
        result.transformers_ = result.transformers
        result.named_transformers_ = {n: t for n, t, _ in transformers}
        return result

    if name == "SimpleImputer":
        missing = model.missing_values
        if isinstance(missing, float) and math.isnan(missing):
            missing = None
        result = device.SimpleImputer(
            missing_values=missing,
            strategy=model.strategy,
            fill_value=plain(model.fill_value),
            keep_empty_features=bool(getattr(model, "keep_empty_features", False)),
        )
        result.statistics_ = plain(model.statistics_)
        result.n_features_in_ = int(model.n_features_in_)
        return result

    if name == "OneHotEncoder":
        result = device.OneHotEncoder(
            categories=[plain(c) for c in model.categories_],
            drop=plain(model.drop),
            sparse_output=False,
            handle_unknown=model.handle_unknown,
        )
        result.categories_ = [plain(c) for c in model.categories_]
        result.drop_idx_ = plain(getattr(model, "drop_idx_", [None] * len(result.categories_)))
        result.n_features_in_ = int(model.n_features_in_)
        return result

    if name == "StandardScaler":
        result = device.StandardScaler()
        result.mean_ = plain(model.mean_)
        result.scale_ = plain(model.scale_)
        return result

    if name == "MinMaxScaler":
        result = device.MinMaxScaler(tuple(plain(model.feature_range)))
        for attr in ("data_min_", "data_max_", "scale_", "min_"):
            setattr(result, attr, plain(getattr(model, attr)))
        return result

    if name == "GaussianProcessRegressor":
        return device._HostEstimator("gpr", {
            "X": plain(model.X_train_), "alpha": plain(model.alpha_),
            "mean": plain(model._y_train_mean), "std": plain(model._y_train_std),
            "kernel": gp_kernel_state(model.kernel_),
        })

    if name == "GaussianProcessClassifier":
        if model.n_classes_ == 2:
            state = gpc_state(model.base_estimator_)
            state["classes"] = plain(model.classes_)
            return device._HostEstimator("gpc", state)
        pairs = [(i, j) for i in range(model.n_classes_) for j in range(i + 1, model.n_classes_)]
        models = []
        for index, estimator in enumerate(model.base_estimator_.estimators_):
            state = gpc_state(estimator)
            state["positive_class"] = index
            if model.multi_class == "one_vs_one":
                state["class_pair"] = pairs[index]
            models.append(state)
        kind = "gpc_multiclass" if model.multi_class == "one_vs_rest" else "gpc_ovo"
        return device._HostEstimator(kind, {
            "models": models, "classes": plain(model.classes_),
        })

    if name in ("KNeighborsClassifier", "KNeighborsRegressor"):
        kind = "knn_classifier" if name == "KNeighborsClassifier" else "knn_regressor"
        return device._HostEstimator(kind, {
            "X": plain(model._fit_X), "y": plain(model._y),
            "classes": plain(getattr(model, "classes_", [])),
            "k": int(model.n_neighbors), "weights": model.weights, "p": int(model.p),
        })

    if name in ("GaussianNB", "MultinomialNB", "ComplementNB", "BernoulliNB", "CategoricalNB"):
        kind = {"GaussianNB": "gaussian_nb", "MultinomialNB": "multinomial_nb",
                "ComplementNB": "complement_nb", "BernoulliNB": "bernoulli_nb",
                "CategoricalNB": "categorical_nb"}[name]
        state = {"kind": kind, "classes": plain(model.classes_)}
        if name == "GaussianNB":
            state.update(prior=plain(model.class_prior_), theta=plain(model.theta_),
                         var=plain(model.var_))
        else:
            state.update(prior=plain(model.class_log_prior_),
                         feature_log_prob=plain(model.feature_log_prob_))
            if name == "BernoulliNB":
                state["binarize"] = plain(model.binarize)
        return device._HostEstimator(kind, state)

    if name in ("SVC", "NuSVC", "SVR", "NuSVR", "OneClassSVM"):
        kind = "svc" if name in ("SVC", "NuSVC") else \
            "svr" if name in ("SVR", "NuSVR") else "one_class_svm"
        return device._HostEstimator(kind, svm_state(model))

    if name in ("LinearRegression", "Ridge", "RidgeCV", "ElasticNet", "ElasticNetCV",
                "Lasso", "LassoCV"):
        return device._HostEstimator("linear", {
            "coef": plain(model.coef_), "intercept": plain(model.intercept_),
        })

    if name == "LogisticRegression":
        result = device.LogisticRegression(
            C=float(model.C), max_iter=int(model.max_iter),
            fit_intercept=bool(model.fit_intercept),
        )
        result.coef_ = plain(model.coef_)
        result.intercept_ = plain(model.intercept_)
        result.classes_ = plain(model.classes_)
        result._host_multinomial = len(result.classes_) > 2
        return result

    if name in ("SGDClassifier", "LinearSVC"):
        return device._HostEstimator("linear_classifier", {
            "coef": plain(model.coef_), "intercept": plain(model.intercept_),
            "classes": plain(model.classes_),
        })

    if name in ("DecisionTreeClassifier", "DecisionTreeRegressor"):
        if model.n_outputs_ > 1:
            kind = "multi_tree_classifier" if name == "DecisionTreeClassifier" else "multi_tree_regressor"
            return device._HostEstimator(kind, {
                "trees": [host_tree_state(model, device)], "classes": plain(getattr(model, "classes_", [])),
            })
        return convert_tree(model, device)

    if name in ("RandomForestClassifier", "RandomForestRegressor",
                "ExtraTreesClassifier", "ExtraTreesRegressor"):
        classifier = name in ("RandomForestClassifier", "ExtraTreesClassifier")
        if model.n_outputs_ > 1:
            kind = "multi_forest_classifier" if classifier else "multi_forest_regressor"
            return device._HostEstimator(kind, {
                "trees": [host_tree_state(tree, device) for tree in model.estimators_],
                "classes": plain(getattr(model, "classes_", [])),
            })
        device_name = "RandomForestClassifier" if classifier else "RandomForestRegressor"
        params = dict(
            n_estimators=int(model.n_estimators), max_depth=plain(model.max_depth),
            min_samples_split=int(model.min_samples_split),
            max_features=plain(model.max_features), random_state=plain(model.random_state),
            bootstrap=bool(model.bootstrap),
        )
        if classifier:
            params["criterion"] = model.criterion
        result = getattr(device, device_name)(**params)
        result.estimators_ = [convert_tree(tree, device) for tree in model.estimators_]
        result.n_features_ = int(model.n_features_in_)
        result.feature_importances_ = plain(model.feature_importances_)
        if classifier:
            result.classes_ = plain(model.classes_)
        return result

    if name in ("AdaBoostClassifier", "AdaBoostRegressor"):
        estimators = [convert(estimator, device) for estimator in model.estimators_]
        if name == "AdaBoostClassifier":
            return device._HostEstimator("adaboost_classifier", {
                "estimators": estimators, "weights": plain(model.estimator_weights_),
                "classes": plain(model.classes_),
            })
        return device._HostEstimator("adaboost_regressor", {
            "estimators": estimators, "weights": plain(model.estimator_weights_),
        })

    if name in ("HistGradientBoostingClassifier", "HistGradientBoostingRegressor"):
        kind = "hist_gradient_boosting_classifier" if name.endswith("Classifier") \
            else "hist_gradient_boosting_regressor"
        cat_bitsets, _ = model._bin_mapper.make_known_categories_bitsets()
        return device._HostEstimator(kind, {
            "baseline": plain(model._baseline_prediction)[0],
            "trees": [[{"nodes": [{key: plain(value) for key, value in
                                  zip(predictor.nodes.dtype.names, node)}
                                 for node in predictor.nodes]}
                      for predictor in stage] for stage in model._predictors],
            "classes": plain(getattr(model, "classes_", [])),
            "loss": model.loss,
            "cat_bitsets": plain(cat_bitsets),
        })

    if name == "IsolationForest":
        return device._HostEstimator("isolation_forest", {
            "trees": [host_tree_state(tree, device) for tree in model.estimators_],
            "max_samples": int(model._max_samples), "offset": float(model.offset_),
        })

    if name in ("GradientBoostingClassifier", "GradientBoostingRegressor"):
        if name == "GradientBoostingClassifier" and len(model.classes_) > 2:
            import numpy as np
            return device._HostEstimator("gradient_boosting_classifier", {
                "init": plain(model._raw_predict_init(
                    np.zeros((1, model.n_features_in_), dtype=np.float64)
                ).ravel()),
                "trees": [[host_tree_state(tree, device) for tree in stage]
                          for stage in model.estimators_],
                "classes": plain(model.classes_),
                "learning_rate": float(model.learning_rate),
            })
        params = dict(
            n_estimators=int(model.n_estimators), learning_rate=float(model.learning_rate),
            max_depth=int(model.max_depth), min_samples_split=int(model.min_samples_split),
            random_state=plain(model.random_state),
        )
        if name == "GradientBoostingRegressor":
            params["loss"] = model.loss
        result = getattr(device, name)(**params)
        import numpy as np
        result.init_ = float(model._raw_predict_init(
            np.zeros((1, model.n_features_in_), dtype=np.float64)
        ).ravel()[0])
        result.estimators_ = [convert_tree(tree[0], device) for tree in model.estimators_]
        result.n_features_ = int(model.n_features_in_)
        result.feature_importances_ = plain(model.feature_importances_)
        if name == "GradientBoostingClassifier":
            result.classes_ = plain(model.classes_)
        return result

    if name in ("PCA", "TruncatedSVD"):
        result = getattr(device, name)(
            n_components=int(model.n_components), random_state=plain(model.random_state)
        )
        for attr in ("components_", "explained_variance_", "explained_variance_ratio_"):
            setattr(result, attr, plain(getattr(model, attr)))
        result.n_features_ = int(model.n_features_in_)
        if name == "PCA":
            result.mean_ = plain(model.mean_)
            result._host_whiten = bool(model.whiten)
        else:
            result.singular_values_ = plain(model.singular_values_)
        return result

    if name == "KMeans":
        result = device.KMeans(
            n_clusters=int(model.n_clusters), max_iter=int(model.max_iter),
            random_state=plain(model.random_state), n_init=plain(model.n_init), tol=float(model.tol),
        )
        result.cluster_centers_ = plain(model.cluster_centers_)
        result.labels_ = plain(model.labels_)
        result.inertia_ = float(model.inertia_)
        result.n_iter_ = int(model.n_iter_)
        return result

    if name in ("MLPClassifier", "MLPRegressor"):
        if model.activation not in ("relu", "tanh", "logistic"):
            raise TypeError(f"unsupported host MLP activation {model.activation}")
        activation = "sigmoid" if model.activation == "logistic" else model.activation
        result = getattr(device, name)(
            hidden_layer_sizes=tuple(model.hidden_layer_sizes), activation=activation,
            max_iter=int(model.max_iter), learning_rate_init=float(model.learning_rate_init),
            random_state=plain(model.random_state),
        )
        result.coefs_ = plain(model.coefs_)
        result.intercepts_ = plain(model.intercepts_)
        result.n_features_in_ = int(model.n_features_in_)
        if name == "MLPClassifier":
            result.classes_ = plain(model.classes_)
            result._out_kind = "sigmoid" if model.out_activation_ == "logistic" else "softmax"
        else:
            result.n_outputs_ = int(model.n_outputs_)
        return result

    raise TypeError(
        f"unsupported scikit-learn estimator {name}; supported: pipelines, preprocessing, "
        "linear/kernel/tree/ensemble models, KNN, Naive Bayes, IsolationForest "
        "and Gaussian processes; see docs/python_api/sklearn.md for exact boundaries"
    )


def convert_tree(model: Any, device: Any) -> Any:
    name = type(model).__name__
    classifier = name in ("DecisionTreeClassifier", "ExtraTreeClassifier", "ExtraTreesClassifier")
    device_name = "DecisionTreeClassifier" if classifier else "DecisionTreeRegressor"
    params = dict(
        max_depth=plain(model.max_depth), min_samples_split=int(model.min_samples_split),
        max_features=plain(model.max_features), random_state=plain(model.random_state),
    )
    params["criterion"] = model.criterion if classifier else "squared_error"
    result = getattr(device, device_name)(**params)
    source = model.tree_
    tree = device._Tree()
    tree._host_float32 = True
    # sklearn uses TREE_UNDEFINED (-2) for leaf features and children; the
    # device grower and traversal use -1. Normalize every marker, not just the
    # feature, so imported leaves terminate instead of indexing from the end.
    tree.feature = [-1 if v < 0 else v for v in plain(source.feature)]
    tree.threshold = plain(source.threshold)
    tree.left = [-1 if v < 0 else v for v in plain(source.children_left)]
    tree.right = [-1 if v < 0 else v for v in plain(source.children_right)]
    tree.n_node_samples = plain(source.n_node_samples)
    tree.impurity = plain(source.impurity)
    tree.n_features = int(model.n_features_in_)
    values = []
    for node in plain(source.value):
        if classifier and model.n_outputs_ > 1:
            outputs = []
            for raw in node:
                total = sum(raw)
                outputs.append([v / total for v in raw] if total > 0.0 and abs(total - 1.0) > 1e-12 else raw)
            values.append(outputs)
        elif classifier:
            row = list(node[0])
            total = sum(row)
            if total > 0.0 and abs(total - 1.0) > 1e-12:
                row = [v / total for v in row]
            values.append(row)
        elif model.n_outputs_ > 1:
            values.append([float(v[0] if isinstance(v, list) else v) for v in node])
        else:
            values.append(float(node[0][0]))
    tree.value = values
    result._tree = tree
    result.n_features_ = int(model.n_features_in_)
    result.feature_importances_ = plain(model.feature_importances_)
    if classifier:
        result.classes_ = plain(model.classes_)
    return result


def host_tree_state(model: Any, device: Any) -> dict[str, Any]:
    tree = convert_tree(model, device)._tree
    return {
        "feature": tree.feature, "threshold": tree.threshold,
        "left": tree.left, "right": tree.right, "value": tree.value,
        "n_node_samples": tree.n_node_samples, "impurity": tree.impurity,
        "n_features": tree.n_features,
    }


def export_document(model: Any, device: Any | None = None) -> dict[str, Any]:
    device = device or device_module()
    return device._model_to_dict(convert(model, device), "host")


def predictions_equal(expected: Any, actual: Any, tolerance: float) -> bool:
    if isinstance(expected, list) and isinstance(actual, list):
        return len(expected) == len(actual) and all(
            predictions_equal(a, b, tolerance) for a, b in zip(expected, actual)
        )
    if isinstance(expected, (int, float)) and isinstance(actual, (int, float)):
        return math.isclose(expected, actual, rel_tol=tolerance, abs_tol=tolerance)
    return expected == actual


def check_parity(host_model: Any, device_model: Any, rows: list[list[Any]], tolerance: float = 1e-5) -> None:
    expected = plain(host_model.predict(rows))
    actual = device_model.predict(rows)
    if not predictions_equal(expected, actual, tolerance):
        raise ValueError(f"prediction parity failed: sklearn={expected!r} device={actual!r}")
    if hasattr(host_model, "predict_proba"):
        try:
            reference = plain(host_model.predict_proba(rows))
        except ValueError as error:
            if "does not support" not in str(error):
                raise
            try:
                device_model.predict_proba(rows)
            except RuntimeError:
                return
            raise ValueError("device unexpectedly accepted probabilities that sklearn refuses") from error
        reproduced = device_model.predict_proba(rows)
        if not predictions_equal(reference, reproduced, tolerance):
            raise ValueError(f"predict_proba parity failed: sklearn={reference!r} device={reproduced!r}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--model", required=True, help="fitted joblib input (trusted training output only)")
    parser.add_argument("--out", required=True, help="NXSK JSON output")
    parser.add_argument("--device-path", help="absolute path the model will have on the device")
    parser.add_argument("--key", help="offline Ed25519 PEM key; writes OUT.sig")
    parser.add_argument("--mldsa-key", help="offline ML-DSA-65 PEM key; required for default hybrid signing")
    parser.add_argument("--allow-classical", action="store_true", help="explicit N-1 migration: emit classical NXSC v1")
    parser.add_argument("--counter", type=int, help="NXSC anti-rollback counter (default: Unix time)")
    parser.add_argument("--check-input", help="JSON list of raw rows for sklearn/device parity")
    args = parser.parse_args(argv)
    if args.key and not args.device_path:
        parser.error("--device-path is required when signing")
    if args.key and not args.mldsa_key and not args.allow_classical:
        parser.error("default signing requires --mldsa-key (or explicit --allow-classical migration)")
    if args.mldsa_key and not args.key:
        parser.error("--mldsa-key requires --key for the hybrid signature")

    import joblib
    model = joblib.load(args.model)
    device = device_module()
    converted = convert(model, device)
    document = device._model_to_dict(converted, "host")
    if args.check_input:
        with open(args.check_input, encoding="utf-8") as handle:
            rows = json.load(handle)
        check_parity(model, converted, rows)
        print(f"parity: predict and predict_proba match scikit-learn on {len(rows)} rows")

    body = json.dumps(document, sort_keys=True, separators=(",", ":")).encode("utf-8")
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(body)
    if args.key:
        import time
        import sign_config
        key = sign_config.load_private_key(pathlib.Path(args.key))
        counter = args.counter if args.counter is not None else int(time.time())
        record = sign_config.sign_detached(
            body,
            args.device_path,
            sign_config.ROLE_TAGS["config"],
            counter,
            key,
            pathlib.Path(args.mldsa_key) if args.mldsa_key else None,
            args.allow_classical,
        )
        pathlib.Path(str(out) + ".sig").write_bytes(record)
        print(f"signature: {out}.sig role=config counter={counter}")
    else:
        print("warning: unsigned output is for host testing only; device host-origin loads require a signature", file=sys.stderr)
    print(f"export: {out} bytes={len(body)} sha256={hashlib.sha256(body).hexdigest()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
