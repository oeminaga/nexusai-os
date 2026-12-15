# numpy -- lightweight NexusAI OS implementation for MicroPython bare-metal
# Covers: array creation, element-wise ops, reductions, dot, reshape, exp/log/sqrt
# Constraints: MICROPY_FLOAT_IMPL_FLOAT (32-bit), MICROPY_LONGINT_IMPL_NONE,
#              no @property, no set(), no collections
#
# Hardware acceleration:
#   When running inside the NexusAI OS kernel the _npaccel native module is present.
#   Its Rust back-end processes raw float32 byte buffers benefiting from
#   compiler auto-vectorisation (NEON on AArch64).  All accelerated paths
#   fall back transparently to pure Python on the Unix test host.

# --- save builtins before any shadowing ---
_bsum       = sum
_bmin       = min
_bmax       = max
_babs       = abs
_brange     = range
_blist      = list
_blen       = len
_bfloat     = float
_bint       = int
_bstr       = str
_bzip       = zip
_benumerate = enumerate
_bisinstance = isinstance
_bsorted    = sorted

# --- constants ---
float32 = 'float32'
float64 = 'float64'
int32   = 'int32'
int64   = 'int64'
uint8   = 'uint8'
bool_   = 'bool'
pi  = 3.141592653589793
e   = 2.718281828459045
inf = _bfloat('inf')
nan = _bfloat('nan')

# --- internal math helpers ---
def _sqrt(x):
    if x <= 0.0:
        return 0.0
    s = _bfloat(x)
    for _ in _brange(48):
        s = (s + x / s) * 0.5
    return s

def _exp1(x):
    if x > 88.0:
        return 1e38
    if x < -88.0:
        return 0.0
    s = 1.0
    t = 1.0
    for n in _brange(1, 25):
        t *= x / n
        s += t
        if _babs(t) < 1e-10:
            break
    return s

def _log1(x):
    if x <= 0.0:
        return _bfloat('nan')
    if x == 1.0:
        return 0.0
    y = 0.0
    xx = x
    while xx >= 2.0:
        xx /= 2.0
        y += 0.6931471805599453
    while xx < 1.0:
        xx *= 2.0
        y -= 0.6931471805599453
    for _ in _brange(10):
        ey = _exp1(y)
        if ey == 0.0:
            break
        y += -1.0 + x / ey
    return y

def _sin1(x):
    # Reduce to [-pi, pi]
    while x > pi:
        x -= 2.0 * pi
    while x < -pi:
        x += 2.0 * pi
    s = x
    t = x
    for n in _brange(1, 10):
        t *= -x * x / ((2 * n) * (2 * n + 1))
        s += t
        if _babs(t) < 1e-10:
            break
    return s

def _cos1(x):
    return _sin1(x + pi / 2.0)

# --- hardware-accelerator bridge ---
try:
    import _npaccel as _accel
except ImportError:
    _accel = None

_ACCEL = _accel is not None

# op codes mirror Rust root_np_* constants
_OP_ADD     = 0
_OP_SUB     = 1
_OP_MUL     = 2
_OP_DIV     = 3
_ACT_RELU   = 0
_ACT_TANH   = 1
_ACT_SIG    = 2
_ACT_ABS    = 3
_ACT_NEG    = 4
_ACT_SQRT   = 5
_RED_SUM    = 0
_RED_MIN    = 1
_RED_MAX    = 2
_RED_ARGMAX = 3
_RED_ARGMIN = 4
_RED_MEAN   = 5

# --- IEEE 754 float32 packing helpers ---
# Used by ndarray.tobytes() and frombuffer().

