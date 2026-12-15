"""
test_numpy.py - NexusAI OS numpy module tests
Uses the same numpy.py embedded in the kernel port.
"""
import numpy as np

# ── Module constants ──────────────────────────────────────────────────────────
assert abs(np.pi - 3.14159265) < 1e-5
assert abs(np.e  - 2.71828182) < 1e-5
assert np.inf > 1e38
assert np.nan != np.nan           # NaN != NaN by definition

# ── Array creation ────────────────────────────────────────────────────────────
a = np.array([1, 2, 3, 4, 5])
assert len(a) == 5
assert a.size == 5
assert a.shape == (5,)
assert a.ndim == 1
assert a[0] == 1.0
assert a[-1] == 5.0

# zeros / ones / full
z = np.zeros(4)
assert len(z) == 4
assert all(x == 0.0 for x in z)

o = np.ones(3)
assert all(x == 1.0 for x in o)

f = np.full(3, 7.0)
assert all(x == 7.0 for x in f)

# zeros_like / ones_like
assert len(np.zeros_like(a)) == 5
assert len(np.ones_like(a))  == 5

# arange
r = np.arange(5)
assert list(r) == [0.0, 1.0, 2.0, 3.0, 4.0]

r2 = np.arange(1, 6)
assert list(r2) == [1.0, 2.0, 3.0, 4.0, 5.0]

r3 = np.arange(0, 1, 0.25)
assert len(r3) == 4

# linspace
ls = np.linspace(0, 1, 5)
assert len(ls) == 5
assert ls[0] == 0.0
assert abs(ls[-1] - 1.0) < 1e-5

# eye
e3 = np.eye(3)
assert e3[0].tolist() == [1.0, 0.0, 0.0]   # a row, as in numpy (2026-12-13)
assert e3[0, 0] == 1.0 and e3[1][1] == 1.0 and e3[0][1] == 0.0
assert e3.shape == (3, 3)

# ── Element-wise arithmetic ───────────────────────────────────────────────────
x = np.array([1, 2, 3])
y = np.array([4, 5, 6])

assert list(x + y) == [5.0, 7.0, 9.0]
assert list(x - y) == [-3.0, -3.0, -3.0]
assert list(x * y) == [4.0, 10.0, 18.0]
assert list(y / x) == [4.0, 2.5, 2.0]
assert list(x + 10) == [11.0, 12.0, 13.0]
assert list(10 - x) == [9.0, 8.0, 7.0]
assert list(x * 2)  == [2.0, 4.0, 6.0]
assert list(-x)     == [-1.0, -2.0, -3.0]
assert list(x ** 2) == [1.0, 4.0, 9.0]

# ── Reductions ───────────────────────────────────────────────────────────────
a = np.array([2, 4, 4, 4, 5, 5, 7, 9])
assert a.sum()  == 40.0
assert a.mean() == 5.0
assert a.min()  == 2.0
assert a.max()  == 9.0
assert abs(a.std() - 2.0) < 0.01    # population std

# module-level wrappers
assert np.sum(a)  == 40.0
assert np.mean(a) == 5.0
assert np.min(a)  == 2.0
assert np.max(a)  == 9.0

# ── argmax / argmin ───────────────────────────────────────────────────────────
a = np.array([3, 1, 4, 1, 5, 9, 2, 6])
assert a.argmax() == 5    # index of 9
assert a.argmin() == 1    # index of first 1

# ── dot product ───────────────────────────────────────────────────────────────
u = np.array([1, 2, 3])
v = np.array([4, 5, 6])
assert np.dot(u, v) == 32.0
assert u.dot(v)      == 32.0

# ── concatenate / stack ───────────────────────────────────────────────────────
c = np.concatenate([np.array([1, 2]), np.array([3, 4])])
assert list(c) == [1.0, 2.0, 3.0, 4.0]

# ── reshape / flatten / copy ──────────────────────────────────────────────────
a = np.arange(6)
b = a.reshape(2, 3)
assert b.shape == (2, 3)
assert b.ndim  == 2

