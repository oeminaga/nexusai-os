# `nn` — high-level ONNX model inference with NPU precision control

- **Source:** `micropython_port/nn.py`
- **Import:** `import nn`
- **Native FFI:** `onnx` (16 KiB-capped ONNX runtime), `nxgraph` (NXGraph v1 models with NPU matvec dispatch)
- **Category:** Scientific & ML

## Overview

`nn` is a thin pure-Python wrapper over the native `onnx` FFI module. It
provides a `Model` class for loading and running ONNX-format models with
hardware (RKNPU) acceleration, plus a per-inference hybrid-precision
configuration (input/weight/output data types, e.g. W4A8) matching the NPU
driver's `TensorDataType` codes. All actual inference is delegated to the
kernel NPU/NXGraph path; this module only shapes the API. Models are loaded
by file path through the kernel filesystem; the precision configuration
applies to subsequent NPU inferences globally, not per-model.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `DType.INT4` | `DType(0, "INT4")` | 4-bit integer data type (value 0) |
| `DType.INT8` | `DType(1, "INT8")` | 8-bit integer data type (value 1) |
| `DType.INT16` | `DType(2, "INT16")` | 16-bit integer data type (value 2) |
| `DType.FP16` | `DType(3, "FP16")` | 16-bit floating-point data type (value 3) |
| `INT4` | `DType.INT4` | Module-level alias for backward compatibility (`nn.INT4`) |
| `INT8` | `DType.INT8` | Module-level alias (`nn.INT8`) |
| `INT16` | `DType.INT16` | Module-level alias (`nn.INT16`) |
| `FP16` | `DType.FP16` | Module-level alias (`nn.FP16`) |
| `PRECISION_DEFAULT` | `Precision(INT8, INT8, INT8)` | All-INT8 preset |
| `PRECISION_W4A8` | `Precision(INT8, INT4, INT8)` | INT8 activations / INT4 weights preset |
| `PRECISION_FP16` | `Precision(FP16, FP16, FP16)` | All-FP16 preset |
| `PRECISION_A8_ACC16` | `Precision(INT8, INT8, INT16)` | INT8 compute with INT16 accumulator preset |

## Functions

### `precision_caps()`

- **Signature:** `precision_caps()`
- **Parameters:** none
- **Returns:** `dict` — `{"int4": bool, "int8": bool, "int16": bool, "fp16": bool}` indicating which data types the NPU hardware supports
- **Errors:** none documented; propagates any exception from the native `onnx` FFI
- Direct FFI bridge: returns `onnx.precision_caps()` unmodified.

### `set_precision(input_dtype=INT8, weight_dtype=INT8, output_dtype=INT8)`

- **Signature:** `set_precision(input_dtype=INT8, weight_dtype=INT8, output_dtype=INT8)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `input_dtype` | `DType` or `Precision` | `INT8` | Activation tensor data type; codes: INT4=0, INT8=1, INT16=2, FP16=3. If a `Precision` object is passed, its three fields are used and the other arguments are ignored |
  | `weight_dtype` | `DType` | `INT8` | Model weight data type; same codes |
  | `output_dtype` | `DType` | `INT8` | Output tensor data type; same codes |

- **Returns:** `None`
- **Errors:** none documented; propagates any exception from the native `onnx` FFI
- Sets the hybrid precision for subsequent NPU inferences; bridges to `onnx.set_precision(...)`. Accepts a `Precision` object as a convenience overload.

### `get_precision()`

- **Signature:** `get_precision()`
- **Parameters:** none
- **Returns:** `Precision` — the current inference precision setting
- **Errors:** none documented; propagates any exception from the native `onnx` FFI
- Bridges to `onnx.get_precision()`, which returns a dict with `input`/`weight`/`output` keys that is re-wrapped into a `Precision`.

### `npu_stats()`

- **Signature:** `npu_stats()`
- **Parameters:** none
- **Returns:** `dict` — current NPU hardware statistics (contents defined by the native `onnx` FFI)
- **Errors:** none documented; propagates any exception from the native `onnx` FFI
- Direct FFI bridge: returns `onnx.npu_stats()` unmodified.

## Classes

### `DType`

NPU data-type enumeration matching `TensorDataType` in the NPU driver.
Members behave like integers for backward compatibility (comparisons, dict
keys, passing to FFI) but print as human-readable names.

Constructor: `DType(value, name)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `value` | `int` | — | Numeric code (INT4=0, INT8=1, INT16=2, FP16=3) |
| `name` | `str` | — | Upper-case type name, e.g. `"INT8"` |