def _f32_to_bytes(v):
    """Encode a float as 4 bytes (little-endian IEEE 754 float32)."""
    v = _bfloat(v)
    if v != v:                                   # NaN
        return bytes([0x00, 0x00, 0xc0, 0x7f])
    neg = v < 0.0
    if neg:
        v = -v
    fi = _bfloat('inf')
    if v == fi:
        return bytes([0x00, 0x00, 0x80, 0xff if neg else 0x7f])
    if v == 0.0:
        return bytes([0x00, 0x00, 0x00, 0x80 if neg else 0x00])
    exp = 127
    while v >= 2.0:
        v /= 2.0
        exp += 1
    while v < 1.0:
        v *= 2.0
        exp -= 1
    if exp >= 255:
        return bytes([0x00, 0x00, 0x80, 0xff if neg else 0x7f])
    if exp <= 0:
        return bytes([0x00, 0x00, 0x00, 0x80 if neg else 0x00])
    frac = _bint((v - 1.0) * 8388608.0) & 0x7fffff
    bits = ((1 if neg else 0) << 31) | (exp << 23) | frac
    return bytes([(bits >> (8 * i)) & 0xff for i in _brange(4)])

def _bytes_to_f32(b4):
    """Decode 4 bytes (little-endian IEEE 754 float32) to a float."""
    bits = b4[0] | (b4[1] << 8) | (b4[2] << 16) | (b4[3] << 24)
    neg  = bool(bits >> 31)
    exp  = (bits >> 23) & 0xff
    frac = bits & 0x7fffff
    if exp == 0xff:
        if frac:
            return _bfloat('nan')
        return _bfloat('-inf') if neg else _bfloat('inf')
    if exp == 0:
        v = (frac / 8388608.0) * (2.0 ** (-126))
    else:
        v = (1.0 + frac / 8388608.0) * (2.0 ** (exp - 127))
    return -v if neg else v

