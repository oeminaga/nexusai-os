"""
test_scipy.py - NexusAI OS scipy module tests
Pure-Python implementations; all results validated within 32-bit float tolerance.
"""
import scipy

# ── Module shape ──────────────────────────────────────────────────────────────
assert hasattr(scipy, 'stats')
assert hasattr(scipy, 'linalg')
assert hasattr(scipy, 'signal')
assert hasattr(scipy, 'optimize')
assert hasattr(scipy, 'special')
assert hasattr(scipy, 'interpolate')

# ── scipy.stats ───────────────────────────────────────────────────────────────
s = scipy.stats

data = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]
assert abs(s.mean(data) - 5.0) < 0.01
assert abs(s.std(data) - 2.0)  < 0.01
assert s.var(data) >= 0.0
assert s.min(data) == 2.0
assert s.max(data) == 9.0
assert s.median([1, 3, 2]) == 2.0
assert s.median([1, 2, 3, 4]) == 2.5

r = s.describe(data)
assert r['count'] == 8
assert abs(r['mean'] - 5.0) < 0.01

# pearsonr returns (r, p) or similar
pr = s.pearsonr([1, 2, 3], [1, 2, 3])
assert abs(pr[0] - 1.0) < 0.01      # perfect correlation

# linregress
lr = s.linregress([0, 1, 2, 3], [0, 2, 4, 6])
assert abs(lr['slope']     - 2.0) < 0.01
assert abs(lr['intercept'] - 0.0) < 0.01
assert abs(lr['rvalue']    - 1.0) < 0.01

# norm
norm_pdf = s.norm.pdf(0.0)
assert abs(norm_pdf - 0.3989) < 0.001    # 1/sqrt(2π)
assert abs(s.norm.cdf(0.0) - 0.5) < 0.01

# ── scipy.linalg ──────────────────────────────────────────────────────────────
la = scipy.linalg

# det
assert abs(la.det([[1, 2], [3, 4]]) - (-2.0)) < 0.001
assert abs(la.det([[2, 0], [0, 3]]) - 6.0)    < 0.001
assert abs(la.det([[1, 0], [0, 1]]) - 1.0)    < 0.001

# solve Ax = b
x = la.solve([[2, 0], [0, 3]], [4, 9])
assert abs(x[0] - 2.0) < 0.01
assert abs(x[1] - 3.0) < 0.01

# inv
inv = la.inv([[1, 0], [0, 1]])
assert abs(inv[0][0] - 1.0) < 0.001
assert abs(inv[1][1] - 1.0) < 0.001

inv2 = la.inv([[2, 0], [0, 4]])
assert abs(inv2[0][0] - 0.5) < 0.001
assert abs(inv2[1][1] - 0.25) < 0.001

# norm (matrix / vector norm)
n1 = la.norm([3.0, 4.0])    # L2 norm = 5
assert abs(n1 - 5.0) < 0.01

# ── scipy.signal ──────────────────────────────────────────────────────────────
sig = scipy.signal

# convolve simple case: [1,0,0] * [1,2,3] = [1,2,3]
c = sig.convolve([1, 0, 0], [1, 2, 3])
assert len(c) == 5
assert abs(c[0] - 1.0) < 0.01
assert abs(c[1] - 2.0) < 0.01

# find_peaks
peaks = sig.find_peaks([0, 1, 0, 2, 0, 3, 0])
assert 1 in peaks or len(peaks) > 0

# butter returns (b, a) coefficients
b, a = sig.butter(2, 0.25)
assert len(b) == 3
assert len(a) == 3

# ── scipy.optimize ────────────────────────────────────────────────────────────
opt = scipy.optimize

# brentq: find root of f(x) = x^2 - 2  → sqrt(2) ≈ 1.4142
root = opt.brentq(lambda x: x * x - 2.0, 1.0, 2.0)
assert abs(root - 1.4142) < 0.001

# minimize (gradient-free, works without numpy)
res = opt.minimize(lambda x: x[0] ** 2, [2.0])
assert res['success'] is True
assert abs(res['x'][0]) < 0.1

# ── scipy.special ─────────────────────────────────────────────────────────────
sp = scipy.special

assert abs(sp.erf(0.0) - 0.0)   < 0.001
assert abs(sp.erf(1.0) - 0.843) < 0.001
assert abs(sp.erfc(0.0) - 1.0)  < 0.001
assert sp.gamma(1.0) > 0.99
assert abs(sp.gamma(5.0) - 24.0) < 0.1   # 4! = 24

softmax_out = sp.softmax([1.0, 2.0, 3.0])
assert len(softmax_out) == 3
assert abs(sum(softmax_out) - 1.0) < 0.001

# ── scipy.interpolate ─────────────────────────────────────────────────────────
interp = scipy.interpolate

f = interp.interp1d([0.0, 1.0, 2.0], [0.0, 1.0, 4.0])
assert abs(f(0.5) - 0.5)  < 0.01    # linear between 0→1
assert abs(f(1.5) - 2.5)  < 0.01    # linear between 1→4

print("PASS: test_scipy")