flat = b.flatten()
assert list(flat) == [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]

cp = a.copy()
cp[0] = 999.0
assert a[0] == 0.0    # original unchanged

# ── clip ─────────────────────────────────────────────────────────────────────
a = np.array([-2, -1, 0, 1, 2])
c = a.clip(-1, 1)
assert list(c) == [-1.0, -1.0, 0.0, 1.0, 1.0]

# ── where ─────────────────────────────────────────────────────────────────────
a = np.array([1, -1, 2, -2, 3])
b = np.where(a > 0, a, np.zeros(5))
assert list(b) == [1.0, 0.0, 2.0, 0.0, 3.0]

# ── sort / unique ─────────────────────────────────────────────────────────────
a = np.array([3, 1, 4, 1, 5, 9, 2, 6])
s = np.sort(a)
assert list(s) == [1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 9.0]

u = np.unique(a)
for v in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 9.0]:
    assert v in list(u)

# ── cumsum ────────────────────────────────────────────────────────────────────
a = np.array([1, 2, 3, 4])
cs = a.cumsum()
assert list(cs) == [1.0, 3.0, 6.0, 10.0]

# ── math functions ────────────────────────────────────────────────────────────
assert abs(np.sqrt(4.0) - 2.0) < 1e-5
assert abs(np.sqrt(9.0) - 3.0) < 1e-5
assert abs(np.sqrt(np.array([4.0]))[0] - 2.0) < 1e-5

assert abs(np.exp(0.0) - 1.0)  < 1e-5
assert abs(np.exp(1.0) - np.e) < 1e-4

assert abs(np.log(1.0))        < 1e-5
assert abs(np.log(np.e) - 1.0) < 1e-4

assert abs(np.log2(8.0)  - 3.0) < 0.01
assert abs(np.log10(100.0) - 2.0) < 0.01

assert abs(np.sin(0.0))             < 1e-5
assert abs(np.cos(0.0) - 1.0)      < 1e-5
assert abs(np.sin(np.pi / 2) - 1.0) < 1e-4

assert abs(np.square(3.0) - 9.0) < 1e-5

# isnan / isinf
assert np.isnan(float('nan'))
assert not np.isnan(1.0)
assert np.isinf(float('inf'))
assert not np.isinf(1.0)

# ── comparison arrays ─────────────────────────────────────────────────────────
a = np.array([1, 2, 3, 4, 5])
mask = a > 3
assert list(mask) == [0.0, 0.0, 0.0, 1.0, 1.0]

# ── boolean all / any ─────────────────────────────────────────────────────────
assert np.array([1, 1, 1]).all()
assert not np.array([1, 0, 1]).all()
assert np.array([0, 1, 0]).any()
assert not np.array([0, 0, 0]).any()

# ── dtype / astype ────────────────────────────────────────────────────────────
a = np.array([1.7, 2.9, 3.1])
ai = a.astype(np.int32)
assert ai[0] == 1.0

# ── tobytes / frombuffer ──────────────────────────────────────────────────────
_tb = np.array([0.0, 1.0, -1.0, 0.5])
_raw = _tb.tobytes()
assert len(_raw) == 16, "tobytes: 4 floats must produce 16 bytes"

_fb = np.frombuffer(_raw)
assert len(_fb) == 4,          "frombuffer: 16 bytes must give 4 floats"
assert abs(_fb[0] -  0.0) < 1e-5, "frombuffer[0] roundtrip failed"
assert abs(_fb[1] -  1.0) < 1e-5, "frombuffer[1] roundtrip failed"
assert abs(_fb[2] - -1.0) < 1e-5, "frombuffer[2] roundtrip failed"
assert abs(_fb[3] -  0.5) < 1e-5, "frombuffer[3] roundtrip failed"

# count parameter
_fb2 = np.frombuffer(_raw, count=2)
assert len(_fb2) == 2, "frombuffer count=2 must return 2 elements"