# --- ndarray class ---
class ndarray:
    def __init__(self, data, dtype=None):
        if dtype is None:
            dtype = float32
        # Two dimensions (2026-12-13): a list of rows becomes a (rows, cols)
        # array.  Storage stays one flat float list - what _npaccel, tobytes()
        # and reshape() already assume - and `shape` says how to read it.
        # Before this date `array([[1, 2], [3, 4]])` raised TypeError, which
        # stopped every table-shaped script (sklearn, pandas) at its first line.
        rows = None
        if _bisinstance(data, (_blist, tuple)) and _blen(data) and \
                (_bisinstance(data[0], (_blist, tuple)) or _bisinstance(data[0], ndarray)):
            rows = [r._d if _bisinstance(r, ndarray) else r for r in data]
            cols = _blen(rows[0])
            flat = []
            for r in rows:
                if _blen(r) != cols:
                    raise ValueError("rows of a 2-D array must have the same length")
                for x in r:
                    flat.append(_bfloat(x))
            self._d = flat
        elif _bisinstance(data, ndarray):
            self._d = _blist(data._d)
            if data.ndim == 2:
                rows = data
                cols = data.shape[1]
        else:
            try:
                self._d = [_bfloat(x) for x in data]
            except TypeError:
                self._d = [_bfloat(data)]
        self.dtype  = dtype
        n           = _blen(self._d)
        self.size   = n
        if rows is None:
            self.shape = (n,)
            self.ndim  = 1
        else:
            self.shape = (_blen(rows), cols)
            self.ndim  = 2

    def _like(self, out):
        """Give a same-size result this array's shape."""
        if self.ndim != 1 and _blen(out._d) == _blen(self._d):
            out.shape = self.shape
            out.ndim  = self.ndim
        return out

    def _row(self, i):
        n, p = self.shape
        if i < 0:
            i += n
        if i < 0 or i >= n:
            raise IndexError("index out of range")
        return ndarray(self._d[i * p:(i + 1) * p], self.dtype)

    def _rows(self):
        n, p = self.shape
        return [self._d[i * p:(i + 1) * p] for i in _brange(n)]

    def __len__(self):
        return self.shape[0] if self.ndim == 2 else _blen(self._d)

    def __getitem__(self, i):
        if self.ndim != 2:
            return self._d[i]                       # flat: int or slice
        if _bisinstance(i, _bint):
            return self._row(i)
        if _bisinstance(i, tuple):
            r, c = i
            if _bisinstance(r, _bint):
                picked = self._row(r)._d[c]
                return picked if _bisinstance(c, _bint) else ndarray(picked, self.dtype)
            rows = self._rows()[r]
            return ndarray([row[c] for row in rows], self.dtype)
        rows = self._rows()[i]                      # a slice of rows
        if not rows:
            return ndarray([], self.dtype)
        return ndarray(rows, self.dtype)

    def __setitem__(self, i, v):
        if self.ndim == 2:
            n, p = self.shape
            if _bisinstance(i, tuple):
                r, c = i
                if r < 0: r += n
                if c < 0: c += p
                self._d[r * p + c] = _bfloat(v)
                return
            if i < 0: i += n
            if _bisinstance(v, ndarray):
                v = v._d
            vals = [_bfloat(x) for x in v] if _bisinstance(v, (_blist, tuple)) else [_bfloat(v)] * p
            if _blen(vals) != p:
                raise ValueError("row length mismatch")
            self._d[i * p:(i + 1) * p] = vals
            return
        self._d[i] = _bfloat(v)

    def __iter__(self):
        if self.ndim == 2:
            return iter([ndarray(r, self.dtype) for r in self._rows()])
        return iter(self._d)

    def __bool__(self):          return _blen(self._d) > 0

    def __repr__(self):
        return 'array(' + repr(self.tolist()) + ', dtype=' + _bstr(self.dtype) + ')'

    # arithmetic – accelerated via _npaccel (Rust/NEON) when available,
    # plain Python list comprehensions otherwise.
    def _ew(self, od, op_id, py_fn):
        if _ACCEL:
            return self._like(frombuffer(_accel.elementwise(self.tobytes(), ndarray(od, self.dtype).tobytes(), op_id), self.dtype))
        return self._like(ndarray([py_fn(a, b) for a, b in _bzip(self._d, od)], self.dtype))

    def __add__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_ADD, lambda a,b: a+b)

    def __radd__(self, o):
        od = [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_ADD, lambda a,b: b+a)

    def __sub__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_SUB, lambda a,b: a-b)

    def __rsub__(self, o):
        od = [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_SUB, lambda a,b: b-a)

    def __mul__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_MUL, lambda a,b: a*b)

    def __rmul__(self, o):
        od = [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_MUL, lambda a,b: b*a)

    def __truediv__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._ew(od, _OP_DIV, lambda a,b: a/b)

    def __rtruediv__(self, o):
        od = [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([b / a for a, b in _bzip(self._d, od)], self.dtype))

    def __pow__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([a ** b for a, b in _bzip(self._d, od)], self.dtype))
    def __neg__(self):
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_NEG), self.dtype)
        return self._like(ndarray([-a for a in self._d], self.dtype))
    def __pos__(self):  return self._like(ndarray(_blist(self._d), self.dtype))
    def __abs__(self):
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_ABS), self.dtype)
        return ndarray([_babs(a) for a in self._d], self.dtype)

    # comparison (produce bool ndarray)
    def __eq__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([1.0 if a == b else 0.0 for a, b in _bzip(self._d, od)], bool_))
    def __lt__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([1.0 if a < b else 0.0 for a, b in _bzip(self._d, od)], bool_))
    def __le__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([1.0 if a <= b else 0.0 for a, b in _bzip(self._d, od)], bool_))
    def __gt__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([1.0 if a > b else 0.0 for a, b in _bzip(self._d, od)], bool_))
    def __ge__(self, o):
        od = o._d if _bisinstance(o, ndarray) else [_bfloat(o)] * _blen(self._d)
        return self._like(ndarray([1.0 if a >= b else 0.0 for a, b in _bzip(self._d, od)], bool_))

    # reductions – accelerated via _npaccel when available
    def _red(self, op_id, py_fn):
        if _ACCEL: return _accel.reduce(self.tobytes(), op_id)
        return py_fn()

    def sum(self, axis=None):
        if axis is not None and self.ndim == 2:
            return self._axis(axis, _bsum)
        return self._red(_RED_SUM, lambda: _bsum(self._d))

    def mean(self, axis=None):
        if axis is not None and self.ndim == 2:
            return self._axis(axis, lambda v: _bsum(v) / _blen(v))
        n = _blen(self._d)
        if not n: return 0.0
        return self._red(_RED_MEAN, lambda: _bsum(self._d) / n)

    def min(self, axis=None):
        if axis is not None and self.ndim == 2:
            return self._axis(axis, _bmin)
        return self._red(_RED_MIN, lambda: _bmin(self._d))

    def max(self, axis=None):
        if axis is not None and self.ndim == 2:
            return self._axis(axis, _bmax)
        return self._red(_RED_MAX, lambda: _bmax(self._d))

    def argmax(self):
        if _ACCEL: return _accel.reduce(self.tobytes(), _RED_ARGMAX)
        best_i, best_v = 0, self._d[0]
        for i, v in _benumerate(self._d):
            if v > best_v: best_i, best_v = i, v
        return best_i

    def argmin(self):
        if _ACCEL: return _accel.reduce(self.tobytes(), _RED_ARGMIN)
        best_i, best_v = 0, self._d[0]
        for i, v in _benumerate(self._d):
            if v < best_v: best_i, best_v = i, v
        return best_i

    def std(self, ddof=0):
        n = _blen(self._d)
        if n < 2:
            return 0.0
        avg = self.mean()
        denom = n - ddof if n > ddof else 1
        var = _bsum((x - avg) ** 2 for x in self._d) / denom
        return _sqrt(var)

    def var(self, ddof=0):
        n = _blen(self._d)
        if n < 2:
            return 0.0
        avg = self.mean()
        denom = n - ddof if n > ddof else 1
        return _bsum((x - avg) ** 2 for x in self._d) / denom

    def dot(self, other):
        if self.ndim == 2:
            # matrix . vector -> vector, matrix . matrix -> matrix
            rows = self._rows()
            if _bisinstance(other, ndarray) and other.ndim == 2:
                cols = other.transpose()._rows()
                return ndarray([[_bsum(x * y for x, y in _bzip(r, c)) for c in cols]
                                for r in rows], self.dtype)
            od = other._d if _bisinstance(other, ndarray) else [_bfloat(v) for v in other]
            return ndarray([_bsum(x * y for x, y in _bzip(r, od)) for r in rows], self.dtype)
        if _ACCEL: return _accel.dot(self.tobytes(), other.tobytes())
        s = 0.0
        for a, b in _bzip(self._d, other._d):
            s += a * b
        return s

    def cumsum(self):
        result = []
        s = 0.0
        for x in self._d:
            s += x
            result.append(s)
        return ndarray(result, self.dtype)

    # shape / transform
    def reshape(self, *shape):
        if _blen(shape) == 1 and _bisinstance(shape[0], tuple):
            shape = shape[0]
        a       = ndarray(_blist(self._d), self.dtype)
        if -1 in shape:
            known = 1
            for v in shape:
                if v != -1:
                    known *= v
            shape = tuple((_blen(self._d) // known if known else 0) if v == -1 else v
                          for v in shape)
        shape = tuple(shape)
        a.shape = shape
        a.ndim  = _blen(shape)
        return a

    def flatten(self): return ndarray(_blist(self._d), self.dtype)
    def ravel(self):   return self.flatten()
    def copy(self):    return self._like(ndarray(_blist(self._d), self.dtype))

    def tolist(self):
        return self._rows() if self.ndim == 2 else _blist(self._d)

    def transpose(self):
        if self.ndim != 2:
            return self.copy()
        n, p = self.shape
        return ndarray([[self._d[i * p + j] for i in _brange(n)] for j in _brange(p)], self.dtype) \
            if n and p else self.copy()

    def _axis(self, axis, fn):
        """Reduce a 2-D array along `axis` (0 = down the columns, 1 = along the rows)."""
        if self.ndim != 2:
            raise ValueError("axis needs a 2-D array")
        rows = self._rows()
        if axis in (1, -1):
            return ndarray([fn(r) for r in rows], self.dtype)
        if axis == 0:
            p = self.shape[1]
            return ndarray([fn([r[j] for r in rows]) for j in _brange(p)], self.dtype)
        raise ValueError("axis must be 0 or 1")

    def clip(self, lo, hi):
        if _ACCEL:
            return frombuffer(_accel.clip_inplace(self.tobytes(), _bfloat(lo), _bfloat(hi)), self.dtype)
        return ndarray([_bmax(lo, _bmin(hi, x)) for x in self._d], self.dtype)

    def astype(self, dtype):
        if dtype in (int32, int64, 'int'):
            return ndarray([_bfloat(_bint(x)) for x in self._d], dtype)
        return ndarray(_blist(self._d), dtype)

    def round(self, decimals=0):
        m = 10 ** decimals
        return ndarray([_bfloat(_bint(x * m + 0.5)) / m for x in self._d], self.dtype)

    def abs(self):
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_ABS), self.dtype)
        return ndarray([_babs(x) for x in self._d], self.dtype)

    def relu(self):
        """Rectified linear unit.  Hardware-accelerated on-kernel."""
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_RELU), self.dtype)
        return ndarray([x if x > 0.0 else 0.0 for x in self._d], self.dtype)

    def sigmoid(self):
        """Sigmoid activation.  Hardware-accelerated on-kernel."""
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_SIG), self.dtype)
        return ndarray([1.0 / (1.0 + _exp1(-x)) for x in self._d], self.dtype)

    def tanh(self):
        """Tanh activation.  Hardware-accelerated on-kernel."""
        if _ACCEL: return frombuffer(_accel.activate(self.tobytes(), _ACT_TANH), self.dtype)
        return ndarray([(lambda e2: (e2-1)/(e2+1))(_exp1(2.0*x)) for x in self._d], self.dtype)

    def softmax(self):
        """Numerically-stable softmax.  Hardware-accelerated on-kernel."""
        if _ACCEL: return frombuffer(_accel.softmax(self.tobytes()), self.dtype)
        m = _bmax(self._d)
        ex = [_exp1(x - m) for x in self._d]; s = _bsum(ex)
        return ndarray([v / s for v in ex] if s else ex, self.dtype)

    def all(self):
        for x in self._d:
            if not x:
                return False
        return True

    def any(self):
        for x in self._d:
            if x:
                return True
        return False

    def tobytes(self):
        """Serialize the array to raw float32 bytes (IEEE 754 l-e, 4 B/elem).
        This is the wire format for _npaccel and onnx.run()."""
        out = []
        for v in self._d:
            b = _f32_to_bytes(v)
            out.append(b[0]); out.append(b[1])
            out.append(b[2]); out.append(b[3])
        return bytes(out)


