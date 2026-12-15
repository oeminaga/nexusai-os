# `numpy` — lightweight 1-D and 2-D float32 array math with optional NEON acceleration

- **Source:** `micropython_port/numpy.py`
- **Import:** `import numpy`
- **Native FFI:** `_npaccel` (optional — Rust/NEON hardware accelerator, auto-detected at import; silently absent on the Unix test host) and `onnx` (optional — kernel ONNX inference bridge, only present in the NexusAI OS kernel build)
- **Category:** Scientific & ML

## Overview

A from-scratch, pure-Python subset of NumPy for the MicroPython VM, targeting
`MICROPY_FLOAT_IMPL_FLOAT` (32-bit floats) and `MICROPY_LONGINT_IMPL_NONE`.
It provides an `ndarray` type (one or two dimensions) with element-wise arithmetic, reductions,
`dot`, reshape/flatten, IEEE 754 float32 byte serialization, and a set of
ufunc-style math helpers (exp/log/sqrt/trig/activations). When the kernel
native module `_npaccel` is importable, all accelerated paths
(element-wise ops, reductions, dot, activations, clip, sqrt) dispatch raw
float32 byte buffers to a Rust back-end that benefits from compiler
auto-vectorization (NEON on AArch64); every accelerated path falls back
transparently to pure Python when `_npaccel` is absent. A second optional
bridge exposes the kernel ONNX inference engine (`load_onnx` / `run_onnx` /
`run_onnx_handle` / `close_onnx` / `clear_onnx`); these raise `ImportError`
off-device.

## Two-dimensional arrays

`np.array([[1, 2, 3], [4, 5, 6]])` makes a 2-D array (a list of rows, of
tuples, or of 1-D arrays; rows of unequal length raise `ValueError`).
`np.zeros((2, 3))`, `np.ones`, `np.full`, `np.eye` and `reshape(2, 3)` also
give 2-D arrays. On a 2-D array:

- `a.shape` is `(rows, cols)`, `len(a)` is the row count, `a.size` the element count.
- `a[i]` is row `i` as a 1-D array, `a[i, j]` one element, `a[:, j]` a column, `a[i, 1:]` part of a row, `a[1:3]` a 2-D array of rows. Iterating yields the rows.
- `a[i, j] = v` sets an element and `a[i] = [..]` a row.
- `a.tolist()` is a list of row lists; `a.transpose()` swaps rows and columns.
- Arithmetic and comparisons with a number or a same-shape array keep the shape.
- `sum`, `mean`, `min`, `max` take `axis=0` (one value per column) or `axis=1` (one per row), as methods and as `np.sum(a, axis=0)`. Without `axis` they cover every element.
- `a.dot(v)` with a 1-D `v` is the matrix-vector product; with a 2-D array, the matrix product.

Not there: more than two dimensions, broadcasting between different shapes,
boolean-mask and list indexing, the `.T` attribute (use `transpose()`), and
`axis` on functions other than the four above. The module-level math helpers
(`np.sqrt`, `np.exp`, ...) return a 1-D array of the same elements; give it
its shape back with `reshape`. Storage is one flat list of floats in row
order, which is what `tobytes()` writes.

Other differences from CPython NumPy: `dtype` is stored but
not enforced numerically (everything is held as float), and comparison
ops yield float `1.0`/`0.0` arrays with `dtype='bool'` rather than boolean
arrays. Math helpers (`_sqrt`, `_exp1`, `_log1`, `_sin1`) are software
iterative approximations, not libm calls.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `float32` | `'float32'` (str) | dtype label; also the default dtype |
| `float64` | `'float64'` (str) | dtype label (stored only, no 64-bit storage) |
| `int32` | `'int32'` (str) | dtype label |
| `int64` | `'int64'` (str) | dtype label |
| `uint8` | `'uint8'` (str) | dtype label |
| `bool_` | `'bool'` (str) | dtype label used for comparison results |
| `pi` | `3.141592653589793` | π |
| `e` | `2.718281828459045` | Euler's number |
| `inf` | `float('inf')` | Positive infinity |
| `nan` | `float('nan')` | Not-a-Number |

