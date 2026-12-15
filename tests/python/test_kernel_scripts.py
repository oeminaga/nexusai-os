"""
test_kernel_scripts.py - Realistic kernel-use-case scripts
Tests patterns that would actually run on NexusAI OS via the Python CLI:
  - Hardware abstraction pseudo-code
  - ONNX model loading simulation
  - Memory/buffer manipulation
  - System introspection helpers
"""

# ── Simulate an ONNX tensor operation ────────────────────────────────────────
# This mimics what a user would type at a kernel Python prompt to test the NPU.

def tensor_from_bytes(data, shape):
    """Wrap raw bytes into a minimal tensor dict."""
    size = 1
    for d in shape:
        size *= d
    assert len(data) == size, "data/shape mismatch"
    return {"data": list(data), "shape": shape}

def tensor_abs(t):
    """Element-wise abs (simulates abs ONNX op)."""
    return {"data": [abs(x) for x in t["data"]], "shape": t["shape"]}

def tensor_sum(t):
    return sum(t["data"])

# Build a 2×4 tensor with mixed signs
raw = bytes([0xFF, 0x01, 0x7F, 0x80, 0x00, 0x10, 0xFE, 0x40])
t = tensor_from_bytes(raw, [2, 4])
assert t["shape"] == [2, 4]
assert len(t["data"]) == 8

# abs should produce 0..127 for unsigned bytes (no-op)
t_abs = tensor_abs(t)
assert tensor_sum(t_abs) >= 0

# ── Simulate a video frame descriptor ────────────────────────────────────────

class FrameDescriptor:
    def __init__(self, width, height, fmt="RGB24"):
        self.width = width
        self.height = height
        self.fmt = fmt

    @property
    def size(self):
        bpp = {"RGB24": 3, "GRAY8": 1, "YUV420": 2}.get(self.fmt, 3)
        return self.width * self.height * bpp

    def __repr__(self):
        return "Frame({}x{} {})".format(self.width, self.height, self.fmt)

f = FrameDescriptor(640, 480)
assert f.size == 640 * 480 * 3
assert f.fmt == "RGB24"
assert repr(f) == "Frame(640x480 RGB24)"

f2 = FrameDescriptor(320, 240, "GRAY8")
assert f2.size == 320 * 240

# ── Simulate a metrics collector ─────────────────────────────────────────────

class Metrics:
    def __init__(self):
        self._data = {}

    def record(self, key, value):
        if key not in self._data:
            self._data[key] = []
        self._data[key].append(value)

    def mean(self, key):
        vals = self._data[key]
        return sum(vals) / len(vals)

    def count(self, key):
        return len(self._data.get(key, []))

m = Metrics()
for i in range(100):
    m.record("latency_us", i * 10)

assert m.count("latency_us") == 100
assert m.mean("latency_us") == 495.0   # mean of 0,10,...,990

# ── Simulate a GPIO/register write sequence ──────────────────────────────────

reg = {}

def write_reg(addr, val):
    reg[addr] = val & 0xFFFFFFFF

def read_reg(addr, default=0):
    return reg.get(addr, default)

def set_bits(addr, mask):
    write_reg(addr, read_reg(addr) | mask)

def clear_bits(addr, mask):
    write_reg(addr, read_reg(addr) & ~mask)

CTRL_REG = 0x40000000
write_reg(CTRL_REG, 0x00)
set_bits(CTRL_REG, 0b0011)
assert read_reg(CTRL_REG) == 0b0011
clear_bits(CTRL_REG, 0b0001)
assert read_reg(CTRL_REG) == 0b0010

# ── OTA version comparison ────────────────────────────────────────────────────

def parse_version(s):
    return tuple(int(x) for x in s.split("."))

def version_newer(current, candidate):
    return parse_version(candidate) > parse_version(current)

assert parse_version("1.2.3") == (1, 2, 3)
assert version_newer("1.0.0", "1.0.1") == True
assert version_newer("2.0.0", "1.9.9") == False
assert version_newer("1.0.0", "1.0.0") == False

print("PASS: test_kernel_scripts")