# --- module-level functions ---

def array(data, dtype=None):
    return ndarray(data, dtype or float32)

def _shaped(shape, value, dtype):
    # `zeros((2, 3))` made a 2-element array until 2026-12-13 (only shape[0]
    # was read).
    if _bisinstance(shape, (tuple, _blist)):
        n = 1
        for v in shape:
            n *= _bint(v)
        a = ndarray([value] * n, dtype or float32)
        if _blen(shape) > 1:
            a.shape = tuple(shape)
            a.ndim  = _blen(shape)
        return a
    return ndarray([value] * _bint(shape), dtype or float32)

def zeros(shape, dtype=None):
    return _shaped(shape, 0.0, dtype)

def ones(shape, dtype=None):
    return _shaped(shape, 1.0, dtype)

def full(shape, fill_value, dtype=None):
    return _shaped(shape, _bfloat(fill_value), dtype)

def zeros_like(a, dtype=None):
    return a._like(ndarray([0.0] * _blen(a._d), dtype or a.dtype))

def ones_like(a, dtype=None):
    return a._like(ndarray([1.0] * _blen(a._d), dtype or a.dtype))

def arange(start, stop=None, step=1, dtype=None):
    if stop is None:
        start, stop = 0, start
    r = []
    v = _bfloat(start)
    step = _bfloat(step)
    while (step > 0 and v < stop) or (step < 0 and v > stop):
        r.append(v)
        v += step
    return ndarray(r, dtype or float32)

