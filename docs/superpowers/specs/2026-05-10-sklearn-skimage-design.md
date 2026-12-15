# sklearn + skimage for NexusAI OS — Design

**Status:** Draft
**Date:** 2026-05-10
**Author:** Claude (with Okyaz Eminaga)

## Problem

NexusAI OS exposes a MicroPython environment to user code. Medical and ML
workloads commonly reach for `scikit-learn` (classical ML) and
`scikit-image` (image processing), but neither library can be ported
directly: both are heavy Cython/C-extension code on top of CPython-specific
NumPy/SciPy, and MicroPython has no NumPy ndarray, no SciPy sparse, and no
LAPACK/BLAS substrate.

We want sklearn-shaped and skimage-shaped APIs available to user Python
code on the device, integrated with the existing HIPAA audit trail and
RBAC, without dragging in CPython internals.

## Non-Goals

- Bit-for-bit numerical compatibility with upstream sklearn / skimage.
- Full API surface — v1 covers a deliberately broad working subset, not
  every estimator and filter upstream ships.
- Parallelism (`n_jobs`), GPU acceleration.
- Replacing `medimg`/`_medimg` (DICOM, PHI-aware imaging). The existing
  `nn.py` is *integrated*, not replaced.
- Supporting `joblib`, `pickle`, or model-serialization formats from
  upstream — we will design a project-native serialization later.

## Approach

Mirror the pattern already established by `numpy.py` + `_npaccel` and
`scipy.py`:

```
micropython_port/sklearn.py    pure-Python facade, sklearn-shaped API
micropython_port/skimage.py    pure-Python facade, skimage-shaped API
src/kernel/skaccel.rs          NEW: Rust hot-path implementations
src/kernel/python.rs            +FFI entry points for skaccel
micropython_port/nexusai_mp.c   +register _skaccel native module
```

