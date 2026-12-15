# sklearn -- lightweight NexusAI OS implementation for MicroPython bare-metal
#
# Estimators, preprocessing, pipelines, model selection and NXSK persistence.
# Constraints: MICROPY_FLOAT_IMPL_FLOAT (32-bit), MICROPY_LONGINT_IMPL_NONE,
#              no @property, no set(), no collections, no NumPy.
#
# Hardware acceleration:
#   When running inside the NexusAI OS kernel the _skaccel native module
#   exposes hot paths (e.g. logistic_grad). We try-import it and gate the
#   accelerated path behind _HAS_SKACCEL; the pure-Python fallback used on
#   the host CPython test runner produces identical numerical results.

# ─── builtins shadow guards ──────────────────────────────────────────────────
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

_INF = _bfloat('inf')

# ─── optional accelerator ────────────────────────────────────────────────────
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

import struct as _struct

_bytes = bytes


# MicroPython's array has neither tobytes() nor frombytes(): use bytes(a) and
# array(typecode, raw_bytes), which CPython reads the same way.  Until
# 2026-12-13 the accelerated tree-split and PCA paths used the two missing
# methods, raised AttributeError on the device and fell back to Python every
# time, unnoticed (the host has no _skaccel, so the branch never ran there).
def _f32_bytes(seq):
    values = [_bfloat(x) for x in seq]
    return _struct.pack('<' + _bstr(_blen(values)) + 'f', *values)


def _bytes_to_f32(buf):
    raw = buf if _bisinstance(buf, _bytes) else _bytes(buf)
    if _blen(raw) % 4:
        raise ValueError("float32 buffer length is not a multiple of four")
    return _blist(_struct.unpack('<' + _bstr(_blen(raw) // 4) + 'f', raw))


# ─── elementary math helpers ─────────────────────────────────────────────────

def _sqrt(x):
    if x <= 0.0:
        return 0.0
    # Starting at 1 for sub-unit inputs avoids the float32 underflow-to-zero
    # that made scaler fitting divide by zero on small-variance folds.
    s = _bfloat(x) if x >= 1.0 else 1.0
    for _ in _brange(40):
        s = (s + x / s) * 0.5
    return s


def _exp(x):
    if x > 88.0:
        return 1e38
    if x < -88.0:
        return 0.0
    # Range-reduce to keep series accurate
    k = 0
    while x > 0.5:
        x *= 0.5
        k += 1
    while x < -0.5:
        x *= 0.5
        k += 1
    s = 1.0
    t = 1.0
    for n in _brange(1, 25):
        t *= x / n
        s += t
        if _babs(t) < 1e-12:
            break
    for _ in _brange(k):
        s *= s
    return s


def _log(x):
    if x <= 0.0:
        return _bfloat('-inf')
    if x == 1.0:
        return 0.0
    # log(x) = 2 * atanh((x-1)/(x+1)), with range reduction
    m = 0
    while x > 2.0:
        x *= 0.5
        m += 1
    while x < 0.5:
        x *= 2.0
        m -= 1
    y = (x - 1.0) / (x + 1.0)
    s = y
    t = y
    y2 = y * y
    for k in _brange(1, 30):
        t *= y2
        s += t / (2 * k + 1)
    return 2.0 * s + m * 0.6931471805599453


def _sigmoid(x):
    if x >= 0.0:
        z = _exp(-x)
        return 1.0 / (1.0 + z)
    z = _exp(x)
    return z / (1.0 + z)


# ─── deterministic PRNG (xorshift32) keyed by random_state ───────────────────

class _Rng:
    """Tiny xorshift32 PRNG; deterministic given a seed."""

    def __init__(self, seed):
        if seed is None:
            seed = 1
        s = _bint(seed) & 0xFFFFFFFF
        if s == 0:
            s = 1
        self._s = s

    def _step(self):
        s = self._s
        s ^= (s << 13) & 0xFFFFFFFF
        s ^= (s >> 17) & 0xFFFFFFFF
        s ^= (s << 5) & 0xFFFFFFFF
        s &= 0xFFFFFFFF
        self._s = s
        return s

    def randint(self, hi):
        # uniform [0, hi)
        return self._step() % hi

    def random(self):
        # uniform [0, 1)
        return self._step() / 4294967296.0

    def shuffle(self, lst):
        # Fisher–Yates in-place
        n = _blen(lst)
        for i in _brange(n - 1, 0, -1):
            j = self.randint(i + 1)
            lst[i], lst[j] = lst[j], lst[i]


# ─── small dense matrix helpers (pure Python, no NumPy) ──────────────────────

def _is_2d_list(a):
    return _bisinstance(a, _blist) and _blen(a) > 0 and _bisinstance(a[0], _blist)


def _shape2d(a):
    if _blen(a) == 0:
        return 0, 0
    return _blen(a), _blen(a[0])


def _matvec(A, x):
    """A · x where A is m×n list-of-lists, x is length-n list."""
    return [_bsum(row[j] * x[j] for j in _brange(_blen(row))) for row in A]


def _matmat(A, B):
    """A · B where A is m×k, B is k×n."""
    m = _blen(A)
    k = _blen(A[0]) if m else 0
    n = _blen(B[0]) if k else 0
    out = [[0.0] * n for _ in _brange(m)]
    for i in _brange(m):
        for kk in _brange(k):
            v = A[i][kk]
            if v == 0.0:
                continue
            row_b = B[kk]
            row_o = out[i]
            for j in _brange(n):
                row_o[j] += v * row_b[j]
    return out


def _transpose(A):
    m = _blen(A)
    if m == 0:
        return []
    n = _blen(A[0])
    return [[A[i][j] for i in _brange(m)] for j in _brange(n)]


def _eye(n):
    return [[1.0 if i == j else 0.0 for j in _brange(n)] for i in _brange(n)]


def _solve(A, b):
    """Solve A x = b for square A (n×n) with partial-pivot Gauss elimination.

    A: list-of-lists (mutated), b: list (mutated). Returns x as a new list.
    """
    n = _blen(A)
    # Build augmented matrix
    M = [_blist(A[i]) + [b[i]] for i in _brange(n)]
    for col in _brange(n):
        # Pivot
        max_row = col
        max_val = _babs(M[col][col])
        for r in _brange(col + 1, n):
            v = _babs(M[r][col])
            if v > max_val:
                max_val = v
                max_row = r
        if max_val == 0.0:
            raise ValueError("singular matrix")
        if max_row != col:
            M[col], M[max_row] = M[max_row], M[col]
        # Eliminate below
        piv = M[col][col]
        for r in _brange(col + 1, n):
            f = M[r][col] / piv
            if f == 0.0:
                continue
            for c in _brange(col, n + 1):
                M[r][c] -= f * M[col][c]
    # Back-substitute
    x = [0.0] * n
    for i in _brange(n - 1, -1, -1):
        s = M[i][n]
        for j in _brange(i + 1, n):
            s -= M[i][j] * x[j]
        x[i] = s / M[i][i]
    return x


def _solve_matrix(A, B):
    """Solve A X = B where B is n×p; returns n×p matrix.

    Uses Gauss with multiple right-hand sides.
    """
    n = _blen(A)
    p = _blen(B[0]) if n else 0
    # Augmented matrix [A | B]
    M = [_blist(A[i]) + _blist(B[i]) for i in _brange(n)]
    for col in _brange(n):
        max_row = col
        max_val = _babs(M[col][col])
        for r in _brange(col + 1, n):
            v = _babs(M[r][col])
            if v > max_val:
                max_val = v
                max_row = r
        if max_val == 0.0:
            raise ValueError("singular matrix")
        if max_row != col:
            M[col], M[max_row] = M[max_row], M[col]
        piv = M[col][col]
        for r in _brange(col + 1, n):
            f = M[r][col] / piv
            if f == 0.0:
                continue
            for c in _brange(col, n + p):
                M[r][c] -= f * M[col][c]
    X = [[0.0] * p for _ in _brange(n)]
    for i in _brange(n - 1, -1, -1):
        for j in _brange(p):
            s = M[i][n + j]
            for k in _brange(i + 1, n):
                s -= M[i][k] * X[k][j]
            X[i][j] = s / M[i][i]
    return X


def _as_rows(X):
    """Table-like input as a list of row lists.

    Accepts what scripts actually pass (2026-12-13): the pandas shim's
    DataFrame, a list of tuples, a list of the numpy shim's 1-D arrays, or a
    Series / 1-D array of rows, or the numpy shim's 2-D array.  A list of
    lists is returned as is, uncopied.
    """
    inner = getattr(X, '_d', None)
    if _bisinstance(inner, dict) and hasattr(X, 'columns'):
        columns = [inner[name] for name in X.columns]
        count = _blen(columns[0]) if columns else 0
        return [[column[i] for column in columns] for i in _brange(count)]
    if _bisinstance(inner, _blist) and getattr(X, 'ndim', 1) == 2:
        count, width = X.shape                      # the numpy shim's 2-D array
        return [inner[i * width:(i + 1) * width] for i in _brange(count)]
    if _bisinstance(inner, _blist):
        X = inner
    elif not _bisinstance(X, _blist):
        X = _blist(X)
    if X and not _bisinstance(X[0], _blist):
        if _bisinstance(X[0], tuple) or _bisinstance(getattr(X[0], '_d', None), _blist):
            X = [_blist(getattr(row, '_d', row)) for row in X]
    return X


def _check_X(X):
    """Coerce X to a list-of-lists of floats. Returns (X, n_samples, n_features)."""
    X = _as_rows(X)
    if _blen(X) == 0:
        return [], 0, 0
    if not _bisinstance(X[0], _blist):
        # Treat as 1-D feature vectors of length 1? sklearn requires 2-D — raise.
        raise ValueError("X must be 2-D (list of feature-vector rows)")
    n = _blen(X)
    p = _blen(X[0])
    out = [[_bfloat(v) for v in row] for row in X]
    for row in out:
        if _blen(row) != p:
            raise ValueError("X has rows of inconsistent length")
    return out, n, p


def _check_y(y):
    if not _bisinstance(y, _blist):
        y = _blist(y)
    return [_bfloat(v) if not _bisinstance(v, _bint) else v for v in y]


# ─── linear_model ────────────────────────────────────────────────────────────

class LinearRegression:
    """Ordinary least squares linear regression.

    Closed form via normal equations: w = (X^T X)^-1 X^T y.
    Falls back to gradient descent if the normal equations are singular.
    """

    def __init__(self, fit_intercept=True):
        self.fit_intercept = fit_intercept
        self.coef_ = None
        self.intercept_ = 0.0

    def _augment(self, X):
        if self.fit_intercept:
            return [_blist(row) + [1.0] for row in X]
        return X

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        Xa = self._augment(X)
        pa = p + (1 if self.fit_intercept else 0)
        # Build X^T X (pa × pa) and X^T y (pa)
        XT = _transpose(Xa)
        XTX = _matmat(XT, Xa)
        XTy = _matvec(XT, y)
        try:
            w = _solve(XTX, XTy)
        except ValueError:
            # Gradient-descent fallback for ill-conditioned systems
            w = self._sgd_fit(Xa, y, pa)
        if self.fit_intercept:
            self.coef_ = w[:-1]
            self.intercept_ = w[-1]
        else:
            self.coef_ = w
            self.intercept_ = 0.0
        return self

    def _sgd_fit(self, X, y, p, lr=0.01, max_iter=2000):
        n = _blen(X)
        w = [0.0] * p
        for _ in _brange(max_iter):
            grad = [0.0] * p
            for i in _brange(n):
                pred = _bsum(X[i][j] * w[j] for j in _brange(p))
                err = pred - y[i]
                for j in _brange(p):
                    grad[j] += err * X[i][j]
            for j in _brange(p):
                w[j] -= lr * grad[j] / n
        return w

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.coef_ is None:
            raise RuntimeError("LinearRegression not fitted")
        out = [0.0] * n
        for i in _brange(n):
            s = self.intercept_
            for j in _brange(p):
                s += X[i][j] * self.coef_[j]
            out[i] = s
        return out


class Ridge:
    """L2-regularised linear regression: w = (X^T X + alpha I)^-1 X^T y."""

    def __init__(self, alpha=1.0, fit_intercept=True):
        self.alpha = alpha
        self.fit_intercept = fit_intercept
        self.coef_ = None
        self.intercept_ = 0.0

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        if self.fit_intercept:
            Xa = [_blist(row) + [1.0] for row in X]
            pa = p + 1
        else:
            Xa = X
            pa = p
        XT = _transpose(Xa)
        XTX = _matmat(XT, Xa)
        # alpha * I (don't regularise the intercept column)
        for i in _brange(p):
            XTX[i][i] += self.alpha
        XTy = _matvec(XT, y)
        w = _solve(XTX, XTy)
        if self.fit_intercept:
            self.coef_ = w[:-1]
            self.intercept_ = w[-1]
        else:
            self.coef_ = w
            self.intercept_ = 0.0
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.coef_ is None:
            raise RuntimeError("Ridge not fitted")
        out = [0.0] * n
        for i in _brange(n):
            s = self.intercept_
            for j in _brange(p):
                s += X[i][j] * self.coef_[j]
            out[i] = s
        return out


def _logistic_grad_py(X, y, w, n_features):
    """Pure-Python parity of _skaccel.logistic_grad."""
    n_samples = _blen(X) // n_features
    grad = [0.0] * n_features
    for i in _brange(n_samples):
        off = i * n_features
        z = 0.0
        for j in _brange(n_features):
            z += X[off + j] * w[j]
        s = _sigmoid(z)
        err = s - y[i]
        for j in _brange(n_features):
            grad[j] += err * X[off + j]
    return grad


def _logistic_grad(X_flat, y, w, n_features):
    """Dispatch to _skaccel if available, else Python."""
    if _HAS_SKACCEL and _HAS_ARRAY:
        grad_buf = bytearray(4 * n_features)
        try:
            _skacc.logistic_grad(
                _f32_bytes(X_flat),
                _f32_bytes(y),
                _f32_bytes(w),
                grad_buf,
                n_features,
            )
            return _bytes_to_f32(grad_buf)
        except Exception:
            pass  # fall through to Python
    return _logistic_grad_py(X_flat, y, w, n_features)


class LogisticRegression:
    """Binary + multinomial-OvR logistic regression with L2 regularisation.

    Trained via gradient descent on the negative log-likelihood. The C
    parameter is the inverse-regularisation strength: larger C → weaker
    regularisation, matching scikit-learn's convention.
    """

    def __init__(self, C=1.0, max_iter=100, lr=0.1, fit_intercept=True):
        self.C = C
        self.max_iter = max_iter
        self.lr = lr
        self.fit_intercept = fit_intercept
        self.coef_ = None
        self.intercept_ = 0.0
        self.classes_ = None

    def _augment_flat(self, X, n, p):
        """Flatten X (and append a 1.0 bias column if fit_intercept)."""
        if self.fit_intercept:
            flat = [0.0] * (n * (p + 1))
            for i in _brange(n):
                off = i * (p + 1)
                for j in _brange(p):
                    flat[off + j] = X[i][j]
                flat[off + p] = 1.0
            return flat, p + 1
        flat = [0.0] * (n * p)
        for i in _brange(n):
            off = i * p
            for j in _brange(p):
                flat[off + j] = X[i][j]
        return flat, p

    def _fit_binary(self, X_flat, y_bin, pa, n):
        """Gradient descent for one binary classifier; returns weight vec."""
        w = [0.0] * pa
        # alpha = 1 / C (L2 strength)
        alpha = 1.0 / self.C if self.C > 0.0 else 0.0
        for _ in _brange(self.max_iter):
            grad = _logistic_grad(X_flat, y_bin, w, pa)
            # Add L2 reg (skip bias if present)
            if alpha > 0.0:
                last = pa - 1 if self.fit_intercept else pa
                for j in _brange(last):
                    grad[j] += alpha * w[j]
            for j in _brange(pa):
                w[j] -= self.lr * grad[j] / n
        return w

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        # Determine class labels
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        seen = _bsorted(seen)
        self.classes_ = seen
        X_flat, pa = self._augment_flat(X, n, p)

        if _blen(seen) == 2:
            # Binary: encode positive class = seen[1]
            y_bin = [1.0 if _bint(v) == seen[1] else 0.0 for v in y]
            w = self._fit_binary(X_flat, y_bin, pa, n)
            if self.fit_intercept:
                self.coef_ = [w[:-1]]
                self.intercept_ = [w[-1]]
            else:
                self.coef_ = [w]
                self.intercept_ = [0.0]
        else:
            # OvR multinomial
            coefs = []
            inters = []
            for cls in seen:
                y_bin = [1.0 if _bint(v) == cls else 0.0 for v in y]
                w = self._fit_binary(X_flat, y_bin, pa, n)
                if self.fit_intercept:
                    coefs.append(w[:-1])
                    inters.append(w[-1])
                else:
                    coefs.append(w)
                    inters.append(0.0)
            self.coef_ = coefs
            self.intercept_ = inters
        return self

    def _decision(self, X):
        X, n, p = _check_X(X)
        if self.coef_ is None:
            raise RuntimeError("LogisticRegression not fitted")
        K = _blen(self.coef_)
        out = [[0.0] * K for _ in _brange(n)]
        for i in _brange(n):
            for k in _brange(K):
                s = self.intercept_[k]
                cw = self.coef_[k]
                for j in _brange(p):
                    s += X[i][j] * cw[j]
                out[i][k] = s
        return out

    def predict_proba(self, X):
        d = self._decision(X)
        n = _blen(d)
        K = _blen(d[0]) if n else 0
        if K == 1:
            # Binary: column 1 = sigmoid(decision), column 0 = 1 - col1
            out = [[0.0, 0.0] for _ in _brange(n)]
            for i in _brange(n):
                p1 = _sigmoid(d[i][0])
                out[i][0] = 1.0 - p1
                out[i][1] = p1
            return out
        out = [[0.0] * K for _ in _brange(n)]
        multinomial = getattr(self, '_host_multinomial', False)
        for i in _brange(n):
            if multinomial:
                largest = _bmax(d[i])
                row = [_exp(v - largest) for v in d[i]]
            else:
                # Device-trained multiclass models retain their original OvR
                # behavior; only host-exported multinomial weights use softmax.
                row = [_sigmoid(d[i][k]) for k in _brange(K)]
            tot = _bsum(row)
            if tot <= 0.0:
                tot = 1.0
            for k in _brange(K):
                out[i][k] = row[k] / tot
        return out

    def predict(self, X):
        proba = self.predict_proba(X)
        n = _blen(proba)
        out = [0] * n
        for i in _brange(n):
            best = 0
            best_v = proba[i][0]
            for k in _brange(1, _blen(proba[i])):
                if proba[i][k] > best_v:
                    best_v = proba[i][k]
                    best = k
            out[i] = self.classes_[best]
        return out


class SGDClassifier:
    """Stochastic gradient descent classifier for binary classification.

    loss: 'hinge' (linear SVM) or 'log_loss' (logistic regression).
    """

    def __init__(self, loss='hinge', alpha=0.0001, max_iter=10, lr=0.01,
                 random_state=None, fit_intercept=True):
        if loss not in ('hinge', 'log_loss'):
            raise ValueError("loss must be 'hinge' or 'log_loss'")
        self.loss = loss
        self.alpha = alpha
        self.max_iter = max_iter
        self.lr = lr
        self.random_state = random_state
        self.fit_intercept = fit_intercept
        self.coef_ = None
        self.intercept_ = 0.0
        self.classes_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        # Avoid set() per constraints — use sorted-unique loop
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        seen = _bsorted(seen)
        if _blen(seen) != 2:
            raise ValueError("SGDClassifier supports binary classification only")
        self.classes_ = seen
        # Encode -1 / +1 for hinge; 0/1 for log_loss
        if self.loss == 'hinge':
            y_enc = [1.0 if _bint(v) == seen[1] else -1.0 for v in y]
        else:
            y_enc = [1.0 if _bint(v) == seen[1] else 0.0 for v in y]

        rng = _Rng(self.random_state)
        w = [0.0] * p
        b = 0.0
        idx = _blist(_brange(n))
        for _ in _brange(self.max_iter):
            rng.shuffle(idx)
            for i in idx:
                z = b
                for j in _brange(p):
                    z += X[i][j] * w[j]
                if self.loss == 'hinge':
                    margin = y_enc[i] * z
                    if margin < 1.0:
                        for j in _brange(p):
                            w[j] += self.lr * (y_enc[i] * X[i][j] - self.alpha * w[j])
                        if self.fit_intercept:
                            b += self.lr * y_enc[i]
                    else:
                        for j in _brange(p):
                            w[j] -= self.lr * self.alpha * w[j]
                else:
                    s = _sigmoid(z)
                    err = s - y_enc[i]
                    for j in _brange(p):
                        w[j] -= self.lr * (err * X[i][j] + self.alpha * w[j])
                    if self.fit_intercept:
                        b -= self.lr * err
        self.coef_ = w
        self.intercept_ = b
        return self

    def decision_function(self, X):
        X, n, p = _check_X(X)
        if self.coef_ is None:
            raise RuntimeError("SGDClassifier not fitted")
        out = [0.0] * n
        for i in _brange(n):
            s = self.intercept_
            for j in _brange(p):
                s += X[i][j] * self.coef_[j]
            out[i] = s
        return out

    def predict(self, X):
        d = self.decision_function(X)
        return [self.classes_[1] if v >= 0.0 else self.classes_[0] for v in d]


class _LinearModelNS:
    LinearRegression = LinearRegression
    Ridge = Ridge
    LogisticRegression = LogisticRegression
    SGDClassifier = SGDClassifier


linear_model = _LinearModelNS()


# ─── svm.LinearSVC ───────────────────────────────────────────────────────────

class LinearSVC:
    """Squared-hinge primal SGD linear SVM (no kernel).

    Loss: max(0, 1 - y_i (w·x_i + b))^2 + (1 / (2C)) ||w||^2
    """

    def __init__(self, C=1.0, max_iter=1000, lr=0.001,
                 random_state=None, fit_intercept=True):
        self.C = C
        self.max_iter = max_iter
        self.lr = lr
        self.random_state = random_state
        self.fit_intercept = fit_intercept
        self.coef_ = None
        self.intercept_ = 0.0
        self.classes_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        seen = _bsorted(seen)
        if _blen(seen) != 2:
            raise ValueError("LinearSVC supports binary classification only")
        self.classes_ = seen
        y_enc = [1.0 if _bint(v) == seen[1] else -1.0 for v in y]

        rng = _Rng(self.random_state)
        w = [0.0] * p
        b = 0.0
        # alpha = 1 / (n * C)  — scaled per sample
        alpha = 1.0 / (n * self.C) if self.C > 0.0 else 0.0
        idx = _blist(_brange(n))
        for it in _brange(self.max_iter):
            rng.shuffle(idx)
            for i in idx:
                z = b
                for j in _brange(p):
                    z += X[i][j] * w[j]
                margin = 1.0 - y_enc[i] * z
                if margin > 0.0:
                    # ∂/∂w = -2 * margin * y_i * x_i + alpha * w
                    for j in _brange(p):
                        w[j] -= self.lr * (-2.0 * margin * y_enc[i] * X[i][j] + alpha * w[j])
                    if self.fit_intercept:
                        b -= self.lr * (-2.0 * margin * y_enc[i])
                else:
                    for j in _brange(p):
                        w[j] -= self.lr * alpha * w[j]
        self.coef_ = w
        self.intercept_ = b
        return self

    def decision_function(self, X):
        X, n, p = _check_X(X)
        if self.coef_ is None:
            raise RuntimeError("LinearSVC not fitted")
        out = [0.0] * n
        for i in _brange(n):
            s = self.intercept_
            for j in _brange(p):
                s += X[i][j] * self.coef_[j]
            out[i] = s
        return out

    def predict(self, X):
        d = self.decision_function(X)
        return [self.classes_[1] if v >= 0.0 else self.classes_[0] for v in d]


class _SvmNS:
    LinearSVC = LinearSVC


svm = _SvmNS()


# ─── preprocessing ───────────────────────────────────────────────────────────

class StandardScaler:
    """Zero-mean / unit-variance per-feature scaler."""

    def __init__(self):
        self.mean_ = None
        self.scale_ = None

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        if n == 0:
            self.mean_ = []
            self.scale_ = []
            return self
        means = [0.0] * p
        for row in X:
            for j in _brange(p):
                means[j] += row[j]
        for j in _brange(p):
            means[j] /= n
        var = [0.0] * p
        for row in X:
            for j in _brange(p):
                d = row[j] - means[j]
                var[j] += d * d
        for j in _brange(p):
            var[j] /= n
        scale = [0.0] * p
        for j in _brange(p):
            s = _sqrt(var[j])
            scale[j] = s if s > 0.0 else 1.0
        self.mean_ = means
        self.scale_ = scale
        return self

    def transform(self, X):
        X, n, p = _check_X(X)
        if self.mean_ is None:
            raise RuntimeError("StandardScaler not fitted")
        out = [[0.0] * p for _ in _brange(n)]
        for i in _brange(n):
            for j in _brange(p):
                out[i][j] = (X[i][j] - self.mean_[j]) / self.scale_[j]
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)

    def inverse_transform(self, X):
        X, n, p = _check_X(X)
        out = [[0.0] * p for _ in _brange(n)]
        for i in _brange(n):
            for j in _brange(p):
                out[i][j] = X[i][j] * self.scale_[j] + self.mean_[j]
        return out


class MinMaxScaler:
    """Scale features to a [min, max] range per feature."""

    def __init__(self, feature_range=(0.0, 1.0)):
        self.feature_range = feature_range
        self.data_min_ = None
        self.data_max_ = None
        self.scale_ = None
        self.min_ = None

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        if n == 0:
            self.data_min_ = []
            self.data_max_ = []
            self.scale_ = []
            self.min_ = []
            return self
        dmin = _blist(X[0])
        dmax = _blist(X[0])
        for row in X[1:]:
            for j in _brange(p):
                if row[j] < dmin[j]:
                    dmin[j] = row[j]
                if row[j] > dmax[j]:
                    dmax[j] = row[j]
        lo, hi = self.feature_range
        scale = [0.0] * p
        mn = [0.0] * p
        for j in _brange(p):
            rng = dmax[j] - dmin[j]
            if rng == 0.0:
                scale[j] = 1.0
                mn[j] = lo - dmin[j]
            else:
                scale[j] = (hi - lo) / rng
                mn[j] = lo - dmin[j] * scale[j]
        self.data_min_ = dmin
        self.data_max_ = dmax
        self.scale_ = scale
        self.min_ = mn
        return self

    def transform(self, X):
        X, n, p = _check_X(X)
        if self.scale_ is None:
            raise RuntimeError("MinMaxScaler not fitted")
        out = [[0.0] * p for _ in _brange(n)]
        for i in _brange(n):
            for j in _brange(p):
                out[i][j] = X[i][j] * self.scale_[j] + self.min_[j]
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)


class LabelEncoder:
    """Encode labels into [0, n_classes-1]."""

    def __init__(self):
        self.classes_ = None

    def fit(self, y):
        if not _bisinstance(y, _blist):
            y = _blist(y)
        seen = []
        for v in y:
            if v not in seen:
                seen.append(v)
        self.classes_ = _bsorted(seen)
        return self

    def transform(self, y):
        if self.classes_ is None:
            raise RuntimeError("LabelEncoder not fitted")
        idx = {v: i for i, v in _benumerate(self.classes_)}
        out = [0] * _blen(y)
        for i, v in _benumerate(y):
            if v not in idx:
                raise ValueError("y contains previously unseen label")
            out[i] = idx[v]
        return out

    def fit_transform(self, y):
        return self.fit(y).transform(y)

    def inverse_transform(self, y):
        return [self.classes_[_bint(v)] for v in y]


def _check_y_int(y):
    """Variant of _check_y for integer-label classifiers (no coercion)."""
    if not _bisinstance(y, _blist):
        y = _blist(y)
    return y


class _PreprocessingNS:
    StandardScaler = StandardScaler
    MinMaxScaler = MinMaxScaler
    LabelEncoder = LabelEncoder


preprocessing = _PreprocessingNS()


# ─── metrics ─────────────────────────────────────────────────────────────────

def accuracy_score(y_true, y_pred):
    n = _blen(y_true)
    if n == 0:
        return 0.0
    if _blen(y_pred) != n:
        raise ValueError("y_true / y_pred length mismatch")
    correct = 0
    for i in _brange(n):
        if y_true[i] == y_pred[i]:
            correct += 1
    return correct / n


def confusion_matrix(y_true, y_pred, labels=None):
    if _blen(y_true) != _blen(y_pred):
        raise ValueError("y_true / y_pred length mismatch")
    if labels is None:
        seen = []
        for v in y_true:
            if v not in seen:
                seen.append(v)
        for v in y_pred:
            if v not in seen:
                seen.append(v)
        labels = _bsorted(seen)
    idx = {l: i for i, l in _benumerate(labels)}
    K = _blen(labels)
    M = [[0] * K for _ in _brange(K)]
    for t, p in _bzip(y_true, y_pred):
        if t in idx and p in idx:
            M[idx[t]][idx[p]] += 1
    return M


def _binary_counts(y_true, y_pred, pos_label=1):
    tp = fp = fn = tn = 0
    for t, p in _bzip(y_true, y_pred):
        tp_t = (t == pos_label)
        pp_t = (p == pos_label)
        if tp_t and pp_t:
            tp += 1
        elif (not tp_t) and (not pp_t):
            tn += 1
        elif (not tp_t) and pp_t:
            fp += 1
        else:
            fn += 1
    return tp, fp, fn, tn


def precision_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0):
    if average == 'binary':
        tp, fp, _, _ = _binary_counts(y_true, y_pred, pos_label)
        denom = tp + fp
        return zero_division if denom == 0 else tp / denom
    if average == 'macro':
        seen = []
        for v in y_true:
            if v not in seen:
                seen.append(v)
        for v in y_pred:
            if v not in seen:
                seen.append(v)
        labels = _bsorted(seen)
        s = 0.0
        for lbl in labels:
            tp, fp, _, _ = _binary_counts(y_true, y_pred, lbl)
            denom = tp + fp
            s += zero_division if denom == 0 else tp / denom
        return s / _blen(labels) if labels else 0.0
    raise ValueError("unsupported average: " + _bstr(average))


