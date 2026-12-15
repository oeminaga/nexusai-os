import onnx


class DType:
    """NPU data-type enumeration matching TensorDataType in the NPU driver.

    Members behave like integers for backward compatibility (comparisons,
    dict keys, passing to FFI) but print as human-readable names.

    Usage:
        >>> DType.INT4
        DType.INT4
        >>> DType.INT8 == 1
        True
        >>> int(DType.FP16)
        3
    """

    __slots__ = ('_value', '_name')

    def __init__(self, value, name):
        self._value = value
        self._name = name

    # ── integer interop ──────────────────────────────────────────────
    def __int__(self):     return self._value
    def __index__(self):   return self._value
    def __hash__(self):    return hash(self._value)
    def __eq__(self, o):   return self._value == (int(o) if isinstance(o, DType) else o)
    def __ne__(self, o):   return not self.__eq__(o)
    def __lt__(self, o):   return self._value <  (int(o) if isinstance(o, DType) else o)
    def __le__(self, o):   return self._value <= (int(o) if isinstance(o, DType) else o)
    def __gt__(self, o):   return self._value >  (int(o) if isinstance(o, DType) else o)
    def __ge__(self, o):   return self._value >= (int(o) if isinstance(o, DType) else o)
    def __repr__(self):    return "DType." + self._name
    def __str__(self):     return self._name.lower()

    # NOTE: no @property decorators — this MicroPython port builds with
    # MICROPY_PY_BUILTINS_PROPERTY=0, so `property` is not a defined name
    # and any @property in the class body fails import with NameError.
    # Read the backing attributes directly (d._value / d._name).

# Enumeration members
DType.INT4  = DType(0, "INT4")
DType.INT8  = DType(1, "INT8")
DType.INT16 = DType(2, "INT16")
DType.FP16  = DType(3, "FP16")

# Module-level aliases for backward compatibility (nn.INT4, nn.INT8, ...)
INT4  = DType.INT4
INT8  = DType.INT8
INT16 = DType.INT16
FP16  = DType.FP16

_DTYPE_NAMES = {INT4: "int4", INT8: "int8", INT16: "int16", FP16: "fp16"}


class Precision:
    """Per-inference precision configuration for INT4/INT8/INT16/FP16 hybrid computing.

    Each field selects the data type for its role:
        input  - activation tensor data type
        weight - model weight data type
        output - output tensor data type

    Usage:
        nn.set_precision(nn.DType.INT8, nn.DType.INT4, nn.DType.INT8)  # W4A8
        nn.set_precision(nn.INT8, nn.INT4, nn.INT8)                    # same
        nn.set_precision(nn.DType.FP16, nn.DType.FP16, nn.DType.FP16) # FP16
    """
    def __init__(self, input=INT8, weight=INT8, output=INT8):
        self.input = input
        self.weight = weight
        self.output = output

    def __repr__(self):
        return "Precision(input={}, weight={}, output={})".format(
            _DTYPE_NAMES.get(self.input, self.input),
            _DTYPE_NAMES.get(self.weight, self.weight),
            _DTYPE_NAMES.get(self.output, self.output))

# Common presets
PRECISION_DEFAULT  = Precision(INT8, INT8, INT8)
PRECISION_W4A8     = Precision(INT8, INT4, INT8)
PRECISION_FP16     = Precision(FP16, FP16, FP16)
PRECISION_A8_ACC16 = Precision(INT8, INT8, INT16)

def precision_caps():
    """Query which data types the NPU hardware supports.

    Returns dict: {"int4": bool, "int8": bool, "int16": bool, "fp16": bool}
    """
    return onnx.precision_caps()

def set_precision(input_dtype=INT8, weight_dtype=INT8, output_dtype=INT8):
    """Set the hybrid precision for subsequent NPU inferences.

    Args:
        input_dtype:  INT4=0, INT8=1, INT16=2, FP16=3
        weight_dtype: same codes
        output_dtype: same codes

    Example:
        nn.set_precision(nn.INT8, nn.INT4, nn.INT8)  # INT4 weights
    """
    if isinstance(input_dtype, Precision):
        p = input_dtype
        onnx.set_precision(p.input, p.weight, p.output)
    else:
        onnx.set_precision(input_dtype, weight_dtype, output_dtype)

def get_precision():
    """Get the current inference precision setting.

    Returns Precision object.
    """
    d = onnx.get_precision()
    return Precision(d["input"], d["weight"], d["output"])

class Model:
    """High level wrapper for ONNX models with hardware acceleration on NexusAI OS."""
    def __init__(self, path, precision=None):
        self.path = path
        self.handle = onnx.load(path)
        self.backend = onnx.backend_name()
        if precision is not None:
            set_precision(precision)

    def run(self, input_data):
        if hasattr(input_data, "tobytes"):
            input_data = input_data.tobytes()
        elif not isinstance(input_data, bytes):
            input_data = bytes(input_data)

        result = onnx.run_handle(self.handle, input_data)
        return result

    def close(self):
        if self.handle is not None:
            onnx.close(self.handle)
            self.handle = None

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc_val, exc_tb):
        self.close()

def npu_stats():
    """Returns dictionary with current NPU hardware statistics."""
    return onnx.npu_stats()

import nxgraph

class NxModel:
    """NXGraph v1 flat-format model (tools/onnx_to_nxgraph.py) with NPU matvec offload.

    Unlike Model (the 16 KiB-capped ONNX runtime), this path carries
    real-size CNN/ViT/MLP models — the same engine as the console's
    `ai nxgraph run`.

    Usage:
        >>> m = nn.NxModel("/models/resnet18.nxgraph")
        >>> m.input_len, m.output_len
        (150528, 1000)
        >>> out = m.run(input_bytes)   # input_len*4 bytes of little-endian f32
        >>> m.last_run
        {'output_len': 4000, 'npu_matvecs': 30234, 'cpu_matvecs': 0}
    """
    def __init__(self, path):
        info = nxgraph.probe(path)
        self.path = path
        self.input_len = info["input_len"]    # f32 element count
        self.output_len = info["output_len"]  # f32 element count
        self.ops = info["ops"]
        self.weights = info["weights"]
        self.last_run = None

    def run(self, input_data):
        """Run one inference. input_data is input_len*4 bytes of LE f32
        (bytes, bytearray, or anything with tobytes()). Returns the output
        tensor as bytes (output_len*4 LE f32)."""
        if hasattr(input_data, "tobytes"):
            input_data = input_data.tobytes()
        elif not isinstance(input_data, (bytes, bytearray)):
            input_data = bytes(input_data)
        if len(input_data) != self.input_len * 4:
            raise ValueError("NxModel: input must be input_len*4 bytes of LE f32")
        out = bytearray(self.output_len * 4)
        self.last_run = nxgraph.run(self.path, input_data, out)
        return bytes(out)

    def close(self):
        pass  # stateless: each run re-parses from the kernel FS

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc_val, exc_tb):
        self.close()