# round-trip for a range of values
for _v in (0.0, 1.0, -1.0, 0.5, -0.5, 2.0, 100.0, -100.0, 0.125, 1e-5):
    _b = np.frombuffer(np.array([_v]).tobytes())
    assert abs(_b[0] - _v) < abs(_v) * 1e-5 + 1e-7, \
        "tobytes/frombuffer roundtrip failed for " + str(_v)

# ── onnx bridge (only exercised when the onnx kernel module is present) ───────
try:
    import onnx as _onnx_check
    MODEL     = "/models/test_abs.onnx"
    INPUT_ARR = np.array([1.0, 2.0, 3.0, 4.0])

    # load_onnx returns an int handle
    _h = np.load_onnx(MODEL)
    assert isinstance(_h, int) and 0 <= _h <= 3, \
        "load_onnx must return a handle 0-3"

    # second load of same path must hit cache (same handle)
    _h2 = np.load_onnx(MODEL)
    assert _h2 == _h, "load_onnx cache hit must return same handle"

    # run_onnx_handle: no disk I/O, result matches run_onnx
    _rh = np.run_onnx_handle(_h, INPUT_ARR)
    assert isinstance(_rh, dict),            "run_onnx_handle must return dict"
    assert "backend"    in _rh,              "run_onnx_handle missing backend"
    assert "output_len" in _rh,              "run_onnx_handle missing output_len"

    _r  = np.run_onnx(MODEL, INPUT_ARR)
    assert isinstance(_r, dict),             "run_onnx must return dict"
    assert _r["backend"]    == _rh["backend"],    "run_onnx vs handle backend mismatch"
    assert _r["output_len"] == _rh["output_len"], "run_onnx vs handle output_len mismatch"

    # run_onnx also accepts plain bytes
    _rb = np.run_onnx(MODEL, INPUT_ARR.tobytes())
    assert _rb["output_len"] == _r["output_len"], "bytes input must give same output_len"

    # close_onnx frees the slot; further run_onnx_handle must fail
    np.close_onnx(_h)
    try:
        np.run_onnx_handle(_h, INPUT_ARR)
        assert False, "run_onnx_handle on closed slot must raise"
    except RuntimeError:
        pass

    # reload and clear_onnx
    np.load_onnx(MODEL)
    _freed = np.clear_onnx()
    assert isinstance(_freed, int) and _freed >= 1, \
        "clear_onnx must report at least one freed slot"

except ImportError:
    pass  # onnx not present on Unix test host – skip bridge tests

# ── Hardware accelerator flag ─────────────────────────────────────────────────
assert isinstance(np._ACCEL, bool), "_ACCEL must be a bool"

# ── Activation functions ──────────────────────────────────────────────────────
_v = np.array([-2.0, -1.0, 0.0, 1.0, 2.0])

# relu
_r = np.relu(_v)
assert list(_r) == [0.0, 0.0, 0.0, 1.0, 2.0], "relu failed"
assert np.relu(3.0) == 3.0
assert np.relu(-1.0) == 0.0
assert abs(np.relu(np.array([0.5]))[0] - 0.5) < 1e-5

# relu method
assert list(_v.relu()) == [0.0, 0.0, 0.0, 1.0, 2.0], "ndarray.relu() failed"

# sigmoid
_s = np.sigmoid(np.array([0.0]))
assert abs(_s[0] - 0.5) < 1e-5, "sigmoid(0) should be 0.5"
_s2 = np.sigmoid(np.array([100.0]))
assert _s2[0] > 0.99, "sigmoid(large) should approach 1"
assert abs(np.sigmoid(0.0) - 0.5) < 1e-5, "sigmoid scalar"
assert abs(_v.sigmoid()[3] - 0.7310585) < 1e-4, "ndarray.sigmoid(1.0)"