def recall_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0):
    if average == 'binary':
        tp, _, fn, _ = _binary_counts(y_true, y_pred, pos_label)
        denom = tp + fn
        return zero_division if denom == 0 else tp / denom
    if average == 'macro':
        seen = []
        for v in y_true:
            if v not in seen:
                seen.append(v)
        for v in y_pred:
            if v not in seen:
                seen.append(v)
        labels = _bsorted(seen)
        s = 0.0
        for lbl in labels:
            tp, _, fn, _ = _binary_counts(y_true, y_pred, lbl)
            denom = tp + fn
            s += zero_division if denom == 0 else tp / denom
        return s / _blen(labels) if labels else 0.0
    raise ValueError("unsupported average: " + _bstr(average))


def f1_score(y_true, y_pred, average='binary', pos_label=1, zero_division=0.0):
    p = precision_score(y_true, y_pred, average, pos_label, zero_division)
    r = recall_score(y_true, y_pred, average, pos_label, zero_division)
    if (p + r) == 0:
        return zero_division
    return 2 * p * r / (p + r)


def roc_auc_score(y_true, y_score):
    """Binary trapezoidal AUC.

    y_true: 0/1 labels. y_score: continuous score for the positive class.
    """
    n = _blen(y_true)
    if n == 0 or _blen(y_score) != n:
        raise ValueError("y_true / y_score length mismatch")
    pairs = _bsorted(_blist(_bzip(y_score, y_true)), key=lambda p: -p[0])
    n_pos = _bsum(1 for v in y_true if v == 1)
    n_neg = n - n_pos
    if n_pos == 0 or n_neg == 0:
        # Undefined; sklearn raises but we return 0.5 as a safe default.
        return 0.5
    tp = 0
    fp = 0
    auc = 0.0
    prev_tp = 0
    prev_fp = 0
    prev_score = None
    # Iterate in sorted order, grouping ties
    i = 0
    while i < n:
        score_i = pairs[i][0]
        j = i
        while j < n and pairs[j][0] == score_i:
            if pairs[j][1] == 1:
                tp += 1
            else:
                fp += 1
            j += 1
        # Trapezoid between (prev_fp, prev_tp) and (fp, tp) in (FP, TP) space
        auc += (fp - prev_fp) * (tp + prev_tp) * 0.5
        prev_tp = tp
        prev_fp = fp
        i = j
    return auc / (n_pos * n_neg)


def mean_squared_error(y_true, y_pred):
    n = _blen(y_true)
    if n == 0 or _blen(y_pred) != n:
        raise ValueError("y_true / y_pred length mismatch")
    s = 0.0
    for i in _brange(n):
        d = y_true[i] - y_pred[i]
        s += d * d
    return s / n


def mean_absolute_error(y_true, y_pred):
    n = _blen(y_true)
    if n == 0 or _blen(y_pred) != n:
        raise ValueError("y_true / y_pred length mismatch")
    s = 0.0
    for i in _brange(n):
        s += _babs(y_true[i] - y_pred[i])
    return s / n


def r2_score(y_true, y_pred):
    n = _blen(y_true)
    if n == 0 or _blen(y_pred) != n:
        raise ValueError("y_true / y_pred length mismatch")
    mean_y = _bsum(y_true) / n
    ss_tot = 0.0
    ss_res = 0.0
    for i in _brange(n):
        ss_tot += (y_true[i] - mean_y) ** 2
        ss_res += (y_true[i] - y_pred[i]) ** 2
    if ss_tot == 0.0:
        return 0.0 if ss_res > 0.0 else 1.0
    return 1.0 - ss_res / ss_tot


class _MetricsNS:
    accuracy_score = staticmethod(accuracy_score)
    confusion_matrix = staticmethod(confusion_matrix)
    precision_score = staticmethod(precision_score)
    recall_score = staticmethod(recall_score)
    f1_score = staticmethod(f1_score)
    roc_auc_score = staticmethod(roc_auc_score)
    mean_squared_error = staticmethod(mean_squared_error)
    mean_absolute_error = staticmethod(mean_absolute_error)
    r2_score = staticmethod(r2_score)


metrics = _MetricsNS()


# ─── model_selection ─────────────────────────────────────────────────────────

def train_test_split(X, y=None, test_size=0.25, train_size=None, random_state=None,
                     shuffle=True):
    """Random train/test split. Accepts X as list-of-lists; y optional."""
    if not _bisinstance(X, _blist):
        X = _blist(X)
    n = _blen(X)
    if y is not None:
        if not _bisinstance(y, _blist):
            y = _blist(y)
        if _blen(y) != n:
            raise ValueError("X and y must have the same length")
    if 0.0 < test_size < 1.0:
        n_test = _bint(n * test_size + 0.5)
    else:
        n_test = _bint(test_size)
    if n_test < 0 or n_test > n:
        raise ValueError("test_size out of range")
    n_train = n - n_test
    idx = _blist(_brange(n))
    if shuffle:
        rng = _Rng(random_state)
        rng.shuffle(idx)
    train_idx = idx[:n_train]
    test_idx = idx[n_train:]
    X_train = [X[i] for i in train_idx]
    X_test = [X[i] for i in test_idx]
    if y is None:
        return X_train, X_test
    y_train = [y[i] for i in train_idx]
    y_test = [y[i] for i in test_idx]
    return X_train, X_test, y_train, y_test


class KFold:
    """K-fold cross-validation iterator."""

    def __init__(self, n_splits=5, shuffle=False, random_state=None):
        if n_splits < 2:
            raise ValueError("n_splits must be at least 2")
        self.n_splits = n_splits
        self.shuffle = shuffle
        self.random_state = random_state

    def get_n_splits(self, X=None, y=None):
        return self.n_splits

    def split(self, X, y=None):
        if not _bisinstance(X, _blist):
            X = _blist(X)
        n = _blen(X)
        if n < self.n_splits:
            raise ValueError("n_splits is greater than n_samples")
        idx = _blist(_brange(n))
        if self.shuffle:
            rng = _Rng(self.random_state)
            rng.shuffle(idx)
        # Fold sizes: first (n % k) folds have one extra sample
        k = self.n_splits
        base = n // k
        extra = n % k
        folds = []
        start = 0
        for i in _brange(k):
            sz = base + (1 if i < extra else 0)
            folds.append(idx[start:start + sz])
            start += sz
        out = []
        for i in _brange(k):
            test_idx = folds[i]
            train_idx = []
            for j in _brange(k):
                if j != i:
                    train_idx.extend(folds[j])
            out.append((train_idx, test_idx))
        return out


class _ModelSelectionNS:
    train_test_split = staticmethod(train_test_split)
    KFold = KFold


model_selection = _ModelSelectionNS()


# ─── tree internals ──────────────────────────────────────────────────────────
#
# Trees are stored as parallel arrays. Each node is described by:
#   feature[k]   — split feature, or -1 for a leaf
#   threshold[k] — split threshold (unused for leaves)
#   left[k]      — index of left child, or -1 if leaf
#   right[k]     — index of right child, or -1 if leaf
#   value[k]     — leaf prediction (regression: scalar; classification:
#                   list of class probabilities)
#   n_samples[k] — number of training samples falling into this node
#   impurity[k]  — node impurity at split time (for feature_importances_)
#
# The tree-grower is shared between regressor and classifier; the only
# differences are (a) impurity (Gini/entropy vs. MSE), (b) leaf value, and
# (c) presence of n_classes.


def _log2(x):
    """Scalar log2 for positive x."""
    return _log(x) / 0.6931471805599453


def _gini_impurity(counts, n):
    if n == 0:
        return 0.0
    s = 0.0
    for c in counts:
        if c > 0:
            p = c / n
            s += p * p
    return 1.0 - s


def _entropy_impurity(counts, n):
    if n == 0:
        return 0.0
    s = 0.0
    for c in counts:
        if c > 0:
            p = c / n
            s -= p * _log2(p)
    return s


def _mse_impurity(sum_y, sum_y2, n):
    if n == 0:
        return 0.0
    mean = sum_y / n
    var = sum_y2 / n - mean * mean
    if var < 0.0:
        var = 0.0
    return var


# Map criterion-name → integer code matching the Rust accelerator.
_CRITERION_CODE = {'gini': 0, 'entropy': 1, 'mse': 2, 'squared_error': 2}


def _node_impurity_py(indices, y, criterion_code, n_classes):
    n = _blen(indices)
    if criterion_code == 2:
        sy = 0.0
        sy2 = 0.0
        for idx in indices:
            v = y[idx]
            sy += v
            sy2 += v * v
        return _mse_impurity(sy, sy2, n)
    counts = [0] * n_classes
    for idx in indices:
        counts[_bint(y[idx])] += 1
    if criterion_code == 0:
        return _gini_impurity(counts, n)
    return _entropy_impurity(counts, n)


def _best_split_py(X, y, indices, n_features, feature_subset, criterion_code,
                   n_classes):
    """Pure-Python equivalent of _skaccel.tree_best_split, with optional
    feature_subset (used by random forests).

    Returns (best_feature, best_threshold, best_gain). best_feature is None
    if no positive-gain split exists.
    """
    n = _blen(indices)
    if n < 2:
        return None, 0.0, 0.0

    # Parent stats
    if criterion_code == 2:
        total_sy = 0.0
        total_sy2 = 0.0
        for idx in indices:
            v = y[idx]
            total_sy += v
            total_sy2 += v * v
        parent_imp = _mse_impurity(total_sy, total_sy2, n)
        total_counts = None
    else:
        total_counts = [0] * n_classes
        for idx in indices:
            total_counts[_bint(y[idx])] += 1
        if criterion_code == 0:
            parent_imp = _gini_impurity(total_counts, n)
        else:
            parent_imp = _entropy_impurity(total_counts, n)

    best_gain = 0.0
    best_feature = None
    best_threshold = 0.0

    feats = feature_subset if feature_subset is not None else _brange(n_features)

    for f in feats:
        # Sort indices by X[idx][f]
        sorted_idx = _bsorted(indices, key=lambda ii: X[ii][f])
        if criterion_code == 2:
            left_sy = 0.0
            left_sy2 = 0.0
        else:
            left_counts = [0] * n_classes

        for k in _brange(n - 1):
            cur_i = sorted_idx[k]
            nxt_i = sorted_idx[k + 1]
            yv = y[cur_i]
            if criterion_code == 2:
                left_sy += yv
                left_sy2 += yv * yv
            else:
                left_counts[_bint(yv)] += 1
            cv = X[cur_i][f]
            nv = X[nxt_i][f]
            if cv == nv:
                continue
            n_left = k + 1
            n_right = n - n_left
            if criterion_code == 2:
                imp_left = _mse_impurity(left_sy, left_sy2, n_left)
                imp_right = _mse_impurity(total_sy - left_sy,
                                           total_sy2 - left_sy2,
                                           n_right)
            else:
                right_counts = [total_counts[c] - left_counts[c]
                                 for c in _brange(n_classes)]
                if criterion_code == 0:
                    imp_left = _gini_impurity(left_counts, n_left)
                    imp_right = _gini_impurity(right_counts, n_right)
                else:
                    imp_left = _entropy_impurity(left_counts, n_left)
                    imp_right = _entropy_impurity(right_counts, n_right)
            weighted = (n_left / n) * imp_left + (n_right / n) * imp_right
            gain = parent_imp - weighted
            if gain > best_gain:
                best_gain = gain
                best_feature = f
                best_threshold = 0.5 * (cv + nv)

    return best_feature, best_threshold, best_gain


def _best_split(X, y, indices, n_features, feature_subset, criterion_code,
                n_classes):
    """Dispatch: prefer _skaccel.tree_best_split when no feature_subset is
    set (the accelerator scans every feature). For subsets we fall through
    to Python, since the v1 accelerator does not take a feature mask.
    """
    if (_HAS_SKACCEL and _HAS_ARRAY and feature_subset is None
            and _blen(indices) >= 2):
        # Build flat X buffer and y buffer as float32 byte slices.
        # Avoid the cost when n is tiny — skaccel call has a fixed setup
        # overhead.
        if _blen(indices) >= 8:
            try:
                n_samples_total = _blen(X)
                flat = [0.0] * (n_samples_total * n_features)
                for i in _brange(n_samples_total):
                    off = i * n_features
                    for j in _brange(n_features):
                        flat[off + j] = X[i][j]
                y_buf = [_bfloat(v) for v in y]
                idx_buf = bytearray(4 * _blen(indices))
                if _HAS_ARRAY:
                    a = _array.array('i', [_bint(v) for v in indices])
                    idx_buf = _bytes(a)
                out_buf = bytearray(12)
                _skacc.tree_best_split(
                    _f32_bytes(flat),
                    _f32_bytes(y_buf),
                    idx_buf,
                    n_features,
                    criterion_code,
                    n_classes,
                    out_buf,
                )
                # Unpack 3 × u32 from out_buf
                u = _array.array('I', _bytes(out_buf))
                feat_u32 = u[0]
                if feat_u32 == 0xFFFFFFFF:
                    return None, 0.0, 0.0
                # Convert u32 → f32
                fbits = _array.array('I', [u[1]])
                gbits = _array.array('I', [u[2]])
                fb = _array.array('f', _bytes(fbits))
                gb = _array.array('f', _bytes(gbits))
                return _bint(feat_u32), _bfloat(fb[0]), _bfloat(gb[0])
            except Exception:
                pass  # fall through
    return _best_split_py(X, y, indices, n_features, feature_subset,
                          criterion_code, n_classes)


class _Tree:
    """Parallel-array storage for a single CART tree."""

    def __init__(self):
        self.feature = []     # int per node, -1 for leaves
        self.threshold = []   # float per node
        self.left = []        # int per node
        self.right = []       # int per node
        self.value = []       # leaf prediction (scalar or list)
        self.n_node_samples = []
        self.impurity = []
        self.n_features = 0

    def _add(self, feature, threshold, left, right, value, n_samples,
             impurity):
        self.feature.append(feature)
        self.threshold.append(threshold)
        self.left.append(left)
        self.right.append(right)
        self.value.append(value)
        self.n_node_samples.append(n_samples)
        self.impurity.append(impurity)
        return _blen(self.feature) - 1

    def _predict_one(self, x):
        if getattr(self, '_host_float32', False):
            x = _bytes_to_f32(_f32_bytes(x))
        node = 0
        for _ in _brange(_blen(self.feature)):
            if node < 0 or node >= _blen(self.feature):
                raise RuntimeError("malformed tree child index")
            if self.feature[node] == -1:
                return self.value[node]
            if x[self.feature[node]] <= self.threshold[node]:
                node = self.left[node]
            else:
                node = self.right[node]
        raise RuntimeError("malformed tree has no terminating leaf")


def _make_leaf(tree, indices, y, criterion_code, n_classes, impurity):
    n = _blen(indices)
    if criterion_code == 2:
        # Regression leaf: mean of y
        s = 0.0
        for idx in indices:
            s += y[idx]
        val = s / n if n > 0 else 0.0
    else:
        # Classification leaf: per-class probabilities
        counts = [0] * n_classes
        for idx in indices:
            counts[_bint(y[idx])] += 1
        if n > 0:
            val = [c / n for c in counts]
        else:
            val = [0.0] * n_classes
    return tree._add(-1, 0.0, -1, -1, val, n, impurity)


def _grow_tree(X, y, n_features, criterion_code, n_classes, max_depth,
               min_samples_split, max_features, rng):
    """Recursive CART grower. Returns a populated _Tree."""
    tree = _Tree()
    tree.n_features = n_features
    n_total = _blen(X)
    root_indices = _blist(_brange(n_total))

    # Iterative growth with a stack so we don't blow the recursion budget on
    # deep trees in MicroPython.
    # Each entry: (parent_node_idx, child_slot, indices, depth)
    # child_slot = 0 → root, 1 → left child of parent, 2 → right child
    stack = [(None, 0, root_indices, 0)]

    while _blen(stack) > 0:
        parent, slot, indices, depth = stack.pop()
        n = _blen(indices)

        # Compute parent impurity
        imp = _node_impurity_py(indices, y, criterion_code, n_classes)

        # Stopping criteria
        stop = False
        if max_depth is not None and depth >= max_depth:
            stop = True
        if n < min_samples_split:
            stop = True
        if imp == 0.0:
            stop = True

        feature_subset = None
        if not stop and max_features is not None and max_features < n_features:
            # Choose a random subset of features without replacement.
            all_feats = _blist(_brange(n_features))
            rng.shuffle(all_feats)
            feature_subset = all_feats[:max_features]

        if stop:
            node_idx = _make_leaf(tree, indices, y, criterion_code,
                                   n_classes, imp)
        else:
            feat, thr, gain = _best_split(X, y, indices, n_features,
                                           feature_subset, criterion_code,
                                           n_classes)
            if feat is None or gain <= 0.0:
                node_idx = _make_leaf(tree, indices, y, criterion_code,
                                       n_classes, imp)
            else:
                # Split indices
                left_idx = []
                right_idx = []
                for ii in indices:
                    if X[ii][feat] <= thr:
                        left_idx.append(ii)
                    else:
                        right_idx.append(ii)
                if _blen(left_idx) == 0 or _blen(right_idx) == 0:
                    node_idx = _make_leaf(tree, indices, y, criterion_code,
                                           n_classes, imp)
                else:
                    # Reserve this internal node now; children fill in later.
                    node_idx = tree._add(feat, thr, -1, -1, None, n, imp)
                    stack.append((node_idx, 2, right_idx, depth + 1))
                    stack.append((node_idx, 1, left_idx, depth + 1))

        if parent is not None:
            if slot == 1:
                tree.left[parent] = node_idx
            else:
                tree.right[parent] = node_idx

    return tree


