# skimage -- lightweight NexusAI OS implementation for MicroPython bare-metal
#
# Phase 6: filters, morphology, measure, exposure, color.
# Phase 7: transform (resize/rescale/rotate/warp) + feature (canny/harris).
# Constraints: MICROPY_FLOAT_IMPL_FLOAT (32-bit), MICROPY_LONGINT_IMPL_NONE,
#              no @property, no set(), no collections, no NumPy.
#
# Image conventions:
#   * 2D images are list-of-lists, image[row][col], uint8 (0..255) or float.
#   * RGB images are image[row][col][channel] with channel in {0,1,2}, uint8.
#   * HSV images are image[row][col][channel], H/S/V each in [0.0, 1.0].
#   * Footprints (structuring elements) are list-of-lists of 0/1, the centre
#     is at (rows//2, cols//2). 3x3 square is the implicit default when no
#     footprint is supplied.
#
# Hardware acceleration:
#   When running inside the NexusAI OS kernel the _skaccel native module
#   exposes hot paths (gauss_blur_u8, sobel_u8, otsu_from_hist). We try-import
#   it and gate the accelerated path behind _HAS_SKACCEL; the pure-Python
#   fallback used on the host CPython test runner produces identical numerical
#   results.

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
_btuple      = tuple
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

_bytes = bytes
_bytearray = bytearray


def _f32_bytes(seq):
    if _HAS_ARRAY:
        return _bytes(_array.array('f', [_bfloat(x) for x in seq]))
    raise RuntimeError("array module required for _f32_bytes")


def _u32_bytes(seq):
    if _HAS_ARRAY:
        return _bytes(_array.array('I', [_bint(x) for x in seq]))
    raise RuntimeError("array module required for _u32_bytes")


def _u8_bytes(seq):
    return _bytes(bytearray([_bint(x) & 0xFF for x in seq]))


def _bytes_to_u8(buf):
    return _blist(buf)


def _bytes_to_u32(buf):
    if _HAS_ARRAY:
        a = _array.array('I', buf if _bisinstance(buf, _bytes) else _bytes(buf))
        return _blist(a)
    raise RuntimeError("array module required for _bytes_to_u32")


# ─── elementary math helpers ─────────────────────────────────────────────────

def _sqrt(x):
    if x <= 0.0:
        return 0.0
    s = _bfloat(x)
    for _ in _brange(40):
        s = (s + x / s) * 0.5
    return s


def _exp(x):
    if x > 88.0:
        return 1e38
    if x < -88.0:
        return 0.0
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
        return -1e38
    if x == 1.0:
        return 0.0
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


def _pow(base, exp):
    # x ** y for y real, x >= 0. We do not handle negative bases.
    if base <= 0.0:
        if exp == 0.0:
            return 1.0
        return 0.0
    return _exp(exp * _log(base))


_PI = 3.141592653589793
_TWO_PI = 6.283185307179586
_HALF_PI = 1.5707963267948966


def _sin(x):
    """Sine via Taylor series after range reduction to [-pi, pi]."""
    # Reduce to [-pi, pi].
    x = x - _bint(x / _TWO_PI) * _TWO_PI
    if x > _PI:
        x -= _TWO_PI
    elif x < -_PI:
        x += _TWO_PI
    # Further reduce to [-pi/2, pi/2].
    if x > _HALF_PI:
        x = _PI - x
    elif x < -_HALF_PI:
        x = -_PI - x
    # Taylor: x - x^3/6 + x^5/120 - x^7/5040 + x^9/362880 - x^11/39916800
    x2 = x * x
    s = x
    t = x
    t = -t * x2 / 6.0
    s += t
    t = -t * x2 / (4.0 * 5.0)
    s += t
    t = -t * x2 / (6.0 * 7.0)
    s += t
    t = -t * x2 / (8.0 * 9.0)
    s += t
    t = -t * x2 / (10.0 * 11.0)
    s += t
    return s


def _cos(x):
    return _sin(x + _HALF_PI)


# ─── image shape helpers ─────────────────────────────────────────────────────

def _shape(image):
    """(rows, cols) for a 2D image. ValueError on empty/non-rectangular."""
    if not image:
        return (0, 0)
    rows = _blen(image)
    cols = _blen(image[0])
    for r in _brange(1, rows):
        if _blen(image[r]) != cols:
            raise ValueError("non-rectangular image")
    return (rows, cols)


def _shape_rgb(image):
    """(rows, cols, channels) for an RGB-style image."""
    if not image:
        return (0, 0, 0)
    rows = _blen(image)
    cols = _blen(image[0])
    if cols == 0:
        return (rows, 0, 0)
    channels = _blen(image[0][0])
    return (rows, cols, channels)


def _flatten_u8(image):
    """Flatten a 2D uint8 image to a row-major bytes object."""
    rows, cols = _shape(image)
    out = _bytearray(rows * cols)
    k = 0
    for r in _brange(rows):
        row = image[r]
        for c in _brange(cols):
            v = _bint(row[c])
            if v < 0:
                v = 0
            elif v > 255:
                v = 255
            out[k] = v
            k += 1
    return _bytes(out), rows, cols


def _unflatten_u8(buf, rows, cols):
    """Inverse of _flatten_u8."""
    out = []
    k = 0
    for _r in _brange(rows):
        row = []
        for _c in _brange(cols):
            row.append(buf[k])
            k += 1
        out.append(row)
    return out


def _to_uint8(image):
    """Best-effort coerce a 2D float/int image to uint8 (clamped)."""
    rows, cols = _shape(image)
    out = []
    for r in _brange(rows):
        row = []
        for c in _brange(cols):
            v = _bint(image[r][c] + 0.5) if _bisinstance(image[r][c], _bfloat) else _bint(image[r][c])
            if v < 0:
                v = 0
            elif v > 255:
                v = 255
            row.append(v)
        out.append(row)
    return out


def _to_float(image):
    """Coerce a 2D image to float."""
    rows, cols = _shape(image)
    out = []
    for r in _brange(rows):
        row = []
        for c in _brange(cols):
            row.append(_bfloat(image[r][c]))
        out.append(row)
    return out


def _empty_image(rows, cols, fill=0):
    return [[fill] * cols for _ in _brange(rows)]


def _max_u8(image):
    rows, cols = _shape(image)
    m = 0
    for r in _brange(rows):
        for c in _brange(cols):
            v = image[r][c]
            if v > m:
                m = v
    return m


def _min_u8(image):
    rows, cols = _shape(image)
    if rows == 0 or cols == 0:
        return 0
    m = image[0][0]
    for r in _brange(rows):
        for c in _brange(cols):
            v = image[r][c]
            if v < m:
                m = v
    return m


def _histogram_u8(image):
    """Return a list of 256 bin counts."""
    rows, cols = _shape(image)
    hist = [0] * 256
    for r in _brange(rows):
        for c in _brange(cols):
            v = _bint(image[r][c])
            if v < 0:
                v = 0
            elif v > 255:
                v = 255
            hist[v] += 1
    return hist


# ─── reflect padding helper ──────────────────────────────────────────────────

def _reflect(idx, n):
    """Reflective extension on [0, n)."""
    if idx < 0:
        idx = -idx
    if idx >= n:
        idx = 2 * n - 2 - idx
    if idx < 0:
        idx = 0
    elif idx >= n:
        idx = n - 1
    return idx


# ─── Gaussian kernel ─────────────────────────────────────────────────────────

def _gaussian_kernel_1d(sigma, radius=None):
    """Compute a 1D Gaussian kernel normalised to sum to 1."""
    if sigma <= 0.0:
        return [1.0]
    if radius is None:
        # 3-sigma truncation, matches scikit-image default.
        radius = _bint(3.0 * sigma + 0.5)
        if radius < 1:
            radius = 1
    klen = 2 * radius + 1
    inv2s2 = 1.0 / (2.0 * sigma * sigma)
    k = []
    for i in _brange(klen):
        d = _bfloat(i - radius)
        k.append(_exp(-d * d * inv2s2))
    s = _bsum(k)
    if s > 0.0:
        for i in _brange(klen):
            k[i] /= s
    return k


# ─── filters submodule ───────────────────────────────────────────────────────