Members are created at module level (`DType.INT4` … `DType.FP16`); users
normally do not construct `DType` instances directly.

Public members:

- `__int__()` — returns the numeric value.
- `__index__()` — returns the numeric value (enables use as index).
- `__hash__()` — hashes as the numeric value (usable as dict key).
- `__eq__(o)`, `__ne__(o)`, `__lt__(o)`, `__le__(o)`, `__gt__(o)`, `__ge__(o)` — integer-style comparisons; accepts another `DType` or a plain `int`.
- `__repr__()` — returns `"DType." + name`, e.g. `DType.INT4`.
- `__str__()` — returns the lower-case name, e.g. `int4`.
- `value` / `name` — **removed 2026-10-22**: this MicroPython port builds
  with `MICROPY_PY_BUILTINS_PROPERTY=0`, so the `@property` decorators made
  `import nn` fail on device with `NameError`. Read the backing `_value` /
  `_name` attributes instead (or `int(d)` / `str(d)`).

Errors: comparison operators attempt `int(o)` on non-`DType` operands, which
raises `TypeError` for non-numeric types.

### `Precision`

Per-inference precision configuration for INT4/INT8/INT16/FP16 hybrid
computing. Each field selects the data type for its role: `input`
(activations), `weight` (model weights), `output` (outputs).