def _tree_feature_importances(tree, n_features):
    """Sum (n_samples * impurity_decrease) per feature, then normalise."""
    importances = [0.0] * n_features
    for k in _brange(_blen(tree.feature)):
        f = tree.feature[k]
        if f == -1:
            continue
        # Weighted impurity decrease = N_t * imp - N_left * imp_left - N_right * imp_right
        l = tree.left[k]
        r = tree.right[k]
        nt = tree.n_node_samples[k]
        nl = tree.n_node_samples[l]
        nr = tree.n_node_samples[r]
        decrease = (nt * tree.impurity[k]
                     - nl * tree.impurity[l]
                     - nr * tree.impurity[r])
        if decrease > 0.0:
            importances[f] += decrease
    total = _bsum(importances)
    if total > 0.0:
        return [v / total for v in importances]
    return importances


# ─── tree.DecisionTreeClassifier / DecisionTreeRegressor ─────────────────────


class DecisionTreeClassifier:
    """CART classifier (Gini or entropy)."""

    def __init__(self, max_depth=None, min_samples_split=2, criterion='gini',
                 max_features=None, random_state=None):
        if criterion not in ('gini', 'entropy'):
            raise ValueError("criterion must be 'gini' or 'entropy'")
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.criterion = criterion
        self.max_features = max_features
        self.random_state = random_state
        self._tree = None
        self.classes_ = None
        self.n_features_ = 0
        self.feature_importances_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        # Class labels (sorted, deduplicated).
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        self.classes_ = _bsorted(seen)
        # Encode y as integer class indices in {0, ..., n_classes-1}
        cls_idx = {c: i for i, c in _benumerate(self.classes_)}
        y_enc = [cls_idx[_bint(v)] for v in y]
        self.n_features_ = p
        rng = _Rng(self.random_state)
        self._tree = _grow_tree(X, y_enc, p, _CRITERION_CODE[self.criterion],
                                 _blen(self.classes_),
                                 self.max_depth, self.min_samples_split,
                                 self.max_features, rng)
        self.feature_importances_ = _tree_feature_importances(self._tree, p)
        return self

    def predict_proba(self, X):
        X, n, p = _check_X(X)
        if self._tree is None:
            raise RuntimeError("DecisionTreeClassifier not fitted")
        out = []
        for row in X:
            out.append(_blist(self._tree._predict_one(row)))
        return out

    def predict(self, X):
        proba = self.predict_proba(X)
        out = [0] * _blen(proba)
        for i, row in _benumerate(proba):
            best = 0
            best_v = row[0]
            for k in _brange(1, _blen(row)):
                if row[k] > best_v:
                    best_v = row[k]
                    best = k
            out[i] = self.classes_[best]
        return out


class DecisionTreeRegressor:
    """CART regressor (MSE)."""

    def __init__(self, max_depth=None, min_samples_split=2,
                 criterion='squared_error', max_features=None,
                 random_state=None):
        if criterion not in ('squared_error', 'mse'):
            raise ValueError("criterion must be 'squared_error' or 'mse'")
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.criterion = criterion
        self.max_features = max_features
        self.random_state = random_state
        self._tree = None
        self.n_features_ = 0
        self.feature_importances_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        # Cast all y → float
        y_f = [_bfloat(v) for v in y]
        self.n_features_ = p
        rng = _Rng(self.random_state)
        self._tree = _grow_tree(X, y_f, p, 2, 0,
                                 self.max_depth, self.min_samples_split,
                                 self.max_features, rng)
        self.feature_importances_ = _tree_feature_importances(self._tree, p)
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self._tree is None:
            raise RuntimeError("DecisionTreeRegressor not fitted")
        return [self._tree._predict_one(row) for row in X]


class _TreeNS:
    DecisionTreeClassifier = DecisionTreeClassifier
    DecisionTreeRegressor = DecisionTreeRegressor


tree = _TreeNS()


# ─── ensemble: Random Forests ────────────────────────────────────────────────


def _resolve_max_features(spec, n_features):
    """sklearn-style max_features → integer count."""
    if spec is None:
        return n_features
    if _bisinstance(spec, _bint):
        return _bmax(1, _bmin(spec, n_features))
    if spec == 'sqrt':
        v = _bint(_sqrt(_bfloat(n_features)) + 0.5)
        return _bmax(1, v)
    if spec == 'log2':
        if n_features <= 1:
            return 1
        v = _bint(_log2(_bfloat(n_features)) + 0.5)
        return _bmax(1, v)
    raise ValueError("invalid max_features: " + _bstr(spec))


def _bootstrap_indices(n, rng):
    """Sample n indices with replacement from [0, n)."""
    return [rng.randint(n) for _ in _brange(n)]


class RandomForestClassifier:
    """Bagging classifier: bootstrap samples + random feature subsets."""

    def __init__(self, n_estimators=100, max_depth=None,
                 min_samples_split=2, criterion='gini',
                 max_features='sqrt', random_state=None, bootstrap=True):
        if criterion not in ('gini', 'entropy'):
            raise ValueError("criterion must be 'gini' or 'entropy'")
        self.n_estimators = n_estimators
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.criterion = criterion
        self.max_features = max_features
        self.random_state = random_state
        self.bootstrap = bootstrap
        self.estimators_ = None
        self.classes_ = None
        self.n_features_ = 0
        self.feature_importances_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        self.classes_ = _bsorted(seen)
        self.n_features_ = p
        max_feats = _resolve_max_features(self.max_features, p)
        rng = _Rng(self.random_state)
        self.estimators_ = []
        # Average of per-tree feature importances
        agg_imp = [0.0] * p
        for t in _brange(self.n_estimators):
            if self.bootstrap:
                bidx = _bootstrap_indices(n, rng)
                Xb = [X[i] for i in bidx]
                yb = [y[i] for i in bidx]
            else:
                Xb = X
                yb = y
            # Each tree gets its own deterministic seed derived from the rng
            tree_seed = rng.randint(2 ** 31)
            est = DecisionTreeClassifier(
                max_depth=self.max_depth,
                min_samples_split=self.min_samples_split,
                criterion=self.criterion,
                max_features=max_feats,
                random_state=tree_seed,
            )
            est.fit(Xb, yb)
            self.estimators_.append(est)
            for j in _brange(p):
                agg_imp[j] += est.feature_importances_[j]
        # Normalise
        s = _bsum(agg_imp)
        if s > 0.0:
            self.feature_importances_ = [v / s for v in agg_imp]
        else:
            self.feature_importances_ = agg_imp
        return self

    def predict_proba(self, X):
        X, n, p = _check_X(X)
        if self.estimators_ is None:
            raise RuntimeError("RandomForestClassifier not fitted")
        K = _blen(self.classes_)
        # Build per-tree class lookup so we can align predictions when a
        # bootstrap miss left a class out of an individual tree.
        out = [[0.0] * K for _ in _brange(n)]
        for est in self.estimators_:
            tree_classes = est.classes_
            tree_proba = est.predict_proba(X)
            # Map est class index → forest class index.
            mapping = [self.classes_.index(c) for c in tree_classes]
            for i in _brange(n):
                for k in _brange(_blen(tree_classes)):
                    out[i][mapping[k]] += tree_proba[i][k]
        denom = _bfloat(_blen(self.estimators_))
        if denom > 0.0:
            for row in out:
                for k in _brange(K):
                    row[k] /= denom
        return out

    def predict(self, X):
        proba = self.predict_proba(X)
        out = [0] * _blen(proba)
        for i, row in _benumerate(proba):
            best = 0
            best_v = row[0]
            for k in _brange(1, _blen(row)):
                if row[k] > best_v:
                    best_v = row[k]
                    best = k
            out[i] = self.classes_[best]
        return out


class RandomForestRegressor:
    """Bagging regressor: average tree predictions."""

    def __init__(self, n_estimators=100, max_depth=None,
                 min_samples_split=2, max_features=None,
                 random_state=None, bootstrap=True):
        self.n_estimators = n_estimators
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.max_features = max_features
        self.random_state = random_state
        self.bootstrap = bootstrap
        self.estimators_ = None
        self.n_features_ = 0
        self.feature_importances_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        self.n_features_ = p
        max_feats = _resolve_max_features(self.max_features, p)
        rng = _Rng(self.random_state)
        self.estimators_ = []
        agg_imp = [0.0] * p
        for t in _brange(self.n_estimators):
            if self.bootstrap:
                bidx = _bootstrap_indices(n, rng)
                Xb = [X[i] for i in bidx]
                yb = [y[i] for i in bidx]
            else:
                Xb = X
                yb = y
            tree_seed = rng.randint(2 ** 31)
            est = DecisionTreeRegressor(
                max_depth=self.max_depth,
                min_samples_split=self.min_samples_split,
                max_features=max_feats,
                random_state=tree_seed,
            )
            est.fit(Xb, yb)
            self.estimators_.append(est)
            for j in _brange(p):
                agg_imp[j] += est.feature_importances_[j]
        s = _bsum(agg_imp)
        if s > 0.0:
            self.feature_importances_ = [v / s for v in agg_imp]
        else:
            self.feature_importances_ = agg_imp
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.estimators_ is None:
            raise RuntimeError("RandomForestRegressor not fitted")
        out = [0.0] * n
        for est in self.estimators_:
            preds = est.predict(X)
            for i in _brange(n):
                out[i] += preds[i]
        denom = _bfloat(_blen(self.estimators_))
        if denom > 0.0:
            return [v / denom for v in out]
        return out


# ─── ensemble: Gradient Boosting ─────────────────────────────────────────────


class GradientBoostingRegressor:
    """Gradient boosting with squared-error loss.

    Functional gradient descent: each round fits a small regression tree to
    the negative gradient (residuals) of the squared-error loss.
    """

    def __init__(self, loss='squared_error', n_estimators=100,
                 learning_rate=0.1, max_depth=3, min_samples_split=2,
                 random_state=None):
        if loss not in ('squared_error', 'mse'):
            raise ValueError("loss must be 'squared_error'")
        self.loss = loss
        self.n_estimators = n_estimators
        self.learning_rate = learning_rate
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.random_state = random_state
        self.init_ = 0.0
        self.estimators_ = None
        self.n_features_ = 0
        self.feature_importances_ = None
        self.train_score_ = None  # per-round MSE for diagnostics

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        self.n_features_ = p
        # Init prediction = mean(y)
        self.init_ = _bsum(_bfloat(v) for v in y) / n if n > 0 else 0.0
        F = [self.init_] * n  # current model prediction per training sample
        rng = _Rng(self.random_state)
        self.estimators_ = []
        agg_imp = [0.0] * p
        scores = []
        for t in _brange(self.n_estimators):
            # Negative gradient of squared error = y - F
            residual = [_bfloat(y[i]) - F[i] for i in _brange(n)]
            tree_seed = rng.randint(2 ** 31)
            est = DecisionTreeRegressor(
                max_depth=self.max_depth,
                min_samples_split=self.min_samples_split,
                random_state=tree_seed,
            )
            est.fit(X, residual)
            self.estimators_.append(est)
            preds = est.predict(X)
            for i in _brange(n):
                F[i] += self.learning_rate * preds[i]
            for j in _brange(p):
                agg_imp[j] += est.feature_importances_[j]
            # Track training MSE for the diagnostic
            mse = 0.0
            for i in _brange(n):
                d = _bfloat(y[i]) - F[i]
                mse += d * d
            scores.append(mse / n if n > 0 else 0.0)
        s = _bsum(agg_imp)
        if s > 0.0:
            self.feature_importances_ = [v / s for v in agg_imp]
        else:
            self.feature_importances_ = agg_imp
        self.train_score_ = scores
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.estimators_ is None:
            raise RuntimeError("GradientBoostingRegressor not fitted")
        out = [self.init_] * n
        for est in self.estimators_:
            preds = est.predict(X)
            for i in _brange(n):
                out[i] += self.learning_rate * preds[i]
        return out


class GradientBoostingClassifier:
    """Gradient boosting with binary log-loss.

    Predicts log-odds; converts to probability via sigmoid. Each round fits
    a regression tree to the negative gradient of log-loss (= y - sigmoid(F)).
    """

    def __init__(self, n_estimators=100, learning_rate=0.1, max_depth=3,
                 min_samples_split=2, random_state=None):
        self.n_estimators = n_estimators
        self.learning_rate = learning_rate
        self.max_depth = max_depth
        self.min_samples_split = min_samples_split
        self.random_state = random_state
        self.init_ = 0.0
        self.estimators_ = None
        self.classes_ = None
        self.n_features_ = 0
        self.feature_importances_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        seen = _bsorted(seen)
        if _blen(seen) != 2:
            raise ValueError("GradientBoostingClassifier supports binary "
                             "classification only (got "
                             + _bstr(_blen(seen)) + " classes)")
        self.classes_ = seen
        # Encode positive class = seen[1]
        y_bin = [1.0 if _bint(v) == seen[1] else 0.0 for v in y]
        # Initial log-odds (Bernoulli MLE): log(p / (1-p))
        pos = _bsum(y_bin)
        if pos == 0.0:
            self.init_ = -10.0
        elif pos == n:
            self.init_ = 10.0
        else:
            pp = pos / n
            self.init_ = _log(pp / (1.0 - pp))
        F = [self.init_] * n
        self.n_features_ = p
        rng = _Rng(self.random_state)
        self.estimators_ = []
        agg_imp = [0.0] * p
        for t in _brange(self.n_estimators):
            # Negative gradient of log-loss = y - sigmoid(F)
            residual = [y_bin[i] - _sigmoid(F[i]) for i in _brange(n)]
            tree_seed = rng.randint(2 ** 31)
            est = DecisionTreeRegressor(
                max_depth=self.max_depth,
                min_samples_split=self.min_samples_split,
                random_state=tree_seed,
            )
            est.fit(X, residual)
            self.estimators_.append(est)
            preds = est.predict(X)
            for i in _brange(n):
                F[i] += self.learning_rate * preds[i]
            for j in _brange(p):
                agg_imp[j] += est.feature_importances_[j]
        s = _bsum(agg_imp)
        if s > 0.0:
            self.feature_importances_ = [v / s for v in agg_imp]
        else:
            self.feature_importances_ = agg_imp
        return self

    def _decision_function(self, X):
        X, n, p = _check_X(X)
        if self.estimators_ is None:
            raise RuntimeError("GradientBoostingClassifier not fitted")
        out = [self.init_] * n
        for est in self.estimators_:
            preds = est.predict(X)
            for i in _brange(n):
                out[i] += self.learning_rate * preds[i]
        return out

    def predict_proba(self, X):
        d = self._decision_function(X)
        n = _blen(d)
        out = [[0.0, 0.0] for _ in _brange(n)]
        for i in _brange(n):
            p1 = _sigmoid(d[i])
            out[i][0] = 1.0 - p1
            out[i][1] = p1
        return out

    def predict(self, X):
        proba = self.predict_proba(X)
        return [self.classes_[1] if row[1] >= 0.5 else self.classes_[0]
                for row in proba]


class _EnsembleNS:
    RandomForestClassifier = RandomForestClassifier
    RandomForestRegressor = RandomForestRegressor
    GradientBoostingClassifier = GradientBoostingClassifier
    GradientBoostingRegressor = GradientBoostingRegressor


ensemble = _EnsembleNS()


# ─── decomposition: PCA / TruncatedSVD ───────────────────────────────────────
#
# Both share a common power-iteration engine. PCA centers the data and finds
# the dominant principal directions of the centered covariance; TruncatedSVD
# does the same on the raw input (which is what scipy.sparse-style truncated
# SVD expects). When _skaccel is available we dispatch the inner X^T X b
# multiplication to it; otherwise we use a pure-Python fallback that gives
# bit-identical results.


def _flatten_2d(X, n, p):
    """Flatten an n×p list-of-lists into a length-(n·p) row-major list."""
    flat = [0.0] * (n * p)
    for i in _brange(n):
        off = i * p
        row = X[i]
        for j in _brange(p):
            flat[off + j] = _bfloat(row[j])
    return flat


def _power_iter_py(X_flat, b, n_features):
    """Pure-Python parity of _skaccel.pca_power_iter.

    Performs one step of b' = X^T X b normalised, returning λ ≈ b · X^T X b.
    Mutates `b` in place.
    """
    n_total = _blen(X_flat)
    n_samples = n_total // n_features
    # t = X b
    t = [0.0] * n_samples
    for i in _brange(n_samples):
        off = i * n_features
        s = 0.0
        for j in _brange(n_features):
            s += X_flat[off + j] * b[j]
        t[i] = s
    # c = X^T t
    c = [0.0] * n_features
    for i in _brange(n_samples):
        off = i * n_features
        ti = t[i]
        if ti == 0.0:
            continue
        for j in _brange(n_features):
            c[j] += ti * X_flat[off + j]
    # λ = b · c
    lam = 0.0
    for j in _brange(n_features):
        lam += b[j] * c[j]
    # Normalise c → b
    norm2 = 0.0
    for v in c:
        norm2 += v * v
    if norm2 == 0.0:
        for j in _brange(n_features):
            b[j] = 0.0
        return 0.0
    norm = _sqrt(norm2)
    inv = 1.0 / norm if norm > 0.0 else 0.0
    for j in _brange(n_features):
        b[j] = c[j] * inv
    return lam


def _power_iter(X_flat, b, n_features):
    """Dispatch a single power-iteration step. Returns λ."""
    if _HAS_SKACCEL and _HAS_ARRAY:
        try:
            b_buf = bytearray(_bytes(_array.array('f', b)))
            lam_buf = bytearray(4)
            _skacc.pca_power_iter(
                _f32_bytes(X_flat),
                b_buf,
                lam_buf,
                n_features,
            )
            new_b = _bytes_to_f32(b_buf)
            for j in _brange(n_features):
                b[j] = new_b[j]
            lam_arr = _array.array('f', _bytes(lam_buf))
            return _bfloat(lam_arr[0])
        except Exception:
            pass
    return _power_iter_py(X_flat, b, n_features)


def _l2_normalise(v, n):
    s = 0.0
    for j in _brange(n):
        s += v[j] * v[j]
    nrm = _sqrt(s)
    if nrm == 0.0:
        return v
    inv = 1.0 / nrm
    return [v[j] * inv for j in _brange(n)]


def _extract_components(X_flat, n_samples, n_features, k, n_iter, seed):
    """Extract top-k right singular components by deflation.

    Returns (components, sing_values_squared) where components is a list of
    k length-n_features unit vectors and sing_values_squared[i] = λ_i.
    """
    if k <= 0:
        return [], []
    work = [X_flat[i] for i in _brange(_blen(X_flat))]  # mutable copy
    rng = _Rng(seed)
    components = []
    lambdas = []
    for ck in _brange(k):
        # Initial guess: deterministic pseudo-random unit vector
        b = [rng.random() - 0.5 for _ in _brange(n_features)]
        b = _l2_normalise(b, n_features)
        if all(v == 0.0 for v in b):
            b[0] = 1.0
        last_lam = 0.0
        for _ in _brange(n_iter):
            last_lam = _power_iter(work, b, n_features)
        # Force determinism of sign: largest |b[j]| → positive
        max_abs = 0.0
        max_j = 0
        for j in _brange(n_features):
            if _babs(b[j]) > max_abs:
                max_abs = _babs(b[j])
                max_j = j
        if b[max_j] < 0.0:
            for j in _brange(n_features):
                b[j] = -b[j]
        components.append(b)
        lambdas.append(last_lam)
        # Deflate: X = X - (X b) b^T  →  removes the rank-1 contribution.
        # We work on the flattened buffer in-place.
        # First t = X b
        t = [0.0] * n_samples
        for i in _brange(n_samples):
            off = i * n_features
            s = 0.0
            for j in _brange(n_features):
                s += work[off + j] * b[j]
            t[i] = s
        # work[i, j] -= t[i] * b[j]
        for i in _brange(n_samples):
            off = i * n_features
            ti = t[i]
            if ti == 0.0:
                continue
            for j in _brange(n_features):
                work[off + j] -= ti * b[j]
    return components, lambdas


class PCA:
    """Principal component analysis via power iteration on the centred data.

    PCA centers each feature, then extracts the dominant n_components right
    singular vectors using power iteration plus rank-1 deflation.

    Attributes:
        components_ — n_components × n_features matrix
        explained_variance_ — eigenvalues of X^T X / (n_samples - 1)
        explained_variance_ratio_ — fraction of total variance per component
        mean_ — feature means (used for centering)
    """

    def __init__(self, n_components, n_iter=50, random_state=0):
        if n_components < 1:
            raise ValueError("n_components must be >= 1")
        self.n_components = n_components
        self.n_iter = n_iter
        self.random_state = random_state
        self.components_ = None
        self.explained_variance_ = None
        self.explained_variance_ratio_ = None
        self.mean_ = None
        self.n_features_ = 0

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        if n == 0:
            self.components_ = []
            self.explained_variance_ = []
            self.explained_variance_ratio_ = []
            self.mean_ = []
            self.n_features_ = 0
            return self
        # Per-feature mean
        means = [0.0] * p
        for row in X:
            for j in _brange(p):
                means[j] += row[j]
        for j in _brange(p):
            means[j] /= n
        self.mean_ = means
        # Center & flatten
        Xc = [0.0] * (n * p)
        for i in _brange(n):
            off = i * p
            for j in _brange(p):
                Xc[off + j] = X[i][j] - means[j]
        # Total variance is trace(X^T X) / (n - 1) summed.
        # We compute it from Xc directly so explained_variance_ratio_ is
        # well-defined even if k < min(n, p).
        total_ssq = 0.0
        for v in Xc:
            total_ssq += v * v
        denom = (n - 1) if n > 1 else 1
        # Cap k at min(n, p)
        k = _bmin(self.n_components, _bmin(n, p))
        comps, lambdas = _extract_components(Xc, n, p, k, self.n_iter,
                                              self.random_state)
        self.components_ = comps
        # explained_variance_[i] = λ_i / (n - 1) where λ_i ≈ ||X v_i||^2
        ev = [lam / denom for lam in lambdas]
        self.explained_variance_ = ev
        if total_ssq > 0.0:
            tot = total_ssq / denom
            self.explained_variance_ratio_ = [v / tot for v in ev]
        else:
            self.explained_variance_ratio_ = [0.0] * _blen(ev)
        self.n_features_ = p
        return self

    def transform(self, X):
        X, n, p = _check_X(X)
        if self.components_ is None:
            raise RuntimeError("PCA not fitted")
        k = _blen(self.components_)
        out = [[0.0] * k for _ in _brange(n)]
        for i in _brange(n):
            for c in _brange(k):
                comp = self.components_[c]
                s = 0.0
                for j in _brange(p):
                    s += (X[i][j] - self.mean_[j]) * comp[j]
                if getattr(self, '_host_whiten', False):
                    s /= _sqrt(self.explained_variance_[c])
                out[i][c] = s
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)

    def inverse_transform(self, Z):
        if self.components_ is None:
            raise RuntimeError("PCA not fitted")
        if not _bisinstance(Z, _blist):
            Z = _blist(Z)
        n = _blen(Z)
        k = _blen(self.components_)
        p = self.n_features_
        out = [[0.0] * p for _ in _brange(n)]
        for i in _brange(n):
            for c in _brange(k):
                z_ic = Z[i][c]
                if z_ic == 0.0:
                    continue
                comp = self.components_[c]
                for j in _brange(p):
                    out[i][j] += z_ic * comp[j]
            for j in _brange(p):
                out[i][j] += self.mean_[j]
        return out