class filters:
    """Image filtering: gaussian, sobel, threshold_*, median."""

    @staticmethod
    def gaussian(image, sigma):
        """Gaussian blur with reflect padding. Returns same-shape uint8 image
        if input is uint8, else float image."""
        rows, cols = _shape(image)
        kernel = _gaussian_kernel_1d(sigma)
        # Detect uint8 input by spot-check.
        sample_v = image[0][0] if (rows and cols) else 0
        is_uint = _bisinstance(sample_v, _bint) or (
            _bisinstance(sample_v, _bfloat) and sample_v == _bint(sample_v) and 0 <= sample_v <= 255
        )
        if is_uint and _HAS_SKACCEL and _HAS_ARRAY:
            buf_in, _, _ = _flatten_u8(image)
            buf_out = _bytearray(rows * cols)
            kbuf = _f32_bytes(kernel)
            _skacc.gauss_blur_u8(buf_in, buf_out, cols, rows, kbuf)
            return _unflatten_u8(buf_out, rows, cols)
        # Pure-Python: float convolution + (optional) round-back.
        klen = _blen(kernel)
        radius = klen // 2
        # Horizontal pass
        h_pass = _empty_image(rows, cols, 0.0)
        for r in _brange(rows):
            row_in = image[r]
            row_out = h_pass[r]
            for c in _brange(cols):
                acc = 0.0
                for k in _brange(klen):
                    ci = _reflect(c + k - radius, cols)
                    acc += _bfloat(row_in[ci]) * kernel[k]
                row_out[c] = acc
        # Vertical pass
        v_pass = _empty_image(rows, cols, 0.0)
        for c in _brange(cols):
            for r in _brange(rows):
                acc = 0.0
                for k in _brange(klen):
                    ri = _reflect(r + k - radius, rows)
                    acc += h_pass[ri][c] * kernel[k]
                v_pass[r][c] = acc
        if is_uint:
            out = _empty_image(rows, cols, 0)
            for r in _brange(rows):
                for c in _brange(cols):
                    v = v_pass[r][c] + 0.5
                    if v < 0.0:
                        v = 0
                    elif v >= 255.5:
                        v = 255
                    else:
                        v = _bint(v)
                    out[r][c] = v
            return out
        return v_pass

    @staticmethod
    def sobel(image):
        """Sobel gradient magnitude. Returns float32 image normalised so a
        full-range step edge maps to ~255 (in same scale as input)."""
        rows, cols = _shape(image)
        if _HAS_SKACCEL and _HAS_ARRAY:
            # Coerce to uint8 if not already.
            sample_v = image[0][0] if (rows and cols) else 0
            is_uint = _bisinstance(sample_v, _bint) or (
                _bisinstance(sample_v, _bfloat) and 0.0 <= sample_v <= 255.0
            )
            if is_uint:
                buf_in, _, _ = _flatten_u8(image)
                buf_out = _bytearray(rows * cols)
                _skacc.sobel_u8(buf_in, buf_out, cols, rows)
                # Return as floats (skimage convention).
                return [[_bfloat(buf_out[r * cols + c]) for c in _brange(cols)] for r in _brange(rows)]
        out = _empty_image(rows, cols, 0.0)
        for r in _brange(rows):
            for c in _brange(cols):
                p00 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c - 1, cols)])
                p01 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c, cols)])
                p02 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c + 1, cols)])
                p10 = _bfloat(image[_reflect(r, rows)][_reflect(c - 1, cols)])
                p12 = _bfloat(image[_reflect(r, rows)][_reflect(c + 1, cols)])
                p20 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c - 1, cols)])
                p21 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c, cols)])
                p22 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c + 1, cols)])
                gx = -p00 + p02 - 2.0 * p10 + 2.0 * p12 - p20 + p22
                gy = -p00 - 2.0 * p01 - p02 + p20 + 2.0 * p21 + p22
                # Same /4 normalisation as the accelerator.
                out[r][c] = 0.25 * _sqrt(gx * gx + gy * gy)
        return out

    @staticmethod
    def threshold_otsu(image):
        """Otsu's between-class-variance threshold. Returns float."""
        hist = _histogram_u8(image)
        if _HAS_SKACCEL and _HAS_ARRAY:
            hbuf = _u32_bytes(hist)
            tbuf = _bytearray(4)
            _skacc.otsu_from_hist(hbuf, tbuf)
            t = _bytes_to_u32(tbuf)[0]
            return _bfloat(t)
        # Pure Python.
        total = _bsum(hist)
        if total == 0:
            return 0.0
        sum_all = 0.0
        for i in _brange(256):
            sum_all += i * hist[i]
        sum_b = 0.0
        w_b = 0
        max_var = -1.0
        best_t = 0
        for t in _brange(256):
            c = hist[t]
            w_b += c
            if w_b == 0:
                continue
            w_f = total - w_b
            if w_f == 0:
                break
            sum_b += t * c
            m_b = sum_b / w_b
            m_f = (sum_all - sum_b) / w_f
            dm = m_b - m_f
            var_between = w_b * w_f * dm * dm
            if var_between > max_var:
                max_var = var_between
                best_t = t
        return _bfloat(best_t)

    @staticmethod
    def threshold_li(image):
        """Li's iterative threshold (cross-entropy minimisation)."""
        rows, cols = _shape(image)
        if rows == 0 or cols == 0:
            return 0.0
        # Initial guess: image mean.
        n = rows * cols
        s = 0.0
        for r in _brange(rows):
            for c in _brange(cols):
                s += _bfloat(image[r][c])
        t = s / n
        # Iterate: t' = (mean_below + mean_above) / 2 weighted by mean log-ratio
        # We use the classic Li iteration:
        #   t_new = (mean_below - mean_above) / (log(mean_below) - log(mean_above))
        # which is equivalent to setting d/dt of cross-entropy to zero.
        prev_t = -1.0
        for _ in _brange(64):
            sum_below = 0.0
            n_below = 0
            sum_above = 0.0
            n_above = 0
            for r in _brange(rows):
                for c in _brange(cols):
                    v = _bfloat(image[r][c])
                    if v < t:
                        sum_below += v
                        n_below += 1
                    else:
                        sum_above += v
                        n_above += 1
            if n_below == 0 or n_above == 0:
                break
            m_below = sum_below / n_below
            m_above = sum_above / n_above
            if m_below <= 0.0:
                m_below = 1e-6
            if m_above <= 0.0:
                m_above = 1e-6
            denom = _log(m_above) - _log(m_below)
            if _babs(denom) < 1e-12:
                break
            t_new = (m_above - m_below) / denom
            if _babs(t_new - t) < 0.5:
                t = t_new
                break
            prev_t = t
            t = t_new
        return t

    @staticmethod
    def threshold_mean(image):
        """The image mean — a trivial baseline threshold."""
        rows, cols = _shape(image)
        if rows == 0 or cols == 0:
            return 0.0
        s = 0.0
        for r in _brange(rows):
            for c in _brange(cols):
                s += _bfloat(image[r][c])
        return s / (rows * cols)

    @staticmethod
    def median(image, footprint=None):
        """Median filter on uint8 image with reflect padding."""
        rows, cols = _shape(image)
        if footprint is None:
            footprint = [[1, 1, 1], [1, 1, 1], [1, 1, 1]]
        f_rows = _blen(footprint)
        f_cols = _blen(footprint[0]) if f_rows else 0
        cy = f_rows // 2
        cx = f_cols // 2
        # Collect (dy, dx) offsets where footprint == 1.
        offsets = []
        for fy in _brange(f_rows):
            for fx in _brange(f_cols):
                if footprint[fy][fx]:
                    offsets.append((fy - cy, fx - cx))
        out = _empty_image(rows, cols, 0)
        for r in _brange(rows):
            for c in _brange(cols):
                vals = []
                for (dy, dx) in offsets:
                    rr = _reflect(r + dy, rows)
                    cc = _reflect(c + dx, cols)
                    vals.append(_bint(image[rr][cc]))
                vals.sort()
                m = vals[_blen(vals) // 2]
                if m < 0:
                    m = 0
                elif m > 255:
                    m = 255
                out[r][c] = m
        return out


# ─── morphology submodule ────────────────────────────────────────────────────

def _default_footprint():
    return [[1, 1, 1], [1, 1, 1], [1, 1, 1]]


def _bin_morph(image, footprint, op):
    """Generic binary morph: op = 'erode' or 'dilate'.
       For erode, output[r][c] = 1 iff ALL footprint=1 neighbours are 1.
       For dilate, output[r][c] = 1 iff ANY footprint=1 neighbour is 1."""
    rows, cols = _shape(image)
    if footprint is None:
        footprint = _default_footprint()
    f_rows = _blen(footprint)
    f_cols = _blen(footprint[0]) if f_rows else 0
    cy = f_rows // 2
    cx = f_cols // 2
    offsets = []
    for fy in _brange(f_rows):
        for fx in _brange(f_cols):
            if footprint[fy][fx]:
                offsets.append((fy - cy, fx - cx))
    out = _empty_image(rows, cols, 0)
    for r in _brange(rows):
        for c in _brange(cols):
            if op == 'erode':
                v = 1
                for (dy, dx) in offsets:
                    rr = r + dy
                    cc = c + dx
                    # Out-of-bounds counts as 0 for erosion (boundary fg shrinks).
                    if rr < 0 or rr >= rows or cc < 0 or cc >= cols:
                        v = 0
                        break
                    if not image[rr][cc]:
                        v = 0
                        break
            else:  # dilate
                v = 0
                for (dy, dx) in offsets:
                    rr = r + dy
                    cc = c + dx
                    if rr < 0 or rr >= rows or cc < 0 or cc >= cols:
                        continue
                    if image[rr][cc]:
                        v = 1
                        break
            out[r][c] = 1 if v else 0
    return out


class morphology:
    """Binary morphology + skeletonisation."""

    @staticmethod
    def binary_erosion(image, footprint=None):
        return _bin_morph(image, footprint, 'erode')

    @staticmethod
    def binary_dilation(image, footprint=None):
        return _bin_morph(image, footprint, 'dilate')

    @staticmethod
    def binary_opening(image, footprint=None):
        return _bin_morph(_bin_morph(image, footprint, 'erode'), footprint, 'dilate')

    @staticmethod
    def binary_closing(image, footprint=None):
        return _bin_morph(_bin_morph(image, footprint, 'dilate'), footprint, 'erode')

    @staticmethod
    def skeletonize(image):
        """Zhang-Suen iterative thinning."""
        rows, cols = _shape(image)
        # Work on a 0/1 copy.
        img = [[1 if image[r][c] else 0 for c in _brange(cols)] for r in _brange(rows)]

        def neighbours(r, c):
            # P2..P9 in Zhang-Suen order:
            # P2=above, P3=above-right, P4=right, P5=below-right,
            # P6=below, P7=below-left, P8=left, P9=above-left.
            p2 = img[r - 1][c] if r - 1 >= 0 else 0
            p3 = img[r - 1][c + 1] if (r - 1 >= 0 and c + 1 < cols) else 0
            p4 = img[r][c + 1] if c + 1 < cols else 0
            p5 = img[r + 1][c + 1] if (r + 1 < rows and c + 1 < cols) else 0
            p6 = img[r + 1][c] if r + 1 < rows else 0
            p7 = img[r + 1][c - 1] if (r + 1 < rows and c - 1 >= 0) else 0
            p8 = img[r][c - 1] if c - 1 >= 0 else 0
            p9 = img[r - 1][c - 1] if (r - 1 >= 0 and c - 1 >= 0) else 0
            return (p2, p3, p4, p5, p6, p7, p8, p9)

        def transitions(seq):
            # Number of 0→1 transitions in p2,p3,...,p9,p2.
            count = 0
            n = _blen(seq)
            for i in _brange(n):
                a = seq[i]
                b = seq[(i + 1) % n]
                if a == 0 and b == 1:
                    count += 1
            return count

        changed = True
        while changed:
            changed = False
            # Step 1
            to_clear = []
            for r in _brange(rows):
                for c in _brange(cols):
                    if not img[r][c]:
                        continue
                    nb = neighbours(r, c)
                    b = _bsum(nb)
                    if b < 2 or b > 6:
                        continue
                    if transitions(nb) != 1:
                        continue
                    p2, p3, p4, p5, p6, p7, p8, p9 = nb
                    if p2 * p4 * p6 != 0:
                        continue
                    if p4 * p6 * p8 != 0:
                        continue
                    to_clear.append((r, c))
            if to_clear:
                changed = True
                for (r, c) in to_clear:
                    img[r][c] = 0
            # Step 2
            to_clear = []
            for r in _brange(rows):
                for c in _brange(cols):
                    if not img[r][c]:
                        continue
                    nb = neighbours(r, c)
                    b = _bsum(nb)
                    if b < 2 or b > 6:
                        continue
                    if transitions(nb) != 1:
                        continue
                    p2, p3, p4, p5, p6, p7, p8, p9 = nb
                    if p2 * p4 * p8 != 0:
                        continue
                    if p2 * p6 * p8 != 0:
                        continue
                    to_clear.append((r, c))
            if to_clear:
                changed = True
                for (r, c) in to_clear:
                    img[r][c] = 0
        return img


# ─── measure submodule ───────────────────────────────────────────────────────

class _RegionProps:
    """Region properties for a single connected component."""

    def __init__(self, label, area, centroid, bbox, eccentricity):
        self.label = label
        self.area = area
        self.centroid = centroid
        self.bbox = bbox
        self.eccentricity = eccentricity


class measure:
    """Connected-components labelling and region properties."""

    @staticmethod
    def label(binary_image, connectivity=1):
        """Label connected components.

        connectivity=1 → 4-connected (N, S, E, W)
        connectivity=2 → 8-connected (also diagonals)

        Returns (label_image, count) where label_image[r][c] is 0 for
        background and a 1-based integer label otherwise."""
        rows, cols = _shape(binary_image)
        if connectivity not in (1, 2):
            raise ValueError("connectivity must be 1 or 2")
        out = _empty_image(rows, cols, 0)
        if rows == 0 or cols == 0:
            return out, 0
        # Two-pass union-find.
        parent = [0]  # parent[0] = 0 (background sentinel)

        def find(x):
            r = x
            while parent[r] != r:
                r = parent[r]
            # Path compression
            while parent[x] != r:
                nx = parent[x]
                parent[x] = r
                x = nx
            return r

        def union(a, b):
            ra = find(a)
            rb = find(b)
            if ra != rb:
                # Smaller index wins (matches sklearn convention).
                if ra < rb:
                    parent[rb] = ra
                else:
                    parent[ra] = rb

        if connectivity == 1:
            offsets = ((-1, 0), (0, -1))
        else:
            offsets = ((-1, 0), (0, -1), (-1, -1), (-1, 1))

        next_label = 1
        for r in _brange(rows):
            for c in _brange(cols):
                if not binary_image[r][c]:
                    continue
                neighbours = []
                for (dy, dx) in offsets:
                    rr = r + dy
                    cc = c + dx
                    if 0 <= rr < rows and 0 <= cc < cols:
                        l = out[rr][cc]
                        if l:
                            neighbours.append(l)
                if not neighbours:
                    out[r][c] = next_label
                    parent.append(next_label)
                    next_label += 1
                else:
                    m = _bmin(neighbours)
                    out[r][c] = m
                    for l in neighbours:
                        if l != m:
                            union(m, l)

        # Second pass: relabel via root, compact to 1..count.
        remap = {}
        count = 0
        for r in _brange(rows):
            for c in _brange(cols):
                l = out[r][c]
                if l == 0:
                    continue
                root = find(l)
                if root not in remap:
                    count += 1
                    remap[root] = count
                out[r][c] = remap[root]
        return out, count

    @staticmethod
    def regionprops(label_image):
        """Compute per-region properties."""
        rows, cols = _shape(label_image)
        if rows == 0 or cols == 0:
            return []
        # Pass 1: per-label area, centroid sums, bbox.
        props = {}
        for r in _brange(rows):
            for c in _brange(cols):
                l = label_image[r][c]
                if not l:
                    continue
                if l not in props:
                    props[l] = {
                        'area': 0,
                        'sum_r': 0.0,
                        'sum_c': 0.0,
                        'min_r': r,
                        'max_r': r,
                        'min_c': c,
                        'max_c': c,
                    }
                p = props[l]
                p['area'] += 1
                p['sum_r'] += r
                p['sum_c'] += c
                if r < p['min_r']:
                    p['min_r'] = r
                if r > p['max_r']:
                    p['max_r'] = r
                if c < p['min_c']:
                    p['min_c'] = c
                if c > p['max_c']:
                    p['max_c'] = c
        # Pass 2: second moments → eccentricity from covariance eigenvalues.
        moments = {}
        for r in _brange(rows):
            for c in _brange(cols):
                l = label_image[r][c]
                if not l:
                    continue
                p = props[l]
                a = p['area']
                cr = p['sum_r'] / a
                cc = p['sum_c'] / a
                if l not in moments:
                    moments[l] = {'mrr': 0.0, 'mcc': 0.0, 'mrc': 0.0}
                m = moments[l]
                dr = r - cr
                dc = c - cc
                m['mrr'] += dr * dr
                m['mcc'] += dc * dc
                m['mrc'] += dr * dc
        # Build sorted regionprops list (by label asc).
        labels = _bsorted(props.keys())
        out = []
        for l in labels:
            p = props[l]
            a = p['area']
            cr = p['sum_r'] / a
            cc = p['sum_c'] / a
            m = moments[l]
            mrr = m['mrr'] / a
            mcc = m['mcc'] / a
            mrc = m['mrc'] / a
            # Eigenvalues of the 2x2 covariance:
            #   λ = (mrr + mcc)/2 ± sqrt(((mrr - mcc)/2)^2 + mrc^2)
            tr = mrr + mcc
            d = mrr - mcc
            disc = d * d * 0.25 + mrc * mrc
            if disc < 0.0:
                disc = 0.0
            root = _sqrt(disc)
            l_max = tr * 0.5 + root
            l_min = tr * 0.5 - root
            if l_max < 0.0:
                l_max = 0.0
            if l_min < 0.0:
                l_min = 0.0
            if l_max == 0.0:
                ecc = 0.0
            else:
                ratio = l_min / l_max
                if ratio > 1.0:
                    ratio = 1.0
                if ratio < 0.0:
                    ratio = 0.0
                ecc = _sqrt(1.0 - ratio)
            bbox = (p['min_r'], p['min_c'], p['max_r'] + 1, p['max_c'] + 1)
            out.append(_RegionProps(l, a, (cr, cc), bbox, ecc))
        return out


# ─── exposure submodule ──────────────────────────────────────────────────────

class exposure:
    """Histogram equalization, intensity rescaling, gamma adjustment."""

    @staticmethod
    def equalize_hist(image):
        """Histogram equalization on a 8-bit grayscale image. Returns uint8."""
        rows, cols = _shape(image)
        hist = _histogram_u8(image)
        n = rows * cols
        if n == 0:
            return _empty_image(rows, cols, 0)
        # Build CDF, normalised.
        cdf = [0] * 256
        s = 0
        for i in _brange(256):
            s += hist[i]
            cdf[i] = s
        # Find first non-zero CDF for proper rescaling.
        cdf_min = 0
        for i in _brange(256):
            if cdf[i] != 0:
                cdf_min = cdf[i]
                break
        denom = n - cdf_min
        if denom <= 0:
            denom = 1
        lut = [0] * 256
        for i in _brange(256):
            v = (cdf[i] - cdf_min) * 255.0 / denom
            if v < 0.0:
                v = 0.0
            elif v > 255.0:
                v = 255.0
            lut[i] = _bint(v + 0.5)
        out = _empty_image(rows, cols, 0)
        for r in _brange(rows):
            for c in _brange(cols):
                v = _bint(image[r][c])
                if v < 0:
                    v = 0
                elif v > 255:
                    v = 255
                out[r][c] = lut[v]
        return out

    @staticmethod
    def rescale_intensity(image, in_range=None, out_range=None):
        """Linearly rescale image intensities.

        in_range / out_range may be None (auto-detect from image / dtype),
        a (min, max) tuple, or 'image' / 'uint8' shorthand strings.
        """
        rows, cols = _shape(image)
        if in_range is None or in_range == 'image':
            mn = _INF
            mx = -_INF
            for r in _brange(rows):
                for c in _brange(cols):
                    v = _bfloat(image[r][c])
                    if v < mn:
                        mn = v
                    if v > mx:
                        mx = v
            if mn == _INF:
                mn = 0.0
                mx = 0.0
            in_lo, in_hi = mn, mx
        elif in_range == 'uint8':
            in_lo, in_hi = 0.0, 255.0
        else:
            in_lo, in_hi = _bfloat(in_range[0]), _bfloat(in_range[1])
        if out_range is None or out_range == 'uint8':
            out_lo, out_hi = 0.0, 255.0
        elif out_range == 'image':
            out_lo, out_hi = in_lo, in_hi
        elif out_range == 'float':
            out_lo, out_hi = 0.0, 1.0
        else:
            out_lo, out_hi = _bfloat(out_range[0]), _bfloat(out_range[1])
        in_span = in_hi - in_lo
        out_span = out_hi - out_lo
        out = _empty_image(rows, cols, 0.0)
        if in_span == 0.0:
            for r in _brange(rows):
                for c in _brange(cols):
                    out[r][c] = out_lo
            return out
        scale = out_span / in_span
        for r in _brange(rows):
            for c in _brange(cols):
                v = _bfloat(image[r][c])
                if v < in_lo:
                    v = in_lo
                elif v > in_hi:
                    v = in_hi
                out[r][c] = (v - in_lo) * scale + out_lo
        return out

    @staticmethod
    def adjust_gamma(image, gamma):
        """Gamma correction. Image expected in [0, 255]; output same range."""
        rows, cols = _shape(image)
        out = _empty_image(rows, cols, 0)
        # Build a 256-entry LUT for uint8 path.
        lut = [0] * 256
        inv255 = 1.0 / 255.0
        for i in _brange(256):
            x = i * inv255
            y = _pow(x, gamma) * 255.0
            if y < 0.0:
                y = 0.0
            elif y > 255.0:
                y = 255.0
            lut[i] = _bint(y + 0.5)
        for r in _brange(rows):
            for c in _brange(cols):
                v = _bint(image[r][c])
                if v < 0:
                    v = 0
                elif v > 255:
                    v = 255
                out[r][c] = lut[v]
        return out


# ─── color submodule ─────────────────────────────────────────────────────────

class color:
    """Colour-space conversions."""

    @staticmethod
    def rgb2gray(image):
        """ITU-R BT.601 luma. Output float in same scale as input."""
        rows = _blen(image)
        cols = _blen(image[0]) if rows else 0
        out = []
        for r in _brange(rows):
            row = []
            for c in _brange(cols):
                px = image[r][c]
                rv = _bfloat(px[0])
                gv = _bfloat(px[1])
                bv = _bfloat(px[2])
                row.append(0.299 * rv + 0.587 * gv + 0.114 * bv)
            out.append(row)
        return out

    @staticmethod
    def rgb2hsv(image):
        """RGB (uint8 0..255 OR float 0..1) → HSV float in [0, 1]^3."""
        rows = _blen(image)
        cols = _blen(image[0]) if rows else 0
        out = []
        for r in _brange(rows):
            row = []
            for c in _brange(cols):
                px = image[r][c]
                rv = _bfloat(px[0])
                gv = _bfloat(px[1])
                bv = _bfloat(px[2])
                # If any channel exceeds 1.0 we treat as uint8.
                if rv > 1.0 or gv > 1.0 or bv > 1.0:
                    rv /= 255.0
                    gv /= 255.0
                    bv /= 255.0
                mx = _bmax(rv, gv, bv)
                mn = _bmin(rv, gv, bv)
                v = mx
                d = mx - mn
                if mx == 0.0:
                    s = 0.0
                else:
                    s = d / mx
                if d == 0.0:
                    h = 0.0
                elif mx == rv:
                    h = ((gv - bv) / d) % 6.0
                elif mx == gv:
                    h = ((bv - rv) / d) + 2.0
                else:
                    h = ((rv - gv) / d) + 4.0
                h /= 6.0
                if h < 0.0:
                    h += 1.0
                row.append((h, s, v))
            out.append(row)
        return out

    @staticmethod
    def hsv2rgb(image):
        """HSV float in [0, 1]^3 → RGB float in [0, 1]^3."""
        rows = _blen(image)
        cols = _blen(image[0]) if rows else 0
        out = []
        for r in _brange(rows):
            row = []
            for c in _brange(cols):
                px = image[r][c]
                h = _bfloat(px[0])
                s = _bfloat(px[1])
                v = _bfloat(px[2])
                # Clamp into [0,1)
                h = h - _bint(h)
                if h < 0.0:
                    h += 1.0
                i = _bint(h * 6.0)
                f = h * 6.0 - i
                p = v * (1.0 - s)
                q = v * (1.0 - f * s)
                t = v * (1.0 - (1.0 - f) * s)
                i = i % 6
                if i == 0:
                    rv, gv, bv = v, t, p
                elif i == 1:
                    rv, gv, bv = q, v, p
                elif i == 2:
                    rv, gv, bv = p, v, t
                elif i == 3:
                    rv, gv, bv = p, q, v
                elif i == 4:
                    rv, gv, bv = t, p, v
                else:
                    rv, gv, bv = v, p, q
                row.append((rv, gv, bv))
            out.append(row)
        return out


# ─── transform submodule ────────────────────────────────────────────────────


def _bilinear_sample_u8(image, sx, sy, rows, cols):
    """Bilinear sample on a uint8 2D image with reflect padding."""
    x_floor = _bint(sx)
    if sx < 0.0 and sx != _bfloat(x_floor):
        x_floor -= 1
    y_floor = _bint(sy)
    if sy < 0.0 and sy != _bfloat(y_floor):
        y_floor -= 1
    dx = sx - x_floor
    dy = sy - y_floor
    x0 = _reflect(x_floor, cols)
    x1 = _reflect(x_floor + 1, cols)
    y0 = _reflect(y_floor, rows)
    y1 = _reflect(y_floor + 1, rows)
    p00 = _bfloat(image[y0][x0])
    p01 = _bfloat(image[y0][x1])
    p10 = _bfloat(image[y1][x0])
    p11 = _bfloat(image[y1][x1])
    top = p00 * (1.0 - dx) + p01 * dx
    bot = p10 * (1.0 - dx) + p11 * dx
    return top * (1.0 - dy) + bot * dy


def _is_uint8_image(image, rows, cols):
    """Heuristic: pixel(0,0) is integer in [0, 255]."""
    if rows == 0 or cols == 0:
        return False
    sample_v = image[0][0]
    if _bisinstance(sample_v, _bint):
        return True
    if _bisinstance(sample_v, _bfloat) and 0.0 <= sample_v <= 255.0 and sample_v == _bint(sample_v):
        return True
    return False


def _matmul3(a, b):
    """3×3 matrix multiply (row-major flat lists of length 9)."""
    out = [0.0] * 9
    for i in _brange(3):
        for j in _brange(3):
            s = 0.0
            for k in _brange(3):
                s += a[i * 3 + k] * b[k * 3 + j]
            out[i * 3 + j] = s
    return out


def _inv3(m):
    """Inverse of a 3×3 matrix (row-major flat list of length 9)."""
    a = m[0]; b = m[1]; c = m[2]
    d = m[3]; e = m[4]; f = m[5]
    g = m[6]; h = m[7]; i = m[8]
    A = e * i - f * h
    B = -(d * i - f * g)
    C = d * h - e * g
    D = -(b * i - c * h)
    E = a * i - c * g
    F = -(a * h - b * g)
    G = b * f - c * e
    H = -(a * f - c * d)
    I = a * e - b * d
    det = a * A + b * B + c * C
    if det == 0.0:
        # Return identity as a defensive fallback.
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
    inv_det = 1.0 / det
    return [A * inv_det, D * inv_det, G * inv_det,
            B * inv_det, E * inv_det, H * inv_det,
            C * inv_det, F * inv_det, I * inv_det]


def _warp_u8_pure(image, matrix, out_rows, out_cols):
    """Pure-Python bilinear warp; matrix is the 3×3 inverse mapping
       (output -> input)."""
    in_rows, in_cols = _shape(image)
    out = _empty_image(out_rows, out_cols, 0)
    m00, m01, m02 = matrix[0], matrix[1], matrix[2]
    m10, m11, m12 = matrix[3], matrix[4], matrix[5]
    m20, m21, m22 = matrix[6], matrix[7], matrix[8]
    for y in _brange(out_rows):
        yf = _bfloat(y)
        for x in _brange(out_cols):
            xf = _bfloat(x)
            denom = m20 * xf + m21 * yf + m22
            if denom == 0.0:
                sx = m00 * xf + m01 * yf + m02
                sy = m10 * xf + m11 * yf + m12
            else:
                inv = 1.0 / denom
                sx = (m00 * xf + m01 * yf + m02) * inv
                sy = (m10 * xf + m11 * yf + m12) * inv
            v = _bilinear_sample_u8(image, sx, sy, in_rows, in_cols) + 0.5
            if v < 0.0:
                v = 0
            elif v >= 255.5:
                v = 255
            else:
                v = _bint(v)
            out[y][x] = v
    return out


def _warp_u8(image, matrix, out_rows, out_cols):
    """Bilinear warp dispatch — accelerator if dimensions match, else pure-Py.
       The accelerator only supports same-sized in/out; for differing shapes we
       fall back to pure Python."""
    in_rows, in_cols = _shape(image)
    if (in_rows == out_rows and in_cols == out_cols
            and _HAS_SKACCEL and _HAS_ARRAY and _is_uint8_image(image, in_rows, in_cols)):
        buf_in, _, _ = _flatten_u8(image)
        buf_out = _bytearray(out_rows * out_cols)
        mbuf = _f32_bytes(matrix)
        _skacc.warp_bilinear_u8(buf_in, buf_out, out_cols, out_rows, mbuf)
        return _unflatten_u8(buf_out, out_rows, out_cols)
    return _warp_u8_pure(image, matrix, out_rows, out_cols)


class transform:
    """Geometric transforms: resize, rescale, rotate, warp."""

    @staticmethod
    def resize(image, output_shape):
        """Bilinear resize. output_shape = (rows, cols)."""
        in_rows, in_cols = _shape(image)
        out_rows, out_cols = _bint(output_shape[0]), _bint(output_shape[1])
        if out_rows <= 0 or out_cols <= 0:
            raise ValueError("output_shape must be positive")
        # Inverse mapping: source = (output / out_size) * in_size.
        sy_scale = _bfloat(in_rows) / _bfloat(out_rows)
        sx_scale = _bfloat(in_cols) / _bfloat(out_cols)
        m = [sx_scale, 0.0, 0.0,
             0.0, sy_scale, 0.0,
             0.0, 0.0, 1.0]
        if _is_uint8_image(image, in_rows, in_cols):
            return _warp_u8(image, m, out_rows, out_cols)
        # Float fallback.
        out = _empty_image(out_rows, out_cols, 0.0)
        for y in _brange(out_rows):
            sy = _bfloat(y) * sy_scale
            for x in _brange(out_cols):
                sx = _bfloat(x) * sx_scale
                # Pure-float bilinear.
                x_floor = _bint(sx)
                if sx < 0.0 and sx != _bfloat(x_floor):
                    x_floor -= 1
                y_floor = _bint(sy)
                if sy < 0.0 and sy != _bfloat(y_floor):
                    y_floor -= 1
                dx = sx - x_floor
                dy = sy - y_floor
                x0 = _reflect(x_floor, in_cols)
                x1 = _reflect(x_floor + 1, in_cols)
                y0 = _reflect(y_floor, in_rows)
                y1 = _reflect(y_floor + 1, in_rows)
                p00 = _bfloat(image[y0][x0])
                p01 = _bfloat(image[y0][x1])
                p10 = _bfloat(image[y1][x0])
                p11 = _bfloat(image[y1][x1])
                top = p00 * (1.0 - dx) + p01 * dx
                bot = p10 * (1.0 - dx) + p11 * dx
                out[y][x] = top * (1.0 - dy) + bot * dy
        return out

    @staticmethod
    def rescale(image, scale):
        """Resize by `scale` — float or (sy, sx) tuple."""
        rows, cols = _shape(image)
        if _bisinstance(scale, _btuple) or _bisinstance(scale, _blist):
            sy = _bfloat(scale[0])
            sx = _bfloat(scale[1])
        else:
            sy = sx = _bfloat(scale)
        out_rows = _bint(rows * sy + 0.5)
        out_cols = _bint(cols * sx + 0.5)
        if out_rows < 1:
            out_rows = 1
        if out_cols < 1:
            out_cols = 1
        return transform.resize(image, (out_rows, out_cols))

    @staticmethod
    def rotate(image, angle, resize=False, center=None):
        """Rotate by `angle` degrees around `center` (default: image centre).

        With resize=True the output is grown to fit the rotated image bounds.
        Bilinear sampling, reflect padding."""
        rows, cols = _shape(image)
        # Convert degrees to radians.
        rad = _bfloat(angle) * _PI / 180.0
        c = _cos(rad)
        s = _sin(rad)
        if center is None:
            cy = (rows - 1) * 0.5
            cx = (cols - 1) * 0.5
        else:
            cx = _bfloat(center[0])
            cy = _bfloat(center[1])
        # Forward map sends (px - cx, py - cy) to a rotated (px', py') around
        # (cx, cy). We need the inverse mapping (output → input) for warp:
        #   input = R^{-1}(output - new_center) + old_center
        # where R^{-1} = [[ c, s], [-s, c]].
        if resize:
            # Compute new bounding box.
            corners = [
                (0.0 - cx, 0.0 - cy),
                (cols - 1 - cx, 0.0 - cy),
                (0.0 - cx, rows - 1 - cy),
                (cols - 1 - cx, rows - 1 - cy),
            ]
            xs = []
            ys = []
            for (px, py) in corners:
                rx = c * px - s * py
                ry = s * px + c * py
                xs.append(rx)
                ys.append(ry)
            min_x = _bmin(xs); max_x = _bmax(xs)
            min_y = _bmin(ys); max_y = _bmax(ys)
            out_cols = _bint(max_x - min_x + 0.5) + 1
            out_rows = _bint(max_y - min_y + 0.5) + 1
            new_cx = -min_x
            new_cy = -min_y
        else:
            out_rows = rows
            out_cols = cols
            new_cx = cx
            new_cy = cy
        # Build inverse mapping matrix:
        #   input_x = c*(out_x - new_cx) + s*(out_y - new_cy) + cx
        #   input_y = -s*(out_x - new_cx) + c*(out_y - new_cy) + cy
        m02 = -c * new_cx - s * new_cy + cx
        m12 =  s * new_cx - c * new_cy + cy
        matrix = [c,  s, m02,
                 -s,  c, m12,
                 0.0, 0.0, 1.0]
        if _is_uint8_image(image, rows, cols):
            return _warp_u8(image, matrix, out_rows, out_cols)
        return _warp_u8_pure(image, matrix, out_rows, out_cols)

    @staticmethod
    def warp(image, matrix):
        """Apply a 3×3 inverse-affine `matrix` (output → input). The matrix
        may be a flat list of length 9 (row-major) or a 3×3 nested list."""
        rows, cols = _shape(image)
        # Normalise matrix to flat row-major length 9.
        if _blen(matrix) == 9 and not _bisinstance(matrix[0], (_blist, _btuple)):
            m = [_bfloat(v) for v in matrix]
        else:
            m = []
            for r in _brange(3):
                for ccol in _brange(3):
                    m.append(_bfloat(matrix[r][ccol]))
        if _is_uint8_image(image, rows, cols):
            return _warp_u8(image, m, rows, cols)
        return _warp_u8_pure(image, m, rows, cols)


# ─── feature submodule ──────────────────────────────────────────────────────


def _quantize_direction(gx, gy):
    """Quantise a 2D gradient direction into 4 bins:
       0 horizontal, 1 NE/SW diagonal, 2 vertical, 3 NW/SE anti-diagonal.

    The gradient angle θ = atan2(gy, gx). We use absolute values + sign
    comparisons (no atan2 needed) for the 4-way bin assignment that matches
    skimage's canny: 22.5° boundaries between bins.
    """
    abs_gx = gx if gx >= 0.0 else -gx
    abs_gy = gy if gy >= 0.0 else -gy
    # tan(22.5°) ≈ 0.4142, tan(67.5°) ≈ 2.4142
    # Bins:
    #   |gy| < 0.4142 |gx|         → bin 0 (horizontal direction of gradient)
    #   |gy| > 2.4142 |gx|         → bin 2 (vertical)
    #   else: diagonal — sign(gx)==sign(gy) → bin 1 (NE/SW), else bin 3 (NW/SE)
    if abs_gy < 0.4142 * abs_gx:
        return 0
    if abs_gy > 2.4142 * abs_gx:
        return 2
    if (gx >= 0.0) == (gy >= 0.0):
        return 1
    return 3


def _sobel_components(image):
    """Compute (gx, gy) Sobel gradient components as float images.
    No accelerator path — we need the signed components, not magnitude."""
    rows, cols = _shape(image)
    gx_img = _empty_image(rows, cols, 0.0)
    gy_img = _empty_image(rows, cols, 0.0)
    for r in _brange(rows):
        for c in _brange(cols):
            p00 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c - 1, cols)])
            p01 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c, cols)])
            p02 = _bfloat(image[_reflect(r - 1, rows)][_reflect(c + 1, cols)])
            p10 = _bfloat(image[_reflect(r, rows)][_reflect(c - 1, cols)])
            p12 = _bfloat(image[_reflect(r, rows)][_reflect(c + 1, cols)])
            p20 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c - 1, cols)])
            p21 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c, cols)])
            p22 = _bfloat(image[_reflect(r + 1, rows)][_reflect(c + 1, cols)])
            gx_img[r][c] = -p00 + p02 - 2.0 * p10 + 2.0 * p12 - p20 + p22
            gy_img[r][c] = -p00 - 2.0 * p01 - p02 + p20 + 2.0 * p21 + p22
    return gx_img, gy_img


