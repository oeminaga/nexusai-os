# `sklearn` — scikit-learn–shaped classical ML estimators, scalers, metrics, and model selection for MicroPython

- **Source:** `micropython_port/sklearn.py`
- **Import:** `import sklearn`, or the scikit-learn form `from sklearn.linear_model import LogisticRegression` (every namespace in the table below is importable as `sklearn.<name>`)
- **Native FFI:** `_skaccel` (optional try-import; accelerates `logistic_grad`, `tree_best_split`, `pca_power_iter`, `kmeans_step` when present) — pure-Python fallbacks produce identical results
- **Category:** Scientific & ML

## Overview

A self-contained, pure-Python reimplementation of a scikit-learn subset — linear models, SVMs, preprocessing scalers and encoders, metrics, model selection, pipelines, CART trees, random forests, gradient boosting, PCA/TruncatedSVD, KMeans/DBSCAN, and MLPs — written for the bare-metal MicroPython VM's constraints: 32-bit floats (`MICROPY_FLOAT_IMPL_FLOAT`), no bigints, no `set()`, no `collections`, no NumPy. All input matrices are plain lists of lists. When running inside the NexusAI OS kernel, the `_skaccel` native module accelerates hot paths (logistic gradient, tree split search, PCA power iteration, KMeans Lloyd step) via float32 byte-buffer FFI; on the host CPython test runner the pure-Python paths run instead and give identical numerical results. Randomness is a deterministic xorshift32 PRNG keyed by `random_state`. Fitted estimators and pipelines can be persisted as NXSK v1 JSON; signed host-exported scikit-learn pipelines are verified through `_skaccel.read_signed_model`.

## Constants and module variables

None public. (Private internals such as `_INF`, `_HAS_SKACCEL`, `_HAS_ARRAY`, and `_CRITERION_CODE` are module-private and not part of the API.)

The module exposes these namespace objects mirroring sklearn subpackages — each is an instance exposing the estimators/functions listed below as attributes:

| Name | Contents |
|---|---|
| `linear_model` | `LinearRegression`, `Ridge`, `LogisticRegression`, `SGDClassifier` |
| `svm` | `LinearSVC`, `SVC` (also set directly as `sklearn.SVC`) |
| `preprocessing` | `StandardScaler`, `MinMaxScaler`, `LabelEncoder`, `SimpleImputer`, `OneHotEncoder` |
| `compose` | `ColumnTransformer` |
| `pipeline` | `Pipeline`, `make_pipeline` |
| `persistence` | `save_model`, `load_model`, `dump`, `load` |
| `metrics` | all nine metric functions below (as staticmethods) |
| `model_selection` | `train_test_split`, `KFold`, `cross_val_score`, `GridSearchCV` |
| `tree` | `DecisionTreeClassifier`, `DecisionTreeRegressor` |
| `ensemble` | `RandomForestClassifier`, `RandomForestRegressor`, `GradientBoostingClassifier`, `GradientBoostingRegressor` |
| `cluster` | `KMeans`, `DBSCAN` |
| `decomposition` | `PCA`, `TruncatedSVD` |
| `neural_network` | `MLPClassifier`, `MLPRegressor` |

All estimators are additionally exported at module top level (see `__all__`).

`neighbors` holds `KNeighborsClassifier(n_neighbors=5, weights='uniform')` and `KNeighborsRegressor(n_neighbors=5, weights='uniform')` (Euclidean distance, brute force; `weights='distance'` weights each neighbour by the inverse of its distance; the classifier has `predict_proba`). `naive_bayes` holds `GaussianNB(var_smoothing=1e-9)` with `predict`, `predict_proba` and the fitted `theta_`, `var_`, `class_prior_`, `classes_`. All three train on the device, save and load like the other estimators, and work in pipelines and searches.

Three more namespaces exist for ported code: `impute` (`SimpleImputer`), `base` (`clone`, `BaseEstimator`, `TransformerMixin`, `ClassifierMixin`, `RegressorMixin`, `ClusterMixin`) and `exceptions` (`NotFittedError`). `model_selection` also holds `StratifiedKFold`, and `metrics` also holds `classification_report`.

## Running code written for scikit-learn

A script written for scikit-learn on a PC is meant to run here without edits, within the estimators this module has:

```python
from sklearn.model_selection import train_test_split
from sklearn.preprocessing import StandardScaler
from sklearn.linear_model import LogisticRegression
from sklearn.pipeline import make_pipeline
from sklearn.metrics import classification_report

X_train, X_test, y_train, y_test = train_test_split(
    X, y, test_size=0.25, random_state=42, stratify=y)
model = make_pipeline(StandardScaler(), LogisticRegression())
model.fit(X_train, y_train)
print(model.score(X_test, y_test))
print(classification_report(y_test, model.predict(X_test)))
```

What follows the scikit-learn convention:

- **Imports.** `import sklearn.metrics`, `from sklearn.ensemble import RandomForestClassifier` and `import sklearn.linear_model as lm` all work. `sklearn.__version__` is a string ending in `-nexusai`.
- **Every estimator** has `get_params()` and `set_params(**params)`; every estimator with `predict` has `score(X, y)` (mean accuracy for a classifier, R² for a regressor); every transformer has `fit_transform`. `sklearn.clone(estimator)` returns an unfitted copy.
- **`train_test_split(*arrays, test_size=None, train_size=None, random_state=None, shuffle=True, stratify=None)`** takes any number of equal-length sequences and returns a list `[a_train, a_test, b_train, b_test, ...]`. `train_size` is honoured when `test_size` is not given. `stratify=y` keeps the class proportions of `y` in both parts. `test_size`, `train_size` and the options after them are keyword-only.
- **`StratifiedKFold(n_splits=5, shuffle=False, random_state=None)`**: `split(X, y)` returns folds that each keep the class proportions. An integer `cv` passed to `cross_val_score` or `GridSearchCV` uses stratified folds when the estimator is a classifier, and plain `KFold` otherwise (or when a class has fewer members than `cv`).
- **`classification_report(y_true, y_pred, labels=None, digits=2, output_dict=False, zero_division=0.0)`** returns the text table, or a dict with `output_dict=True`.
- **Inputs.** `X` may be a list of lists, a list of tuples, a 2-D `numpy` array (`np.array([[1, 2], [3, 4]])`), a list of 1-D `numpy` arrays, or a `pandas.DataFrame` of the device's pandas module (`df[['a', 'b']]`); `y` may be a list, tuple, 1-D array or `Series`.
- **`NotFittedError`** is the same class as `RuntimeError`, which is what an unfitted estimator raises here.
- **Your own estimator** can derive from `BaseEstimator` and a mixin. The device cannot read the arguments of `__init__`, so list the parameters in a class attribute: `_param_names = ('amount',)`.