class TruncatedSVD:
    """Truncated SVD on the *uncentred* input matrix.

    Mirrors sklearn.decomposition.TruncatedSVD: same engine as PCA but no
    mean subtraction. Useful for sparse / high-dimensional inputs.
    """

    def __init__(self, n_components, n_iter=50, random_state=0):
        if n_components < 1:
            raise ValueError("n_components must be >= 1")
        self.n_components = n_components
        self.n_iter = n_iter
        self.random_state = random_state
        self.components_ = None
        self.explained_variance_ = None
        self.explained_variance_ratio_ = None
        self.singular_values_ = None
        self.n_features_ = 0

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        if n == 0:
            self.components_ = []
            self.explained_variance_ = []
            self.explained_variance_ratio_ = []
            self.singular_values_ = []
            self.n_features_ = 0
            return self
        Xf = _flatten_2d(X, n, p)
        total_ssq = 0.0
        for v in Xf:
            total_ssq += v * v
        denom = (n - 1) if n > 1 else 1
        k = _bmin(self.n_components, _bmin(n, p))
        comps, lambdas = _extract_components(Xf, n, p, k, self.n_iter,
                                              self.random_state)
        self.components_ = comps
        # singular_values_[i] = sqrt(λ_i)
        self.singular_values_ = [_sqrt(_bmax(0.0, lam)) for lam in lambdas]
        ev = [lam / denom for lam in lambdas]
        self.explained_variance_ = ev
        if total_ssq > 0.0:
            tot = total_ssq / denom
            ratios = [v / tot for v in ev]
            # Clamp any tiny negatives produced by numerical noise.
            self.explained_variance_ratio_ = [_bmax(0.0, r) for r in ratios]
        else:
            self.explained_variance_ratio_ = [0.0] * _blen(ev)
        self.n_features_ = p
        return self

    def transform(self, X):
        X, n, p = _check_X(X)
        if self.components_ is None:
            raise RuntimeError("TruncatedSVD not fitted")
        k = _blen(self.components_)
        out = [[0.0] * k for _ in _brange(n)]
        for i in _brange(n):
            for c in _brange(k):
                comp = self.components_[c]
                s = 0.0
                for j in _brange(p):
                    s += X[i][j] * comp[j]
                out[i][c] = s
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)


class _DecompositionNS:
    PCA = PCA
    TruncatedSVD = TruncatedSVD


decomposition = _DecompositionNS()


# ─── cluster: KMeans / DBSCAN ────────────────────────────────────────────────


def _kmeans_step_py(X_flat, centroids_in, n_features, n_clusters, n_samples):
    """Pure-Python parity of _skaccel.kmeans_step.

    Returns (centroids_out, labels_out, inertia).
    """
    centroids_out = [0.0] * (n_clusters * n_features)
    labels_out = [0] * n_samples
    counts = [0] * n_clusters
    inertia = 0.0
    for i in _brange(n_samples):
        off = i * n_features
        best_d = _INF
        best_c = 0
        for c in _brange(n_clusters):
            c_off = c * n_features
            d = 0.0
            for j in _brange(n_features):
                diff = X_flat[off + j] - centroids_in[c_off + j]
                d += diff * diff
            if d < best_d:
                best_d = d
                best_c = c
        labels_out[i] = best_c
        inertia += best_d
        dst = best_c * n_features
        for j in _brange(n_features):
            centroids_out[dst + j] += X_flat[off + j]
        counts[best_c] += 1
    for c in _brange(n_clusters):
        c_off = c * n_features
        if counts[c] == 0:
            for j in _brange(n_features):
                centroids_out[c_off + j] = centroids_in[c_off + j]
        else:
            inv = 1.0 / counts[c]
            for j in _brange(n_features):
                centroids_out[c_off + j] *= inv
    return centroids_out, labels_out, inertia


def _kmeans_step(X_flat, centroids_in, n_features, n_clusters, n_samples):
    """Dispatch one Lloyd step. Returns (centroids_out, labels_out, inertia)."""
    if _HAS_SKACCEL and _HAS_ARRAY:
        try:
            cout_buf = bytearray(4 * n_clusters * n_features)
            lbl_buf = bytearray(4 * n_samples)
            in_buf = bytearray(4)
            _skacc.kmeans_step(
                _f32_bytes(X_flat),
                _f32_bytes(centroids_in),
                cout_buf,
                lbl_buf,
                in_buf,
                n_features,
                n_clusters,
            )
            cout = _bytes_to_f32(cout_buf)
            lbl_arr = _array.array('i', _bytes(lbl_buf))
            labels_out = [_bint(v) for v in lbl_arr]
            in_arr = _array.array('f', _bytes(in_buf))
            return cout, labels_out, _bfloat(in_arr[0])
        except Exception:
            pass
    return _kmeans_step_py(X_flat, centroids_in, n_features, n_clusters, n_samples)


def _kmeanspp_init(X_flat, n_features, n_samples, n_clusters, rng):
    """k-means++ initialisation. Returns flat centroids buffer."""
    centroids = [0.0] * (n_clusters * n_features)
    # Pick first centroid uniformly at random
    first = rng.randint(n_samples)
    off0 = first * n_features
    for j in _brange(n_features):
        centroids[j] = X_flat[off0 + j]
    # Squared distances to nearest chosen centroid
    d2 = [_INF] * n_samples
    for c in _brange(1, n_clusters):
        # Update d2 with the most recently chosen centroid (c-1).
        new_off = (c - 1) * n_features
        for i in _brange(n_samples):
            off = i * n_features
            d = 0.0
            for j in _brange(n_features):
                diff = X_flat[off + j] - centroids[new_off + j]
                d += diff * diff
            if d < d2[i]:
                d2[i] = d
        # Sample next centroid with probability proportional to d2.
        total = _bsum(d2)
        if total == 0.0:
            # Degenerate: all points coincide with chosen centroids; just
            # repeat the last point.
            for j in _brange(n_features):
                centroids[c * n_features + j] = centroids[new_off + j]
            continue
        target = rng.random() * total
        running = 0.0
        idx = n_samples - 1
        for i in _brange(n_samples):
            running += d2[i]
            if running >= target:
                idx = i
                break
        src_off = idx * n_features
        dst_off = c * n_features
        for j in _brange(n_features):
            centroids[dst_off + j] = X_flat[src_off + j]
    return centroids


class KMeans:
    """K-means clustering with k-means++ init and best-of-n_init restarts.

    Parameters:
        n_clusters: number of clusters.
        max_iter: max Lloyd iterations per run.
        random_state: deterministic seed for k-means++ initialisation.
        n_init: number of random restarts; the run with lowest inertia wins.
    """

    def __init__(self, n_clusters=8, max_iter=100, random_state=None,
                 n_init=10, tol=1e-4):
        if n_clusters < 1:
            raise ValueError("n_clusters must be >= 1")
        self.n_clusters = n_clusters
        self.max_iter = max_iter
        self.random_state = random_state
        self.n_init = n_init
        self.tol = tol
        self.cluster_centers_ = None
        self.labels_ = None
        self.inertia_ = None
        self.n_iter_ = 0

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        if n == 0:
            self.cluster_centers_ = []
            self.labels_ = []
            self.inertia_ = 0.0
            return self
        if n < self.n_clusters:
            raise ValueError("n_samples < n_clusters")
        Xf = _flatten_2d(X, n, p)
        # Each restart gets its own seed derived from `random_state`.
        master = _Rng(self.random_state)
        best_inertia = _INF
        best_centers = None
        best_labels = None
        best_iter = 0
        for restart in _brange(_bmax(1, self.n_init)):
            seed = master.randint(2 ** 31)
            rng = _Rng(seed)
            centroids = _kmeanspp_init(Xf, p, n, self.n_clusters, rng)
            labels = [0] * n
            inertia = 0.0
            n_iter = 0
            prev_inertia = _INF
            for it in _brange(self.max_iter):
                n_iter = it + 1
                centroids_new, labels, inertia = _kmeans_step(
                    Xf, centroids, p, self.n_clusters, n)
                # Convergence: centroid movement → inertia change small.
                if _babs(prev_inertia - inertia) < self.tol:
                    centroids = centroids_new
                    break
                prev_inertia = inertia
                centroids = centroids_new
            if inertia < best_inertia:
                best_inertia = inertia
                best_centers = centroids
                best_labels = labels
                best_iter = n_iter
        # Reshape best centroids to list-of-lists
        centers_lol = [
            [best_centers[c * p + j] for j in _brange(p)]
            for c in _brange(self.n_clusters)
        ]
        self.cluster_centers_ = centers_lol
        self.labels_ = best_labels
        self.inertia_ = best_inertia
        self.n_iter_ = best_iter
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.cluster_centers_ is None:
            raise RuntimeError("KMeans not fitted")
        out = [0] * n
        for i in _brange(n):
            best_d = _INF
            best_c = 0
            for c in _brange(self.n_clusters):
                center = self.cluster_centers_[c]
                d = 0.0
                for j in _brange(p):
                    diff = X[i][j] - center[j]
                    d += diff * diff
                if d < best_d:
                    best_d = d
                    best_c = c
            out[i] = best_c
        return out

    def fit_predict(self, X, y=None):
        return self.fit(X).labels_


def _euclid_sq(X, i, k, p):
    s = 0.0
    for j in _brange(p):
        d = X[i][j] - X[k][j]
        s += d * d
    return s


class DBSCAN:
    """Density-Based Spatial Clustering of Applications with Noise.

    Brute-force O(n²) ε-neighbour expansion. labels_ is -1 for noise.
    """

    def __init__(self, eps=0.5, min_samples=5):
        if eps <= 0.0:
            raise ValueError("eps must be positive")
        if min_samples < 1:
            raise ValueError("min_samples must be >= 1")
        self.eps = eps
        self.min_samples = min_samples
        self.labels_ = None
        self.core_sample_indices_ = None

    def fit(self, X, y=None):
        X, n, p = _check_X(X)
        eps2 = self.eps * self.eps
        # Precompute neighbours per point (indices within eps).
        neighbours = []
        is_core = [False] * n
        for i in _brange(n):
            nbrs = []
            for k in _brange(n):
                if i == k:
                    nbrs.append(k)
                    continue
                if _euclid_sq(X, i, k, p) <= eps2:
                    nbrs.append(k)
            neighbours.append(nbrs)
            if _blen(nbrs) >= self.min_samples:
                is_core[i] = True
        labels = [-1] * n
        cluster_id = 0
        # BFS expansion from each unvisited core point.
        UNVISITED = -2
        for i in _brange(n):
            labels[i] = UNVISITED
        for i in _brange(n):
            if labels[i] != UNVISITED:
                continue
            if not is_core[i]:
                continue
            # Start a new cluster.
            labels[i] = cluster_id
            queue = [i]
            head = 0
            while head < _blen(queue):
                k = queue[head]
                head += 1
                # Core-only expansion: if k is core, add unvisited neighbours.
                if is_core[k]:
                    for nb in neighbours[k]:
                        if labels[nb] == UNVISITED or labels[nb] == -1:
                            if labels[nb] == UNVISITED:
                                queue.append(nb)
                            labels[nb] = cluster_id
            cluster_id += 1
        # Convert UNVISITED → noise.
        for i in _brange(n):
            if labels[i] == UNVISITED:
                labels[i] = -1
        self.labels_ = labels
        self.core_sample_indices_ = [i for i in _brange(n) if is_core[i]]
        return self

    def fit_predict(self, X, y=None):
        return self.fit(X).labels_


class _ClusterNS:
    KMeans = KMeans
    DBSCAN = DBSCAN


cluster = _ClusterNS()


# ─── svm.SVC: simplified Sequential Minimal Optimization ─────────────────────
#
# Implements Platt's simplified SMO (1998) for binary classification with
# either linear or RBF kernels. Multiclass support is via one-vs-one (OvO):
# we train n_classes·(n_classes-1)/2 binary classifiers and pick the
# majority vote at predict time.


def _kernel_linear(xi, xj, p):
    s = 0.0
    for k in _brange(p):
        s += xi[k] * xj[k]
    return s


def _kernel_rbf(xi, xj, p, gamma):
    s = 0.0
    for k in _brange(p):
        d = xi[k] - xj[k]
        s += d * d
    return _exp(-gamma * s)


def _kernel_eval(xi, xj, p, kernel, gamma):
    if kernel == 'linear':
        return _kernel_linear(xi, xj, p)
    return _kernel_rbf(xi, xj, p, gamma)


class _BinarySVC:
    """Internal: simplified-SMO SVM trained on encoded labels in {-1, +1}."""

    def __init__(self, C, kernel, gamma, max_iter, tol=1e-3):
        self.C = C
        self.kernel = kernel
        self.gamma = gamma
        self.max_iter = max_iter
        self.tol = tol
        self.alpha = None
        self.b = 0.0
        self.X_sv = None
        self.y_sv = None
        self.alpha_sv = None

    def _f(self, X, y, alpha, b, k_row, n):
        """Decision function f(x_i) using the cached i-th kernel row."""
        s = b
        for j in _brange(n):
            if alpha[j] > 0.0:
                s += alpha[j] * y[j] * k_row[j]
        return s

    def fit(self, X, y, p, rng):
        """Train on X (n×p list-of-lists) with y in {-1, +1}.

        Caches the full n×n kernel matrix, which is fine for the modest
        problems Phase 4 targets.
        """
        n = _blen(X)
        # Precompute kernel matrix
        K = [[0.0] * n for _ in _brange(n)]
        for i in _brange(n):
            K[i][i] = _kernel_eval(X[i], X[i], p, self.kernel, self.gamma)
            for j in _brange(i + 1, n):
                v = _kernel_eval(X[i], X[j], p, self.kernel, self.gamma)
                K[i][j] = v
                K[j][i] = v
        alpha = [0.0] * n
        b = 0.0
        passes = 0
        max_passes = self.max_iter
        # Simplified SMO loop (Platt 1998 simplified)
        while passes < max_passes:
            num_changed = 0
            for i in _brange(n):
                f_i = b
                for j in _brange(n):
                    if alpha[j] > 0.0:
                        f_i += alpha[j] * y[j] * K[i][j]
                E_i = f_i - y[i]
                # KKT violation check
                yi_Ei = y[i] * E_i
                if (yi_Ei < -self.tol and alpha[i] < self.C) or \
                   (yi_Ei > self.tol and alpha[i] > 0.0):
                    # Pick j ≠ i uniformly at random
                    j = rng.randint(n)
                    if j == i:
                        j = (j + 1) % n
                    f_j = b
                    for kk in _brange(n):
                        if alpha[kk] > 0.0:
                            f_j += alpha[kk] * y[kk] * K[j][kk]
                    E_j = f_j - y[j]
                    a_i_old = alpha[i]
                    a_j_old = alpha[j]
                    # Compute L, H
                    if y[i] != y[j]:
                        L = _bmax(0.0, a_j_old - a_i_old)
                        H = _bmin(self.C, self.C + a_j_old - a_i_old)
                    else:
                        L = _bmax(0.0, a_i_old + a_j_old - self.C)
                        H = _bmin(self.C, a_i_old + a_j_old)
                    if L == H:
                        continue
                    eta = 2.0 * K[i][j] - K[i][i] - K[j][j]
                    if eta >= 0.0:
                        continue
                    a_j_new = a_j_old - y[j] * (E_i - E_j) / eta
                    if a_j_new > H:
                        a_j_new = H
                    elif a_j_new < L:
                        a_j_new = L
                    if _babs(a_j_new - a_j_old) < 1e-5:
                        continue
                    a_i_new = a_i_old + y[i] * y[j] * (a_j_old - a_j_new)
                    # Update b
                    b1 = b - E_i \
                        - y[i] * (a_i_new - a_i_old) * K[i][i] \
                        - y[j] * (a_j_new - a_j_old) * K[i][j]
                    b2 = b - E_j \
                        - y[i] * (a_i_new - a_i_old) * K[i][j] \
                        - y[j] * (a_j_new - a_j_old) * K[j][j]
                    if 0.0 < a_i_new < self.C:
                        b = b1
                    elif 0.0 < a_j_new < self.C:
                        b = b2
                    else:
                        b = 0.5 * (b1 + b2)
                    alpha[i] = a_i_new
                    alpha[j] = a_j_new
                    num_changed += 1
            if num_changed == 0:
                passes += 1
            else:
                passes += 1
        # Keep only support vectors (alpha > 0).
        sv_idx = [i for i in _brange(n) if alpha[i] > 1e-7]
        self.X_sv = [X[i] for i in sv_idx]
        self.y_sv = [y[i] for i in sv_idx]
        self.alpha_sv = [alpha[i] for i in sv_idx]
        self.b = b
        return self

    def decision_function_one(self, x, p):
        s = self.b
        for k in _brange(_blen(self.alpha_sv)):
            s += self.alpha_sv[k] * self.y_sv[k] * _kernel_eval(
                x, self.X_sv[k], p, self.kernel, self.gamma)
        return s


class SVC:
    """Support-vector classification with linear or RBF kernel.

    Multiclass uses one-vs-one: n_classes·(n_classes-1)/2 binary classifiers,
    majority vote at predict time.
    """

    def __init__(self, C=1.0, kernel='rbf', gamma='scale', max_iter=200,
                 random_state=None, tol=1e-3):
        if kernel not in ('rbf', 'linear'):
            raise ValueError("kernel must be 'rbf' or 'linear'")
        self.C = C
        self.kernel = kernel
        self.gamma = gamma
        self.max_iter = max_iter
        self.random_state = random_state
        self.tol = tol
        self.classes_ = None
        self._classifiers = None  # list of (cls_a, cls_b, _BinarySVC)
        self._gamma_resolved = 0.0
        self.n_features_in_ = 0

    def _resolve_gamma(self, X, n, p):
        if self.gamma == 'scale':
            # γ = 1 / (n_features · Var(X))
            mean = [0.0] * p
            for row in X:
                for j in _brange(p):
                    mean[j] += row[j]
            for j in _brange(p):
                mean[j] /= n if n > 0 else 1
            var = 0.0
            for row in X:
                for j in _brange(p):
                    d = row[j] - mean[j]
                    var += d * d
            denom = n * p if (n > 0 and p > 0) else 1
            var /= denom
            if var <= 0.0:
                return 1.0
            return 1.0 / (p * var) if p > 0 else 1.0
        if self.gamma == 'auto':
            return 1.0 / p if p > 0 else 1.0
        return _bfloat(self.gamma)

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        self.classes_ = _bsorted(seen)
        K = _blen(self.classes_)
        if K < 2:
            raise ValueError("SVC needs at least 2 classes")
        self.n_features_in_ = p
        self._gamma_resolved = self._resolve_gamma(X, n, p)
        rng = _Rng(self.random_state)
        # OvO: enumerate every (cls_a, cls_b) pair with a < b.
        clfs = []
        for a_i in _brange(K):
            for b_i in _brange(a_i + 1, K):
                cls_a = self.classes_[a_i]
                cls_b = self.classes_[b_i]
                Xab = []
                yab = []
                for i in _brange(n):
                    yi = _bint(y[i])
                    if yi == cls_a:
                        Xab.append(X[i])
                        yab.append(-1.0)
                    elif yi == cls_b:
                        Xab.append(X[i])
                        yab.append(1.0)
                if _blen(Xab) < 2:
                    continue
                bs = _BinarySVC(self.C, self.kernel, self._gamma_resolved,
                                self.max_iter, self.tol)
                bs.fit(Xab, yab, p, rng)
                clfs.append((cls_a, cls_b, bs))
        self._classifiers = clfs
        return self

    def decision_function(self, X):
        X, n, p = _check_X(X)
        if self._classifiers is None:
            raise RuntimeError("SVC not fitted")
        # For the binary case return a single column; for multiclass return
        # one column per class (sum of pairwise margin contributions).
        K = _blen(self.classes_)
        if K == 2:
            out = [0.0] * n
            cls_a, cls_b, bs = self._classifiers[0]
            for i in _brange(n):
                out[i] = bs.decision_function_one(X[i], p)
            return out
        # Multiclass: per-class score = sum of pairwise margins where
        # the pairwise classifier votes for that class.
        out = [[0.0] * K for _ in _brange(n)]
        cls_idx = {c: i for i, c in _benumerate(self.classes_)}
        for cls_a, cls_b, bs in self._classifiers:
            ai = cls_idx[cls_a]
            bi = cls_idx[cls_b]
            for i in _brange(n):
                m = bs.decision_function_one(X[i], p)
                # Positive m → b wins, negative → a wins.
                out[i][bi] += m
                out[i][ai] -= m
        return out

    def predict(self, X):
        X, n, p = _check_X(X)
        if self._classifiers is None:
            raise RuntimeError("SVC not fitted")
        K = _blen(self.classes_)
        if K == 2:
            cls_a, cls_b, bs = self._classifiers[0]
            out = [0] * n
            for i in _brange(n):
                m = bs.decision_function_one(X[i], p)
                out[i] = cls_b if m >= 0.0 else cls_a
            return out
        # Multiclass via OvO majority vote
        out = [0] * n
        for i in _brange(n):
            votes = [0] * K
            cls_idx = {c: ii for ii, c in _benumerate(self.classes_)}
            for cls_a, cls_b, bs in self._classifiers:
                m = bs.decision_function_one(X[i], p)
                if m >= 0.0:
                    votes[cls_idx[cls_b]] += 1
                else:
                    votes[cls_idx[cls_a]] += 1
            # Majority vote (ties broken by lowest class index).
            best = 0
            best_v = votes[0]
            for k in _brange(1, K):
                if votes[k] > best_v:
                    best_v = votes[k]
                    best = k
            out[i] = self.classes_[best]
        return out


# Extend the existing svm namespace with SVC.
svm.SVC = SVC


# ─── neural_network: MLPClassifier / MLPRegressor ────────────────────────────
#
# Phase 5 spec asked for a thin sklearn-shaped wrapper over `nn.py`'s
# Sequential / Dense / activations. The bare-metal `nn.py` shipped in
# `micropython_port/nn.py` is in fact only an ONNX/NPU runtime wrapper for
# pre-trained models — it does not expose Sequential, Dense, or backprop, so
# there is no way to build a trainable multilayer perceptron on top of it.
#
# Rather than introduce a new top-level module, we keep the MLP estimators
# self-contained in sklearn.py, matching the style of LogisticRegression and
# LinearSVC: pure Python forward + backprop with a deterministic xorshift32
# PRNG for weight init and full-batch SGD. Activations: 'relu', 'tanh',
# 'sigmoid' for hidden layers; softmax (multiclass) / sigmoid (binary) /
# linear (regression) on the output layer.