def _canny_pure(image, low, high, sigma):
    """Pure-Python Canny edge detector. Returns binary uint8 image (0/255)."""
    rows, cols = _shape(image)
    smoothed = filters.gaussian(image, sigma) if sigma > 0.0 else image
    gx_img, gy_img = _sobel_components(smoothed)
    # Magnitude (scaled / 4 to match _skacc.sobel_u8 normalisation).
    mag = _empty_image(rows, cols, 0)
    direction = _empty_image(rows, cols, 0)
    for r in _brange(rows):
        for c in _brange(cols):
            gx = gx_img[r][c]
            gy = gy_img[r][c]
            m = 0.25 * _sqrt(gx * gx + gy * gy)
            if m < 0.0:
                mv = 0
            elif m >= 255.0:
                mv = 255
            else:
                mv = _bint(m + 0.5)
            mag[r][c] = mv
            direction[r][c] = _quantize_direction(gx, gy)
    # Pure-python NMS + hysteresis.
    return _canny_nms_hyst_pure(mag, direction, _bint(low), _bint(high))


def _canny_nms_hyst_pure(magnitude, direction, low, high):
    rows, cols = _shape(magnitude)
    if low > high:
        raise ValueError("low > high")
    # Step 1: NMS.
    nms = _empty_image(rows, cols, 0)
    for r in _brange(rows):
        for c in _brange(cols):
            m = magnitude[r][c]
            if m == 0:
                continue
            d = direction[r][c] & 0x03
            if d == 0:
                cw = 0 if c == 0 else c - 1
                ce = cols - 1 if c + 1 >= cols else c + 1
                a = magnitude[r][cw]
                b = magnitude[r][ce]
            elif d == 1:
                ce = cols - 1 if c + 1 >= cols else c + 1
                cw = 0 if c == 0 else c - 1
                rn = 0 if r == 0 else r - 1
                rs = rows - 1 if r + 1 >= rows else r + 1
                a = magnitude[rn][ce]
                b = magnitude[rs][cw]
            elif d == 2:
                rn = 0 if r == 0 else r - 1
                rs = rows - 1 if r + 1 >= rows else r + 1
                a = magnitude[rn][c]
                b = magnitude[rs][c]
            else:
                cw = 0 if c == 0 else c - 1
                ce = cols - 1 if c + 1 >= cols else c + 1
                rn = 0 if r == 0 else r - 1
                rs = rows - 1 if r + 1 >= rows else r + 1
                a = magnitude[rn][cw]
                b = magnitude[rs][ce]
            if m >= a and m > b:
                nms[r][c] = m
    # Step 2: double threshold.
    state = _empty_image(rows, cols, 0)
    for r in _brange(rows):
        for c in _brange(cols):
            m = nms[r][c]
            if m >= high:
                state[r][c] = 2
            elif m >= low:
                state[r][c] = 1
    # Step 3: hysteresis.
    while True:
        promoted = False
        for r in _brange(rows):
            for c in _brange(cols):
                if state[r][c] != 1:
                    continue
                has_strong = False
                for dy in (-1, 0, 1):
                    rr = r + dy
                    if rr < 0 or rr >= rows:
                        continue
                    for dx in (-1, 0, 1):
                        if dx == 0 and dy == 0:
                            continue
                        cc = c + dx
                        if cc < 0 or cc >= cols:
                            continue
                        if state[rr][cc] == 2:
                            has_strong = True
                            break
                    if has_strong:
                        break
                if has_strong:
                    state[r][c] = 2
                    promoted = True
        if not promoted:
            break
    out = _empty_image(rows, cols, 0)
    for r in _brange(rows):
        for c in _brange(cols):
            out[r][c] = 255 if state[r][c] == 2 else 0
    return out


