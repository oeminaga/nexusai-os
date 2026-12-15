# scipy -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: stats, signal, optimize, linalg, special sub-namespaces
# Constraints: MICROPY_FLOAT_IMPL_FLOAT (32-bit), MICROPY_LONGINT_IMPL_NONE,
#              no @property, no set(), no collections, no networking

_bsum        = sum
_babs        = abs
_bmin        = min
_bmax        = max
_blen        = len
_brange      = range
_bfloat      = float
_bint        = int
_bstr        = str
_blist       = list
_bzip        = zip
_benumerate  = enumerate
_bisinstance = isinstance
_bsorted     = sorted

_PI  = 3.141592653589793
_E   = 2.718281828459045
_INF = _bfloat('inf')
_NAN = _bfloat('nan')

# ─── shared math helpers ─────────────────────────────────────────────────────

def _sqrt(x):
    if x < 0.0:  return _NAN
    if x == 0.0: return 0.0
    s = _bfloat(x)
    for _ in _brange(60):
        s = (s + x / s) * 0.5
    return s

def _exp(x):
    if x > 88.0:  return 1e38
    if x < -88.0: return 0.0
    s, t = 1.0, 1.0
    for n in _brange(1, 30):
        t *= x / n
        s += t
        if _babs(t) < 1e-12: break
    return s

def _log(x):
    if x <= 0.0: return _NAN
    if x == 1.0: return 0.0
    # Reduce: log(x) = 2*atanh((x-1)/(x+1))
    m = 0
    while x > 2.0: x /= _E; m += 1
    while x < 0.5: x *= _E; m -= 1
    y = (x - 1.0) / (x + 1.0)
    s, t = y, y
    y2 = y * y
    for k in _brange(1, 40):
        t *= y2
        s += t / (2 * k + 1)
    return 2.0 * s + m

def _sin(x):
    x = x % (2 * _PI)
    if x > _PI: x -= 2 * _PI
    s, t = x, x
    x2 = -x * x
    for n in _brange(1, 15):
        t *= x2 / ((2 * n) * (2 * n + 1))
        s += t
    return s

def _cos(x):
    return _sin(x + _PI / 2)

def _erf(x):
    # Horner approximation (max error ~1.5e-7)
    t  = 1.0 / (1.0 + 0.3275911 * _babs(x))
    poly = t * (0.254829592
              + t * (-0.284496736
              + t * (1.421413741
              + t * (-1.453152027
              + t * 1.061405429))))
    r = 1.0 - poly * _exp(-x * x)
    return r if x >= 0.0 else -r

def _factorial(n):
    r = 1
    for i in _brange(2, n + 1): r *= i
    return r

def _mean(data):
    d = _blist(data); n = _blen(d)
    if not n: return _NAN
    return _bsum(d) / n

def _var(data, ddof=0):
    d = _blist(data); n = _blen(d)
    if n <= ddof: return _NAN
    m = _mean(d)
    return _bsum((x - m) ** 2 for x in d) / (n - ddof)

def _std(data, ddof=0):
    return _sqrt(_var(data, ddof))

# ─── scipy.stats ─────────────────────────────────────────────────────────────

class _NormDist:
    """scipy.stats.norm  – normal distribution."""
    def __init__(self, loc=0.0, scale=1.0):
        self.loc   = loc
        self.scale = scale

    def pdf(self, x):
        z = (x - self.loc) / self.scale
        return _exp(-0.5 * z * z) / (self.scale * _sqrt(2 * _PI))

    def cdf(self, x):
        z = (x - self.loc) / (self.scale * _sqrt(2.0))
        return 0.5 * (1.0 + _erf(z))

    def rvs(self, size=1):
        # Box-Muller (seeded by compile-time constant – not crypto-random)
        _seed = [1234567891]
        def _rand():
            _seed[0] = (_seed[0] * 1664525 + 1013904223) & 0xFFFFFFFF
            return _seed[0] / 0xFFFFFFFF
        out = []
        i = 0
        while i < size:
            u1 = _rand() + 1e-12
            u2 = _rand()
            mag = self.scale * _sqrt(-2.0 * _log(u1))
            v1  = mag * _cos(2 * _PI * u2) + self.loc
            v2  = mag * _sin(2 * _PI * u2) + self.loc
            out.append(v1)
            if _blen(out) < size: out.append(v2)
            i += 2
        return out[:size]

    def __call__(self, loc=0.0, scale=1.0):
        return _NormDist(loc, scale)