def _mlp_resolve_hidden(spec):
    """Normalise hidden_layer_sizes: tuple, list, or single int → tuple of int."""
    if _bisinstance(spec, _bint):
        if spec <= 0:
            raise ValueError("hidden_layer_sizes must be positive")
        return (spec,)
    out = []
    for v in spec:
        iv = _bint(v)
        if iv <= 0:
            raise ValueError("hidden_layer_sizes entries must be positive")
        out.append(iv)
    if not out:
        raise ValueError("hidden_layer_sizes must be non-empty")
    return tuple(out)


def _mlp_init_weights(layer_sizes, rng):
    """Glorot-uniform-ish init: U(-bound, bound), bound = sqrt(6/(fan_in+fan_out))."""
    Ws = []
    bs = []
    for i in _brange(_blen(layer_sizes) - 1):
        fan_in = layer_sizes[i]
        fan_out = layer_sizes[i + 1]
        bound = _sqrt(6.0 / (fan_in + fan_out))
        W = [[0.0] * fan_out for _ in _brange(fan_in)]
        for r in _brange(fan_in):
            for c in _brange(fan_out):
                # rng.random() ∈ [0,1) → [-bound, bound)
                W[r][c] = (rng.random() * 2.0 - 1.0) * bound
        b = [0.0] * fan_out
        Ws.append(W)
        bs.append(b)
    return Ws, bs


def _mlp_act_forward(z, kind):
    """Apply hidden activation in-place; returns the same list."""
    n = _blen(z)
    if kind == 'relu':
        for i in _brange(n):
            if z[i] < 0.0:
                z[i] = 0.0
    elif kind == 'tanh':
        for i in _brange(n):
            ex = _exp(z[i])
            ne = _exp(-z[i])
            z[i] = (ex - ne) / (ex + ne)
    elif kind == 'sigmoid':
        for i in _brange(n):
            z[i] = _sigmoid(z[i])
    else:
        raise ValueError("unknown activation: " + _bstr(kind))
    return z


def _mlp_act_grad(a, kind):
    """Pre-multiply gradient by activation derivative given activation OUTPUT a."""
    n = _blen(a)
    g = [0.0] * n
    if kind == 'relu':
        for i in _brange(n):
            g[i] = 1.0 if a[i] > 0.0 else 0.0
    elif kind == 'tanh':
        for i in _brange(n):
            g[i] = 1.0 - a[i] * a[i]
    elif kind == 'sigmoid':
        for i in _brange(n):
            g[i] = a[i] * (1.0 - a[i])
    else:
        raise ValueError("unknown activation: " + _bstr(kind))
    return g


def _mlp_softmax(z):
    n = _blen(z)
    # numerical-stable softmax
    m = z[0]
    for i in _brange(1, n):
        if z[i] > m:
            m = z[i]
    s = 0.0
    out = [0.0] * n
    for i in _brange(n):
        out[i] = _exp(z[i] - m)
        s += out[i]
    if s <= 0.0:
        s = 1.0
    for i in _brange(n):
        out[i] /= s
    return out


def _mlp_forward(x, Ws, bs, hidden_act, out_kind):
    """Forward pass; returns (activations_list, preacts_list).

    activations_list[0] = x (input), [-1] = output activation.
    preacts_list[k] = Wᵀ·a_{k} + b for layer k (used by some grad paths).
    """
    a = [_blist(x)]
    L = _blen(Ws)
    for k in _brange(L):
        W = Ws[k]
        b = bs[k]
        fan_in = _blen(W)
        fan_out = _blen(b)
        z = _blist(b)
        ak = a[k]
        for c in _brange(fan_out):
            s = z[c]
            for r in _brange(fan_in):
                s += ak[r] * W[r][c]
            z[c] = s
        if k < L - 1:
            _mlp_act_forward(z, hidden_act)
            a.append(z)
        else:
            if out_kind == 'softmax':
                a.append(_mlp_softmax(z))
            elif out_kind == 'sigmoid':
                _mlp_act_forward(z, 'sigmoid')
                a.append(z)
            else:  # 'linear'
                a.append(z)
    return a


def _mlp_backward(a, target, Ws, bs, hidden_act, out_kind):
    """Backprop one sample.

    Returns (grads_W, grads_b) shaped like Ws, bs.

    With softmax+CE, sigmoid+BCE, or linear+MSE the output-layer pre-activation
    gradient simplifies to (a_out - target) — we use that directly.
    """
    L = _blen(Ws)
    # Output-layer delta = a_L - target
    out = a[L]
    n_out = _blen(out)
    delta = [0.0] * n_out
    for c in _brange(n_out):
        delta[c] = out[c] - target[c]

    grads_W = [None] * L
    grads_b = [None] * L

    # Walk layers from output down to input
    for k in _brange(L - 1, -1, -1):
        W = Ws[k]
        a_in = a[k]                # layer k input activation (size fan_in)
        fan_in = _blen(W)
        fan_out = _blen(W[0]) if fan_in else 0
        gW = [[0.0] * fan_out for _ in _brange(fan_in)]
        gb = [0.0] * fan_out
        for c in _brange(fan_out):
            gb[c] = delta[c]
            for r in _brange(fan_in):
                gW[r][c] = a_in[r] * delta[c]
        grads_W[k] = gW
        grads_b[k] = gb
        if k > 0:
            # Propagate delta to previous layer: delta_prev_pre = (W · delta) * f'(a_prev)
            a_prev = a[k]
            new_delta = [0.0] * fan_in
            for r in _brange(fan_in):
                s = 0.0
                row = W[r]
                for c in _brange(fan_out):
                    s += row[c] * delta[c]
                new_delta[r] = s
            # multiply by hidden activation derivative on a_prev
            d_act = _mlp_act_grad(a_prev, hidden_act)
            for r in _brange(fan_in):
                new_delta[r] *= d_act[r]
            delta = new_delta
    return grads_W, grads_b


def _mlp_train(X, Y, layer_sizes, hidden_act, out_kind,
               max_iter, lr, rng):
    """Full-batch SGD training. Returns (Ws, bs)."""
    Ws, bs = _mlp_init_weights(layer_sizes, rng)
    n = _blen(X)
    if n == 0:
        return Ws, bs
    L = _blen(Ws)
    for _epoch in _brange(max_iter):
        # Accumulate gradients across the full batch.
        accW = [[[0.0] * _blen(Ws[k][0]) for _ in _brange(_blen(Ws[k]))]
                for k in _brange(L)]
        accB = [[0.0] * _blen(bs[k]) for k in _brange(L)]
        for i in _brange(n):
            a = _mlp_forward(X[i], Ws, bs, hidden_act, out_kind)
            gW, gB = _mlp_backward(a, Y[i], Ws, bs, hidden_act, out_kind)
            for k in _brange(L):
                Ak = accW[k]
                Gk = gW[k]
                for r in _brange(_blen(Ak)):
                    Ar = Ak[r]
                    Gr = Gk[r]
                    for c in _brange(_blen(Ar)):
                        Ar[c] += Gr[c]
                Ab = accB[k]
                Gb = gB[k]
                for c in _brange(_blen(Ab)):
                    Ab[c] += Gb[c]
        # Average + step
        scale = lr / n
        for k in _brange(L):
            Wk = Ws[k]
            Ak = accW[k]
            for r in _brange(_blen(Wk)):
                Wr = Wk[r]
                Ar = Ak[r]
                for c in _brange(_blen(Wr)):
                    Wr[c] -= scale * Ar[c]
            bk = bs[k]
            Ab = accB[k]
            for c in _brange(_blen(bk)):
                bk[c] -= scale * Ab[c]
    return Ws, bs


class MLPClassifier:
    """Sklearn-shaped multilayer perceptron classifier.

    Trains via full-batch gradient descent. For binary problems the output
    layer has one sigmoid unit; for multiclass it has one softmax unit per
    class with cross-entropy loss.

    Note: the spec called for a wrapper over `nn.py`'s Sequential/Dense, but
    that module only ships an ONNX/NPU inference runtime (no trainable
    layers). We therefore implement the MLP self-contained in sklearn.py;
    if an `nn.Sequential`-style API is added later, this class can be
    re-routed without changing its surface.
    """

    def __init__(self, hidden_layer_sizes=(100,), activation='relu',
                 max_iter=200, learning_rate_init=0.001, random_state=None):
        if activation not in ('relu', 'tanh', 'sigmoid'):
            raise ValueError("activation must be 'relu', 'tanh' or 'sigmoid'")
        self.hidden_layer_sizes = hidden_layer_sizes
        self.activation = activation
        self.max_iter = max_iter
        self.learning_rate_init = learning_rate_init
        self.random_state = random_state
        self.classes_ = None
        self.n_features_in_ = None
        self.coefs_ = None        # list of weight matrices
        self.intercepts_ = None   # list of bias vectors
        self._out_kind = None     # 'softmax' or 'sigmoid'

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        seen = []
        for v in y:
            label = _bint(v)
            if label not in seen:
                seen.append(label)
        seen = _bsorted(seen)
        if _blen(seen) < 2:
            raise ValueError("MLPClassifier needs ≥ 2 classes")
        self.classes_ = seen
        self.n_features_in_ = p

        K = _blen(seen)
        if K == 2:
            # Binary: 1 sigmoid output, encode positive class = seen[1]
            n_out = 1
            self._out_kind = 'sigmoid'
            Y = [[1.0 if _bint(v) == seen[1] else 0.0] for v in y]
        else:
            # Multiclass: softmax + one-hot
            n_out = K
            self._out_kind = 'softmax'
            cls_idx = {c: ii for ii, c in _benumerate(seen)}
            Y = [[0.0] * K for _ in _brange(n)]
            for i in _brange(n):
                Y[i][cls_idx[_bint(y[i])]] = 1.0

        hidden = _mlp_resolve_hidden(self.hidden_layer_sizes)
        layer_sizes = (p,) + hidden + (n_out,)
        rng = _Rng(self.random_state)
        Ws, bs = _mlp_train(X, Y, layer_sizes, self.activation,
                            self._out_kind, self.max_iter,
                            self.learning_rate_init, rng)
        self.coefs_ = Ws
        self.intercepts_ = bs
        return self

    def predict_proba(self, X):
        X, n, p = _check_X(X)
        if self.coefs_ is None:
            raise RuntimeError("MLPClassifier not fitted")
        K = _blen(self.classes_)
        if self._out_kind == 'sigmoid':
            out = [[0.0, 0.0] for _ in _brange(n)]
            for i in _brange(n):
                a = _mlp_forward(X[i], self.coefs_, self.intercepts_,
                                 self.activation, 'sigmoid')
                p1 = a[-1][0]
                # clamp to [0,1] to guard against tiny numerical drift
                if p1 < 0.0:
                    p1 = 0.0
                elif p1 > 1.0:
                    p1 = 1.0
                out[i][0] = 1.0 - p1
                out[i][1] = p1
            return out
        out = [[0.0] * K for _ in _brange(n)]
        for i in _brange(n):
            a = _mlp_forward(X[i], self.coefs_, self.intercepts_,
                             self.activation, 'softmax')
            row = a[-1]
            for k in _brange(K):
                out[i][k] = row[k]
        return out

    def predict(self, X):
        proba = self.predict_proba(X)
        n = _blen(proba)
        out = [0] * n
        if self._out_kind == 'sigmoid':
            for i in _brange(n):
                out[i] = self.classes_[1] if proba[i][1] >= 0.5 else self.classes_[0]
            return out
        K = _blen(self.classes_)
        for i in _brange(n):
            best = 0
            best_v = proba[i][0]
            for k in _brange(1, K):
                if proba[i][k] > best_v:
                    best_v = proba[i][k]
                    best = k
            out[i] = self.classes_[best]
        return out


class MLPRegressor:
    """Sklearn-shaped multilayer perceptron regressor (linear output, MSE loss)."""

    def __init__(self, hidden_layer_sizes=(100,), activation='relu',
                 max_iter=200, learning_rate_init=0.001, random_state=None):
        if activation not in ('relu', 'tanh', 'sigmoid'):
            raise ValueError("activation must be 'relu', 'tanh' or 'sigmoid'")
        self.hidden_layer_sizes = hidden_layer_sizes
        self.activation = activation
        self.max_iter = max_iter
        self.learning_rate_init = learning_rate_init
        self.random_state = random_state
        self.n_features_in_ = None
        self.n_outputs_ = None
        self.coefs_ = None
        self.intercepts_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        if not _bisinstance(y, _blist) and not _bisinstance(y, tuple):
            if _bisinstance(y, (_bint, _bfloat, _bstr)) or y is None:
                raise ValueError("y must be list-like")
            y = _blist(y)             # Series / 1-D array
        y = _blist(y)
        if _blen(y) != n:
            raise ValueError("X and y have different lengths")
        # Detect single- vs multi-output
        if n > 0 and (_bisinstance(y[0], _blist) or _bisinstance(y[0], tuple)):
            n_out = _blen(y[0])
            Y = [[_bfloat(v) for v in row] for row in y]
            for row in Y:
                if _blen(row) != n_out:
                    raise ValueError("inconsistent y shape")
        else:
            n_out = 1
            Y = [[_bfloat(v)] for v in y]
        self.n_features_in_ = p
        self.n_outputs_ = n_out

        hidden = _mlp_resolve_hidden(self.hidden_layer_sizes)
        layer_sizes = (p,) + hidden + (n_out,)
        rng = _Rng(self.random_state)
        Ws, bs = _mlp_train(X, Y, layer_sizes, self.activation,
                            'linear', self.max_iter,
                            self.learning_rate_init, rng)
        self.coefs_ = Ws
        self.intercepts_ = bs
        return self

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.coefs_ is None:
            raise RuntimeError("MLPRegressor not fitted")
        out = []
        for i in _brange(n):
            a = _mlp_forward(X[i], self.coefs_, self.intercepts_,
                             self.activation, 'linear')
            row = a[-1]
            if self.n_outputs_ == 1:
                out.append(row[0])
            else:
                out.append(_blist(row))
        return out


class _NeuralNetworkNS:
    MLPClassifier = MLPClassifier
    MLPRegressor = MLPRegressor


neural_network = _NeuralNetworkNS()


# ─── host-exported estimator interpreter ─────────────────────────────────────


def _host_scores(coef, intercept, X):
    multi = coef and _bisinstance(coef[0], _blist)
    out = []
    for row in X:
        if multi:
            score_row = []
            for k, weights in _benumerate(coef):
                value = intercept[k] if _bisinstance(intercept, _blist) else intercept
                for j, weight in _benumerate(weights):
                    value += weight * row[j]
                score_row.append(value)
            out.append(score_row)
        else:
            value = intercept[0] if _bisinstance(intercept, _blist) else intercept
            for j, weight in _benumerate(coef):
                value += weight * row[j]
            out.append(value)
    return out


def _host_softmax(row):
    largest = _bmax(row)
    values = [_exp(value - largest) for value in row]
    total = _bsum(values)
    return [value / total for value in values]


def _host_argmax(row):
    best = 0
    for i in _brange(1, _blen(row)):
        if row[i] > row[best]:
            best = i
    return best


def _host_tree_predict(tree, row):
    row = _bytes_to_f32(_f32_bytes(row))
    feature = tree['feature']
    node = 0
    for _ in _brange(_blen(feature)):
        if feature[node] == -1:
            return tree['value'][node]
        if row[feature[node]] <= tree['threshold'][node]:
            node = tree['left'][node]
        else:
            node = tree['right'][node]
        if node < 0 or node >= _blen(feature):
            break
    raise RuntimeError("malformed host tree")


def _host_kernel(a, b, state):
    kind = state.get('kernel', 'rbf')
    if kind == 'linear':
        return _bsum(a[i] * b[i] for i in _brange(_blen(a)))
    if kind == 'rbf':
        distance = _bsum((a[i] - b[i]) ** 2 for i in _brange(_blen(a)))
        return _exp(-state['gamma'] * distance)
    dot = _bsum(a[i] * b[i] for i in _brange(_blen(a)))
    if kind == 'poly':
        return (state['gamma'] * dot + state['coef0']) ** state['degree']
    if kind == 'sigmoid':
        z = state['gamma'] * dot + state['coef0']
        e = _exp(2.0 * z)
        return (e - 1.0) / (e + 1.0)
    raise RuntimeError("unsupported host kernel " + kind)


def _host_svc_margins(state, row):
    classes = state.get('classes', [0, 1])
    vectors = state['support_vectors']
    dual = state['dual_coef']
    counts = state['n_support']
    starts = [0]
    for count in counts:
        starts.append(starts[-1] + count)
    margins = []
    pair = 0
    for i in _brange(_blen(classes)):
        for j in _brange(i + 1, _blen(classes)):
            value = state['intercept'][pair]
            for cls, row_index in ((i, j - 1), (j, i)):
                coefficient_row = 0 if _blen(classes) == 2 else row_index
                for sv in _brange(starts[cls], starts[cls + 1]):
                    kernel_value = row[state['support'][sv]] if state['kernel'] == 'precomputed' \
                        else _host_kernel(row, vectors[sv], state)
                    value += dual[coefficient_row][sv] * kernel_value
            margins.append(value)
            pair += 1
    return margins


def _host_svc_probability(margins, state):
    classes = state['classes']
    n_classes = _blen(classes)
    if n_classes == 2:
        raw = margins[0]
        a = state['probA'][0]
        b = state['probB'][0]
        p1 = 1.0 / (1.0 + _exp(raw * a - b))
        return [1.0 - p1, p1]
    pairwise = [[0.0] * n_classes for _ in _brange(n_classes)]
    pair = 0
    for i in _brange(n_classes):
        for j in _brange(i + 1, n_classes):
            probability = 1.0 / (1.0 + _exp(margins[pair] * state['probA'][pair]
                                              + state['probB'][pair]))
            probability = _bmin(1.0 - 1e-7, _bmax(1e-7, probability))
            pairwise[i][j] = probability
            pairwise[j][i] = 1.0 - probability
            pair += 1
    # libsvm's Method 2 (Wu, Lin and Weng), mirrored from svm.cpp.
    q = [[0.0] * n_classes for _ in _brange(n_classes)]
    for t in _brange(n_classes):
        for j in _brange(t):
            q[t][t] += pairwise[j][t] * pairwise[j][t]
            q[t][j] = q[j][t]
        for j in _brange(t + 1, n_classes):
            q[t][t] += pairwise[j][t] * pairwise[j][t]
            q[t][j] = -pairwise[j][t] * pairwise[t][j]
    p = [1.0 / n_classes] * n_classes
    for _ in _brange(_bmax(100, n_classes)):
        qp = [_bsum(q[t][j] * p[j] for j in _brange(n_classes))
              for t in _brange(n_classes)]
        pqp = _bsum(p[t] * qp[t] for t in _brange(n_classes))
        max_error = _bmax([_babs(qp[t] - pqp) for t in _brange(n_classes)])
        if max_error < 0.005 / n_classes:
            break
        for t in _brange(n_classes):
            difference = (pqp - qp[t]) / q[t][t]
            p[t] += difference
            pqp = (pqp + difference * (difference * q[t][t] + 2.0 * qp[t])) \
                / (1.0 + difference) / (1.0 + difference)
            for j in _brange(n_classes):
                qp[j] = (qp[j] + difference * q[t][j]) / (1.0 + difference)
                p[j] /= 1.0 + difference
    return p


def _host_knn_neighbors(state, row):
    distances = []
    p = state.get('p', 2)
    for i, train in _benumerate(state['X']):
        if p == 1:
            distance = _bsum(_babs(row[j] - train[j]) for j in _brange(_blen(row)))
        else:
            distance = _sqrt(_bsum((row[j] - train[j]) ** 2 for j in _brange(_blen(row))))
        distances.append((distance, i))
    distances = _bsorted(distances, key=lambda item: item[0])[:state['k']]
    if state['weights'] == 'distance':
        zero = [i for distance, i in distances if distance == 0.0]
        if zero:
            return [(i, 1.0) for i in zero]
        return [(i, 1.0 / distance) for distance, i in distances]
    return [(i, 1.0) for distance, i in distances]


def _host_nb_scores(state, row):
    kind = state['kind']
    classes = state['classes']
    out = []
    if kind == 'gaussian_nb':
        for k in _brange(_blen(classes)):
            value = _log(state['prior'][k])
            for j, x in _benumerate(row):
                variance = state['var'][k][j]
                value -= 0.5 * _log(6.283185307179586 * variance)
                value -= 0.5 * (x - state['theta'][k][j]) ** 2 / variance
            out.append(value)
    elif kind in ('multinomial_nb', 'complement_nb'):
        for k in _brange(_blen(classes)):
            value = 0.0
            if kind == 'multinomial_nb' or _blen(classes) == 1:
                value += state['prior'][k]
            for j, x in _benumerate(row):
                value += x * state['feature_log_prob'][k][j]
            out.append(value)
    elif kind == 'bernoulli_nb':
        for k in _brange(_blen(classes)):
            value = state['prior'][k]
            for j, x in _benumerate(row):
                probability = _exp(state['feature_log_prob'][k][j])
                negative = _log(1.0 - probability)
                value += negative
                if state['binarize'] is None:
                    hit = x != 0.0
                else:
                    hit = x > state['binarize']
                if hit:
                    value += state['feature_log_prob'][k][j] - negative
            out.append(value)
    else:
        for k in _brange(_blen(classes)):
            value = state['prior'][k]
            for j, x in _benumerate(row):
                value += state['feature_log_prob'][j][k][_bint(x)]
            out.append(value)
    return out


def _host_gbc_scores(state, row):
    scores = _blist(state['init'])
    for stage in state['trees']:
        for k, tree in _benumerate(stage):
            scores[k] += state['learning_rate'] * _host_tree_predict(tree, row)
    return scores


def _host_adaboost_scores(state, row):
    classes = state['classes']
    n_classes = _blen(classes)
    scores = [0.0] * n_classes
    for estimator, weight in _bzip(state['estimators'], state['weights']):
        predicted = estimator.predict([row])[0]
        for k in _brange(n_classes):
            if predicted == classes[k]:
                scores[k] += weight
            else:
                scores[k] -= weight / (n_classes - 1)
    total = _bsum(state['weights'])
    scores = [score / total for score in scores]
    if n_classes == 2:
        scores[0] *= -1.0
        return [scores[0] + scores[1]]
    return scores


def _host_adaboost_regressor(state, row):
    predictions = []
    for estimator, weight in _bzip(state['estimators'], state['weights']):
        predictions.append((estimator.predict([row])[0], weight))
    predictions = _bsorted(predictions, key=lambda item: item[0])
    total = _bsum(state['weights'])
    cumulative = 0.0
    for value, weight in predictions:
        cumulative += weight
        if cumulative >= total * 0.5:
            return value
    return predictions[-1][0]