class feature:
    """Edge + corner features: canny, corner_harris, corner_peaks."""

    @staticmethod
    def canny(image, sigma=1.0, low_threshold=None, high_threshold=None):
        """Canny edge detector.

        - `image`: uint8 grayscale 2D image.
        - `sigma`: Gaussian smoothing sigma.
        - `low_threshold`, `high_threshold`: thresholds on the (uint8-scaled)
          gradient magnitude. If None, defaults are 0.4*max and 0.8*max.
        Returns a uint8 binary image (0 or 255).
        """
        rows, cols = _shape(image)
        if rows == 0 or cols == 0:
            return _empty_image(rows, cols, 0)
        # Compute gradient via Gaussian smoothing then Sobel components.
        smoothed = filters.gaussian(image, sigma) if sigma > 0.0 else image
        gx_img, gy_img = _sobel_components(smoothed)
        mag = _empty_image(rows, cols, 0)
        direction = _empty_image(rows, cols, 0)
        max_m = 0
        for r in _brange(rows):
            for c in _brange(cols):
                gx = gx_img[r][c]
                gy = gy_img[r][c]
                m = 0.25 * _sqrt(gx * gx + gy * gy)
                if m < 0.0:
                    mv = 0
                elif m >= 255.0:
                    mv = 255
                else:
                    mv = _bint(m + 0.5)
                mag[r][c] = mv
                if mv > max_m:
                    max_m = mv
                direction[r][c] = _quantize_direction(gx, gy)
        if low_threshold is None:
            low = _bint(0.4 * max_m)
        else:
            low = _bint(low_threshold)
        if high_threshold is None:
            high = _bint(0.8 * max_m)
        else:
            high = _bint(high_threshold)
        if low < 0:
            low = 0
        if high > 255:
            high = 255
        if low > high:
            low = high
        # No edges if the gradient is essentially zero everywhere.
        if max_m == 0 or high == 0:
            return _empty_image(rows, cols, 0)
        if _HAS_SKACCEL and _HAS_ARRAY:
            mag_buf, _, _ = _flatten_u8(mag)
            dir_buf, _, _ = _flatten_u8(direction)
            out_buf = _bytearray(rows * cols)
            _skacc.canny_nms_hyst(mag_buf, dir_buf, out_buf, cols, rows, low, high)
            return _unflatten_u8(out_buf, rows, cols)
        return _canny_nms_hyst_pure(mag, direction, low, high)

    @staticmethod
    def corner_harris(image, sigma=1.0, k=0.05):
        """Harris corner response on a 2D grayscale image.

        Steps: Sobel components → smoothed Ixx, Iyy, Ixy → R = det(M) - k*tr(M)^2.
        Output is a float 2D image of the same shape as the input.
        """
        rows, cols = _shape(image)
        gx_img, gy_img = _sobel_components(image)
        # Build Ixx, Iyy, Ixy as float images.
        ixx = _empty_image(rows, cols, 0.0)
        iyy = _empty_image(rows, cols, 0.0)
        ixy = _empty_image(rows, cols, 0.0)
        for r in _brange(rows):
            for c in _brange(cols):
                gx = gx_img[r][c]
                gy = gy_img[r][c]
                ixx[r][c] = gx * gx
                iyy[r][c] = gy * gy
                ixy[r][c] = gx * gy
        # Smooth each with the same Gaussian. We invoke filters.gaussian on
        # float images — it already returns floats unchanged for non-uint inputs.
        sxx = filters.gaussian(ixx, sigma)
        syy = filters.gaussian(iyy, sigma)
        sxy = filters.gaussian(ixy, sigma)
        out = _empty_image(rows, cols, 0.0)
        kf = _bfloat(k)
        for r in _brange(rows):
            for c in _brange(cols):
                a = sxx[r][c]
                b = syy[r][c]
                cval = sxy[r][c]
                det_m = a * b - cval * cval
                tr_m = a + b
                out[r][c] = det_m - kf * tr_m * tr_m
        return out

    @staticmethod
    def corner_peaks(harris_response, min_distance=1, threshold_rel=0.1):
        """Local maxima of the Harris response above `threshold_rel * max`.

        Returns a list of (row, col) tuples sorted by descending response.
        Peaks within `min_distance` (Chebyshev distance) of an already-accepted
        peak are suppressed.
        """
        rows, cols = _shape(harris_response)
        if rows == 0 or cols == 0:
            return []
        # Find max for thresholding.
        max_v = -_INF
        for r in _brange(rows):
            for c in _brange(cols):
                v = harris_response[r][c]
                if v > max_v:
                    max_v = v
        if max_v == -_INF or max_v <= 0.0:
            return []
        threshold = max_v * _bfloat(threshold_rel)
        # Collect local maxima above threshold.
        candidates = []
        for r in _brange(rows):
            for c in _brange(cols):
                v = harris_response[r][c]
                if v < threshold:
                    continue
                # Strict local max in 3x3 neighbourhood.
                is_max = True
                for dy in (-1, 0, 1):
                    rr = r + dy
                    if rr < 0 or rr >= rows:
                        continue
                    for dx in (-1, 0, 1):
                        if dx == 0 and dy == 0:
                            continue
                        cc = c + dx
                        if cc < 0 or cc >= cols:
                            continue
                        if harris_response[rr][cc] > v:
                            is_max = False
                            break
                    if not is_max:
                        break
                if is_max:
                    candidates.append((v, r, c))
        # Sort descending by response value.
        candidates.sort(key=lambda t: -t[0])
        # Greedy suppression by min_distance.
        accepted = []
        for (v, r, c) in candidates:
            ok = True
            for (ar, ac) in accepted:
                # Chebyshev distance.
                dr = ar - r if ar >= r else r - ar
                dc = ac - c if ac >= c else c - ac
                d = dr if dr > dc else dc
                if d < min_distance:
                    ok = False
                    break
            if ok:
                accepted.append((r, c))
        return accepted


