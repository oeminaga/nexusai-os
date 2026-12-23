"""Names `math` does not have in the C module; `math.<name>` finds them here
(nexusai_mp.c, stdlibx_attr).  Integers hold 63 bits: a larger result raises
OverflowError.  Floats are single precision."""
import math as _m


def _int(v):
    if not isinstance(v, int):
        raise TypeError("an integer is needed")
    return int(v)


def _count(v):
    v = _int(v)
    if v < 0:
        raise ValueError("must not be negative")
    return v


def gcd(*values):
    a = 0
    for b in values:
        b = abs(_int(b))
        while b:
            a, b = b, a % b
    return a


def lcm(*values):
    out = 1
    for v in values:
        v = abs(_int(v))
        if v == 0:
            return 0
        out = out // gcd(out, v) * v
    return out


def isqrt(n):
    n = _count(n)
    if n < 2:
        return n
    x = 1
    while x <= n // x:
        x *= 2
    while True:             # Newton, from above
        y = (x + n // x) // 2
        if y >= x:
            return x
        x = y


def perm(n, k=None):
    n = _count(n)
    k = n if k is None else _count(k)
    if k > n:
        return 0
    out = 1
    for i in range(n - k + 1, n + 1):
        out *= i
    return out


def comb(n, k):
    n = _count(n)
    k = _count(k)
    if k > n:
        return 0
    out = 1
    for i in range(1, min(k, n - k) + 1):
        # Divide first, so that only a result that does not fit overflows.
        f = n - i + 1
        g = gcd(out, i)
        out = out // g * (f // (i // g))
    return out


def prod(values, *, start=1):
    for v in values:
        start *= v
    return start


def hypot(*values):
    values = [abs(float(v)) for v in values]
    for v in values:
        if _m.isinf(v):
            return v
    for v in values:
        if _m.isnan(v):
            return v
    big = max(values) if values else 0.0
    if big == 0:
        return 0.0
    # Scaled: 1e30 squared is over the single-precision range.
    return big * _m.sqrt(sum([(v / big) * (v / big) for v in values]))


def dist(p, q):
    p = list(p)
    q = list(q)
    if len(p) != len(q):
        raise ValueError("both points must have the same number of dimensions")
    return hypot(*[a - b for a, b in zip(p, q)])


def fsum(values):
    """Sum with compensation: closer than sum(), not exact as in CPython."""
    total = 0.0
    lost = 0.0
    for v in values:
        v = float(v)
        t = total + v
        if abs(total) >= abs(v):
            lost += (total - t) + v
        else:
            lost += (v - t) + total
        total = t
    return total if _m.isinf(total) or _m.isnan(total) else total + lost


def cbrt(x):
    x = float(x)
    if x == 0 or _m.isinf(x) or _m.isnan(x):
        return x
    r = _m.pow(abs(x), 1 / 3)
    r -= (r - abs(x) / (r * r)) / 3
    return -r if x < 0 else r


def exp2(x):
    return _m.pow(2.0, x)


def log1p(x):
    x = float(x)
    u = 1.0 + x
    if u == 1.0 or _m.isinf(u):
        return x
    return _m.log(u) * (x / (u - 1.0))