def linspace(start, stop, num=50, dtype=None):
    if num <= 0:
        return ndarray([], dtype or float32)
    if num == 1:
        return ndarray([_bfloat(start)], dtype or float32)
    step = (_bfloat(stop) - _bfloat(start)) / (num - 1)
    return ndarray([_bfloat(start) + step * i for i in _brange(num)], dtype or float32)

def eye(n, dtype=None):
    d = []
    for i in _brange(n):
        for j in _brange(n):
            d.append(1.0 if i == j else 0.0)
    a = ndarray(d, dtype or float32)
    a.shape = (n, n)
    a.ndim  = 2
    return a

def sum(a, axis=None):
    return a.sum(axis) if _bisinstance(a, ndarray) else _bsum(a)

def mean(a, axis=None):
    if _bisinstance(a, ndarray):
        return a.mean(axis)
    d = _blist(a)
    return _bsum(d) / _blen(d) if d else 0.0

def std(a, ddof=0):
    return a.std(ddof) if _bisinstance(a, ndarray) else 0.0

def var(a, ddof=0):
    return a.var(ddof) if _bisinstance(a, ndarray) else 0.0

def min(a, axis=None):
    return a.min(axis) if _bisinstance(a, ndarray) else _bmin(a)

def max(a, axis=None):
    return a.max(axis) if _bisinstance(a, ndarray) else _bmax(a)