# ─── flat top-level convenience aliases ─────────────────────────────────────
#
# scikit-image users typically write `from skimage import filters`. We expose
# the submodule classes so that plain attribute access and `from X import Y`
# style both work.

# ─── segmentation submodule ─────────────────────────────────────────────────
#
# Phase 8: image segmentation algorithms.
#   * watershed       — marker-based priority-queue flood (8-connectivity)
#   * felzenszwalb    — graph-based agglomerative segmentation
#   * slic            — Simple Linear Iterative Clustering (RGB+xy, no LAB)
#   * chan_vese       — level-set segmentation (small images only)
#
# Numerical notes:
#   * `watershed` accepts a uint8 grayscale image plus an int marker grid.
#   * `felzenszwalb` and `slic` accept RGB images (list-of-list-of-(r,g,b)).
#   * `slic` uses the joint (R, G, B, x, y) feature space; we deliberately
#     skip the LAB conversion to keep dependencies and CPU usage low. The
#     accelerator's `slic_step` takes 5-feature vectors, so the same path
#     works for either RGB or LAB if the caller pre-converts.
#   * `chan_vese` operates on a grayscale image (uint8 or float) and
#     returns a binary mask. Capped at 256x256 to keep iteration cost in
#     bounds.

# ── watershed (marker-based priority flood) ─────────────────────────────────