Constructor: `Precision(input=INT8, weight=INT8, output=INT8)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `input` | `DType` | `INT8` | Activation tensor data type |
| `weight` | `DType` | `INT8` | Model weight data type |
| `output` | `DType` | `INT8` | Output tensor data type |

Public members:

- `__repr__()` — returns e.g. `Precision(input=int8, weight=int4, output=int8)`.

Errors: none. `__init__` stores the values without validation; invalid codes
surface later at the FFI layer when precision is applied.

### `Model`

High-level wrapper for ONNX models with hardware acceleration on NexusAI OS.

Constructor: `Model(path, precision=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `path` | `str` | — | Filesystem path of the ONNX model, passed to `onnx.load()` |
| `precision` | `Precision` | `None` | If given, applied via `set_precision()` after loading |

Public members:

- `run(input_data)` — run inference. `input_data` may be a bytes-like object,
  a buffer supporting `tobytes()` (e.g. an `array`), or any object accepted by
  `bytes()`. Bridges to `onnx.run_handle(self.handle, input_data)` and
  returns its result (backend-defined).
- `close()` — releases the native model handle via `onnx.close()` and sets
  `self.handle` to `None`. Safe to call once; a second call is a no-op
  because of the `None` guard.
- `__enter__()` — returns `self`; supports `with nn.Model(...) as m:`.
- `__exit__(exc_type, exc_val, exc_tb)` — calls `self.close()`; exceptions
  are not suppressed.

Errors: `__init__` propagates exceptions from `onnx.load()` (e.g. file not
found or unsupported model); `run()` propagates native inference errors.
Instance attributes: `path` (str), `handle` (native model handle or `None`
after `close()`), `backend` (str, from `onnx.backend_name()`).

### `NxModel`

Wrapper for NXGraph v1 flat-format models (compiled by
`tools/onnx_to_nxgraph.py`) with NPU matvec offload — bridges to the native
`nxgraph` module, the same engine as the console's `ai nxgraph run`. Unlike
`Model` (16 KiB model cap), this path carries real-size CNN/ViT/MLP models.

Constructor: `NxModel(path)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `path` | `str` | — | Filesystem path of the `.nxgraph` model, passed to `nxgraph.probe()` |

Public members:

- `run(input_data)` — run one inference. `input_data` must be exactly
  `input_len * 4` bytes of little-endian f32 (bytes, bytearray, or an object
  with `tobytes()`); raises `ValueError` on length mismatch. Returns the
  output tensor as `bytes` (`output_len * 4` bytes of little-endian f32) and
  stores the run statistics dict (`output_len` in bytes, `npu_matvecs`,
  `cpu_matvecs`) in `last_run`.
- `close()` — no-op (the binding is stateless; each run re-parses from the
  kernel filesystem). Present so `NxModel` is interchangeable with `Model`
  in `with` blocks.
- `__enter__()` / `__exit__(...)` — context-manager support.

Instance attributes: `path` (str), `input_len` / `output_len` (f32 element
counts), `ops`, `weights` (record counts), `last_run` (dict or `None`).

Errors: `__init__` raises `RuntimeError` if the file is missing or not an
NXG1 v1 model; `run()` raises `ValueError` on input-length mismatch and
`RuntimeError` on execution failure.

Models (2026-11-15): any `.nxgraph` the compiler emits, including real
Vision Transformers (pathology tile encoders such as GigaPath-Flash, Phikon,
Lunit ViT-S) and dense-output decoders (GigaTIME-Flash: 23 virtual-mIF maps
of 256×256). Export and compile them on a host with
`tools/pathology_export.py` and `tools/onnx_to_nxgraph.py`, then copy the
`.nxgraph` to the device. A run stays in one numeric family: a matvec the NPU
declines is computed with the same int8 arithmetic on the CPU, never mixed
with float.

Limits: there is no preprocessing helper — pass the tensor the model expects
(e.g. `1×3×224×224`, resized, centre-cropped and mean/std-normalised, as
little-endian f32 bytes). Every `run()` re-reads and re-parses the model file
and re-stages its NPU weights, so large models are slow per call, and a model
must fit in memory twice (file bytes + decoded weights) — the 1.1 GB
ViT-giant GigaPath does not fit this path yet. The device MicroPython has no
`math` module (`MICROPY_PY_MATH` is 0); `struct` is available for packing.

```python
import nn, struct
m = nn.NxModel('/var/models/gigapath_flash.nxgraph')   # input_len 150528
x = open('/var/tiles/tile0.f32le', 'rb').read()          # preprocessed tile
emb = struct.unpack('<%df' % m.output_len, m.run(x))     # 384 floats
```

Tested end to end under QEMU by `make test-nxgraph-python` (the `seg_tiny`
decoder fixture against its onnxruntime golden).

## Example

```python
import nn

# Check what the NPU supports, then configure W4A8 (INT4 weights).
caps = nn.precision_caps()
nn.set_precision(nn.PRECISION_W4A8)
# Equivalent explicit form:
# nn.set_precision(nn.INT8, nn.INT4, nn.INT8)

with nn.Model("/models/mlp_tiny.nxgraph", precision=nn.PRECISION_W4A8) as m:
    out = m.run(input_bytes)
print(nn.npu_stats())
```

### NXGraph model (real-size CNN/ViT/MLP)

```python
import nn

m = nn.NxModel("/models/resnet18.nxgraph")
# No struct module in this MicroPython port (MICROPY_PY_STRUCT = 0); inputs
# arrive as bytes from a camera/net/capture module or are constructed in
# code.  Zeros are valid input for a smoke run.
out = m.run(bytes(m.input_len * 4))  # bytes: output_len * 4 LE f32
print(m.last_run)                    # npu_matvecs > 0 means NPU dispatch
```