## Functions

### `array(data, dtype=None)`
- **Signature:** `array(data, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `data` | iterable or scalar | — | Elements; a scalar (non-iterable) is wrapped into a 1-element array |
  | `dtype` | str | `'float32'` | Stored dtype label |
- **Returns:** `ndarray` — 1-D array of `float(data)` elements
- **Errors:** none (elements coerced via `float()`)

### `zeros(shape, dtype=None)`
- **Signature:** `zeros(shape, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shape` | int or tuple | — | Length; for a tuple only `shape[0]` is used |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` of `0.0` values
- **Errors:** none

### `ones(shape, dtype=None)`
- **Signature:** `ones(shape, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shape` | int or tuple | — | Length; for a tuple only `shape[0]` is used |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` of `1.0` values
- **Errors:** none

### `full(shape, fill_value, dtype=None)`
- **Signature:** `full(shape, fill_value, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shape` | int or tuple | — | Length; for a tuple only `shape[0]` is used |
  | `fill_value` | number | — | Value replicated into every element |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` filled with `fill_value`
- **Errors:** none

### `zeros_like(a, dtype=None)`
- **Signature:** `zeros_like(a, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Template array (length and, by default, dtype are copied) |
  | `dtype` | str | `a.dtype` | dtype label override |
- **Returns:** `ndarray` of `0.0` values, same length as `a`
- **Errors:** none

### `ones_like(a, dtype=None)`
- **Signature:** `ones_like(a, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Template array (length and, by default, dtype are copied) |
  | `dtype` | str | `a.dtype` | dtype label override |
- **Returns:** `ndarray` of `1.0` values, same length as `a`
- **Errors:** none

### `arange(start, stop=None, step=1, dtype=None)`
- **Signature:** `arange(start, stop=None, step=1, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `start` | number | — | Start value; if `stop` is `None`, treated as `stop` with start 0 |
  | `stop` | number or None | `None` | Exclusive end |
  | `step` | number | `1` | Step; negative steps count down (`while step < 0 and v > stop`) |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` of float values from `start` toward `stop` by `step`
- **Errors:** none

### `linspace(start, stop, num=50, dtype=None)`
- **Signature:** `linspace(start, stop, num=50, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `start` | number | — | First value (inclusive) |
  | `stop` | number | — | Last value (inclusive when `num > 1`) |
  | `num` | int | `50` | Number of samples; `<= 0` gives an empty array, `1` gives `[start]` |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` of `num` evenly spaced floats
- **Errors:** none

### `eye(n, dtype=None)`
- **Signature:** `eye(n, dtype=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | — | Matrix side length |
  | `dtype` | str | `'float32'` | dtype label |
- **Returns:** `ndarray` of `n*n` elements with `1.0` on the diagonal (`shape` set to `(n, n)`, `ndim` 2; storage is still flat 1-D)
- **Errors:** none

### `sum(a, axis=None)`
- **Signature:** `sum(a, axis=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input; plain iterables use builtin `sum` |
  | `axis` | int or None | `None` | `0` or `1` on a 2-D array; otherwise every element |
- **Returns:** float, or a 1-D `ndarray` with `axis` — sum of elements
- **Errors:** none
- Note: forwards to `ndarray.sum()` (accelerated when `_npaccel` present).

### `mean(a, axis=None)`
- **Signature:** `mean(a, axis=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input |
  | `axis` | — | `None` | Accepted but ignored |
- **Returns:** float — arithmetic mean; empty iterable returns `0.0`
- **Errors:** none

### `std(a, ddof=0)`
- **Signature:** `std(a, ddof=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Input (non-ndarray input returns `0.0`) |
  | `ddof` | int | `0` | Delta degrees of freedom; divisor is `n - ddof` (clamped to ≥ 1) |
- **Returns:** float — population/sample standard deviation; `0.0` if `n < 2`
- **Errors:** none

### `var(a, ddof=0)`
- **Signature:** `var(a, ddof=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Input (non-ndarray input returns `0.0`) |
  | `ddof` | int | `0` | Delta degrees of freedom; divisor is `n - ddof` (clamped to ≥ 1) |
- **Returns:** float — variance; `0.0` if `n < 2`
- **Errors:** none

### `min(a, axis=None)`
- **Signature:** `min(a, axis=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input |
  | `axis` | — | `None` | Accepted but ignored |
- **Returns:** float — smallest element
- **Errors:** none

### `max(a, axis=None)`
- **Signature:** `max(a, axis=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input |
  | `axis` | — | `None` | Accepted but ignored |
- **Returns:** float — largest element
- **Errors:** none

### `abs(a)`
- **Signature:** `abs(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` (element-wise abs) or float — mirrors `ndarray.abs()`; the ndarray path is `_npaccel`-accelerated
- **Errors:** none

### `argmax(a)`
- **Signature:** `argmax(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Input (non-ndarray input returns `0`) |
- **Returns:** int — index of the maximum (first occurrence wins on ties)
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `argmin(a)`
- **Signature:** `argmin(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray | — | Input (non-ndarray input returns `0`) |
- **Returns:** int — index of the minimum (first occurrence wins on ties)
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `dot(a, b)`
- **Signature:** `dot(a, b)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Left vector |
  | `b` | ndarray or iterable | — | Right vector |
- **Returns:** float — inner product `Σ a[i]*b[i]`; zips to the shorter input
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel (operates on raw float32 buffers).

### `concatenate(arrays, axis=0)`
- **Signature:** `concatenate(arrays, axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `arrays` | list of ndarray | — | Arrays to join; dtype of the first is kept |
  | `axis` | int | `0` | Accepted but ignored (1-D only) |
- **Returns:** `ndarray` — concatenation of all element lists
- **Errors:** none

### `stack(arrays, axis=0)`
- **Signature:** `stack(arrays, axis=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `arrays` | list of ndarray | — | Arrays to join |
  | `axis` | int | `0` | Accepted but ignored |
- **Returns:** `ndarray` — **partial implementation**: alias of `concatenate`; no new axis is created
- **Errors:** none

### `where(cond, x, y)`
- **Signature:** `where(cond, x, y)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `cond` | ndarray or truthy value | — | Per-element condition (nonzero element = true) |
  | `x` | ndarray or scalar | — | Value picked where condition is true; scalars are broadcast to `cond.size` |
  | `y` | ndarray or scalar | — | Value picked where condition is false; scalars are broadcast |
- **Returns:** `ndarray` of selected elements if `cond` is an ndarray, else the scalar `x` or `y`
- **Errors:** none

### `clip(a, lo, hi)`
- **Signature:** `clip(a, lo, hi)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
  | `lo` | number | — | Lower bound |
  | `hi` | number | — | Upper bound |
- **Returns:** `ndarray` (clipped element-wise) or float for scalar input; the ndarray path is `_npaccel`-accelerated
- **Errors:** none

### `sqrt(a)`
- **Signature:** `sqrt(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — square root; the ndarray path uses `_npaccel` op `_ACT_SQRT` on-kernel, else the iterative `_sqrt` helper
- **Errors:** none
- Note: the software helper returns `0.0` for `x <= 0` (no exception for negatives).

### `relu(a)`
- **Signature:** `relu(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` (element-wise `max(0, x)`) or float for scalar input
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `sigmoid(a)`
- **Signature:** `sigmoid(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — `1/(1+exp(-x))`
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `tanh(a)`
- **Signature:** `tanh(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — hyperbolic tangent
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `softmax(a)`
- **Signature:** `softmax(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input logits |
- **Returns:** `ndarray` — numerically stable softmax (max-subtracted); if the sum of exponentials is 0 the unnormalized exponentials are returned
- **Errors:** none
- Note: `_npaccel`-accelerated on-kernel.

### `square(a)`
- **Signature:** `square(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or number — element-wise `x*x`
- **Errors:** none
- Note: not `_npaccel`-accelerated (pure Python).

### `exp(a)`
- **Signature:** `exp(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — exponential via the Taylor-series helper `_exp1` (saturates to `1e38` for `x > 88`, returns `0.0` for `x < -88`)
- **Errors:** none

### `log(a)`
- **Signature:** `log(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — natural log via the iterative helper `_log1`; `x <= 0` yields `nan`
- **Errors:** none

### `log2(a)`
- **Signature:** `log2(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — base-2 log (`_log1(x) / ln 2`)
- **Errors:** none

### `log10(a)`
- **Signature:** `log10(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` or float — base-10 log (`_log1(x) / ln 10`)
- **Errors:** none

### `sin(a)`
- **Signature:** `sin(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input radians |
- **Returns:** `ndarray` or float — sine via the Taylor-series helper `_sin1` (argument reduced to [-π, π] by repeated ±2π subtraction)
- **Errors:** none

### `cos(a)`
- **Signature:** `cos(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input radians |
- **Returns:** `ndarray` or float — cosine, computed as `_sin1(x + π/2)`
- **Errors:** none

### `cumsum(a)`
- **Signature:** `cumsum(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input |
- **Returns:** `ndarray` — cumulative sums
- **Errors:** none

### `sort(a, axis=-1)`
- **Signature:** `sort(a, axis=-1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or list | — | Input |
  | `axis` | int | `-1` | Accepted but ignored (flat sort of all elements) |
- **Returns:** `ndarray` — ascending sorted copy
- **Errors:** none

### `unique(a)`
- **Signature:** `unique(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or iterable | — | Input |
- **Returns:** `ndarray` — sorted distinct elements (O(n²) membership scan, no `set` on MicroPython)
- **Errors:** none

### `round(a, decimals=0)`
- **Signature:** `round(a, decimals=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
  | `decimals` | int | `0` | Digits after the decimal point |
- **Returns:** `ndarray` or float — **partial implementation**: rounds via `int(x * 10**decimals + 0.5)`, so it always rounds half-up toward positive infinity (incorrect for negative halves), unlike CPython banker's rounding
- **Errors:** none

### `isnan(a)`
- **Signature:** `isnan(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` (dtype `bool_`, values `1.0`/`0.0`) or bool — NaN test via `x != x`
- **Errors:** none

### `isinf(a)`
- **Signature:** `isinf(a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `a` | ndarray or number | — | Input |
- **Returns:** `ndarray` (dtype `bool_`, values `1.0`/`0.0`) or bool — infinity test (`abs(x) == inf`)
- **Errors:** none

### `frombuffer(data, dtype=None, count=-1)`
- **Signature:** `frombuffer(data, dtype=None, count=-1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `data` | bytes | — | IEEE 754 little-endian float32 buffer, 4 bytes per element |
  | `dtype` | str | `'float32'` | dtype label |
  | `count` | int | `-1` | Max elements to read; `<= 0` reads all of `data` |
- **Returns:** `ndarray` — decoded 1-D array
- **Errors:** none (trailing partial 4-byte tail is ignored)
- Note: this is the inverse of `ndarray.tobytes()` and the wire format for `_npaccel` and `onnx.run()`.

### `load_onnx(path)`
- **Signature:** `load_onnx(path)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | str | — | Model file to load into the kernel ONNX cache |
- **Returns:** int — model cache handle (0–3)
- **Errors:** `ImportError('onnx module not available in this environment')` when the `onnx` kernel module is absent (off-device)
- Note: FFI bridge to the kernel ONNX engine; call once and reuse the handle with `run_onnx_handle()` to avoid repeated disk reads.

### `run_onnx(path, arr)`
- **Signature:** `run_onnx(path, arr)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `path` | str | — | Model file path |
  | `arr` | ndarray or bytes | — | Input tensor; ndarrays are converted via `tobytes()` |
- **Returns:** dict — same shape as `onnx.run()`: `{backend, output_len}`
- **Errors:** `ImportError` if the `onnx` module is unavailable

### `run_onnx_handle(handle, arr)`
- **Signature:** `run_onnx_handle(handle, arr)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `handle` | int | — | Handle from `load_onnx()` |
  | `arr` | ndarray or bytes | — | Input tensor; ndarrays are converted via `tobytes()` |
- **Returns:** dict — `{backend, output_len}`
- **Errors:** `ImportError` if the `onnx` module is unavailable

### `close_onnx(handle)`
- **Signature:** `close_onnx(handle)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `handle` | int | — | Cache slot to release |
- **Returns:** none
- **Errors:** `ImportError` if the `onnx` module is unavailable

### `clear_onnx()`
- **Signature:** `clear_onnx()`
- **Parameters:** none
- **Returns:** int — number of cache slots freed
- **Errors:** `ImportError` if the `onnx` module is unavailable

## Classes

### `ndarray(data, dtype=None)`

Float array of one or two dimensions. Storage is a flat Python list of floats (`self._d`) in row order;
`shape` is `(n,)` or `(rows, cols)`, `ndim` is 1 or 2, `size` is the element count. See *Two-dimensional arrays* above.

- **Constructor:** `ndarray(data, dtype=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `data` | iterable or scalar | — | Elements coerced via `float()`; a non-iterable scalar becomes a 1-element array |
  | `dtype` | str | `'float32'` | Stored dtype label (not numerically enforced) |
- **Errors:** none
- **Operators:** `+ - * /` (with ndarray or broadcast scalar, both directions), `**` (pow, pure Python), unary `- + abs()`, and comparisons `== < <= > >=` which return float `1.0`/`0.0` arrays with `dtype='bool'`. `len()`, indexing, iteration, assignment (`self._d[i] = float(v)`), and truthiness (non-empty) are supported. `repr` renders as `array([...], dtype=float32)`.

#### `sum()`
- **Signature:** `sum()`
- **Parameters:** none
- **Returns:** float — sum of elements; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `mean()`
- **Signature:** `mean()`
- **Parameters:** none
- **Returns:** float — arithmetic mean; empty array returns `0.0`; `_npaccel`-accelerated
- **Errors:** none

#### `min()`
- **Signature:** `min()`
- **Parameters:** none
- **Returns:** float — smallest element; `_npaccel`-accelerated
- **Errors:** none

#### `max()`
- **Signature:** `max()`
- **Parameters:** none
- **Returns:** float — largest element; `_npaccel`-accelerated
- **Errors:** none

#### `argmax()`
- **Signature:** `argmax()`
- **Parameters:** none
- **Returns:** int — index of maximum (first occurrence wins); `_npaccel`-accelerated
- **Errors:** none

#### `argmin()`
- **Signature:** `argmin()`
- **Parameters:** none
- **Returns:** int — index of minimum (first occurrence wins); `_npaccel`-accelerated
- **Errors:** none

#### `std(ddof=0)`
- **Signature:** `std(ddof=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ddof` | int | `0` | Delta degrees of freedom; divisor `n - ddof` clamped to ≥ 1 |
- **Returns:** float — standard deviation via the software `_sqrt` helper; `0.0` if `n < 2`
- **Errors:** none
- Note: not `_npaccel`-accelerated (pure Python).

#### `var(ddof=0)`
- **Signature:** `var(ddof=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ddof` | int | `0` | Delta degrees of freedom; divisor `n - ddof` clamped to ≥ 1 |
- **Returns:** float — variance; `0.0` if `n < 2`
- **Errors:** none

#### `dot(other)`
- **Signature:** `dot(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | ndarray | — | Right-hand vector |
- **Returns:** float — inner product; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `cumsum()`
- **Signature:** `cumsum()`
- **Parameters:** none
- **Returns:** `ndarray` — cumulative sums
- **Errors:** none

#### `reshape(*shape)`
- **Signature:** `reshape(*shape)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shape` | ints, or a single tuple | — | New shape label |
- **Returns:** `ndarray` — a copy with relabeled `shape`/`ndim`
- **Errors:** none
- Note: the element count must match; one dimension may be `-1`. A two-value shape gives a 2-D array with row and `[i, j]` indexing.

#### `flatten()`
- **Signature:** `flatten()`
- **Parameters:** none
- **Returns:** `ndarray` — flat copy (same as `copy()` here, since storage is always flat)
- **Errors:** none

#### `ravel()`
- **Signature:** `ravel()`
- **Parameters:** none
- **Returns:** `ndarray` — alias of `flatten()`
- **Errors:** none

#### `copy()`
- **Signature:** `copy()`
- **Parameters:** none
- **Returns:** `ndarray` — shallow copy of the element list
- **Errors:** none

#### `tolist()`
- **Signature:** `tolist()`
- **Parameters:** none
- **Returns:** list — the underlying element list
- **Errors:** none

#### `clip(lo, hi)`
- **Signature:** `clip(lo, hi)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `lo` | number | — | Lower bound |
  | `hi` | number | — | Upper bound |
- **Returns:** `ndarray` — element-wise `max(lo, min(hi, x))`; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `astype(dtype)`
- **Signature:** `astype(dtype)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `dtype` | str | — | Target dtype label |
- **Returns:** `ndarray` — for `int32`/`int64`/`'int'` elements are truncated via `int()`; any other dtype only relabels (values stay float)
- **Errors:** none
- Note: **partial implementation** — no other dtype conversions exist.

#### `round(decimals=0)`
- **Signature:** `round(decimals=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `decimals` | int | `0` | Digits after the decimal point |
- **Returns:** `ndarray` — **partial implementation**: half-up rounding via `int(x * 10**decimals + 0.5)` (wrong for negative halves)
- **Errors:** none

#### `abs()`
- **Signature:** `abs()`
- **Parameters:** none
- **Returns:** `ndarray` — element-wise absolute value; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `relu()`
- **Signature:** `relu()`
- **Parameters:** none
- **Returns:** `ndarray` — element-wise `max(0, x)`; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `sigmoid()`
- **Signature:** `sigmoid()`
- **Parameters:** none
- **Returns:** `ndarray` — `1/(1+exp(-x))`; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `tanh()`
- **Signature:** `tanh()`
- **Parameters:** none
- **Returns:** `ndarray` — hyperbolic tangent; `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `softmax()`
- **Signature:** `softmax()`
- **Parameters:** none
- **Returns:** `ndarray` — numerically stable softmax (max-subtracted); `_npaccel`-accelerated on-kernel
- **Errors:** none

#### `all()`
- **Signature:** `all()`
- **Parameters:** none
- **Returns:** bool — `True` iff every element is truthy
- **Errors:** none

#### `any()`
- **Signature:** `any()`
- **Parameters:** none
- **Returns:** bool — `True` iff any element is truthy
- **Errors:** none

#### `tobytes()`
- **Signature:** `tobytes()`
- **Parameters:** none
- **Returns:** bytes — IEEE 754 little-endian float32 serialization, 4 bytes per element
- **Errors:** none
- Note: this is the wire format for `_npaccel` and `onnx.run()`; NaN, ±inf, ±0, normal, and subnormal/underflow-to-zero ranges are handled by the software packer.

## Example

```python
import numpy as np

# build and transform (accelerated via _npaccel when running on-kernel)
a = np.arange(0, 4)            # array([0.0, 1.0, 2.0, 3.0], dtype=float32)
b = np.ones(4)
c = (a + b).relu()             # array([1.0, 2.0, 3.0, 4.0], dtype=float32)
print(c.mean())                # 2.5
print(c.argmax())              # 3

# serialize to the float32 wire format shared with onnx.run()
raw = c.tobytes()
c2 = np.frombuffer(raw)
print(c2.tolist())             # [1.0, 2.0, 3.0, 4.0]

# kernel ONNX bridge (raises ImportError off-device)
h = np.load_onnx('/models/mlp.nxgraph')
out = np.run_onnx_handle(h, c)
print(out)                     # {'backend': ..., 'output_len': ...}
np.clear_onnx()
```