def _watershed_pure(image, markers, mask, rows, cols):
    """Pure-Python watershed flood. Uses a 256-bucket FIFO priority queue
    keyed on the uint8 image intensity. Identical semantics to the
    accelerator's `watershed`."""
    n = rows * cols
    has_mask = mask is not None
    out = [[0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            v = markers[r][c]
            if v > 0:
                out[r][c] = v
    buckets = [[] for _ in _brange(256)]
    queued = [[0] * cols for _ in _brange(rows)]

    def push_neighbours(r, c, current_bucket):
        for dr in (-1, 0, 1):
            rr = r + dr
            if rr < 0 or rr >= rows:
                continue
            for dc in (-1, 0, 1):
                if dr == 0 and dc == 0:
                    continue
                cc = c + dc
                if cc < 0 or cc >= cols:
                    continue
                if out[rr][cc] != 0:
                    continue
                if has_mask and not mask[rr][cc]:
                    continue
                if queued[rr][cc]:
                    continue
                pri = image[rr][cc]
                if pri < 0:
                    pri = 0
                elif pri > 255:
                    pri = 255
                target = current_bucket if pri < current_bucket else pri
                buckets[target].append((rr, cc))
                queued[rr][cc] = 1

    # Seed: push neighbours of every marker pixel.
    for r in _brange(rows):
        for c in _brange(cols):
            if out[r][c] != 0:
                push_neighbours(r, c, 0)
    bucket_idx = 0
    while bucket_idx < 256:
        if not buckets[bucket_idx]:
            bucket_idx += 1
            continue
        (r, c) = buckets[bucket_idx].pop()
        if out[r][c] != 0:
            continue
        if has_mask and not mask[r][c]:
            continue
        chosen = 0
        for dr in (-1, 0, 1):
            rr = r + dr
            if rr < 0 or rr >= rows:
                continue
            for dc in (-1, 0, 1):
                if dr == 0 and dc == 0:
                    continue
                cc = c + dc
                if cc < 0 or cc >= cols:
                    continue
                lbl = out[rr][cc]
                if lbl > 0 and chosen == 0:
                    chosen = lbl
        if chosen == 0:
            continue
        out[r][c] = chosen
        push_neighbours(r, c, bucket_idx)
    return out


def _watershed_accel(image, markers, mask, rows, cols):
    n = rows * cols
    img_buf = bytearray(n)
    for r in _brange(rows):
        for c in _brange(cols):
            v = image[r][c]
            if v < 0:
                v = 0
            elif v > 255:
                v = 255
            img_buf[r * cols + c] = _bint(v)
    if _HAS_ARRAY:
        m_arr = _array.array('i', [0] * n)
        for r in _brange(rows):
            for c in _brange(cols):
                m_arr[r * cols + c] = _bint(markers[r][c])
        m_buf = _bytes(m_arr)
        out_arr = _array.array('i', [0] * n)
        out_buf = bytearray(_bytes(out_arr))
    else:
        return _watershed_pure(image, markers, mask, rows, cols)
    if mask is not None:
        mask_buf = bytearray(n)
        for r in _brange(rows):
            for c in _brange(cols):
                mask_buf[r * cols + c] = 1 if mask[r][c] else 0
    else:
        mask_buf = bytearray(0)
    _skacc.watershed(img_buf, m_buf, mask_buf, out_buf, cols, rows)
    out_arr = _array.array('i', _bytes(out_buf))
    out = [[0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            out[r][c] = _bint(out_arr[r * cols + c])
    return out


# ── Felzenszwalb-Huttenlocher graph segmentation ─────────────────────────────

def _felzenszwalb_blur_rgb(image, sigma):
    """Per-channel Gaussian blur on an RGB image. Returns RGB float image."""
    if sigma <= 0.0:
        return image
    rows = _blen(image)
    cols = _blen(image[0]) if rows else 0
    # Build per-channel uint8 planes, blur via filters.gaussian.
    out = [[(0.0, 0.0, 0.0)] * cols for _ in _brange(rows)]
    for ch in (0, 1, 2):
        plane = [[image[r][c][ch] for c in _brange(cols)] for r in _brange(rows)]
        blurred = filters.gaussian(plane, sigma=sigma)
        for r in _brange(rows):
            for c in _brange(cols):
                old = out[r][c]
                if ch == 0:
                    out[r][c] = (blurred[r][c], old[1], old[2])
                elif ch == 1:
                    out[r][c] = (old[0], blurred[r][c], old[2])
                else:
                    out[r][c] = (old[0], old[1], blurred[r][c])
    return out


def _uf_find(parent, x):
    while parent[x] != x:
        parent[x] = parent[parent[x]]
        x = parent[x]
    return x


def _uf_union(parent, rank, size, internal, a, b, weight):
    ra = _uf_find(parent, a)
    rb = _uf_find(parent, b)
    if ra == rb:
        return ra
    if rank[ra] < rank[rb]:
        ra, rb = rb, ra
    parent[rb] = ra
    size[ra] += size[rb]
    if rank[ra] == rank[rb]:
        rank[ra] += 1
    if weight > internal[ra]:
        internal[ra] = weight
    return ra


def _felzenszwalb_pure(image, scale, sigma, min_size):
    """Pure-Python Felzenszwalb-Huttenlocher segmentation. Returns int label
    image (list-of-list of int >= 0)."""
    if sigma > 0.0:
        image = _felzenszwalb_blur_rgb(image, sigma)
    rows = _blen(image)
    cols = _blen(image[0]) if rows else 0
    n = rows * cols
    # Build edge list (8-connectivity).
    edges = []
    for r in _brange(rows):
        for c in _brange(cols):
            i = r * cols + c
            (r0, g0, b0) = image[r][c]
            for (dr, dc) in ((0, 1), (1, 0), (1, 1), (1, -1)):
                rr = r + dr
                cc = c + dc
                if rr < 0 or rr >= rows or cc < 0 or cc >= cols:
                    continue
                (r1, g1, b1) = image[rr][cc]
                dr_v = r0 - r1
                dg_v = g0 - g1
                db_v = b0 - b1
                w = _sqrt(dr_v * dr_v + dg_v * dg_v + db_v * db_v)
                edges.append((w, i, rr * cols + cc))
    # Sort by weight ascending.
    edges = _bsorted(edges, key=lambda e: e[0])
    # Union-find init.
    parent = [i for i in _brange(n)]
    rank = [0] * n
    size = [1] * n
    internal = [0.0] * n
    sf = _bfloat(scale)
    for (w, a, b) in edges:
        ra = _uf_find(parent, a)
        rb = _uf_find(parent, b)
        if ra == rb:
            continue
        # MInt threshold: min(Int(C1)+tau(C1), Int(C2)+tau(C2)).
        ta = internal[ra] + sf / size[ra]
        tb = internal[rb] + sf / size[rb]
        m_int = ta if ta < tb else tb
        if w <= m_int:
            _uf_union(parent, rank, size, internal, ra, rb, w)
    # Post-pass: merge components smaller than min_size into the neighbour
    # connected by the smallest edge.
    if min_size > 1:
        for (w, a, b) in edges:
            ra = _uf_find(parent, a)
            rb = _uf_find(parent, b)
            if ra == rb:
                continue
            if size[ra] < min_size or size[rb] < min_size:
                _uf_union(parent, rank, size, internal, ra, rb, w)
    # Renumber labels 0..k-1.
    label_of = {}
    next_label = 0
    out = [[0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            root = _uf_find(parent, r * cols + c)
            if root in label_of:
                lbl = label_of[root]
            else:
                lbl = next_label
                label_of[root] = lbl
                next_label += 1
            out[r][c] = lbl
    return out


# ── SLIC (Simple Linear Iterative Clustering) ───────────────────────────────

def _slic_pure_step(pixels, centroids, step, compactness, width, height):
    """One SLIC k-means iteration. `pixels` is flat n*5 (r,g,b,x,y);
    `centroids` is k*5. Returns (new_centroids, labels)."""
    n = width * height
    n_segments = _blen(centroids) // 5
    inv_s = 1.0 / step
    m_over_s = compactness * inv_s
    m_over_s2 = m_over_s * m_over_s
    labels = [-1] * n
    best_d2 = [_INF] * n
    for k in _brange(n_segments):
        c_off = k * 5
        cl = centroids[c_off]
        ca = centroids[c_off + 1]
        cb = centroids[c_off + 2]
        cx = centroids[c_off + 3]
        cy = centroids[c_off + 4]
        cx_i = _bint(cx)
        cy_i = _bint(cy)
        x0 = cx_i - step
        if x0 < 0:
            x0 = 0
        x1 = cx_i + step
        if x1 > width - 1:
            x1 = width - 1
        y0 = cy_i - step
        if y0 < 0:
            y0 = 0
        y1 = cy_i + step
        if y1 > height - 1:
            y1 = height - 1
        if x0 > x1 or y0 > y1:
            continue
        for y in _brange(y0, y1 + 1):
            for x in _brange(x0, x1 + 1):
                pi = y * width + x
                p_off = pi * 5
                dl = pixels[p_off] - cl
                da = pixels[p_off + 1] - ca
                db = pixels[p_off + 2] - cb
                dx = pixels[p_off + 3] - cx
                dy = pixels[p_off + 4] - cy
                color2 = dl * dl + da * da + db * db
                spatial2 = dx * dx + dy * dy
                d2 = color2 + m_over_s2 * spatial2
                if d2 < best_d2[pi]:
                    best_d2[pi] = d2
                    labels[pi] = k
    # Fallback for unassigned pixels.
    for pi in _brange(n):
        if labels[pi] >= 0:
            continue
        p_off = pi * 5
        best = _INF
        best_k = 0
        for k in _brange(n_segments):
            c_off = k * 5
            dl = pixels[p_off] - centroids[c_off]
            da = pixels[p_off + 1] - centroids[c_off + 1]
            db = pixels[p_off + 2] - centroids[c_off + 2]
            dx = pixels[p_off + 3] - centroids[c_off + 3]
            dy = pixels[p_off + 4] - centroids[c_off + 4]
            d2 = dl * dl + da * da + db * db + m_over_s2 * (dx * dx + dy * dy)
            if d2 < best:
                best = d2
                best_k = k
        labels[pi] = best_k
    # Centroid update.
    new_c = [0.0] * (n_segments * 5)
    counts = [0] * n_segments
    for pi in _brange(n):
        k = labels[pi]
        if k < 0 or k >= n_segments:
            continue
        c_off = k * 5
        p_off = pi * 5
        for j in _brange(5):
            new_c[c_off + j] += pixels[p_off + j]
        counts[k] += 1
    for k in _brange(n_segments):
        c_off = k * 5
        cnt = counts[k]
        if cnt == 0:
            for j in _brange(5):
                new_c[c_off + j] = centroids[c_off + j]
        else:
            inv = 1.0 / cnt
            for j in _brange(5):
                new_c[c_off + j] *= inv
    return new_c, labels


def _slic_init_centroids(pixels, n_segments, width, height):
    """Place ~n_segments centroids on a regular grid. Returns (centroids, S)
    where S is the grid step (rounded)."""
    # SLIC step S = sqrt(N / K).
    n = width * height
    s_f = _sqrt(_bfloat(n) / _bfloat(_bmax(1, n_segments)))
    step = _bint(s_f + 0.5)
    if step < 1:
        step = 1
    centroids = []
    y = step // 2
    while y < height:
        x = step // 2
        while x < width:
            pi = y * width + x
            p_off = pi * 5
            centroids.extend((pixels[p_off], pixels[p_off + 1], pixels[p_off + 2],
                              _bfloat(x), _bfloat(y)))
            x += step
        y += step
    return centroids, step


def _slic_pure(image, n_segments, compactness, max_num_iter):
    """Pure-Python SLIC. Returns int label image."""
    rows = _blen(image)
    cols = _blen(image[0]) if rows else 0
    n = rows * cols
    pixels = [0.0] * (n * 5)
    for r in _brange(rows):
        for c in _brange(cols):
            (rr, gg, bb) = image[r][c]
            pi = r * cols + c
            off = pi * 5
            pixels[off] = _bfloat(rr)
            pixels[off + 1] = _bfloat(gg)
            pixels[off + 2] = _bfloat(bb)
            pixels[off + 3] = _bfloat(c)
            pixels[off + 4] = _bfloat(r)
    centroids, step = _slic_init_centroids(pixels, n_segments, cols, rows)
    labels = [0] * n
    for _it in _brange(max_num_iter):
        centroids, labels = _slic_pure_step(pixels, centroids, step, compactness,
                                            cols, rows)
    out = [[0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            out[r][c] = labels[r * cols + c]
    return out


def _slic_accel(image, n_segments, compactness, max_num_iter):
    """Accelerated SLIC: uses _skacc.slic_step for the assignment+update
    inner loop. Falls back to pure-Python if the array module is missing."""
    if not _HAS_ARRAY:
        return _slic_pure(image, n_segments, compactness, max_num_iter)
    rows = _blen(image)
    cols = _blen(image[0]) if rows else 0
    n = rows * cols
    p_arr = _array.array('f', [0.0] * (n * 5))
    for r in _brange(rows):
        for c in _brange(cols):
            (rr, gg, bb) = image[r][c]
            off = (r * cols + c) * 5
            p_arr[off] = _bfloat(rr)
            p_arr[off + 1] = _bfloat(gg)
            p_arr[off + 2] = _bfloat(bb)
            p_arr[off + 3] = _bfloat(c)
            p_arr[off + 4] = _bfloat(r)
    # Init centroids.
    pix_list = [p_arr[i] for i in _brange(n * 5)]
    init_c, step = _slic_init_centroids(pix_list, n_segments, cols, rows)
    n_segs = _blen(init_c) // 5
    cin = _array.array('f', init_c)
    cout = _array.array('f', [0.0] * (n_segs * 5))
    lbl = _array.array('i', [0] * n)
    for _it in _brange(max_num_iter):
        cin_b = _bytes(cin)
        cout_buf = bytearray(_bytes(cout))
        lbl_buf = bytearray(_bytes(lbl))
        _skacc.slic_step(_bytes(p_arr), cin_b, cout_buf, lbl_buf,
                         step, _bfloat(compactness), cols, rows)
        cout = _array.array('f', _bytes(cout_buf))
        # cin <- cout for next iteration.
        cin = _array.array('f', [cout[i] for i in _brange(n_segs * 5)])
    lbl_buf = bytearray(_bytes(lbl))
    cin_b = _bytes(cin)
    cout_buf = bytearray(_bytes(cout))
    _skacc.slic_step(_bytes(p_arr), cin_b, cout_buf, lbl_buf,
                     step, _bfloat(compactness), cols, rows)
    lbl = _array.array('i', _bytes(lbl_buf))
    out = [[0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            out[r][c] = _bint(lbl[r * cols + c])
    return out


# ── Chan-Vese level set ──────────────────────────────────────────────────────

def _chan_vese_init_phi(rows, cols, kind):
    """Build the initial level-set surface phi.
    kind:
      'checkerboard' — alternating 5×5 blocks (positive/negative)
      'disk'         — a centred disk inside positive
      otherwise      — same as 'checkerboard'
    Returns list-of-list of float."""
    phi = [[0.0] * cols for _ in _brange(rows)]
    if kind == 'disk':
        cy = (rows - 1) * 0.5
        cx = (cols - 1) * 0.5
        rad = _bmin(rows, cols) * 0.25
        for r in _brange(rows):
            for c in _brange(cols):
                d = _sqrt((r - cy) * (r - cy) + (c - cx) * (c - cx))
                phi[r][c] = rad - d
    else:
        # Checkerboard: alternating ±1 blocks of size 5.
        block = 5
        for r in _brange(rows):
            for c in _brange(cols):
                br = r // block
                bc = c // block
                phi[r][c] = 1.0 if ((br + bc) & 1) == 0 else -1.0
    return phi


def _chan_vese_pure(image, mu, lambda1, lambda2, max_num_iter, tol, init):
    """Standard Chan-Vese level-set segmentation, pure Python.

    Uses a smoothed Heaviside H_eps and Dirac delta_eps so the level-set
    update is confined near the zero contour (otherwise the data term
    drives every pixel uniformly and the segmentation collapses).

    `image` is grayscale (uint8 list-of-list or float list-of-list); we
    normalise to float in [0, 1] internally.

    Returns a binary mask (list-of-list of 0/1)."""
    rows = _blen(image)
    cols = _blen(image[0]) if rows else 0
    if rows > 256 or cols > 256:
        raise ValueError("chan_vese: image too large (>256 in either dim)")
    # Normalise into [0, 1].
    img_max = 1.0
    for r in _brange(rows):
        for c in _brange(cols):
            v = image[r][c]
            if v > img_max:
                img_max = v
    inv_imax = 1.0 / img_max if img_max > 0.0 else 1.0
    u = [[image[r][c] * inv_imax for c in _brange(cols)] for r in _brange(rows)]
    phi = _chan_vese_init_phi(rows, cols, init)
    dt = 0.5
    eps = 1.0  # Heaviside/Dirac smoothing scale (in phi units).
    pi = 3.141592653589793

    def heaviside(x):
        # Smooth Heaviside: H_eps(x) = 0.5 * (1 + (2/pi) * atan(x/eps))
        # Use a polynomial approximation of atan to stay light-weight.
        z = x / eps
        if z > 10.0:
            return 1.0
        if z < -10.0:
            return 0.0
        # 5-term Taylor of atan around 0 is poor for large z; use
        # iterative atan via complementary identity for |z|>1.
        return 0.5 + (1.0 / pi) * _atan(z)

    def dirac(x):
        # Smooth Dirac: delta_eps(x) = (eps / pi) / (eps^2 + x^2)
        return (eps / pi) / (eps * eps + x * x)

    for _it in _brange(max_num_iter):
        # Compute c1 (interior mean) and c2 (exterior mean) using the
        # smooth Heaviside; this matches the Chan-Vese energy and avoids
        # the all-or-nothing degeneracy when phi is far from 0 everywhere.
        s_in = 0.0
        s_out = 0.0
        w_in = 0.0
        w_out = 0.0
        for r in _brange(rows):
            for c in _brange(cols):
                h = heaviside(phi[r][c])
                v = u[r][c]
                s_in += v * h
                s_out += v * (1.0 - h)
                w_in += h
                w_out += 1.0 - h
        c1 = s_in / w_in if w_in > 1e-12 else 0.0
        c2 = s_out / w_out if w_out > 1e-12 else 0.0
        # Update phi via gradient descent on Chan-Vese energy. The motion
        # is gated by delta_eps(phi) so only pixels near the contour move.
        new_phi = [[0.0] * cols for _ in _brange(rows)]
        max_diff = 0.0
        for r in _brange(rows):
            for c in _brange(cols):
                rm = r - 1 if r > 0 else 0
                rp = r + 1 if r < rows - 1 else rows - 1
                cm = c - 1 if c > 0 else 0
                cp = c + 1 if c < cols - 1 else cols - 1
                # Laplacian as a curvature proxy. For small images this is
                # close enough to div(grad/|grad|) to give a stable smoother.
                lap = (phi[rm][c] + phi[rp][c] + phi[r][cm] + phi[r][cp]
                       - 4.0 * phi[r][c])
                d1 = u[r][c] - c1
                d2 = u[r][c] - c2
                data = -lambda1 * d1 * d1 + lambda2 * d2 * d2
                d = dirac(phi[r][c])
                new_v = phi[r][c] + dt * d * (mu * lap + data)
                new_phi[r][c] = new_v
                diff = new_v - phi[r][c]
                if diff < 0.0:
                    diff = -diff
                if diff > max_diff:
                    max_diff = diff
        phi = new_phi
        if max_diff < tol:
            break
    # Final binary mask: phi >= 0 → label 1.
    out = [[1 if phi[r][c] >= 0.0 else 0 for c in _brange(cols)]
           for r in _brange(rows)]
    return out


def _atan(z):
    """Best-effort atan for chan_vese: range-reduce to |z|<=1 via the
    identity atan(z) = pi/2 - atan(1/z) for z>0, and use a Padé-like
    polynomial approximation in [-1, 1]."""
    pi_over_2 = 1.5707963267948966
    if z == 0.0:
        return 0.0
    sign = 1.0
    if z < 0.0:
        z = -z
        sign = -1.0
    flipped = False
    if z > 1.0:
        z = 1.0 / z
        flipped = True
    # Maclaurin series for |z|<=1: atan(z) = z - z^3/3 + z^5/5 - z^7/7 + ...
    z2 = z * z
    s = z
    term = z
    for k in _brange(1, 30):
        term *= -z2
        s += term / (2 * k + 1)
    if flipped:
        s = pi_over_2 - s
    return sign * s


class segmentation:
    """Image segmentation algorithms (Phase 8)."""

    @staticmethod
    def watershed(image, markers, mask=None):
        """Marker-based watershed flood (8-connectivity).

        Parameters:
          image    — grayscale list-of-list (uint8 or 0..255 numeric)
          markers  — list-of-list of int; >0 = seeded label, 0 = unassigned
          mask     — optional list-of-list of bool/0-1; only included pixels
                     are labelled (others stay at 0). Pass None for no mask.

        Returns:
          list-of-list of int labels.
        """
        rows = _blen(image)
        cols = _blen(image[0]) if rows else 0
        if rows == 0 or cols == 0:
            return []
        if _HAS_SKACCEL and _HAS_ARRAY:
            return _watershed_accel(image, markers, mask, rows, cols)
        return _watershed_pure(image, markers, mask, rows, cols)

    @staticmethod
    def felzenszwalb(image, scale=100, sigma=0.5, min_size=20):
        """Felzenszwalb-Huttenlocher graph-based segmentation.

        Parameters:
          image    — RGB list-of-list of (r, g, b) tuples
          scale    — controls cluster size; larger scale => fewer regions
          sigma    — pre-blur Gaussian sigma (0 to disable)
          min_size — smaller components are merged with neighbours

        Returns:
          list-of-list of int labels (0..k-1).
        """
        return _felzenszwalb_pure(image, scale, sigma, min_size)

    @staticmethod
    def slic(image, n_segments=100, compactness=10.0, max_num_iter=10):
        """Simple Linear Iterative Clustering segmentation.

        Operates in joint (R, G, B, x, y) feature space — we deliberately
        skip the LAB conversion to keep this implementation lightweight.

        Returns a list-of-list of int cluster indices.
        """
        if _HAS_SKACCEL and _HAS_ARRAY:
            return _slic_accel(image, n_segments, compactness, max_num_iter)
        return _slic_pure(image, n_segments, compactness, max_num_iter)

    @staticmethod
    def chan_vese(image, mu=0.25, lambda1=1, lambda2=1, max_num_iter=200,
                  tol=1e-3, init_level_set='checkerboard'):
        """Chan-Vese level-set segmentation.

        Limited to images with both dims ≤ 256 because of the iteration
        cost. Returns a binary list-of-list mask (0/1).
        """
        return _chan_vese_pure(image, mu, lambda1, lambda2, max_num_iter,
                               tol, init_level_set)


# ─── registration submodule (Phase 9) ───────────────────────────────────────
#
# Image registration primitives. Two public entry points:
#
#   * phase_cross_correlation(ref, mov, upsample_factor=1)
#       Sub-pixel image translation via the FFT cross-power spectrum
#       (Foroosh & Zerubia). For upsample_factor=1 returns the integer shift;
#       for higher factors zooms into a 1.5/upsample_factor neighbourhood of
#       the peak with a small matrix-form DFT.
#
#   * optical_flow_tvl1(ref, mov, num_warp=5, num_iter=10, lambda_=0.15, tau=0.25)
#       TV-L1 dense optical flow (Zach et al. 2007). Iterative coarse-grained
#       implementation; intended for small images and parity with skimage's
#       API, not for speed.
#
# When _skaccel is available we offload the 2-D FFT to it; otherwise we run a
# pure-Python Cooley-Tukey radix-2 fall-back.

def _next_pow2(n):
    p = 1
    while p < n:
        p <<= 1
    return p


# ── Cooley-Tukey radix-2 1-D FFT (in-place, pure Python) ────────────────────

def _fft1d_inplace_py(re_list, im_list, n, inverse):
    # Bit reversal.
    j = 0
    for i in _brange(1, n):
        bit = n >> 1
        while j & bit:
            j ^= bit
            bit >>= 1
        j ^= bit
        if i < j:
            re_list[i], re_list[j] = re_list[j], re_list[i]
            im_list[i], im_list[j] = im_list[j], im_list[i]

    # Butterflies.
    size = 2
    sign = 1.0 if inverse else -1.0
    while size <= n:
        half = size >> 1
        theta = sign * 2.0 * 3.141592653589793 / size
        w_re_step = _cos(theta)
        w_im_step = _sin(theta)
        start = 0
        while start < n:
            w_re = 1.0
            w_im = 0.0
            for k in _brange(half):
                ie = start + k
                io = start + k + half
                t_re = w_re * re_list[io] - w_im * im_list[io]
                t_im = w_re * im_list[io] + w_im * re_list[io]
                e_re = re_list[ie]
                e_im = im_list[ie]
                re_list[ie] = e_re + t_re
                im_list[ie] = e_im + t_im
                re_list[io] = e_re - t_re
                im_list[io] = e_im - t_im
                new_w_re = w_re * w_re_step - w_im * w_im_step
                new_w_im = w_re * w_im_step + w_im * w_re_step
                w_re = new_w_re
                w_im = new_w_im
            start += size
        size <<= 1


def _fft2_pure(img, width, height):
    """Pure-Python forward 2-D FFT. Input: flat float list, length w*h.
    Output: two flat float lists (re, im), each length w*h."""
    n = width * height
    re_list = [_bfloat(img[i]) for i in _brange(n)]
    im_list = [0.0 for _ in _brange(n)]
    # Rows.
    for y in _brange(height):
        row_off = y * width
        row_re = re_list[row_off:row_off + width]
        row_im = im_list[row_off:row_off + width]
        _fft1d_inplace_py(row_re, row_im, width, False)
        for x in _brange(width):
            re_list[row_off + x] = row_re[x]
            im_list[row_off + x] = row_im[x]
    # Columns.
    for x in _brange(width):
        col_re = [re_list[y * width + x] for y in _brange(height)]
        col_im = [im_list[y * width + x] for y in _brange(height)]
        _fft1d_inplace_py(col_re, col_im, height, False)
        for y in _brange(height):
            re_list[y * width + x] = col_re[y]
            im_list[y * width + x] = col_im[y]
    return re_list, im_list


def _ifft2_pure(re_list_in, im_list_in, width, height):
    """Pure-Python inverse 2-D FFT. Returns flat float list of real parts."""
    n = width * height
    re_list = [_bfloat(re_list_in[i]) for i in _brange(n)]
    im_list = [_bfloat(im_list_in[i]) for i in _brange(n)]
    for y in _brange(height):
        row_off = y * width
        row_re = re_list[row_off:row_off + width]
        row_im = im_list[row_off:row_off + width]
        _fft1d_inplace_py(row_re, row_im, width, True)
        for x in _brange(width):
            re_list[row_off + x] = row_re[x]
            im_list[row_off + x] = row_im[x]
    for x in _brange(width):
        col_re = [re_list[y * width + x] for y in _brange(height)]
        col_im = [im_list[y * width + x] for y in _brange(height)]
        _fft1d_inplace_py(col_re, col_im, height, True)
        for y in _brange(height):
            re_list[y * width + x] = col_re[y]
            im_list[y * width + x] = col_im[y]
    inv_n = 1.0 / n
    return [re_list[i] * inv_n for i in _brange(n)]


# ── Accelerated FFT path (uses _skaccel.fft2_real / ifft2_real) ────────────

def _fft2_accel(img, width, height):
    n = width * height
    img_buf = _f32_bytes(img)
    re_buf = _bytearray(n * 4)
    im_buf = _bytearray(n * 4)
    _skacc.fft2_real(img_buf, re_buf, im_buf, width, height)
    if _HAS_ARRAY:
        ra = _array.array('f', _bytes(re_buf))
        ia = _array.array('f', _bytes(im_buf))
        return _blist(ra), _blist(ia)
    raise RuntimeError("array module required for accelerated FFT")


def _ifft2_accel(re_list, im_list, width, height):
    n = width * height
    re_buf = _f32_bytes(re_list)
    im_buf = _f32_bytes(im_list)
    out_buf = _bytearray(n * 4)
    _skacc.ifft2_real(re_buf, im_buf, out_buf, width, height)
    if _HAS_ARRAY:
        oa = _array.array('f', _bytes(out_buf))
        return _blist(oa)
    raise RuntimeError("array module required for accelerated FFT")


def _fft2(img, width, height):
    if _HAS_SKACCEL and _HAS_ARRAY:
        try:
            return _fft2_accel(img, width, height)
        except Exception:
            return _fft2_pure(img, width, height)
    return _fft2_pure(img, width, height)


def _ifft2(re_list, im_list, width, height):
    if _HAS_SKACCEL and _HAS_ARRAY:
        try:
            return _ifft2_accel(re_list, im_list, width, height)
        except Exception:
            return _ifft2_pure(re_list, im_list, width, height)
    return _ifft2_pure(re_list, im_list, width, height)


# ── 2-D image helpers (flat row-major float list) ──────────────────────────

def _img_to_flat_float(img):
    rows = _blen(img)
    cols = _blen(img[0]) if rows else 0
    out = [0.0] * (rows * cols)
    for r in _brange(rows):
        row = img[r]
        for c in _brange(cols):
            out[r * cols + c] = _bfloat(row[c])
    return out, rows, cols


def _pad_to_pow2(flat, rows, cols):
    """Zero-pad a flat float image (rows×cols) to next power of two in each
    dimension. Returns (padded_flat, new_w, new_h)."""
    new_w = _next_pow2(cols)
    new_h = _next_pow2(rows)
    if new_w == cols and new_h == rows:
        return flat, new_w, new_h
    out = [0.0] * (new_w * new_h)
    for r in _brange(rows):
        for c in _brange(cols):
            out[r * new_w + c] = flat[r * cols + c]
    return out, new_w, new_h


# ── phase cross-correlation ────────────────────────────────────────────────

def _phase_cross_correlation_integer(ref_flat, mov_flat, w, h):
    """Returns (shift_y, shift_x, peak_value)."""
    f1_re, f1_im = _fft2(ref_flat, w, h)
    f2_re, f2_im = _fft2(mov_flat, w, h)
    n = w * h
    # Cross-power spectrum: R = F1 * conj(F2) / |F1 * conj(F2)|
    r_re = [0.0] * n
    r_im = [0.0] * n
    eps = 1e-12
    for i in _brange(n):
        a_re = f1_re[i]
        a_im = f1_im[i]
        # conj(F2): negate imaginary.
        b_re = f2_re[i]
        b_im = -f2_im[i]
        # Complex multiply.
        c_re = a_re * b_re - a_im * b_im
        c_im = a_re * b_im + a_im * b_re
        mag = _sqrt(c_re * c_re + c_im * c_im)
        if mag < eps:
            r_re[i] = 0.0
            r_im[i] = 0.0
        else:
            r_re[i] = c_re / mag
            r_im[i] = c_im / mag
    # Inverse FFT → real correlation surface.
    corr = _ifft2(r_re, r_im, w, h)
    # Argmax — note that the cross-correlation peak can sit at any wrap-around
    # position; later we convert into a signed shift relative to the centre.
    best_i = 0
    best_v = corr[0]
    for i in _brange(1, n):
        if corr[i] > best_v:
            best_v = corr[i]
            best_i = i
    py = best_i // w
    px = best_i % w
    # Convert wrap-around to signed shift relative to zero shift.
    if py > h // 2:
        shift_y = py - h
    else:
        shift_y = py
    if px > w // 2:
        shift_x = px - w
    else:
        shift_x = px
    return shift_y, shift_x, best_v, f1_re, f1_im, f2_re, f2_im


def _subpixel_dft_zoom(f1_re, f1_im, f2_re, f2_im, w, h, shift_y, shift_x,
                       upsample_factor):
    """Matrix-form upsampled DFT around the integer-shift peak.
    Implements the Guizar-Sicairos sub-pixel registration trick: compute a
    small (1.5 / upsample) × (1.5 / upsample) region of the IDFT of the
    cross-power spectrum at upsample_factor times the sample spacing.
    Returns (sub_y, sub_x) — fractional adjustments to add to the integer
    shift."""
    n = w * h
    # Pre-compute cross-power spectrum once.
    cps_re = [0.0] * n
    cps_im = [0.0] * n
    eps = 1e-12
    for i in _brange(n):
        a_re = f1_re[i]
        a_im = f1_im[i]
        b_re = f2_re[i]
        b_im = -f2_im[i]
        c_re = a_re * b_re - a_im * b_im
        c_im = a_re * b_im + a_im * b_re
        mag = _sqrt(c_re * c_re + c_im * c_im)
        if mag < eps:
            cps_re[i] = 0.0
            cps_im[i] = 0.0
        else:
            cps_re[i] = c_re / mag
            cps_im[i] = c_im / mag

    # Region in upsampled coordinates: 1.5 * upsample_factor on each side
    # of the integer shift, sampled at sub-pixel resolution 1/upsample_factor.
    region_half = _bint(_bfloat(upsample_factor) * 1.5 + 0.5)
    region_size = 2 * region_half + 1
    inv_uf = 1.0 / upsample_factor
    # We compute Σ_k F(k) * exp(+2πj k · x / N)  with x off-grid; the
    # peak of the resulting magnitude is the sub-pixel refinement.

    # Pre-compute FFT-shift-style frequency indices.
    freq_x = [k if k < w // 2 else k - w for k in _brange(w)]
    freq_y = [k if k < h // 2 else k - h for k in _brange(h)]

    best_v = -1.0
    best_dy = 0.0
    best_dx = 0.0
    for ry in _brange(region_size):
        for rx in _brange(region_size):
            # Target shift in pixels (continuous):
            dy = shift_y + (ry - region_half) * inv_uf
            dx = shift_x + (rx - region_half) * inv_uf
            # Evaluate IDFT(cps) at (dy, dx) — i.e. sum cps_k * exp(+2πj (ky*dy/h + kx*dx/w))
            acc_re = 0.0
            acc_im = 0.0
            for kyi in _brange(h):
                ky = freq_y[kyi]
                phase_y_re_per = _cos(2.0 * 3.141592653589793 * ky * dy / h)
                phase_y_im_per = _sin(2.0 * 3.141592653589793 * ky * dy / h)
                for kxi in _brange(w):
                    kx = freq_x[kxi]
                    phase_x_re = _cos(2.0 * 3.141592653589793 * kx * dx / w)
                    phase_x_im = _sin(2.0 * 3.141592653589793 * kx * dx / w)
                    # Combined phase = (cy + i sy)(cx + i sx)
                    p_re = phase_y_re_per * phase_x_re - phase_y_im_per * phase_x_im
                    p_im = phase_y_re_per * phase_x_im + phase_y_im_per * phase_x_re
                    idx = kyi * w + kxi
                    a = cps_re[idx]
                    b = cps_im[idx]
                    acc_re += a * p_re - b * p_im
                    acc_im += a * p_im + b * p_re
            mag = _sqrt(acc_re * acc_re + acc_im * acc_im)
            if mag > best_v:
                best_v = mag
                best_dy = (ry - region_half) * inv_uf
                best_dx = (rx - region_half) * inv_uf
    return best_dy, best_dx


def _phase_cross_correlation(reference, moving, upsample_factor=1):
    ref_flat, r1, c1 = _img_to_flat_float(reference)
    mov_flat, r2, c2 = _img_to_flat_float(moving)
    if r1 != r2 or c1 != c2:
        raise ValueError("phase_cross_correlation: shapes differ")
    if r1 == 0 or c1 == 0:
        raise ValueError("phase_cross_correlation: empty image")
    ref_pad, w, h = _pad_to_pow2(ref_flat, r1, c1)
    mov_pad, _w2, _h2 = _pad_to_pow2(mov_flat, r2, c2)

    sy, sx, peak, f1_re, f1_im, f2_re, f2_im = _phase_cross_correlation_integer(
        ref_pad, mov_pad, w, h)

    if upsample_factor and upsample_factor > 1:
        dy, dx = _subpixel_dft_zoom(f1_re, f1_im, f2_re, f2_im, w, h, sy, sx,
                                    upsample_factor)
        sy_f = _bfloat(sy) + dy
        sx_f = _bfloat(sx) + dx
    else:
        sy_f = _bfloat(sy)
        sx_f = _bfloat(sx)

    # Error: 1 - peak (peak is in [0,1] for the normalised cross-power
    # spectrum); phasediff is the angle of the peak (which is real here).
    error = 1.0 - peak if peak >= 0.0 else 1.0
    phasediff = 0.0
    return (sy_f, sx_f), error, phasediff


# ── optical flow TV-L1 (minimal but correct) ────────────────────────────────

def _bilinear_sample_f(img_flat, sx, sy, rows, cols):
    """Bilinear sample of a flat float image at (sx, sy). Clamped boundary."""
    if sx < 0.0:
        sx = 0.0
    if sy < 0.0:
        sy = 0.0
    if sx > cols - 1.0:
        sx = cols - 1.0
    if sy > rows - 1.0:
        sy = rows - 1.0
    x0 = _bint(sx)
    y0 = _bint(sy)
    x1 = x0 + 1 if x0 + 1 < cols else x0
    y1 = y0 + 1 if y0 + 1 < rows else y0
    dx = sx - x0
    dy = sy - y0
    a = img_flat[y0 * cols + x0]
    b = img_flat[y0 * cols + x1]
    c = img_flat[y1 * cols + x0]
    d = img_flat[y1 * cols + x1]
    return (a * (1.0 - dx) + b * dx) * (1.0 - dy) + (c * (1.0 - dx) + d * dx) * dy


def _optical_flow_tvl1(reference, moving, num_warp=5, num_iter=10,
                       lambda_=0.15, tau=0.25):
    """TV-L1 optical flow (Zach-Pock-Bischof primal-dual). Returns (u, v):
    two row-major 2-D lists, u = x-displacement, v = y-displacement, both
    same shape as the input.

    This is the textbook Chambolle-Pock outer loop:
      for each warp:
        warp moving with current (u, v)
        compute spatial gradients (Ix, Iy) of warped moving + temporal It
        run num_iter inner iterations: update dual variable p, primal (u, v)

    Images are normalised to [0, 1] internally — TV-L1 assumes this range
    and matches scikit-image's behaviour. Caller's data is unchanged.
    """
    ref_flat, rows, cols = _img_to_flat_float(reference)
    mov_flat, r2, c2 = _img_to_flat_float(moving)
    if rows != r2 or cols != c2:
        raise ValueError("optical_flow_tvl1: shapes differ")
    if rows == 0 or cols == 0:
        raise ValueError("optical_flow_tvl1: empty image")

    # Normalize to [0, 1] for stable inner-loop dynamics.
    n_total = rows * cols
    lo = ref_flat[0]
    hi = ref_flat[0]
    for i in _brange(n_total):
        if ref_flat[i] < lo:
            lo = ref_flat[i]
        if ref_flat[i] > hi:
            hi = ref_flat[i]
        if mov_flat[i] < lo:
            lo = mov_flat[i]
        if mov_flat[i] > hi:
            hi = mov_flat[i]
    rng = hi - lo
    if rng > 1e-12:
        inv = 1.0 / rng
        ref_flat = [(v - lo) * inv for v in ref_flat]
        mov_flat = [(v - lo) * inv for v in mov_flat]

    n = rows * cols
    u = [0.0] * n  # x-displacement
    v = [0.0] * n  # y-displacement
    # Dual variables p1=(p1x,p1y) for u, p2=(p2x,p2y) for v.
    p1x = [0.0] * n
    p1y = [0.0] * n
    p2x = [0.0] * n
    p2y = [0.0] * n

    theta = 0.3  # tightness parameter (Zach et al. default)
    inv_theta = 1.0 / theta

    for _w in _brange(num_warp):
        # Warp moving by current flow and compute gradients.
        warped = [0.0] * n
        ix = [0.0] * n
        iy = [0.0] * n
        it = [0.0] * n
        for r in _brange(rows):
            for c in _brange(cols):
                i = r * cols + c
                sx = c + u[i]
                sy = r + v[i]
                w_val = _bilinear_sample_f(mov_flat, sx, sy, rows, cols)
                warped[i] = w_val
                # Spatial gradient of warped at integer position (sx_int, sy_int)
                # via central differences on mov_flat sampled bilinearly.
                ix[i] = (_bilinear_sample_f(mov_flat, sx + 1.0, sy, rows, cols) -
                         _bilinear_sample_f(mov_flat, sx - 1.0, sy, rows, cols)) * 0.5
                iy[i] = (_bilinear_sample_f(mov_flat, sx, sy + 1.0, rows, cols) -
                         _bilinear_sample_f(mov_flat, sx, sy - 1.0, rows, cols)) * 0.5
                it[i] = w_val - ref_flat[i]

        # Inner primal-dual loop.
        for _it in _brange(num_iter):
            # Step 1: thresholding scheme to update (u, v) given (p1, p2).
            # We use the data-fidelity proximal step from Zach et al. (eq 16).
            for r in _brange(rows):
                for c in _brange(cols):
                    i = r * cols + c
                    # Divergence of p1 and p2 (backward differences).
                    if c > 0:
                        div_x1 = p1x[i] - p1x[i - 1]
                        div_x2 = p2x[i] - p2x[i - 1]
                    else:
                        div_x1 = p1x[i]
                        div_x2 = p2x[i]
                    if r > 0:
                        div_y1 = p1y[i] - p1y[i - cols]
                        div_y2 = p2y[i] - p2y[i - cols]
                    else:
                        div_y1 = p1y[i]
                        div_y2 = p2y[i]
                    div1 = div_x1 + div_y1
                    div2 = div_x2 + div_y2

                    # Intermediate guesses from the regularization term.
                    u_hat = u[i] + theta * div1
                    v_hat = v[i] + theta * div2

                    # Apply L1-data-term thresholding (eq 17).
                    rho = it[i] + ix[i] * (u_hat - u[i]) + iy[i] * (v_hat - v[i])
                    grad2 = ix[i] * ix[i] + iy[i] * iy[i]
                    if grad2 < 1e-12:
                        u_new = u_hat
                        v_new = v_hat
                    else:
                        thresh = lambda_ * theta * grad2
                        if rho < -thresh:
                            d = lambda_ * theta
                            u_new = u_hat + d * ix[i]
                            v_new = v_hat + d * iy[i]
                        elif rho > thresh:
                            d = -lambda_ * theta
                            u_new = u_hat + d * ix[i]
                            v_new = v_hat + d * iy[i]
                        else:
                            d = -rho / grad2
                            u_new = u_hat + d * ix[i]
                            v_new = v_hat + d * iy[i]
                    u[i] = u_new
                    v[i] = v_new

            # Step 2: dual update using forward differences on the new u, v.
            for r in _brange(rows):
                for c in _brange(cols):
                    i = r * cols + c
                    if c < cols - 1:
                        grad_u_x = u[i + 1] - u[i]
                        grad_v_x = v[i + 1] - v[i]
                    else:
                        grad_u_x = 0.0
                        grad_v_x = 0.0
                    if r < rows - 1:
                        grad_u_y = u[i + cols] - u[i]
                        grad_v_y = v[i + cols] - v[i]
                    else:
                        grad_u_y = 0.0
                        grad_v_y = 0.0

                    new_p1x = p1x[i] + (tau * inv_theta) * grad_u_x
                    new_p1y = p1y[i] + (tau * inv_theta) * grad_u_y
                    new_p2x = p2x[i] + (tau * inv_theta) * grad_v_x
                    new_p2y = p2y[i] + (tau * inv_theta) * grad_v_y
                    mag1 = _sqrt(new_p1x * new_p1x + new_p1y * new_p1y)
                    if mag1 > 1.0:
                        new_p1x /= mag1
                        new_p1y /= mag1
                    mag2 = _sqrt(new_p2x * new_p2x + new_p2y * new_p2y)
                    if mag2 > 1.0:
                        new_p2x /= mag2
                        new_p2y /= mag2
                    p1x[i] = new_p1x
                    p1y[i] = new_p1y
                    p2x[i] = new_p2x
                    p2y[i] = new_p2y

    # Unflatten into (flow_y, flow_x) = (v, u) 2-D lists.
    flow_y = [[0.0] * cols for _ in _brange(rows)]
    flow_x = [[0.0] * cols for _ in _brange(rows)]
    for r in _brange(rows):
        for c in _brange(cols):
            flow_y[r][c] = v[r * cols + c]
            flow_x[r][c] = u[r * cols + c]
    return flow_y, flow_x


class registration:
    """Image-registration primitives mirroring skimage.registration's API.

    Two functions are exposed:
      * phase_cross_correlation — sub-pixel rigid-shift registration via the
        FFT cross-power spectrum. Returns (shift_yx, error, phasediff).
      * optical_flow_tvl1       — dense TV-L1 optical flow. Returns
        (flow_y, flow_x) 2-D arrays, one displacement per pixel.
    """

    @staticmethod
    def phase_cross_correlation(reference, moving, upsample_factor=1):
        """Sub-pixel image translation by FFT cross-correlation.

        Inputs: two 2-D images (lists-of-lists or 2-D ndarray-like) of the
        same shape. Images are zero-padded to the next power of 2 before the
        FFT. With upsample_factor=1 returns the integer pixel shift; with
        upsample_factor>1 zooms into a 1.5/upsample_factor neighbourhood of
        the peak via a small matrix-form upsampled DFT.

        Returns (shift_yx, error, phasediff) where shift_yx is a (dy, dx)
        tuple of floats and error is 1 - normalised peak amplitude.
        """
        return _phase_cross_correlation(reference, moving, upsample_factor)

    @staticmethod
    def optical_flow_tvl1(reference, moving, num_warp=5, num_iter=10,
                          lambda_=0.15, tau=0.25):
        """Dense TV-L1 optical flow (Zach-Pock-Bischof 2007).

        Returns (flow_y, flow_x): two 2-D float lists, each pixel's
        displacement on the y and x axes respectively. The pure-Python inner
        loops are O(rows · cols · num_warp · num_iter), so this is intended
        for small images and unit testing — not real-time use.
        """
        return _optical_flow_tvl1(reference, moving, num_warp, num_iter,
                                  lambda_, tau)


__all__ = [
    'filters',
    'morphology',
    'measure',
    'exposure',
    'color',
    'transform',
    'feature',
    'segmentation',
    'registration',
]