What does not carry over:

- Results come back as plain lists, not arrays: `model.predict(X)` is a list, and `scaler.transform(X)` is a list of rows. Wrap one in `np.array(...)` when array methods are needed.
- Estimators that this module does not have fail at the import, for example `SVR`, `Lasso`, `IsolationForest`, `MultinomialNB`, and the `datasets` module. A model of one of those kinds trained on a PC can still be run on the device: see `tools/sklearn_export.py` and `load_model(path, signed=True)`.
- Results are close to scikit-learn's, not identical: 32-bit floats, a different random generator, and gradient-descent solvers for the linear classifiers.

## Functions

### `accuracy_score(y_true, y_pred)`

- **Signature:** `accuracy_score(y_true, y_pred)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth labels |
  | `y_pred` | list | — | Predicted labels; must have the same length as `y_true` |

- **Returns:** `float` — fraction of equal entries (`correct / n`).
- **Errors:** `ValueError` on length mismatch. Empty input returns `0.0`.
- Note: also available as `metrics.accuracy_score`.

### `confusion_matrix(y_true, y_pred, labels=None)`

- **Signature:** `confusion_matrix(y_true, y_pred, labels=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth labels |
  | `y_pred` | list | — | Predicted labels; same length as `y_true` |
  | `labels` | list or None | `None` | Label ordering for the matrix axes; when `None`, the sorted union of labels seen in `y_true` and `y_pred` is used |

- **Returns:** `list[list[int]]` — K×K count matrix, rows = true, columns = predicted.
- **Errors:** `ValueError` on length mismatch.

### `precision_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`

- **Signature:** `precision_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth labels |
  | `y_pred` | list | — | Predicted labels |
  | `average` | str | `'binary'` | `'binary'` or `'macro'` |
  | `pos_label` | any | `1` | Positive label for binary averaging |
  | `zero_division` | float | `0.0` | Value returned when the denominator is 0 |

- **Returns:** `float` — TP/(TP+FP), macro-averaged over classes when `average='macro'`.
- **Errors:** `ValueError` for an unsupported `average` value.

### `recall_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`

- **Signature:** `recall_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth labels |
  | `y_pred` | list | — | Predicted labels |
  | `average` | str | `'binary'` | `'binary'` or `'macro'` |
  | `pos_label` | any | `1` | Positive label for binary averaging |
  | `zero_division` | float | `0.0` | Value returned when the denominator is 0 |

- **Returns:** `float` — TP/(TP+FN), macro-averaged when requested.
- **Errors:** `ValueError` for an unsupported `average` value.

### `f1_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`

- **Signature:** `f1_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth labels |
  | `y_pred` | list | — | Predicted labels |
  | `average` | str | `'binary'` | `'binary'` or `'macro'` |
  | `pos_label` | any | `1` | Positive label for binary averaging |
  | `zero_division` | float | `0.0` | Value returned when precision + recall is 0 |

- **Returns:** `float` — harmonic mean of precision and recall.

### `roc_auc_score(y_true, y_score)`

- **Signature:** `roc_auc_score(y_true, y_score)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Binary 0/1 labels |
  | `y_score` | list | — | Continuous score for the positive class; same length as `y_true` |

- **Returns:** `float` — trapezoidal ROC AUC in [0, 1]; ties are grouped.
- **Errors:** `ValueError` on length mismatch or empty input.
- Intentional divergence: when only one class is present, CPython sklearn raises; this implementation returns `0.5` as a safe default.

### `mean_squared_error(y_true, y_pred)`

- **Signature:** `mean_squared_error(y_true, y_pred)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth values |
  | `y_pred` | list | — | Predicted values; same length |

- **Returns:** `float` — mean squared residual.
- **Errors:** `ValueError` on length mismatch or empty input.

### `mean_absolute_error(y_true, y_pred)`

- **Signature:** `mean_absolute_error(y_true, y_pred)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth values |
  | `y_pred` | list | — | Predicted values; same length |

- **Returns:** `float` — mean absolute residual.
- **Errors:** `ValueError` on length mismatch or empty input.

### `r2_score(y_true, y_pred)`

- **Signature:** `r2_score(y_true, y_pred)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `y_true` | list | — | Ground-truth values |
  | `y_pred` | list | — | Predicted values; same length |

- **Returns:** `float` — coefficient of determination; `1.0` for a perfect fit on constant `y_true`, `0.0` when `y_true` is constant but residuals are nonzero.
- **Errors:** `ValueError` on length mismatch or empty input.

### `train_test_split(X, y=None, test_size=0.25, train_size=None, random_state=None, shuffle=True)`

- **Signature:** `train_test_split(*arrays, test_size=None, train_size=None, random_state=None, shuffle=True, stratify=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `*arrays` | sequences | — | One or more equal-length sequences (samples, targets, ...) |
  | `test_size` | float or int | `None` | Fraction in (0, 1) of `n`, or absolute count; `0.25` when neither size is given |
  | `train_size` | float or int | `None` | Used when `test_size` is not given |
  | `random_state` | int or None | `None` | Seed for the shuffling PRNG |
  | `shuffle` | bool | `True` | Shuffle indices before splitting; `False` takes the tail as test |
  | `stratify` | sequence or None | `None` | Labels whose class proportions both parts keep; needs `shuffle=True` |

- **Returns:** a list with a train part and a test part for each input, in order: `[X_train, X_test]` for one input, `[X_train, X_test, y_train, y_test]` for two.
- **Errors:** `ValueError` on length mismatch or `test_size` out of range.

## Classes

### `LinearRegression(fit_intercept=True)`

Ordinary least squares via the normal equations `w = (XᵀX)⁻¹ Xᵀy`, with a gradient-descent fallback when the system is singular.

- **Constructor:** `LinearRegression(fit_intercept=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `fit_intercept` | bool | `True` | Append a constant 1.0 bias column |

- Attributes after `fit`: `coef_` (list of per-feature weights), `intercept_` (float bias, `0.0` when `fit_intercept=False`).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of equal-length feature rows; `y` — list of targets, same length.
- **Returns:** `self`.
- **Errors:** `ValueError` if X is not 2-D, rows differ in length, or `len(y) != n_samples`.
- Note: singular normal equations fall back to internal full-batch gradient descent (lr 0.01, 2000 iters), not an error.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Parameters:** `X` — list of feature rows.
- **Returns:** list of float predictions.
- **Errors:** `RuntimeError` if not fitted.

### `Ridge(alpha=1.0, fit_intercept=True)`

L2-regularised linear regression: `w = (XᵀX + αI)⁻¹ Xᵀy`. The intercept column is not regularised.

- **Constructor:** `Ridge(alpha=1.0, fit_intercept=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `alpha` | float | `1.0` | L2 strength added to the first `p` diagonal entries of XᵀX |
  | `fit_intercept` | bool | `True` | Append a constant 1.0 bias column |

- Attributes after `fit`: `coef_`, `intercept_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — targets, same length.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input; `ValueError("singular matrix")` if the regularised system is singular.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Parameters:** `X` — list of feature rows.
- **Returns:** list of float predictions.
- **Errors:** `RuntimeError` if not fitted.

### `LogisticRegression(C=1.0, max_iter=100, lr=0.1, fit_intercept=True)`

Binary and multinomial (one-vs-rest) logistic regression trained by gradient descent on the negative log-likelihood with L2 strength `alpha = 1/C` (the bias column is excluded from regularisation). The gradient is dispatched to `_skaccel.logistic_grad` when available, else a pure-Python parity implementation.

- **Constructor:** `LogisticRegression(C=1.0, max_iter=100, lr=0.1, fit_intercept=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `C` | float | `1.0` | Inverse regularisation strength; larger C → weaker regularisation (sklearn convention). `C <= 0` disables L2 |
  | `max_iter` | int | `100` | Gradient descent iterations |
  | `lr` | float | `0.1` | Learning rate |
  | `fit_intercept` | bool | `True` | Append a constant 1.0 bias column |

- Attributes after `fit`: `coef_` (list of per-class weight vectors), `intercept_` (list of per-class biases), `classes_` (sorted unique int labels).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — class labels (coerced to int).
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict_proba(X)`

- **Signature:** `predict_proba(X)`
- **Parameters:** `X` — list of feature rows.
- **Returns:** list of per-class probability rows; binary case returns `[[p0, p1], ...]` with `p1 = sigmoid(decision)`, OvR multiclass returns row-normalised per-class sigmoids.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Parameters:** `X` — list of feature rows.
- **Returns:** list of predicted class labels (argmax over `predict_proba`).

### `SGDClassifier(loss='hinge', alpha=0.0001, max_iter=10, lr=0.01, random_state=None, fit_intercept=True)`

Binary classifier trained by per-sample stochastic gradient descent; samples are shuffled each epoch with the deterministic xorshift32 PRNG.

- **Constructor:** `SGDClassifier(loss='hinge', alpha=0.0001, max_iter=10, lr=0.01, random_state=None, fit_intercept=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loss` | str | `'hinge'` | `'hinge'` (linear SVM) or `'log_loss'` (logistic) |
  | `alpha` | float | `0.0001` | L2 regularisation strength |
  | `max_iter` | int | `10` | Epochs over the training set |
  | `lr` | float | `0.01` | Learning rate |
  | `random_state` | int or None | `None` | PRNG seed for epoch shuffling |
  | `fit_intercept` | bool | `True` | Learn a bias term |

- **Errors (constructor):** `ValueError` if `loss` is not `'hinge'`/`'log_loss'`.
- Attributes after `fit`: `coef_` (list of floats), `intercept_` (float), `classes_` (sorted pair of labels).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — exactly two distinct class labels.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input, or if more/fewer than 2 classes are present.

#### `decision_function(X)`

- **Signature:** `decision_function(X)`
- **Returns:** list of float margins `w·x + b`.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted labels — `classes_[1]` when the margin is ≥ 0, else `classes_[0]`.

### `LinearSVC(C=1.0, max_iter=1000, lr=0.001, random_state=None, fit_intercept=True)`

Squared-hinge primal linear SVM (no kernel), trained with shuffled per-sample SGD. Loss `max(0, 1 − y(w·x+b))²` with L2 strength `alpha = 1/(n·C)`.

- **Constructor:** `LinearSVC(C=1.0, max_iter=1000, lr=0.001, random_state=None, fit_intercept=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `C` | float | `1.0` | Inverse penalty strength (`C <= 0` disables the L2 term) |
  | `max_iter` | int | `1000` | SGD epochs |
  | `lr` | float | `0.001` | Learning rate |
  | `random_state` | int or None | `None` | PRNG seed for epoch shuffling |
  | `fit_intercept` | bool | `True` | Learn a bias term |

- Attributes after `fit`: `coef_`, `intercept_`, `classes_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — exactly two distinct class labels.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input, or if not exactly 2 classes.

#### `decision_function(X)`

- **Signature:** `decision_function(X)`
- **Returns:** list of float margins.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted labels (margin ≥ 0 → `classes_[1]`).
- Divergence: scikit-learn's `LinearSVC` uses a dual optimiser and different convergence semantics; this is a direct primal SGD implementation.

### `SVC(C=1.0, kernel='rbf', gamma='scale', max_iter=200, random_state=None, tol=1e-3)`

Support-vector classifier using Platt's simplified SMO (1998) with a cached n×n kernel matrix. Multiclass uses one-vs-one: `n_classes·(n_classes−1)/2` binary classifiers with majority vote at predict time (ties broken by lowest class index). **Binary only** in the sense that each internal `_BinarySVC` is binary; multiclass is supported via OvO.

- **Constructor:** `SVC(C=1.0, kernel='rbf', gamma='scale', max_iter=200, random_state=None, tol=1e-3)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `C` | float | `1.0` | Soft-margin penalty |
  | `kernel` | str | `'rbf'` | `'rbf'` or `'linear'` |
  | `gamma` | float or str | `'scale'` | RBF coefficient: `'scale'` = 1/(n_features·Var(X)), `'auto'` = 1/n_features, or an explicit float |
  | `max_iter` | int | `200` | Max SMO passes over the dataset (loop exits early only via the pass counter) |
  | `random_state` | int or None | `None` | PRNG seed for the working-pair heuristic |
  | `tol` | float | `1e-3` | KKT-violation tolerance |

- **Errors (constructor):** `ValueError` if `kernel` is not `'rbf'`/`'linear'`.
- Attributes after `fit`: `classes_`, `n_features_in_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — at least two distinct class labels.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input or fewer than 2 classes.
- Note: keeps only support vectors (`alpha > 1e-7`) after training; the full n×n kernel matrix is materialised, so this suits modest problem sizes.

#### `decision_function(X)`

- **Signature:** `decision_function(X)`
- **Returns:** binary case — list of float margins; multiclass — list of per-class score rows (sum of pairwise margins).
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted labels (binary: margin ≥ 0 → the second class; multiclass: OvO majority vote).

### `StandardScaler()`

Zero-mean / unit-variance per-feature scaler (population variance, i.e. divided by `n`).

- **Constructor:** `StandardScaler()` — no parameters.
- Attributes after `fit`: `mean_`, `scale_` (per-feature std; `1.0` for zero-variance features).

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored (sklearn parity).
- **Returns:** `self`. Empty `X` yields empty `mean_`/`scale_`.

#### `transform(X)`

- **Signature:** `transform(X)`
- **Returns:** scaled list of feature rows.
- **Errors:** `RuntimeError` if not fitted.

#### `fit_transform(X, y=None)`

- **Signature:** `fit_transform(X, y=None)`
- **Returns:** `fit(X).transform(X)`.

#### `inverse_transform(X)`

- **Signature:** `inverse_transform(X)`
- **Returns:** list of rows mapped back through `x·scale + mean`. No not-fitted check is performed before use of the fitted attributes.

### `MinMaxScaler(feature_range=(0.0, 1.0))`

Per-feature affine scale into `[lo, hi]`.

- **Constructor:** `MinMaxScaler(feature_range=(0.0, 1.0))`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `feature_range` | tuple (lo, hi) | `(0.0, 1.0)` | Target range per feature |

- Attributes after `fit`: `data_min_`, `data_max_`, `scale_`, `min_`. Constant features get `scale_ = 1.0`.

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored.
- **Returns:** `self`.

#### `transform(X)`

- **Signature:** `transform(X)`
- **Returns:** list of scaled feature rows (`x·scale_ + min_`).
- **Errors:** `RuntimeError` if not fitted.

#### `fit_transform(X, y=None)`

- **Signature:** `fit_transform(X, y=None)`
- **Returns:** `fit(X).transform(X)`.
- Note: no `inverse_transform` (divergence from sklearn).

### `LabelEncoder()`

Encode arbitrary labels to integer indices `[0, n_classes−1]`.

- **Constructor:** `LabelEncoder()` — no parameters.
- Attribute after `fit`: `classes_` (sorted unique labels).

#### `fit(y)`

- **Signature:** `fit(y)`
- **Parameters:** `y` — list of labels.
- **Returns:** `self`.

#### `transform(y)`

- **Signature:** `transform(y)`
- **Returns:** list of int indices.
- **Errors:** `RuntimeError` if not fitted; `ValueError("y contains previously unseen label")` for unknown labels.

#### `fit_transform(y)`

- **Signature:** `fit_transform(y)`
- **Returns:** `fit(y).transform(y)`.

#### `inverse_transform(y)`

- **Signature:** `inverse_transform(y)`
- **Returns:** list mapping each int index back to its class label.

### `KFold(n_splits=5, shuffle=False, random_state=None)`

K-fold cross-validation index iterator.

- **Constructor:** `KFold(n_splits=5, shuffle=False, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_splits` | int | `5` | Number of folds; must be ≥ 2 |
  | `shuffle` | bool | `False` | Shuffle indices (with the seeded PRNG) before folding |
  | `random_state` | int or None | `None` | PRNG seed used when `shuffle=True` |

- **Errors (constructor):** `ValueError` if `n_splits < 2`.

#### `get_n_splits(X=None, y=None)`

- **Signature:** `get_n_splits(X=None, y=None)`
- **Returns:** `int` — `n_splits` (arguments accepted for sklearn parity, ignored).

#### `split(X, y=None)`

- **Signature:** `split(X, y=None)`
- **Parameters:** `X` — list of samples; `y` — ignored.
- **Returns:** list of `(train_idx, test_idx)` tuples (index lists); the first `n % k` folds get one extra sample.
- **Errors:** `ValueError` if `n_splits > n_samples`.

### `DecisionTreeClassifier(max_depth=None, min_samples_split=2, criterion='gini', max_features=None, random_state=None)`

CART classifier grown iteratively (explicit stack, to respect MicroPython recursion limits) with Gini or entropy impurity. Split search is dispatched to `_skaccel.tree_best_split` for nodes with ≥ 8 samples when no feature subset is in play, else pure Python.

- **Constructor:** `DecisionTreeClassifier(max_depth=None, min_samples_split=2, criterion='gini', max_features=None, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `max_depth` | int or None | `None` | Maximum tree depth; `None` = unbounded |
  | `min_samples_split` | int | `2` | Minimum samples required to attempt a split |
  | `criterion` | str | `'gini'` | `'gini'` or `'entropy'` |
  | `max_features` | int or None | `None` | Random feature-subset size per node; `None` scans all features |
  | `random_state` | int or None | `None` | PRNG seed for feature subsets |

- **Errors (constructor):** `ValueError` for an unsupported `criterion`.
- Attributes after `fit`: `classes_`, `n_features_`, `feature_importances_` (normalised impurity-decrease weights).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — class labels (coerced to int).
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict_proba(X)`

- **Signature:** `predict_proba(X)`
- **Returns:** list of per-class probability rows from leaf histograms.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted class labels (argmax over `predict_proba`).

### `DecisionTreeRegressor(max_depth=None, min_samples_split=2, criterion='squared_error', max_features=None, random_state=None)`

CART regressor with MSE impurity; leaves predict the mean of the training targets.

- **Constructor:** `DecisionTreeRegressor(max_depth=None, min_samples_split=2, criterion='squared_error', max_features=None, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `max_depth` | int or None | `None` | Maximum tree depth; `None` = unbounded |
  | `min_samples_split` | int | `2` | Minimum samples required to attempt a split |
  | `criterion` | str | `'squared_error'` | `'squared_error'` or `'mse'` (equivalent) |
  | `max_features` | int or None | `None` | Random feature-subset size per node |
  | `random_state` | int or None | `None` | PRNG seed for feature subsets |

- **Errors (constructor):** `ValueError` for any other `criterion`.
- Attributes after `fit`: `n_features_`, `feature_importances_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — float targets.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of float predictions.
- **Errors:** `RuntimeError` if not fitted.

### `RandomForestClassifier(n_estimators=100, max_depth=None, min_samples_split=2, criterion='gini', max_features='sqrt', random_state=None, bootstrap=True)`

Bagging ensemble of `DecisionTreeClassifier`s on bootstrap samples with random feature subsets. Per-tree class outputs are aligned back to the full forest label set (a bootstrap sample missing a class does not break `predict_proba`).

- **Constructor:** `RandomForestClassifier(n_estimators=100, max_depth=None, min_samples_split=2, criterion='gini', max_features='sqrt', random_state=None, bootstrap=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_estimators` | int | `100` | Number of trees |
  | `max_depth` | int or None | `None` | Per-tree depth cap |
  | `min_samples_split` | int | `2` | Per-tree minimum split size |
  | `criterion` | str | `'gini'` | `'gini'` or `'entropy'` |
  | `max_features` | int or str | `'sqrt'` | Features per split: int count, `'sqrt'`, or `'log2'`; `None` = all features |
  | `random_state` | int or None | `None` | Master PRNG seed (per-tree seeds derived from it) |
  | `bootstrap` | bool | `True` | Sample `n` training rows with replacement per tree |

- **Errors (constructor):** `ValueError` for an unsupported `criterion` or invalid `max_features`.
- Attributes after `fit`: `estimators_`, `classes_`, `n_features_`, `feature_importances_` (normalised average across trees).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — class labels (coerced to int).
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict_proba(X)`

- **Signature:** `predict_proba(X)`
- **Returns:** list of per-class probability rows (mean over trees).
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted class labels (argmax over forest-averaged probabilities).

### `RandomForestRegressor(n_estimators=100, max_depth=None, min_samples_split=2, max_features=None, random_state=None, bootstrap=True)`

Bagging ensemble of `DecisionTreeRegressor`s; prediction is the mean of tree predictions.

- **Constructor:** `RandomForestRegressor(n_estimators=100, max_depth=None, min_samples_split=2, max_features=None, random_state=None, bootstrap=True)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_estimators` | int | `100` | Number of trees |
  | `max_depth` | int or None | `None` | Per-tree depth cap |
  | `min_samples_split` | int | `2` | Per-tree minimum split size |
  | `max_features` | int or str or None | `None` | Features per split: int, `'sqrt'`, `'log2'`; `None` = all |
  | `random_state` | int or None | `None` | Master PRNG seed |
  | `bootstrap` | bool | `True` | Bootstrap sampling per tree |

- **Errors (constructor):** `ValueError` for an invalid `max_features`.
- Attributes after `fit`: `estimators_`, `n_features_`, `feature_importances_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — float targets.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of float predictions (mean over trees).
- **Errors:** `RuntimeError` if not fitted.

### `GradientBoostingRegressor(loss='squared_error', n_estimators=100, learning_rate=0.1, max_depth=3, min_samples_split=2, random_state=None)`

Gradient boosting with squared-error loss: each round fits a regression tree to the residuals `y − F`. Initial prediction is `mean(y)`.

- **Constructor:** `GradientBoostingRegressor(loss='squared_error', n_estimators=100, learning_rate=0.1, max_depth=3, min_samples_split=2, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loss` | str | `'squared_error'` | Only `'squared_error'`/`'mse'` accepted |
  | `n_estimators` | int | `100` | Boosting rounds |
  | `learning_rate` | float | `0.1` | Shrinkage applied to each tree's contribution |
  | `max_depth` | int | `3` | Per-tree depth cap |
  | `min_samples_split` | int | `2` | Per-tree minimum split size |
  | `random_state` | int or None | `None` | Master PRNG seed |

- **Errors (constructor):** `ValueError` for any other `loss`.
- Attributes after `fit`: `init_` (float), `estimators_`, `n_features_`, `feature_importances_`, `train_score_` (per-round training MSE).

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — float targets.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of float predictions (`init_` + shrunk sum of tree outputs).
- **Errors:** `RuntimeError` if not fitted.

### `GradientBoostingClassifier(n_estimators=100, learning_rate=0.1, max_depth=3, min_samples_split=2, random_state=None)`

Gradient boosting with binary log-loss over log-odds; each round fits a regression tree to `y − sigmoid(F)`. Initial value is the Bernoulli MLE log-odds (clamped to ±10 for degenerate classes).

- **Constructor:** `GradientBoostingClassifier(n_estimators=100, learning_rate=0.1, max_depth=3, min_samples_split=2, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_estimators` | int | `100` | Boosting rounds |
  | `learning_rate` | float | `0.1` | Shrinkage per tree |
  | `max_depth` | int | `3` | Per-tree depth cap |
  | `min_samples_split` | int | `2` | Per-tree minimum split size |
  | `random_state` | int or None | `None` | Master PRNG seed |

- Attributes after `fit`: `init_` (float log-odds), `estimators_`, `classes_`, `n_features_`, `feature_importances_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — exactly two distinct class labels.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input, or if not exactly 2 classes.

#### `predict_proba(X)`

- **Signature:** `predict_proba(X)`
- **Returns:** list of `[[p0, p1], ...]` rows with `p1 = sigmoid(decision)`.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted labels (`classes_[1]` when `p1 ≥ 0.5`).

### `PCA(n_components, n_iter=50, random_state=0)`

Principal component analysis via power iteration with rank-1 deflation on the centred data. The inner `XᵀX·b` product is dispatched to `_skaccel.pca_power_iter` when available.

- **Constructor:** `PCA(n_components, n_iter=50, random_state=0)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_components` | int | — | Number of components; must be ≥ 1 (silently capped at `min(n, p)`) |
  | `n_iter` | int | `50` | Power-iteration steps per component |
  | `random_state` | int | `0` | Seed for the deterministic initial guess |

- **Errors (constructor):** `ValueError` if `n_components < 1`.
- Attributes after `fit`: `components_` (k×p), `explained_variance_` (eigenvalues of XᵀX/(n−1)), `explained_variance_ratio_`, `mean_`, `n_features_`.

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored.
- **Returns:** `self`. Empty `X` yields empty attributes.

#### `transform(X)`

- **Signature:** `transform(X)`
- **Returns:** list of k-dimensional projection rows (centred then projected).
- **Errors:** `RuntimeError` if not fitted.

#### `fit_transform(X, y=None)`

- **Signature:** `fit_transform(X, y=None)`
- **Returns:** `fit(X).transform(X)`.

#### `inverse_transform(Z)`

- **Signature:** `inverse_transform(Z)`
- **Parameters:** `Z` — list of k-dimensional component-score rows.
- **Returns:** reconstructed p-dimensional rows (`Z·components_ + mean_`).
- **Errors:** `RuntimeError` if not fitted.

### `TruncatedSVD(n_components, n_iter=50, random_state=0)`

Truncated SVD on the **uncentred** input matrix (same power-iteration engine as PCA, no mean subtraction).

- **Constructor:** `TruncatedSVD(n_components, n_iter=50, random_state=0)` — parameters as in `PCA` (`n_components` must be ≥ 1).
- **Errors (constructor):** `ValueError` if `n_components < 1`.
- Attributes after `fit`: `components_`, `singular_values_` (√λ), `explained_variance_`, `explained_variance_ratio_` (clamped ≥ 0), `n_features_`.

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored.
- **Returns:** `self`. Empty `X` yields empty attributes.

#### `transform(X)`

- **Signature:** `transform(X)`
- **Returns:** list of k-dimensional projection rows (no centering).
- **Errors:** `RuntimeError` if not fitted.

#### `fit_transform(X, y=None)`

- **Signature:** `fit_transform(X, y=None)`
- **Returns:** `fit(X).transform(X)`.
- Note: no `inverse_transform` (divergence from sklearn).

### `KMeans(n_clusters=8, max_iter=100, random_state=None, n_init=10, tol=1e-4)`

K-means with k-means++ initialisation and best-of-`n_init` restarts (lowest inertia wins). Each Lloyd step is dispatched to `_skaccel.kmeans_step` when available.

- **Constructor:** `KMeans(n_clusters=8, max_iter=100, random_state=None, n_init=10, tol=1e-4)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n_clusters` | int | `8` | Number of clusters; must be ≥ 1 |
  | `max_iter` | int | `100` | Lloyd iterations per restart |
  | `random_state` | int or None | `None` | Master PRNG seed; per-restart seeds derived from it |
  | `n_init` | int | `10` | Random restarts (treated as ≥ 1) |
  | `tol` | float | `1e-4` | Convergence threshold on the inertia change between iterations |

- **Errors (constructor):** `ValueError` if `n_clusters < 1`.
- Attributes after `fit`: `cluster_centers_` (k×p list-of-lists), `labels_` (per-sample cluster index), `inertia_` (float), `n_iter_` (iterations of the winning run).

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored.
- **Returns:** `self`.
- **Errors:** `ValueError("n_samples < n_clusters")` when `n < n_clusters`; empty `X` yields empty centres/labels and `inertia_ = 0.0`.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of nearest-centre cluster indices.
- **Errors:** `RuntimeError` if not fitted.

#### `fit_predict(X, y=None)`

- **Signature:** `fit_predict(X, y=None)`
- **Returns:** `fit(X).labels_`.

### `DBSCAN(eps=0.5, min_samples=5)`

Density-based clustering with brute-force O(n²) ε-neighbour expansion and BFS from core points.

- **Constructor:** `DBSCAN(eps=0.5, min_samples=5)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `eps` | float | `0.5` | Neighbourhood radius (squared Euclidean compared against `eps²`); must be > 0 |
  | `min_samples` | int | `5` | Points (including self) required to mark a point core; must be ≥ 1 |

- **Errors (constructor):** `ValueError` for non-positive `eps` or `min_samples < 1`.
- Attributes after `fit`: `labels_` (cluster indices; `-1` = noise), `core_sample_indices_`.

#### `fit(X, y=None)`

- **Signature:** `fit(X, y=None)`
- **Parameters:** `X` — list of feature rows; `y` — ignored.
- **Returns:** `self`.

#### `fit_predict(X, y=None)`

- **Signature:** `fit_predict(X, y=None)`
- **Returns:** `fit(X).labels_`.

### `MLPClassifier(hidden_layer_sizes=(100,), activation='relu', max_iter=200, learning_rate_init=0.001, random_state=None)`

Multilayer perceptron classifier trained by full-batch gradient descent. Binary problems use one sigmoid output; multiclass uses softmax with cross-entropy. Weights are Glorot-uniform initialised with the deterministic PRNG.

- **Constructor:** `MLPClassifier(hidden_layer_sizes=(100,), activation='relu', max_iter=200, learning_rate_init=0.001, random_state=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `hidden_layer_sizes` | int, tuple, or list | `(100,)` | Hidden layer widths; int → single layer; entries must be positive |
  | `activation` | str | `'relu'` | Hidden activation: `'relu'`, `'tanh'`, or `'sigmoid'` |
  | `max_iter` | int | `200` | Full-batch SGD epochs |
  | `learning_rate_init` | float | `0.001` | Learning rate (constant; no schedule) |
  | `random_state` | int or None | `None` | Weight-init PRNG seed |

- **Errors (constructor):** `ValueError` for an unsupported `activation` or non-positive hidden sizes.
- Attributes after `fit`: `classes_`, `n_features_in_`, `coefs_` (list of weight matrices), `intercepts_` (list of bias vectors).
- Note: the module docstring records that these estimators are implemented self-contained here because `nn.py` only ships an ONNX/NPU inference runtime with no trainable layers; the sklearn-shaped surface can be re-routed later without API change.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — at least two distinct class labels.
- **Returns:** `self`.
- **Errors:** `ValueError` on malformed/length-mismatched input or fewer than 2 classes.

#### `predict_proba(X)`

- **Signature:** `predict_proba(X)`
- **Returns:** binary — `[[p0, p1], ...]` (sigmoid output clamped to [0, 1]); multiclass — softmax probability rows.
- **Errors:** `RuntimeError` if not fitted.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of predicted labels (binary: threshold at 0.5; multiclass: argmax).

### `MLPRegressor(hidden_layer_sizes=(100,), activation='relu', max_iter=200, learning_rate_init=0.001, random_state=None)`

Multilayer perceptron regressor with linear output and MSE loss; supports single- and multi-output targets.

- **Constructor:** `MLPRegressor(hidden_layer_sizes=(100,), activation='relu', max_iter=200, learning_rate_init=0.001, random_state=None)` — parameters as in `MLPClassifier`.
- **Errors (constructor):** `ValueError` for an unsupported `activation` or non-positive hidden sizes.
- Attributes after `fit`: `n_features_in_`, `n_outputs_`, `coefs_`, `intercepts_`.

#### `fit(X, y)`

- **Signature:** `fit(X, y)`
- **Parameters:** `X` — list of feature rows; `y` — flat list of floats, or list of equal-length rows for multi-output.
- **Returns:** `self`.
- **Errors:** `ValueError` if `y` is not list-like, length-mismatched, or multi-output rows differ in length.

#### `predict(X)`

- **Signature:** `predict(X)`
- **Returns:** list of floats (single output) or list of lists (multi-output).
- **Errors:** `RuntimeError` if not fitted.

## Example

```python
import sklearn

# Preprocess
scaler = sklearn.preprocessing.StandardScaler()
X_train = scaler.fit_transform([[1.0, 2.0], [2.0, 1.0], [3.0, 4.0], [4.0, 3.0]])

# Classify (deterministic given random_state)
clf = sklearn.ensemble.RandomForestClassifier(
    n_estimators=10, max_depth=3, random_state=42)
labels = [0, 0, 1, 1]
clf.fit(X_train, labels)
print(clf.predict(scaler.transform([[1.5, 2.5]])))   # -> [0]

# Evaluate
print(sklearn.metrics.accuracy_score(labels, clf.predict(X_train)))
```


## Composition, imputation and encoding

### `SimpleImputer(missing_values=None, strategy='mean', fill_value=None, keep_empty_features=False)`

Fits one replacement value per column. `strategy` is `'mean'`, `'median'`,
`'most_frequent'`, or `'constant'`; `None` and NaN are treated as missing.
`fit(X, y=None)`, `transform(X)`, and `fit_transform(X, y=None)` use list rows.
Empty columns are dropped unless `keep_empty_features=True`; a constant imputer
uses `0.0` when `fill_value` is omitted. After fitting, `statistics_` and
`n_features_in_` are available. Mean and median require numeric observed values.

### `OneHotEncoder(categories='auto', drop=None, sparse_output=False, handle_unknown='error')`

Fits sorted categories per column and emits dense `0.0`/`1.0` rows. Use
`handle_unknown='ignore'` for all-zero unknown categories. `drop='first'` or a
per-column drop-value list mirrors the corresponding upstream encoding.
`categories_`, `drop_idx_`, and `n_features_in_` are fitted attributes;
`get_feature_names_out(input_features=None)` returns output names. The device
always returns dense lists; `sparse_output` is accepted for source compatibility.

### `ColumnTransformer(transformers, remainder='drop')`

Each transformer entry is `(name, transformer, columns)`, where `columns` is an
integer index or a list of integer indices. Transformers run in order and their
output columns are concatenated. A transformer may be another `Pipeline`,
`'passthrough'`, or `'drop'`; `remainder='passthrough'` appends otherwise unused
input columns. Supports `fit`, `transform`, and `fit_transform`; fitted entries
are in `transformers_` and `named_transformers_`.

### `Pipeline(steps)` and `make_pipeline(*estimators)`

`steps` is a list of uniquely named `(name, estimator)` tuples. All but the last
step transform the data for the next step. Pipelines support `fit`,
`fit_transform`, `transform`, `predict`, `predict_proba`, `decision_function`,
`fit_predict`, and `score` when the final estimator implements the corresponding
operation. `named_steps` provides name lookup. `get_params()` exposes nested
`step__parameter` names and `set_params(**params)` changes them before another
fit or a grid search.

```python
import sklearn

pipe = sklearn.Pipeline([
    ("scale", sklearn.StandardScaler()),
    ("clf", sklearn.RandomForestClassifier(
        n_estimators=10, max_depth=3, random_state=42)),
])
pipe.fit(X_train, y_train)
labels = pipe.predict(X_test)

# Equivalent constructor with generated step names:
pipe = sklearn.make_pipeline(
    sklearn.SimpleImputer(strategy="mean"),
    sklearn.StandardScaler(),
    sklearn.LogisticRegression(max_iter=100),
)
```

## Cross-validation and grid search

### `cross_val_score(estimator, X, y, cv=5, scoring=None)`

Clones the estimator for every fold, fits only on that fold's training rows, and
returns the list of test scores. `cv` is an integer, a `KFold`, or an iterable
of `(train_indices, test_indices)` pairs. The input estimator is not mutated.
`scoring` may be a callable, `'accuracy'`, `'r2'`, or
`'neg_mean_squared_error'`; the default chooses accuracy for classifiers and R²
for regressors.

### `GridSearchCV(estimator, param_grid, scoring=None, cv=5, refit=True, n_jobs=None, return_train_score=False)`

Evaluates every parameter combination with `cross_val_score`. `param_grid` is a
`{parameter: [values...]}` dictionary or a list of such dictionaries; nested
pipeline parameters use `step__parameter`. After `fit`, the object exposes
`best_params_`, `best_score_`, `best_index_`, `best_estimator_` (when `refit`
is true), and `cv_results_` with per-split, mean, standard-deviation, and rank
scores. Prediction, transformation, and scoring delegate to the refitted best
estimator. `n_jobs` is accepted but execution is deliberately serial on-device;
`return_train_score` is reserved and training scores are not currently emitted.

```python
search = sklearn.GridSearchCV(
    pipe,
    {"logisticregression__C": [0.1, 1.0, 10.0]},
    cv=3,
)
search.fit(X_train, y_train)
print(search.best_params_, search.best_score_)
```

## Persistence and signed host models

### `save_model(model, path)` / `dump(model, path)`

Serializes a fitted estimator or pipeline as NXSK v1 JSON and returns `path`.
`Pipeline.save(path)` is equivalent. This is a validated state format, not
pickle: no Python code is loaded or executed. The serializer covers the shim's
estimator types, including nested pipelines and tree/ensemble internals.
Filesystem writes retain the normal capability, ACL, and audit checks;
`/opt/nxmodels/` is the default writable model-staging directory.

### `load_model(path, signed=False)` / `load(path, signed=False)`

Restores a model saved by `save_model`. `Pipeline.load(path)` additionally
checks that the restored object is a pipeline. Local JSON has `origin='device'`
and is an experimental, unsigned persistence mechanism, not a production trust
boundary. A document with `origin='host'` is always refused when `signed=False`.

With `signed=True`, the kernel reads the model and `<path>.sig`, verifies the
NXSC detached Ed25519 signature against the **ConfigVerify** trusted-key slot
(`0xD607`), and only then returns the JSON to MicroPython. Loading emits an
audited configuration change; malformed signatures, wrong device paths, body
changes, missing keys, and rollback violations are refused. Host-origin models
are prediction-only: their parameters are fixed by the signed file, and `fit`,
`fit_transform`, and `fit_predict` raise `RuntimeError` on every nested stage.

### Exporting real scikit-learn on a PC

Fit with real scikit-learn and save the trusted training result with joblib,
then run `tools/sklearn_export.py`. Only load joblib files produced by your own
training process; joblib/pickle can execute code. The NXSK JSON output itself
contains no pickle opcodes.

```bash
.venv-wm/bin/python tools/sklearn_export.py \
  --model .state/model.joblib \
  --out .state/model.nxsk.json \
  --check-input .state/check-rows.json

# Sign with the offline ConfigVerify key (python environment needs cryptography):
.venv/bin/python tools/sign_config.py sign \
  --key /secure/config-signing.pem \
  --file .state/model.nxsk.json \
  --device-path /opt/nxmodels/model.nxsk.json \
  --role config
```

Copy both files to the same device path used for signing, then:

```python
model = sklearn.load_model(
    "/opt/nxmodels/model.nxsk.json", signed=True)
prediction = model.predict(raw_rows)
probabilities = model.predict_proba(raw_rows)  # when supported
```

The exporter supports:

- Pipeline and ColumnTransformer, including integer, named, sliced, and boolean-mask column selectors. Sparse transformer output is represented as dense device lists.
- SimpleImputer, OneHotEncoder, StandardScaler, MinMaxScaler, PCA (including whitening), and TruncatedSVD.
- LinearRegression, Ridge/RidgeCV, ElasticNet/ElasticNetCV, Lasso/LassoCV, LogisticRegression, SGDClassifier, and LinearSVC, including multiclass and multi-output variants where sklearn provides them.
- Decision trees, random forests, ExtraTrees, GradientBoosting (including multiclass), AdaBoost, and HistGradientBoosting, including multi-output tree/forest targets.
- SVC/NuSVC, SVR/NuSVR, and OneClassSVM with linear, RBF, polynomial, and sigmoid kernels, including libsvm probability estimates.
- KNeighborsClassifier/Regressor with uniform or distance weighting.
- GaussianNB, MultinomialNB, ComplementNB, BernoulliNB, and CategoricalNB.
- IsolationForest.
- GaussianProcessRegressor and GaussianProcessClassifier, including multi-output regression and one-vs-rest classification. Kernel support includes RBF, Matern (`nu` 0.5, 1.5, or 2.5), RationalQuadratic, ExpSineSquared, DotProduct, ConstantKernel, WhiteKernel, Sum, and Product.

Unsupported estimators fail during export rather than producing a model with approximate semantics. `--check-input` compares `predict` and, when available, `predict_proba` against real scikit-learn before writing the artifact. Imported trees preserve sklearn's float32 comparison behavior. AdaBoost accepts any base estimator supported by the converter. Multiclass GPC supports both `one_vs_rest` and `one_vs_one`. SVMs additionally support `precomputed` Gram matrices. Arbitrary Python callable kernels remain the inherent exception: their behavior cannot be represented safely as declarative JSON without executing Python code. The test files `test_sklearn_export_extended.py`, `test_sklearn_export_families.py`, `test_sklearn_export_ensembles.py`, and `test_sklearn_export_gaussian.py` contain the exact numerical-parity matrix.

The device's public verification key is provisioned as `NEXUSAI_CONF_VERIFY_PUBKEY`
during development image builds, or through the production key-custody process.
A signing private key must never be embedded in an image or copied to the guest.

Verification commands:

```bash
make test-sklearn-export     # real sklearn conversion and numerical parity
make test-sklearn-pipeline   # MicroPython + two-boot QEMU persistence/signature gate
```