def abs(a):
    return a.abs() if _bisinstance(a, ndarray) else _babs(a)

def argmax(a):
    return a.argmax() if _bisinstance(a, ndarray) else 0

def argmin(a):
    return a.argmin() if _bisinstance(a, ndarray) else 0

def dot(a, b):
    if _bisinstance(a, ndarray):
        return a.dot(b)
    s = 0.0
    for x, y in _bzip(a, b):
        s += x * y
    return s

def concatenate(arrays, axis=0):
    d = []
    dtype = arrays[0].dtype if arrays else float32
    for a in arrays:
        d += a._d
    return ndarray(d, dtype)

def stack(arrays, axis=0):
    return concatenate(arrays)

def where(cond, x, y):
    if _bisinstance(cond, ndarray):
        xd = x._d if _bisinstance(x, ndarray) else [_bfloat(x)] * cond.size
        yd = y._d if _bisinstance(y, ndarray) else [_bfloat(y)] * cond.size
        return ndarray([xi if ci else yi for ci, xi, yi in _bzip(cond._d, xd, yd)])
    return x if cond else y

def clip(a, lo, hi):
    return a.clip(lo, hi) if _bisinstance(a, ndarray) else _bmax(lo, _bmin(hi, a))

def sqrt(a):
    if _bisinstance(a, ndarray):
        if _ACCEL: return frombuffer(_accel.activate(a.tobytes(), _ACT_SQRT), a.dtype)
        return ndarray([_sqrt(x) for x in a._d], a.dtype)
    return _sqrt(_bfloat(a))

def relu(a):
    if _bisinstance(a, ndarray): return a.relu()
    return _bmax(0.0, _bfloat(a))

def sigmoid(a):
    if _bisinstance(a, ndarray): return a.sigmoid()
    return 1.0 / (1.0 + _exp1(-_bfloat(a)))

def tanh(a):
    if _bisinstance(a, ndarray): return a.tanh()
    e2 = _exp1(2.0 * _bfloat(a)); return (e2 - 1.0) / (e2 + 1.0)

def softmax(a):
    if _bisinstance(a, ndarray): return a.softmax()
    d = _blist(a); m = _bmax(d); ex = [_exp1(x - m) for x in d]; s = _bsum(ex)
    return ndarray([v / s for v in ex] if s else ex)

def square(a):
    if _bisinstance(a, ndarray):
        return ndarray([x * x for x in a._d], a.dtype)
    return a * a

def exp(a):
    if _bisinstance(a, ndarray):
        return ndarray([_exp1(x) for x in a._d], a.dtype)
    return _exp1(_bfloat(a))

def log(a):
    if _bisinstance(a, ndarray):
        return ndarray([_log1(x) for x in a._d], a.dtype)
    return _log1(_bfloat(a))