The Python facades try to import `_skaccel` at module load. When present,
hot loops (Lloyd's iteration, separable convolution, Otsu, etc.) drop
into Rust. When absent (host tests, debugging) the same algorithms run
in pure Python. This preserves test-on-host ergonomics and gives
NEON-vectorisable performance on the device.

### Why a new `skaccel.rs` rather than extending `medimg.rs`

`medimg` is medical-imaging-specific: DICOM I/O, PHI-aware encryption,
imaging-only filters tied to clinical workflow. Generic ML primitives
(KMeans, PCA, LogisticRegression) and generic image-processing primitives
(Gaussian, Sobel, Otsu, morphology, CC labelling) are reusable beyond
PHI contexts. Keeping them separate:

- lets non-PHI code paths use `_skaccel` without touching medimg's RBAC
  gates,
- keeps `medimg.rs` focused on its domain (currently 1087 LOC),
- makes host-side unit testing easier — `skaccel` has no DICOM dependency.

`medimg` may *call into* `skaccel` for primitives in the future; the
reverse is not allowed.

## v1 API Surface

API names match upstream so user code is portable. Behaviour is a
documented subset.

### `sklearn`

#### Linear models
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `linear_model.LogisticRegression(C=1.0, max_iter=100)`  | Binary + multinomial (one-vs-rest), L2. `fit`, `predict`, `predict_proba`. |
| `linear_model.LinearRegression()`                       | Closed-form via QR / pseudoinverse on small problems; gradient descent on large. |
| `linear_model.Ridge(alpha=1.0)`                         | L2-regularised linear regression. |
| `linear_model.SGDClassifier(loss='hinge', max_iter=10)` | Hinge / log loss; stochastic gradient. |

#### Support vector machines
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `svm.SVC(C=1.0, kernel='rbf'|'linear', gamma='scale')`  | Binary + multiclass via OvO. SMO solver. `fit`, `predict`, `decision_function`. |
| `svm.LinearSVC(C=1.0, max_iter=1000)`                   | Squared-hinge primal solver (no kernel). |

#### Trees & ensembles
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `tree.DecisionTreeClassifier(max_depth, min_samples_split, criterion='gini'|'entropy')` | CART. `fit`, `predict`, `predict_proba`, `feature_importances_`. |
| `tree.DecisionTreeRegressor(max_depth, criterion='squared_error')` | CART regression. |
| `ensemble.RandomForestClassifier(n_estimators=100, max_depth=None, max_features='sqrt')` | Bagging + random feature subsets. |
| `ensemble.RandomForestRegressor(n_estimators=100)`      | |
| `ensemble.GradientBoostingClassifier(n_estimators=100, learning_rate=0.1, max_depth=3)` | Functional gradient boosting on log-loss. |
| `ensemble.GradientBoostingRegressor(loss='squared_error')` | Same on MSE. |

#### Neural networks (integration with existing `nn.py`)
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `neural_network.MLPClassifier(hidden_layer_sizes, activation='relu', max_iter=200)` | Thin sklearn-shaped wrapper over `nn.py`. `fit`, `predict`, `predict_proba`. |
| `neural_network.MLPRegressor(hidden_layer_sizes)`       | Same wrapper, regression head. |

The MLP estimators do not duplicate `nn.py`; they construct an `nn.Sequential` internally and route training/inference through it. This keeps a single source of truth for layer/optimizer code.

#### Clustering & decomposition
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `cluster.KMeans(n_clusters, max_iter=100, random_state=None)` | k-means++ init. `fit`, `predict`, `fit_predict`, `cluster_centers_`, `inertia_`. |
| `cluster.DBSCAN(eps, min_samples)`                      | Brute-force neighbour search (kd-tree deferred). |
| `decomposition.PCA(n_components)`                       | Power-iteration SVD; deterministic. `fit`, `transform`, `fit_transform`, `components_`, `explained_variance_ratio_`. |
| `decomposition.TruncatedSVD(n_components)`              | Same engine; works on sparse input. |

#### Preprocessing & metrics
| Symbol                                                  | Notes |
|---------------------------------------------------------|-------|
| `preprocessing.StandardScaler()`                        | `fit`, `transform`, `fit_transform`, `mean_`, `scale_`. |
| `preprocessing.MinMaxScaler(feature_range=(0,1))`       | |
| `preprocessing.LabelEncoder()`                          | |
| `metrics.accuracy_score`                                | |
| `metrics.confusion_matrix(y_true, y_pred, labels=None)` | |
| `metrics.roc_auc_score(y_true, y_score)`                | Binary, trapezoidal. |
| `metrics.f1_score`, `precision_score`, `recall_score`   | Binary + macro averaging. |
| `metrics.mean_squared_error`, `mean_absolute_error`, `r2_score` | |
| `model_selection.train_test_split(X, y, test_size, random_state)` | |
| `model_selection.KFold(n_splits, shuffle, random_state)` | |

### `skimage`

| Module          | Symbol                                                                | Notes |
|-----------------|-----------------------------------------------------------------------|-------|
| `filters`       | `gaussian(image, sigma)`                                              | Separable kernel, reflect padding. |
| `filters`       | `sobel(image)`                                                        | Gradient magnitude. |
| `filters`       | `threshold_otsu`, `threshold_li`, `threshold_mean`                    | |
| `filters`       | `median(image, footprint)`                                            | Histogram-based for uint8. |
| `morphology`    | `binary_erosion`, `binary_dilation`, `binary_opening`, `binary_closing` | Square / disk SE. |
| `morphology`    | `skeletonize(binary)`                                                 | Zhang–Suen. |
| `measure`       | `label(binary_image, connectivity=1|2)`                               | 4-/8-connected. |
| `measure`       | `regionprops(label_image)`                                            | Area, centroid, bbox, eccentricity. |
| `exposure`      | `equalize_hist`, `rescale_intensity`, `adjust_gamma`                  | |
| `color`         | `rgb2gray`, `rgb2hsv`, `hsv2rgb`                                      | |
| `segmentation`  | `watershed(image, markers, mask=None)`                                | Priority-queue flooding. |
| `segmentation`  | `felzenszwalb(image, scale, sigma, min_size)`                         | Graph-based. |
| `segmentation`  | `slic(image, n_segments, compactness)`                                | Simple linear iterative clustering. |
| `segmentation`  | `chan_vese(image, mu, lambda1, lambda2, max_num_iter)`                | Level-set; small-image budget. |
| `registration`  | `phase_cross_correlation(reference, moving, upsample_factor=1)`       | Sub-pixel registration via FFT. |
| `registration`  | `optical_flow_tvl1(reference, moving)`                                | Iterative TV-L1; bounded iter. |
| `transform`     | `resize`, `rescale`, `rotate`, `warp(image, matrix)`                  | Bilinear; reflect padding. |
| `feature`       | `canny(image, sigma, low, high)`                                      | |
| `feature`       | `corner_harris`, `corner_peaks`                                       | |

### `scipy.sparse` (foundational)

Sparse matrices are added to the existing `scipy.py` because every
sklearn estimator above needs to *accept* sparse input even when it
doesn't compute on it.

| Symbol                                                | Notes |
|-------------------------------------------------------|-------|
| `csr_matrix((data, indices, indptr), shape)`          | Compressed sparse row. |
| `csc_matrix((data, indices, indptr), shape)`          | Compressed sparse column. |
| `coo_matrix((data, (row, col)), shape)`               | Coordinate; constructor + `tocsr`/`tocsc`. |
| `.toarray()`, `.shape`, `.nnz`, `.dtype`              | Common attributes. |
| `.dot(other)`, `@` operator                           | Sparse·dense and sparse·sparse. |
| `vstack`, `hstack`, `eye`, `diags`                    | Construction helpers. |

Estimators that natively support sparse: `LogisticRegression`,
`LinearRegression`/`Ridge`, `SGDClassifier`, `LinearSVC`,
`TruncatedSVD`, `KMeans` (sparse-aware distance). Tree-based and
RBF-kernel estimators densify on entry — documented behaviour.

### Buffer conventions

Buffers follow the existing convention: `bytes` / `bytearray` carrying
contiguous float32 (for ML) or uint8 (for images). No new array type.
Shape is passed explicitly where needed. Sparse formats use three
separate float32/int32 buffers (`data`, `indices`, `indptr`).

## Rust Accelerator (`_skaccel`)

Only hot paths drop into Rust. Everything else stays pure-Python in the
facade.

### ML hot paths
| FFI symbol                          | Purpose                              |
|-------------------------------------|--------------------------------------|
| `skaccel_kmeans_step`               | One Lloyd iteration: assign + update |
| `skaccel_pca_power_iter`            | Power-method SVD step (also TruncatedSVD on sparse) |
| `skaccel_logistic_grad`             | One mini-batch gradient step         |
| `skaccel_svm_smo_step`              | One SMO working-set step (RBF/linear kernel) |
| `skaccel_tree_best_split`           | Best split search for one node (Gini/entropy/MSE) |
| `skaccel_tree_predict_batch`        | Batch tree traversal                 |
| `skaccel_forest_predict`            | Aggregate prediction across N trees  |
| `skaccel_dbscan_neighbours`         | Brute-force ε-neighbourhood query    |

### Image hot paths
| FFI symbol                          | Purpose                              |
|-------------------------------------|--------------------------------------|
| `skaccel_gauss_blur_f32`            | Separable Gaussian on float32 image  |
| `skaccel_gauss_blur_u8`             | Separable Gaussian on uint8 image    |
| `skaccel_sobel_u8`                  | Sobel magnitude on uint8 image       |
| `skaccel_median_u8`                 | Histogram-based median filter        |
| `skaccel_otsu_u8`                   | Otsu threshold from histogram        |
| `skaccel_label_cc`                  | Connected components, 4-/8-connect   |
| `skaccel_morph_binary`              | Erode/dilate dispatch on op flag     |
| `skaccel_watershed`                 | Priority-queue flooding              |
| `skaccel_slic_step`                 | One SLIC k-means iteration in CIELAB+xy |
| `skaccel_canny_nms`                 | Non-max suppression + hysteresis     |
| `skaccel_warp_bilinear`             | Affine/projective warp with bilinear |
| `skaccel_fft2_real`                 | 2-D real FFT (for `phase_cross_correlation`) |

### Sparse hot paths
| FFI symbol                          | Purpose                              |
|-------------------------------------|--------------------------------------|
| `skaccel_csr_dense_matvec`          | CSR · dense vector                   |
| `skaccel_csr_dense_matmat`          | CSR · dense matrix                   |
| `skaccel_csr_csr_matmat`            | CSR · CSR (sorted-merge accumulator) |
| `skaccel_coo_to_csr`                | Format conversion                    |

### Neural-network bridge
The MLP estimators do not introduce new FFI; they call into the
existing `nn.py` path (which already has its own accelerator surface).
The wrapper lives entirely in `sklearn.py`.

Conventions (matching `_npaccel`):

- All buffers are passed as `*const u8` + `usize` length.
- Shapes / sigmas / k / etc. are scalar args.
- Output goes into a caller-provided `*mut u8` buffer; size is checked.
- No allocation in Rust — caller owns memory. Stack scratch only when
  bounded.
- All entry points are `#[no_mangle] pub unsafe extern "C" fn` in
  `python.rs`, with the implementation behind a safe wrapper in
  `skaccel.rs`.

## HIPAA / RBAC Integration

This is the part that distinguishes the port from upstream.

### RBAC capabilities (new)

Add to `src/kernel/rbac.rs`:

- `Capability::MlInfer` — required for `predict`, `transform`,
  `predict_proba`, and skimage filters when input may be PHI.
- `Capability::MlTrain` — required for `fit`, `fit_predict`,
  `fit_transform`.

Default role assignments:

- Admin: both.
- Clinician: `MlInfer` only.
- Researcher: both, scoped to de-identified datasets. If a `Researcher`
  role does not yet exist in `rbac.rs`, add it as part of phase 1.
- Patient / Guest: neither.

### Audit log

Every `fit`, `predict`, `transform`, and skimage filter that touches a
buffer logs an `AuditEntry` via the existing pattern:

```rust
AUDIT_LOG.log(AuditEntry {
    timestamp: 0,
    user_id,
    action: AuditAction::DataRead,   // or DataWrite for fit
    resource: "sklearn.kmeans.fit",  // resource string is whitelisted
    result: AuditResult::Success,
    data_hash: crypto::crc32(input_buffer),
});
```

Resource strings are added to the existing whitelist in `audit.rs`. Never
log raw data. Hash only.

### PHI gate

When `SECURITY_CONFIG.hipaa_mode` is true and the caller has not
established a PHI capability via the existing FFI capability gate (the
same gate already protecting `_dicom`/`_medimg`), the call refuses with
`PermissionDenied`. The Python facade re-raises as a `PermissionError`.

This applies whether or not `_skaccel` is loaded — the pure-Python path
calls into `_audit` and `_crypto` modules to enforce the same policy.

## Data Types & Memory Model

- ML inputs: `bytes` / `bytearray` of contiguous float32, with shape
  passed as a tuple. Same convention `numpy.py` already exposes.
- Image inputs: `bytes` / `bytearray` of uint8 (grayscale) or
  interleaved RGB uint8. Shape passed explicitly.
- Outputs: caller pre-allocates a `bytearray`; Rust fills it. The Python
  facade hides this.
- No `float64` — MicroPython is built `MICROPY_FLOAT_IMPL_FLOAT` (32-bit).
  This is documented as a behavioural difference from upstream.
- No long ints — `MICROPY_LONGINT_IMPL_NONE`.

## Testing Strategy

Three layers, matching repo conventions. Each implementation phase
lands its own tests alongside the code.

### Host Rust unit tests (`tests/kernel_unit_tests.rs`)

ML primitives:

- **KMeans**: synthetic 3-cluster Gaussian; centroids match within tolerance.
- **PCA / TruncatedSVD**: recover dominant eigenvector of a known covariance.
- **LogisticRegression**: separable 2D toy problem; accuracy ≥ 0.95.
- **Linear / Ridge regression**: closed-form solution on a known design matrix.
- **SVC (linear + RBF)**: XOR-with-RBF classifies correctly; linearly separable
  set classifies correctly with linear kernel.
- **Decision tree split-finder**: best-split returns the known optimal Gini split
  on a small categorical dataset.
- **Random forest**: bagging on a 2D nonlinear boundary recovers ≥ 0.9 accuracy.
- **Gradient boosting**: log-loss decreases monotonically across boosting rounds
  on a fixed dataset.
- **DBSCAN**: two annular clusters labelled correctly.

Image primitives:

- **Otsu**: bimodal histogram; threshold matches reference.
- **Gaussian blur**: small image, hand-computed reference within 1e-3.
- **Sobel**: edge image; gradient magnitude matches.
- **Connected components (4 + 8)**: known binary image, known label count.
- **Morphology**: erode/dilate idempotence and duality on a fixture.
- **Watershed**: two basins separated by a known ridge.
- **SLIC**: superpixel count within ±10 % of `n_segments`.
- **Felzenszwalb**: synthetic checkerboard segments correctly.
- **Warp / resize / rotate**: round-trip rotate(θ)·rotate(−θ) recovers original
  within bilinear-interpolation tolerance.
- **FFT**: round-trip FFT/IFFT on a known signal within 1e-4.
- **phase_cross_correlation**: known integer-pixel shift recovered exactly.

Sparse primitives:

- **CSR · dense matvec**: compare to dense reference.
- **CSR · CSR matmat**: round-trip via `toarray()` matches dense product.
- **COO → CSR**: nnz preserved, indices sorted.

### Python integration tests (`tests/python/`)

- `test_sklearn.py`: each estimator constructs, fits, predicts on a
  fixture; smoke-tests `predict_proba`, `fit_predict`, `fit_transform`,
  `decision_function` where applicable.
- `test_skimage.py`: each filter, segmenter, registration, transform
  runs end-to-end on a fixture image buffer.
- `test_sparse.py`: CSR/CSC/COO construct, convert, multiply, stack.
- `test_sklearn_sparse.py`: estimators that claim sparse support accept
  CSR input and produce predictions consistent with the dense path.
- `test_mlp_bridge.py`: `MLPClassifier` produces the same outputs as a
  hand-built `nn.Sequential` with matching weights, confirming the
  wrapper does not diverge from `nn.py`.

### HIPAA path

- `test_sklearn_hipaa.py`: with `hipaa_mode=True` and no PHI capability,
  `predict()` and `fit()` both raise `PermissionError`. With capability,
  succeed and an `AuditEntry` per call is observable.
- `test_skimage_hipaa.py`: same for `gaussian()`, `watershed()`,
  `phase_cross_correlation()`.
- `test_sklearn_audit_volume.py`: 1000 `predict()` calls produce 1000
  audit entries with matching resource strings (smoke check on volume,
  not a perf test).

## Build / Regen

After adding `sklearn.py` and `skimage.py`:

```
cd micropython_port && python3 gen_headers.py ../third_party/micropython_lib
```

This regenerates the embedded MicroPython source header (parallel to the
`gui_src.h` step from the GUI work). The new `_skaccel` C-side
registration goes into `nexusai_mp.c`.

## Estimated Size

Based on existing `_npaccel` + `numpy.py`. Numbers are conservative
upper bounds; actual code may be tighter.

| File                              | LOC (est.) |
|-----------------------------------|------------|
| `micropython_port/sklearn.py`     | ~2,200     |
| `micropython_port/skimage.py`     | ~1,400     |
| `micropython_port/scipy.py` additions (sparse) | ~600 |
| `src/kernel/skaccel.rs`           | ~2,200     |
| `src/kernel/python.rs` additions  | ~500       |
| `micropython_port/nexusai_mp.c` additions | ~600 |
| Tests (host + Python)             | ~1,200     |

Total ~8,700 LOC. Roughly 3.5× the original tight v1.

The work is large but bounded. A single implementation cycle is
realistic if executed in the phased order under "Implementation
Sequencing" below.

## Risks

- **API drift from upstream.** Mitigation: pin to the smallest sensible
  subset; document deviations in module docstrings.
- **Numerical accuracy on float32.** Mitigation: test thresholds set
  for f32; document loss-of-precision corners (PCA on near-singular
  covariance, LogisticRegression with very large C).
- **Audit-log volume.** Per-call logging is per the existing project
  pattern; if it becomes excessive, batching is a follow-up — not a v1
  concern.
- **Memory pressure for large images.** All buffers are caller-owned; we
  do not duplicate. Skimage filters work in-place where the API allows.

## Implementation Sequencing

To keep the v1 effort tractable, build in this order. Each phase is a
shippable checkpoint — the build stays green and existing modules keep
working between phases.

1. **Foundations**: `_skaccel` module skeleton, FFI plumbing,
   `scipy.sparse` (CSR/CSC/COO + matvec). RBAC capabilities + audit
   resource whitelist additions.
2. **Linear sklearn**: `LogisticRegression`, `LinearRegression`,
   `Ridge`, `SGDClassifier`, `LinearSVC`, `StandardScaler`,
   `MinMaxScaler`, `LabelEncoder`, all `metrics`, `train_test_split`,
   `KFold`. These all share linear-algebra primitives.
3. **Trees & ensembles**: `DecisionTree*`, `RandomForest*`,
   `GradientBoosting*`. Tree split-finder is the pivotal kernel.
4. **Kernel SVM + clustering + decomposition**: `SVC` with SMO,
   `KMeans`, `DBSCAN`, `PCA`, `TruncatedSVD`.
5. **NN bridge**: `MLPClassifier` / `MLPRegressor` over `nn.py`.
6. **skimage filters & morphology**: `gaussian`, `sobel`, `median`,
   `threshold_*`, all `morphology`, `measure.label`, `regionprops`,
   `exposure`, `color`.
7. **skimage transform & feature**: `resize`, `rescale`, `rotate`,
   `warp`, `canny`, `corner_harris`, `corner_peaks`.
8. **skimage segmentation**: `watershed`, `felzenszwalb`, `slic`,
   `chan_vese`. Watershed reuses the priority-queue infrastructure.
9. **skimage registration**: `phase_cross_correlation` (needs FFT in
   `_skaccel`), `optical_flow_tvl1`.

Tests for each phase land alongside the code (no "test debt at the
end").

## Out of Scope (Explicit)

- Parallelism (`n_jobs`) — defer.
- GPU acceleration via `_npaccel` GPU paths — defer; consider after the
  CPU baseline lands.
- Hyperparameter search (`GridSearchCV`, `RandomizedSearchCV`) — defer;
  small-data ergonomics on a device matter less than on a server.
- Pipelines (`sklearn.pipeline.Pipeline`) — defer; trivial to add later
  on top of the estimator base class.
- Cross-decomposition (PLS, CCA), manifold learning (t-SNE, UMAP),
  Gaussian processes, semi-supervised, calibration — defer.
- skimage restoration (deconvolution, denoising beyond filters) —
  defer.
- skimage drawing primitives, IO beyond what `medimg` already provides
  — defer.
- Model serialization — defer; design separately to integrate with
  the audit/crypto stack.

## Open Questions (resolve before writing the plan)

None blocking. Implementation plan can proceed.

## Next Step

Hand off to `writing-plans` skill for a step-by-step implementation
plan keyed off this spec.