def _host_hist_tree(tree, row, state):
    nodes = tree['nodes']
    node = 0
    for _ in _brange(_blen(nodes)):
        current = nodes[node]
        if current['is_leaf']:
            return current['value']
        value = row[current['feature_idx']]
        if value != value:
            go_left = current['missing_go_to_left']
        elif current['is_categorical']:
            bitset = state['cat_bitsets'][current['bitset_idx']]
            bit = _bint(value)
            go_left = (bitset[bit // 32] & (1 << (bit % 32))) != 0
        else:
            go_left = value <= current['num_threshold']
        node = current['left'] if go_left else current['right']
    raise RuntimeError("malformed histogram tree")


def _host_hist_scores(state, row):
    scores = _blist(state['baseline'])
    for stage in state['trees']:
        for k, tree in _benumerate(stage):
            scores[k] += _host_hist_tree(tree, row, state)
    if state.get('loss') == 'poisson':
        scores = [_exp(score) for score in scores]
    return scores


def _host_path_length(n):
    if n <= 1:
        return 0.0
    if n == 2:
        return 1.0
    return 2.0 * (_log(n - 1.0) + 0.5772156649015329) - 2.0 * (n - 1.0) / n


def _host_isolation_score(state, row):
    total = 0.0
    for tree in state['trees']:
        node = 0
        depth = 0
        for _ in _brange(_blen(tree['feature'])):
            if tree['feature'][node] == -1:
                total += depth + _host_path_length(tree['n_node_samples'][node])
                break
            if row[tree['feature'][node]] <= tree['threshold'][node]:
                node = tree['left'][node]
            else:
                node = tree['right'][node]
            depth += 1
    denominator = _blen(state['trees']) * _host_path_length(state['max_samples'])
    if denominator == 0.0:
        return 1.0
    return -_exp(-(total / denominator) * 0.6931471805599453)


def _host_gamma(value):
    if value < 1.0:
        return _host_gamma(value + 1.0) / value
    coefficients = [
        0.9999999999998099, 676.5203681218851, -1259.1392167224028,
        771.3234287776531, -176.6150291621406, 12.507343278686905,
        -0.13857109526572012, 9.9843695780195716e-6, 1.5056327351493116e-7,
    ]
    z = value - 1.0
    x = coefficients[0]
    for i in _brange(1, 9):
        x += coefficients[i] / (z + i)
    t = z + 7.5
    return _sqrt(6.283185307179586) * t ** (z + 0.5) * _exp(-t) * x


def _host_bessel_k_integer(nu, z):
    # K_nu(z) = integral_0^inf exp(-z cosh(t)) cosh(nu t) dt.
    intervals = 240
    t_max = 12.0
    h = t_max / intervals
    total = 0.0
    for i in _brange(intervals + 1):
        t = i * h
        weight = 1 if i == 0 or i == intervals else 4 if i % 2 else 2
        cosh_t = (_exp(t) + _exp(-t)) * 0.5
        cosh_nu = (_exp(nu * t) + _exp(-nu * t)) * 0.5
        total += weight * _exp(-z * cosh_t) * cosh_nu
    return total * h / 3.0


def _host_bessel_k(nu, z):
    if z <= 0.0:
        return _INF
    if z >= 10.0:
        term = (4.0 * nu * nu - 1.0) / (8.0 * z)
        total = 1.0 + term
        for k in _brange(2, 12):
            term *= (4.0 * nu * nu - (2 * k - 1) ** 2) / (k * 8.0 * z)
            total += term
        return _sqrt(3.141592653589793 / (2.0 * z)) * _exp(-z) * total
    if nu == _bint(nu):
        return _host_bessel_k_integer(nu, z)
    a = 1.0 / _host_gamma(nu + 1.0)
    b = 1.0 / _host_gamma(1.0 - nu)
    sum_a = a
    sum_b = b
    for k in _brange(1, 201):
        a *= (z * z * 0.25) / (k * (k + nu))
        b *= (z * z * 0.25) / (k * (k - nu))
        sum_a += a
        sum_b += b
        if _babs(a) + _babs(b) < 1e-18:
            break
    return 1.5707963267948966 * ((z * 0.5) ** (-nu) * sum_b - (z * 0.5) ** nu * sum_a) \
        / _host_sin(3.141592653589793 * nu)


def _host_gp_kernel(a, b, kernel, self_kernel=False):
    kind = kernel['kind']
    if kind == 'Sum':
        return _host_gp_kernel(a, b, kernel['k1'], self_kernel) \
            + _host_gp_kernel(a, b, kernel['k2'], self_kernel)
    if kind == 'Product':
        return _host_gp_kernel(a, b, kernel['k1'], self_kernel) \
            * _host_gp_kernel(a, b, kernel['k2'], self_kernel)
    if kind == 'ConstantKernel':
        return kernel['constant_value']
    if kind == 'WhiteKernel':
        return kernel['noise_level'] if self_kernel and a == b else 0.0
    if kind == 'DotProduct':
        return _bsum(a[i] * b[i] for i in _brange(_blen(a))) + kernel['sigma_0'] ** 2
    scale = kernel['length_scale']
    if _bisinstance(scale, _blist):
        distance = _bsum(((a[i] - b[i]) / scale[i]) ** 2 for i in _brange(_blen(a)))
    else:
        distance = _bsum((a[i] - b[i]) ** 2 for i in _brange(_blen(a))) / (scale * scale)
    if kind == 'RBF':
        return _exp(-0.5 * distance)
    if kind == 'Matern':
        d = _sqrt(distance)
        if d == 0.0:
            return 1.0
        nu = kernel['nu']
        if nu == 0.5:
            return _exp(-d)
        if nu == 1.5:
            factor = 1.7320508075688772 * d
            return (1.0 + factor) * _exp(-factor)
        if nu == 2.5:
            factor = 2.23606797749979 * d
            return (1.0 + factor + factor * factor / 3.0) * _exp(-factor)
        factor = _sqrt(2.0 * nu) * d
        return factor ** nu * _host_bessel_k(nu, factor) \
            / (_host_gamma(nu) * 2.0 ** (nu - 1.0))
    if kind == 'RationalQuadratic':
        return (1.0 + distance / (2.0 * kernel['alpha'])) ** (-kernel['alpha'])
    if kind == 'ExpSineSquared':
        # distance is d^2 / l^2; the periodic kernel needs d/l directly.
        d = _sqrt(distance)
        return _exp(-2.0 * (_host_sin(3.141592653589793 * d / kernel['periodicity']) ** 2))
    raise RuntimeError("unsupported GP kernel " + kind)


def _host_sin(x):
    # Payne-Hanek-free small-argument sine; GP periodic distances are bounded
    # by the training domain in normal use and reduction keeps |x| near pi.
    pi = 3.141592653589793
    while x > pi:
        x -= 2.0 * pi
    while x < -pi:
        x += 2.0 * pi
    if x > pi * 0.5:
        x = pi - x
    elif x < -pi * 0.5:
        x = -pi - x
    term = x
    value = x
    for n in _brange(1, 12):
        term *= -x * x / ((2 * n) * (2 * n + 1))
        value += term
    return value


def _host_erf(x):
    sign = -1.0 if x < 0.0 else 1.0
    x = _babs(x)
    t = 1.0 / (1.0 + 0.3275911 * x)
    polynomial = t * (0.254829592 + t * (-0.284496736 + t * (
        1.421413741 + t * (-1.453152027 + t * 1.061405429))))
    return sign * (1.0 - polynomial * _exp(-x * x))


def _host_gpc_latent(state, row):
    train = state['X']
    kernel_values = [_host_gp_kernel(train[i], row, state['kernel'])
                     for i in _brange(_blen(train))]
    mean = _bsum(kernel_values[i] * (state['y'][i] - state['pi'][i])
                 for i in _brange(_blen(train)))
    weighted = [state['W_sr'][i] * kernel_values[i] for i in _brange(_blen(train))]
    z = _solve(_blist(state['L']), weighted)
    variance = _host_gp_kernel(row, row, state['kernel'], True) - _bsum(v * v for v in z)
    return mean, _bmax(1e-12, variance)


def _host_gpc_probability(state, row):
    mean, variance = _host_gpc_latent(state, row)
    alpha = 1.0 / (2.0 * variance)
    lambdas = [0.41, 0.4, 0.37, 0.44, 0.39]
    coefs = [-1854.8214151, 3516.89893646, 221.29346712, 128.12323805, -2010.49422654]
    total = 0.0
    for i, coefficient in _benumerate(coefs):
        gamma = lambdas[i] * mean
        argument = gamma * _sqrt(alpha / (alpha + lambdas[i] * lambdas[i]))
        integral = _sqrt(3.141592653589793 / alpha) * _host_erf(argument) \
            / (2.0 * _sqrt(variance * 6.283185307179586))
        total += coefficient * integral
    probability = total + 0.5 * _bsum(coefs)
    return probability


class _HostEstimator:
    """Validated fitted-state interpreter used when a host model's semantics
    differ from the corresponding device-trained estimator."""

    def __init__(self, kind, state):
        self.kind = kind
        self.state = state

    def fit(self, *args, **kwargs):
        return _refuse_fit(self, *args, **kwargs)

    def fit_transform(self, *args, **kwargs):
        return _refuse_fit(self, *args, **kwargs)

    def fit_predict(self, *args, **kwargs):
        return _refuse_fit(self, *args, **kwargs)

    def decision_function(self, X):
        X, n, p = _check_X(X)
        if self.kind in ('svc', 'one_class_svm'):
            margins = [_host_svc_margins(self.state, row) for row in X]
            if self.kind == 'one_class_svm':
                return [row[0] for row in margins]
            if _blen(self.state['classes']) == 2:
                return [row[0] for row in margins]
            return margins
        if self.kind == 'svr':
            return [_host_svc_margins(self.state, row)[0] for row in X]
        if self.kind == 'isolation_forest':
            return [_host_isolation_score(self.state, row) - self.state['offset'] for row in X]
        if self.kind in ('gradient_boosting_classifier', 'adaboost_classifier',
                         'hist_gradient_boosting_classifier'):
            if self.kind == 'gradient_boosting_classifier':
                return [_host_gbc_scores(self.state, row) for row in X]
            if self.kind == 'adaboost_classifier':
                return [_host_adaboost_scores(self.state, row) for row in X]
            return [_host_hist_scores(self.state, row) for row in X]
        if self.kind == 'linear_classifier':
            return _host_scores(self.state['coef'], self.state['intercept'], X)
        if self.kind == 'linear':
            return self.predict(X)
        raise RuntimeError("decision_function is not available for " + self.kind)

    def predict_proba(self, X):
        X, n, p = _check_X(X)
        if self.kind == 'svc':
            if not self.state.get('probability', False):
                raise RuntimeError("SVC was fitted without probability estimates")
            return [_host_svc_probability(_host_svc_margins(self.state, row), self.state)
                    for row in X]
        if self.kind in ('gradient_boosting_classifier', 'adaboost_classifier',
                         'hist_gradient_boosting_classifier'):
            scores = self.decision_function(X)
            classes = self.state['classes']
            out = []
            for score in scores:
                if _blen(classes) == 2:
                    margin = score[0] if _bisinstance(score, _blist) else score
                    if self.kind == 'adaboost_classifier':
                        out.append(_host_softmax([-margin * 0.5, margin * 0.5]))
                    else:
                        p1 = _sigmoid(margin)
                        out.append([1.0 - p1, p1])
                elif self.kind == 'adaboost_classifier':
                    out.append(_host_softmax([v / (_blen(classes) - 1) for v in score]))
                else:
                    out.append(_host_softmax(score))
            return out
        if self.kind == 'gpc':
            return [[1.0 - _host_gpc_probability(self.state, row),
                     _host_gpc_probability(self.state, row)] for row in X]
        if self.kind == 'gpc_ovo':
            raise RuntimeError("one-vs-one GPC has no probability estimates")
        if self.kind == 'gpc_multiclass':
            out = []
            for row in X:
                probabilities = [0.0] * _blen(self.state['classes'])
                for model in self.state['models']:
                    probability = _host_gpc_probability(model, row)
                    probabilities[model['positive_class']] += probability
                total = _bsum(probabilities)
                out.append([p / total for p in probabilities])
            return out
        if self.kind == 'knn_classifier':
            out = []
            for row in X:
                scores = [0.0] * _blen(self.state['classes'])
                total = 0.0
                for index, weight in _host_knn_neighbors(self.state, row):
                    label = self.state['y'][index]
                    scores[self.state['classes'].index(label)] += weight
                    total += weight
                out.append([score / total for score in scores])
            return out
        if self.kind in ('gaussian_nb', 'multinomial_nb', 'complement_nb',
                         'bernoulli_nb', 'categorical_nb'):
            return [_host_softmax(_host_nb_scores(self.state, row)) for row in X]
        if self.kind == 'linear_classifier':
            scores = _host_scores(self.state['coef'], self.state['intercept'], X)
            classes = self.state['classes']
            out = []
            for score in scores:
                if _blen(classes) == 2:
                    margin = score[0] if _bisinstance(score, _blist) else score
                    p1 = _sigmoid(margin)
                    out.append([1.0 - p1, p1])
                else:
                    out.append(_host_softmax(score))
            return out
        if self.kind in ('multi_tree_classifier', 'multi_forest_classifier'):
            trees = self.state['trees']
            n_outputs = _blen(self.state['classes'])
            outputs = []
            for output in _brange(n_outputs):
                rows = [[0.0] * _blen(self.state['classes'][output]) for _ in X]
                for tree in trees:
                    for i, row in _benumerate(X):
                        leaf = _host_tree_predict(tree, row)[output]
                        for k, probability in _benumerate(leaf):
                            rows[i][k] += probability
                scale = 1.0 / _blen(trees)
                for row in rows:
                    for k in _brange(_blen(row)):
                        row[k] *= scale
                outputs.append(rows)
            return outputs
        raise RuntimeError("predict_proba is not available for " + self.kind)

    def predict(self, X):
        X, n, p = _check_X(X)
        if self.kind == 'svc':
            classes = self.state['classes']
            out = []
            for row in X:
                margins = _host_svc_margins(self.state, row)
                if _blen(classes) == 2:
                    out.append(classes[1] if margins[0] >= 0.0 else classes[0])
                    continue
                votes = [0] * _blen(classes)
                confidence = [0.0] * _blen(classes)
                pair = 0
                for i in _brange(_blen(classes)):
                    for j in _brange(i + 1, _blen(classes)):
                        if margins[pair] < 0.0:
                            votes[j] += 1
                        else:
                            votes[i] += 1
                        confidence[i] -= margins[pair]
                        confidence[j] += margins[pair]
                        pair += 1
                scores = [votes[k] + confidence[k] / (3.0 * (_babs(confidence[k]) + 1.0))
                          for k in _brange(_blen(classes))]
                out.append(classes[_host_argmax(scores)])
            return out
        if self.kind == 'svr':
            return [_host_svc_margins(self.state, row)[0] for row in X]
        if self.kind == 'one_class_svm':
            return [1 if _host_svc_margins(self.state, row)[0] >= 0.0 else -1 for row in X]
        if self.kind == 'isolation_forest':
            return [-1 if _host_isolation_score(self.state, row) - self.state['offset'] < 0.0 else 1
                    for row in X]
        if self.kind == 'gpr':
            out = []
            for row in X:
                values = [_host_gp_kernel(train, row, self.state['kernel'])
                          for train in self.state['X']]
                alpha = self.state['alpha']
                if alpha and _bisinstance(alpha[0], _blist) and _blen(alpha[0]) > 1:
                    prediction = []
                    for k in _brange(_blen(alpha[0])):
                        value = self.state['mean'][k]
                        for i in _brange(_blen(values)):
                            value += self.state['std'][k] * values[i] * alpha[i][k]
                        prediction.append(value)
                    out.append(prediction)
                else:
                    mean = self.state['mean'][0] if _bisinstance(self.state['mean'], _blist) else self.state['mean']
                    std = self.state['std'][0] if _bisinstance(self.state['std'], _blist) else self.state['std']
                    if alpha and _bisinstance(alpha[0], _blist):
                        alpha = [row[0] for row in alpha]
                    out.append(mean + std * _bsum(
                        values[i] * alpha[i] for i in _brange(_blen(values))))
            return out
        if self.kind == 'gpc':
            return [self.state['classes'][1] if _host_gpc_latent(self.state, row)[0] > 0.0
                    else self.state['classes'][0] for row in X]
        if self.kind == 'gpc_ovo':
            out = []
            for row in X:
                votes = [0] * _blen(self.state['classes'])
                for model in self.state['models']:
                    mean = _host_gpc_latent(model, row)[0]
                    pair = model['class_pair']
                    label = pair[1] if mean > 0.0 else pair[0]
                    votes[self.state['classes'].index(label)] += 1
                out.append(self.state['classes'][_host_argmax(votes)])
            return out
        if self.kind == 'gpc_multiclass':
            probabilities = self.predict_proba(X)
            return [self.state['classes'][_host_argmax(row)] for row in probabilities]
        if self.kind in ('gradient_boosting_classifier', 'adaboost_classifier',
                         'hist_gradient_boosting_classifier'):
            scores = self.decision_function(X)
            classes = self.state['classes']
            out = []
            for score in scores:
                if _blen(classes) == 2:
                    margin = score[0] if _bisinstance(score, _blist) else score
                    out.append(classes[1] if margin > 0.0 else classes[0])
                else:
                    out.append(classes[_host_argmax(score)])
            return out
        if self.kind == 'adaboost_regressor':
            return [_host_adaboost_regressor(self.state, row) for row in X]
        if self.kind == 'hist_gradient_boosting_regressor':
            return [_host_hist_scores(self.state, row)[0] for row in X]
        if self.kind in ('knn_classifier', 'knn_regressor'):
            out = []
            for row in X:
                neighbors = _host_knn_neighbors(self.state, row)
                total = _bsum(weight for index, weight in neighbors)
                if self.kind == 'knn_classifier':
                    probabilities = self.predict_proba([row])[0]
                    out.append(self.state['classes'][_host_argmax(probabilities)])
                else:
                    targets = self.state['y'][neighbors[0][0]]
                    if _bisinstance(targets, _blist):
                        value = [0.0] * _blen(targets)
                        for index, weight in neighbors:
                            for k in _brange(_blen(value)):
                                value[k] += self.state['y'][index][k] * weight / total
                    else:
                        value = _bsum(self.state['y'][index] * weight / total
                                      for index, weight in neighbors)
                    out.append(value)
            return out
        if self.kind in ('gaussian_nb', 'multinomial_nb', 'complement_nb',
                         'bernoulli_nb', 'categorical_nb'):
            return [self.state['classes'][_host_argmax(_host_nb_scores(self.state, row))]
                    for row in X]
        if self.kind == 'linear':
            return _host_scores(self.state['coef'], self.state['intercept'], X)
        if self.kind == 'linear_classifier':
            scores = _host_scores(self.state['coef'], self.state['intercept'], X)
            classes = self.state['classes']
            if _blen(classes) == 2:
                return [classes[1] if (score[0] if _bisinstance(score, _blist) else score) >= 0.0
                        else classes[0] for score in scores]
            return [classes[_host_argmax(score)] for score in scores]
        if self.kind in ('multi_tree_regressor', 'multi_forest_regressor'):
            trees = self.state['trees']
            out = []
            for row in X:
                value = [0.0] * _blen(trees[0]['value'][0])
                for tree in trees:
                    leaf = _host_tree_predict(tree, row)
                    for k in _brange(_blen(value)):
                        value[k] += leaf[k]
                if self.kind == 'multi_forest_regressor':
                    value = [v / _blen(trees) for v in value]
                out.append(value)
            return out
        if self.kind == 'multi_tree_classifier':
            tree = self.state['trees'][0]
            probabilities = self.predict_proba(X)
            out = []
            for i in _brange(n):
                row = []
                for output, classes in _benumerate(self.state['classes']):
                    row.append(classes[_host_argmax(probabilities[output][i])])
                out.append(row)
            return out
        if self.kind == 'multi_forest_classifier':
            probabilities = self.predict_proba(X)
            out = []
            for i in _brange(n):
                row = []
                for output, classes in _benumerate(self.state['classes']):
                    row.append(classes[_host_argmax(probabilities[output][i])])
                out.append(row)
            return out
        raise RuntimeError("predict is not available for " + self.kind)


# ─── composition, imputation, search and persistence ────────────────────────


def _raw_X(X):
    X = _as_rows(X)
    if not X:
        return [], 0, 0
    if not _bisinstance(X[0], _blist):
        raise ValueError("X must be 2-D (list of feature-vector rows)")
    p = _blen(X[0])
    for row in X:
        if not _bisinstance(row, _blist) or _blen(row) != p:
            raise ValueError("X has rows of inconsistent length")
    return X, _blen(X), p


def _is_missing(value, missing_values):
    if value is None:
        return True
    # NaN is the upstream default and is accepted even when the shim uses
    # None as its JSON-safe missing-value marker.
    if value != value:
        return True
    return missing_values is not None and value == missing_values


class SimpleImputer:
    def __init__(self, missing_values=None, strategy='mean', fill_value=None,
                 keep_empty_features=False):
        if strategy not in ('mean', 'median', 'most_frequent', 'constant'):
            raise ValueError("unsupported imputation strategy")
        self.missing_values = missing_values
        self.strategy = strategy
        self.fill_value = fill_value
        self.keep_empty_features = keep_empty_features
        self.statistics_ = None
        self.n_features_in_ = 0

    def fit(self, X, y=None):
        X, n, p = _raw_X(X)
        stats = []
        for j in _brange(p):
            observed = []
            for row in X:
                if not _is_missing(row[j], self.missing_values):
                    observed.append(row[j])
            if not observed:
                if self.strategy == 'constant':
                    stats.append(0.0 if self.fill_value is None else self.fill_value)
                elif self.keep_empty_features:
                    stats.append(0.0)
                else:
                    stats.append(None)
                continue
            if self.strategy == 'constant':
                stats.append(0.0 if self.fill_value is None else self.fill_value)
            elif self.strategy == 'most_frequent':
                values = _bsorted(observed)
                best = values[0]
                best_count = 0
                i = 0
                while i < _blen(values):
                    k = i + 1
                    while k < _blen(values) and values[k] == values[i]:
                        k += 1
                    if k - i > best_count:
                        best = values[i]
                        best_count = k - i
                    i = k
                stats.append(best)
            else:
                values = [_bfloat(v) for v in observed]
                if self.strategy == 'mean':
                    stats.append(_bsum(values) / _blen(values))
                else:
                    values = _bsorted(values)
                    middle = _blen(values) // 2
                    if _blen(values) % 2:
                        stats.append(values[middle])
                    else:
                        stats.append((values[middle - 1] + values[middle]) * 0.5)
        self.statistics_ = stats
        self.n_features_in_ = p
        return self

    def transform(self, X):
        X, n, p = _raw_X(X)
        if self.statistics_ is None:
            raise RuntimeError("SimpleImputer not fitted")
        if p != self.n_features_in_:
            raise ValueError("X has a different number of features")
        out = []
        for row in X:
            result = []
            for j in _brange(p):
                statistic = self.statistics_[j]
                if statistic is None:
                    continue
                value = row[j]
                result.append(statistic if _is_missing(value, self.missing_values) else value)
            out.append(result)
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)


class OneHotEncoder:
    def __init__(self, categories='auto', drop=None, sparse_output=False,
                 handle_unknown='error'):
        if handle_unknown not in ('error', 'ignore'):
            raise ValueError("handle_unknown must be 'error' or 'ignore'")
        self.categories = categories
        self.drop = drop
        self.sparse_output = sparse_output
        self.handle_unknown = handle_unknown
        self.categories_ = None
        self.drop_idx_ = None
        self.n_features_in_ = 0

    def fit(self, X, y=None):
        X, n, p = _raw_X(X)
        if self.categories == 'auto':
            categories = []
            for j in _brange(p):
                seen = []
                for row in X:
                    if row[j] not in seen:
                        seen.append(row[j])
                categories.append(_bsorted(seen))
            self.categories_ = categories
        else:
            if _blen(self.categories) != p:
                raise ValueError("categories must contain one list per feature")
            self.categories_ = [_blist(values) for values in self.categories]
        drop_idx = [None] * p
        if self.drop is not None:
            for j in _brange(p):
                if self.drop == 'first':
                    if self.categories_[j]:
                        drop_idx[j] = 0
                elif _bisinstance(self.drop, _blist) or _bisinstance(self.drop, tuple):
                    if self.drop[j] is not None:
                        if self.drop[j] not in self.categories_[j]:
                            raise ValueError("drop value is not in categories")
                        drop_idx[j] = self.categories_[j].index(self.drop[j])
                else:
                    raise ValueError("drop must be None, 'first', or a list")
        self.drop_idx_ = drop_idx
        self.n_features_in_ = p
        return self

    def transform(self, X):
        X, n, p = _raw_X(X)
        if self.categories_ is None:
            raise RuntimeError("OneHotEncoder not fitted")
        if p != self.n_features_in_:
            raise ValueError("X has a different number of features")
        out = []
        for row in X:
            encoded = []
            for j in _brange(p):
                categories = self.categories_[j]
                if row[j] not in categories:
                    if self.handle_unknown == 'error':
                        raise ValueError("unknown category in feature " + _bstr(j))
                for k, category in _benumerate(categories):
                    if self.drop_idx_ is not None and self.drop_idx_[j] == k:
                        continue
                    encoded.append(1.0 if row[j] == category else 0.0)
            out.append(encoded)
        return out

    def fit_transform(self, X, y=None):
        return self.fit(X).transform(X)

    def get_feature_names_out(self, input_features=None):
        names = []
        for j, categories in _benumerate(self.categories_):
            prefix = input_features[j] if input_features is not None else 'x' + _bstr(j)
            for k, category in _benumerate(categories):
                if self.drop_idx_ is not None and self.drop_idx_[j] == k:
                    continue
                names.append(prefix + '_' + _bstr(category))
        return names


def _select_columns(X, columns):
    if _bisinstance(columns, _bint):
        columns = [columns]
    return [[row[j] for j in columns] for row in X]


class ColumnTransformer:
    def __init__(self, transformers, remainder='drop'):
        if remainder not in ('drop', 'passthrough'):
            raise ValueError("remainder must be 'drop' or 'passthrough'")
        self.transformers = transformers
        self.remainder = remainder
        self.transformers_ = None
        self.named_transformers_ = None

    def _remainder_columns(self, X):
        used = []
        for name, transformer, columns in self.transformers_:
            if _bisinstance(columns, _bint):
                columns = [columns]
            for j in columns:
                if j not in used:
                    used.append(j)
        return [j for j in _brange(_blen(X[0]) if X else 0) if j not in used]

    def fit_transform(self, X, y=None):
        X, n, p = _raw_X(X)
        self.transformers_ = []
        blocks = []
        for name, transformer, columns in self.transformers:
            if transformer == 'drop':
                self.transformers_.append((name, transformer, columns))
                continue
            selected = _select_columns(X, columns)
            if transformer == 'passthrough':
                transformed = selected
            elif hasattr(transformer, 'fit_transform'):
                transformed = transformer.fit_transform(selected, y)
            else:
                transformed = transformer.fit(selected, y).transform(selected)
            self.transformers_.append((name, transformer, columns))
            blocks.append(transformed)
        if self.remainder == 'passthrough':
            remainder_columns = self._remainder_columns(X)
            if remainder_columns:
                blocks.append(_select_columns(X, remainder_columns))
        self.named_transformers_ = {name: transformer
                                    for name, transformer, columns in self.transformers_}
        return _hstack(blocks, n)

    def fit(self, X, y=None):
        self.fit_transform(X, y)
        return self

    def transform(self, X):
        if self.transformers_ is None:
            raise RuntimeError("ColumnTransformer not fitted")
        X, n, p = _raw_X(X)
        blocks = []
        for name, transformer, columns in self.transformers_:
            if transformer == 'drop':
                continue
            selected = _select_columns(X, columns)
            blocks.append(selected if transformer == 'passthrough'
                          else transformer.transform(selected))
        if self.remainder == 'passthrough':
            remainder_columns = self._remainder_columns(X)
            if remainder_columns:
                blocks.append(_select_columns(X, remainder_columns))
        return _hstack(blocks, n)


class _ComposeNS:
    ColumnTransformer = ColumnTransformer


compose = _ComposeNS()


def _hstack(blocks, n_samples):
    out = [[] for _ in _brange(n_samples)]
    for block in blocks:
        if _blen(block) != n_samples:
            raise ValueError("transformed blocks have different sample counts")
        for i in _brange(n_samples):
            out[i].extend(block[i])
    return out


class Pipeline:
    def __init__(self, steps):
        if not steps:
            raise ValueError("Pipeline needs at least one step")
        names = []
        for name, estimator in steps:
            if not name or '__' in name or name in names:
                raise ValueError("step names must be unique, non-empty and contain no '__'")
            names.append(name)
        self.steps = _blist(steps)
        self.named_steps = {name: estimator for name, estimator in self.steps}

    def _sync(self):
        self.named_steps = {name: estimator for name, estimator in self.steps}

    def fit(self, X, y=None):
        transformed = X
        for name, estimator in self.steps[:-1]:
            if hasattr(estimator, 'fit_transform'):
                transformed = estimator.fit_transform(transformed, y)
            else:
                transformed = estimator.fit(transformed, y).transform(transformed)
        self.steps[-1][1].fit(transformed, y)
        self._sync()
        return self

    def fit_transform(self, X, y=None):
        transformed = X
        for name, estimator in self.steps:
            if hasattr(estimator, 'fit_transform'):
                transformed = estimator.fit_transform(transformed, y)
            else:
                transformed = estimator.fit(transformed, y).transform(transformed)
        self._sync()
        return transformed

    def transform(self, X):
        transformed = X
        for name, estimator in self.steps:
            transformed = estimator.transform(transformed)
        return transformed

    def _transform_before_final(self, X):
        transformed = X
        for name, estimator in self.steps[:-1]:
            transformed = estimator.transform(transformed)
        return transformed

    def predict(self, X):
        return self.steps[-1][1].predict(self._transform_before_final(X))

    def predict_proba(self, X):
        return self.steps[-1][1].predict_proba(self._transform_before_final(X))

    def decision_function(self, X):
        return self.steps[-1][1].decision_function(self._transform_before_final(X))

    def fit_predict(self, X, y=None):
        return self.fit(X, y).predict(X)

    def score(self, X, y):
        return _score_estimator(self, X, y)

    def get_params(self, deep=True):
        params = {'steps': self.steps}
        if deep:
            for name, estimator in self.steps:
                params[name] = estimator
                for key, value in _estimator_params(estimator).items():
                    params[name + '__' + key] = value
        return params

    def set_params(self, **params):
        for key, value in params.items():
            if key == 'steps':
                self.steps = _blist(value)
            elif '__' in key:
                step, parameter = key.split('__', 1)
                _set_estimator_params(self.named_steps[step], {parameter: value})
            else:
                replaced = False
                for i, (name, estimator) in _benumerate(self.steps):
                    if name == key:
                        self.steps[i] = (name, value)
                        replaced = True
                        break
                if not replaced:
                    raise ValueError("unknown Pipeline parameter " + key)
        self._sync()
        return self

    def save(self, path):
        return save_model(self, path)

    @staticmethod
    def load(path, signed=False):
        model = load_model(path, signed=signed)
        if not _bisinstance(model, Pipeline):
            raise ValueError("saved object is not a Pipeline")
        return model


def make_pipeline(*estimators):
    counts = {}
    steps = []
    for estimator in estimators:
        base = _type_name(estimator).lower()
        if not base:
            raise TypeError("unsupported estimator in make_pipeline")
        count = counts.get(base, 0) + 1
        counts[base] = count
        name = base if count == 1 else base + '-' + _bstr(count)
        steps.append((name, estimator))
    return Pipeline(steps)


class _PipelineNS:
    Pipeline = Pipeline
    make_pipeline = staticmethod(make_pipeline)


pipeline = _PipelineNS()


# ─── neighbors / naive_bayes (2026-12-13) ────────────────────────────────────
#
# Trained on the device.  The host exporter's k-NN and Naive-Bayes kinds stay
# on `_HostEstimator`, whose arithmetic is checked against scikit-learn.

def _knn_nearest(train, row, k):
    """Indices and distances of the k nearest training rows (ties: lower index)."""
    scored = []
    for i, other in _benumerate(train):
        d = 0.0
        for a, b in _bzip(row, other):
            d += (a - b) * (a - b)
        scored.append((d, i))
    scored.sort()
    return [(i, _sqrt(d)) for d, i in scored[:k]]


class _KNeighborsBase:
    def __init__(self, n_neighbors=5, weights='uniform'):
        if n_neighbors < 1:
            raise ValueError("n_neighbors must be at least 1")
        if weights not in ('uniform', 'distance'):
            raise ValueError("weights must be 'uniform' or 'distance'")
        self.n_neighbors = n_neighbors
        self.weights = weights
        self._fit_X = None
        self._y = None
        self.n_features_in_ = None

    def _store(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y_int(y)
        if _blen(y) != n:
            raise ValueError("X and y must have the same length")
        if n < self.n_neighbors:
            raise ValueError("n_neighbors is greater than the number of samples")
        self._fit_X = X
        self._y = y
        self.n_features_in_ = p

    def _votes(self, row):
        """(training index, weight) for one query row."""
        near = _knn_nearest(self._fit_X, row, self.n_neighbors)
        if self.weights == 'uniform':
            return [(i, 1.0) for i, d in near]
        exact = [(i, 1.0) for i, d in near if d == 0.0]
        if exact:                       # a zero distance takes the whole vote
            return exact
        return [(i, 1.0 / d) for i, d in near]

    def _query(self, X):
        if self._fit_X is None:
            raise RuntimeError(type(self).__name__ + " not fitted")
        X, n, p = _check_X(X)
        if n and p != self.n_features_in_:
            raise ValueError("X has a different number of features than the fit")
        return X


class KNeighborsClassifier(_KNeighborsBase):
    """k-nearest-neighbours vote (Euclidean distance, brute force)."""

    def __init__(self, n_neighbors=5, weights='uniform'):
        _KNeighborsBase.__init__(self, n_neighbors, weights)
        self.classes_ = None

    def fit(self, X, y):
        self._store(X, y)
        classes = []
        for value in self._y:
            if value not in classes:
                classes.append(value)
        self.classes_ = _bsorted(classes)
        return self

    def predict_proba(self, X):
        out = []
        for row in self._query(X):
            tally = [0.0] * _blen(self.classes_)
            for i, weight in self._votes(row):
                tally[self.classes_.index(self._y[i])] += weight
            total = _bsum(tally)
            out.append([v / total for v in tally])
        return out

    def predict(self, X):
        out = []
        for probs in self.predict_proba(X):
            best = 0
            for k in _brange(1, _blen(probs)):
                if probs[k] > probs[best]:
                    best = k
            out.append(self.classes_[best])
        return out


class KNeighborsRegressor(_KNeighborsBase):
    """Mean (or distance-weighted mean) of the k nearest targets."""

    def fit(self, X, y):
        self._store(X, y)
        self._y = [_bfloat(v) for v in self._y]
        return self

    def predict(self, X):
        out = []
        for row in self._query(X):
            votes = self._votes(row)
            total = _bsum(w for i, w in votes)
            out.append(_bsum(self._y[i] * w for i, w in votes) / total)
        return out


class GaussianNB:
    """Gaussian Naive Bayes: one mean and variance per class and feature."""

    def __init__(self, var_smoothing=1e-9):
        self.var_smoothing = var_smoothing
        self.classes_ = None
        self.theta_ = None
        self.var_ = None
        self.class_prior_ = None
        self.n_features_in_ = None

    def fit(self, X, y):
        X, n, p = _check_X(X)
        y = _check_y_int(y)
        if _blen(y) != n or n == 0:
            raise ValueError("X and y must have the same, non-zero length")
        classes = []
        for value in y:
            if value not in classes:
                classes.append(value)
        classes = _bsorted(classes)
        # Smoothing is a fraction of the largest feature variance overall.
        largest = 0.0
        for j in _brange(p):
            mean = _bsum(row[j] for row in X) / n
            largest = _bmax(largest, _bsum((row[j] - mean) ** 2 for row in X) / n)
        epsilon = self.var_smoothing * largest
        theta = []
        var = []
        prior = []
        for label in classes:
            rows = [X[i] for i in _brange(n) if y[i] == label]
            count = _blen(rows)
            means = [_bsum(row[j] for row in rows) / count for j in _brange(p)]
            theta.append(means)
            var.append([_bsum((row[j] - means[j]) ** 2 for row in rows) / count + epsilon
                        for j in _brange(p)])
            prior.append(count / n)
        self.classes_ = classes
        self.theta_ = theta
        self.var_ = var
        self.class_prior_ = prior
        self.n_features_in_ = p
        return self

    def _joint_log(self, row):
        out = []
        for k in _brange(_blen(self.classes_)):
            total = _log(self.class_prior_[k])
            for j, value in _benumerate(row):
                v = self.var_[k][j]
                if v <= 0.0:            # constant feature and no smoothing
                    v = 1e-12
                total -= 0.5 * _log(6.283185307179586 * v)
                total -= 0.5 * (value - self.theta_[k][j]) ** 2 / v
            out.append(total)
        return out

    def predict_proba(self, X):
        if self.classes_ is None:
            raise RuntimeError("GaussianNB not fitted")
        X, n, p = _check_X(X)
        if n and p != self.n_features_in_:
            raise ValueError("X has a different number of features than the fit")
        out = []
        for row in X:
            joint = self._joint_log(row)
            top = _bmax(joint)
            weights = [_exp(v - top) for v in joint]
            total = _bsum(weights)
            out.append([w / total for w in weights])
        return out

    def predict(self, X):
        out = []
        for probs in self.predict_proba(X):
            best = 0
            for k in _brange(1, _blen(probs)):
                if probs[k] > probs[best]:
                    best = k
            out.append(self.classes_[best])
        return out


_PARAM_NAMES = {
    'KNeighborsClassifier': ('n_neighbors', 'weights'),
    'KNeighborsRegressor': ('n_neighbors', 'weights'),
    'GaussianNB': ('var_smoothing',),
    'LinearRegression': ('fit_intercept',),
    'Ridge': ('alpha', 'fit_intercept'),
    'LogisticRegression': ('C', 'max_iter', 'lr', 'fit_intercept'),
    'SGDClassifier': ('loss', 'alpha', 'max_iter', 'lr', 'random_state', 'fit_intercept'),
    'LinearSVC': ('C', 'max_iter', 'lr', 'random_state', 'fit_intercept'),
    'StandardScaler': (),
    'MinMaxScaler': ('feature_range',),
    'LabelEncoder': (),
    'SimpleImputer': ('missing_values', 'strategy', 'fill_value', 'keep_empty_features'),
    'OneHotEncoder': ('categories', 'drop', 'sparse_output', 'handle_unknown'),
    'ColumnTransformer': ('transformers', 'remainder'),
    'Pipeline': ('steps',),
    'DecisionTreeClassifier': ('max_depth', 'min_samples_split', 'criterion', 'max_features', 'random_state'),
    'DecisionTreeRegressor': ('max_depth', 'min_samples_split', 'criterion', 'max_features', 'random_state'),
    'RandomForestClassifier': ('n_estimators', 'max_depth', 'min_samples_split', 'criterion', 'max_features', 'random_state', 'bootstrap'),
    'RandomForestRegressor': ('n_estimators', 'max_depth', 'min_samples_split', 'max_features', 'random_state', 'bootstrap'),
    'GradientBoostingRegressor': ('loss', 'n_estimators', 'learning_rate', 'max_depth', 'min_samples_split', 'random_state'),
    'GradientBoostingClassifier': ('n_estimators', 'learning_rate', 'max_depth', 'min_samples_split', 'random_state'),
    'PCA': ('n_components', 'n_iter', 'random_state'),
    'TruncatedSVD': ('n_components', 'n_iter', 'random_state'),
    'KMeans': ('n_clusters', 'max_iter', 'random_state', 'n_init', 'tol'),
    'DBSCAN': ('eps', 'min_samples'),
    'SVC': ('C', 'kernel', 'gamma', 'max_iter', 'random_state', 'tol'),
    '_BinarySVC': ('C', 'kernel', 'gamma', 'max_iter', 'tol'),
    'MLPClassifier': ('hidden_layer_sizes', 'activation', 'max_iter', 'learning_rate_init', 'random_state'),
    'MLPRegressor': ('hidden_layer_sizes', 'activation', 'max_iter', 'learning_rate_init', 'random_state'),
    '_HostEstimator': ('kind', 'state'),
}

# Instance __dict__ is not available in the bare-metal MicroPython build.
# Persist only deliberate fitted state, never an incidental host-side attribute.
_STATE_NAMES = {
    'KNeighborsClassifier': ('_fit_X', '_y', 'classes_', 'n_features_in_'),
    'KNeighborsRegressor': ('_fit_X', '_y', 'n_features_in_'),
    'GaussianNB': ('classes_', 'theta_', 'var_', 'class_prior_', 'n_features_in_'),
    'LinearRegression': ('coef_', 'intercept_'),
    'Ridge': ('coef_', 'intercept_'),
    'LogisticRegression': ('coef_', 'intercept_', 'classes_', '_host_multinomial'),
    'SGDClassifier': ('coef_', 'intercept_', 'classes_'),
    'LinearSVC': ('coef_', 'intercept_', 'classes_'),
    'StandardScaler': ('mean_', 'scale_'),
    'MinMaxScaler': ('data_min_', 'data_max_', 'scale_', 'min_'),
    'LabelEncoder': ('classes_',),
    'SimpleImputer': ('statistics_', 'n_features_in_'),
    'OneHotEncoder': ('categories_', 'drop_idx_', 'n_features_in_'),
    'ColumnTransformer': ('transformers_', 'named_transformers_'),
    'Pipeline': (),
    'DecisionTreeClassifier': ('_tree', 'classes_', 'n_features_', 'feature_importances_'),
    'DecisionTreeRegressor': ('_tree', 'n_features_', 'feature_importances_'),
    'RandomForestClassifier': ('estimators_', 'classes_', 'n_features_', 'feature_importances_'),
    'RandomForestRegressor': ('estimators_', 'n_features_', 'feature_importances_'),
    'GradientBoostingRegressor': ('init_', 'estimators_', 'n_features_', 'feature_importances_', 'train_score_'),
    'GradientBoostingClassifier': ('init_', 'estimators_', 'classes_', 'n_features_', 'feature_importances_'),
    'PCA': ('components_', 'explained_variance_', 'explained_variance_ratio_', 'mean_', 'n_features_', '_host_whiten'),
    'TruncatedSVD': ('components_', 'explained_variance_', 'explained_variance_ratio_', 'singular_values_', 'n_features_'),
    'KMeans': ('cluster_centers_', 'labels_', 'inertia_', 'n_iter_'),
    'DBSCAN': ('labels_', 'core_sample_indices_'),
    'SVC': ('classes_', '_classifiers', '_gamma_resolved', 'n_features_in_'),
    '_BinarySVC': ('alpha', 'b', 'X_sv', 'y_sv', 'alpha_sv'),
    'MLPClassifier': ('classes_', 'n_features_in_', 'coefs_', 'intercepts_', '_out_kind'),
    'MLPRegressor': ('n_features_in_', 'n_outputs_', 'coefs_', 'intercepts_'),
    'GridSearchCV': ('best_estimator_', 'best_params_', 'best_score_', 'best_index_', 'cv_results_'),
    '_Tree': ('feature', 'threshold', 'left', 'right', 'value', 'n_node_samples', 'impurity', 'n_features', '_host_float32'),
}


def _class_registry():
    return {
        'LinearRegression': LinearRegression, 'Ridge': Ridge,
        'KNeighborsClassifier': KNeighborsClassifier,
        'KNeighborsRegressor': KNeighborsRegressor, 'GaussianNB': GaussianNB,
        'LogisticRegression': LogisticRegression, 'SGDClassifier': SGDClassifier,
        'LinearSVC': LinearSVC, 'StandardScaler': StandardScaler,
        'MinMaxScaler': MinMaxScaler, 'LabelEncoder': LabelEncoder,
        'SimpleImputer': SimpleImputer, 'OneHotEncoder': OneHotEncoder,
        'ColumnTransformer': ColumnTransformer, 'Pipeline': Pipeline,
        'DecisionTreeClassifier': DecisionTreeClassifier,
        'DecisionTreeRegressor': DecisionTreeRegressor,
        'RandomForestClassifier': RandomForestClassifier,
        'RandomForestRegressor': RandomForestRegressor,
        'GradientBoostingRegressor': GradientBoostingRegressor,
        'GradientBoostingClassifier': GradientBoostingClassifier,
        'PCA': PCA, 'TruncatedSVD': TruncatedSVD, 'KMeans': KMeans,
        'DBSCAN': DBSCAN, 'SVC': SVC, '_BinarySVC': _BinarySVC,
        'MLPClassifier': MLPClassifier, 'MLPRegressor': MLPRegressor,
        'GridSearchCV': GridSearchCV, '_Tree': _Tree,
        '_HostEstimator': _HostEstimator,
    }


def _type_name(value):
    cls = type(value)
    for name, candidate in _class_registry().items():
        if cls is candidate:
            return name
    return ''


def _estimator_params(estimator):
    name = _type_name(estimator)
    if name not in _PARAM_NAMES:
        raise TypeError("unsupported estimator type")
    if name == 'Pipeline':
        return {'steps': estimator.steps}
    return {key: getattr(estimator, key) for key in _PARAM_NAMES[name]}


def _clone_value(value):
    if value is None or _bisinstance(value, _bstr) or _bisinstance(value, bool) \
            or _bisinstance(value, _bint) or _bisinstance(value, _bfloat):
        return value
    name = _type_name(value)
    if name in _PARAM_NAMES:
        params = {key: _clone_value(item)
                  for key, item in _estimator_params(value).items()}
        return _class_registry()[name](**params)
    if _bisinstance(value, _blist):
        return [_clone_value(item) for item in value]
    if _bisinstance(value, tuple):
        return tuple(_clone_value(item) for item in value)
    if _bisinstance(value, dict):
        return {key: _clone_value(item) for key, item in value.items()}
    raise TypeError("unsupported value in estimator clone")


def _clone_estimator(estimator):
    return _clone_value(estimator)


def _set_estimator_params(estimator, params):
    for key, value in params.items():
        if '__' in key:
            first, rest = key.split('__', 1)
            if _bisinstance(estimator, Pipeline):
                estimator.set_params(**{key: value})
            else:
                child = getattr(estimator, first)
                _set_estimator_params(child, {rest: value})
        elif key in _PARAM_NAMES.get(_type_name(estimator), ()):
            setattr(estimator, key, value)
        else:
            raise ValueError("unknown parameter " + key + " for " + _type_name(estimator))
    if _bisinstance(estimator, Pipeline):
        estimator._sync()


def _score_estimator(estimator, X, y, scoring=None):
    if scoring is not None and not _bisinstance(scoring, _bstr):
        return scoring(estimator, X, y)
    if scoring == 'neg_mean_squared_error':
        return -mean_squared_error(y, estimator.predict(X))
    if scoring == 'r2':
        return r2_score(y, estimator.predict(X))
    if scoring not in (None, 'accuracy', 'r2', 'neg_mean_squared_error'):
        raise ValueError("unsupported scoring " + _bstr(scoring))
    prediction = estimator.predict(X)
    if scoring == 'r2':
        return r2_score(y, prediction)
    if scoring is None and not hasattr(estimator, 'classes_') and \
            not hasattr(estimator.steps[-1][1] if _bisinstance(estimator, Pipeline) else estimator,
                        'classes_'):
        return r2_score(y, prediction)
    return accuracy_score(y, prediction)


def _cv_splits(cv, X, y, estimator=None):
    if _bisinstance(cv, _bint):
        # scikit-learn's rule: an integer `cv` means stratified folds for a
        # classifier.  Plain KFold on labels sorted by class trained a fold on
        # one class only and the fold's predict() then failed (IndexError,
        # found 2026-12-13 with GridSearchCV(LogisticRegression(), cv=2)).
        final = estimator
        while _bisinstance(final, Pipeline):
            final = final.steps[-1][1]
        if final is not None and hasattr(final, 'classes_') and y is not None:
            try:
                return StratifiedKFold(n_splits=cv).split(X, y)
            except ValueError:
                pass                  # a class smaller than cv: plain folds
        cv = KFold(n_splits=cv)
    if hasattr(cv, 'split'):
        return cv.split(X, y)
    return cv


def cross_val_score(estimator, X, y, cv=5, scoring=None):
    X = _as_rows(X)
    if not _bisinstance(y, _blist):
        y = _blist(y)
    scores = []
    for train_idx, test_idx in _cv_splits(cv, X, y, estimator):
        candidate = _clone_estimator(estimator)
        X_train = [X[i] for i in train_idx]
        y_train = [y[i] for i in train_idx]
        X_test = [X[i] for i in test_idx]
        y_test = [y[i] for i in test_idx]
        candidate.fit(X_train, y_train)
        scores.append(_score_estimator(candidate, X_test, y_test, scoring))
    return scores


def _parameter_combinations(grid):
    if _bisinstance(grid, dict):
        grid = [grid]
    combinations = []
    for branch in grid:
        keys = _blist(branch.keys())
        branch_combinations = [{}]
        for key in keys:
            values = branch[key]
            if not _bisinstance(values, _blist) and not _bisinstance(values, tuple):
                raise ValueError("parameter grid values must be lists")
            expanded = []
            for base in branch_combinations:
                for value in values:
                    candidate = dict(base)
                    candidate[key] = value
                    expanded.append(candidate)
            branch_combinations = expanded
        combinations.extend(branch_combinations)
    return combinations


class GridSearchCV:
    def __init__(self, estimator, param_grid, scoring=None, cv=5, refit=True,
                 n_jobs=None, return_train_score=False):
        self.estimator = estimator
        self.param_grid = param_grid
        self.scoring = scoring
        self.cv = cv
        self.refit = refit
        self.n_jobs = n_jobs
        self.return_train_score = return_train_score
        self.best_estimator_ = None
        self.best_params_ = None
        self.best_score_ = None
        self.best_index_ = None
        self.cv_results_ = None

    def fit(self, X, y):
        combinations = _parameter_combinations(self.param_grid)
        if not combinations:
            raise ValueError("parameter grid is empty")
        all_scores = []
        mean_scores = []
        std_scores = []
        for params in combinations:
            candidate = _clone_estimator(self.estimator)
            _set_estimator_params(candidate, params)
            scores = cross_val_score(candidate, X, y, cv=self.cv, scoring=self.scoring)
            all_scores.append(scores)
            mean = _bsum(scores) / _blen(scores)
            variance = _bsum((score - mean) ** 2 for score in scores) / _blen(scores)
            mean_scores.append(mean)
            std_scores.append(_sqrt(variance))
        best = 0
        for i in _brange(1, _blen(mean_scores)):
            if mean_scores[i] > mean_scores[best]:
                best = i
        self.best_index_ = best
        self.best_score_ = mean_scores[best]
        self.best_params_ = combinations[best]
        ranks = [0] * _blen(mean_scores)
        for i in _brange(_blen(mean_scores)):
            ranks[i] = 1 + _bsum(1 for score in mean_scores
                                 if score > mean_scores[i])
        results = {'params': combinations, 'mean_test_score': mean_scores,
                   'std_test_score': std_scores, 'rank_test_score': ranks}
        for fold in _brange(_blen(all_scores[0])):
            results['split' + _bstr(fold) + '_test_score'] = [scores[fold]
                                                               for scores in all_scores]
        self.cv_results_ = results
        if self.refit:
            self.best_estimator_ = _clone_estimator(self.estimator)
            _set_estimator_params(self.best_estimator_, self.best_params_)
            self.best_estimator_.fit(X, y)
        return self

    def _ready(self):
        if self.best_estimator_ is None:
            raise RuntimeError("GridSearchCV has no refitted best estimator")
        return self.best_estimator_

    def predict(self, X):
        return self._ready().predict(X)

    def predict_proba(self, X):
        return self._ready().predict_proba(X)

    def decision_function(self, X):
        return self._ready().decision_function(X)

    def transform(self, X):
        return self._ready().transform(X)

    def score(self, X, y):
        return _score_estimator(self._ready(), X, y, self.scoring)


_PARAM_NAMES['GridSearchCV'] = ('estimator', 'param_grid', 'scoring', 'cv', 'refit',
                                'n_jobs', 'return_train_score')


def _encode_value(value):
    if value is None or _bisinstance(value, _bstr) or _bisinstance(value, bool) \
            or _bisinstance(value, _bint):
        return value
    if _bisinstance(value, _bfloat):
        if value != value or value == _INF or value == -_INF:
            raise ValueError("model contains a non-finite float")
        return value
    name = _type_name(value)
    if name in _PARAM_NAMES or name == '_Tree':
        params = {}
        if name in _PARAM_NAMES:
            for key in _PARAM_NAMES[name]:
                params[key] = _encode_value(getattr(value, key))
        state = {}
        for key in _STATE_NAMES.get(name, ()):
            if hasattr(value, key):
                state[key] = _encode_value(getattr(value, key))
        return {'__estimator__': name, 'params': params, 'state': state}
    if _bisinstance(value, _blist):
        return [_encode_value(item) for item in value]
    if _bisinstance(value, tuple):
        return {'__tuple__': [_encode_value(item) for item in value]}
    if _bisinstance(value, dict):
        encoded = {}
        for key, item in value.items():
            if not _bisinstance(key, _bstr):
                raise TypeError("model dictionary keys must be strings")
            encoded[key] = _encode_value(item)
        return encoded
    raise TypeError("cannot serialize value")


def _decode_value(value):
    if _bisinstance(value, _blist):
        return [_decode_value(item) for item in value]
    if not _bisinstance(value, dict):
        return value
    if '__tuple__' in value:
        return tuple(_decode_value(item) for item in value['__tuple__'])
    if '__estimator__' in value:
        name = value['__estimator__']
        registry = _class_registry()
        if name == 'GridSearchCV':
            registry['GridSearchCV'] = GridSearchCV
        if name not in registry:
            raise ValueError("unsupported serialized estimator " + _bstr(name))
        params = {key: _decode_value(item) for key, item in value['params'].items()}
        estimator = registry[name](**params)
        for key, item in value['state'].items():
            setattr(estimator, key, _decode_value(item))
        if name == 'Pipeline':
            estimator._sync()
        return estimator
    return {key: _decode_value(item) for key, item in value.items()}


def _model_to_dict(model, origin):
    return {'format': 'nxsklearn', 'version': 1, 'origin': origin,
            'model': _encode_value(model)}


def _refuse_fit(*args, **kwargs):
    raise RuntimeError("signed host models are prediction-only")


def _prediction_only(value):
    if _bisinstance(value, _blist):
        for item in value:
            _prediction_only(item)
        return value
    if _bisinstance(value, tuple):
        for item in value:
            _prediction_only(item)
        return value
    if _bisinstance(value, dict):
        for item in value.values():
            _prediction_only(item)
        return value
    name = _type_name(value)
    if name in _PARAM_NAMES or name == '_Tree':
        for key in _PARAM_NAMES.get(name, ()) + _STATE_NAMES.get(name, ()):
            if hasattr(value, key):
                _prediction_only(getattr(value, key))
        for method in ('fit', 'fit_transform', 'fit_predict'):
            if hasattr(value, method):
                setattr(value, method, _refuse_fit)
    return value


def _model_from_dict(document, origin=None):
    if not _bisinstance(document, dict) or document.get('format') != 'nxsklearn' \
            or document.get('version') != 1 or 'model' not in document:
        raise ValueError("not an nxsklearn v1 model")
    if origin is not None and document.get('origin') != origin:
        raise ValueError("model origin does not match its verification mode")
    model = _decode_value(document['model'])
    if origin == 'host':
        return _prediction_only(model)
    return model


def save_model(model, path):
    import json
    text = json.dumps(_model_to_dict(model, 'device'))
    with open(path, 'w') as handle:
        handle.write(text)
    if _HAS_SKACCEL and hasattr(_skacc, 'model_saved'):
        _skacc.model_saved(path)
    return path


def load_model(path, signed=False):
    import json
    if signed:
        if not _HAS_SKACCEL or not hasattr(_skacc, 'read_signed_model'):
            raise RuntimeError("signed model loading requires NexusAI OS")
        text = _skacc.read_signed_model(path)
        document = json.loads(text)
        return _model_from_dict(document, 'host')
    with open(path, 'r') as handle:
        document = json.loads(handle.read())
    return _model_from_dict(document, 'device')


def dump(model, path):
    return save_model(model, path)


def load(path, signed=False):
    return load_model(path, signed=signed)


class _PersistenceNS:
    save_model = staticmethod(save_model)
    load_model = staticmethod(load_model)
    dump = staticmethod(dump)
    load = staticmethod(load)


persistence = _PersistenceNS()

preprocessing.SimpleImputer = SimpleImputer
preprocessing.OneHotEncoder = OneHotEncoder
model_selection.cross_val_score = cross_val_score
model_selection.GridSearchCV = GridSearchCV


# ─── module-level convenience exports ────────────────────────────────────────

__all__ = [
    'linear_model',
    'svm',
    'preprocessing',
    'compose',
    'pipeline',
    'persistence',
    'metrics',
    'model_selection',
    'tree',
    'ensemble',
    'cluster',
    'decomposition',
    'neural_network',
    'LinearRegression',
    'Ridge',
    'LogisticRegression',
    'SGDClassifier',
    'LinearSVC',
    'SVC',
    'StandardScaler',
    'MinMaxScaler',
    'LabelEncoder',
    'SimpleImputer',
    'OneHotEncoder',
    'ColumnTransformer',
    'Pipeline',
    'make_pipeline',
    'GridSearchCV',
    'cross_val_score',
    'save_model',
    'load_model',
    'dump',
    'load',
    'accuracy_score',
    'confusion_matrix',
    'precision_score',
    'recall_score',
    'f1_score',
    'roc_auc_score',
    'mean_squared_error',
    'mean_absolute_error',
    'r2_score',
    'train_test_split',
    'KFold',
    'DecisionTreeClassifier',
    'DecisionTreeRegressor',
    'RandomForestClassifier',
    'RandomForestRegressor',
    'GradientBoostingClassifier',
    'GradientBoostingRegressor',
    'KMeans',
    'DBSCAN',
    'PCA',
    'TruncatedSVD',
    'MLPClassifier',
    'MLPRegressor',
]


# ─── scikit-learn calling conventions ────────────────────────────────────────
#
# Code written against real scikit-learn imports from submodules
# (`from sklearn.linear_model import LogisticRegression`), calls
# `estimator.score(X, y)` / `get_params()` / `set_params()`, splits with
# `stratify=` and prints a `classification_report`.  Until 2026-12-13 every one
# of those raised here (the shim is one file, so `sklearn.linear_model` was an
# attribute but never an importable module), which made ported scripts fail on
# their first line.  This section adds the conventions on top of the existing
# estimators; it changes no fitted number.

__version__ = '1.5.0-nexusai'


def clone(estimator, safe=True):
    """Unfitted copy with the same parameters."""
    return _clone_estimator(estimator)


# The existing code raises RuntimeError for an unfitted estimator; the alias
# lets `except NotFittedError` from ported code catch it.
NotFittedError = RuntimeError


def _final_estimator(estimator):
    while _bisinstance(estimator, Pipeline):
        estimator = estimator.steps[-1][1]
    return estimator


def _generic_score(self, X, y):
    """Mean accuracy for classifiers, R^2 for regressors (scikit-learn's default)."""
    return _score_estimator(self, X, y)


def _generic_get_params(self, deep=True):
    return _estimator_params(self)


def _generic_set_params(self, **params):
    _set_estimator_params(self, params)
    return self


def _generic_fit_transform(self, X, y=None):
    return self.fit(X, y).transform(X)


def _install_conventions():
    for name, cls in _class_registry().items():
        if name.startswith('_'):
            continue
        if name in _PARAM_NAMES:
            if not hasattr(cls, 'get_params'):
                cls.get_params = _generic_get_params
            if not hasattr(cls, 'set_params'):
                cls.set_params = _generic_set_params
        if hasattr(cls, 'predict') and not hasattr(cls, 'score') \
                and name not in ('KMeans', 'DBSCAN'):
            cls.score = _generic_score
        if hasattr(cls, 'transform') and hasattr(cls, 'fit') \
                and not hasattr(cls, 'fit_transform'):
            cls.fit_transform = _generic_fit_transform


_install_conventions()


class BaseEstimator:
    """Base for user estimators.  There is no introspection of `__init__` on
    the device, so a subclass lists its parameters in `_param_names`."""
    _param_names = ()

    def get_params(self, deep=True):
        return {key: getattr(self, key) for key in self._param_names}

    def set_params(self, **params):
        for key, value in params.items():
            if key not in self._param_names:
                raise ValueError("unknown parameter " + key)
            setattr(self, key, value)
        return self


class TransformerMixin:
    def fit_transform(self, X, y=None):
        return self.fit(X, y).transform(X)


class ClassifierMixin:
    def score(self, X, y):
        return accuracy_score(y, self.predict(X))


class RegressorMixin:
    def score(self, X, y):
        return r2_score(y, self.predict(X))


class ClusterMixin:
    def fit_predict(self, X, y=None):
        self.fit(X)
        return self.labels_


def _stratified_order(y, rng, shuffle):
    """Per-class index lists, in first-seen class order."""
    labels = []
    groups = []
    for i, value in _benumerate(y):
        for k, label in _benumerate(labels):
            if label == value:
                groups[k].append(i)
                break
        else:
            labels.append(value)
            groups.append([i])
    if shuffle:
        for group in groups:
            rng.shuffle(group)
    return groups


def train_test_split(*arrays, test_size=None, train_size=None, random_state=None,
                     shuffle=True, stratify=None):
    """Split any number of equal-length sequences into train and test parts.

    Returns `[a_train, a_test, b_train, b_test, ...]` like scikit-learn.
    `stratify=y` keeps the class proportions of `y` in both parts.
    """
    if not arrays:
        raise ValueError("At least one array required as input")
    if _blen(arrays) == 2 and arrays[1] is None:        # old (X, y=None) form
        arrays = arrays[:1]
    arrays = [_as_rows(a) for a in arrays]
    n = _blen(arrays[0])
    for a in arrays:
        if _blen(a) != n:
            raise ValueError("X and y must have the same length")
    if test_size is None:
        if train_size is None:
            test_size = 0.25
        elif 0.0 < train_size < 1.0:
            test_size = n - _bint(n * train_size)
        else:
            test_size = n - _bint(train_size)
    if 0.0 < test_size < 1.0:
        n_test = _bint(n * test_size + 0.5)
    else:
        n_test = _bint(test_size)
    if n_test < 0 or n_test > n:
        raise ValueError("test_size out of range")
    n_train = n - n_test
    rng = _Rng(random_state)
    if stratify is not None:
        if not shuffle:
            raise ValueError("stratify needs shuffle=True")
        if not _bisinstance(stratify, _blist):
            stratify = _blist(stratify)
        if _blen(stratify) != n:
            raise ValueError("stratify must have one label per sample")
        groups = _stratified_order(stratify, rng, True)
        if n_test < _blen(groups) or n_train < _blen(groups):
            raise ValueError("test and train parts must each hold one sample per class")
        # Largest-remainder allocation of the test part across the classes.
        counts = [(_blen(g) * n_test) // n for g in groups]
        order = _bsorted(_brange(_blen(groups)),
                         key=lambda k: -((_blen(groups[k]) * n_test) % n))
        short = n_test - _bsum(counts)
        for k in order:
            if short <= 0:
                break
            if counts[k] < _blen(groups[k]):
                counts[k] += 1
                short -= 1
        test_idx = []
        train_idx = []
        for k, group in _benumerate(groups):
            test_idx.extend(group[:counts[k]])
            train_idx.extend(group[counts[k]:])
        rng.shuffle(train_idx)
        rng.shuffle(test_idx)
    else:
        idx = _blist(_brange(n))
        if shuffle:
            rng.shuffle(idx)
        train_idx = idx[:n_train]
        test_idx = idx[n_train:]
    out = []
    for a in arrays:
        out.append([a[i] for i in train_idx])
        out.append([a[i] for i in test_idx])
    return out


class StratifiedKFold:
    """K folds that each keep the class proportions of `y`."""

    def __init__(self, n_splits=5, shuffle=False, random_state=None):
        if n_splits < 2:
            raise ValueError("n_splits must be at least 2")
        self.n_splits = n_splits
        self.shuffle = shuffle
        self.random_state = random_state

    def get_n_splits(self, X=None, y=None):
        return self.n_splits

    def split(self, X, y):
        if not _bisinstance(y, _blist):
            y = _blist(y)
        groups = _stratified_order(y, _Rng(self.random_state), self.shuffle)
        k = self.n_splits
        for group in groups:
            if _blen(group) < k:
                raise ValueError("n_splits is greater than the members of a class")
        folds = [[] for _ in _brange(k)]
        for group in groups:
            for j, i in _benumerate(group):
                folds[j % k].append(i)
        out = []
        for i in _brange(k):
            train_idx = []
            for j in _brange(k):
                if j != i:
                    train_idx.extend(folds[j])
            out.append((_bsorted(train_idx), _bsorted(folds[i])))
        return out


def classification_report(y_true, y_pred, labels=None, digits=2, output_dict=False,
                          zero_division=0.0):
    """Per-class precision, recall, F1 and support, as text or as a dict."""
    y_true = _blist(y_true)
    y_pred = _blist(y_pred)
    if labels is None:
        labels = []
        for value in y_true + y_pred:
            if value not in labels:
                labels.append(value)
        labels = _bsorted(labels)
    rows = {}
    total = _blen(y_true)
    for label in labels:
        tp = fp = fn = 0
        for t, p in _bzip(y_true, y_pred):
            if p == label and t == label:
                tp += 1
            elif p == label:
                fp += 1
            elif t == label:
                fn += 1
        precision = tp / (tp + fp) if tp + fp else zero_division
        recall = tp / (tp + fn) if tp + fn else zero_division
        f1 = 2.0 * precision * recall / (precision + recall) \
            if precision + recall else zero_division
        rows[_bstr(label)] = {'precision': precision, 'recall': recall,
                              'f1-score': f1, 'support': tp + fn}
    count = _blen(labels) or 1
    macro = {'support': total}
    weighted = {'support': total}
    for key in ('precision', 'recall', 'f1-score'):
        macro[key] = _bsum(r[key] for r in rows.values()) / count
        weighted[key] = (_bsum(r[key] * r['support'] for r in rows.values()) / total
                         if total else 0.0)
    accuracy = accuracy_score(y_true, y_pred) if total else 0.0
    if output_dict:
        out = {key: row for key, row in rows.items()}
        out['accuracy'] = accuracy
        out['macro avg'] = macro
        out['weighted avg'] = weighted
        return out
    width = _bmax([_blen('weighted avg')] + [_blen(name) for name in rows])

    def pad(text, size):
        text = _bstr(text)
        return ' ' * (size - _blen(text)) + text

    def num(value):
        return pad('%.*f' % (digits, value), 10)

    lines = [pad('', width) + pad('precision', 10) + pad('recall', 10)
             + pad('f1-score', 10) + pad('support', 10), '']
    for label in labels:
        row = rows[_bstr(label)]
        lines.append(pad(label, width) + num(row['precision']) + num(row['recall'])
                     + num(row['f1-score']) + pad(row['support'], 10))
    lines.append('')
    lines.append(pad('accuracy', width) + pad('', 20) + num(accuracy) + pad(total, 10))
    for name, row in (('macro avg', macro), ('weighted avg', weighted)):
        lines.append(pad(name, width) + num(row['precision']) + num(row['recall'])
                     + num(row['f1-score']) + pad(total, 10))
    return '\n'.join(lines) + '\n'


class _Namespace:
    """A submodule stand-in: `import sklearn.<name>` resolves to one of these."""


def _namespace(**members):
    ns = _Namespace()
    for key, value in members.items():
        setattr(ns, key, value)
    return ns


model_selection.train_test_split = train_test_split
model_selection.StratifiedKFold = StratifiedKFold
metrics.classification_report = classification_report
pipeline.make_pipeline = make_pipeline
impute = _namespace(SimpleImputer=SimpleImputer)
base = _namespace(BaseEstimator=BaseEstimator, TransformerMixin=TransformerMixin,
                  ClassifierMixin=ClassifierMixin, RegressorMixin=RegressorMixin,
                  ClusterMixin=ClusterMixin, clone=clone)
exceptions = _namespace(NotFittedError=NotFittedError)
neighbors = _namespace(KNeighborsClassifier=KNeighborsClassifier,
                       KNeighborsRegressor=KNeighborsRegressor)
naive_bayes = _namespace(GaussianNB=GaussianNB)

_SUBMODULES = ('linear_model', 'svm', 'preprocessing', 'compose', 'pipeline',
               'persistence', 'metrics', 'model_selection', 'tree', 'ensemble',
               'cluster', 'decomposition', 'neural_network', 'impute', 'base',
               'exceptions', 'neighbors', 'naive_bayes')


def _register_submodules():
    # MicroPython's import consults sys.modules for every dotted level before
    # it looks for a file, so an entry here is all `import sklearn.metrics` and
    # `from sklearn.metrics import f1_score` need.  The package's own name is
    # `sklearn` on the device and under the host test runner alike.
    try:
        import sys
        modules = sys.modules
    except (ImportError, AttributeError):
        return
    scope = globals()
    for name in _SUBMODULES:
        modules[__name__ + '.' + name] = scope[name]


_register_submodules()

__all__ += ['neighbors', 'naive_bayes', 'KNeighborsClassifier',
            'KNeighborsRegressor', 'GaussianNB', 'impute', 'base', 'exceptions', 'clone', 'NotFittedError',
            'BaseEstimator', 'TransformerMixin', 'ClassifierMixin',
            'RegressorMixin', 'ClusterMixin', 'StratifiedKFold',
            'classification_report', '__version__']