def log2(a):
    ln2 = 0.6931471805599453
    if _bisinstance(a, ndarray):
        return ndarray([_log1(x) / ln2 for x in a._d], a.dtype)
    return _log1(_bfloat(a)) / ln2

def log10(a):
    ln10 = 2.302585092994046
    if _bisinstance(a, ndarray):
        return ndarray([_log1(x) / ln10 for x in a._d], a.dtype)
    return _log1(_bfloat(a)) / ln10

def sin(a):
    if _bisinstance(a, ndarray):
        return ndarray([_sin1(x) for x in a._d], a.dtype)
    return _sin1(_bfloat(a))

def cos(a):
    if _bisinstance(a, ndarray):
        return ndarray([_cos1(x) for x in a._d], a.dtype)
    return _cos1(_bfloat(a))

def cumsum(a):
    return a.cumsum() if _bisinstance(a, ndarray) else ndarray(a)

def sort(a, axis=-1):
    d = _bsorted(a._d) if _bisinstance(a, ndarray) else _bsorted(a)
    return ndarray(d, a.dtype if _bisinstance(a, ndarray) else float32)

def unique(a):
    seen = []
    for x in (a._d if _bisinstance(a, ndarray) else a):
        if x not in seen:
            seen.append(x)
    return ndarray(_bsorted(seen))

def round(a, decimals=0):
    if _bisinstance(a, ndarray):
        return a.round(decimals)
    m = 10 ** decimals
    return _bfloat(_bint(a * m + 0.5)) / m

def isnan(a):
    if _bisinstance(a, ndarray):
        return ndarray([1.0 if x != x else 0.0 for x in a._d], bool_)
    return a != a

def isinf(a):
    if _bisinstance(a, ndarray):
        fi = _bfloat('inf')
        return ndarray([1.0 if _babs(x) == fi else 0.0 for x in a._d], bool_)
    return _babs(a) == _bfloat('inf')

def frombuffer(data, dtype=None, count=-1):
    """Interpret a byte string as a 1-D ndarray of float32 values
    (IEEE 754 little-endian, 4 bytes per element).
    Mirrors numpy.frombuffer().
    """
    n = _blen(data) // 4
    if count > 0:
        n = _bmin(n, count)
    vals = []
    for i in _brange(n):
        vals.append(_bytes_to_f32(data[i * 4 : i * 4 + 4]))
    return ndarray(vals, dtype or float32)

# --- onnx bridge ---
# These functions let you pass numpy arrays directly into the onnx inference
# engine.  The onnx kernel module is only present inside the NexusAI OS kernel
# build; on the Unix test host the functions raise ImportError gracefully.

try:
    import onnx as _onnx
except ImportError:
    _onnx = None

def _onnx_input(arr):
    """Convert arr to bytes suitable for the onnx kernel module."""
    return arr.tobytes() if _bisinstance(arr, ndarray) else arr

def _check_onnx():
    if _onnx is None:
        raise ImportError('onnx module not available in this environment')

def load_onnx(path):
    """Load a model file into the ONNX cache and return an integer handle (0-3).
    Call once; re-use the handle with run_onnx_handle() to avoid repeated
    disk reads.
    """
    _check_onnx()
    return _onnx.load(path)

def run_onnx(path, arr):
    """Run inference on *path* with *arr* as input.
    *arr* may be an ndarray or a plain bytes object.
    Returns the same dict as onnx.run(): {backend, output_len}.
    """
    _check_onnx()
    return _onnx.run(path, _onnx_input(arr))

def run_onnx_handle(handle, arr):
    """Run inference on a pre-loaded model (no disk I/O).
    *handle* must have been obtained from load_onnx().
    Returns {backend, output_len}.
    """
    _check_onnx()
    return _onnx.run_handle(handle, _onnx_input(arr))

def close_onnx(handle):
    """Release one model cache slot."""
    _check_onnx()
    _onnx.close(handle)

def clear_onnx():
    """Release all model cache slots.  Returns the number freed."""
    _check_onnx()
    return _onnx.clear()
