# `scipy` — lightweight scientific computing stub (stats, signal, optimize, linalg, special, interpolate, sparse)

- **Source:** `micropython_port/scipy.py`
- **Import:** `import scipy`
- **Native FFI:** optional `_skaccel` (accelerated sparse-matrix kernels); pure-Python fallback when unavailable
- **Category:** Scientific & ML

## Overview

A pure-Python, dependency-free approximation of the CPython `scipy` API for the
bare-metal MicroPython sandbox. It exposes sub-namespaces `stats`, `signal`,
`optimize`, `linalg`, `special`, `interpolate`, and `sparse`, plus a handful of
module-level math functions and constants. All math is implemented with 32-bit
floats (`MICROPY_FLOAT_IMPL_FLOAT`); no `set`, `collections`, or networking is
available, and most numerical routines are simplified reimplementations rather
than the upstream algorithms. The `sparse` sub-namespace optionally bridges to
the native `_skaccel` module (float32/int32 byte-buffer FFI via `array.array`)
for CSR matvec/matmat and COO→CSR conversion, falling back to pure Python when
`_skaccel` or the `array` module is absent. Several `signal`/`interpolate`
members are explicit pass-through stubs.

## Constants and module variables

| Name | Value / Type | Meaning |
| --- | --- | --- |
| `pi` | `3.141592653589793` (float) | π constant, re-exported |
| `e` | `2.718281828459045` (float) | Euler's number, re-exported |
| `inf` | `float('inf')` | Positive infinity |
| `nan` | `float('nan')` | Not-a-Number sentinel used for failed/unavailable computations |
| `stats` | `_Stats` instance | `scipy.stats` namespace (see below) |
| `signal` | `_Signal` instance | `scipy.signal` namespace |
| `optimize` | `_Optimize` instance | `scipy.optimize` namespace |
| `linalg` | `_LinAlg` instance | `scipy.linalg` namespace |
| `special` | `_Special` instance | `scipy.special` namespace |
| `interpolate` | `_Interpolate` instance | `scipy.interpolate` namespace |
| `sparse` | `_SparseNamespace` instance | `scipy.sparse` namespace (CSR/CSC/COO matrices and constructors) |

## Functions

