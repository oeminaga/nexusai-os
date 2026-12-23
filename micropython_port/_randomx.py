"""Names `random` does not have in the C module; `random.<name>` finds them
here (nexusai_mp.c, stdlibx_attr).  Never for keys: use os.urandom()."""
import math as _m
import random as _r


def shuffle(x):
    for i in range(len(x) - 1, 0, -1):
        j = _r.randrange(i + 1)
        x[i], x[j] = x[j], x[i]


def sample(population, k):
    pool = list(population)
    n = len(pool)
    if k < 0 or k > n:
        raise ValueError("sample larger than population or negative")
    for i in range(k):
        j = _r.randrange(i, n)
        pool[i], pool[j] = pool[j], pool[i]
    return pool[:k]


def choices(population, weights=None, *, cum_weights=None, k=1):
    n = len(population)
    if n == 0:
        raise IndexError("cannot choose from an empty population")
    if cum_weights is None:
        if weights is None:
            return [population[_r.randrange(n)] for _ in range(k)]
        cum = []
        total = 0
        for w in weights:
            total += w
            cum.append(total)
    elif weights is not None:
        raise TypeError("give weights or cum_weights, not both")
    else:
        cum = list(cum_weights)
    if len(cum) != n:
        raise ValueError("one weight for each item is needed")
    if not cum[-1] > 0:
        raise ValueError("the sum of the weights must be over zero")
    out = []
    for _ in range(k):
        at = _r.random() * cum[-1]
        lo = 0
        hi = n - 1
        while lo < hi:
            mid = (lo + hi) // 2
            if at < cum[mid]:
                hi = mid
            else:
                lo = mid + 1
        out.append(population[lo])
    return out


def gauss(mu=0.0, sigma=1.0):
    r = _m.sqrt(-2.0 * _m.log(1.0 - _r.random()))
    return mu + sigma * r * _m.cos(2.0 * _m.pi * _r.random())


def normalvariate(mu=0.0, sigma=1.0):
    return gauss(mu, sigma)


def expovariate(lambd=1.0):
    return -_m.log(1.0 - _r.random()) / lambd


def triangular(low=0.0, high=1.0, mode=None):
    if high == low:
        return low
    u = _r.random()
    c = 0.5 if mode is None else (mode - low) / (high - low)
    if u > c:
        u = 1.0 - u
        c = 1.0 - c
        low, high = high, low
    return low + (high - low) * _m.sqrt(u * c)


def randbytes(n):
    return bytes([_r.getrandbits(8) for _ in range(n)])