# tanh
_t = np.tanh(np.array([0.0]))
assert abs(_t[0]) < 1e-5, "tanh(0) should be 0"
_t2 = np.tanh(np.array([100.0]))
assert _t2[0] > 0.99, "tanh(large) should approach 1"
assert abs(np.tanh(0.0)) < 1e-5, "tanh scalar"
assert abs(_v.tanh()[3] - 0.7615941) < 1e-4, "ndarray.tanh(1.0)"

# softmax
_sm = np.softmax(np.array([1.0, 2.0, 3.0]))
assert abs(sum(list(_sm)) - 1.0) < 1e-5, "softmax must sum to 1"
assert _sm[2] > _sm[1] > _sm[0], "softmax must preserve order"
# method
_sm2 = np.array([1.0, 2.0, 3.0]).softmax()
assert abs(sum(list(_sm2)) - 1.0) < 1e-5, "ndarray.softmax must sum to 1"

# ── Accelerated clip and abs ──────────────────────────────────────────────────
_c = np.clip(np.array([-3.0, 0.0, 5.0]), -1.0, 1.0)
assert list(_c) == [-1.0, 0.0, 1.0], "clip failed"
assert abs(np.array([-3.0, 1.0]).abs()[0] - 3.0) < 1e-5, "abs() method failed"

# ── Accelerated sqrt ──────────────────────────────────────────────────────────
_sq = np.sqrt(np.array([4.0, 9.0, 16.0]))
assert abs(_sq[0] - 2.0) < 1e-4
assert abs(_sq[1] - 3.0) < 1e-4
assert abs(_sq[2] - 4.0) < 1e-4

# ── two-dimensional arrays (2026-12-13) ──────────────────────────────────────
m = np.array([[1, 2, 3], [4, 5, 6]])
assert m.shape == (2, 3) and m.ndim == 2 and m.size == 6 and len(m) == 2
assert m[1].tolist() == [4.0, 5.0, 6.0] and m[-1][0] == 4.0
assert m[1, 2] == 6.0 and m[0, -1] == 3.0
assert m[:, 1].tolist() == [2.0, 5.0] and m[0, 1:].tolist() == [2.0, 3.0]
assert m[:1].shape == (1, 3)
assert [r.tolist() for r in m] == [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]
assert m.tolist() == [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]
assert (m * 2).shape == (2, 3) and (m * 2)[1, 0] == 8.0
assert (m + m)[0].tolist() == [2.0, 4.0, 6.0] and (m > 3).shape == (2, 3)
assert m.sum() == 21.0
assert m.sum(axis=0).tolist() == [5.0, 7.0, 9.0] and m.sum(axis=1).tolist() == [6.0, 15.0]
assert np.mean(m, axis=0).tolist() == [2.5, 3.5, 4.5] and m.max(axis=1).tolist() == [3.0, 6.0]
assert m.transpose().tolist() == [[1.0, 4.0], [2.0, 5.0], [3.0, 6.0]]
assert m.dot(np.array([1, 0, 1])).tolist() == [4.0, 10.0]
assert m.dot(m.transpose()).tolist() == [[14.0, 32.0], [32.0, 77.0]]
assert m.reshape(3, 2)[2].tolist() == [5.0, 6.0] and m.reshape(-1).shape == (6,)
assert m.flatten().shape == (6,) and m.copy().shape == (2, 3)
m[0, 0] = 9; m[1] = [7, 8, 9]
assert m.tolist() == [[9.0, 2.0, 3.0], [7.0, 8.0, 9.0]]
assert np.zeros((2, 3)).shape == (2, 3) and np.zeros((2, 3)).size == 6
assert np.ones((2, 2))[1].tolist() == [1.0, 1.0] and np.full((1, 2), 7).tolist() == [[7.0, 7.0]]
assert np.array([np.array([1, 2]), np.array([3, 4])]).shape == (2, 2)
assert np.array((1, 2, 3)).shape == (3,) and np.array([1, 2, 3])[1:] == [2.0, 3.0]
try:
    np.array([[1, 2], [3]])
    raise AssertionError("ragged rows accepted")
except ValueError:
    pass

print("PASS: test_numpy")