### `sqrt(x)`
- **Signature:** `sqrt(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input value; negative input yields NaN |
- **Returns:** float — square root via 60 Newton iterations.
- **Errors:** Returns `nan` for `x < 0`.
- Thin wrapper over the internal Newton-iteration helper; not the C `math.sqrt`.

### `exp(x)`
- **Signature:** `exp(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Exponent; clamped to (−88, 88) |
- **Returns:** float — e^x via Taylor series (terms below 1e-12 truncated).
- **Errors:** Returns `1e38` for `x > 88`, `0.0` for `x < -88` (saturation, not exception).

### `log(x)`
- **Signature:** `log(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Natural-log argument |
- **Returns:** float — ln(x) via atanh series with exponent reduction.
- **Errors:** Returns `nan` for `x <= 0`.

### `sin(x)`
- **Signature:** `sin(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Angle in radians |
- **Returns:** float — sine via Taylor series (argument reduced mod 2π).

### `cos(x)`
- **Signature:** `cos(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Angle in radians |
- **Returns:** float — computed as `sin(x + π/2)`.

### `eye(n)`
- **Signature:** `eye(n)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `n` | int | — | Identity-matrix dimension (n×n) |
- **Returns:** `csr_matrix` — n×n identity in CSR form.
- Sparse constructor; also exposed as `sparse.eye`.

### `diags(values)`
- **Signature:** `diags(values)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `values` | list of float | — | Main-diagonal entries |
- **Returns:** `csr_matrix` — square diagonal matrix of len(values)×len(values).
- Divergence from CPython scipy: takes only a flat main diagonal, not offset lists.
- Also exposed as `sparse.diags`.

### `vstack(blocks)`
- **Signature:** `vstack(blocks)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `blocks` | list of `csr_matrix` | — | Blocks stacked vertically; must share the same column count |
- **Returns:** `csr_matrix` — combined matrix of shape (Σ rows, n).
- **Errors:** `ValueError` if `blocks` is empty or column counts mismatch; `TypeError` if any block is not a `csr_matrix`.
- Also exposed as `sparse.vstack`.

### `hstack(blocks)`
- **Signature:** `hstack(blocks)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `blocks` | list of `csr_matrix` | — | Blocks stacked horizontally; must share the same row count |
- **Returns:** `csr_matrix` — combined matrix of shape (m, Σ cols), built via a COO intermediate and `tocsr()`.
- **Errors:** `ValueError` if `blocks` is empty or row counts mismatch; `TypeError` if any block is not a `csr_matrix`.
- Also exposed as `sparse.hstack`.

## Classes

### `csr_matrix(arg, shape=None)` — via `scipy.sparse.csr_matrix`
- **Signature:** `csr_matrix((data, indices, indptr), shape=(m, n))`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `arg` | tuple of 3 lists | — | `(data, indices, indptr)` in Compressed Sparse Row format |
  | `shape` | tuple (m, n) | `None` | Matrix dimensions; required |
- **Attributes:** `shape` (tuple), `dtype` (always the string `'float32'`), `data`, `indices`, `indptr` (list copies); `nnz` (property, number of stored entries).
- **Errors:** `ValueError` — `"csr_matrix: shape is required"` when `shape` is omitted.

#### `toarray()`
- **Signature:** `toarray()`
- **Parameters:** none.
- **Returns:** list of lists of float — dense m×n representation.
- **Errors:** none.

#### `dot(other)`
- **Signature:** `dot(other)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `other` | list of float, or list of lists of float | — | Dense vector of length n, or dense n×p matrix |
- **Returns:** list of float (vector case, length m) or list of lists of float (matrix case, m×p).
- **Errors:** `ValueError` — `"dimension mismatch"` if operand length/rows ≠ n; `TypeError` — `"csr_matrix.dot: unsupported operand"` for other types.
- When `_skaccel` and `array` are importable, dispatches to native `_skacc.csr_dense_matvec` / `csr_dense_matmat` over float32/int32 byte buffers; otherwise a pure-Python CSR loop.

#### `__matmul__(other)`
- **Signature:** `self @ other`
- **Parameters:** same as `dot`.
- **Returns:** same as `dot`.
- **Errors:** same as `dot`.

### `coo_matrix(arg, shape=None)` — via `scipy.sparse.coo_matrix`
- **Signature:** `coo_matrix((data, (rows, cols)), shape=(m, n))`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `arg` | tuple | — | `(data, (row_indices, col_indices))` in coordinate format |
  | `shape` | tuple (m, n) | `None` | Matrix dimensions; required |
- **Attributes:** `shape`, `dtype` (`'float32'`), `data`, `row`, `col`; `nnz` (property).
- **Errors:** `ValueError` — `"coo_matrix: shape is required"` when `shape` is omitted.

#### `tocsr()`
- **Signature:** `tocsr()`
- **Parameters:** none.
- **Returns:** `csr_matrix` — equivalent CSR matrix (duplicate coordinates are summed only in the native path; the pure-Python fallback overwrites duplicates).
- **Errors:** none.
- Uses native `_skacc.coo_to_csr` when available; otherwise a counting-sort fallback.

#### `toarray()`
- **Signature:** `toarray()`
- **Parameters:** none.
- **Returns:** list of lists of float — dense form via `tocsr().toarray()`.
- **Errors:** none.

### `csc_matrix(arg, shape=None)` — via `scipy.sparse.csc_matrix`
- **Signature:** `csc_matrix((data, indices, indptr), shape=(m, n))`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `arg` | tuple of 3 lists | — | `(data, indices, indptr)` in Compressed Sparse Column format |
  | `shape` | tuple (m, n) | `None` | Matrix dimensions; required |
- **Attributes:** `shape`, `dtype` (`'float32'`), `data`, `indices`, `indptr`; `nnz` (property).
- **Errors:** `ValueError` — `"csc_matrix: shape is required"` when `shape` is omitted.

#### `toarray()`
- **Signature:** `toarray()`
- **Parameters:** none.
- **Returns:** list of lists of float — dense m×n representation.
- **Errors:** none.

### Namespace: `scipy.stats` (`_Stats`)

Exposes distribution objects and descriptive statistics. All routines operate on
plain lists and return `nan` on degenerate input (empty data, zero variance)
rather than raising.

#### Object `stats.norm` — class `_NormDist`
- **Constructor:** `norm(loc=0.0, scale=1.0)` (also `norm(loc=..., scale=...)` callable form).
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `loc` | float | `0.0` | Mean |
  | `scale` | float | `1.0` | Standard deviation (must be nonzero) |

##### `pdf(x)`
- **Signature:** `pdf(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Evaluation point |
- **Returns:** float — normal probability density at x.
- **Errors:** none.

##### `cdf(x)`
- **Signature:** `cdf(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Evaluation point |
- **Returns:** float — normal cumulative probability at x via erf approximation (max error ~1.5e-7).
- **Errors:** none.

##### `rvs(size=1)`
- **Signature:** `rvs(size=1)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `size` | int | `1` | Number of samples |
- **Returns:** list of float of length `size` — Box-Muller normal samples.
- **Errors:** none.
- Samples are deterministic: seeded by the compile-time constant 1234567891 with an LCG — **not** crypto-random.

#### Object `stats.t` — class `_TDist`
- **Constructor:** `t()` — stateless; `df` is passed per call. Diverges from CPython scipy where `t(df)` is frozen.

##### `pdf(x, df)`
- **Signature:** `pdf(x, df)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Evaluation point |
  | `df` | float | — | Degrees of freedom; for df > 30 a standard normal is substituted |
- **Returns:** float — approximate Student's-t density.
- **Errors:** none.
- Note: the factorial numerator line is computed but unused; the returned value is `(1 + x²/df)^(−(df+1)/2)`.

##### `cdf(x, df)`
- **Signature:** `cdf(x, df)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Upper integration limit |
  | `df` | float | — | Degrees of freedom; normal approximation used for df > 30 |
- **Returns:** float — crude numerical integral of the pdf from −8 to x (step 0.001), capped at 1.0.
- **Errors:** none.

#### `mean(data)`
- **Signature:** `mean(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — arithmetic mean, or `nan` for empty input.
- **Errors:** none.

#### `var(data, ddof=0)`
- **Signature:** `var(data, ddof=0)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
  | `ddof` | int | `0` | Delta degrees of freedom (denominator n − ddof) |
- **Returns:** float — variance, or `nan` if `n <= ddof`.
- **Errors:** none.

#### `std(data, ddof=0)`
- **Signature:** `std(data, ddof=0)`
- **Parameters:** same as `var`.
- **Returns:** float — standard deviation (sqrt of `var`).
- **Errors:** none.

#### `min(data)`
- **Signature:** `min(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** smallest element.
- **Errors:** raises on empty input (builtin `min`).

#### `max(data)`
- **Signature:** `max(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** largest element.
- **Errors:** raises on empty input (builtin `max`).

#### `describe(data)`
- **Signature:** `describe(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** dict with keys `'count'`, `'mean'`, `'std'`, `'min'`, `'max'`, `'var'` (all float except count).
- **Errors:** none.

#### `sem(data)`
- **Signature:** `sem(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — standard error of the mean (std / sqrt(n)).
- **Errors:** none.

#### `median(data)`
- **Signature:** `median(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — median; average of the two central values for even n; `nan` for empty input.
- **Errors:** none.

#### `mode(data)`
- **Signature:** `mode(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable | — | Values (any hashable type) |
- **Returns:** the most frequent value (ties resolved by first max in the count dict).
- **Errors:** none.
- Divergence from CPython scipy: returns the value itself, not a `ModeResult` with count.

#### `pearsonr(x, y)`
- **Signature:** `pearsonr(x, y)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable of float | — | First variable |
  | `y` | iterable of float | — | Second variable (zipped with x) |
- **Returns:** tuple `(r, nan)` — Pearson correlation coefficient; p-value is always `nan`.
- **Errors:** none.

#### `ttest_1samp(data, popmean)`
- **Signature:** `ttest_1samp(data, popmean)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
  | `popmean` | float | — | Hypothesized population mean |
- **Returns:** tuple `(t, nan)` — one-sample t statistic; p-value always `nan`.
- **Errors:** none.

#### `ttest_ind(a, b, equal_var=True)`
- **Signature:** `ttest_ind(a, b, equal_var=True)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | iterable of float | — | First sample |
  | `b` | iterable of float | — | Second sample |
  | `equal_var` | bool | `True` | Accepted but ignored (Welch-style SE always used) |
- **Returns:** tuple `(t, nan)` — independent-samples t statistic, or `nan` if the standard error is zero.
- **Errors:** none.

#### `skew(data)`
- **Signature:** `skew(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — population moment skewness (not bias-corrected).
- **Errors:** Returns `nan` if the std is zero.

#### `kurtosis(data)`
- **Signature:** `kurtosis(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — excess kurtosis (4th standardized moment − 3).
- **Errors:** Returns `nan` if the std is zero.

#### `zscore(data)`
- **Signature:** `zscore(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** list of float — standardized values; list of `0.0` if std is zero.
- **Errors:** none.

#### `iqr(data)`
- **Signature:** `iqr(data)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | iterable of float | — | Sample values |
- **Returns:** float — interquartile range via index positions `n//4` and `3n//4` of the sorted data.
- **Errors:** none.

#### `linregress(x, y)`
- **Signature:** `linregress(x, y)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable of float | — | Independent variable |
  | `y` | iterable of float | — | Dependent variable |
- **Returns:** dict with keys `'slope'`, `'intercept'`, `'rvalue'`, `'pvalue'` (always `nan`), `'stderr'` (always `nan`).
- **Errors:** slope is `nan` if x has zero variance.

### Namespace: `scipy.signal` (`_Signal`)

Basic 1-D signal processing on plain lists.

#### `convolve(a, v, mode='full')`
- **Signature:** `convolve(a, v, mode='full')`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | iterable of float | — | First signal |
  | `v` | iterable of float | — | Second signal (kernel) |
  | `mode` | str | `'full'` | `'full'` (length na+nv−1), `'same'` (length na, centered), `'valid'` (length \|na−nv\|+1; empty list if `na < nv`) |
- **Returns:** list of float — discrete linear convolution.
- **Errors:** none.

#### `butter(N, Wn, btype='low', analog=False, output='ba')`
- **Signature:** `butter(N, Wn, btype='low', analog=False, output='ba')`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `N` | int | — | Filter order (only sets list length) |
  | `Wn` | float | — | Ignored |
  | `btype` | str | `'low'` | Ignored |
  | `analog` | bool | `False` | Ignored |
  | `output` | str | `'ba'` | Any value returns the same placeholder |
- **Returns:** tuple — `output='ba'` gives `([1.0, 0.0…], [1.0, 0.0…])`; any other value adds `([0.0]*N, 1.0)`.
- **STUB** — returns trivial pass-through coefficients; `Wn`/`btype`/`analog` have no effect.

#### `sosfilt(sos, x)`
- **Signature:** `sosfilt(sos, x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `sos` | list | — | Ignored |
  | `x` | iterable | — | Input signal |
- **Returns:** list — copy of `x`, unfiltered.
- **STUB** — pure pass-through; `sos` is ignored.

#### `lfilter(b, a, x)`
- **Signature:** `lfilter(b, a, x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `b` | list of float | — | Feed-forward (numerator) coefficients |
  | `a` | list of float | — | Feedback (denominator) coefficients; `a[0]` scales the output |
| `x` | list of float | — | Input signal |
- **Returns:** list of float — direct-form IIR filter output, causal (zero initial conditions).
- **Errors:** none; `a0` defaults to `1.0` if `a` is empty.

#### `find_peaks(x, height=None, distance=1)`
- **Signature:** `find_peaks(x, height=None, distance=1)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable of float | — | Signal |
  | `height` | float or None | `None` | Minimum peak amplitude |
  | `distance` | int | `1` | Accepted but ignored (no minimum-separation enforcement) |
- **Returns:** tuple `(peaks, {})` — list of integer indices of strict local maxima; second element is an empty dict.
- **Errors:** none.

#### `spectrogram(x, fs=1.0, nperseg=256)`
- **Signature:** `spectrogram(x, fs=1.0, nperseg=256)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable | — | Ignored (placeholder) |
  | `fs` | float | `1.0` | Sampling frequency |
  | `nperseg` | int | `256` | Segment length; determines frequency-bin count |
- **Returns:** tuple `(freqs, times, Sxx)` — frequency axis `i·fs/nperseg` for `i` in 0..nperseg//2, `times=[0.0]`, and an all-zero power array.
- **STUB** — placeholder frequency/time/zero-power arrays; the input signal is not analyzed.

#### `welch(x, fs=1.0, nperseg=256)`
- **Signature:** `welch(x, fs=1.0, nperseg=256)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable | — | Ignored (placeholder) |
  | `fs` | float | `1.0` | Sampling frequency |
  | `nperseg` | int | `256` | Segment length |
- **Returns:** tuple `(f, p)` — frequency axis as in `spectrogram`, all-zero power array.
- **STUB** — no PSD is computed.

### Namespace: `scipy.optimize` (`_Optimize`)

Minimization and root-finding returning `_OptimizeResult` objects.

#### Class `_OptimizeResult`
- **Constructor:** `_OptimizeResult(x, fun, nit, success, message)` — created internally by the methods below; also usable as a dict-like via `__getitem__`.
- **Attributes:** `x` (solution), `fun` (objective value), `nit` (iteration count), `success` (bool), `message` (str).
- `__repr__` renders as `OptimizeResult(x=..., fun=..., success=...)`.

#### `minimize(fun, x0, method='nelder-mead', tol=1e-6, maxiter=1000, args=())`
- **Signature:** `minimize(fun, x0, method='nelder-mead', tol=1e-6, maxiter=1000, args=())`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `fun` | callable | — | Objective `fun(x, *args)` |
  | `x0` | float or list of float | — | Scalar start → 1-D step search; list start → fixed-step gradient descent |
  | `method` | str | `'nelder-mead'` | Accepted but ignored |
  | `tol` | float | `1e-6` | Convergence tolerance |
  | `maxiter` | int | `1000` | Iteration cap |
  | `args` | tuple | `()` | Extra positional args forwarded to `fun` |
- **Returns:** `_OptimizeResult` — `success` is always `True`, `message` always `'ok'`.
- **Errors:** none; the scalar loop breaks when the two-sided difference falls below `tol`, the vector loop when the gradient norm falls below `tol`.
- Not true Nelder-Mead in 1-D nor line-search gradient descent — both are simplified custom loops.

#### `minimize_scalar(fun, bounds=None, method='brent', tol=1e-6)`
- **Signature:** `minimize_scalar(fun, bounds=None, method='brent', tol=1e-6)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `fun` | callable | — | Scalar objective `fun(x)` |
  | `bounds` | tuple (lo, hi) or None | `None` | Search interval; defaults to (−1e6, 1e6) |
  | `method` | str | `'brent'` | Accepted but ignored |
  | `tol` | float | `1e-6` | Interval-width stop threshold |
- **Returns:** `_OptimizeResult` — ternary-search minimizer; `nit` hardcoded to 200.
- **Errors:** none.

#### `brentq(f, a, b, tol=1e-8, maxiter=100)`
- **Signature:** `brentq(f, a, b, tol=1e-8, maxiter=100)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `f` | callable | — | Function to find a root of |
  | `a` | float | — | Bracket lower bound |
  | `b` | float | — | Bracket upper bound |
  | `tol` | float | `1e-8` | Convergence tolerance on \|f(c)\| and bracket width |
  | `maxiter` | int | `100` | Iteration cap |
- **Returns:** float — root estimate. Actually bisection, not Brent's method; no sign-check on the initial bracket is performed.
- **Errors:** none.

#### `curve_fit(f, xdata, ydata, p0=None, maxfev=800)`
- **Signature:** `curve_fit(f, xdata, ydata, p0=None, maxfev=800)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `f` | callable | — | Model `f(x, *p)` |
  | `xdata` | iterable of float | — | Independent data |
  | `ydata` | iterable of float | — | Target values |
  | `p0` | list of float or None | `None` | Initial parameters; defaults to `[1.0]` |
  | `maxfev` | int | `800` | Gradient-descent step count |
- **Returns:** tuple `(p, pcov)` — fitted parameters and a zero-filled covariance matrix.
- **Errors:** none.
- Minimal gradient descent (lr=1e-4, forward-difference Jacobian); no convergence check.

### Namespace: `scipy.linalg` (`_LinAlg`)

Basic dense linear algebra on lists of lists. No pivoting anywhere.

#### `norm(a, ord=None)`
- **Signature:** `norm(a, ord=None)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of float, or list of lists | — | Vector or matrix |
  | `ord` | None | `None` | Any non-None value for a matrix returns `nan` |
- **Returns:** float — Euclidean (2-) norm: always Frobenius/L2 regardless of `ord` when `ord` is None.
- **Errors:** returns `nan` for matrix `ord != None`.

#### `dot(a, b)`
- **Signature:** `dot(a, b)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of float, or list of lists | — | Vector or matrix |
  | `b` | list of float, or list of lists | — | Vector or matrix |
- **Returns:** float (vector·vector), list of float (matrix·vector), or list of lists (matrix·matrix).
- **Errors:** none; dimensions are assumed consistent.
- Note: named `dot` here, whereas CPython scipy uses `numpy.dot`-style semantics via `scipy.linalg` helpers.

#### `det(a)`
- **Signature:** `det(a)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of lists of float | — | Square matrix |
- **Returns:** float — determinant via recursive cofactor expansion (1×1, 2×2 base cases). O(n!) — fine only for tiny matrices.
- **Errors:** none.

#### `solve(a, b)`
- **Signature:** `solve(a, b)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of lists of float | — | Square coefficient matrix |
  | `b` | list of float | — | Right-hand side, length = dim(a) |
- **Returns:** list of float — solution vector via Gaussian elimination.
- **Errors:** none raised, but a pivot below 1e-12 is silently skipped and a zero diagonal yields division-by-1.0 fallbacks — **singular systems produce wrong answers, not exceptions**.

#### `inv(a)`
- **Signature:** `inv(a)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of lists of float | — | Square matrix |
- **Returns:** list of lists of float — inverse via Gauss-Jordan on an augmented matrix.
- **Errors:** none raised; near-zero pivots are skipped, so singular matrices return garbage silently.

#### `eig(a)`
- **Signature:** `eig(a)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `a` | list of lists of float | — | Square matrix |
- **Returns:** tuple `(vals, vecs)` — dominant eigenvalue (power iteration, 200 steps) and its eigenvector; all remaining entries are `nan`.
- **Errors:** none.
- Only the dominant eigenpair is computed; non-dominant eigenpairs are reported as `nan`, not omitted.

### Namespace: `scipy.special` (`_Special`)

Special mathematical functions.

#### `erf(x)`
- **Signature:** `erf(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input |
- **Returns:** float — error function, Horner approximation, max error ~1.5e-7.

#### `erfc(x)`
- **Signature:** `erfc(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input |
- **Returns:** float — `1.0 - erf(x)` (catastrophic cancellation for large negative x, accepted by design).

#### `gamma(x)`
- **Signature:** `gamma(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input (reflection formula for x < 0.5, recurrence to [1,2), A&S 6.1.35 polynomial) |
- **Returns:** float — Γ(x), accurate to ~5e-5 on [1, 2).
- **Errors:** returns `nan` indirectly where the underlying `sin`/`log` saturate.

#### `loggamma(x)`
- **Signature:** `loggamma(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input |
- **Returns:** float — `log(gamma(x))`.

#### `factorial(n)`
- **Signature:** `factorial(n)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `n` | int | — | Non-negative integer |
- **Returns:** float — n! as an iterated product cast to float.
- **Errors:** negative `n` returns `1.0` (loop does not run).

#### `comb(n, k)`
- **Signature:** `comb(n, k)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `n` | int | — | Total items |
  | `k` | int | — | Chosen items |
- **Returns:** int — binomial coefficient C(n, k) via exact integer arithmetic.
- **Errors:** returns `0` for `k < 0` or `k > n`.

#### `perm(n, k)`
- **Signature:** `perm(n, k)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `n` | int | — | Total items |
  | `k` | int | — | Chosen items |
- **Returns:** int — number of permutations n!/(n−k)!.
- **Errors:** none; `k <= 0` returns 1.

#### `expit(x)`
- **Signature:** `expit(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Input |
- **Returns:** float — logistic sigmoid `1/(1+e^(−x))`.

#### `logit(x)`
- **Signature:** `logit(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Probability in (0, 1) |
- **Returns:** float — log-odds `ln(x/(1−x))`.
- **Errors:** returns `nan` for `x <= 0` or `x >= 1`.

#### `softmax(x)`
- **Signature:** `softmax(x)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | list of float | — | Logits |
- **Returns:** list of float — numerically stabilized softmax (max-subtracted).
- **Errors:** none.

#### `xlogy(x, y)`
- **Signature:** `xlogy(x, y)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | float | — | Linear factor |
  | `y` | float | — | Log argument |
- **Returns:** float — `x·ln(y)`, with `0.0` when `x == 0` (even for `y <= 0`).
- **Errors:** returns `nan` via `_log` when `y <= 0` and `x != 0`.

### Namespace: `scipy.interpolate` (`_Interpolate`)

1-D interpolation over sorted sample points.

#### Class `_Interp1d`
- **Constructor:** `interp1d(x, y, kind='linear', fill_value=None, bounds_error=True)` — `kind`, `fill_value`, and `bounds_error` are accepted for signature compatibility but ignored; only linear interpolation is implemented.
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `x` | iterable of float | — | Sample x-coordinates |
  | `y` | iterable of float | — | Sample y-values (must align with `x`) |

##### `__call__(xi)`
- **Signature:** `interp1d_instance(xi)` / `__call__(xi)`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `xi` | float, or list of float | — | Query point(s) |
- **Returns:** float for a scalar query; list of float for a list query. Out-of-range queries clamp to the endpoint values (no exception despite `bounds_error=True` default).
- **Errors:** none.

#### `griddata(points, values, xi, method='linear')`
- **Signature:** `griddata(points, values, xi, method='linear')`
- **Parameters:** | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `points` | list | — | Ignored |
  | `values` | list | — | Ignored |
  | `xi` | list of query points | — | Determines result length |
  | `method` | str | `'linear'` | Ignored |
- **Returns:** list of float — all zeros, one per query point.
- **STUB** — no interpolation is performed.

### Namespace: `scipy.sparse` (`_SparseNamespace`)

Groups `csr_matrix`, `csc_matrix`, `coo_matrix`, `eye`, `diags`, `vstack`,
`hstack` (all documented above) so callers can write `scipy.sparse.csr_matrix(...)`.
`_SparseNamespace` itself has no other public members.

## Example

```python
import scipy

# Descriptive statistics
d = [1.0, 2.0, 3.0, 4.0, 5.0]
print(scipy.stats.mean(d))           # 3.0
print(scipy.stats.describe(d))       # {'count': 5, 'mean': 3.0, 'std': ..., ...}

# Normal distribution
n = scipy.stats.norm(0.0, 1.0)
print(n.pdf(0.0))                    # ~0.3989
samples = n.rvs(8)                   # deterministic Box-Muller samples

# Sparse matrix × dense vector
A = scipy.sparse.csr_matrix(([3.0, 1.0], [0, 1], [0, 1, 2]), shape=(2, 2))
print(A.dot([1.0, 2.0]))             # [3.0, 2.0]  (via _skaccel when available)
print(A.toarray())                   # [[3.0, 0.0], [0.0, 1.0]]

# Interpolation
f = scipy.interpolate.interp1d([0.0, 1.0, 2.0], [0.0, 10.0, 0.0])
print(f(0.5))                        # 5.0

# Module-level math (custom 32-bit implementations)
print(scipy.sqrt(2.0))               # ~1.4142
```