class _TDist:
    """scipy.stats.t  – Student's t distribution (approximate)."""
    def pdf(self, x, df):
        num = _factorial(_bint((df + 1) // 2)) if df < 20 else _exp(_log(_bfloat((df + 1) / 2)))
        # Simple approximation using normal for large df
        if df > 30: return _NormDist().pdf(x)
        t2 = x * x
        return (1.0 + t2 / df) ** (-0.5 * (df + 1))

    def cdf(self, x, df):
        if df > 30: return _NormDist().cdf(x)
        # crude numerical approximation
        dx   = 0.001
        acc  = 0.0
        xi   = -8.0
        while xi < x:
            acc += self.pdf(xi, df) * dx
            xi  += dx
        return _bmin(acc, 1.0)


class _Stats:
    """scipy.stats namespace."""
    def __init__(self):
        self.norm = _NormDist()
        self.t    = _TDist()

    def mean(self, data):              return _mean(data)
    def var(self, data, ddof=0):       return _var(data, ddof)
    def std(self, data, ddof=0):       return _std(data, ddof)
    def min(self, data):               return _bmin(_blist(data))
    def max(self, data):               return _bmax(_blist(data))
    def describe(self, data):
        d = _blist(data); n = _blen(d)
        return {'count': n, 'mean': _mean(d), 'std': _std(d),
                'min': _bmin(d), 'max': _bmax(d), 'var': _var(d)}
    def sem(self, data):               return _std(data) / _sqrt(_blen(_blist(data)))
    def median(self, data):
        d = _bsorted(_blist(data)); n = _blen(d)
        if not n: return _NAN
        mid = n // 2
        return d[mid] if n % 2 else (d[mid - 1] + d[mid]) / 2.0
    def mode(self, data):
        d = _blist(data)
        counts = {}
        for x in d:
            counts[x] = counts.get(x, 0) + 1
        return _bmax(counts, key=lambda k: counts[k])
    def pearsonr(self, x, y):
        n = _blen(_blist(x))
        mx, my = _mean(x), _mean(y)
        num = _bsum((a - mx) * (b - my) for a, b in _bzip(x, y))
        den = _sqrt(_bsum((a - mx) ** 2 for a in x) *
                    _bsum((b - my) ** 2 for b in y))
        return (num / den if den != 0.0 else _NAN, _NAN)
    def ttest_1samp(self, data, popmean):
        d = _blist(data); n = _blen(d)
        m = _mean(d); s = _std(d)
        t = (m - popmean) / (s / _sqrt(n))
        return (t, _NAN)
    def ttest_ind(self, a, b, equal_var=True):
        na, nb = _blen(_blist(a)), _blen(_blist(b))
        ma, mb = _mean(a), _mean(b)
        sa, sb = _std(a), _std(b)
        se = _sqrt(sa ** 2 / na + sb ** 2 / nb)
        return ((ma - mb) / se if se else _NAN, _NAN)
    def skew(self, data):
        d = _blist(data); n = _blen(d)
        m, s = _mean(d), _std(d)
        if s == 0.0: return _NAN
        return _bsum(((x - m) / s) ** 3 for x in d) / n
    def kurtosis(self, data):
        d = _blist(data); n = _blen(d)
        m, s = _mean(d), _std(d)
        if s == 0.0: return _NAN
        return _bsum(((x - m) / s) ** 4 for x in d) / n - 3.0
    def zscore(self, data):
        d = _blist(data); m, s = _mean(d), _std(d)
        if s == 0.0: return [0.0] * _blen(d)
        return [(x - m) / s for x in d]
    def iqr(self, data):
        d = _bsorted(_blist(data)); n = _blen(d)
        q1 = d[n // 4]; q3 = d[3 * n // 4]
        return q3 - q1
    def linregress(self, x, y):
        n = _blen(_blist(x))
        mx, my = _mean(x), _mean(y)
        ss_xy = _bsum((a - mx) * (b - my) for a, b in _bzip(x, y))
        ss_xx = _bsum((a - mx) ** 2 for a in x)
        slope = ss_xy / ss_xx if ss_xx else _NAN
        intercept = my - slope * mx
        r, _ = self.pearsonr(x, y)
        return {'slope': slope, 'intercept': intercept, 'rvalue': r,
                'pvalue': _NAN, 'stderr': _NAN}


# ─── scipy.signal ─────────────────────────────────────────────────────────────

class _Signal:
    """scipy.signal namespace – basic 1-D signal processing."""

    def convolve(self, a, v, mode='full'):
        a, v = _blist(a), _blist(v)
        na, nv = _blen(a), _blen(v)
        full_len = na + nv - 1
        out = []
        for k in _brange(full_len):
            s = 0.0
            for j in _brange(nv):
                i = k - j
                if 0 <= i < na:
                    s += a[i] * v[j]
            out.append(s)
        if mode == 'full':   return out
        if mode == 'same':
            start = (full_len - na) // 2
            return out[start:start + na]
        # 'valid'
        if na >= nv:
            length = na - nv + 1
        else:
            length = 0
        return out[nv - 1:nv - 1 + length]

    def butter(self, N, Wn, btype='low', analog=False, output='ba'):
        """Stub: returns trivial pass-through coefficients."""
        b = [1.0] + [0.0] * N
        a = [1.0] + [0.0] * N
        if output == 'ba': return (b, a)
        return (b, a, [0.0] * N, 1.0)

    def sosfilt(self, sos, x):
        return _blist(x)   # pass-through stub

    def lfilter(self, b, a, x):
        b, a, x = _blist(b), _blist(a), _blist(x)
        n = _blen(x)
        nb, na = _blen(b), _blen(a)
        a0 = a[0] if a else 1.0
        y = [0.0] * n
        for i in _brange(n):
            v = 0.0
            for k in _brange(nb):
                if i - k >= 0: v += b[k] * x[i - k]
            for k in _brange(1, na):
                if i - k >= 0: v -= a[k] * y[i - k]
            y[i] = v / a0
        return y

    def find_peaks(self, x, height=None, distance=1):
        data = _blist(x); n = _blen(data)
        peaks = []
        for i in _brange(1, n - 1):
            if data[i] > data[i - 1] and data[i] > data[i + 1]:
                if height is None or data[i] >= height:
                    peaks.append(i)
        return peaks, {}

    def spectrogram(self, x, fs=1.0, nperseg=256):
        """Stub: returns placeholder frequency / time / power arrays."""
        freqs = [i * fs / nperseg for i in _brange(nperseg // 2 + 1)]
        times = [0.0]
        Sxx   = [[0.0] * _blen(times) for _ in freqs]
        return (freqs, times, Sxx)

    def welch(self, x, fs=1.0, nperseg=256):
        f = [i * fs / nperseg for i in _brange(nperseg // 2 + 1)]
        p = [0.0] * _blen(f)
        return (f, p)


# ─── scipy.optimize ───────────────────────────────────────────────────────────

class _OptimizeResult:
    def __init__(self, x, fun, nit, success, message):
        self.x       = x
        self.fun     = fun
        self.nit     = nit
        self.success = success
        self.message = message
    def __getitem__(self, key):
        return getattr(self, key)
    def __repr__(self):
        return "OptimizeResult(x={}, fun={}, success={})".format(
            self.x, self.fun, self.success)


class _Optimize:
    """scipy.optimize namespace."""

    def minimize(self, fun, x0, method='nelder-mead', tol=1e-6,
                 maxiter=1000, args=()):
        # Simple gradient-free minimization (Nelder-Mead in 1-D)
        if _bisinstance(x0, (int, _bfloat)):
            x = _bfloat(x0)
            step = 0.1
            for i in _brange(maxiter):
                fx = fun(x, *args)
                fp = fun(x + step, *args)
                fm = fun(x - step, *args)
                if _babs(fp - fm) < tol: break
                if fp < fm: x += step
                else:       x -= step
                step *= 0.98
            return _OptimizeResult(x, fun(x, *args), i + 1, True, "ok")
        # Multi-dimensional: simple gradient descent step
        x = _blist(x0)
        step = 0.01
        for i in _brange(maxiter):
            fx = fun(x, *args)
            grad = []
            for j in _brange(_blen(x)):
                xp = x[:]
                xp[j] += 1e-5
                grad.append((fun(xp, *args) - fx) / 1e-5)
            for j in _brange(_blen(x)):
                x[j] -= step * grad[j]
            step *= 0.999
            if _sqrt(_bsum(g * g for g in grad)) < tol: break
        return _OptimizeResult(x, fun(x, *args), i + 1, True, "ok")

    def minimize_scalar(self, fun, bounds=None, method='brent', tol=1e-6):
        lo, hi = (bounds[0], bounds[1]) if bounds else (-1e6, 1e6)
        for _ in _brange(200):
            m1 = lo + (hi - lo) / 3.0
            m2 = hi - (hi - lo) / 3.0
            if fun(m1) < fun(m2): hi = m2
            else:                 lo = m1
            if hi - lo < tol: break
        x = (lo + hi) / 2.0
        return _OptimizeResult(x, fun(x), 200, True, "ok")

    def brentq(self, f, a, b, tol=1e-8, maxiter=100):
        fa, fb = f(a), f(b)
        for _ in _brange(maxiter):
            c = (a + b) / 2.0
            fc = f(c)
            if _babs(fc) < tol or _babs(b - a) < tol: break
            if fa * fc < 0: b = c; fb = fc
            else:           a = c; fa = fc
        return c

    def curve_fit(self, f, xdata, ydata, p0=None, maxfev=800):
        """Minimal gradient-descent curve fitting."""
        if p0 is None: p0 = [1.0]
        p = _blist(p0)
        lr = 1e-4
        for _ in _brange(maxfev):
            res  = [f(x, *p) - y for x, y in _bzip(xdata, ydata)]
            grad = []
            for j in _brange(_blen(p)):
                pp = p[:]
                pp[j] += 1e-5
                dres = [(f(x, *pp) - y) - r for (x, y), r in _bzip(_bzip(xdata, ydata), res)]
                grad.append(_bsum(r * d / 1e-5 for r, d in _bzip(res, dres)))
            for j in _brange(_blen(p)):
                p[j] -= lr * grad[j]
        pcov = [[0.0] * _blen(p) for _ in p]
        return (p, pcov)


# ─── scipy.linalg ─────────────────────────────────────────────────────────────

class _LinAlg:
    """scipy.linalg namespace – basic dense linear algebra."""

    def _mat(self, a):
        return [_blist(row) for row in a]

    def norm(self, a, ord=None):
        if _bisinstance(a[0], (int, _bfloat)):  # vector
            return _sqrt(_bsum(x * x for x in a))
        if ord is None:
            return _sqrt(_bsum(x * x for row in a for x in row))
        return _NAN

    def dot(self, a, b):
        if _bisinstance(a[0], (int, _bfloat)):  # vectors
            return _bsum(x * y for x, y in _bzip(a, b))
        # matrix * vector
        if _bisinstance(b[0], (int, _bfloat)):
            return [_bsum(a[i][k] * b[k] for k in _brange(_blen(b)))
                    for i in _brange(_blen(a))]
        # matrix * matrix
        n = _blen(a); m = _blen(b[0]); p = _blen(b)
        return [[_bsum(a[i][k] * b[k][j] for k in _brange(p))
                 for j in _brange(m)] for i in _brange(n)]

    def det(self, a):
        m = self._mat(a); n = _blen(m)
        if n == 1: return m[0][0]
        if n == 2: return m[0][0]*m[1][1] - m[0][1]*m[1][0]
        d = 0.0
        for c in _brange(n):
            sub = [row[:c] + row[c+1:] for row in m[1:]]
            d += ((-1) ** c) * m[0][c] * self.det(sub)
        return d

    def solve(self, a, b):
        """Gaussian elimination (no pivoting for simplicity)."""
        n = _blen(a)
        m = [_blist(a[i]) + [_bfloat(b[i])] for i in _brange(n)]
        for col in _brange(n):
            pivot = m[col][col]
            if _babs(pivot) < 1e-12: continue
            for row in _brange(col + 1, n):
                f = m[row][col] / pivot
                m[row] = [m[row][k] - f * m[col][k] for k in _brange(n + 1)]
        x = [0.0] * n
        for i in _brange(n - 1, -1, -1):
            x[i] = m[i][n]
            for j in _brange(i + 1, n):
                x[i] -= m[i][j] * x[j]
            x[i] /= m[i][i] if m[i][i] else 1.0
        return x

    def inv(self, a):
        n = _blen(a)
        aug = [_blist(a[i]) + [1.0 if i == j else 0.0 for j in _brange(n)]
               for i in _brange(n)]
        for col in _brange(n):
            pivot = aug[col][col]
            if _babs(pivot) < 1e-12: continue
            aug[col] = [v / pivot for v in aug[col]]
            for row in _brange(n):
                if row == col: continue
                f = aug[row][col]
                aug[row] = [aug[row][k] - f * aug[col][k] for k in _brange(2 * n)]
        return [aug[i][n:] for i in _brange(n)]

    def eig(self, a):
        """Power iteration eigenvalue (dominant only). Returns (vals, vecs)."""
        n = _blen(a)
        b = [1.0] * n
        val = 0.0
        for _ in _brange(200):
            ab = [_bsum(a[i][k] * b[k] for k in _brange(n)) for i in _brange(n)]
            norm = _sqrt(_bsum(v * v for v in ab)) or 1.0
            b    = [v / norm for v in ab]
            val  = _bsum(a[i][k] * b[k] for i in _brange(n) for k in _brange(n) if i == 0)
        return ([val] + [_NAN] * (n - 1), [b] + [[_NAN] * n] * (n - 1))


# ─── scipy.special ────────────────────────────────────────────────────────────

class _Special:
    """scipy.special namespace."""

    def erf(self, x):   return _erf(x)
    def erfc(self, x):  return 1.0 - _erf(x)
    def gamma(self, x):
        # Reflection for x < 0.5
        if x < 0.5:
            return _PI / (_sin(_PI * x) * self.gamma(1.0 - x))
        # Recurrence to bring x into [1, 2)
        if x >= 2.0:
            return (x - 1.0) * self.gamma(x - 1.0)
        # For x in [0.5, 1): gamma(x) = gamma(x+1) / x
        if x < 1.0:
            return self.gamma(x + 1.0) / x
        # Polynomial approximation for x in [1, 2) — accurate to ~5e-5
        # Abramowitz & Stegun 6.1.35
        t = x - 1.0
        return 1.0 + t * (-0.5748646 + t * (0.9512363 + t * (-0.6998588 + t * (0.4245549 + t * (-0.1010678)))))

    def loggamma(self, x): return _log(self.gamma(x))
    def factorial(self, n): return _bfloat(_factorial(_bint(n)))
    def comb(self, n, k):
        if k < 0 or k > n: return 0
        if k == 0 or k == n: return 1
        k = _bmin(k, n - k)
        r = 1
        for i in _brange(k):
            r = r * (n - i) // (i + 1)
        return r
    def perm(self, n, k):
        r = 1
        for i in _brange(n, n - k, -1): r *= i
        return r
    def expit(self, x): return 1.0 / (1.0 + _exp(-x))
    def logit(self, x):
        if x <= 0.0 or x >= 1.0: return _NAN
        return _log(x / (1.0 - x))
    def softmax(self, x):
        mx = _bmax(x); ex = [_exp(v - mx) for v in x]
        s = _bsum(ex); return [v / s for v in ex]
    def xlogy(self, x, y):
        if x == 0.0: return 0.0
        return x * _log(y)


# ─── scipy.interpolate ────────────────────────────────────────────────────────

class _Interp1d:
    def __init__(self, x, y, kind='linear'):
        self._x = _blist(x)
        self._y = _blist(y)
        self._kind = kind

    def __call__(self, xi):
        x, y = self._x, self._y
        n = _blen(x)
        results = []
        for xq in (_blist(xi) if not _bisinstance(xi, (int, _bfloat)) else [xi]):
            if xq <= x[0]:  results.append(y[0]); continue
            if xq >= x[-1]: results.append(y[-1]); continue
            for i in _brange(1, n):
                if x[i] >= xq:
                    t = (xq - x[i-1]) / (x[i] - x[i-1])
                    results.append(y[i-1] + t * (y[i] - y[i-1]))
                    break
        return results[0] if _bisinstance(xi, (int, _bfloat)) else results


class _Interpolate:
    """scipy.interpolate namespace."""
    def interp1d(self, x, y, kind='linear', fill_value=None, bounds_error=True):
        return _Interp1d(x, y, kind)
    def griddata(self, points, values, xi, method='linear'):
        """Stub: returns zeros for all query points."""
        return [0.0] * _blen(xi)


# ─── Module-level namespace assembly ─────────────────────────────────────────

stats       = _Stats()
signal      = _Signal()
optimize    = _Optimize()
linalg      = _LinAlg()
special     = _Special()
interpolate = _Interpolate()

# Re-export key constants
pi  = _PI
e   = _E
inf = _INF
nan = _NAN

def sqrt(x):  return _sqrt(x)
def exp(x):   return _exp(x)
def log(x):   return _log(x)
def sin(x):   return _sin(x)
def cos(x):   return _cos(x)

# ─── sparse submodule ────────────────────────────────────────────────────────
# Compressed Sparse Row / Column / Coordinate matrices.
# Pure-Python implementation with a try-import _skaccel for hot paths.
# Buffers are plain Python lists; on-device the facades call _skaccel
# with bytes-of-float32 buffers via array.array('f', ...).tobytes().

try:
    import _skaccel as _skacc
    _HAS_SKACCEL = True
except ImportError:
    _skacc = None
    _HAS_SKACCEL = False

try:
    import array as _array
    _HAS_ARRAY = True
except ImportError:
    _array = None
    _HAS_ARRAY = False


# Shadow Python builtin `bytes` so we can call our own _bytes consistently
_bytes = bytes


def _f32_bytes(seq):
    if _HAS_ARRAY:
        return _bytes(_array.array('f', [_bfloat(x) for x in seq]))
    raise RuntimeError("array module required for _f32_bytes fallback")


def _i32_bytes(seq):
    if _HAS_ARRAY:
        return _bytes(_array.array('i', [_bint(x) for x in seq]))
    raise RuntimeError("array module required for _i32_bytes fallback")


def _bytes_to_f32(buf):
    if _HAS_ARRAY:
        a = _array.array('f', buf if _bisinstance(buf, _bytes) else _bytes(buf))
        return _blist(a)
    raise RuntimeError("array module required for _bytes_to_f32 fallback")


class _BaseSparse:
    """Common attribute storage; concrete subclasses fill `data/indices/indptr`."""

    def __init__(self, shape):
        self.shape = shape
        self.dtype = 'float32'

    @property
    def nnz(self):
        return _blen(self.data)


class csr_matrix(_BaseSparse):
    """Compressed Sparse Row matrix.

    Construction:
        csr_matrix((data, indices, indptr), shape=(m, n))
    """
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("csr_matrix: shape is required")
        data, indices, indptr = arg
        self.data    = _blist(data)
        self.indices = _blist(indices)
        self.indptr  = _blist(indptr)
        super().__init__(shape)

    def toarray(self):
        m, n = self.shape
        out = [[0.0] * n for _ in _brange(m)]
        for row in _brange(m):
            for k in _brange(self.indptr[row], self.indptr[row + 1]):
                out[row][self.indices[k]] = self.data[k]
        return out

    def dot(self, other):
        m, n = self.shape
        # Dense vector
        if _bisinstance(other, _blist) and (_blen(other) == 0 or not _bisinstance(other[0], _blist)):
            if _blen(other) != n:
                raise ValueError("dimension mismatch")
            if _HAS_SKACCEL:
                y = bytearray(4 * m)
                _skacc.csr_dense_matvec(
                    _f32_bytes(self.data),
                    _i32_bytes(self.indices),
                    _i32_bytes(self.indptr),
                    _f32_bytes(other),
                    y,
                )
                return _bytes_to_f32(y)
            # Fallback: pure Python
            out = [0.0] * m
            for row in _brange(m):
                acc = 0.0
                for k in _brange(self.indptr[row], self.indptr[row + 1]):
                    acc += self.data[k] * other[self.indices[k]]
                out[row] = acc
            return out
        # Dense matrix
        if _bisinstance(other, _blist) and _blen(other) > 0 and _bisinstance(other[0], _blist):
            p = _blen(other[0])
            if _blen(other) != n:
                raise ValueError("dimension mismatch")
            flat_x = []
            for row in other:
                flat_x.extend(row)
            if _HAS_SKACCEL:
                y = bytearray(4 * m * p)
                _skacc.csr_dense_matmat(
                    _f32_bytes(self.data),
                    _i32_bytes(self.indices),
                    _i32_bytes(self.indptr),
                    _f32_bytes(flat_x),
                    p,
                    y,
                )
                flat_y = _bytes_to_f32(y)
                return [flat_y[i * p:(i + 1) * p] for i in _brange(m)]
            # Fallback
            out = [[0.0] * p for _ in _brange(m)]
            for row in _brange(m):
                for k in _brange(self.indptr[row], self.indptr[row + 1]):
                    col = self.indices[k]
                    v = self.data[k]
                    for j in _brange(p):
                        out[row][j] += v * other[col][j]
            return out
        raise TypeError("csr_matrix.dot: unsupported operand")

    def __matmul__(self, other):
        return self.dot(other)


class coo_matrix(_BaseSparse):
    """Coordinate-format sparse matrix.

    Construction:
        coo_matrix((data, (rows, cols)), shape=(m, n))
    """
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("coo_matrix: shape is required")
        data, rc = arg
        rows, cols = rc
        self.data = _blist(data)
        self.row  = _blist(rows)
        self.col  = _blist(cols)
        super().__init__(shape)

    def tocsr(self):
        m, n = self.shape
        nnz = _blen(self.data)
        if _HAS_SKACCEL:
            data_out    = bytearray(4 * nnz)
            indices_out = bytearray(4 * nnz)
            indptr_out  = bytearray(4 * (m + 1))
            _skacc.coo_to_csr(
                _i32_bytes(self.row),
                _i32_bytes(self.col),
                _f32_bytes(self.data),
                m, n,
                data_out, indices_out, indptr_out,
            )
            data    = _bytes_to_f32(data_out)
            ai = _array.array('i', _bytes(indices_out))
            ap = _array.array('i', _bytes(indptr_out))
            return csr_matrix((data, _blist(ai), _blist(ap)), shape=(m, n))
        # Pure-Python fallback (matches the Rust impl's algorithm)
        indptr = [0] * (m + 1)
        for r in self.row:
            indptr[r + 1] += 1
        for i in _brange(m):
            indptr[i + 1] += indptr[i]
        cursor = _blist(indptr[:m])
        data    = [0.0] * nnz
        indices = [0] * nnz
        for k in _brange(nnz):
            r = self.row[k]
            dst = cursor[r]
            cursor[r] = dst + 1
            indices[dst] = self.col[k]
            data[dst]    = self.data[k]
        return csr_matrix((data, indices, indptr), shape=(m, n))

    def toarray(self):
        return self.tocsr().toarray()


class csc_matrix(_BaseSparse):
    """Compressed Sparse Column — implemented as a csr_matrix on the transpose."""
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("csc_matrix: shape is required")
        data, indices, indptr = arg
        self.data    = _blist(data)
        self.indices = _blist(indices)
        self.indptr  = _blist(indptr)
        super().__init__(shape)

    def toarray(self):
        m, n = self.shape
        out = [[0.0] * n for _ in _brange(m)]
        for col in _brange(n):
            for k in _brange(self.indptr[col], self.indptr[col + 1]):
                out[self.indices[k]][col] = self.data[k]
        return out


def eye(n):
    data    = [1.0] * n
    indices = _blist(_brange(n))
    indptr  = _blist(_brange(n + 1))
    return csr_matrix((data, indices, indptr), shape=(n, n))


def diags(values):
    n = _blen(values)
    data    = _blist(values)
    indices = _blist(_brange(n))
    indptr  = _blist(_brange(n + 1))
    return csr_matrix((data, indices, indptr), shape=(n, n))


def vstack(blocks):
    if not blocks:
        raise ValueError("vstack requires at least one block")
    n = blocks[0].shape[1]
    data, indices, indptr = [], [], [0]
    m_total = 0
    for B in blocks:
        if B.shape[1] != n:
            raise ValueError("vstack: column count mismatch")
        if not _bisinstance(B, csr_matrix):
            raise TypeError("vstack: blocks must be csr_matrix")
        for row in _brange(B.shape[0]):
            for k in _brange(B.indptr[row], B.indptr[row + 1]):
                data.append(B.data[k])
                indices.append(B.indices[k])
            indptr.append(_blen(data))
        m_total += B.shape[0]
    return csr_matrix((data, indices, indptr), shape=(m_total, n))


def hstack(blocks):
    if not blocks:
        raise ValueError("hstack requires at least one block")
    m = blocks[0].shape[0]
    rows, cols, data = [], [], []
    col_off = 0
    for B in blocks:
        if B.shape[0] != m:
            raise ValueError("hstack: row count mismatch")
        if not _bisinstance(B, csr_matrix):
            raise TypeError("hstack: blocks must be csr_matrix")
        for row in _brange(B.shape[0]):
            for k in _brange(B.indptr[row], B.indptr[row + 1]):
                rows.append(row)
                cols.append(B.indices[k] + col_off)
                data.append(B.data[k])
        col_off += B.shape[1]
    return coo_matrix((data, (rows, cols)), shape=(m, col_off)).tocsr()


# Build a `sparse` namespace so callers write `scipy.sparse.csr_matrix(...)`.
class _SparseNamespace:
    csr_matrix = csr_matrix
    csc_matrix = csc_matrix
    coo_matrix = coo_matrix
    eye = staticmethod(eye)
    diags = staticmethod(diags)
    vstack = staticmethod(vstack)
    hstack = staticmethod(hstack)

sparse = _SparseNamespace()
